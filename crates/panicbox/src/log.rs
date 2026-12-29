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

//! Text log and stats CSV. Writing never allocates: each line or block is formatted on the stack and written with a
//! single `WriteFile` under a re-entrant lock, so concurrent threads cannot interleave inside it.

use crate::clock::now_sec;
use crate::sync::CritSec;
use crate::text::Sb;
use crate::wr;
use core::fmt;
use core::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use windows_sys::Win32::Foundation::{HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::Storage::FileSystem::WriteFile;
use windows_sys::Win32::System::Threading::GetCurrentThreadId;

static LOCK: CritSec = CritSec::new();
static LOG: AtomicUsize = AtomicUsize::new(0);
static CSV: AtomicUsize = AtomicUsize::new(0);
static JSONL: AtomicUsize = AtomicUsize::new(0);

pub fn init() {
    LOCK.init();
}

pub fn set_outputs(log: HANDLE, csv: HANDLE, jsonl: HANDLE) {
    let v = |h: HANDLE| if h == INVALID_HANDLE_VALUE { 0 } else { h as usize };
    LOG.store(v(log), Relaxed);
    CSV.store(v(csv), Relaxed);
    JSONL.store(v(jsonl), Relaxed);
}

pub fn is_open() -> bool {
    LOG.load(Relaxed) != 0
}

fn write_raw(h: usize, parts: &[&[u8]]) {
    if h == 0 {
        return;
    }
    let _g = LOCK.lock();
    for p in parts {
        let mut w = 0u32;
        unsafe { WriteFile(h as HANDLE, p.as_ptr(), p.len() as u32, &mut w, core::ptr::null_mut()) };
    }
}

fn prefix(sb: &mut Sb<'_>) {
    wr!(sb, "[{:10.3} {:6}] ", now_sec(), unsafe { GetCurrentThreadId() });
}

pub fn line(args: fmt::Arguments<'_>) {
    let mut buf = [0u8; 4096];
    let mut sb = Sb::new(&mut buf[..4094]);
    prefix(&mut sb);
    wr!(sb, "{args}");
    let n = sb.len();
    buf[n] = b'\r';
    buf[n + 1] = b'\n';
    write_raw(LOG.load(Relaxed), &[&buf[..n + 2]]);
}

/// Writes a pre-formatted multi-line block (lines separated by CRLF) with one timestamp prefix.
pub fn block(body: &[u8]) {
    let mut hdr = [0u8; 64];
    let mut sb = Sb::new(&mut hdr);
    prefix(&mut sb);
    let n = sb.len();
    write_raw(LOG.load(Relaxed), &[&hdr[..n], body, b"\r\n"]);
}

pub fn csv(row: &[u8]) {
    write_raw(CSV.load(Relaxed), &[row]);
}

/// One JSON object; the newline is appended here.
pub fn jsonl(obj: &[u8]) {
    write_raw(JSONL.load(Relaxed), &[obj, b"\n"]);
}

#[macro_export]
macro_rules! log {
    ($($arg:tt)*) => { $crate::log::line(format_args!($($arg)*)) };
}
