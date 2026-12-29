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

//! Hardware watchpoints (dev profile, `[Watch] Addresses`): up to four addresses in the debug registers of every
//! thread. A hit raises `EXCEPTION_SINGLE_STEP`; the vectored handler logs the instruction and stack and resumes, so
//! the game never sees the exception.
//!
//! Conflicts with anything else using the debug registers (debuggers, hardware-breakpoint hooks); Panicbox logs when it
//! overwrites registers that were already in use.

use crate::addr::fmt_addr;
use crate::config::WatchKind;
use crate::stack::{AlignedContext, current_stack_bounds, describe_thread, fmt_frames, walk};
use crate::state::cfg;
use crate::text::{FixedStr, Sb, to_wide, wide_eq_ignore_case};
use crate::{detour, jsonl, log, wr};
use core::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicUsize, Ordering::*};
use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
use windows_sys::Win32::System::Diagnostics::Debug::{
    CONTEXT, CONTEXT_DEBUG_REGISTERS_AMD64, EXCEPTION_POINTERS, GetThreadContext, SetThreadContext,
};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Threading::{
    GetCurrentProcessId, GetCurrentThread, GetCurrentThreadId, OpenThread, ResumeThread, SuspendThread, THREAD_GET_CONTEXT,
    THREAD_SET_CONTEXT, THREAD_SUSPEND_RESUME,
};

const SLOTS: usize = 4;
/// Resolved address per slot (0 = not resolved or unusable).
static ADDR: [AtomicUsize; SLOTS] = [const { AtomicUsize::new(0) }; SLOTS];
/// DR7 value applied to every thread; 0 when nothing is armed.
static DR7: AtomicUsize = AtomicUsize::new(0);
static DIRTY: AtomicBool = AtomicBool::new(false);
static LOGGED: AtomicI32 = AtomicI32::new(0);
static HITS: [AtomicU32; SLOTS] = [const { AtomicU32::new(0) }; SLOTS];

fn kind_name(k: WatchKind) -> &'static str {
    match k {
        WatchKind::Write => "write",
        WatchKind::ReadWrite => "read/write",
        WatchKind::Execute => "execute",
    }
}

fn dr7_bits(i: usize, len: u8, kind: WatchKind) -> usize {
    let rw = match kind {
        WatchKind::Execute => 0,
        WatchKind::Write => 1,
        WatchKind::ReadWrite => 3,
    };
    let ln = match len {
        2 => 1,
        8 => 2,
        4 => 3,
        _ => 0,
    };
    (1 << (2 * i)) | (rw << (16 + 4 * i)) | (ln << (18 + 4 * i))
}

/// Resolves a slot against a module base. Returns whether the slot became armed.
fn resolve(i: usize, base: usize) -> bool {
    let w = &cfg().watches[i];
    let a = base + w.offset;
    if !a.is_multiple_of(usize::from(w.len)) {
        log!("watch: {}+0x{:X} is not aligned to its length ({}); skipped", w.module, w.offset, w.len);
        return false;
    }
    ADDR[i].store(a, Release);
    let dr7 = (0..cfg().watches.len()).filter(|&j| ADDR[j].load(Acquire) != 0).fold(0, |acc, j| {
        let w = &cfg().watches[j];
        acc | dr7_bits(j, w.len, w.kind)
    });
    DR7.store(dr7, Release);
    DIRTY.store(true, Release);
    log!("watch: {}+0x{:X} ({} bytes, {}) armed at {a:X}", w.module, w.offset, w.len, kind_name(w.kind));
    true
}

/// Worker start: resolves watches in modules that are already loaded.
pub fn start() {
    for (i, w) in cfg().watches.iter().enumerate() {
        let name = to_wide(&w.module);
        let base = unsafe { GetModuleHandleW(name.as_ptr()) } as usize;
        if base == 0 {
            log!("watch: {} is not loaded yet; {}+0x{:X} will be armed when it loads", w.module, w.module, w.offset);
        } else {
            resolve(i, base);
        }
    }
    poll();
}

/// Loader notification. Only records the address; the worker applies it (debug registers are not touched under the
/// loader lock).
pub fn on_module_load(base_name: &[u16], base: usize) {
    for (i, w) in cfg().watches.iter().enumerate() {
        if ADDR[i].load(Acquire) == 0 && wide_eq_ignore_case(base_name, &w.module) {
            resolve(i, base);
        }
    }
}

fn fill(c: &mut CONTEXT) {
    c.Dr0 = ADDR[0].load(Acquire) as u64;
    c.Dr1 = ADDR[1].load(Acquire) as u64;
    c.Dr2 = ADDR[2].load(Acquire) as u64;
    c.Dr3 = ADDR[3].load(Acquire) as u64;
    c.Dr6 = 0;
    c.Dr7 = DR7.load(Acquire) as u64;
}

/// `DLL_THREAD_ATTACH`: new threads start with clear debug registers.
pub fn on_thread_attach() {
    if DR7.load(Acquire) == 0 {
        return;
    }
    let mut ac = AlignedContext::zeroed();
    ac.0.ContextFlags = CONTEXT_DEBUG_REGISTERS_AMD64;
    fill(&mut ac.0);
    unsafe { SetThreadContext(GetCurrentThread(), &ac.0) };
}

/// Worker tick: applies changed watchpoints to every thread.
pub fn poll() {
    if !DIRTY.swap(false, AcqRel) {
        return;
    }
    let ours = DR7.load(Acquire) as u64;
    let me = unsafe { GetCurrentThreadId() };
    let pid = unsafe { GetCurrentProcessId() };
    let (mut applied, mut failed, mut foreign) = (0u32, 0u32, 0u32);
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0);
        if snap == INVALID_HANDLE_VALUE {
            return;
        }
        let mut te: THREADENTRY32 = core::mem::zeroed();
        te.dwSize = size_of::<THREADENTRY32>() as u32;
        let mut ok = Thread32First(snap, &mut te);
        while ok != 0 {
            if te.th32OwnerProcessID == pid {
                let mut ac = AlignedContext::zeroed();
                ac.0.ContextFlags = CONTEXT_DEBUG_REGISTERS_AMD64;
                if te.th32ThreadID == me {
                    fill(&mut ac.0);
                    if SetThreadContext(GetCurrentThread(), &ac.0) != 0 { applied += 1 } else { failed += 1 }
                } else {
                    let h = OpenThread(THREAD_SUSPEND_RESUME | THREAD_GET_CONTEXT | THREAD_SET_CONTEXT, 0, te.th32ThreadID);
                    if h.is_null() {
                        failed += 1;
                    } else {
                        // Nothing that can take a lock (logging, allocation) while the thread is suspended.
                        if SuspendThread(h) != u32::MAX {
                            if GetThreadContext(h, &mut ac.0) != 0 {
                                let prev = ac.0.Dr7 & 0xFF;
                                if prev != 0 && prev & !(ours & 0xFF) != 0 {
                                    foreign += 1;
                                }
                                fill(&mut ac.0);
                                ac.0.ContextFlags = CONTEXT_DEBUG_REGISTERS_AMD64;
                                if SetThreadContext(h, &ac.0) != 0 { applied += 1 } else { failed += 1 }
                            } else {
                                failed += 1;
                            }
                            ResumeThread(h);
                        } else {
                            failed += 1;
                        }
                        CloseHandle(h);
                    }
                }
            }
            ok = Thread32Next(snap, &mut te);
        }
        CloseHandle(snap);
    }
    log!("watch: debug registers set on {applied} threads ({failed} failed)");
    if foreign > 0 {
        log!("watch: {foreign} threads already had debug registers in use (debugger or hardware-breakpoint hook); overwritten");
    }
}

/// Vectored handler, before anything else: claims single-step exceptions raised by Panicbox's watchpoints.
pub fn on_single_step(ep: &EXCEPTION_POINTERS) -> bool {
    if DR7.load(Relaxed) == 0 {
        return false;
    }
    let c = unsafe { &mut *ep.ContextRecord };
    let mut hit = usize::MAX;
    for i in 0..SLOTS {
        let a = ADDR[i].load(Relaxed);
        let dr = [c.Dr0, c.Dr1, c.Dr2, c.Dr3][i] as usize;
        if a != 0 && c.Dr6 & (1 << i) != 0 && dr == a {
            hit = i;
            break;
        }
    }
    if hit == usize::MAX {
        return false;
    }
    let w = &cfg().watches[hit];
    if w.kind == WatchKind::Execute {
        // Resume flag: re-executing the instruction does not trigger the breakpoint again.
        c.EFlags |= 0x10000;
    }
    c.Dr6 = 0;
    if !detour::guarded() {
        log_hit(hit, c);
    }
    true
}

fn log_hit(i: usize, c: &CONTEXT) {
    HITS[i].fetch_add(1, Relaxed);
    let serial = LOGGED.fetch_add(1, Relaxed) + 1;
    let limit = cfg().watch_log_limit;
    if serial > limit {
        if serial == limit + 1 {
            log!("watch: log limit ({limit}) reached");
        }
        return;
    }
    let _g = detour::enter();
    let w = &cfg().watches[i];
    let a = ADDR[i].load(Relaxed);
    let rip = c.Rip as usize;
    let mut spec = FixedStr::<128>::new();
    wr!(spec, "{}+0x{:X}", w.module, w.offset);
    let value = match (w.kind, w.len) {
        (WatchKind::Execute, _) => None,
        (_, 1) => Some(u64::from(unsafe { core::ptr::read_volatile(a as *const u8) })),
        (_, 2) => Some(u64::from(unsafe { core::ptr::read_volatile(a as *const u16) })),
        (_, 4) => Some(u64::from(unsafe { core::ptr::read_volatile(a as *const u32) })),
        _ => Some(unsafe { core::ptr::read_volatile(a as *const u64) }),
    };
    let (_, hi) = current_stack_bounds();
    let mut fr = [0usize; 16];
    let n = walk(c, c.Rsp as usize, hi, &mut fr);
    let mut buf = [0u8; 6144];
    let mut sb = Sb::new(&mut buf);
    match value {
        Some(v) => wr!(sb, "WATCH #{serial} {spec} {} hit, next instruction {}, value now 0x{v:X}", kind_name(w.kind), fmt_addr(rip)),
        None => wr!(sb, "WATCH #{serial} {spec} executed at {}", fmt_addr(rip)),
    }
    describe_thread(&mut sb, unsafe { GetCurrentThread() });
    wr!(sb, "\r\n  stack:");
    fmt_frames(&mut sb, &fr[..n], "    ");
    log::block(sb.bytes());
    let mut e = jsonl::begin(&mut buf, "watch_hit");
    e.str("watch", spec).str("kind", kind_name(w.kind)).addr("at", rip);
    if let Some(v) = value {
        e.hex("value", v);
    }
    e.frames("caller", &fr[..n]).emit();
}
