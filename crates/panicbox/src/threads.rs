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

//! Periodic per-thread CPU report, grouped by start module, with optional stack samples of the busiest threads.

use crate::addr::fmt_addr;
use crate::clock::now_sec;
use crate::events::{THREAD_ATTACH, THREAD_DETACH};
use crate::stack::{sample_thread, thread_name, thread_start};
use crate::state::cfg;
use crate::sync::Racy;
use crate::text::{FixedStr, Sb};
use crate::{jsonl, log, wr};
use core::sync::atomic::{AtomicI32, Ordering::Relaxed};
use windows_sys::Win32::Foundation::{CloseHandle, FILETIME, HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next,
};
use windows_sys::Win32::System::Threading::{GetCurrentProcessId, GetThreadTimes, OpenThread, THREAD_QUERY_INFORMATION};

pub static ALIVE: AtomicI32 = AtomicI32::new(0);

struct Th {
    h: HANDLE,
    tid: u32,
    last_cpu: u64,
    delta: u64,
    seen: bool,
    born: f64,
    start: FixedStr<200>,
    name: FixedStr<64>,
}

struct State {
    threads: Vec<Th>,
    baseline_done: bool,
}

/// Worker-thread-only.
static STATE: Racy<State> = Racy::new(State { threads: Vec::new(), baseline_done: false });

pub fn ft(f: FILETIME) -> u64 {
    (u64::from(f.dwHighDateTime) << 32) | u64::from(f.dwLowDateTime)
}

fn thread_cpu(h: HANDLE) -> u64 {
    unsafe {
        let (mut c, mut e, mut k, mut u) = core::mem::zeroed();
        if GetThreadTimes(h, &mut c, &mut e, &mut k, &mut u) == 0 {
            return 0;
        }
        ft(k) + ft(u)
    }
}

/// Worker-thread-only output buffer.
static BIG: Racy<[u8; 32768]> = Racy::new([0; 32768]);

pub fn report(interval_sec: f64, forced: bool) {
    // Handles stay open per tracked thread, so CPU time of threads that exit during the interval is still counted.
    let st = unsafe { &mut *STATE.get() };
    let snap = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0) };
    if snap == INVALID_HANDLE_VALUE {
        return;
    }
    let pid = unsafe { GetCurrentProcessId() };
    st.threads.iter_mut().for_each(|t| t.seen = false);
    let mut alive = 0;
    unsafe {
        let mut te: THREADENTRY32 = core::mem::zeroed();
        te.dwSize = size_of::<THREADENTRY32>() as u32;
        let mut ok = Thread32First(snap, &mut te);
        while ok != 0 {
            if te.th32OwnerProcessID == pid {
                alive += 1;
                if let Some(t) = st.threads.iter_mut().find(|t| t.tid == te.th32ThreadID) {
                    t.seen = true;
                } else {
                    let h = OpenThread(THREAD_QUERY_INFORMATION, 0, te.th32ThreadID);
                    if !h.is_null() {
                        st.threads.push(Th {
                            h,
                            tid: te.th32ThreadID,
                            last_cpu: if st.baseline_done { 0 } else { thread_cpu(h) },
                            delta: 0,
                            seen: true,
                            born: now_sec(),
                            start: fmt_addr(thread_start(h)),
                            name: FixedStr::new(),
                        });
                    }
                }
            }
            ok = Thread32Next(snap, &mut te);
        }
        CloseHandle(snap);
    }
    st.baseline_done = true;
    for t in st.threads.iter_mut() {
        if t.seen && t.name.is_empty() {
            let n = thread_name(t.h);
            wr!(t.name, "{n}");
        }
        let c = thread_cpu(t.h);
        t.delta = c.saturating_sub(t.last_cpu);
        t.last_cpu = c;
        // Exits of threads that used at least 0.5 s CPU in total.
        if !t.seen && c >= 5_000_000 {
            log!(
                "THREAD exit tid {} start={} {} after {:.1}s, total CPU {:.2}s",
                t.tid,
                t.start,
                t.name,
                now_sec() - t.born,
                c as f64 / 1e7
            );
        }
    }
    ALIVE.store(alive, Relaxed);

    // FILETIME units -> % of one core.
    let scale = 100.0 / (interval_sec * 1e7);
    let total: u64 = st.threads.iter().map(|t| t.delta).sum();
    let big = unsafe { &mut *BIG.get() };
    let mut sb = Sb::new(big);
    wr!(
        sb,
        "THREADS {}{interval_sec:.1}s: {alive} alive, CPU {:.0}% of one core (attach {} / detach {} so far)",
        if forced { "[MARK] " } else { "" },
        total as f64 * scale,
        THREAD_ATTACH.load(Relaxed),
        THREAD_DETACH.load(Relaxed)
    );
    let mut agg: Vec<(FixedStr<200>, u64, u32)> = Vec::new();
    for t in &st.threads {
        let mut m = t.start;
        m.truncate_at_last(b'+');
        match agg.iter_mut().find(|a| a.0.as_str() == m.as_str()) {
            Some(a) => {
                a.1 += t.delta;
                a.2 += 1;
            }
            None => agg.push((m, t.delta, 1)),
        }
    }
    agg.sort_by_key(|a| core::cmp::Reverse(a.1));
    {
        let mut jb = [0u8; 4096];
        let mut e = jsonl::begin(&mut jb, "threads");
        e.int("alive", alive).num("cpu_pct", total as f64 * scale).num("interval_s", interval_sec).bool("forced", forced).arr("by_module");
        for (m, cpu, n) in agg.iter().take(12) {
            e.obj("").str("module", m).num("cpu_pct", *cpu as f64 * scale).int("threads", *n).end_obj();
        }
        e.end_arr().emit();
    }
    wr!(sb, "\r\n  by thread start module:");
    for (m, cpu, n) in agg.iter().take(12) {
        wr!(sb, " {m}={:.0}%({n})", *cpu as f64 * scale);
    }
    let mut order: Vec<usize> = (0..st.threads.len()).collect();
    order.sort_by(|&a, &b| st.threads[b].delta.cmp(&st.threads[a].delta));
    for &i in order.iter().take(cfg().thread_top_n) {
        let t = &st.threads[i];
        let pct = t.delta as f64 * scale;
        if pct < 1.0 {
            break;
        }
        wr!(sb, "\r\n  {pct:6.1}%  tid {:<6} {:<40} {}", t.tid, t.start, t.name);
        if cfg().sample_busy_threads {
            let mut fr = [0usize; 8];
            let n = sample_thread(t.tid, &mut fr);
            if n > 0 {
                wr!(sb, "\r\n           now:");
                for (k, &f) in fr[..n].iter().enumerate() {
                    wr!(sb, " {}{}", if k > 0 { "<- " } else { "" }, fmt_addr(f));
                }
            }
        }
    }
    log::block(sb.bytes());
    st.threads.retain(|t| {
        if !t.seen {
            unsafe { CloseHandle(t.h) };
        }
        t.seen
    });
}
