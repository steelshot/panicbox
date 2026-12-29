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

//! Test process for Panicbox: loads `Panicbox.asi` from the working directory, opens a window, then reproduces the
//! failure modes the plugin should report, one phase per timer tick. Set `PANICBOX_CRASH=1` to end with a real crash,
//! `PANICBOX_TERMINATE=1` to end with `TerminateProcess` on itself (as some games do, skipping `DLL_PROCESS_DETACH`),
//! and `PANICBOX_HARNESS_WATCH=1` to add a hardware watchpoint on `WATCHED` to `Panicbox.ini` before loading the plugin.

use core::ffi::c_void;
use std::hint::black_box;
use std::sync::atomic::{AtomicIsize, AtomicU32, AtomicU64, Ordering::Relaxed};
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::System::Diagnostics::Debug::{
    AddVectoredExceptionHandler, EXCEPTION_POINTERS, RaiseException, SetUnhandledExceptionFilter,
};
use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress, LoadLibraryW};
use windows_sys::Win32::System::Memory::{
    MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_EXECUTE_READ, PAGE_EXECUTE_READWRITE, PAGE_READWRITE, VirtualAlloc, VirtualFree,
    VirtualProtect,
};
use windows_sys::Win32::System::Threading::{CreateThread, GetCurrentProcess, Sleep, TerminateProcess};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CallWindowProcW, CreateWindowExW, DefWindowProcW, DispatchMessageW, GWLP_WNDPROC, GetMessageW, MSG, PostQuitMessage, RegisterClassW,
    SW_SHOWNOACTIVATE, SetTimer, SetWindowLongPtrW, ShowWindow, TranslateMessage, WM_TIMER, WNDCLASSW, WNDPROC, WS_EX_NOACTIVATE,
    WS_OVERLAPPEDWINDOW,
};

const EXCEPTION_CONTINUE_EXECUTION: i32 = -1;
const EXCEPTION_CONTINUE_SEARCH: i32 = 0;
const MSVC_CPP: u32 = 0xE06D_7363;

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

unsafe extern "system" fn recover(ep: *mut EXCEPTION_POINTERS) -> i32 {
    unsafe {
        let r = &*(*ep).ExceptionRecord;
        let c = &mut *(*ep).ContextRecord;
        let code = r.ExceptionCode as u32;
        if code == 0xC000_0005 && r.ExceptionInformation[0] == 8 && r.ExceptionInformation[1] == 0 {
            // Pretend the call through the null pointer returned.
            c.Rip = *(c.Rsp as *const u64);
            c.Rsp += 8;
            return EXCEPTION_CONTINUE_EXECUTION;
        }
        if code == MSVC_CPP {
            // Stands in for a C++ catch: the raise was continuable, so RaiseException simply returns.
            return EXCEPTION_CONTINUE_EXECUTION;
        }
    }
    EXCEPTION_CONTINUE_SEARCH
}

static NULL_FN: AtomicIsize = AtomicIsize::new(0);

#[inline(never)]
fn call_null() {
    let f: extern "C" fn() = unsafe { core::mem::transmute(black_box(NULL_FN.load(Relaxed))) };
    f();
}

/// Raises an MSVC-style C++ exception (code, magic and thrower image) that the harness's own handler then "catches".
#[inline(never)]
extern "C" fn throw_cpp() {
    let base = unsafe { GetModuleHandleW(core::ptr::null()) } as usize;
    let args = [0x1993_0520usize, 0, 0, base];
    unsafe { RaiseException(MSVC_CPP, 0, 4, args.as_ptr()) };
}

unsafe extern "system" fn busy(_: *mut c_void) -> u32 {
    let t = std::time::Instant::now();
    let mut x = 0u64;
    while t.elapsed().as_millis() < 3000 {
        x = black_box(x + 1);
    }
    0
}

unsafe extern "system" fn short(_: *mut c_void) -> u32 {
    0
}

fn spawn(f: unsafe extern "system" fn(*mut c_void) -> u32) {
    unsafe {
        let h = CreateThread(core::ptr::null(), 0, Some(f), core::ptr::null(), 0, core::ptr::null_mut());
        windows_sys::Win32::Foundation::CloseHandle(h);
    }
}

/// Overwrites `len` bytes of code at `target`, as an inline-hooking mod would.
unsafe fn patch(target: *mut u8, bytes: &[u8]) {
    unsafe {
        let mut old = 0;
        VirtualProtect(target.cast(), bytes.len(), PAGE_EXECUTE_READWRITE, &mut old);
        core::ptr::copy_nonoverlapping(bytes.as_ptr(), target, bytes.len());
        VirtualProtect(target.cast(), bytes.len(), old, &mut old);
    }
}

/// Uses the mod SDK the way a mod would: names the hook just installed, leaves a breadcrumb and context, and asks for a
/// file to be bundled.
fn report_to_sdk(hooked: *const u8) {
    let Some(api) = panicbox_sdk::api() else {
        println!("Panicbox SDK not available");
        return;
    };
    let _ = std::fs::write("harness_extra.txt", "extra file from the harness\r\n");
    unsafe {
        (api.register_hook)(hooked.cast(), c"harness".as_ptr(), c"test inline hook".as_ptr());
        (api.breadcrumb)(c"harness".as_ptr(), c"installed the test hooks".as_ptr());
        (api.set_context)(c"harness".as_ptr(), c"phase".as_ptr(), c"hooks".as_ptr());
        (api.add_file)(c"harness".as_ptr(), c"harness_extra.txt".as_ptr());
    }
}

/// Target of the hardware watchpoint in the dev scenarios.
static WATCHED: AtomicU64 = AtomicU64::new(0);

/// Appends a write watchpoint on `WATCHED` to `Panicbox.ini`; its module offset is only known at run time.
fn add_watch_to_ini() {
    let off = &WATCHED as *const AtomicU64 as usize - unsafe { GetModuleHandleW(core::ptr::null()) } as usize;
    let mut ini = std::fs::read_to_string("Panicbox.ini").unwrap_or_default();
    ini.push_str(&format!("\r\n[Watch]\r\nAddresses=harness.exe+0x{off:X}:8:w\r\n"));
    let _ = std::fs::write("Panicbox.ini", ini);
}

unsafe extern "system" fn test_filter(_: *const EXCEPTION_POINTERS) -> i32 {
    EXCEPTION_CONTINUE_SEARCH
}

/// What the dev-profile call watchers and watchpoints should report: executable memory, a replaced crash handler and
/// a write to the watched variable.
fn watched_calls() {
    unsafe {
        let rwx = VirtualAlloc(core::ptr::null(), 4096, MEM_COMMIT | MEM_RESERVE, PAGE_EXECUTE_READWRITE);
        VirtualFree(rwx, 0, MEM_RELEASE);
        let rw = VirtualAlloc(core::ptr::null(), 4096, MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE);
        let mut old = 0;
        VirtualProtect(rw, 4096, PAGE_EXECUTE_READ, &mut old);
        VirtualFree(rw, 0, MEM_RELEASE);
        let prev = SetUnhandledExceptionFilter(Some(test_filter));
        SetUnhandledExceptionFilter(prev);
    }
    WATCHED.store(0x1234, Relaxed);
}

static PHASE: AtomicU32 = AtomicU32::new(0);
static ORIG_PROC: AtomicIsize = AtomicIsize::new(0);

unsafe extern "system" fn subclass(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    unsafe { CallWindowProcW(core::mem::transmute::<isize, WNDPROC>(ORIG_PROC.load(Relaxed)), h, m, w, l) }
}

unsafe extern "system" fn wnd_proc(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    if m != WM_TIMER {
        return unsafe { DefWindowProcW(h, m, w, l) };
    }
    let phase = PHASE.fetch_add(1, Relaxed) + 1;
    println!("phase {phase}");
    unsafe {
        match phase {
            1 => call_null(),
            2 => {
                throw_cpp();
                throw_cpp();
            }
            3 => spawn(busy),
            4 => {
                (0..20).for_each(|_| spawn(short));
                watched_calls();
            }
            5 => {
                let user32 = wide("user32.dll");
                let target = GetProcAddress(GetModuleHandleW(user32.as_ptr()), c"GetCursorPos".as_ptr().cast()).map_or(0, |f| f as usize);
                let mut jmp = [0xFFu8, 0x25, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
                jmp[6..].copy_from_slice(&(busy as *const () as u64).to_le_bytes());
                patch(target as *mut u8, &jmp);
                let own = throw_cpp as *const () as *mut u8;
                let rel = (short as *const () as isize - (own as isize + 5)) as i32;
                let mut e9 = [0xE9u8, 0, 0, 0, 0];
                e9[1..].copy_from_slice(&rel.to_le_bytes());
                patch(own, &e9);
                report_to_sdk(own);
            }
            6 => Sleep(2500),
            7 => ORIG_PROC.store(SetWindowLongPtrW(h, GWLP_WNDPROC, subclass as *const () as isize), Relaxed),
            8 => {
                SetWindowLongPtrW(h, GWLP_WNDPROC, ORIG_PROC.load(Relaxed));
            }
            9 => {
                if std::env::var_os("PANICBOX_CRASH").is_some() {
                    core::ptr::write_volatile(black_box(8usize) as *mut i32, 1);
                }
                PostQuitMessage(0);
            }
            _ => {}
        }
    }
    0
}

fn main() {
    unsafe {
        // No Windows Error Reporting dialog when the crash scenario ends the process.
        windows_sys::Win32::System::Diagnostics::Debug::SetErrorMode(
            windows_sys::Win32::System::Diagnostics::Debug::SEM_FAILCRITICALERRORS
                | windows_sys::Win32::System::Diagnostics::Debug::SEM_NOGPFAULTERRORBOX,
        );
        if std::env::var_os("PANICBOX_HARNESS_WATCH").is_some() {
            add_watch_to_ini();
        }
        let asi = wide("Panicbox.asi");
        if LoadLibraryW(asi.as_ptr()).is_null() {
            eprintln!("load failed: {}", std::io::Error::last_os_error());
            std::process::exit(1);
        }
        AddVectoredExceptionHandler(0, Some(recover));
        let class = wide("PanicboxTestWnd");
        let title = wide("Panicbox harness");
        let mut wc: WNDCLASSW = core::mem::zeroed();
        wc.lpfnWndProc = Some(wnd_proc);
        wc.hInstance = GetModuleHandleW(core::ptr::null());
        wc.lpszClassName = class.as_ptr();
        RegisterClassW(&wc);
        // Visible (the plugin only tracks visible windows) but never activated, so it does not take keyboard or mouse
        // focus from whatever the user is doing while the harness runs.
        let h = CreateWindowExW(
            WS_EX_NOACTIVATE,
            class.as_ptr(),
            title.as_ptr(),
            WS_OVERLAPPEDWINDOW,
            0,
            0,
            400,
            300,
            core::ptr::null_mut(),
            core::ptr::null_mut(),
            wc.hInstance,
            core::ptr::null(),
        );
        ShowWindow(h, SW_SHOWNOACTIVATE);
        SetTimer(h, 1, 2500, None);
        let mut m: MSG = core::mem::zeroed();
        while GetMessageW(&mut m, core::ptr::null_mut(), 0, 0) > 0 {
            TranslateMessage(&m);
            DispatchMessageW(&m);
        }
        windows_sys::Win32::UI::WindowsAndMessaging::DestroyWindow(h);
        // Let the plugin's worker drain and log before exit.
        Sleep(1500);
        if std::env::var_os("PANICBOX_TERMINATE").is_some() {
            TerminateProcess(GetCurrentProcess(), 0);
        }
    }
}
