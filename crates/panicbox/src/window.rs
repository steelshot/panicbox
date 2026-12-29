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

//! Window tracking and hang detection. A `WM_NULL` round trip through the game window's message pump measures how long
//! the window thread goes without pumping (load stalls, freezes, deadlocks). Everything here runs on the heartbeat
//! thread unless noted.

use crate::addr::fmt_addr;
use crate::clock::now_ms;
use crate::stack::{fmt_frames, sample_thread};
use crate::state::cfg;
use crate::sync::{Racy, SrwCell};
use crate::text::{FixedStr, Sb, Wide, wide_contains, wide_eq_ignore_case};
use crate::{dumps, ffi, jsonl, log, wr};
use core::ffi::c_void;
use core::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicU64, Ordering::Relaxed};
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT};
use windows_sys::Win32::System::Threading::GetCurrentProcessId;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_CONTROL};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, EnumWindows, GCLP_WNDPROC, GW_OWNER, GWLP_WNDPROC, GetClassLongPtrW, GetClassNameW, GetWindow, GetWindowLongPtrW,
    GetWindowRect, GetWindowThreadProcessId, IsWindow, IsWindowVisible, MSG, MsgWaitForMultipleObjects, PM_REMOVE, PeekMessageW,
    QS_ALLINPUT, SendMessageCallbackW, WM_NULL,
};

pub static STOP: AtomicBool = AtomicBool::new(false);
/// Read by the stats writer.
pub static HANG_ACTIVE: AtomicBool = AtomicBool::new(false);
pub static HANG_COUNT: AtomicI32 = AtomicI32::new(0);
static HANG_MAX_EVER: AtomicU64 = AtomicU64::new(0);
pub static MARK_REQUESTED: AtomicBool = AtomicBool::new(false);
static MAIN_TID: AtomicU32 = AtomicU32::new(0);
pub static HB_PENDING: AtomicBool = AtomicBool::new(false);
/// `f64` bits of the time the pending heartbeat was sent.
pub static HB_SENT: AtomicU64 = AtomicU64::new(0);

#[derive(Default)]
pub struct HbStats {
    pub max: f64,
    pub sum: f64,
    pub n: u32,
}
pub static HB_STATS: SrwCell<HbStats> = SrwCell::new(HbStats { max: 0.0, sum: 0.0, n: 0 });

pub fn longest_hang_ms() -> f64 {
    f64::from_bits(HANG_MAX_EVER.load(Relaxed))
}

struct WndState {
    windows: Vec<(HWND, isize)>,
    main: HWND,
    main_proc: isize,
}
/// Heartbeat-thread-only.
static WND: Racy<WndState> = Racy::new(WndState { windows: Vec::new(), main: core::ptr::null_mut(), main_proc: 0 });

unsafe extern "system" fn enum_cb(h: HWND, lp: LPARAM) -> i32 {
    unsafe {
        let mut pid = 0;
        GetWindowThreadProcessId(h, &mut pid);
        if pid == GetCurrentProcessId() {
            (*(lp as *mut Vec<HWND>)).push(h);
        }
    }
    1
}

fn class_name(h: HWND) -> [u16; 128] {
    let mut cls = [0u16; 128];
    unsafe { GetClassNameW(h, cls.as_mut_ptr(), 128) };
    cls
}

fn describe_window(h: HWND, what: &str) {
    let cls = class_name(h);
    let mut title = [0u16; 128];
    ffi::internal_window_text(h, &mut title);
    unsafe {
        let mut r: RECT = core::mem::zeroed();
        GetWindowRect(h, &mut r);
        let tid = GetWindowThreadProcessId(h, core::ptr::null_mut());
        let probe = wide_contains(&cls, "Dummy") || wide_contains(&cls, "Probe");
        log!(
            "WINDOW {what} hwnd={h:p} class=\"{}\" title=\"{}\" {}x{} {} tid={tid} wndproc={} classproc={}{}",
            Wide(&cls),
            Wide(&title),
            r.right - r.left,
            r.bottom - r.top,
            if IsWindowVisible(h) != 0 { "visible" } else { "hidden" },
            fmt_addr(GetWindowLongPtrW(h, GWLP_WNDPROC) as usize),
            fmt_addr(GetClassLongPtrW(h, GCLP_WNDPROC)),
            if probe { "  ** probe/dummy window (overlay-style D3D probe) **" } else { "" }
        );
        let mut buf = [0u8; 1024];
        jsonl::begin(&mut buf, "window")
            .str("what", what)
            .hex("hwnd", h as u64)
            .str("class", Wide(&cls))
            .str("title", Wide(&title))
            .int("tid", tid)
            .addr("wndproc", GetWindowLongPtrW(h, GWLP_WNDPROC) as usize)
            .emit();
    }
}

fn window_scan() {
    let st = unsafe { &mut *WND.get() };
    let mut found: Vec<HWND> = Vec::new();
    unsafe { EnumWindows(Some(enum_cb), (&raw mut found) as LPARAM) };
    for h in found {
        if !st.windows.iter().any(|w| w.0 == h) && st.windows.len() < 256 {
            st.windows.push((h, unsafe { GetWindowLongPtrW(h, GWLP_WNDPROC) }));
            describe_window(h, "new");
        }
    }
    st.windows.retain(|w| {
        let alive = unsafe { IsWindow(w.0) } != 0;
        if !alive {
            log!("WINDOW gone hwnd={:p}", w.0);
        }
        alive
    });
    // Main window: the largest visible unowned window, preferring the configured class.
    let want = cfg().main_window_class.as_deref();
    let mut best: (HWND, i64, bool) = (core::ptr::null_mut(), 0, false);
    for &(h, _) in &st.windows {
        unsafe {
            if IsWindowVisible(h) == 0 || !GetWindow(h, GW_OWNER).is_null() {
                continue;
            }
            let mut r: RECT = core::mem::zeroed();
            GetWindowRect(h, &mut r);
            let area = i64::from(r.right - r.left) * i64::from(r.bottom - r.top);
            let preferred = want.is_some_and(|c| wide_eq_ignore_case(&class_name(h), c));
            if (preferred, area) > (best.2, best.1) {
                best = (h, area, preferred);
            }
        }
    }
    let best = best.0;
    if best != st.main {
        st.main = best;
        MAIN_TID.store(if best.is_null() { 0 } else { unsafe { GetWindowThreadProcessId(best, core::ptr::null_mut()) } }, Relaxed);
        st.main_proc = if best.is_null() { 0 } else { unsafe { GetWindowLongPtrW(best, GWLP_WNDPROC) } };
        if !best.is_null() {
            describe_window(best, "main");
        }
    } else if !st.main.is_null() {
        let p = unsafe { GetWindowLongPtrW(st.main, GWLP_WNDPROC) };
        if p != st.main_proc {
            log!(
                "WNDPROC of main window changed: {} -> {} (subclassed by the latter)",
                fmt_addr(st.main_proc as usize),
                fmt_addr(p as usize)
            );
            let mut buf = [0u8; 1024];
            jsonl::begin(&mut buf, "wndproc_changed").addr("from", st.main_proc as usize).addr("to", p as usize).emit();
            st.main_proc = p;
        }
    }
}

unsafe extern "system" fn hb_cb(_: HWND, _: u32, _: usize, _: LRESULT) {
    let lat = now_ms() - f64::from_bits(HB_SENT.load(Relaxed));
    HB_STATS.with(|s| {
        s.max = s.max.max(lat);
        s.sum += lat;
        s.n += 1;
    });
    if HANG_ACTIVE.swap(false, Relaxed) {
        log!("HANG end: window thread {} pumped again after {lat:.0} ms", MAIN_TID.load(Relaxed));
        let mut buf = [0u8; 256];
        jsonl::begin(&mut buf, "hang_end").int("thread", MAIN_TID.load(Relaxed)).num("ms", lat).emit();
        if lat > longest_hang_ms() {
            HANG_MAX_EVER.store(lat.to_bits(), Relaxed);
        }
    }
    HB_PENDING.store(false, Relaxed);
}

/// Logs a stack sample of `tid` and emits it as a `sample` event of the given kind (`hang` or `mark`).
fn log_sample(why: &str, kind: &str, elapsed_ms: f64, tid: u32) {
    let mut fr = [0usize; 24];
    let n = sample_thread(tid, &mut fr);
    let mut buf = [0u8; 8192];
    let mut sb = Sb::new(&mut buf);
    wr!(sb, "{why}: stack of thread {tid}");
    fmt_frames(&mut sb, &fr[..n], "    ");
    log::block(sb.bytes());
    jsonl::begin(&mut buf, "sample").str("kind", kind).int("thread", tid).num("elapsed_ms", elapsed_ms).frames("stack", &fr[..n]).emit();
}

pub unsafe extern "system" fn heartbeat_thread(_: *mut c_void) -> u32 {
    let c = cfg();
    let (mut last_send, mut last_win, mut next_sample, mut last_key) = (0.0, -1e9, 0.0, 0.0);
    let (mut samples, mut dumped, mut key_down, mut marks) = (0, false, false, 0);
    while !STOP.load(Relaxed) {
        let mut now = now_ms();
        if now - last_win >= f64::from(c.window_interval_sec) * 1000.0 {
            window_scan();
            last_win = now;
        }
        let main = unsafe { (*WND.get()).main };
        let main_tid = MAIN_TID.load(Relaxed);
        if !HB_PENDING.load(Relaxed) && !main.is_null() && now - last_send >= f64::from(c.heartbeat_interval_ms) {
            HB_SENT.store(now.to_bits(), Relaxed);
            last_send = now;
            HB_PENDING.store(true, Relaxed);
            if unsafe { SendMessageCallbackW(main, WM_NULL, 0, 0, Some(hb_cb), 0) } == 0 {
                HB_PENDING.store(false, Relaxed);
            }
        }
        unsafe {
            // Callbacks for SendMessageCallbackW are delivered to this thread while it pumps messages.
            MsgWaitForMultipleObjects(0, core::ptr::null(), 0, 15, QS_ALLINPUT);
            let mut m: MSG = core::mem::zeroed();
            while PeekMessageW(&mut m, core::ptr::null_mut(), 0, 0, PM_REMOVE) != 0 {
                DispatchMessageW(&m);
            }
        }
        now = now_ms();
        if HB_PENDING.load(Relaxed) {
            let el = now - f64::from_bits(HB_SENT.load(Relaxed));
            let active = HANG_ACTIVE.load(Relaxed);
            if !active && el >= f64::from(c.hang_threshold_ms) {
                HANG_ACTIVE.store(true, Relaxed);
                HANG_COUNT.fetch_add(1, Relaxed);
                samples = 0;
                dumped = false;
                log!("HANG start: window thread {main_tid} has not pumped messages for {el:.0} ms");
                let mut buf = [0u8; 256];
                jsonl::begin(&mut buf, "hang_start").int("thread", main_tid).num("ms", el).emit();
                log_sample("HANG sample", "hang", el, main_tid);
                next_sample = now + 1000.0;
            } else if active && now >= next_sample && samples < 8 {
                samples += 1;
                let mut why = FixedStr::<64>::new();
                wr!(why, "HANG sample +{el:.0} ms");
                log_sample(why.as_str(), "hang", el, main_tid);
                next_sample = now + 1000.0;
            }
            if HANG_ACTIVE.load(Relaxed) && !dumped && el >= f64::from(c.hang_dump_ms) && c.crash_dumps {
                dumped = true;
                if dumps::HANG_DUMPS.fetch_add(1, Relaxed) < c.max_hang_dumps {
                    dumps::request(core::ptr::null(), "hang");
                }
            }
            if el > 60_000.0 && (main.is_null() || unsafe { IsWindow(main) } == 0) {
                HB_PENDING.store(false, Relaxed);
            }
        }
        if c.mark_key != 0 {
            let down = unsafe { GetAsyncKeyState(c.mark_key) } as u16 & 0x8000 != 0;
            let ctrl = unsafe { GetAsyncKeyState(i32::from(VK_CONTROL)) } as u16 & 0x8000 != 0;
            if down && !key_down && now - last_key > 500.0 && ctrl && c.bundle_hotkey {
                last_key = now;
                dumps::request_report("hotkey");
            } else if down && !key_down && now - last_key > 500.0 {
                last_key = now;
                marks += 1;
                log!("==================== USER MARK #{marks} ====================");
                let mut buf = [0u8; 256];
                jsonl::begin(&mut buf, "mark").int("n", marks).emit();
                if main_tid != 0 {
                    log_sample("MARK sample (window thread)", "mark", 0.0, main_tid);
                }
                MARK_REQUESTED.store(true, Relaxed);
            }
            key_down = down;
        }
    }
    0
}
