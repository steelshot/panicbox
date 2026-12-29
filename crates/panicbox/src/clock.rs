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
use core::sync::atomic::{AtomicI64, Ordering::Relaxed};
use windows_sys::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};

static FREQ: AtomicI64 = AtomicI64::new(1);
static START: AtomicI64 = AtomicI64::new(0);

pub fn init() {
    let (mut f, mut t) = (0i64, 0i64);
    unsafe {
        QueryPerformanceFrequency(&mut f);
        QueryPerformanceCounter(&mut t);
    }
    FREQ.store(f.max(1), Relaxed);
    START.store(t, Relaxed);
}

/// The `QueryPerformanceCounter` value at attach, which is the same in every process on the machine.
pub fn start_ticks() -> i64 {
    START.load(Relaxed)
}

/// Seconds since the plugin attached.
pub fn now_sec() -> f64 {
    let mut t = 0i64;
    unsafe { QueryPerformanceCounter(&mut t) };
    (t - START.load(Relaxed)) as f64 / FREQ.load(Relaxed) as f64
}

pub fn now_ms() -> f64 {
    now_sec() * 1000.0
}
