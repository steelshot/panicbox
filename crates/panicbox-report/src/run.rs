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

//! The plugin's JSONL event stream, read back into one structure per run. Reading is tolerant: unknown events and
//! fields are ignored and malformed lines (for example a line cut short by a crash) are counted and skipped.

use serde_json::Value;
use std::collections::BTreeMap;

#[derive(Debug, Default, Clone)]
pub struct Start {
    pub version: String,
    pub local_time: String,
    pub pid: u64,
    pub exe: String,
    pub exe_name: String,
    pub exe_version: String,
    pub os: String,
    pub wine: String,
    pub profile: String,
    pub game_profile: String,
}

#[derive(Debug, Default, Clone)]
pub struct Module {
    pub name: String,
    pub path: String,
    pub version: String,
    pub system: bool,
    /// Seconds since plugin load; 0 for modules already loaded at start.
    pub loaded_at: f64,
    pub unloaded_at: Option<f64>,
    pub loader: Vec<String>,
}

#[derive(Debug, Default, Clone)]
pub struct Exception {
    pub t: f64,
    pub serial: i64,
    pub code: String,
    pub name: String,
    pub at: String,
    pub site: String,
    pub module: String,
    pub system: bool,
    pub access: String,
    pub target: String,
    pub null_call: bool,
    pub thrower: String,
    pub thread_start: String,
    pub thread_name: String,
    pub stack: Vec<String>,
    pub scan: Vec<String>,
}

#[derive(Debug, Default, Clone)]
pub struct SiteCount {
    pub code: String,
    pub name: String,
    pub site: String,
    pub module: String,
    pub system: bool,
    pub count: i64,
}

#[derive(Debug, Default, Clone)]
pub struct Hang {
    pub t: f64,
    pub thread: u64,
    /// `None` while the hang was still going on when the stream ended.
    pub ms: Option<f64>,
    pub samples: Vec<Vec<String>>,
}

#[derive(Debug, Default, Clone)]
pub struct Patch {
    pub module: String,
    pub offset: String,
    pub len: i64,
    pub restored: bool,
    pub chain: Vec<String>,
    pub owner: String,
    pub registered_owner: String,
    pub registered_purpose: String,
}

#[derive(Debug, Default, Clone)]
pub struct Dump {
    pub tag: String,
    pub path: String,
    pub ok: bool,
}

#[derive(Debug, Default, Clone)]
pub struct Hook {
    pub target: String,
    pub owner: String,
    pub purpose: String,
    pub caller: String,
}

#[derive(Debug, Default, Clone)]
pub struct Breadcrumb {
    pub t: f64,
    pub source: String,
    pub text: String,
}

/// An event from an opt-in dev detour or watchpoint (`exec_alloc`, `wndproc_set`, `uef_set`, `veh_add`, `watch_hit`,
/// `protect`): kept generically, with the module that made the call.
#[derive(Debug, Default, Clone)]
pub struct CallerEvent {
    pub ev: String,
    pub t: f64,
    /// Call stack of the caller, innermost first.
    pub caller: Vec<String>,
    pub detail: String,
}

#[derive(Debug, Default, Clone)]
pub struct Exit {
    pub reason: String,
    pub crashed: bool,
}

/// The game's exit code, recorded by the dump helper after the process ended.
#[derive(Debug, Default, Clone)]
pub struct ProcessEnd {
    pub code: u32,
    pub name: String,
}

impl ProcessEnd {
    /// An NTSTATUS error code, such as a fail-fast or an exception that ended the process. `-1` and other application
    /// error codes are not, nor is Ctrl+C in a console.
    pub fn is_failure(&self) -> bool {
        (0xC000_0000..=0xC0FF_FFFF).contains(&self.code) && self.code != 0xC000_013A
    }

    /// Small codes in decimal, status codes in hex.
    pub fn code_text(&self) -> String {
        if self.code < 0x1_0000 { self.code.to_string() } else { format!("0x{:08X}", self.code) }
    }
}

#[derive(Debug, Default)]
pub struct Run {
    pub start: Option<Start>,
    pub modules: Vec<Module>,
    pub exceptions: Vec<Exception>,
    /// Keyed by `(code, site)`; the latest cumulative count wins.
    pub counts: BTreeMap<(String, String), SiteCount>,
    pub total_exceptions: i64,
    pub crash: Option<Exception>,
    pub hangs: Vec<Hang>,
    pub patches: Vec<Patch>,
    pub wndproc_changes: Vec<(String, String)>,
    pub uef_replaced_by: Vec<String>,
    pub dumps: Vec<Dump>,
    pub hooks: Vec<Hook>,
    pub breadcrumbs: Vec<Breadcrumb>,
    /// `(source, key) -> value`; cleared keys are removed.
    pub context: BTreeMap<(String, String), String>,
    pub bundle_files: Vec<(String, String)>,
    pub caller_events: Vec<CallerEvent>,
    pub marks: u64,
    pub exit: Option<Exit>,
    pub process_end: Option<ProcessEnd>,
    pub last_t: f64,
    pub bad_lines: usize,
}

fn s(v: &Value, k: &str) -> String {
    match v.get(k) {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => n.to_string(),
        Some(Value::Bool(b)) => b.to_string(),
        _ => String::new(),
    }
}

fn f(v: &Value, k: &str) -> f64 {
    v.get(k).and_then(Value::as_f64).unwrap_or(0.0)
}

fn i(v: &Value, k: &str) -> i64 {
    v.get(k).and_then(Value::as_i64).unwrap_or(0)
}

fn b(v: &Value, k: &str) -> bool {
    v.get(k).and_then(Value::as_bool).unwrap_or(false)
}

fn list(v: &Value, k: &str) -> Vec<String> {
    v.get(k).and_then(Value::as_array).map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect()).unwrap_or_default()
}

fn parse_hex(s: &str) -> Option<u64> {
    u64::from_str_radix(s.trim_start_matches("0x").trim_start_matches("0X"), 16).ok()
}

/// Module part of a `module+0xoffset` frame.
pub fn frame_module(frame: &str) -> &str {
    frame.rsplit_once('+').map_or(frame, |(m, _)| m)
}

fn exception(v: &Value) -> Exception {
    Exception {
        t: f(v, "t"),
        serial: i(v, "serial"),
        code: s(v, "code"),
        name: s(v, "name"),
        at: s(v, "at"),
        site: s(v, "site"),
        module: s(v, "module"),
        system: b(v, "system"),
        access: s(v, "access"),
        target: s(v, "target"),
        null_call: b(v, "null_call"),
        thrower: s(v, "thrower"),
        thread_start: s(v, "thread_start"),
        thread_name: s(v, "thread_name"),
        stack: list(v, "stack"),
        scan: list(v, "scan"),
    }
}

impl Run {
    pub fn parse(text: &str) -> Self {
        let mut r = Run::default();
        for line in text.lines().map(str::trim).filter(|l| !l.is_empty()) {
            match serde_json::from_str::<Value>(line) {
                Ok(v) => r.add(&v),
                Err(_) => r.bad_lines += 1,
            }
        }
        r
    }

    fn add(&mut self, v: &Value) {
        let t = f(v, "t");
        self.last_t = self.last_t.max(t);
        match v.get("ev").and_then(Value::as_str).unwrap_or("") {
            "start" => {
                self.start = Some(Start {
                    version: s(v, "version"),
                    local_time: s(v, "local_time"),
                    pid: i(v, "pid") as u64,
                    exe: s(v, "exe"),
                    exe_name: s(v, "exe_name"),
                    exe_version: s(v, "exe_version"),
                    os: s(v, "os"),
                    wine: s(v, "wine"),
                    profile: s(v, "profile"),
                    game_profile: s(v, "game_profile"),
                })
            }
            "module" => {
                let name = s(v, "name");
                if s(v, "action") == "unload" {
                    if let Some(m) = self.modules.iter_mut().rev().find(|m| m.name.eq_ignore_ascii_case(&name) && m.unloaded_at.is_none()) {
                        m.unloaded_at = Some(t);
                    }
                } else {
                    self.modules.push(Module {
                        name,
                        path: s(v, "path"),
                        version: s(v, "version"),
                        system: b(v, "system"),
                        loaded_at: if s(v, "action") == "load" { t } else { 0.0 },
                        unloaded_at: None,
                        loader: list(v, "loader"),
                    });
                }
            }
            "exception" => self.exceptions.push(exception(v)),
            "crash" => self.crash = Some(exception(v)),
            "exception_counts" => {
                self.total_exceptions = self.total_exceptions.max(i(v, "total"));
                for site in v.get("sites").and_then(Value::as_array).into_iter().flatten() {
                    let c = SiteCount {
                        code: s(site, "code"),
                        name: s(site, "name"),
                        site: s(site, "site"),
                        module: s(site, "module"),
                        system: b(site, "system"),
                        count: i(site, "count"),
                    };
                    self.counts.insert((c.code.clone(), c.site.clone()), c);
                }
            }
            "hang_start" => self.hangs.push(Hang { t, thread: i(v, "thread") as u64, ms: None, samples: Vec::new() }),
            "hang_end" => {
                if let Some(h) = self.hangs.iter_mut().rev().find(|h| h.ms.is_none()) {
                    h.ms = Some(f(v, "ms"));
                }
            }
            "sample" if s(v, "kind") == "hang" => {
                if let Some(h) = self.hangs.last_mut() {
                    h.samples.push(list(v, "stack"));
                }
            }
            "patch" => self.patches.push(Patch {
                module: s(v, "module"),
                offset: s(v, "offset"),
                len: i(v, "len"),
                restored: b(v, "restored"),
                chain: list(v, "chain"),
                owner: s(v, "owner"),
                registered_owner: s(v, "registered_owner"),
                registered_purpose: s(v, "registered_purpose"),
            }),
            "wndproc_changed" => self.wndproc_changes.push((s(v, "from"), s(v, "to"))),
            "uef_replaced" => self.uef_replaced_by.push(s(v, "by")),
            "dump" => self.dumps.push(Dump { tag: s(v, "tag"), path: s(v, "path"), ok: b(v, "ok") }),
            "hook" => {
                self.hooks.push(Hook { target: s(v, "target"), owner: s(v, "owner"), purpose: s(v, "purpose"), caller: s(v, "caller") })
            }
            "breadcrumb" => self.breadcrumbs.push(Breadcrumb { t, source: s(v, "source"), text: s(v, "text") }),
            "context" => {
                let key = (s(v, "source"), s(v, "key"));
                match v.get("value").and_then(Value::as_str) {
                    Some(val) => {
                        self.context.insert(key, val.to_string());
                    }
                    None => {
                        self.context.remove(&key);
                    }
                }
            }
            "bundle_file" => self.bundle_files.push((s(v, "source"), s(v, "path"))),
            "mark" => self.marks += 1,
            "exit" => self.exit = Some(Exit { reason: s(v, "reason"), crashed: b(v, "crashed") }),
            "process_end" => {
                if let Some(code) = parse_hex(&s(v, "exit_code")).and_then(|c| u32::try_from(c).ok()) {
                    self.process_end = Some(ProcessEnd { code, name: s(v, "name") });
                }
            }
            ev @ ("exec_alloc" | "wndproc_set" | "uef_set" | "veh_add" | "watch_hit" | "protect") => {
                let caller = list(v, "caller");
                let detail = match ev {
                    "exec_alloc" => format!("{} {} bytes {}", s(v, "base"), s(v, "size"), s(v, "protection")),
                    "wndproc_set" => format!("hwnd {} -> {}", s(v, "hwnd"), s(v, "proc")),
                    "uef_set" => format!("filter {}", s(v, "filter")),
                    "veh_add" => format!("handler {}{}", s(v, "handler"), if b(v, "first") { " (first)" } else { "" }),
                    "watch_hit" => format!("{} at {}", s(v, "watch"), s(v, "at")),
                    _ => format!("{}+{} -> {} (was {})", s(v, "module"), s(v, "offset"), s(v, "new"), s(v, "old")),
                };
                self.caller_events.push(CallerEvent { ev: ev.to_string(), t, caller, detail });
            }
            _ => {}
        }
    }

    /// Whether `module` (case-insensitive) is a system module according to the module events. Unknown names, such as
    /// `anon@...` regions, are not system modules.
    pub fn is_system(&self, module: &str) -> bool {
        self.modules.iter().any(|m| m.system && m.name.eq_ignore_ascii_case(module))
    }

    pub fn module(&self, name: &str) -> Option<&Module> {
        self.modules.iter().rev().find(|m| m.name.eq_ignore_ascii_case(name))
    }

    /// The first non-system module on a call stack: who made the call, rather than the API it went through.
    pub fn first_mod_frame<'a>(&self, frames: &'a [String]) -> &'a str {
        frames
            .iter()
            .map(|f| frame_module(f))
            .find(|m| !self.is_system(m))
            .or_else(|| frames.first().map(|f| frame_module(f)))
            .unwrap_or("")
    }

    /// The hook registered through the SDK that covers `module+offset` (within 16 bytes), if any.
    pub fn registered_hook(&self, module: &str, offset: &str) -> Option<&Hook> {
        let off = parse_hex(offset)?;
        self.hooks.iter().find(|h| {
            h.target
                .rsplit_once('+')
                .is_some_and(|(m, o)| m.eq_ignore_ascii_case(module) && parse_hex(o).is_some_and(|t| off >= t && off < t + 16))
        })
    }

    pub fn exe_name(&self) -> &str {
        self.start.as_ref().map_or("", |s| s.exe_name.as_str())
    }

    pub fn crashed(&self) -> bool {
        self.crash.is_some()
            || self.exit.as_ref().is_some_and(|e| e.crashed)
            || self.process_end.as_ref().is_some_and(ProcessEnd::is_failure)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_tolerantly() {
        let text = r#"{"t":0.1,"ev":"start","exe_name":"game.exe","version":"0.1.0"}
{"t":0.2,"ev":"module","action":"initial","name":"game.exe","system":false}
{"t":0.3,"ev":"module","action":"load","name":"mod.dll","loader":["game.exe+0x10"]}
{"t":1.0,"ev":"exception_counts","total":5,"sites":[{"code":"0xC0000005","site":"mod.dll+0x1","module":"mod.dll","count":3}]}
{"t":2.0,"ev":"exception_counts","total":9,"sites":[{"code":"0xC0000005","site":"mod.dll+0x1","module":"mod.dll","count":7}]}
{"t":2.5,"ev":"hang_start","thread":4}
{"t":2.6,"ev":"sample","kind":"hang","stack":["ntdll.dll+0x1","mod.dll+0x2"]}
{"t":3.0,"ev":"hang_end","ms":900.5}
{"t":3.1,"ev":"context","source":"m","key":"k","value":"v"}
{"t":3.2,"ev":"context","source":"m","key":"k2","value":"v"}
{"t":3.3,"ev":"context","source":"m","key":"k2"}
{"t":4.0,"ev":"crash","code":"0xC0000005","module":"mod.dll","stack":["mod.dll+0x5"]}
{"t":4.1,"ev":"exce"#;
        let r = Run::parse(text);
        assert_eq!(r.exe_name(), "game.exe");
        assert_eq!(r.modules.len(), 2);
        assert_eq!(r.modules[1].loaded_at, 0.3);
        assert_eq!(r.counts.values().next().map(|c| c.count), Some(7));
        assert_eq!(r.total_exceptions, 9);
        assert_eq!(r.hangs[0].ms, Some(900.5));
        assert_eq!(r.hangs[0].samples.len(), 1);
        assert_eq!(r.context.len(), 1);
        assert!(r.crashed());
        assert_eq!(r.bad_lines, 1);
        assert_eq!(frame_module("a+b.dll+0x10"), "a+b.dll");
    }
}
