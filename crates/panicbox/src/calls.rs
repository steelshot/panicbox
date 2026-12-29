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

//! Watched calls (dev profile, `[Detours]`): who creates executable memory, subclasses windows, or installs crash and
//! exception handlers. Each hook calls the original first, then logs the call with the calling stack, so the logging
//! cannot change what the call does.

use crate::addr::{fmt_addr, mod_of};
use crate::mem::{prot_name, query};
use crate::stack::{AlignedContext, current_stack_bounds, describe_thread, fmt_frames, walk};
use crate::state::cfg;
use crate::text::Sb;
use crate::{detour, ffi, jsonl, log, wr};
use core::ffi::c_void;
use core::sync::atomic::{AtomicI32, AtomicUsize, Ordering::Relaxed};
use windows_sys::Win32::Foundation::HANDLE;
use windows_sys::Win32::System::Diagnostics::Debug::RtlCaptureContext;
use windows_sys::Win32::System::Memory::{MEM_PRIVATE, PAGE_EXECUTE, PAGE_EXECUTE_READ, PAGE_EXECUTE_READWRITE, PAGE_EXECUTE_WRITECOPY};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetCurrentProcessId, GetCurrentThread, GetProcessId};

static SELF_BASE: AtomicUsize = AtomicUsize::new(0);
static LOGGED: AtomicI32 = AtomicI32::new(0);

static ORIG_ALLOC: AtomicUsize = AtomicUsize::new(0);
static ORIG_SETWLP: AtomicUsize = AtomicUsize::new(0);
static ORIG_UEF: AtomicUsize = AtomicUsize::new(0);
static ORIG_VEH: AtomicUsize = AtomicUsize::new(0);

pub fn is_exec_protection(p: u32) -> bool {
    p & (PAGE_EXECUTE | PAGE_EXECUTE_READ | PAGE_EXECUTE_READWRITE | PAGE_EXECUTE_WRITECOPY) != 0
}

fn is_current_process(h: HANDLE) -> bool {
    h == unsafe { GetCurrentProcess() } || unsafe { GetProcessId(h) == GetCurrentProcessId() }
}

/// The calling stack, starting at the first frame outside Panicbox.
pub fn caller_frames(out: &mut [usize; 16]) -> usize {
    let mut ac = AlignedContext::zeroed();
    unsafe { RtlCaptureContext(&mut ac.0) };
    let (_, hi) = current_stack_bounds();
    let mut fr = [0usize; 24];
    let n = walk(&ac.0, ac.0.Rsp as usize, hi, &mut fr);
    let me = SELF_BASE.load(Relaxed);
    let skip = fr[..n].iter().position(|&f| mod_of(f).is_none_or(|m| m.base != me)).unwrap_or(n);
    let k = (n - skip).min(out.len());
    out[..k].copy_from_slice(&fr[skip..skip + k]);
    k
}

/// Logs one watched call: a text block with the calling stack and a JSONL event whose fields `fields` adds.
pub fn report(ev: &str, title: core::fmt::Arguments<'_>, fields: impl FnOnce(&mut jsonl::Ev<'_>)) {
    let serial = LOGGED.fetch_add(1, Relaxed) + 1;
    let limit = cfg().detour_log_limit;
    if serial > limit {
        if serial == limit + 1 {
            log!("watched calls: log limit ({limit}) reached");
        }
        return;
    }
    let _g = detour::enter();
    let mut fr = [0usize; 16];
    let n = caller_frames(&mut fr);
    let mut buf = [0u8; 6144];
    let mut sb = Sb::new(&mut buf);
    wr!(sb, "CALL {title}");
    describe_thread(&mut sb, unsafe { GetCurrentThread() });
    wr!(sb, "\r\n  caller:");
    fmt_frames(&mut sb, &fr[..n], "    ");
    log::block(sb.bytes());
    let mut e = jsonl::begin(&mut buf, ev);
    fields(&mut e);
    e.frames("caller", &fr[..n]).emit();
}

/// Called by the `NtProtectVirtualMemory` hook: executable protection applied to non-image memory.
pub fn on_protect(proc: HANDLE, lo: usize, size: usize, new: u32, old: u32, status: i32) {
    if !cfg().detour_exec || status < 0 || !is_exec_protection(new) || is_exec_protection(old) || !is_current_process(proc) {
        return;
    }
    if !query(lo).is_some_and(|m| m.Type == MEM_PRIVATE) {
        return;
    }
    report(
        "exec_alloc",
        format_args!("VirtualProtect made private memory executable: {lo:X} size 0x{size:X} -> {}", prot_name(new)),
        |e| {
            e.str("via", "protect").hex("base", lo as u64).int("size", size as u64).str("protection", prot_name(new));
        },
    );
}

type NtAllocateVirtualMemory = unsafe extern "system" fn(HANDLE, *mut *mut c_void, usize, *mut usize, u32, u32) -> i32;

unsafe extern "system" fn alloc_hook(proc: HANDLE, base: *mut *mut c_void, zero: usize, size: *mut usize, kind: u32, prot: u32) -> i32 {
    let orig = unsafe { core::mem::transmute::<usize, NtAllocateVirtualMemory>(ORIG_ALLOC.load(Relaxed)) };
    let st = unsafe { orig(proc, base, zero, size, kind, prot) };
    if st >= 0 && is_exec_protection(prot) && !detour::guarded() && is_current_process(proc) {
        let (b, s) = unsafe { (if base.is_null() { 0 } else { *base as usize }, if size.is_null() { 0 } else { *size }) };
        report("exec_alloc", format_args!("VirtualAlloc with execute rights: {b:X} size 0x{s:X} {}", prot_name(prot)), |e| {
            e.str("via", "alloc").hex("base", b as u64).int("size", s as u64).str("protection", prot_name(prot));
        });
    }
    st
}

type NtUserSetWindowLongPtr = unsafe extern "system" fn(*mut c_void, i32, isize, i32) -> isize;
const GWLP_WNDPROC: i32 = -4;

unsafe extern "system" fn setwlp_hook(hwnd: *mut c_void, index: i32, value: isize, ansi: i32) -> isize {
    let orig = unsafe { core::mem::transmute::<usize, NtUserSetWindowLongPtr>(ORIG_SETWLP.load(Relaxed)) };
    let prev = unsafe { orig(hwnd, index, value, ansi) };
    if index == GWLP_WNDPROC && !detour::guarded() {
        report(
            "wndproc_set",
            format_args!("SetWindowLongPtr(GWLP_WNDPROC) hwnd={hwnd:p}: {} -> {}", fmt_addr(prev as usize), fmt_addr(value as usize)),
            |e| {
                e.hex("hwnd", hwnd as u64).addr("proc", value as usize).addr("previous", prev as usize);
            },
        );
    }
    prev
}

type SetUef = unsafe extern "system" fn(usize) -> usize;

unsafe extern "system" fn uef_hook(filter: usize) -> usize {
    let orig = unsafe { core::mem::transmute::<usize, SetUef>(ORIG_UEF.load(Relaxed)) };
    let prev = unsafe { orig(filter) };
    if !detour::guarded() {
        report("uef_set", format_args!("SetUnhandledExceptionFilter({}) replacing {}", fmt_addr(filter), fmt_addr(prev)), |e| {
            e.addr("filter", filter).addr("previous", prev);
        });
    }
    prev
}

type AddVeh = unsafe extern "system" fn(u32, usize) -> *mut c_void;

unsafe extern "system" fn veh_hook(first: u32, handler: usize) -> *mut c_void {
    let orig = unsafe { core::mem::transmute::<usize, AddVeh>(ORIG_VEH.load(Relaxed)) };
    let cookie = unsafe { orig(first, handler) };
    if !detour::guarded() {
        report(
            "veh_add",
            format_args!("AddVectoredExceptionHandler({}, {})", if first != 0 { "first" } else { "last" }, fmt_addr(handler)),
            |e| {
                e.addr("handler", handler).bool("first", first != 0);
            },
        );
    }
    cookie
}

fn hook(name: &str, module: &str, export: &[u8], hook: usize, orig: &AtomicUsize) {
    let m = crate::text::to_wide(module);
    let target = ffi::proc_addr(&m, export);
    match detour::install(target, hook, orig) {
        Ok(()) => {
            log!("watched calls: {name} detoured at {}", fmt_addr(target));
        }
        Err(e) => log!("watched calls: {name} not detoured: {e}"),
    }
}

/// Runs during attach, after the exception handlers are installed (so Panicbox's own registrations are not logged).
pub fn install(self_base: usize) {
    SELF_BASE.store(self_base, Relaxed);
    let c = cfg();
    if c.detour_exec {
        hook("NtAllocateVirtualMemory", "ntdll.dll", b"NtAllocateVirtualMemory\0", alloc_hook as *const () as usize, &ORIG_ALLOC);
    }
    if c.detour_wndproc {
        hook("NtUserSetWindowLongPtr", "win32u.dll", b"NtUserSetWindowLongPtr\0", setwlp_hook as *const () as usize, &ORIG_SETWLP);
    }
    if c.detour_uef {
        hook("SetUnhandledExceptionFilter", "kernelbase.dll", b"SetUnhandledExceptionFilter\0", uef_hook as *const () as usize, &ORIG_UEF);
    }
    if c.detour_veh {
        hook("RtlAddVectoredExceptionHandler", "ntdll.dll", b"RtlAddVectoredExceptionHandler\0", veh_hook as *const () as usize, &ORIG_VEH);
    }
}
