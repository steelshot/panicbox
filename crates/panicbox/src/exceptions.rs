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

//! Exception observation: one vectored handler (always `EXCEPTION_CONTINUE_SEARCH`) that counts every exception by code
//! and site and details the first occurrence of each site, plus an unhandled-exception filter that chains to whatever
//! it replaced.
//!
//! Everything reachable from `veh` and `uef` is allocation-free and lock-free apart from the log lock, because the
//! faulting thread may hold the heap lock or be in the middle of anything.

use crate::addr::{fmt_addr, mod_of};
use crate::mem::{is_exec, prot_name, query, readable};
use crate::stack::{current_stack_bounds, describe_thread, fmt_frames, thread_name, thread_start, walk};
use crate::state::cfg;
use crate::sync::Racy;
use crate::text::{FixedStr, Sb};
use crate::{dumps, jsonl, log, wr};
use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicBool, AtomicI32, AtomicI64, AtomicU32, AtomicUsize, Ordering::*};
use windows_sys::Win32::Foundation::{GetLastError, SetLastError};
use windows_sys::Win32::System::Diagnostics::Debug::{
    CONTEXT, EXCEPTION_POINTERS, LPTOP_LEVEL_EXCEPTION_FILTER, SetUnhandledExceptionFilter,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Memory::{MEM_IMAGE, MEM_PRIVATE};
use windows_sys::Win32::System::ProcessStatus::{GetModuleInformation, MODULEINFO};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetCurrentThread, TLS_OUT_OF_INDEXES, TlsAlloc, TlsGetValue, TlsSetValue};

const EXCEPTION_CONTINUE_SEARCH: i32 = 0;
const STACK_OVERFLOW: u32 = 0xC000_00FD;
const ACCESS_VIOLATION: u32 = 0xC000_0005;
const IN_PAGE_ERROR: u32 = 0xC000_0006;
const MSVC_CPP: u32 = 0xE06D_7363;

pub fn name(code: u32) -> &'static str {
    match code {
        0xC000_0005 => "ACCESS_VIOLATION",
        0xC000_001D => "ILLEGAL_INSTRUCTION",
        0xC000_0096 => "PRIV_INSTRUCTION",
        0xC000_0094 => "INT_DIVIDE_BY_ZERO",
        0xC000_00FD => "STACK_OVERFLOW",
        0xC000_0374 => "HEAP_CORRUPTION",
        0xC000_0409 => "STACK_BUFFER_OVERRUN/FAST_FAIL",
        0xC000_0008 => "INVALID_HANDLE",
        0xC000_0006 => "IN_PAGE_ERROR",
        0xC000_013A => "CONTROL_C_EXIT",
        0x8000_0001 => "GUARD_PAGE",
        0x8000_0003 => "BREAKPOINT",
        0x8000_0004 => "SINGLE_STEP",
        0xE06D_7363 => "C++ exception",
        0xE043_4352 => "CLR exception",
        0x2047_4343 => "GCC/Rust exception",
        0x0000_06BA => "RPC_S_SERVER_UNAVAILABLE",
        _ => "",
    }
}

fn dump_worthy(code: u32) -> bool {
    matches!(code, 0xC000_0005 | 0xC000_001D | 0xC000_0096 | 0xC000_0374 | 0xC000_0006)
}

// ---------------------------------------------------------------- per-site table

pub struct ExcEntry {
    /// `(site + 1) ^ (code << 48)`, 0 = free.
    key: AtomicI64,
    pub code: AtomicU32,
    pub count: AtomicI32,
    /// Worker-thread-only: count at the previous summary.
    reported: UnsafeCell<i32>,
    desc: UnsafeCell<FixedStr<200>>,
    /// `module+0xoffset` of the site and its module; written with `desc`.
    site: UnsafeCell<FixedStr<200>>,
    module: UnsafeCell<FixedStr<160>>,
    system: UnsafeCell<bool>,
    desc_ready: AtomicBool,
}

impl ExcEntry {
    const fn new() -> Self {
        Self {
            key: AtomicI64::new(0),
            code: AtomicU32::new(0),
            count: AtomicI32::new(0),
            reported: UnsafeCell::new(0),
            desc: UnsafeCell::new(FixedStr::new()),
            site: UnsafeCell::new(FixedStr::new()),
            module: UnsafeCell::new(FixedStr::new()),
            system: UnsafeCell::new(false),
            desc_ready: AtomicBool::new(false),
        }
    }

    /// `(site, module, system)` once the site has been described.
    pub fn site(&self) -> Option<(&FixedStr<200>, &FixedStr<160>, bool)> {
        // SAFETY: written with `desc`, before `desc_ready` is released.
        self.desc_ready.load(Acquire).then(|| unsafe { (&*self.site.get(), &*self.module.get(), *self.system.get()) })
    }

    pub fn desc(&self) -> Option<&FixedStr<200>> {
        // SAFETY: `desc` is written once, before `desc_ready` is released.
        self.desc_ready.load(Acquire).then(|| unsafe { &*self.desc.get() })
    }
}

const SLOTS: usize = 4096;
struct Table([ExcEntry; SLOTS]);
// SAFETY: see the field comments on ExcEntry.
unsafe impl Sync for Table {}
static TABLE: Table = Table([const { ExcEntry::new() }; SLOTS]);

pub static TOTAL: AtomicI32 = AtomicI32::new(0);
pub static DISTINCT: AtomicI32 = AtomicI32::new(0);
static TABLE_FULL: AtomicI32 = AtomicI32::new(0);
static TLS_GUARD: AtomicU32 = AtomicU32::new(TLS_OUT_OF_INDEXES);

fn find(code: u32, site: usize) -> Option<(&'static ExcEntry, bool)> {
    let mut key = (site as i64).wrapping_add(1) ^ (i64::from(code) << 48);
    if key == 0 {
        key = 1;
    }
    let h = ((key as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 52) as usize;
    for i in 0..SLOTS {
        let e = &TABLE.0[(h + i) & (SLOTS - 1)];
        let k = e.key.load(Acquire);
        if k == key {
            return Some((e, false));
        }
        if k == 0 {
            match e.key.compare_exchange(0, key, AcqRel, Acquire) {
                Ok(_) => {
                    e.code.store(code, Relaxed);
                    return Some((e, true));
                }
                Err(k) if k == key => return Some((e, false)),
                Err(_) => {}
            }
        }
    }
    TABLE_FULL.fetch_add(1, Relaxed);
    None
}

/// Visits every recorded site (worker thread).
pub fn for_each_site(f: impl FnMut(&'static ExcEntry)) {
    TABLE.0.iter().filter(|e| e.key.load(Acquire) != 0).for_each(f);
}

// ---------------------------------------------------------------- throw-site attribution

/// Modules through which `RaiseException`/`_CxxThrowException` pass; appended by the worker, read by handlers.
static RAISE_MODS: Racy<[(usize, usize); 8]> = Racy::new([(0, 0); 8]);
static RAISE_N: AtomicUsize = AtomicUsize::new(0);

pub fn refresh_raise_modules() {
    for n in ["ntdll.dll", "kernelbase.dll", "vcruntime140.dll", "vcruntime140_1.dll", "ucrtbase.dll", "msvcp140.dll"] {
        let w = crate::text::to_wide(n);
        unsafe {
            let m = GetModuleHandleW(w.as_ptr());
            let mut mi: MODULEINFO = core::mem::zeroed();
            let count = RAISE_N.load(Acquire);
            if m.is_null()
                || count >= 8
                || GetModuleInformation(GetCurrentProcess(), m, &mut mi, size_of::<MODULEINFO>() as u32) == 0
                || (&(*RAISE_MODS.get()))[..count].iter().any(|r| r.0 == m as usize)
            {
                continue;
            }
            (*RAISE_MODS.get())[count] = (m as usize, m as usize + mi.SizeOfImage as usize);
            RAISE_N.store(count + 1, Release);
        }
    }
}

fn in_raise_module(a: usize) -> bool {
    let n = RAISE_N.load(Acquire);
    unsafe { (&(*RAISE_MODS.get()))[..n].iter().any(|&(lo, hi)| a >= lo && a < hi) }
}

/// Exceptions raised through the runtime all share one address in KernelBase; keying by the first caller outside the
/// runtime separates them per throw site.
fn throw_site(ctx: &CONTEXT) -> usize {
    let (_, hi) = current_stack_bounds();
    let mut fr = [0usize; 8];
    let n = walk(ctx, ctx.Rsp as usize, hi, &mut fr);
    fr[..n].iter().copied().find(|&f| f != 0 && !in_raise_module(f)).unwrap_or(ctx.Rip as usize)
}

// ---------------------------------------------------------------- detailed report

static BUFS: Racy<[[u8; 16384]; 2]> = Racy::new([[0; 16384]; 2]);
static BUSY: [AtomicBool; 2] = [AtomicBool::new(false), AtomicBool::new(false)];

/// Unwound frames plus heuristic return addresses found by scanning the stack.
struct Frames {
    unwind: [usize; 32],
    n: usize,
    scan: [(usize, usize); 16],
    ns: usize,
}

fn collect_frames(c: &CONTEXT) -> Frames {
    let mut f = Frames { unwind: [0; 32], n: 0, scan: [(0, 0); 16], ns: 0 };
    let (_, hi) = current_stack_bounds();
    f.n = walk(c, c.Rsp as usize, hi, &mut f.unwind);
    // Hook stubs often lack unwind data, which derails the walk; collect call-site-looking return addresses too.
    let rsp = c.Rsp as usize;
    let mut p = rsp;
    while p + 8 <= hi && p < rsp + 0x1000 && f.ns < f.scan.len() {
        let v = unsafe { *(p as *const usize) };
        p += 8;
        if v < 0x10000 || !is_exec(v) || !readable(v - 6, 6) {
            continue;
        }
        let q = unsafe { *((v - 6) as *const [u8; 6]) };
        let is_call = q[1] == 0xE8
            || (q[0] == 0xFF && q[1] == 0x15)
            || (q[4] == 0xFF && q[5] & 0x38 == 0x10)
            || (q[3] == 0xFF && q[4] & 0x38 == 0x10);
        if is_call {
            f.scan[f.ns] = (p - 8 - rsp, v);
            f.ns += 1;
        }
    }
    f
}

/// Logs the detailed text block and emits the matching JSONL event (`exception`, or `crash` when `crash` is set).
pub fn log_exception(tag: &str, ep: &EXCEPTION_POINTERS, site: usize, serial: i32, crash: bool) {
    // Handlers can run concurrently; fall back to a stack buffer if both static ones are busy.
    let slot = (0..2).find(|&i| BUSY[i].compare_exchange(false, true, Acquire, Relaxed).is_ok());
    let mut local = [0u8; 6144];
    // SAFETY: slot `i` is exclusively ours while BUSY[i] is set.
    let buf: &mut [u8] = match slot {
        Some(i) => unsafe { &mut (*BUFS.get())[i] },
        None => &mut local,
    };
    let code = unsafe { (*ep.ExceptionRecord).ExceptionCode } as u32;
    let frames = if code == STACK_OVERFLOW { None } else { Some(collect_frames(unsafe { &*ep.ContextRecord })) };
    let mut sb = Sb::new(buf);
    format_exception(&mut sb, tag, ep, site, serial, frames.as_ref());
    log::block(sb.bytes());
    emit_exception(buf, ep, site, serial, crash, frames.as_ref());
    if let Some(i) = slot {
        BUSY[i].store(false, Release);
    }
}

fn emit_exception(buf: &mut [u8], ep: &EXCEPTION_POINTERS, site: usize, serial: i32, crash: bool, frames: Option<&Frames>) {
    let r = unsafe { &*ep.ExceptionRecord };
    let code = r.ExceptionCode as u32;
    let m = mod_of(site);
    let mut e = jsonl::begin(buf, if crash { "crash" } else { "exception" });
    e.int("serial", serial)
        .hex("code", u64::from(code))
        .str("name", name(code))
        .addr("at", r.ExceptionAddress as usize)
        .addr("site", site)
        .str("module", m.as_ref().map_or("", |m| m.name.as_str()))
        .bool("system", m.as_ref().is_some_and(|m| m.system));
    if (code == ACCESS_VIOLATION || code == IN_PAGE_ERROR) && r.NumberParameters >= 2 {
        let (op, target) = (r.ExceptionInformation[0], r.ExceptionInformation[1]);
        e.str(
            "access",
            match op {
                0 => "read",
                1 => "write",
                8 => "execute",
                _ => "?",
            },
        )
        .hex("target", target as u64);
        if op == 8 && target < 0x10000 {
            e.bool("null_call", true);
        }
    }
    if code == MSVC_CPP && r.NumberParameters >= 4 {
        e.addr("thrower", r.ExceptionInformation[3]);
    }
    let th = unsafe { GetCurrentThread() };
    e.addr("thread_start", thread_start(th)).str("thread_name", thread_name(th));
    if let Some(f) = frames {
        e.frames("stack", &f.unwind[..f.n]);
        e.arr("scan");
        for &(_, v) in &f.scan[..f.ns] {
            e.addr("", v);
        }
        e.end_arr();
    }
    e.emit();
}

fn format_exception(sb: &mut Sb<'_>, tag: &str, ep: &EXCEPTION_POINTERS, site: usize, serial: i32, frames: Option<&Frames>) {
    let (r, c) = unsafe { (&*ep.ExceptionRecord, &*ep.ContextRecord) };
    let code = r.ExceptionCode as u32;
    let at = r.ExceptionAddress as usize;
    wr!(sb, "EXCEPTION {tag} #{serial} code=0x{code:08X} {} at {}", name(code), fmt_addr(at));
    if site != at {
        wr!(sb, " (raised from {})", fmt_addr(site));
    }
    if (code == ACCESS_VIOLATION || code == IN_PAGE_ERROR) && r.NumberParameters >= 2 {
        let (op, target) = (r.ExceptionInformation[0], r.ExceptionInformation[1]);
        let what = match op {
            0 => "read",
            1 => "write",
            8 => "execute (DEP)",
            _ => "?",
        };
        wr!(sb, " [{what} 0x{target:X}]");
        if op == 8 && target < 0x10000 {
            wr!(sb, " ** CALL THROUGH NULL/LOW POINTER **");
        }
        if op == 8
            && target >= 0x10000
            && let Some(m) = query(target)
        {
            let kind = match m.Type {
                MEM_IMAGE => "image",
                MEM_PRIVATE => "private",
                _ => "mapped",
            };
            wr!(
                sb,
                "\r\n  faulting page now {}, allocated as {}, {kind}, region {:X} size 0x{:X}",
                prot_name(m.Protect),
                prot_name(m.AllocationProtect),
                m.BaseAddress as usize,
                m.RegionSize
            );
        }
    }
    if code == MSVC_CPP && r.NumberParameters >= 4 {
        wr!(sb, " thrower-image={}", fmt_addr(r.ExceptionInformation[3]));
    }
    describe_thread(sb, unsafe { GetCurrentThread() });
    wr!(sb, "\r\n  rip={:016X} rsp={:016X} rbp={:016X} rax={:016X} rbx={:016X} rcx={:016X}", c.Rip, c.Rsp, c.Rbp, c.Rax, c.Rbx, c.Rcx);
    wr!(sb, "\r\n  rdx={:016X} rsi={:016X} rdi={:016X} r8 ={:016X} r9 ={:016X} r10={:016X}", c.Rdx, c.Rsi, c.Rdi, c.R8, c.R9, c.R10);
    wr!(sb, "\r\n  r11={:016X} r12={:016X} r13={:016X} r14={:016X} r15={:016X}", c.R11, c.R12, c.R13, c.R14, c.R15);
    let regs = [
        ("rax", c.Rax),
        ("rbx", c.Rbx),
        ("rcx", c.Rcx),
        ("rdx", c.Rdx),
        ("rsi", c.Rsi),
        ("rdi", c.Rdi),
        ("r8", c.R8),
        ("r9", c.R9),
        ("r10", c.R10),
        ("r11", c.R11),
        ("r12", c.R12),
        ("r13", c.R13),
        ("r14", c.R14),
        ("r15", c.R15),
    ];
    for (n, v) in regs {
        if v > 0x10000 && is_exec(v as usize) {
            wr!(sb, "\r\n  {n} -> {}", fmt_addr(v as usize));
        }
    }
    let Some(f) = frames else { return };
    wr!(sb, "\r\n  stack (unwind):");
    fmt_frames(sb, &f.unwind[..f.n], "    ");
    wr!(sb, "\r\n  stack scan (heuristic return addresses):");
    for &(off, v) in &f.scan[..f.ns] {
        wr!(sb, "\r\n    [rsp+0x{off:03X}] {}", fmt_addr(v));
    }
}

// ---------------------------------------------------------------- handlers

/// Debugger notifications and thread naming are not faults.
fn ignorable(code: u32) -> bool {
    matches!(code, 0x406D_1388 | 0x4001_0006 | 0x4001_000A | 0x4001_0005)
}

unsafe extern "system" fn veh(ep: *mut EXCEPTION_POINTERS) -> i32 {
    let ep = unsafe { &*ep };
    let code = unsafe { (*ep.ExceptionRecord).ExceptionCode } as u32;
    // EXCEPTION_SINGLE_STEP; -1 is EXCEPTION_CONTINUE_EXECUTION.
    if code == 0x8000_0004 && crate::watch::on_single_step(ep) {
        return -1;
    }
    if ignorable(code) {
        return EXCEPTION_CONTINUE_SEARCH;
    }
    TOTAL.fetch_add(1, Relaxed);
    let tls = TLS_GUARD.load(Relaxed);
    if tls == TLS_OUT_OF_INDEXES || !unsafe { TlsGetValue(tls) }.is_null() {
        return EXCEPTION_CONTINUE_SEARCH;
    }
    let saved = unsafe { GetLastError() };
    unsafe { TlsSetValue(tls, 1 as _) };
    on_first_chance(ep, code);
    unsafe {
        TlsSetValue(tls, core::ptr::null());
        SetLastError(saved);
    }
    EXCEPTION_CONTINUE_SEARCH
}

fn on_first_chance(ep: &EXCEPTION_POINTERS, code: u32) {
    let addr = unsafe { (*ep.ExceptionRecord).ExceptionAddress } as usize;
    let site = if code != STACK_OVERFLOW && in_raise_module(addr) { throw_site(unsafe { &*ep.ContextRecord }) } else { addr };
    let Some((e, fresh)) = find(code, site) else { return };
    e.count.fetch_add(1, Relaxed);
    if !fresh {
        return;
    }
    let module = mod_of(site);
    // SAFETY: only the thread that claimed the slot writes `desc`, before publishing it.
    unsafe {
        let s = fmt_addr(site);
        wr!(*e.desc.get(), "0x{code:08X} {} @ {s}", name(code));
        *e.site.get() = s;
        if let Some(m) = &module {
            wr!(*e.module.get(), "{}", m.name);
            *e.system.get() = m.system;
        }
    }
    e.desc_ready.store(true, Release);
    let serial = DISTINCT.fetch_add(1, Relaxed) + 1;
    if module.as_ref().is_some_and(|m| cfg().is_quiet(m.name.as_str(), code)) {
        return;
    }
    let limit = cfg().exception_detail_limit;
    if serial <= limit && code != STACK_OVERFLOW {
        log_exception("first-chance", ep, site, serial, false);
    } else if serial == limit + 1 {
        log!("exception detail limit ({limit}) reached; further sites only counted");
    }
    if cfg().crash_dumps && dump_worthy(code) && dumps::FIRST_CHANCE_DUMPS.fetch_add(1, Relaxed) < cfg().max_first_chance_dumps {
        let mut tag = FixedStr::<48>::new();
        wr!(tag, "firstchance{serial}_{code:08X}");
        dumps::request(ep, tag.as_str());
    }
}

static PREV_UEF: AtomicUsize = AtomicUsize::new(0);
static IN_UEF: AtomicBool = AtomicBool::new(false);
pub static CRASHED: AtomicBool = AtomicBool::new(false);

unsafe extern "system" fn uef(ep: *const EXCEPTION_POINTERS) -> i32 {
    // A chained filter may call back into us.
    if IN_UEF.swap(true, AcqRel) {
        return EXCEPTION_CONTINUE_SEARCH;
    }
    CRASHED.store(true, Relaxed);
    let e = unsafe { &*ep };
    log_exception("UNHANDLED (process is about to crash)", e, unsafe { (*e.ExceptionRecord).ExceptionAddress } as usize, 0, true);
    if cfg().crash_dumps && dumps::UNHANDLED_DUMPS.fetch_add(1, Relaxed) < 2 {
        dumps::request(ep, "unhandled");
    }
    let prev = PREV_UEF.load(Relaxed);
    let r = if prev != 0 {
        unsafe { core::mem::transmute::<usize, unsafe extern "system" fn(*const EXCEPTION_POINTERS) -> i32>(prev)(ep) }
    } else {
        EXCEPTION_CONTINUE_SEARCH
    };
    IN_UEF.store(false, Release);
    r
}

fn filter_addr(f: LPTOP_LEVEL_EXCEPTION_FILTER) -> usize {
    f.map_or(0, |f| f as usize)
}

pub fn install() {
    TLS_GUARD.store(unsafe { TlsAlloc() }, Relaxed);
    refresh_raise_modules();
    unsafe {
        windows_sys::Win32::System::Diagnostics::Debug::AddVectoredExceptionHandler(1, Some(veh));
        PREV_UEF.store(filter_addr(SetUnhandledExceptionFilter(Some(uef))), Relaxed);
    }
}

static UEF_FIGHTS: AtomicI32 = AtomicI32::new(0);

/// Games and mods often install their own filter; re-install on top of it, chaining to it.
pub fn reassert_filter() {
    let cur = {
        let _g = crate::detour::enter();
        filter_addr(unsafe { SetUnhandledExceptionFilter(Some(uef)) })
    };
    if cur != uef as *const () as usize {
        if UEF_FIGHTS.fetch_add(1, Relaxed) < 5 {
            log!("unhandled-exception filter was replaced by {}; re-installed on top (chaining to it)", fmt_addr(cur));
            let mut buf = [0u8; 512];
            jsonl::begin(&mut buf, "uef_replaced").addr("by", cur).emit();
        }
        PREV_UEF.store(cur, Relaxed);
    }
}

/// Worker thread: cumulative counts of the sites that changed since the previous summary.
fn emit_counts(top: &[(Option<&ExcEntry>, i32)]) {
    let mut buf = [0u8; 8192];
    let mut e = jsonl::begin(&mut buf, "exception_counts");
    e.int("total", TOTAL.load(Relaxed)).int("sites_total", DISTINCT.load(Relaxed)).arr("sites");
    for &(entry, delta) in top {
        let Some(x) = entry.filter(|x| x.desc().is_some()) else { continue };
        if e.room() < 600 {
            break;
        }
        // SAFETY: published by `desc_ready`, immutable afterwards.
        let (site, module, system) = unsafe { (&*x.site.get(), &*x.module.get(), *x.system.get()) };
        e.obj("")
            .hex("code", u64::from(x.code.load(Relaxed)))
            .str("name", name(x.code.load(Relaxed)))
            .str("site", site)
            .str("module", module)
            .bool("system", system)
            .int("count", x.count.load(Relaxed))
            .int("delta", delta)
            .end_obj();
    }
    e.end_arr().emit();
}

/// Worker thread: per-site counts since the previous summary, top 16.
pub fn summary() {
    let mut top: [(Option<&ExcEntry>, i32); 16] = [(None, 0); 16];
    let mut nt = 0;
    for_each_site(|e| {
        let c = e.count.load(Relaxed);
        // SAFETY: `reported` is worker-only.
        let rep = unsafe { &mut *e.reported.get() };
        let d = c - *rep;
        if d <= 0 {
            return;
        }
        *rep = c;
        if nt < 16 {
            top[nt] = (Some(e), d);
            nt += 1;
        } else if let Some(m) = (0..16).min_by_key(|&k| top[k].1)
            && d > top[m].1
        {
            top[m] = (Some(e), d);
        }
    });
    if nt == 0 {
        return;
    }
    top[..nt].sort_by_key(|t| core::cmp::Reverse(t.1));
    emit_counts(&top[..nt]);
    let mut buf = [0u8; 8192];
    let mut sb = Sb::new(&mut buf);
    wr!(
        sb,
        "EXCEPTIONS last {}s (total so far {}, distinct sites {}):",
        cfg().exception_summary_sec,
        TOTAL.load(Relaxed),
        DISTINCT.load(Relaxed)
    );
    for (e, d) in &top[..nt] {
        match e.and_then(ExcEntry::desc) {
            Some(desc) => wr!(sb, "\r\n  x{d:<7} {desc}"),
            None => wr!(sb, "\r\n  x{d:<7} (pending)"),
        }
    }
    log::block(sb.bytes());
}
