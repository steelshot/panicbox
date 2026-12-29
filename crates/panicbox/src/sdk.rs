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

//! The C API exported to mods (`PanicboxGetApi`; types in the MIT-licensed `panicbox-sdk` crate). What mods report is
//! logged, emitted as JSONL events and kept in fixed tables so code-integrity reports can name a hook's owner.
//!
//! These functions run on the mods' threads, possibly inside their `DllMain`, so they never allocate.

use crate::addr::{fmt_addr, mod_of};
use crate::sync::SrwCell;
use crate::text::FixedStr;
use crate::{jsonl, log, wr};
use core::ffi::{c_char, c_void};
use core::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};
use panicbox_sdk::{PANICBOX_API_VERSION, PANICBOX_E_FULL, PANICBOX_E_INVALID, PANICBOX_OK, PanicboxApi};
use windows_sys::Win32::System::Diagnostics::Debug::RtlCaptureStackBackTrace;

static ACTIVE: AtomicBool = AtomicBool::new(false);
static BREADCRUMBS: AtomicU32 = AtomicU32::new(0);
static FILES: AtomicU32 = AtomicU32::new(0);
const MAX_BREADCRUMBS: u32 = 20_000;
const MAX_FILES: u32 = 64;

#[derive(Clone, Copy)]
pub struct Hook {
    pub target: usize,
    pub owner: FixedStr<64>,
    pub purpose: FixedStr<128>,
}

const MAX_HOOKS: usize = 256;
struct Hooks {
    h: [Hook; MAX_HOOKS],
    n: usize,
}
static HOOKS: SrwCell<Hooks> =
    SrwCell::new(Hooks { h: [Hook { target: 0, owner: FixedStr::new(), purpose: FixedStr::new() }; MAX_HOOKS], n: 0 });

#[derive(Clone, Copy)]
struct Ctx {
    source: FixedStr<64>,
    key: FixedStr<64>,
}
const MAX_CONTEXT: usize = 128;
struct Contexts {
    c: [Ctx; MAX_CONTEXT],
    n: usize,
}
static CONTEXT: SrwCell<Contexts> =
    SrwCell::new(Contexts { c: [Ctx { source: FixedStr::new(), key: FixedStr::new() }; MAX_CONTEXT], n: 0 });

static API: PanicboxApi =
    PanicboxApi { size: size_of::<PanicboxApi>() as u32, version: PANICBOX_API_VERSION, register_hook, breadcrumb, set_context, add_file };

/// Called once the plugin is attached; before that `PanicboxGetApi` returns null.
pub fn activate() {
    ACTIVE.store(true, Relaxed);
}

// The name is the exported symbol that mods look up.
#[allow(non_snake_case)]
#[unsafe(no_mangle)]
pub extern "C" fn PanicboxGetApi(min_version: u32) -> *const PanicboxApi {
    if ACTIVE.load(Relaxed) && min_version <= PANICBOX_API_VERSION { &API } else { core::ptr::null() }
}

/// A NUL-terminated UTF-8 string, up to 1 KiB, truncated at the first invalid sequence.
unsafe fn cstr<'a>(p: *const c_char) -> Option<&'a str> {
    if p.is_null() {
        return None;
    }
    let mut n = 0;
    while n < 1024 && unsafe { *p.add(n) } != 0 {
        n += 1;
    }
    let b = unsafe { core::slice::from_raw_parts(p.cast::<u8>(), n) };
    Some(match core::str::from_utf8(b) {
        Ok(s) => s,
        Err(e) => unsafe { core::str::from_utf8_unchecked(&b[..e.valid_up_to()]) },
    })
}

/// Module that called into the API (our caller's return address).
#[inline(always)]
fn caller() -> FixedStr<160> {
    let mut fr = [core::ptr::null_mut::<c_void>(); 1];
    let n = unsafe { RtlCaptureStackBackTrace(1, 1, fr.as_mut_ptr(), core::ptr::null_mut()) };
    let mut s = FixedStr::new();
    if n == 1
        && let Some(m) = mod_of(fr[0] as usize)
    {
        wr!(s, "{}", m.name);
    }
    s
}

unsafe extern "C" fn register_hook(target: *const c_void, owner: *const c_char, purpose: *const c_char) -> i32 {
    let (Some(owner), purpose) = (unsafe { cstr(owner) }, unsafe { cstr(purpose) }.unwrap_or("")) else { return PANICBOX_E_INVALID };
    if target.is_null() {
        return PANICBOX_E_INVALID;
    }
    let mut h = Hook { target: target as usize, owner: FixedStr::new(), purpose: FixedStr::new() };
    wr!(h.owner, "{owner}");
    wr!(h.purpose, "{purpose}");
    let ok = HOOKS.with(|t| {
        if let Some(e) = t.h[..t.n].iter_mut().find(|e| e.target == h.target) {
            *e = h;
            true
        } else if t.n < MAX_HOOKS {
            t.h[t.n] = h;
            t.n += 1;
            true
        } else {
            false
        }
    });
    let who = caller();
    log!("SDK hook registered by {owner} (caller {who}): {} for \"{purpose}\"", fmt_addr(h.target));
    let mut buf = [0u8; 1024];
    jsonl::begin(&mut buf, "hook").addr("target", h.target).str("owner", owner).str("purpose", purpose).str("caller", who).emit();
    if ok { PANICBOX_OK } else { PANICBOX_E_FULL }
}

unsafe extern "C" fn breadcrumb(source: *const c_char, text: *const c_char) {
    let (Some(source), Some(text)) = (unsafe { cstr(source) }, unsafe { cstr(text) }) else { return };
    let n = BREADCRUMBS.fetch_add(1, Relaxed);
    if n >= MAX_BREADCRUMBS {
        if n == MAX_BREADCRUMBS {
            log!("SDK breadcrumb limit ({MAX_BREADCRUMBS}) reached; further breadcrumbs dropped");
        }
        return;
    }
    log!("BREADCRUMB [{source}] {text}");
    let mut buf = [0u8; 2048];
    jsonl::begin(&mut buf, "breadcrumb").str("source", source).str("text", text).str("caller", caller()).emit();
}

unsafe extern "C" fn set_context(source: *const c_char, key: *const c_char, value: *const c_char) -> i32 {
    let (Some(source), Some(key)) = (unsafe { cstr(source) }, unsafe { cstr(key) }) else { return PANICBOX_E_INVALID };
    let value = unsafe { cstr(value) };
    let mut c = Ctx { source: FixedStr::new(), key: FixedStr::new() };
    wr!(c.source, "{source}");
    wr!(c.key, "{key}");
    let known = CONTEXT.with(|t| {
        if t.c[..t.n].iter().any(|e| e.source.as_str() == c.source.as_str() && e.key.as_str() == c.key.as_str()) {
            true
        } else if t.n < MAX_CONTEXT {
            t.c[t.n] = c;
            t.n += 1;
            true
        } else {
            false
        }
    });
    if !known {
        return PANICBOX_E_FULL;
    }
    match value {
        Some(v) => log!("CONTEXT [{source}] {key} = {v}"),
        None => log!("CONTEXT [{source}] {key} cleared"),
    }
    let mut buf = [0u8; 2048];
    let mut e = jsonl::begin(&mut buf, "context");
    e.str("source", source).str("key", key);
    if let Some(v) = value {
        e.str("value", v);
    }
    e.emit();
    PANICBOX_OK
}

unsafe extern "C" fn add_file(source: *const c_char, path: *const c_char) -> i32 {
    let (Some(source), Some(path)) = (unsafe { cstr(source) }, unsafe { cstr(path) }) else { return PANICBOX_E_INVALID };
    if path.is_empty() {
        return PANICBOX_E_INVALID;
    }
    if FILES.fetch_add(1, Relaxed) >= MAX_FILES {
        return PANICBOX_E_FULL;
    }
    log!("SDK [{source}] adds to report bundle: {path}");
    let mut buf = [0u8; 2048];
    jsonl::begin(&mut buf, "bundle_file").str("source", source).str("path", path).str("caller", caller()).emit();
    PANICBOX_OK
}

/// The registered hook covering `at` (within the 16 bytes a hook jump usually occupies).
pub fn hook_owner(at: usize) -> Option<Hook> {
    HOOKS.with(|t| t.h[..t.n].iter().find(|h| at >= h.target && at < h.target + 16).copied())
}
