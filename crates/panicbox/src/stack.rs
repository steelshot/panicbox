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

//! x64 stack unwinding and thread inspection. Nothing here allocates.

use crate::addr::{anon_owner, export_within, fmt_addr, mod_of};
use crate::ffi;
use crate::text::{FixedStr, Sb, Wide};
use crate::wr;
use core::ffi::c_void;
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
use windows_sys::Win32::System::Diagnostics::Debug::{
    CONTEXT, CONTEXT_FULL_AMD64, GetThreadContext, RtlLookupFunctionEntry, RtlVirtualUnwind,
};
use windows_sys::Win32::System::Threading::{
    GetCurrentThreadId, GetCurrentThreadStackLimits, GetThreadId, OpenThread, ResumeThread, SuspendThread, THREAD_GET_CONTEXT,
    THREAD_QUERY_INFORMATION, THREAD_SUSPEND_RESUME,
};

/// `CONTEXT` with the 16-byte alignment that `RtlCaptureContext`, `GetThreadContext` and `RtlVirtualUnwind` require.
/// The `windows-sys` definition does not carry it, so a plain local can be misaligned.
#[repr(C, align(16))]
#[derive(Clone, Copy)]
pub struct AlignedContext(pub CONTEXT);

impl AlignedContext {
    pub fn zeroed() -> Self {
        // SAFETY: CONTEXT is plain data; all-zero is valid.
        unsafe { core::mem::zeroed() }
    }
}

/// Unwinds with the x64 unwind tables. Frames without unwind info are treated as leaf (return address at `[rsp]`),
/// which is also what makes a call through a null pointer resolve to its caller.
pub fn walk(c0: &CONTEXT, lo: usize, hi: usize, out: &mut [usize]) -> usize {
    let mut ac = AlignedContext(*c0);
    let c = &mut ac.0;
    let mut n = 0;
    while n < out.len() {
        let pc = c.Rip;
        out[n] = pc as usize;
        n += 1;
        let sp = c.Rsp as usize;
        if sp < lo || sp + 8 > hi || sp & 7 != 0 {
            break;
        }
        unsafe {
            let mut image_base = 0u64;
            let f = if pc != 0 { RtlLookupFunctionEntry(pc, &mut image_base, core::ptr::null_mut()) } else { core::ptr::null_mut() };
            if f.is_null() {
                c.Rip = *(sp as *const u64);
                c.Rsp += 8;
            } else {
                let mut handler_data: *mut c_void = core::ptr::null_mut();
                let mut frame = 0u64;
                RtlVirtualUnwind(0, image_base, pc, f, c, &mut handler_data, &mut frame, core::ptr::null_mut());
            }
        }
        if c.Rip == 0 {
            break;
        }
    }
    n
}

pub fn current_stack_bounds() -> (usize, usize) {
    let (mut lo, mut hi) = (0usize, 0usize);
    unsafe { GetCurrentThreadStackLimits(&mut lo, &mut hi) };
    (lo, hi)
}

#[repr(C)]
struct ThreadBasicInformation {
    exit_status: i32,
    teb: *mut c_void,
    client_id: [usize; 2],
    affinity: usize,
    priority: i32,
    base_priority: i32,
}

fn thread_stack_base(h: HANDLE) -> Option<usize> {
    unsafe {
        let mut tbi: ThreadBasicInformation = core::mem::zeroed();
        if ffi::nt_query_information_thread(h, 0, (&raw mut tbi).cast(), size_of::<ThreadBasicInformation>() as u32) < 0
            || tbi.teb.is_null()
        {
            return None;
        }
        // NT_TIB.StackBase
        Some(*(tbi.teb as *const usize).add(1))
    }
}

pub fn thread_start(h: HANDLE) -> usize {
    let mut s = 0usize;
    // ThreadQuerySetWin32StartAddress
    ffi::nt_query_information_thread(h, 9, (&raw mut s).cast(), size_of::<usize>() as u32);
    s
}

pub fn thread_name(h: HANDLE) -> FixedStr<128> {
    let mut w = [0u16; 128];
    let mut s = FixedStr::new();
    if ffi::thread_description(h, &mut w) {
        wr!(s, "{}", Wide(&w));
    }
    s
}

/// Suspends a thread only long enough to copy its context and unwind; nothing in between allocates or logs.
pub fn sample_thread(tid: u32, frames: &mut [usize]) -> usize {
    if tid == 0 || tid == unsafe { GetCurrentThreadId() } {
        return 0;
    }
    unsafe {
        let th = OpenThread(THREAD_SUSPEND_RESUME | THREAD_GET_CONTEXT | THREAD_QUERY_INFORMATION, 0, tid);
        if th.is_null() {
            return 0;
        }
        let mut n = 0;
        if let Some(hi) = thread_stack_base(th)
            && SuspendThread(th) != u32::MAX
        {
            let mut ac = AlignedContext::zeroed();
            ac.0.ContextFlags = CONTEXT_FULL_AMD64;
            if GetThreadContext(th, &mut ac.0) != 0 {
                n = walk(&ac.0, ac.0.Rsp as usize, hi, frames);
            }
            ResumeThread(th);
        }
        CloseHandle(th);
        n
    }
}

/// Beyond this distance an export name says little about a mod's own code (mods often export only an entry point).
const MOD_EXPORT_REACH: usize = 0x2000;

/// One `#NN module+0xoff  (near Export+0xNN)` line per frame; private memory reached through a known hook chain is
/// labelled with the module that owns the hook.
pub fn fmt_frames(sb: &mut Sb<'_>, frames: &[usize], indent: &str) {
    for (i, &f) in frames.iter().enumerate() {
        wr!(sb, "\r\n{indent}#{i:02} {}", fmt_addr(f));
        let Some(m) = mod_of(f) else { continue };
        if m.name.as_str().starts_with("anon@") {
            if let Some(o) = anon_owner(m.base) {
                wr!(sb, "  (hook code of {o})");
            }
        } else if let Some(e) = export_within(m.base, f, if m.system { usize::MAX } else { MOD_EXPORT_REACH }) {
            wr!(sb, "  ({e})");
        }
    }
}

pub fn describe_thread(sb: &mut Sb<'_>, h: HANDLE) {
    let name = thread_name(h);
    wr!(sb, "\r\n  thread {} start={}", unsafe { GetThreadId(h) }, fmt_addr(thread_start(h)));
    if !name.is_empty() {
        wr!(sb, " name=\"{name}\"");
    }
}
