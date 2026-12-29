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

//! Memory-protection watch (dev profile). One detour on `NtProtectVirtualMemory` serves two opt-in features:
//!
//! - `[Protect] WatchModules`: every protection change that touches a watched module, with the calling thread and
//!   stack.
//! - `[Detours] ExecAlloc`: private memory being made executable (handled in `calls`).
//!
//! Catches `VirtualProtect(Ex)` and direct `NtProtectVirtualMemory` callers; raw syscalls bypass it.

use crate::mem::prot_name;
use crate::stack::{describe_thread, fmt_frames};
use crate::state::cfg;
use crate::sync::Racy;
use crate::text::{FixedStr, Sb, Wide, wide_eq_ignore_case};
use crate::{calls, detour, ffi, jsonl, log, wr};
use core::ffi::c_void;
use core::sync::atomic::{AtomicI32, AtomicUsize, Ordering::*};
use windows_sys::Win32::Foundation::{GetLastError, HANDLE, SetLastError};
use windows_sys::Win32::System::ProcessStatus::{EnumProcessModules, GetModuleBaseNameW, GetModuleInformation, MODULEINFO};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetCurrentProcessId, GetCurrentThread, GetProcessId};

type NtProtectVirtualMemory = unsafe extern "system" fn(HANDLE, *mut *mut c_void, *mut usize, u32, *mut u32) -> i32;

static ORIG: AtomicUsize = AtomicUsize::new(0);
static LOGGED: AtomicI32 = AtomicI32::new(0);

#[derive(Clone, Copy)]
struct Range {
    lo: usize,
    hi: usize,
    name: FixedStr<64>,
}
const MAX_RANGES: usize = 8;
/// Appended under the loader lock (load notifications and install are serialized by it); published via `NRANGES`.
static RANGES: Racy<[Range; MAX_RANGES]> = Racy::new([Range { lo: 0, hi: 0, name: FixedStr::new() }; MAX_RANGES]);
static NRANGES: AtomicUsize = AtomicUsize::new(0);

/// Loader notification: starts watching `base_name` if configured. Allocation-free.
pub fn on_module_load(base_name: &[u16], base: usize, size: usize) {
    if ORIG.load(Relaxed) == 0 || !cfg().protect_watch.iter().any(|w| wide_eq_ignore_case(base_name, w)) {
        return;
    }
    let i = NRANGES.load(Acquire);
    if i >= MAX_RANGES {
        return;
    }
    let r = unsafe { &mut (*RANGES.get())[i] };
    r.lo = base;
    r.hi = base + size;
    r.name = FixedStr::new();
    wr!(r.name, "{}", Wide(base_name));
    NRANGES.store(i + 1, Release);
    log!("protect watch: {} at {:X}..{:X}", r.name, r.lo, r.hi);
}

unsafe extern "system" fn hook(proc: HANDLE, base: *mut *mut c_void, size: *mut usize, new: u32, old: *mut u32) -> i32 {
    unsafe {
        let lo = if base.is_null() { 0 } else { *base as usize };
        let sz = if size.is_null() { 0 } else { *size };
        let orig = core::mem::transmute::<usize, NtProtectVirtualMemory>(ORIG.load(Relaxed));
        let st = orig(proc, base, size, new, old);
        if detour::guarded() {
            return st;
        }
        let err = GetLastError();
        let was = if st >= 0 && !old.is_null() { *old } else { 0 };
        calls::on_protect(proc, lo, sz, new, was, st);
        watch(proc, lo, sz, new, was, st);
        SetLastError(err);
        st
    }
}

fn watch(proc: HANDLE, lo: usize, sz: usize, new: u32, old: u32, st: i32) {
    let nr = NRANGES.load(Acquire);
    if nr == 0 {
        return;
    }
    let hi_req = lo + sz.max(1);
    let ranges = unsafe { &(&*RANGES.get())[..nr] };
    let Some(r) = ranges.iter().find(|r| lo < r.hi && hi_req > r.lo) else { return };
    if proc != unsafe { GetCurrentProcess() } && unsafe { GetProcessId(proc) != GetCurrentProcessId() } {
        return;
    }
    let serial = LOGGED.fetch_add(1, Relaxed) + 1;
    let limit = cfg().protect_log_limit;
    if serial > limit {
        if serial == limit + 1 {
            log!("protect watch: log limit ({limit}) reached");
        }
        return;
    }
    let _g = detour::enter();
    let mut buf = [0u8; 6144];
    let mut sb = Sb::new(&mut buf);
    let was = if old != 0 { prot_name(old) } else { FixedStr::new() };
    wr!(
        sb,
        "PROTECT #{serial} {}+0x{:X} size 0x{sz:X} -> {} (was {}) status 0x{:08X}",
        r.name,
        lo.wrapping_sub(r.lo),
        prot_name(new),
        if was.is_empty() { "?" } else { was.as_str() },
        st as u32
    );
    describe_thread(&mut sb, unsafe { GetCurrentThread() });
    let mut fr = [0usize; 16];
    let n = calls::caller_frames(&mut fr);
    wr!(sb, "\r\n  caller:");
    fmt_frames(&mut sb, &fr[..n], "    ");
    log::block(sb.bytes());
    let mut e = jsonl::begin(&mut buf, "protect");
    e.str("module", r.name)
        .hex("offset", lo.wrapping_sub(r.lo) as u64)
        .hex("size", sz as u64)
        .str("new", prot_name(new))
        .str("old", if was.is_empty() { "?" } else { was.as_str() })
        .hex("status", u64::from(st as u32))
        .frames("caller", &fr[..n]);
    e.emit();
}

/// Runs during attach when `[Protect] WatchModules` or `[Detours] ExecAlloc` is set.
pub fn install() {
    if cfg().protect_watch.is_empty() && !cfg().detour_exec {
        return;
    }
    let target = ffi::proc_addr(ffi::NTDLL, b"NtProtectVirtualMemory\0");
    match detour::install(target, hook as *const () as usize, &ORIG) {
        Ok(()) => {}
        Err(e) => {
            log!("protect watch: NtProtectVirtualMemory not detoured: {e}");
            return;
        }
    }
    if cfg().protect_watch.is_empty() {
        log!("protect watch: NtProtectVirtualMemory redirected (for ExecAlloc)");
        return;
    }
    log!("protect watch: NtProtectVirtualMemory redirected; watching {}", cfg().protect_watch.join(","));
    unsafe {
        let mut mods = [core::ptr::null_mut(); 1024];
        let mut need = 0u32;
        if EnumProcessModules(GetCurrentProcess(), mods.as_mut_ptr(), (mods.len() * 8) as u32, &mut need) != 0 {
            for &m in mods.iter().take((need as usize / 8).min(mods.len())) {
                let mut nm = [0u16; 260];
                let mut mi: MODULEINFO = core::mem::zeroed();
                let l = GetModuleBaseNameW(GetCurrentProcess(), m, nm.as_mut_ptr(), 260) as usize;
                if l > 0 && GetModuleInformation(GetCurrentProcess(), m, &mut mi, size_of::<MODULEINFO>() as u32) != 0 {
                    on_module_load(&nm[..l], mi.lpBaseOfDll as usize, mi.SizeOfImage as usize);
                }
            }
        }
    }
}
