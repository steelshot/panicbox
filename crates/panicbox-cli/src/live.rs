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

//! Client for the plugin's live-query pipe, `\\.\pipe\panicbox-<pid>` (see `docs/live.md`).

use serde_json::Value;
use std::fs::File;
use std::io::{BufRead, BufReader, Write};
use std::time::{Duration, Instant};

const PREFIX: &str = "panicbox-";
/// `ERROR_PIPE_BUSY`: another client is connected; the server takes one client at a time.
const PIPE_BUSY: i32 = 231;
/// `ERROR_FILE_NOT_FOUND`: also returned briefly while the server replaces the pipe instance after a client leaves.
const NOT_FOUND: i32 = 2;

/// Process ids of running games with Panicbox's live pipe open.
pub fn list_pids() -> Vec<u32> {
    let mut pids: Vec<u32> = std::fs::read_dir(r"\\.\pipe\")
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| e.file_name().to_str()?.strip_prefix(PREFIX)?.parse().ok())
        .collect();
    pids.sort_unstable();
    pids.dedup();
    pids
}

/// The given pid, or the only running game; an error naming the candidates otherwise.
pub fn pick(pid: Option<u32>) -> Result<u32, String> {
    if let Some(p) = pid {
        return Ok(p);
    }
    match list_pids().as_slice() {
        [] => Err("no running game with Panicbox live queries found (needs [Live] Enabled=1 or Profile=dev)".into()),
        [p] => Ok(*p),
        many => Err(format!(
            "several games are running ({}); choose one with --pid",
            many.iter().map(u32::to_string).collect::<Vec<_>>().join(", ")
        )),
    }
}

pub struct Conn {
    pipe: File,
    reader: BufReader<File>,
    pub pid: u32,
}

impl Conn {
    pub fn open(pid: u32) -> Result<Self, String> {
        let path = format!(r"\\.\pipe\{PREFIX}{pid}");
        let t0 = Instant::now();
        let pipe = loop {
            match std::fs::OpenOptions::new().read(true).write(true).open(&path) {
                Ok(f) => break f,
                Err(e) if e.raw_os_error() == Some(PIPE_BUSY) && t0.elapsed() < Duration::from_secs(10) => {
                    std::thread::sleep(Duration::from_millis(100));
                }
                Err(e) if e.raw_os_error() == Some(NOT_FOUND) && t0.elapsed() < Duration::from_secs(2) => {
                    std::thread::sleep(Duration::from_millis(50));
                }
                Err(e) => return Err(format!("{path}: {e}")),
            }
        };
        let reader = BufReader::new(pipe.try_clone().map_err(|e| e.to_string())?);
        Ok(Self { pipe, reader, pid })
    }

    /// Sends one command line and returns the parsed response.
    pub fn query(&mut self, line: &str) -> Result<Value, String> {
        let line = line.replace(['\r', '\n'], " ");
        writeln!(self.pipe, "{line}").map_err(|e| format!("write: {e}"))?;
        let mut resp = String::new();
        if self.reader.read_line(&mut resp).map_err(|e| format!("read: {e}"))? == 0 {
            return Err("the game closed the connection".into());
        }
        serde_json::from_str(&resp).map_err(|e| format!("bad response: {e}"))
    }
}

/// One-shot query against a game picked by `pick`.
pub fn query(pid: Option<u32>, line: &str) -> Result<Value, String> {
    Conn::open(pick(pid)?)?.query(line)
}
