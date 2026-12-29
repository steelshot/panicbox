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

//! Panicbox: passive diagnostics for modded single-player Windows games, loaded as an ASI plugin.
//!
//! It observes through one vectored exception handler (always `EXCEPTION_CONTINUE_SEARCH`), an unhandled-exception
//! filter that chains to whatever it replaced, loader DLL notifications and `DLL_THREAD_ATTACH`/`DETACH`. Everything
//! else is polling from its own threads. Detours and hardware watchpoints are opt-in and dev-profile only.

mod addr;
mod calls;
mod clock;
mod codescan;
pub mod config;
mod detour;
mod dumps;
mod events;
mod exceptions;
mod ffi;
mod helper;
mod jsonl;
mod live;
mod log;
mod mem;
mod modules;
mod protect;
mod sdk;
mod stack;
mod state;
mod stats;
mod sync;
pub mod text;
mod threads;
mod watch;
mod window;
mod worker;

use config::{Config, DEFAULT_INI, INI_NAME, Ini};
use core::ffi::c_void;
use core::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::path::{Path, PathBuf};
use text::{from_wide, to_wide, wide_file_name};
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, HMODULE};
use windows_sys::Win32::Storage::FileSystem::{
    CREATE_ALWAYS, CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_GENERIC_WRITE, FILE_SHARE_DELETE, FILE_SHARE_READ, MOVEFILE_REPLACE_EXISTING,
    MoveFileExW,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleFileNameW;
use windows_sys::Win32::System::SystemServices::{DLL_PROCESS_ATTACH, DLL_PROCESS_DETACH, DLL_THREAD_ATTACH, DLL_THREAD_DETACH};
use windows_sys::Win32::System::Threading::{CreateThread, LPTHREAD_START_ROUTINE};

use panicbox_shared::names;

static ATTACHED: AtomicBool = AtomicBool::new(false);

fn module_path(m: HMODULE) -> Vec<u16> {
    let mut p = vec![0u16; 1024];
    let n = unsafe { GetModuleFileNameW(m, p.as_mut_ptr(), p.len() as u32) } as usize;
    p.truncate(n);
    p
}

/// Rotates `name` to `prev` and opens a fresh file.
fn open_rotated(dir: &Path, name: &str, prev: &str) -> HANDLE {
    let cur = to_wide(&dir.join(name).to_string_lossy());
    let old = to_wide(&dir.join(prev).to_string_lossy());
    unsafe {
        MoveFileExW(cur.as_ptr(), old.as_ptr(), MOVEFILE_REPLACE_EXISTING);
        CreateFileW(
            cur.as_ptr(),
            FILE_GENERIC_WRITE,
            FILE_SHARE_READ | FILE_SHARE_DELETE,
            core::ptr::null(),
            CREATE_ALWAYS,
            FILE_ATTRIBUTE_NORMAL,
            core::ptr::null_mut(),
        )
    }
}

fn spawn(f: LPTHREAD_START_ROUTINE, name: &str) {
    unsafe {
        let h = CreateThread(core::ptr::null(), 0, f, core::ptr::null(), 0, core::ptr::null_mut());
        if !h.is_null() {
            ffi::set_thread_description(h, name);
            CloseHandle(h);
        }
    }
}

/// Runs in `DllMain` under the loader lock: only cheap set-up; anything slow happens on the worker thread.
fn attach(module: HMODULE) {
    let self_path = PathBuf::from(from_wide(&module_path(module)));
    let dir = self_path.parent().map(PathBuf::from).unwrap_or_default();
    let exe = module_path(core::ptr::null_mut());
    let exe_name = from_wide(wide_file_name(&exe));
    // The dump helper loads this module into rundll32; observing that process would only get in the helper's way.
    // Checked before reading the INI so that no setting can override it.
    if exe_name.eq_ignore_ascii_case(helper::HOST_EXE) {
        return;
    }
    let ini_path = dir.join(INI_NAME);
    let ini = Ini::load(&ini_path).unwrap_or_default();
    if !config::should_attach(&ini, &exe_name) {
        return;
    }
    if !ini_path.exists() {
        let _ = std::fs::write(&ini_path, DEFAULT_INI.replace('\n', "\r\n"));
    }
    clock::init();
    log::init();
    state::init(Config::from_ini(&ini, &exe_name), self_path, exe_name);
    addr::init();
    ffi::init();
    let out = panicbox_shared::out_dir(&dir);
    let _ = std::fs::create_dir_all(&out);
    log::set_outputs(
        open_rotated(&out, names::LOG, names::LOG_PREV),
        open_rotated(&out, names::CSV, names::CSV_PREV),
        open_rotated(&out, names::JSONL, names::JSONL_PREV),
    );
    if !log::is_open() {
        return;
    }
    detour::init();
    protect::install();
    // Before later-loading plugins get a chance to patch the game code.
    codescan::snapshot_exe();
    dumps::init();
    exceptions::install();
    calls::install(module as usize);
    events::register_dll_notifications();
    ATTACHED.store(true, Relaxed);
    sdk::activate();
    spawn(Some(dumps::dumper_thread), "Panicbox dumper");
    spawn(Some(worker::worker_thread), "Panicbox worker");
    spawn(Some(window::heartbeat_thread), "Panicbox heartbeat");
    if state::cfg().live {
        spawn(Some(live::live_thread), "Panicbox live");
    }
}

// The loader calls the DLL entry point by this name.
#[allow(non_snake_case)]
#[unsafe(no_mangle)]
pub extern "system" fn DllMain(module: HMODULE, reason: u32, reserved: *mut c_void) -> i32 {
    match reason {
        DLL_PROCESS_ATTACH => attach(module),
        DLL_THREAD_ATTACH | DLL_THREAD_DETACH if ATTACHED.load(Relaxed) => {
            if reason == DLL_THREAD_ATTACH {
                watch::on_thread_attach();
            }
            events::on_thread(reason == DLL_THREAD_ATTACH);
        }
        DLL_PROCESS_DETACH if ATTACHED.load(Relaxed) => {
            window::STOP.store(true, Relaxed);
            let mut buf = [0u8; 512];
            jsonl::begin(&mut buf, "exit")
                .str("reason", if reserved.is_null() { "unload" } else { "process_exit" })
                .int("exceptions", exceptions::TOTAL.load(Relaxed))
                .int("sites", exceptions::DISTINCT.load(Relaxed))
                .int("hangs", window::HANG_COUNT.load(Relaxed))
                .num("longest_hang_ms", window::longest_hang_ms())
                .bool("crashed", exceptions::CRASHED.load(Relaxed))
                .emit();
            log!(
                "process detach ({}); exceptions seen {}, distinct sites {}, hangs {} (longest {:.0} ms){}",
                if reserved.is_null() { "FreeLibrary" } else { "process exiting" },
                exceptions::TOTAL.load(Relaxed),
                exceptions::DISTINCT.load(Relaxed),
                window::HANG_COUNT.load(Relaxed),
                window::longest_hang_ms(),
                if exceptions::CRASHED.load(Relaxed) { ", after an unhandled exception" } else { "" }
            );
        }
        _ => {}
    }
    1
}
