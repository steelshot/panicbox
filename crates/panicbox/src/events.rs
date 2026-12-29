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

//! Loader and thread notifications. They arrive under the loader lock, so they only copy into a fixed ring; the
//! worker thread formats them later.

use crate::addr::{fmt_addr, mod_of};
use crate::modules::describe_module;
use crate::stack::{fmt_frames, thread_start};
use crate::sync::{Racy, SrwCell};
use crate::text::{Sb, Wide, wide_file_name};
use crate::{jsonl, log, protect, wr};
use core::ffi::c_void;
use core::sync::atomic::{AtomicI32, Ordering::Relaxed};
use windows_sys::Win32::System::Diagnostics::Debug::RtlCaptureStackBackTrace;
use windows_sys::Win32::System::Threading::{GetCurrentThread, GetCurrentThreadId};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Load,
    Unload,
    ThreadAttach,
    ThreadDetach,
}

#[derive(Clone, Copy)]
struct Ev {
    kind: Kind,
    tid: u32,
    a: usize,
    b: usize,
    name: [u16; 96],
    stack: [usize; 14],
    nstack: usize,
}

impl Ev {
    const EMPTY: Ev = Ev { kind: Kind::Load, tid: 0, a: 0, b: 0, name: [0; 96], stack: [0; 14], nstack: 0 };
}

const RING: usize = 4096;

struct Ring {
    ev: [Ev; RING],
    n: usize,
    dropped: u32,
}

static RING_BUF: SrwCell<Ring> = SrwCell::new(Ring { ev: [Ev::EMPTY; RING], n: 0, dropped: 0 });
/// Worker-thread-only copy of the ring.
static DRAIN: Racy<[Ev; RING]> = Racy::new([Ev::EMPTY; RING]);

pub static THREAD_ATTACH: AtomicI32 = AtomicI32::new(0);
pub static THREAD_DETACH: AtomicI32 = AtomicI32::new(0);

fn push(e: &Ev) {
    RING_BUF.with(|r| {
        if r.n < RING {
            r.ev[r.n] = *e;
            r.n += 1;
        } else {
            r.dropped += 1;
        }
    });
}

#[repr(C)]
struct UnicodeString {
    length: u16,
    maximum_length: u16,
    buffer: *const u16,
}

#[repr(C)]
struct LdrNotifyData {
    flags: u32,
    full_name: *const UnicodeString,
    base_name: *const UnicodeString,
    base: *mut c_void,
    size: u32,
}

unsafe fn ustr<'a>(u: *const UnicodeString) -> &'a [u16] {
    unsafe {
        if u.is_null() || (*u).buffer.is_null() {
            return &[];
        }
        core::slice::from_raw_parts((*u).buffer, usize::from((*u).length) / 2)
    }
}

/// `LdrRegisterDllNotification` callback (reason 1 = loaded, 2 = unloaded).
unsafe extern "system" fn on_dll(reason: u32, d: *const LdrNotifyData, _ctx: *mut c_void) {
    unsafe {
        let d = &*d;
        if reason == 1 {
            protect::on_module_load(ustr(d.base_name), d.base as usize, d.size as usize);
            crate::watch::on_module_load(ustr(d.base_name), d.base as usize);
        }
        let mut e = Ev::EMPTY;
        e.kind = if reason == 1 { Kind::Load } else { Kind::Unload };
        e.tid = GetCurrentThreadId();
        e.a = d.base as usize;
        e.b = d.size as usize;
        let full = ustr(d.full_name);
        // Keep the tail of long paths: the file name matters most.
        let tail = &full[full.len().saturating_sub(95)..];
        e.name[..tail.len()].copy_from_slice(tail);
        e.nstack = usize::from(RtlCaptureStackBackTrace(1, 14, e.stack.as_mut_ptr().cast(), core::ptr::null_mut()));
        push(&e);
    }
}

pub fn register_dll_notifications() {
    type Register = unsafe extern "system" fn(
        u32,
        unsafe extern "system" fn(u32, *const LdrNotifyData, *mut c_void),
        *mut c_void,
        *mut *mut c_void,
    ) -> i32;
    let f = crate::ffi::proc_addr(crate::ffi::NTDLL, b"LdrRegisterDllNotification\0");
    if f != 0 {
        let mut cookie = core::ptr::null_mut();
        unsafe { core::mem::transmute::<usize, Register>(f)(0, on_dll, core::ptr::null_mut(), &mut cookie) };
    } else {
        log!("LdrRegisterDllNotification unavailable; module loads after start are not reported");
    }
}

/// Called from `DllMain` for `DLL_THREAD_ATTACH`/`DLL_THREAD_DETACH`.
pub fn on_thread(attach: bool) {
    let mut e = Ev::EMPTY;
    e.kind = if attach { Kind::ThreadAttach } else { Kind::ThreadDetach };
    e.tid = unsafe { GetCurrentThreadId() };
    e.a = thread_start(unsafe { GetCurrentThread() });
    (if attach { &THREAD_ATTACH } else { &THREAD_DETACH }).fetch_add(1, Relaxed);
    push(&e);
}

/// Worker thread: logs queued module loads and summarizes thread churn by start address.
pub fn drain() {
    // SAFETY: DRAIN is only touched by the worker thread.
    let local = unsafe { &mut *DRAIN.get() };
    let (n, dropped) = RING_BUF.with(|r| {
        local[..r.n].copy_from_slice(&r.ev[..r.n]);
        let out = (r.n, r.dropped);
        r.n = 0;
        r.dropped = 0;
        out
    });
    if dropped > 0 {
        log!("({dropped} loader/thread events dropped: ring full)");
    }
    let mut churn: [(usize, u32, u32); 64] = [(0, 0, 0); 64];
    let mut nch = 0;
    for e in &local[..n] {
        match e.kind {
            Kind::Load => {
                // Skip loader-internal frames: the interesting part is who called LoadLibrary.
                let mut fr = [0usize; 14];
                let mut k = 0;
                for &f in &e.stack[..e.nstack] {
                    if k == 0 && mod_of(f).is_some_and(|m| m.system) {
                        continue;
                    }
                    fr[k] = f;
                    k += 1;
                }
                describe_module(&e.name, e.a, e.b, "LOAD", &fr[..k.min(8)]);
                if k > 0 {
                    let mut buf = [0u8; 4096];
                    let mut sb = Sb::new(&mut buf);
                    wr!(sb, "  loaded by thread {}, call chain:", e.tid);
                    fmt_frames(&mut sb, &fr[..k.min(8)], "    ");
                    log::block(sb.bytes());
                }
            }
            Kind::Unload => {
                log!("UNLOAD {:016X} {}", e.a, Wide(&e.name));
                let mut buf = [0u8; 1024];
                jsonl::begin(&mut buf, "module")
                    .str("action", "unload")
                    .str("path", Wide(&e.name))
                    .str("name", Wide(wide_file_name(&e.name)))
                    .hex("base", e.a as u64)
                    .emit();
            }
            Kind::ThreadAttach | Kind::ThreadDetach => {
                let k = churn[..nch].iter().position(|c| c.0 == e.a).unwrap_or(nch);
                if k == nch && nch < churn.len() {
                    churn[nch] = (e.a, 0, 0);
                    nch += 1;
                }
                if let Some(c) = churn.get_mut(k).filter(|_| k < nch) {
                    if e.kind == Kind::ThreadAttach { c.1 += 1 } else { c.2 += 1 }
                }
            }
        }
    }
    for &(start, att, det) in &churn[..nch] {
        if att + det >= 3 {
            log!("THREAD CHURN start={}: +{att} created / -{det} exited in the last interval", fmt_addr(start));
        }
    }
}
