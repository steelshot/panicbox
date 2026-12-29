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

//! Live queries (`[Live] Enabled`, on by default in the dev profile): a local named pipe, `\\.\pipe\panicbox-<pid>`,
//! served by its own thread. Clients send one command per line and get one JSON object per line back. Used by
//! `panicbox live` and `panicbox mcp`; the protocol is documented in `docs/live.md`.
//!
//! Remote clients are rejected. Everything here runs outside handlers and may allocate.

use crate::addr::{fmt_addr, is_system_path};
use crate::stack::{thread_name, thread_start};
use crate::state::{cfg, dir, exe_name, out_dir};
use crate::text::{Wide, to_wide};
use crate::window::MARK_REQUESTED;
use crate::{dumps, exceptions, jsonl, log, worker};
use core::ffi::c_void;
use core::sync::atomic::Ordering::Relaxed;
use panicbox_shared::names;
use windows_sys::Win32::Foundation::{CloseHandle, ERROR_PIPE_CONNECTED, GetLastError, HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::Storage::FileSystem::{FlushFileBuffers, PIPE_ACCESS_DUPLEX, ReadFile, WriteFile};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, MODULEENTRY32W, Module32FirstW, Module32NextW, TH32CS_SNAPMODULE, TH32CS_SNAPTHREAD, THREADENTRY32,
    Thread32First, Thread32Next,
};
use windows_sys::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE,
    PIPE_UNLIMITED_INSTANCES, PIPE_WAIT,
};
use windows_sys::Win32::System::Threading::{GetCurrentProcessId, OpenThread, Sleep, THREAD_QUERY_INFORMATION};

const RESPONSE_CAP: usize = 1 << 20;
const COMMANDS: &[&str] = &["help", "status", "exceptions", "modules", "threads", "log [lines]", "mark [text]", "dump", "report", "config"];

pub unsafe extern "system" fn live_thread(_: *mut c_void) -> u32 {
    let pid = unsafe { GetCurrentProcessId() };
    let name = format!(r"\\.\pipe\panicbox-{pid}");
    let wname = to_wide(&name);
    log!("live: serving {name}");
    let mut out = vec![0u8; RESPONSE_CAP];
    loop {
        let h = unsafe {
            CreateNamedPipeW(
                wname.as_ptr(),
                PIPE_ACCESS_DUPLEX,
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                PIPE_UNLIMITED_INSTANCES,
                64 * 1024,
                64 * 1024,
                0,
                core::ptr::null(),
            )
        };
        if h == INVALID_HANDLE_VALUE {
            log!("live: could not create the pipe (error {}); live queries disabled", unsafe { GetLastError() });
            return 0;
        }
        if unsafe { ConnectNamedPipe(h, core::ptr::null_mut()) } != 0 || unsafe { GetLastError() } == ERROR_PIPE_CONNECTED {
            session(h, &mut out);
        }
        unsafe {
            DisconnectNamedPipe(h);
            CloseHandle(h);
        }
    }
}

fn session(h: HANDLE, out: &mut [u8]) {
    let mut pending = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        let mut got = 0u32;
        if unsafe { ReadFile(h, chunk.as_mut_ptr(), chunk.len() as u32, &mut got, core::ptr::null_mut()) } == 0 || got == 0 {
            return;
        }
        pending.extend_from_slice(&chunk[..got as usize]);
        while let Some(nl) = pending.iter().position(|&b| b == b'\n') {
            let line: Vec<u8> = pending.drain(..=nl).collect();
            let line = String::from_utf8_lossy(&line);
            let line = line.trim();
            if line.is_empty() {
                continue;
            }
            if line == "quit" {
                return;
            }
            let resp = handle(line, out);
            if !write_all(h, resp) || !write_all(h, b"\n") {
                return;
            }
            unsafe { FlushFileBuffers(h) };
        }
        if pending.len() > 64 * 1024 {
            return;
        }
    }
}

fn write_all(h: HANDLE, mut b: &[u8]) -> bool {
    while !b.is_empty() {
        let mut n = 0u32;
        if unsafe { WriteFile(h, b.as_ptr(), b.len().min(64 * 1024) as u32, &mut n, core::ptr::null_mut()) } == 0 || n == 0 {
            return false;
        }
        b = &b[n as usize..];
    }
    true
}

fn error<'a>(out: &'a mut [u8], cmd: &str, msg: &str) -> &'a [u8] {
    let mut e = jsonl::begin(out, "error");
    e.str("command", cmd).str("message", msg);
    let n = e.finish().map_or(0, <[u8]>::len);
    &out[..n]
}

/// Runs one command; the response is a single-line JSON object with `ev` set to the command name.
fn handle<'a>(line: &str, out: &'a mut [u8]) -> &'a [u8] {
    let (cmd, arg) = line.split_once(' ').map_or((line, ""), |(c, a)| (c, a.trim()));
    let cmd = cmd.to_ascii_lowercase();
    // Leave room to close open arrays and the object when a list is cut short.
    const RESERVE: usize = 512;
    let mut e = jsonl::begin(out, &cmd);
    match cmd.as_str() {
        "help" => {
            e.arr("commands");
            COMMANDS.iter().for_each(|c| _ = e.str("", c));
            e.end_arr();
        }
        "status" => {
            let c = cfg();
            e.str("version", worker::VERSION)
                .int("pid", unsafe { GetCurrentProcessId() })
                .str("exe", exe_name())
                .str("dir", dir().display())
                .str("profile", if c.profile == crate::config::Profile::Dev { "dev" } else { "user" })
                .str("game_profile", c.game.map_or("", |g| g.name))
                .int("exceptions", exceptions::TOTAL.load(Relaxed))
                .int("exception_sites", exceptions::DISTINCT.load(Relaxed))
                .bool("crashed", exceptions::CRASHED.load(Relaxed))
                .bool("report_pending", dumps::report_pending());
        }
        "exceptions" => {
            let mut sites = Vec::new();
            exceptions::for_each_site(|s| sites.push(s));
            sites.sort_by_key(|s| core::cmp::Reverse(s.count.load(Relaxed)));
            e.arr("sites");
            let mut truncated = false;
            for s in sites {
                let Some((site, module, system)) = s.site() else { continue };
                if e.room() < RESERVE {
                    truncated = true;
                    break;
                }
                let code = s.code.load(Relaxed);
                e.obj("")
                    .hex("code", u64::from(code))
                    .str("name", exceptions::name(code))
                    .int("count", s.count.load(Relaxed))
                    .str("site", site)
                    .str("module", module)
                    .bool("system", system);
                if let Some(d) = s.desc() {
                    e.str("desc", d);
                }
                e.end_obj();
            }
            e.end_arr().bool("truncated", truncated);
        }
        "modules" => unsafe {
            let snap = CreateToolhelp32Snapshot(TH32CS_SNAPMODULE, 0);
            e.arr("modules");
            if snap != INVALID_HANDLE_VALUE {
                let mut me: MODULEENTRY32W = core::mem::zeroed();
                me.dwSize = size_of::<MODULEENTRY32W>() as u32;
                let mut ok = Module32FirstW(snap, &mut me);
                while ok != 0 && e.room() > RESERVE {
                    let path = &me.szExePath[..me.szExePath.iter().position(|&c| c == 0).unwrap_or(0)];
                    let name = &me.szModule[..me.szModule.iter().position(|&c| c == 0).unwrap_or(0)];
                    e.obj("")
                        .str("name", Wide(name))
                        .hex("base", me.modBaseAddr as u64)
                        .hex("size", u64::from(me.modBaseSize))
                        .bool("system", is_system_path(path))
                        .str("path", Wide(path))
                        .end_obj();
                    ok = Module32NextW(snap, &mut me);
                }
                CloseHandle(snap);
            }
            e.end_arr();
        },
        "threads" => unsafe {
            let snap = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0);
            let pid = GetCurrentProcessId();
            e.arr("threads");
            if snap != INVALID_HANDLE_VALUE {
                let mut te: THREADENTRY32 = core::mem::zeroed();
                te.dwSize = size_of::<THREADENTRY32>() as u32;
                let mut ok = Thread32First(snap, &mut te);
                while ok != 0 && e.room() > RESERVE {
                    if te.th32OwnerProcessID == pid {
                        e.obj("").int("tid", te.th32ThreadID);
                        // The start address (ThreadQuerySetWin32StartAddress) needs the full query right, not the limited one.
                        let th = OpenThread(THREAD_QUERY_INFORMATION, 0, te.th32ThreadID);
                        if !th.is_null() {
                            e.str("start", fmt_addr(thread_start(th))).str("name", thread_name(th));
                            CloseHandle(th);
                        }
                        e.end_obj();
                    }
                    ok = Thread32Next(snap, &mut te);
                }
                CloseHandle(snap);
            }
            e.end_arr();
        },
        "log" => {
            let n = arg.parse::<usize>().unwrap_or(50).clamp(1, 2000);
            let text = std::fs::read(out_dir().join(names::LOG)).unwrap_or_default();
            let text = String::from_utf8_lossy(&text);
            let lines: Vec<&str> = text.lines().collect();
            e.arr("lines");
            for l in &lines[lines.len().saturating_sub(n)..] {
                if e.room() < RESERVE {
                    break;
                }
                e.str("", l);
            }
            e.end_arr();
        }
        "mark" => {
            log!("==================== LIVE MARK {arg} ====================");
            let mut buf = [0u8; 512];
            jsonl::begin(&mut buf, "mark").str("source", "live").str("text", arg).emit();
            MARK_REQUESTED.store(true, Relaxed);
            e.bool("ok", true);
        }
        "dump" => {
            // Blocks until the helper has written it; the outcome is in the log (`DUMP live`).
            dumps::request(core::ptr::null(), "live");
            e.bool("requested", true);
        }
        "report" => {
            let accepted = dumps::request_report("live");
            let mut waited = 0;
            while accepted && dumps::report_pending() && waited < 180_000 {
                unsafe { Sleep(200) };
                waited += 200;
            }
            e.bool("accepted", accepted).bool("done", accepted && !dumps::report_pending());
            if let Some(p) = dumps::last_report_path().filter(|_| accepted) {
                e.str("path", p);
            }
        }
        "config" => {
            let ini = std::fs::read(dir().join(names::INI)).unwrap_or_default();
            e.str("ini", String::from_utf8_lossy(&ini));
        }
        _ => return error(out, &cmd, "unknown command; try help"),
    }
    let n = e.finish().map_or(0, <[u8]>::len);
    if n == 0 {
        return error(out, &cmd, "response too large");
    }
    &out[..n]
}
