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

//! `Panicbox\stats.csv`: one row per interval with process CPU, memory, handles, threads, heartbeat latency, exception
//! rate and free system memory.

use crate::clock::{now_ms, now_sec};
use crate::sync::Racy;
use crate::text::Sb;
use crate::threads::ft;
use crate::window::{HANG_ACTIVE, HB_PENDING, HB_SENT, HB_STATS};
use crate::{exceptions, log, threads, wr};
use core::sync::atomic::Ordering::Relaxed;
use windows_sys::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX};
use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessHandleCount, GetProcessTimes};

const HEADER: &str = "t_s,cpu_pct_of_core,working_set_mb,private_mb,pagefaults_per_s,handles,threads,hb_max_ms,hb_avg_ms,hb_samples,\
exceptions_per_s,sys_avail_mb,hang\r\n";

struct Prev {
    cpu: u64,
    page_faults: u32,
    exceptions: i32,
    header: bool,
}
/// Worker-thread-only.
static PREV: Racy<Prev> = Racy::new(Prev { cpu: 0, page_faults: 0, exceptions: 0, header: false });

pub fn row(dt_sec: f64) {
    let prev = unsafe { &mut *PREV.get() };
    if !prev.header {
        log::csv(HEADER.as_bytes());
        prev.header = true;
    }
    unsafe {
        let proc = GetCurrentProcess();
        let (mut c, mut e, mut k, mut u) = core::mem::zeroed();
        GetProcessTimes(proc, &mut c, &mut e, &mut k, &mut u);
        let cpu = ft(k) + ft(u);
        let mut pm: PROCESS_MEMORY_COUNTERS_EX = core::mem::zeroed();
        pm.cb = size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32;
        GetProcessMemoryInfo(proc, (&raw mut pm).cast::<PROCESS_MEMORY_COUNTERS>(), pm.cb);
        let mut handles = 0u32;
        GetProcessHandleCount(proc, &mut handles);
        let mut ms: MEMORYSTATUSEX = core::mem::zeroed();
        ms.dwLength = size_of::<MEMORYSTATUSEX>() as u32;
        GlobalMemoryStatusEx(&mut ms);
        let (mut hb_max, hb_avg, hb_n) = HB_STATS.with(|s| {
            let r = (s.max, if s.n > 0 { s.sum / f64::from(s.n) } else { 0.0 }, s.n);
            *s = Default::default();
            r
        });
        if HB_PENDING.load(Relaxed) {
            hb_max = hb_max.max(now_ms() - f64::from_bits(HB_SENT.load(Relaxed)));
        }
        let exc = exceptions::TOTAL.load(Relaxed);
        let mut buf = [0u8; 512];
        let mut sb = Sb::new(&mut buf);
        wr!(
            sb,
            "{:.1},{:.1},{:.0},{:.0},{:.0},{handles},{},{hb_max:.1},{hb_avg:.2},{hb_n},{:.1},{:.0},{}\r\n",
            now_sec(),
            if prev.cpu != 0 { cpu.saturating_sub(prev.cpu) as f64 / (dt_sec * 1e5) } else { 0.0 },
            pm.WorkingSetSize as f64 / 1_048_576.0,
            pm.PrivateUsage as f64 / 1_048_576.0,
            if prev.page_faults != 0 { f64::from(pm.PageFaultCount.wrapping_sub(prev.page_faults)) / dt_sec } else { 0.0 },
            threads::ALIVE.load(Relaxed),
            f64::from(exc - prev.exceptions) / dt_sec,
            ms.ullAvailPhys as f64 / 1_048_576.0,
            u8::from(HANG_ACTIVE.load(Relaxed))
        );
        log::csv(sb.bytes());
        prev.cpu = cpu;
        prev.page_faults = pm.PageFaultCount;
        prev.exceptions = exc;
    }
}
