// Copyright (c) 2026 Džiugas Eiva
//
// SPDX-License-Identifier: AGPL-3.0-only
//
// This program is free software: you can redistribute it and/or modify
// it under the terms of the GNU Affero General Public License as published by
// the Free Software Foundation, version 3.
//
// This program is distributed in the hope that it will be useful,
// but WITHOUT ANY WARRANTY; without even the implied warranty of
// MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.  See the
// GNU Affero General Public License for more details.
//
// You should have received a copy of the GNU Affero General Public License
// along with this program.  If not, see <https://www.gnu.org/licenses/>.

//! Functions resolved at run time: undocumented ntdll exports, and APIs missing on older Windows or under Wine.

use core::ffi::c_void;
use core::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use windows_sys::Win32::Foundation::{HANDLE, HWND, LocalFree};
use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress, LoadLibraryW};
use windows_sys::core::{HRESULT, PCWSTR, PWSTR};

type NtQueryInformationThread = unsafe extern "system" fn(HANDLE, u32, *mut c_void, u32, *mut u32) -> i32;
type GetThreadDescription = unsafe extern "system" fn(HANDLE, *mut PWSTR) -> HRESULT;
type SetThreadDescription = unsafe extern "system" fn(HANDLE, PCWSTR) -> HRESULT;
type InternalGetWindowText = unsafe extern "system" fn(HWND, *mut u16, i32) -> i32;

static NT_QIT: AtomicUsize = AtomicUsize::new(0);
static GET_DESC: AtomicUsize = AtomicUsize::new(0);
static SET_DESC: AtomicUsize = AtomicUsize::new(0);
static WND_TEXT: AtomicUsize = AtomicUsize::new(0);

/// Address of an export, or 0. `module` must be NUL-terminated UTF-16; `name` a NUL-terminated byte string.
pub fn proc_addr(module: &[u16], name: &[u8]) -> usize {
    unsafe {
        let m = GetModuleHandleW(module.as_ptr());
        if m.is_null() {
            return 0;
        }
        GetProcAddress(m, name.as_ptr()).map_or(0, |f| f as usize)
    }
}

pub const NTDLL: &[u16] = &[b'n' as u16, b't' as u16, b'd' as u16, b'l' as u16, b'l' as u16, 0];
pub const KERNEL32: &[u16] = &[b'k' as u16, b'e' as u16, b'r' as u16, b'n' as u16, b'e' as u16, b'l' as u16, b'3' as u16, b'2' as u16, 0];

pub fn init() {
    NT_QIT.store(proc_addr(NTDLL, b"NtQueryInformationThread\0"), Relaxed);
    GET_DESC.store(proc_addr(KERNEL32, b"GetThreadDescription\0"), Relaxed);
    SET_DESC.store(proc_addr(KERNEL32, b"SetThreadDescription\0"), Relaxed);
    let user32 = crate::text::to_wide("user32.dll");
    // user32 is already loaded by any windowed game; this only takes a reference.
    let u = unsafe { LoadLibraryW(user32.as_ptr()) };
    if !u.is_null() {
        WND_TEXT.store(unsafe { GetProcAddress(u, c"InternalGetWindowText".as_ptr().cast()) }.map_or(0, |f| f as usize), Relaxed);
    }
}

/// Returns the NTSTATUS, or a negative value when the function is unavailable.
pub fn nt_query_information_thread(h: HANDLE, class: u32, buf: *mut c_void, len: u32) -> i32 {
    match NT_QIT.load(Relaxed) {
        0 => -1,
        f => unsafe { core::mem::transmute::<usize, NtQueryInformationThread>(f)(h, class, buf, len, core::ptr::null_mut()) },
    }
}

/// Copies the thread description into `out` (NUL-terminated); returns false if there is none.
pub fn thread_description(h: HANDLE, out: &mut [u16]) -> bool {
    let f = GET_DESC.load(Relaxed);
    if f == 0 || out.is_empty() {
        return false;
    }
    unsafe {
        let mut p: PWSTR = core::ptr::null_mut();
        if core::mem::transmute::<usize, GetThreadDescription>(f)(h, &mut p) < 0 || p.is_null() {
            return false;
        }
        let mut n = 0;
        while n < out.len() - 1 && *p.add(n) != 0 {
            out[n] = *p.add(n);
            n += 1;
        }
        out[n] = 0;
        LocalFree(p.cast());
        n > 0
    }
}

pub fn set_thread_description(h: HANDLE, name: &str) {
    let f = SET_DESC.load(Relaxed);
    if f != 0 {
        let w = crate::text::to_wide(name);
        unsafe { core::mem::transmute::<usize, SetThreadDescription>(f)(h, w.as_ptr()) };
    }
}

/// Window title without sending WM_GETTEXT, so a hung window cannot block the caller.
pub fn internal_window_text(h: HWND, out: &mut [u16]) -> i32 {
    match WND_TEXT.load(Relaxed) {
        0 => 0,
        f => unsafe { core::mem::transmute::<usize, InternalGetWindowText>(f)(h, out.as_mut_ptr(), out.len() as i32) },
    }
}
