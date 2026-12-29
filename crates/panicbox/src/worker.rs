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

//! The worker thread: start-up report, then periodic stats, thread reports, exception summaries and code scans.

use crate::clock::now_ms;
use crate::config::Profile;
use crate::ffi::{NTDLL, proc_addr};
use crate::modules::file_version;
use crate::state::{cfg, exe_name};
use crate::text::{FixedStr, Wide};
use crate::window::{MARK_REQUESTED, STOP};
use crate::{codescan, dumps, events, exceptions, jsonl, log, modules, stats, threads, watch, wr};
use core::ffi::{CStr, c_char, c_void};
use core::sync::atomic::Ordering::Relaxed;
use windows_sys::Win32::System::Environment::GetCommandLineW;
use windows_sys::Win32::System::LibraryLoader::{GetModuleFileNameW, GetModuleHandleW};
use windows_sys::Win32::System::SystemInformation::{
    GetLocalTime, GetSystemInfo, GlobalMemoryStatusEx, MEMORYSTATUSEX, OSVERSIONINFOW, SYSTEM_INFO,
};
use windows_sys::Win32::System::Threading::{GetCurrentProcessId, Sleep};

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

fn header() {
    let c = cfg();
    unsafe {
        let st = {
            let mut st = core::mem::zeroed();
            GetLocalTime(&mut st);
            st
        };
        log!(
            "Panicbox {VERSION} started {:04}-{:02}-{:02} {:02}:{:02}:{:02} pid {}",
            st.wYear,
            st.wMonth,
            st.wDay,
            st.wHour,
            st.wMinute,
            st.wSecond,
            GetCurrentProcessId()
        );
        log!(
            "Panicbox is for single-player games. Anti-cheat and anti-tamper (DRM) may treat it as cheating or tampering; such use is unsupported, without warranty, and may get you banned."
        );
        let mut exe = [0u16; 1024];
        let l = GetModuleFileNameW(core::ptr::null_mut(), exe.as_mut_ptr(), 1024) as usize;
        let ver = file_version(&exe[..=l.min(1023)]);
        log!("exe {}{}{ver} base {:p}", Wide(&exe[..l]), if ver.is_empty() { "" } else { " v" }, GetModuleHandleW(core::ptr::null()));
        let cl = GetCommandLineW();
        let mut n = 0;
        while *cl.add(n) != 0 && n < 4096 {
            n += 1;
        }
        log!("cmdline {}", Wide(core::slice::from_raw_parts(cl, n)));

        let mut ov: OSVERSIONINFOW = core::mem::zeroed();
        ov.dwOSVersionInfoSize = size_of::<OSVERSIONINFOW>() as u32;
        let rgv = proc_addr(NTDLL, b"RtlGetVersion\0");
        if rgv != 0 {
            core::mem::transmute::<usize, unsafe extern "system" fn(*mut OSVERSIONINFOW) -> i32>(rgv)(&mut ov);
        }
        let mut si: SYSTEM_INFO = core::mem::zeroed();
        GetSystemInfo(&mut si);
        let mut ms: MEMORYSTATUSEX = core::mem::zeroed();
        ms.dwLength = size_of::<MEMORYSTATUSEX>() as u32;
        GlobalMemoryStatusEx(&mut ms);
        let mut wine = FixedStr::<64>::new();
        let wgv = proc_addr(NTDLL, b"wine_get_version\0");
        if wgv != 0 {
            let v = core::mem::transmute::<usize, unsafe extern "C" fn() -> *const c_char>(wgv)();
            if !v.is_null() {
                wr!(wine, ", Wine {}", CStr::from_ptr(v).to_str().unwrap_or("?"));
            }
        }
        log!(
            "Windows {}.{}.{}{wine}, {} logical CPUs, {:.1} GB RAM ({:.1} GB free)",
            ov.dwMajorVersion,
            ov.dwMinorVersion,
            ov.dwBuildNumber,
            si.dwNumberOfProcessors,
            ms.ullTotalPhys as f64 / 1_073_741_824.0,
            ms.ullAvailPhys as f64 / 1_073_741_824.0
        );
    }
    log!("profile {}, game profile {}", if c.profile == Profile::Dev { "dev" } else { "user" }, c.game.map_or("none", |g| g.name));
    start_event();
    log!(
        "config: stats {}ms, threads {}s top{} sample={}, scan {}s exeDiff={} diskCompare={} iat={}, hang >{}ms dump@{}ms, dumps={} fc={} \
         full={}, mark key 0x{:X}",
        c.stats_interval_ms,
        c.thread_interval_sec,
        c.thread_top_n,
        u8::from(c.sample_busy_threads),
        c.scan_interval_sec,
        u8::from(c.exe_text_diff),
        u8::from(c.disk_compare),
        u8::from(c.iat_watch),
        c.hang_threshold_ms,
        c.hang_dump_ms,
        u8::from(c.crash_dumps),
        c.max_first_chance_dumps,
        u8::from(c.full_memory_dumps),
        c.mark_key
    );
    if c.protect_watch_ignored {
        log!("protect watch: WatchModules is set but ignored; it requires Profile=dev");
    }
    if c.dev_keys_ignored {
        log!("[Detours] and [Watch] settings are ignored; they require Profile=dev");
    }
}

/// First JSONL event: what is running, where, and with which settings.
fn start_event() {
    let c = cfg();
    unsafe {
        let mut st = core::mem::zeroed();
        GetLocalTime(&mut st);
        let mut exe = [0u16; 1024];
        let l = GetModuleFileNameW(core::ptr::null_mut(), exe.as_mut_ptr(), 1024) as usize;
        let ver = file_version(&exe[..=l.min(1023)]);
        let mut ov: OSVERSIONINFOW = core::mem::zeroed();
        ov.dwOSVersionInfoSize = size_of::<OSVERSIONINFOW>() as u32;
        let rgv = proc_addr(NTDLL, b"RtlGetVersion\0");
        if rgv != 0 {
            core::mem::transmute::<usize, unsafe extern "system" fn(*mut OSVERSIONINFOW) -> i32>(rgv)(&mut ov);
        }
        let mut os = FixedStr::<64>::new();
        wr!(os, "{}.{}.{}", ov.dwMajorVersion, ov.dwMinorVersion, ov.dwBuildNumber);
        let mut wine = FixedStr::<64>::new();
        let wgv = proc_addr(NTDLL, b"wine_get_version\0");
        if wgv != 0 {
            let v = core::mem::transmute::<usize, unsafe extern "C" fn() -> *const c_char>(wgv)();
            if !v.is_null() {
                wr!(wine, "{}", CStr::from_ptr(v).to_str().unwrap_or("?"));
            }
        }
        let mut when = FixedStr::<32>::new();
        wr!(when, "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}", st.wYear, st.wMonth, st.wDay, st.wHour, st.wMinute, st.wSecond);
        let mut buf = [0u8; 4096];
        let mut e = jsonl::begin(&mut buf, "start");
        e.str("version", VERSION)
            .str("local_time", when)
            .int("pid", GetCurrentProcessId())
            .str("exe", Wide(&exe[..l]))
            .str("exe_name", exe_name())
            .str("exe_version", ver)
            .str("os", os)
            .str("wine", wine)
            .str("profile", if c.profile == Profile::Dev { "dev" } else { "user" })
            .str("game_profile", c.game.map_or("", |g| g.name));
        e.emit();
    }
}

pub unsafe extern "system" fn worker_thread(_: *mut c_void) -> u32 {
    let c = cfg();
    header();
    dumps::start_helper();
    modules::list_modules();
    watch::start();
    exceptions::refresh_raise_modules();
    codescan::add_disk_modules();
    codescan::scan_exe_iat(true);
    let start = now_ms();
    let (mut last_stats, mut last_threads, mut last_exc, mut last_uef) = (start, start, start, start);
    let mut last_scan = f64::NEG_INFINITY;
    if c.thread_interval_sec > 0 {
        threads::report(1.0, false);
    }
    log!("startup of {} complete", exe_name());
    while !STOP.load(Relaxed) {
        unsafe { Sleep(50) };
        let now = now_ms();
        events::drain();
        dumps::poll_report();
        watch::poll();
        if now - last_stats >= f64::from(c.stats_interval_ms) {
            stats::row((now - last_stats) / 1000.0);
            last_stats = now;
        }
        let forced = MARK_REQUESTED.swap(false, Relaxed);
        if forced || (c.thread_interval_sec > 0 && now - last_threads >= f64::from(c.thread_interval_sec) * 1000.0) {
            threads::report((now - last_threads) / 1000.0, forced);
            last_threads = now;
        }
        if now - last_exc >= f64::from(c.exception_summary_sec) * 1000.0 {
            exceptions::summary();
            last_exc = now;
        }
        if now - last_uef >= 5000.0 {
            exceptions::reassert_filter();
            last_uef = now;
        }
        if c.scan_interval_sec > 0 && now - last_scan >= f64::from(c.scan_interval_sec) * 1000.0 {
            last_scan = now;
            let t0 = now_ms();
            exceptions::refresh_raise_modules();
            codescan::scan_all();
            codescan::scan_exe_iat(false);
            log!("scan took {:.0} ms", now_ms() - t0);
        }
    }
    0
}
