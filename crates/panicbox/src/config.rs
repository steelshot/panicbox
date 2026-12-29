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

//! Configuration: an INI file next to the plugin, layered over a feature profile (`user` or `dev`) and an optional
//! built-in game profile chosen by executable name.

pub use panicbox_shared::ini::{Ini, parse_int, split_list};

pub const INI_NAME: &str = panicbox_shared::names::INI;

/// Processes that ASI loaders commonly inject into alongside the game; never worth diagnosing.
const DEFAULT_EXCLUDES: &[&str] = &["crashpad_handler.exe", "UnityCrashHandler64.exe", "CrashReportClient.exe"];

/// System and graphics DLLs whose code is compared against their on-disk image. Missing ones are skipped.
const DEFAULT_DISK_MODULES: &[&str] = &[
    "ntdll.dll",
    "kernelbase.dll",
    "kernel32.dll",
    "user32.dll",
    "win32u.dll",
    "gdi32.dll",
    "dxgi.dll",
    "d3d11.dll",
    "d3d12.dll",
    "d3d12core.dll",
    "xinput1_4.dll",
    "dinput8.dll",
    "gameinput.dll",
    "hid.dll",
    "sl.interposer.dll",
    "sl.common.dll",
    "sl.dlss_g.dll",
    "sl.dlss.dll",
    "sl.reflex.dll",
    "sl.pcl.dll",
    "nvngx_dlss.dll",
    "nvngx_dlssg.dll",
];

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Profile {
    /// Light defaults for players: crashes, hangs, exceptions, modules, windows, stats.
    User,
    /// Everything: periodic thread sampling, code-integrity scans, IAT watch, protection watch.
    Dev,
}

#[derive(Debug)]
pub struct GameProfile {
    pub name: &'static str,
    pub exe_names: &'static [&'static str],
    /// (module, exception code) pairs that the game raises routinely; counted, never detailed or dumped.
    pub quiet_exceptions: &'static [(&'static str, u32)],
    pub main_window_class: Option<&'static str>,
    pub extra_disk_modules: &'static [&'static str],
}

pub static GAME_PROFILES: &[GameProfile] = &[GameProfile {
    name: "Crimson Desert",
    exe_names: &["CrimsonDesert.exe"],
    // The game single-steps itself as an anti-debugging measure.
    quiet_exceptions: &[("CrimsonDesert.exe", 0x8000_0004)],
    main_window_class: None,
    extra_disk_modules: &[],
}];

pub fn game_profile_for(exe_name: &str) -> Option<&'static GameProfile> {
    GAME_PROFILES.iter().find(|g| g.exe_names.iter().any(|e| e.eq_ignore_ascii_case(exe_name)))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QuietException {
    pub module: String,
    pub code: u32,
}

#[derive(Debug)]
pub struct Config {
    pub profile: Profile,
    pub game: Option<&'static GameProfile>,
    pub stats_interval_ms: u32,
    /// 0 disables the periodic thread report.
    pub thread_interval_sec: u32,
    pub thread_top_n: usize,
    pub sample_busy_threads: bool,
    /// 0 disables code-integrity scans.
    pub scan_interval_sec: u32,
    pub exe_text_diff: bool,
    pub disk_compare: bool,
    pub iat_watch: bool,
    pub disk_modules: Vec<String>,
    pub exception_detail_limit: i32,
    pub exception_summary_sec: u32,
    pub quiet_exceptions: Vec<QuietException>,
    pub window_interval_sec: u32,
    pub main_window_class: Option<String>,
    pub mark_key: i32,
    pub heartbeat_interval_ms: u32,
    pub hang_threshold_ms: u32,
    pub hang_dump_ms: u32,
    pub max_hang_dumps: i32,
    pub crash_dumps: bool,
    pub max_first_chance_dumps: i32,
    pub full_memory_dumps: bool,
    pub protect_watch: Vec<String>,
    /// `WatchModules` was set but ignored because the profile is not `dev`.
    pub protect_watch_ignored: bool,
    pub protect_log_limit: i32,
    /// `[Detours]`: log calls that create executable memory, change window procedures, or install exception handlers.
    pub detour_exec: bool,
    pub detour_wndproc: bool,
    pub detour_uef: bool,
    pub detour_veh: bool,
    pub detour_log_limit: i32,
    /// `[Watch] Addresses`: hardware watchpoints.
    pub watches: Vec<WatchSpec>,
    pub watch_log_limit: i32,
    /// `[Detours]` or `[Watch]` keys were set but ignored because the profile is not `dev`.
    pub dev_keys_ignored: bool,
    /// `[Live] Enabled`: serve the named pipe for `panicbox live` and the MCP server.
    pub live: bool,
    /// `[Report] Summary` or `AutoBundle`: the helper must run even with crash dumps off.
    pub report_enabled: bool,
    /// Ctrl + `MarkKey` asks for a report bundle.
    pub bundle_hotkey: bool,
}

impl Config {
    pub fn defaults(profile: Profile, game: Option<&'static GameProfile>) -> Self {
        let dev = profile == Profile::Dev;
        let mut disk_modules: Vec<String> = DEFAULT_DISK_MODULES.iter().map(|s| s.to_string()).collect();
        let mut quiet = Vec::new();
        if let Some(g) = game {
            disk_modules.extend(g.extra_disk_modules.iter().map(|s| s.to_string()));
            quiet.extend(g.quiet_exceptions.iter().map(|&(m, c)| QuietException { module: m.to_string(), code: c }));
        }
        Self {
            profile,
            game,
            stats_interval_ms: 1000,
            thread_interval_sec: if dev { 5 } else { 10 },
            thread_top_n: if dev { 8 } else { 5 },
            sample_busy_threads: dev,
            scan_interval_sec: if dev { 30 } else { 0 },
            exe_text_diff: dev,
            disk_compare: dev,
            iat_watch: dev,
            disk_modules,
            exception_detail_limit: if dev { 300 } else { 100 },
            exception_summary_sec: 10,
            quiet_exceptions: quiet,
            window_interval_sec: 2,
            main_window_class: game.and_then(|g| g.main_window_class).map(str::to_string),
            mark_key: 0x91,
            heartbeat_interval_ms: 100,
            hang_threshold_ms: 750,
            hang_dump_ms: 6000,
            max_hang_dumps: 1,
            crash_dumps: true,
            max_first_chance_dumps: if dev { 2 } else { 0 },
            full_memory_dumps: false,
            protect_watch: Vec::new(),
            protect_watch_ignored: false,
            protect_log_limit: 2000,
            detour_exec: false,
            detour_wndproc: false,
            detour_uef: false,
            detour_veh: false,
            detour_log_limit: 1000,
            watches: Vec::new(),
            watch_log_limit: 200,
            dev_keys_ignored: false,
            live: dev,
            report_enabled: true,
            bundle_hotkey: true,
        }
    }

    /// Profile defaults with every key present in `ini` applied on top.
    pub fn from_ini(ini: &Ini, exe_name: &str) -> Self {
        let profile = match ini.get("General", "Profile").map(str::to_ascii_lowercase).as_deref() {
            Some("dev") => Profile::Dev,
            _ => Profile::User,
        };
        let game = match ini.get("General", "GameProfile") {
            None | Some("") => game_profile_for(exe_name),
            Some(v) if v.eq_ignore_ascii_case("auto") => game_profile_for(exe_name),
            Some(v) if v.eq_ignore_ascii_case("none") => None,
            Some(v) => GAME_PROFILES.iter().find(|g| g.name.eq_ignore_ascii_case(v)),
        };
        let mut c = Self::defaults(profile, game);
        let u = |s, k, d: u32| ini.get_int(s, k).map_or(d, |v| v.clamp(0, i64::from(u32::MAX)) as u32);
        let i = |s, k, d: i32| ini.get_int(s, k).map_or(d, |v| v.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32);
        let b = |s, k, d: bool| ini.get_bool(s, k).unwrap_or(d);

        c.stats_interval_ms = u("General", "StatsIntervalMs", c.stats_interval_ms).max(100);
        c.window_interval_sec = u("General", "WindowIntervalSec", c.window_interval_sec).max(1);
        c.mark_key = i("General", "MarkKey", c.mark_key);
        if let Some(v) = ini.get("General", "MainWindowClass").filter(|v| !v.is_empty()) {
            c.main_window_class = Some(v.to_string());
        }

        c.thread_interval_sec = u("Threads", "IntervalSec", c.thread_interval_sec);
        c.thread_top_n = u("Threads", "TopN", c.thread_top_n as u32) as usize;
        c.sample_busy_threads = b("Threads", "SampleBusyThreads", c.sample_busy_threads);

        c.exception_detail_limit = i("Exceptions", "DetailLimit", c.exception_detail_limit);
        c.exception_summary_sec = u("Exceptions", "SummarySec", c.exception_summary_sec).max(1);
        if let Some(v) = ini.get("Exceptions", "Quiet") {
            c.quiet_exceptions.extend(parse_quiet(v));
        }

        c.scan_interval_sec = u("CodeScan", "IntervalSec", c.scan_interval_sec);
        c.exe_text_diff = b("CodeScan", "ExeTextDiff", c.exe_text_diff);
        c.disk_compare = b("CodeScan", "DiskCompare", c.disk_compare);
        c.iat_watch = b("CodeScan", "IatWatch", c.iat_watch);
        if let Some(v) = ini.get("CodeScan", "DiskModules").filter(|v| !v.is_empty()) {
            c.disk_modules = split_list(v);
        }

        c.heartbeat_interval_ms = u("Hang", "HeartbeatIntervalMs", c.heartbeat_interval_ms).max(10);
        c.hang_threshold_ms = u("Hang", "ThresholdMs", c.hang_threshold_ms);
        c.hang_dump_ms = u("Hang", "DumpMs", c.hang_dump_ms);
        c.max_hang_dumps = i("Hang", "MaxDumps", c.max_hang_dumps);

        c.crash_dumps = b("Dumps", "CrashDumps", c.crash_dumps);
        c.max_first_chance_dumps = i("Dumps", "MaxFirstChanceDumps", c.max_first_chance_dumps);
        c.full_memory_dumps = b("Dumps", "FullMemory", c.full_memory_dumps);

        let watch = ini.get("Protect", "WatchModules").map(split_list).unwrap_or_default();
        if profile == Profile::Dev {
            c.protect_watch = watch;
        } else {
            c.protect_watch_ignored = !watch.is_empty();
        }
        c.protect_log_limit = i("Protect", "LogLimit", c.protect_log_limit);
        let detours =
            [b("Detours", "ExecAlloc", false), b("Detours", "WndProc", false), b("Detours", "Uef", false), b("Detours", "Veh", false)];
        let watches = ini.get("Watch", "Addresses").map(parse_watches).unwrap_or_default();
        if profile == Profile::Dev {
            [c.detour_exec, c.detour_wndproc, c.detour_uef, c.detour_veh] = detours;
            c.watches = watches;
        } else {
            c.dev_keys_ignored = detours.contains(&true) || !watches.is_empty();
        }
        c.detour_log_limit = i("Detours", "LogLimit", c.detour_log_limit);
        c.watch_log_limit = i("Watch", "LogLimit", c.watch_log_limit);
        c.live = b("Live", "Enabled", c.live);
        c.report_enabled = b("Report", "Summary", true) || b("Report", "AutoBundle", true);
        c.bundle_hotkey = b("Report", "BundleHotkey", c.bundle_hotkey);
        c
    }

    pub fn is_quiet(&self, module: &str, code: u32) -> bool {
        self.quiet_exceptions.iter().any(|q| q.code == code && q.module.eq_ignore_ascii_case(module))
    }
}

/// Whether the plugin should attach to the process with this executable name.
pub fn should_attach(ini: &Ini, exe_name: &str) -> bool {
    if ini.get_bool("General", "Enabled") == Some(false) {
        return false;
    }
    let excludes = ini.get("General", "ExcludeProcesses").map(split_list);
    let excluded = match &excludes {
        Some(list) => list.iter().any(|e| e.eq_ignore_ascii_case(exe_name)),
        None => DEFAULT_EXCLUDES.iter().any(|e| e.eq_ignore_ascii_case(exe_name)),
    };
    if excluded {
        return false;
    }
    match ini.get("General", "Processes").map(split_list) {
        Some(list) if !list.is_empty() => list.iter().any(|p| p.eq_ignore_ascii_case(exe_name)),
        _ => true,
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum WatchKind {
    /// Breaks after an instruction writes the range.
    Write,
    /// Breaks after an instruction reads or writes the range.
    ReadWrite,
    /// Breaks before the instruction at the address executes.
    Execute,
}

/// One hardware watchpoint: `module+0xoffset[:len][:w|rw|x]`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WatchSpec {
    pub module: String,
    pub offset: usize,
    /// 1, 2, 4 or 8 bytes (execute watchpoints always use 1).
    pub len: u8,
    pub kind: WatchKind,
}

/// At most four (the CPU has four debug address registers); malformed entries are skipped.
fn parse_watches(v: &str) -> Vec<WatchSpec> {
    split_list(v)
        .into_iter()
        .filter_map(|item| {
            let mut parts = item.split(':');
            let (module, off) = parts.next()?.rsplit_once('+')?;
            let offset = usize::try_from(parse_int(off.trim())?).ok()?;
            let mut len = 8u8;
            let mut kind = WatchKind::Write;
            for p in parts.map(|p| p.trim().to_ascii_lowercase()) {
                match p.as_str() {
                    "w" => kind = WatchKind::Write,
                    "rw" => kind = WatchKind::ReadWrite,
                    "x" => kind = WatchKind::Execute,
                    n => len = n.parse::<u8>().ok().filter(|l| matches!(l, 1 | 2 | 4 | 8))?,
                }
            }
            if kind == WatchKind::Execute {
                len = 1;
            }
            Some(WatchSpec { module: module.trim().to_string(), offset, len, kind })
        })
        .take(4)
        .collect()
}

/// `module:code` pairs, e.g. `game.exe:0x80000004, other.dll:0xC0000005`.
fn parse_quiet(v: &str) -> Vec<QuietException> {
    split_list(v)
        .into_iter()
        .filter_map(|item| {
            let (m, c) = item.rsplit_once(':')?;
            Some(QuietException { module: m.trim().to_string(), code: u32::try_from(parse_int(c.trim())?).ok()? })
        })
        .collect()
}

/// Written next to the plugin on first run.
pub const DEFAULT_INI: &str = "\
; Rusty's Panic Box - passive diagnostics for modded single-player games.
; Output goes to the Panicbox\\ folder next to the plugin: panicbox.log, events.jsonl, stats.csv, dumps\\, reports\\
; Every key below is optional; commented-out values show the defaults for Profile=user.
[General]
; 0 disables the plugin without removing it
Enabled=1
; user = light, for players. dev = adds thread sampling, code-integrity scans, first-chance dumps and live queries,
; and enables the [Protect], [Detours] and [Watch] sections.
Profile=user
; Comma-separated process names to diagnose; empty = any process that loads the plugin
;Processes=
;ExcludeProcesses=crashpad_handler.exe,UnityCrashHandler64.exe,CrashReportClient.exe
; auto = pick a built-in game profile by executable name; none = no game profile; or a profile name, e.g. Crimson Desert
;GameProfile=auto
;StatsIntervalMs=1000
;WindowIntervalSec=2
;MainWindowClass=
; Virtual-key code that writes a marker plus thread samples to the log (0x91 = Scroll Lock, 0 = off)
;MarkKey=0x91

[Exceptions]
;DetailLimit=100
;SummarySec=10
; module:code pairs that are counted but never detailed or dumped
;Quiet=

[Threads]
; 0 = off
;IntervalSec=10
;TopN=5
; Briefly suspends the busiest threads to record where they run (dev default)
;SampleBusyThreads=0

[CodeScan]
; 0 = off (dev default 30)
;IntervalSec=0
;ExeTextDiff=0
;DiskCompare=0
;IatWatch=0
;DiskModules=

[Hang]
;HeartbeatIntervalMs=100
;ThresholdMs=750
;DumpMs=6000
;MaxDumps=1

[Dumps]
;CrashDumps=1
;MaxFirstChanceDumps=0
; Full-memory dumps can be many GB
;FullMemory=0

[Protect]
; dev profile only. Comma-separated modules: log every memory-protection change on them, with the caller.
;WatchModules=
;LogLimit=2000

[Detours]
; dev profile only, all off by default. Each logs the calls with the calling module and stack.
; Memory made executable (VirtualAlloc/VirtualProtect with execute rights on non-image memory)
;ExecAlloc=0
; SetWindowLongPtr(GWLP_WNDPROC): who subclasses which window
;WndProc=0
; SetUnhandledExceptionFilter: who takes over crash handling
;Uef=0
; AddVectoredExceptionHandler: who installs exception handlers
;Veh=0
;LogLimit=1000

[Watch]
; dev profile only. Up to four hardware watchpoints: module+0xoffset[:1|2|4|8][:w|rw|x], e.g. game.exe+0x1234560:8:w
; Each hit is logged with the instruction and stack that touched the address.
;Addresses=
;LogLimit=200

[Live]
; Local named pipe for `panicbox live` and `panicbox mcp` (on by default in the dev profile)
;Enabled=0

[Report]
; Written by the dump helper after the game exits: Panicbox\\summary.txt with a likely-culprit ranking
;Summary=1
; Zip the logs, summary and this run's dumps into Panicbox\\reports\\ after a crash or when the game ends hung
;AutoBundle=1
; Ctrl + MarkKey builds a bundle at any time
;BundleHotkey=1
; Replace your user name, computer name and profile path in the summary and in text files in bundles
;Redact=1
; Total size of dumps included in one bundle
;MaxDumpMB=256
; More files to include (;-separated, relative to this folder, %VAR% and * allowed), e.g. mod logs
;ExtraFiles=
";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_ini_is_user_profile_defaults() {
        let ini = Ini::parse(DEFAULT_INI);
        let c = Config::from_ini(&ini, "game.exe");
        assert_eq!(c.profile, Profile::User);
        assert_eq!(c.scan_interval_sec, 0);
        assert!(!c.sample_busy_threads);
        assert!(c.game.is_none());
        assert!(should_attach(&ini, "game.exe"));
    }

    #[test]
    fn dev_profile_with_overrides() {
        let ini = Ini::parse("[General]\nprofile=DEV\n[codescan]\nIntervalSec=0x2\n[Protect]\nWatchModules=a.dll, b.dll\n");
        let c = Config::from_ini(&ini, "x.exe");
        assert_eq!(c.profile, Profile::Dev);
        assert!(c.sample_busy_threads);
        assert_eq!(c.scan_interval_sec, 2);
        assert_eq!(c.protect_watch, ["a.dll", "b.dll"]);
    }

    #[test]
    fn protect_watch_needs_dev_profile() {
        let c = Config::from_ini(&Ini::parse("[Protect]\nWatchModules=a.dll\n"), "x.exe");
        assert!(c.protect_watch.is_empty());
        assert!(c.protect_watch_ignored);
    }

    #[test]
    fn game_profile_selection_and_quiet_exceptions() {
        let c = Config::from_ini(&Ini::parse("[Exceptions]\nQuiet=mod.dll:0xC0000005\n"), "crimsondesert.exe");
        assert_eq!(c.game.map(|g| g.name), Some("Crimson Desert"));
        assert!(c.is_quiet("CrimsonDesert.exe", 0x8000_0004));
        assert!(c.is_quiet("MOD.dll", 0xC000_0005));
        assert!(!c.is_quiet("mod.dll", 0x8000_0003));
        let none = Config::from_ini(&Ini::parse("[General]\nGameProfile=none\n"), "CrimsonDesert.exe");
        assert!(none.game.is_none());
    }

    #[test]
    fn every_game_profile_is_documented() {
        let doc = include_str!("../../../docs/games.md");
        for g in GAME_PROFILES {
            assert!(doc.contains(g.name), "docs/games.md does not list {}", g.name);
            for exe in g.exe_names {
                assert!(doc.contains(exe), "docs/games.md does not list {exe} for {}", g.name);
            }
        }
    }

    #[test]
    fn dev_only_detours_and_watches() {
        let text = "[Detours]\nExecAlloc=1\n[Watch]\nAddresses=game.exe+0x10:4:rw, mod.dll+0x20:x, bad, a.dll+0x1:3\n";
        let user = Config::from_ini(&Ini::parse(text), "x.exe");
        assert!(!user.detour_exec && user.watches.is_empty() && user.dev_keys_ignored);
        let dev = Config::from_ini(&Ini::parse(&format!("[General]\nProfile=dev\n{text}")), "x.exe");
        assert!(dev.detour_exec && !dev.detour_veh && dev.live);
        assert_eq!(
            dev.watches,
            [
                WatchSpec { module: "game.exe".into(), offset: 0x10, len: 4, kind: WatchKind::ReadWrite },
                WatchSpec { module: "mod.dll".into(), offset: 0x20, len: 1, kind: WatchKind::Execute },
            ]
        );
    }

    #[test]
    fn process_targeting() {
        assert!(!should_attach(&Ini::default(), "crashpad_handler.exe"));
        assert!(!should_attach(&Ini::parse("[General]\nEnabled=0\n"), "game.exe"));
        let only = Ini::parse("[General]\nProcesses=Game.exe\n");
        assert!(should_attach(&only, "game.exe"));
        assert!(!should_attach(&only, "launcher.exe"));
        assert!(should_attach(&Ini::parse("[General]\nExcludeProcesses=\n"), "crashpad_handler.exe"));
    }
}
