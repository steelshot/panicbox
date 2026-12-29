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

//! Request block, object names and the INI reader shared between the plugin (in the game and as the dump helper) and
//! the `panicbox` CLI.

use std::path::{Path, PathBuf};

pub mod ini;

/// File and directory names. `INI` and `OUT_DIR` are relative to the directory that contains the plugin; the rest are
/// relative to `OUT_DIR`.
pub mod names {
    pub const INI: &str = "Panicbox.ini";
    pub const OUT_DIR: &str = "Panicbox";
    pub const LOG: &str = "panicbox.log";
    pub const LOG_PREV: &str = "panicbox.prev.log";
    pub const JSONL: &str = "events.jsonl";
    pub const JSONL_PREV: &str = "events.prev.jsonl";
    pub const CSV: &str = "stats.csv";
    pub const CSV_PREV: &str = "stats.prev.csv";
    pub const SUMMARY: &str = "summary.txt";
    pub const DUMPS_DIR: &str = "dumps";
    pub const REPORTS_DIR: &str = "reports";
}

/// The output folder for a plugin in `plugin_dir`.
pub fn out_dir(plugin_dir: &Path) -> PathBuf {
    plugin_dir.join(names::OUT_DIR)
}

pub const MAX_PATH: usize = 260;

/// Shared-memory request block between the game and the dump helper. Layout is fixed (`repr(C)`) because two
/// processes map it.
#[repr(C)]
pub struct DumpShared {
    pub tid: u32,
    pub dump_type: u32,
    /// `EXCEPTION_POINTERS*` in the game's address space, or 0.
    pub ep: u64,
    pub ok: i32,
    pub err: u32,
    pub path: [u16; MAX_PATH],
    /// Report bundle written in response to the `Report` event (empty if it failed), then `ReportDone` is set.
    pub report_path: [u16; MAX_PATH],
    /// The plugin's clock origin (`QueryPerformanceCounter` ticks), so the helper can time events it writes after the
    /// game has exited.
    pub clock_start: i64,
}

/// Writes `Local\PanicboxDump<kind>_<pid>` as a NUL-terminated UTF-16 string into `out`.
pub fn dump_object_name(out: &mut [u16; 64], kind: &str, pid: u32) {
    let mut n = 0;
    let mut push = |c: u16| {
        if n < out.len() - 1 {
            out[n] = c;
            n += 1;
        }
    };
    for b in "Local\\PanicboxDump".bytes().chain(kind.bytes()).chain("_".bytes()) {
        push(u16::from(b));
    }
    let mut digits = [0u8; 10];
    let mut d = 0;
    let mut v = pid;
    loop {
        digits[d] = b'0' + (v % 10) as u8;
        d += 1;
        v /= 10;
        if v == 0 {
            break;
        }
    }
    while d > 0 {
        d -= 1;
        push(u16::from(digits[d]));
    }
    out[n] = 0;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn object_name() {
        let mut out = [0u16; 64];
        dump_object_name(&mut out, "Req", 4012);
        let end = out.iter().position(|&c| c == 0).unwrap();
        let s: [u8; 64] = core::array::from_fn(|i| out[i] as u8);
        assert_eq!(&s[..end], b"Local\\PanicboxDumpReq_4012");
    }
}
