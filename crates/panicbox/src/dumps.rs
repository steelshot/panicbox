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

//! Minidumps are written by the dump helper from outside the game (see [`helper`]). In-process
//! `MiniDumpWriteDump` suspends every other thread and then loads DLLs, so it deadlocks if a suspended thread owns the
//! loader lock (observed with the Steam overlay).
//!
//! A thread that wants a dump hands the request to a dedicated in-process thread, which forwards it to the helper and
//! waits. That thread must not allocate: the requesting thread may be stopped inside the heap.

use crate::helper;
use crate::state::{cfg, dir, out_dir, plugin_path};
use crate::sync::{CritSec, Racy};
use crate::text::{FixedStr, FixedWide, to_wide};
use crate::{clock, jsonl, log, wr};
use core::ffi::c_void;
use core::sync::atomic::{AtomicBool, AtomicI32, AtomicPtr, AtomicU32, AtomicUsize, Ordering::Relaxed};
use panicbox_shared::{DumpShared, dump_object_name};
use std::path::PathBuf;
use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, HANDLE, INVALID_HANDLE_VALUE, WAIT_OBJECT_0, WAIT_TIMEOUT};
use windows_sys::Win32::Storage::FileSystem::CreateDirectoryW;
use windows_sys::Win32::System::Diagnostics::Debug::{
    EXCEPTION_POINTERS, MiniDumpScanMemory, MiniDumpWithFullMemory, MiniDumpWithHandleData, MiniDumpWithIndirectlyReferencedMemory,
    MiniDumpWithProcessThreadData, MiniDumpWithThreadInfo, MiniDumpWithUnloadedModules,
};
use windows_sys::Win32::System::Memory::{CreateFileMappingW, FILE_MAP_ALL_ACCESS, MapViewOfFile, PAGE_READWRITE};
use windows_sys::Win32::System::SystemInformation::{GetLocalTime, GetSystemDirectoryW};
use windows_sys::Win32::System::Threading::{
    BELOW_NORMAL_PRIORITY_CLASS, CREATE_NO_WINDOW, CreateEventW, CreateProcessW, GetCurrentProcessId, GetCurrentThreadId, INFINITE,
    PROCESS_INFORMATION, ResetEvent, STARTUPINFOW, SetEvent, WaitForMultipleObjects, WaitForSingleObject,
};

pub use panicbox_shared::names::DUMPS_DIR;

static REQ_LOCK: CritSec = CritSec::new();
static REQ: AtomicUsize = AtomicUsize::new(0);
static DONE: AtomicUsize = AtomicUsize::new(0);
static HELPER_PROC: AtomicUsize = AtomicUsize::new(0);
static HELPER_REQ: AtomicUsize = AtomicUsize::new(0);
static HELPER_DONE: AtomicUsize = AtomicUsize::new(0);
static HELPER_REPORT: AtomicUsize = AtomicUsize::new(0);
static HELPER_REPORT_DONE: AtomicUsize = AtomicUsize::new(0);
static REPORT_PENDING: AtomicBool = AtomicBool::new(false);
static SHARED: AtomicPtr<DumpShared> = AtomicPtr::new(core::ptr::null_mut());
static DUMPER_TID: AtomicU32 = AtomicU32::new(0);
/// Written by `start_helper` before `SHARED` is published; read-only afterwards.
static DUMPS_DIR_W: Racy<FixedWide<260>> = Racy::new(FixedWide::new());

/// The request being served, guarded by `REQ_LOCK`.
struct Pending {
    ep: usize,
    tid: u32,
    tag: FixedStr<48>,
}
static PENDING: Racy<Pending> = Racy::new(Pending { ep: 0, tid: 0, tag: FixedStr::new() });

pub static FIRST_CHANCE_DUMPS: AtomicI32 = AtomicI32::new(0);
pub static UNHANDLED_DUMPS: AtomicI32 = AtomicI32::new(0);
pub static HANG_DUMPS: AtomicI32 = AtomicI32::new(0);

/// Creates the in-process request events. Runs during attach.
pub fn init() {
    REQ_LOCK.init();
    unsafe {
        REQ.store(CreateEventW(core::ptr::null(), 0, 0, core::ptr::null()) as usize, Relaxed);
        DONE.store(CreateEventW(core::ptr::null(), 1, 0, core::ptr::null()) as usize, Relaxed);
    }
}

/// Blocks until the helper has written the dump (or 30 s pass). No-op when the helper is not running.
pub fn request(ep: *const EXCEPTION_POINTERS, tag: &str) {
    let tid = unsafe { GetCurrentThreadId() };
    if SHARED.load(Relaxed).is_null() || tid == DUMPER_TID.load(Relaxed) {
        return;
    }
    let _g = REQ_LOCK.lock();
    unsafe {
        let p = &mut *PENDING.get();
        p.ep = ep as usize;
        p.tid = tid;
        p.tag = FixedStr::new();
        wr!(p.tag, "{tag}");
        ResetEvent(DONE.load(Relaxed) as HANDLE);
        SetEvent(REQ.load(Relaxed) as HANDLE);
        WaitForSingleObject(DONE.load(Relaxed) as HANDLE, 30_000);
    }
}

/// The system's own `rundll32.exe`, by full path so that no copy in the game's folder or on `PATH` is used.
fn rundll32() -> Option<PathBuf> {
    let mut buf = [0u16; 260];
    let n = unsafe { GetSystemDirectoryW(buf.as_mut_ptr(), buf.len() as u32) } as usize;
    (n > 0 && n < buf.len()).then(|| PathBuf::from(String::from_utf16_lossy(&buf[..n])).join(helper::HOST_EXE))
}

fn object_name(kind: &str, pid: u32) -> [u16; 64] {
    let mut n = [0u16; 64];
    dump_object_name(&mut n, kind, pid);
    n
}

/// Runs on the worker thread, never in `DllMain`: creates the shared request block and starts the helper process.
pub fn start_helper() {
    if !cfg().crash_dumps && !cfg().report_enabled {
        return;
    }
    let pid = unsafe { GetCurrentProcessId() };
    let Some(exe) = rundll32() else {
        log!("dump helper unavailable (no system directory); dumps and reports disabled");
        return;
    };
    unsafe {
        let map = CreateFileMappingW(
            INVALID_HANDLE_VALUE,
            core::ptr::null(),
            PAGE_READWRITE,
            0,
            size_of::<DumpShared>() as u32,
            object_name("Map", pid).as_ptr(),
        );
        let req = CreateEventW(core::ptr::null(), 0, 0, object_name("Req", pid).as_ptr());
        let done = CreateEventW(core::ptr::null(), 0, 0, object_name("Done", pid).as_ptr());
        let report = CreateEventW(core::ptr::null(), 0, 0, object_name("Report", pid).as_ptr());
        let report_done = CreateEventW(core::ptr::null(), 0, 0, object_name("ReportDone", pid).as_ptr());
        if map.is_null() || req.is_null() || done.is_null() || report.is_null() || report_done.is_null() {
            log!("dump helper objects could not be created (error {}); dumps disabled", GetLastError());
            return;
        }
        let exe_w = to_wide(&exe.to_string_lossy());
        let mut cmd = to_wide(&format!("\"{}\" \"{}\",{} {pid}", exe.display(), plugin_path().display(), helper::ENTRY));
        let cwd = to_wide(&dir().to_string_lossy());
        let mut si: STARTUPINFOW = core::mem::zeroed();
        si.cb = size_of::<STARTUPINFOW>() as u32;
        let mut pi: PROCESS_INFORMATION = core::mem::zeroed();
        if CreateProcessW(
            exe_w.as_ptr(),
            cmd.as_mut_ptr(),
            core::ptr::null(),
            core::ptr::null(),
            0,
            CREATE_NO_WINDOW | BELOW_NORMAL_PRIORITY_CLASS,
            core::ptr::null(),
            cwd.as_ptr(),
            &si,
            &mut pi,
        ) == 0
        {
            log!("dump helper failed to start (error {}); dumps disabled", GetLastError());
            return;
        }
        CloseHandle(pi.hThread);
        let view = MapViewOfFile(map, FILE_MAP_ALL_ACCESS, 0, 0, size_of::<DumpShared>());
        if view.Value.is_null() {
            log!("dump helper: mapping the request block failed; dumps disabled");
            return;
        }
        (*view.Value.cast::<DumpShared>()).clock_start = clock::start_ticks();
        let dw = &mut *DUMPS_DIR_W.get();
        dw.push_wide(&to_wide(&out_dir().join(DUMPS_DIR).to_string_lossy()));
        HELPER_PROC.store(pi.hProcess as usize, Relaxed);
        HELPER_REQ.store(req as usize, Relaxed);
        HELPER_DONE.store(done as usize, Relaxed);
        HELPER_REPORT.store(report as usize, Relaxed);
        HELPER_REPORT_DONE.store(report_done as usize, Relaxed);
        SHARED.store(view.Value.cast(), Relaxed);
        log!("dump helper started: {} pid {}", helper::HOST_EXE, pi.dwProcessId);
    }
}

/// Asks the helper for a summary and report bundle of the run so far. Returns false if one is already being built or
/// the helper is not running.
pub fn request_report(why: &str) -> bool {
    let sh = SHARED.load(Relaxed);
    let proc = HELPER_PROC.load(Relaxed) as HANDLE;
    if sh.is_null() || unsafe { WaitForSingleObject(proc, 0) } == WAIT_OBJECT_0 {
        log!("REPORT ({why}): not possible, the dump helper is not running");
        return false;
    }
    if REPORT_PENDING.swap(true, Relaxed) {
        return false;
    }
    log!("REPORT requested ({why}); the dump helper is building a bundle");
    let mut buf = [0u8; 256];
    jsonl::begin(&mut buf, "report_request").str("why", why).emit();
    unsafe { SetEvent(HELPER_REPORT.load(Relaxed) as HANDLE) };
    true
}

/// Worker: logs the outcome of a pending report request once the helper signals it.
pub fn poll_report() {
    if !REPORT_PENDING.load(Relaxed) || unsafe { WaitForSingleObject(HELPER_REPORT_DONE.load(Relaxed) as HANDLE, 0) } != WAIT_OBJECT_0 {
        return;
    }
    REPORT_PENDING.store(false, Relaxed);
    let path = unsafe { (*SHARED.load(Relaxed)).report_path };
    if path[0] == 0 {
        log!("REPORT failed; see the dump helper (run `panicbox report` for details)");
    } else {
        log!("REPORT written: {}", crate::text::Wide(&path));
    }
    let mut buf = [0u8; 1024];
    jsonl::begin(&mut buf, "report").str("path", crate::text::Wide(&path)).bool("ok", path[0] != 0).emit();
}

pub fn report_pending() -> bool {
    REPORT_PENDING.load(Relaxed)
}

/// Path of the last bundle the helper wrote, if any.
pub fn last_report_path() -> Option<String> {
    let sh = SHARED.load(Relaxed);
    if sh.is_null() {
        return None;
    }
    let p = unsafe { (*sh).report_path };
    let n = p.iter().position(|&c| c == 0).unwrap_or(p.len());
    (n > 0).then(|| String::from_utf16_lossy(&p[..n]))
}

pub unsafe extern "system" fn dumper_thread(_: *mut c_void) -> u32 {
    DUMPER_TID.store(unsafe { GetCurrentThreadId() }, Relaxed);
    loop {
        unsafe {
            WaitForSingleObject(REQ.load(Relaxed) as HANDLE, INFINITE);
            serve(&*PENDING.get());
            SetEvent(DONE.load(Relaxed) as HANDLE);
        }
    }
}

unsafe fn serve(p: &Pending) {
    let t0 = clock::now_ms();
    let sh = SHARED.load(Relaxed);
    let proc = HELPER_PROC.load(Relaxed) as HANDLE;
    if sh.is_null() || unsafe { WaitForSingleObject(proc, 0) } == WAIT_OBJECT_0 {
        log!("DUMP {}: skipped, dump helper not running", p.tag);
        return;
    }
    unsafe {
        let dir_w = &*DUMPS_DIR_W.get();
        CreateDirectoryW(dir_w.as_ptr(), core::ptr::null());
        let st = {
            let mut st = core::mem::zeroed();
            GetLocalTime(&mut st);
            st
        };
        let mut path = FixedWide::<260>::new();
        path.push_wide(&dir_w.buf);
        wr!(path, "\\{:04}{:02}{:02}-{:02}{:02}{:02}_{}.dmp", st.wYear, st.wMonth, st.wDay, st.wHour, st.wMinute, st.wSecond, p.tag);
        let sh = &mut *sh;
        sh.tid = p.tid;
        sh.ep = p.ep as u64;
        sh.dump_type = (if cfg().full_memory_dumps {
            MiniDumpWithFullMemory | MiniDumpWithHandleData | MiniDumpWithThreadInfo | MiniDumpWithUnloadedModules
        } else {
            MiniDumpWithIndirectlyReferencedMemory
                | MiniDumpWithThreadInfo
                | MiniDumpWithUnloadedModules
                | MiniDumpWithHandleData
                | MiniDumpWithProcessThreadData
                | MiniDumpScanMemory
        }) as u32;
        sh.ok = 0;
        sh.err = 0;
        sh.path = path.buf;
        ResetEvent(HELPER_DONE.load(Relaxed) as HANDLE);
        SetEvent(HELPER_REQ.load(Relaxed) as HANDLE);
        let w = [HELPER_DONE.load(Relaxed) as HANDLE, proc];
        let r = WaitForMultipleObjects(2, w.as_ptr(), 0, 120_000);
        let ms = clock::now_ms() - t0;
        let shown = crate::text::Wide(&path.buf);
        if r == WAIT_OBJECT_0 {
            log!("DUMP {}: {} ({ms:.0} ms) {shown}", p.tag, if sh.ok != 0 { "written" } else { "FAILED" });
            if sh.ok == 0 {
                log!("  dump error {}", sh.err);
            }
        } else {
            log!("DUMP {}: helper {} after {ms:.0} ms", p.tag, if r == WAIT_TIMEOUT { "timed out" } else { "exited" });
        }
        let mut buf = [0u8; 1024];
        jsonl::begin(&mut buf, "dump")
            .str("tag", p.tag)
            .str("path", shown)
            .bool("ok", r == WAIT_OBJECT_0 && sh.ok != 0)
            .num("ms", ms)
            .emit();
    }
}
