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

//! Project tasks.
//!
//! - `cargo xtask dist`: release build, staged in `target/dist`: `Panicbox.asi` and `panicbox.exe`.
//! - `cargo xtask harness`: `dist`, then runs the test harness under several configurations and checks the log, and
//!   validates every event against `docs/events.schema.json`.
//! - `cargo xtask header [--check]`: generates the SDK's C header, `crates/panicbox-sdk/include/panicbox.h`; with
//!   `--check`, fails if the committed header is out of date.

mod events_doc;

use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};
use std::time::{Duration, Instant};

const TARGET: &str = "x86_64-pc-windows-gnu";

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).parent().expect("xtask lives in the workspace").to_path_buf()
}

fn target_dir() -> PathBuf {
    std::env::var_os("CARGO_TARGET_DIR").map_or_else(|| root().join("target"), PathBuf::from)
}

fn cargo_build() -> Result<PathBuf, String> {
    let status = Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".into()))
        .current_dir(root())
        .args(["build", "--locked", "--release", "--target", TARGET, "-p", "panicbox", "-p", "panicbox-cli", "-p", "panicbox-harness"])
        .status()
        .map_err(|e| format!("cargo: {e}"))?;
    if !status.success() {
        return Err("build failed".into());
    }
    Ok(target_dir().join(TARGET).join("release"))
}

fn dist() -> Result<(PathBuf, PathBuf), String> {
    let out = cargo_build()?;
    let dist = target_dir().join("dist");
    std::fs::create_dir_all(&dist).map_err(|e| e.to_string())?;
    let copy = |from: &str, to: &str| std::fs::copy(out.join(from), dist.join(to)).map(drop).map_err(|e| format!("{from}: {e}"));
    copy("panicbox.dll", "Panicbox.asi")?;
    copy("panicbox.exe", "panicbox.exe")?;
    println!("staged {}", dist.display());
    Ok((dist, out.join("harness.exe")))
}

struct Scenario {
    name: &'static str,
    /// `None` = no INI, so the plugin writes and uses the default one.
    ini: Option<&'static str>,
    crash: bool,
    /// End with `TerminateProcess` on itself, so the plugin never sees `DLL_PROCESS_DETACH`.
    terminate: bool,
    /// Substrings that must appear in `Panicbox\panicbox.log`.
    expect: &'static [&'static str],
    /// Substrings that must not appear in `Panicbox\panicbox.log`.
    reject: &'static [&'static str],
    /// Event names that must appear in `Panicbox\events.jsonl`.
    events: &'static [&'static str],
    /// Substrings that must appear in `Panicbox\summary.txt`, written by the dump helper after exit.
    summary: &'static [&'static str],
    /// Entry names that must appear in the report bundle; empty = no bundle expected.
    bundle: &'static [&'static str],
}

const DEV_INI: &str = "[General]\r\nProfile=dev\r\nWindowIntervalSec=1\r\nMarkKey=0\r\n[Threads]\r\nIntervalSec=2\r\n\
[CodeScan]\r\nIntervalSec=2\r\nDiskModules=user32.dll\r\n[Protect]\r\nWatchModules=harness.exe\r\n\
[Detours]\r\nExecAlloc=1\r\nWndProc=1\r\nUef=1\r\nVeh=1\r\n";

const SCENARIOS: &[Scenario] = &[
    Scenario {
        name: "dev",
        ini: Some(DEV_INI),
        crash: false,
        terminate: false,
        expect: &[
            "profile dev",
            "single-player games",
            "dump helper started: rundll32.exe",
            "exe code snapshot",
            "protect watch: NtProtectVirtualMemory redirected",
            "** CALL THROUGH NULL/LOW POINTER **",
            "DUMP firstchance1_C0000005: written",
            "C++ exception at KERNELBASE.dll+",
            "(raised from harness.exe+",
            "thrower-image=harness.exe+",
            "THREAD CHURN start=harness.exe+",
            "           now:",
            "PATCH user32.dll+",
            "CursorPos+0x0)",
            "-> jmp harness.exe+",
            "PATCH harness.exe+",
            "PROTECT #1 harness.exe+",
            "HANG start: window thread",
            "HANG end: window thread",
            "WNDPROC of main window changed",
            "EXCEPTIONS last",
            "SDK hook registered by harness",
            "BREADCRUMB [harness] installed the test hooks",
            "CONTEXT [harness] phase = hooks",
            "SDK [harness] adds to report bundle: harness_extra.txt",
            "watched calls: NtAllocateVirtualMemory detoured",
            "CALL VirtualAlloc with execute rights",
            "CALL VirtualProtect made private memory executable",
            "CALL SetUnhandledExceptionFilter(harness.exe+",
            "CALL AddVectoredExceptionHandler(last, harness.exe+",
            "CALL SetWindowLongPtr(GWLP_WNDPROC)",
            "(8 bytes, write) armed at ",
            "watch: debug registers set on",
            "value now 0x1234",
            "live: serving \\\\.\\pipe\\panicbox-",
            "REPORT requested (live)",
            "REPORT written: ",
            "process detach (process exiting)",
        ],
        reject: &["dumps disabled"],
        events: &[
            "start",
            "module",
            "exception",
            "exception_counts",
            "hang_start",
            "sample",
            "hang_end",
            "patch",
            "protect",
            "wndproc_changed",
            "threads",
            "dump",
            "hook",
            "breadcrumb",
            "context",
            "bundle_file",
            "exec_alloc",
            "uef_set",
            "veh_add",
            "wndproc_set",
            "watch_hit",
            "report_request",
            "report",
            "mark",
            "exit",
            "process_end",
        ],
        summary: &["Outcome: exited normally", "== Hangs ==", "== Code patches (hooks) ==", "harness (registered: test inline hook)"],
        // Requested over MCP while the harness runs.
        bundle: &["summary.txt", "events.jsonl", "Panicbox.ini", "manifest.txt"],
    },
    Scenario {
        name: "dev-crash",
        ini: Some(DEV_INI),
        crash: true,
        terminate: false,
        expect: &["EXCEPTION UNHANDLED (process is about to crash)", "[write 0x8]", "DUMP unhandled: written"],
        reject: &[],
        events: &["crash", "dump", "process_end"],
        summary: &["Outcome: CRASHED", "ACCESS_VIOLATION", "Likely culprits", "1. harness.exe", "== Crash =="],
        bundle: &["summary.txt", "panicbox.log", "events.jsonl", "manifest.txt", "_unhandled.dmp", "mods/harness/harness_extra.txt"],
    },
    Scenario {
        name: "user",
        ini: None,
        crash: false,
        terminate: false,
        expect: &[
            "profile user",
            "dump helper started: rundll32.exe",
            "** CALL THROUGH NULL/LOW POINTER **",
            "THREADS",
            "HANG start: window thread",
            "WNDPROC of main window changed",
            "process detach (process exiting)",
        ],
        reject: &[
            "exe code snapshot",
            "PATCH ",
            "PROTECT",
            "now:",
            "DUMP firstchance",
            "IAT exe",
            "watched calls:",
            "WATCH #",
            "live: serving",
        ],
        events: &["start", "exception", "hang_start", "exit", "process_end"],
        summary: &["Outcome: exited normally"],
        bundle: &[],
    },
    Scenario {
        name: "terminate",
        ini: None,
        crash: false,
        terminate: true,
        expect: &["profile user", "dump helper started: rundll32.exe"],
        reject: &["process detach"],
        events: &["start", "process_end"],
        summary: &["Outcome: exited normally after", "(the game ended its process without the usual shutdown)"],
        bundle: &[],
    },
];

/// Polls for `path` until it exists or `secs` pass.
fn wait_for(path: &Path, secs: u64) -> bool {
    let t0 = Instant::now();
    while t0.elapsed() < Duration::from_secs(secs) {
        if path.is_file() {
            // Let the writer finish.
            std::thread::sleep(Duration::from_millis(300));
            return true;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    false
}

/// `docs/events.schema.json`, which every line the harness produces must satisfy.
struct EventSchema {
    validator: jsonschema::Validator,
    /// Event names the schema describes, from its `allOf` branches selected by `ev`.
    events: Vec<String>,
}

impl EventSchema {
    fn load() -> Result<Self, String> {
        let path = root().join("docs").join("events.schema.json");
        let text = std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        let schema: serde_json::Value = serde_json::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))?;
        let validator = jsonschema::draft202012::new(&schema).map_err(|e| format!("{}: {e}", path.display()))?;
        let events = schema["allOf"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|b| b["if"]["properties"]["ev"]["const"].as_str().map(String::from))
            .collect();
        Ok(Self { validator, events })
    }

    /// Validates each line of `path`, if it exists, recording `file:line` failures and the event names seen.
    fn check_file(&self, path: &Path, seen: &mut std::collections::BTreeSet<String>, failures: &mut Vec<String>) {
        let Ok(text) = std::fs::read_to_string(path) else { return };
        let mut bad = 0;
        for (i, line) in text.lines().enumerate() {
            let v = match serde_json::from_str::<serde_json::Value>(line) {
                Ok(v) => v,
                Err(e) => {
                    failures.push(format!("{}:{}: {e}", path.display(), i + 1));
                    continue;
                }
            };
            seen.insert(v["ev"].as_str().unwrap_or("").to_string());
            let errors: Vec<String> = self
                .validator
                .iter_errors(&v)
                .map(|e| format!("{}: {e}", Some(e.instance_path().as_str()).filter(|p| !p.is_empty()).unwrap_or("/")))
                .collect();
            if errors.is_empty() {
                continue;
            }
            bad += 1;
            if bad <= 20 {
                failures.push(format!("{}:{}: does not match events.schema.json: {}", path.display(), i + 1, errors.join("; ")));
            }
        }
        if bad > 20 {
            failures.push(format!("{}: {} more lines do not match events.schema.json", path.display(), bad - 20));
        }
    }
}

fn check_jsonl(
    dir: &Path,
    s: &Scenario,
    schema: &EventSchema,
    covered: &mut std::collections::BTreeSet<String>,
    failures: &mut Vec<String>,
) {
    for name in ["events.jsonl", "events.prev.jsonl"] {
        schema.check_file(&dir.join(name), covered, failures);
    }
    let text = std::fs::read_to_string(dir.join("events.jsonl")).unwrap_or_default();
    let mut seen = std::collections::HashSet::new();
    for line in text.lines() {
        // Parse errors were reported by the schema check.
        if let Ok(v) = serde_json::from_str::<serde_json::Value>(line) {
            seen.insert(v["ev"].as_str().unwrap_or("").to_string());
            if v["ev"] == "patch" && v["registered_owner"] == "harness" {
                seen.insert("patch:registered".into());
            }
        }
    }
    for ev in s.events {
        if !seen.contains(*ev) {
            failures.push(format!("missing event: {ev}"));
        }
    }
    if s.name == "dev" && !seen.contains("patch:registered") {
        failures.push("no patch event attributed to the SDK-registered hook".into());
    }
}

fn check_reports(dir: &Path, s: &Scenario, failures: &mut Vec<String>) {
    // The dump helper writes these after the game has exited.
    let summary_path = dir.join("summary.txt");
    if !wait_for(&summary_path, 60) {
        failures.push("summary.txt was not written".into());
        return;
    }
    let summary = std::fs::read_to_string(&summary_path).unwrap_or_default();
    for e in s.summary {
        if !summary.contains(e) {
            failures.push(format!("summary missing: {e}"));
        }
    }
    let reports = dir.join("reports");
    let t0 = Instant::now();
    let bundle = loop {
        let found = std::fs::read_dir(&reports)
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path())
            .find(|p| p.extension().is_some_and(|e| e == "zip"));
        if found.is_some() || s.bundle.is_empty() || t0.elapsed() > Duration::from_secs(60) {
            break found;
        }
        std::thread::sleep(Duration::from_millis(200));
    };
    match (bundle, s.bundle.is_empty()) {
        (Some(p), true) => failures.push(format!("unexpected bundle {}", p.display())),
        (None, false) => failures.push("no report bundle".into()),
        (Some(p), false) => {
            // Entry names are stored uncompressed in the zip's central directory.
            let raw = std::fs::read(&p).unwrap_or_default();
            let raw = String::from_utf8_lossy(&raw);
            for e in s.bundle {
                if !raw.contains(e) {
                    failures.push(format!("bundle missing: {e}"));
                }
            }
        }
        (None, true) => {}
    }
}

/// Queries the running harness through `panicbox live` and `panicbox mcp`; the MCP `report` call leaves a bundle.
fn check_live(cli: &Path, pid: u32, failures: &mut Vec<String>) {
    use std::io::Write;
    let out = Command::new(cli).args(["live", "--pid", &pid.to_string(), "status"]).output();
    match out.map(|o| serde_json::from_slice::<serde_json::Value>(&o.stdout)) {
        Ok(Ok(v)) if v["exe"] == "harness.exe" => {}
        other => failures.push(format!("panicbox live status: {other:?}")),
    }
    let out = Command::new(cli).args(["live", "--pid", &pid.to_string(), "threads"]).output();
    match out.map(|o| serde_json::from_slice::<serde_json::Value>(&o.stdout)) {
        Ok(Ok(v))
            if v["threads"]
                .as_array()
                .is_some_and(|a| a.iter().any(|t| t["start"].as_str().is_some_and(|s| s.starts_with("harness.exe+")))) => {}
        other => failures.push(format!("panicbox live threads: no thread start in harness.exe: {other:?}")),
    }
    let out = Command::new(cli).args(["live", "--pid", &pid.to_string(), "mark", "xtask"]).output();
    match out.map(|o| serde_json::from_slice::<serde_json::Value>(&o.stdout)) {
        Ok(Ok(v)) if v["ok"] == true => {}
        other => failures.push(format!("panicbox live mark: {other:?}")),
    }
    let requests = [
        serde_json::json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize",
            "params": { "protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": { "name": "xtask", "version": "0" } } }),
        serde_json::json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }),
        serde_json::json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": { "name": "exceptions", "arguments": { "pid": pid } } }),
        serde_json::json!({ "jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": { "name": "report", "arguments": { "pid": pid } } }),
    ];
    let child = Command::new(cli).arg("mcp").stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::piped()).spawn();
    let Ok(mut child) = child else { return failures.push("panicbox mcp did not start".into()) };
    let mut stdin = child.stdin.take();
    if let Some(stdin) = stdin.as_mut() {
        for r in &requests {
            let _ = writeln!(stdin, "{r}");
        }
    }
    // Keep stdin open until the last response arrives: the server stops waiting for in-flight calls shortly after EOF.
    let mut resp: Vec<serde_json::Value> = Vec::new();
    if let Some(stdout) = child.stdout.take() {
        for line in std::io::BufRead::lines(std::io::BufReader::new(stdout)).map_while(Result::ok) {
            resp.extend(serde_json::from_str::<serde_json::Value>(&line).ok());
            if resp.iter().any(|r| r["id"] == 3) {
                break;
            }
        }
    }
    drop(stdin);
    let _ = child.wait();
    let by_id = |id: u64| resp.iter().find(|r| r["id"] == id).map(|r| &r["result"]);
    if by_id(1).is_none_or(|r| r["protocolVersion"] != "2025-06-18") {
        failures.push(format!("mcp initialize: {resp:?}"));
    }
    if by_id(2).is_none_or(|r| r["structuredContent"]["sites"].as_array().is_none_or(Vec::is_empty)) {
        failures.push(format!("mcp exceptions: no sites: {:?}", by_id(2)));
    }
    let path = by_id(3).and_then(|r| r["structuredContent"]["path"].as_str()).map(PathBuf::from);
    if !path.is_some_and(|p| p.is_file()) {
        failures.push(format!("mcp report: {:?}", by_id(3)));
    }
}

/// `panicbox analyze` on the crash dump: the exception and an unwound stack through the window procedure.
fn check_analyze(cli: &Path, out: &Path, failures: &mut Vec<String>) {
    let dump = std::fs::read_dir(out.join("dumps"))
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .find(|p| p.to_string_lossy().contains("_unhandled"));
    let Some(dump) = dump else { return failures.push("analyze: no unhandled dump".into()) };
    let out = Command::new(cli).arg("analyze").arg(&dump).output().map(|o| String::from_utf8_lossy(&o.stdout).into_owned());
    let out = out.unwrap_or_default();
    for e in ["Exception: ACCESS_VIOLATION (0xC0000005) at harness.exe+", "[write 0x8]", "#01 user32.dll+", "BaseThreadInitThunk"] {
        if !out.contains(e) {
            failures.push(format!("analyze missing: {e}"));
        }
    }
    if out.lines().any(|l| l.trim_start().starts_with('#') && l.ends_with("[scanned]")) {
        failures.push("analyze: crash stack was not fully unwound".into());
    }
}

fn run(
    s: &Scenario,
    dist: &Path,
    harness: &Path,
    schema: &EventSchema,
    covered: &mut std::collections::BTreeSet<String>,
) -> Result<Vec<String>, String> {
    let dir = target_dir().join("harness").join(s.name);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    // Only the plugin, as a mod manager that deploys nothing else would: the dump helper must come from it.
    std::fs::copy(dist.join("Panicbox.asi"), dir.join("Panicbox.asi")).map_err(|e| e.to_string())?;
    std::fs::copy(harness, dir.join("harness.exe")).map_err(|e| e.to_string())?;
    if let Some(ini) = s.ini {
        std::fs::write(dir.join("Panicbox.ini"), ini).map_err(|e| e.to_string())?;
    }
    let mut cmd = Command::new(dir.join("harness.exe"));
    cmd.current_dir(&dir);
    if s.crash {
        cmd.env("PANICBOX_CRASH", "1");
    }
    if s.terminate {
        cmd.env("PANICBOX_TERMINATE", "1");
    }
    if s.ini == Some(DEV_INI) {
        cmd.env("PANICBOX_HARNESS_WATCH", "1");
    }
    let mut child = cmd.spawn().map_err(|e| e.to_string())?;
    let t0 = Instant::now();
    let mut failures = Vec::new();
    let mut live_checked = s.name != "dev";
    let status = loop {
        if let Some(st) = child.try_wait().map_err(|e| e.to_string())? {
            break st;
        }
        // After the first exceptions (phase 1) and before the harness exits.
        if !live_checked && t0.elapsed() > Duration::from_secs(4) {
            live_checked = true;
            check_live(&dist.join("panicbox.exe"), child.id(), &mut failures);
        }
        if t0.elapsed() > Duration::from_secs(120) {
            let _ = child.kill();
            return Err("harness timed out".into());
        }
        std::thread::sleep(Duration::from_millis(200));
    };
    let out = dir.join("Panicbox");
    check_reports(&out, s, &mut failures);
    let log = std::fs::read_to_string(out.join("panicbox.log")).map_err(|e| format!("panicbox.log: {e}"))?;
    for e in s.expect {
        if !log.contains(e) {
            failures.push(format!("missing: {e}"));
        }
    }
    for r in s.reject {
        if log.contains(r) {
            failures.push(format!("unexpected: {r}"));
        }
    }
    check_jsonl(&out, s, schema, covered, &mut failures);
    if s.crash == status.success() {
        failures.push(format!("exit status {status}"));
    }
    if s.ini.is_none() && !dir.join("Panicbox.ini").is_file() {
        failures.push("default Panicbox.ini was not written".into());
    }
    let rows = std::fs::read_to_string(out.join("stats.csv")).map(|c| c.lines().count()).unwrap_or(0);
    if rows < 5 {
        failures.push(format!("stats CSV has {rows} lines"));
    }
    if s.crash {
        check_analyze(&dist.join("panicbox.exe"), &out, &mut failures);
    }
    let dumps = std::fs::read_dir(out.join("dumps")).map(|d| d.count()).unwrap_or(0);
    if (s.name == "dev" || s.crash) && dumps == 0 {
        failures.push("no dump files".into());
    }
    Ok(failures)
}

fn harness() -> Result<bool, String> {
    let schema = EventSchema::load()?;
    let (dist, harness) = dist()?;
    let mut ok = true;
    let mut covered = std::collections::BTreeSet::new();
    for s in SCENARIOS {
        print!("harness {:<10} ", s.name);
        let failures = run(s, &dist, &harness, &schema, &mut covered)?;
        if failures.is_empty() {
            println!("ok");
        } else {
            ok = false;
            println!("FAILED");
            failures.iter().for_each(|f| println!("    {f}"));
            println!("    log: {}", target_dir().join("harness").join(s.name).join("Panicbox").join("panicbox.log").display());
        }
    }
    let unexercised: Vec<&str> = schema.events.iter().map(String::as_str).filter(|e| !covered.contains(*e)).collect();
    if !unexercised.is_empty() {
        println!("events.schema.json: not produced by the harness: {}", unexercised.join(", "));
    }
    let undescribed: Vec<&str> = covered.iter().map(String::as_str).filter(|e| !schema.events.iter().any(|s| s == e)).collect();
    if !undescribed.is_empty() {
        ok = false;
        println!("events.schema.json: no definition for events the harness produced: {}", undescribed.join(", "));
    }
    Ok(ok)
}

/// Discovery helper appended to the generated header; mirrors `panicbox_sdk::api`.
const HEADER_TRAILER: &str = r#"
#if defined(_WIN32) && !defined(PANICBOX_API_HELPER)
#define PANICBOX_API_HELPER
#include <windows.h>
#include <psapi.h>

/* Finds Panicbox among the loaded modules, whatever its file name, and returns its API table; NULL when Panicbox is not
   installed or not active. Call it when needed rather than once at start-up: a mod may load before the plugin. */
static inline const PanicboxApi *panicbox_api(void) {
    HMODULE mods[1024];
    DWORD needed = 0, n, i;
    if (!K32EnumProcessModules(GetCurrentProcess(), mods, (DWORD)sizeof mods, &needed)) {
        return NULL;
    }
    n = needed / (DWORD)sizeof(HMODULE);
    if (n > 1024) {
        n = 1024;
    }
    for (i = 0; i < n; i++) {
        FARPROC f = GetProcAddress(mods[i], "PanicboxGetApi");
        if (f) {
            return ((PanicboxGetApiFn)(void (*)(void))f)(PANICBOX_API_VERSION);
        }
    }
    return NULL;
}
#endif
"#;

fn header(check: bool) -> Result<bool, String> {
    let sdk = root().join("crates").join("panicbox-sdk");
    let config = cbindgen::Config {
        language: cbindgen::Language::C,
        header: Some("/* Copyright (c) 2026 Džiugas Eiva */\n/* SPDX-License-Identifier: MIT */\n/* Generated by `cargo xtask header` from crates/panicbox-sdk. Do not edit. */".into()),
        include_guard: Some("PANICBOX_H".into()),
        cpp_compat: true,
        documentation: true,
        documentation_style: cbindgen::DocumentationStyle::C,
        no_includes: true,
        sys_includes: vec!["stdint.h".into()],
        trailer: Some(HEADER_TRAILER.into()),
        export: cbindgen::ExportConfig { include: vec!["PanicboxApi".into(), "PanicboxGetApiFn".into()], ..Default::default() },
        ..Default::default()
    };
    let bindings = cbindgen::Builder::new().with_crate(&sdk).with_config(config).generate().map_err(|e| e.to_string())?;
    let mut text = Vec::new();
    bindings.write(&mut text);
    let text = String::from_utf8_lossy(&text).replace("\r\n", "\n");
    let path = sdk.join("include").join("panicbox.h");
    let current = std::fs::read_to_string(&path).unwrap_or_default();
    if check {
        if current != text {
            eprintln!("{} is out of date; run `cargo xtask header`", path.display());
            return Ok(false);
        }
        println!("{} is up to date", path.display());
        return Ok(true);
    }
    std::fs::create_dir_all(path.parent().unwrap()).map_err(|e| e.to_string())?;
    std::fs::write(&path, text).map_err(|e| e.to_string())?;
    println!("wrote {}", path.display());
    Ok(true)
}

fn events_doc(check: bool) -> Result<bool, String> {
    let docs = root().join("docs");
    let schema = std::fs::read_to_string(docs.join("events.schema.json")).map_err(|e| e.to_string())?;
    let text = events_doc::render(&schema).map_err(|e| format!("docs/events.schema.json: {e}"))?;
    let path = docs.join("events.md");
    let current = std::fs::read_to_string(&path).unwrap_or_default();
    if check {
        if current != text {
            eprintln!("{} is out of date; run `cargo xtask events-doc`", path.display());
            return Ok(false);
        }
        println!("{} is up to date", path.display());
        return Ok(true);
    }
    std::fs::write(&path, text).map_err(|e| e.to_string())?;
    println!("wrote {}", path.display());
    Ok(true)
}

fn main() -> ExitCode {
    let result = match std::env::args().nth(1).as_deref() {
        Some("dist") => dist().map(|_| true),
        Some("harness") => harness(),
        Some("header") => header(std::env::args().nth(2).as_deref() == Some("--check")),
        Some("events-doc") => events_doc(std::env::args().nth(2).as_deref() == Some("--check")),
        _ => Err("usage: cargo xtask <dist|harness|header [--check]|events-doc [--check]>".into()),
    };
    match result {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(e) => {
            eprintln!("{e}");
            ExitCode::FAILURE
        }
    }
}
