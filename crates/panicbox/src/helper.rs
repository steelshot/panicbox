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

//! The dump helper: writes minidumps and builds reports from a separate process.
//!
//! `MiniDumpWriteDump` suspends every other thread of the target; run in the game it can then block forever on the
//! loader lock held by a suspended thread. The plugin therefore starts `rundll32.exe "<plugin>",PanicboxDumper <pid>`
//! once, which runs this module in a process of its own, and sends it requests through a shared memory block and
//! named events. Shipping the helper inside the plugin means mod managers that deploy only `.asi` files still deploy
//! it. Because the helper outlives the game, it also records the game's exit code and writes the run summary (and a
//! report bundle after a crash) once the game has exited.

use core::ffi::{CStr, c_char};
use panicbox_shared::{DumpShared, dump_object_name};
use windows_sys::Win32::Foundation::{CloseHandle, GENERIC_WRITE, GetLastError, HANDLE, HWND, INVALID_HANDLE_VALUE, WAIT_OBJECT_0};
use windows_sys::Win32::Storage::FileSystem::{CREATE_ALWAYS, CreateFileW, DeleteFileW, FILE_ATTRIBUTE_NORMAL};
use windows_sys::Win32::System::Diagnostics::Debug::{EXCEPTION_POINTERS, MINIDUMP_EXCEPTION_INFORMATION, MiniDumpWriteDump};
use windows_sys::Win32::System::Memory::{FILE_MAP_ALL_ACCESS, MapViewOfFile, OpenFileMappingW};
use windows_sys::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
use windows_sys::Win32::System::Threading::{
    EVENT_MODIFY_STATE, GetExitCodeProcess, INFINITE, OpenEventW, OpenProcess, PROCESS_DUP_HANDLE, PROCESS_QUERY_INFORMATION,
    PROCESS_SYNCHRONIZE, PROCESS_VM_READ, SetEvent, WaitForMultipleObjects,
};

/// Host process of the helper. The plugin must never attach to it.
pub const HOST_EXE: &str = "rundll32.exe";
/// Export that `rundll32` calls.
pub const ENTRY: &str = "PanicboxDumper";

fn name(kind: &str, pid: u32) -> [u16; 64] {
    let mut n = [0u16; 64];
    dump_object_name(&mut n, kind, pid);
    n
}

/// `rundll32` entry point; `cmd` is the game's process ID. Returns when the game exits.
///
/// # Safety
///
/// Called only by `rundll32`, with `cmd` null or a NUL-terminated string.
// The name is the export `rundll32` is told to call.
#[allow(non_snake_case)]
#[unsafe(no_mangle)]
pub unsafe extern "system" fn PanicboxDumper(_hwnd: HWND, _inst: *mut core::ffi::c_void, cmd: *const c_char, _show: i32) {
    if cmd.is_null() {
        return;
    }
    let Some(pid) = unsafe { CStr::from_ptr(cmd) }.to_str().ok().and_then(|s| s.trim().parse::<u32>().ok()).filter(|&p| p != 0) else {
        return;
    };
    unsafe { run(pid) }
}

unsafe fn run(pid: u32) {
    unsafe {
        let map = OpenFileMappingW(FILE_MAP_ALL_ACCESS, 0, name("Map", pid).as_ptr());
        let req = OpenEventW(PROCESS_SYNCHRONIZE | EVENT_MODIFY_STATE, 0, name("Req", pid).as_ptr());
        let done = OpenEventW(PROCESS_SYNCHRONIZE | EVENT_MODIFY_STATE, 0, name("Done", pid).as_ptr());
        let report = OpenEventW(PROCESS_SYNCHRONIZE | EVENT_MODIFY_STATE, 0, name("Report", pid).as_ptr());
        let report_done = OpenEventW(PROCESS_SYNCHRONIZE | EVENT_MODIFY_STATE, 0, name("ReportDone", pid).as_ptr());
        let proc = OpenProcess(PROCESS_QUERY_INFORMATION | PROCESS_VM_READ | PROCESS_DUP_HANDLE | PROCESS_SYNCHRONIZE, 0, pid);
        if map.is_null() || req.is_null() || done.is_null() || report.is_null() || report_done.is_null() || proc.is_null() {
            return;
        }
        let view = MapViewOfFile(map, FILE_MAP_ALL_ACCESS, 0, 0, size_of::<DumpShared>());
        if view.Value.is_null() {
            return;
        }
        let sh = view.Value.cast::<DumpShared>();
        let wait: [HANDLE; 3] = [req, report, proc];
        // The plugin starts the helper in its own folder.
        let dir = std::env::current_dir().unwrap_or_default();
        // Ends when the game exits (the process handle is signalled).
        loop {
            let w = WaitForMultipleObjects(3, wait.as_ptr(), 0, INFINITE);
            if w == WAIT_OBJECT_0 + 1 {
                let path = panicbox_report::on_request(&dir, "requested in game").ok().and_then(|o| o.bundle);
                let s = &mut *sh;
                s.report_path = [0; panicbox_shared::MAX_PATH];
                if let Some(p) = path {
                    for (d, c) in s.report_path.iter_mut().zip(p.to_string_lossy().encode_utf16().take(panicbox_shared::MAX_PATH - 1)) {
                        *d = c;
                    }
                }
                SetEvent(report_done);
                continue;
            }
            if w != WAIT_OBJECT_0 {
                break;
            }
            let s = &mut *sh;
            let f = CreateFileW(
                s.path.as_ptr(),
                GENERIC_WRITE,
                0,
                core::ptr::null(),
                CREATE_ALWAYS,
                FILE_ATTRIBUTE_NORMAL,
                core::ptr::null_mut(),
            );
            let (mut ok, mut err) = (0, 0);
            if f != INVALID_HANDLE_VALUE {
                let mei = MINIDUMP_EXCEPTION_INFORMATION {
                    ThreadId: s.tid,
                    ExceptionPointers: s.ep as usize as *mut EXCEPTION_POINTERS,
                    ClientPointers: 1,
                };
                ok = MiniDumpWriteDump(
                    proc,
                    pid,
                    f,
                    s.dump_type as i32,
                    if s.ep != 0 { &mei } else { core::ptr::null() },
                    core::ptr::null(),
                    core::ptr::null(),
                );
                if ok == 0 {
                    err = GetLastError();
                }
                CloseHandle(f);
                if ok == 0 {
                    DeleteFileW(s.path.as_ptr());
                }
            } else {
                err = GetLastError();
            }
            s.ok = ok;
            s.err = err;
            SetEvent(done);
        }
        let mut code = 0u32;
        let proc_exit_code = (GetExitCodeProcess(proc, &mut code) != 0).then_some(code);
        CloseHandle(proc);
        record_process_end(&dir, proc_exit_code, (*sh).clock_start);
        if let Err(e) = panicbox_report::after_exit(&dir) {
            let _ = std::fs::write(
                panicbox_shared::out_dir(&dir).join(panicbox_shared::names::SUMMARY),
                format!("Panicbox could not write the summary: {e}\r\n"),
            );
        }
    }
}

/// Appends `process_end` to the event stream, now that the game has exited and closed it. The game may end without
/// `DLL_PROCESS_DETACH` reaching the plugin (`TerminateProcess` on itself, or a fail-fast), so the exit code seen here
/// is the only record of how such a run ended.
fn record_process_end(dir: &std::path::Path, code: Option<u32>, clock_start: i64) {
    use std::io::Write;
    let Some(code) = code else { return };
    let (mut now, mut freq) = (0i64, 0i64);
    unsafe {
        QueryPerformanceCounter(&mut now);
        QueryPerformanceFrequency(&mut freq);
    }
    let t = ((now - clock_start) as f64 / freq.max(1) as f64).max(0.0);
    let line =
        format!("{{\"t\":{t:.3},\"ev\":\"process_end\",\"exit_code\":\"0x{code:08X}\",\"name\":\"{}\"}}\n", crate::exceptions::name(code));
    let path = panicbox_shared::out_dir(dir).join(panicbox_shared::names::JSONL);
    if let Ok(mut f) = std::fs::OpenOptions::new().append(true).open(path) {
        let _ = f.write_all(line.as_bytes());
    }
}
