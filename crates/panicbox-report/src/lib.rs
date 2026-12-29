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

//! Post-run reporting for Panicbox: reads the plugin's `Panicbox\events.jsonl`, writes `Panicbox\summary.txt` with a
//! suspect ranking, and builds redacted report bundles. Used by the plugin's dump helper (automatically, after the game
//! exits or on request) and by the `panicbox` CLI.

pub mod bundle;
pub mod rank;
pub mod redact;
pub mod run;
pub mod summary;

use panicbox_shared::ini::{Ini, split_list};
use panicbox_shared::{names, out_dir};
use run::Run;
use std::io;
use std::path::{Path, PathBuf};

/// `[Report]` settings.
#[derive(Debug, Clone)]
pub struct ReportConfig {
    /// Write `summary.txt` when the game exits.
    pub summary: bool,
    /// Build a bundle automatically after a crash, or when the game ended while hung.
    pub auto_bundle: bool,
    /// Replace the username, computer name and profile path in text files.
    pub redact: bool,
    /// Total size of dumps included in one bundle.
    pub max_dump_mb: u64,
    /// More files to include (mod logs, configs); relative to the plugin directory, `%VAR%` and `*` allowed.
    pub extra_files: Vec<String>,
}

impl Default for ReportConfig {
    fn default() -> Self {
        Self { summary: true, auto_bundle: true, redact: true, max_dump_mb: 256, extra_files: Vec::new() }
    }
}

impl ReportConfig {
    pub fn from_ini(ini: &Ini) -> Self {
        let d = Self::default();
        Self {
            summary: ini.get_bool("Report", "Summary").unwrap_or(d.summary),
            auto_bundle: ini.get_bool("Report", "AutoBundle").unwrap_or(d.auto_bundle),
            redact: ini.get_bool("Report", "Redact").unwrap_or(d.redact),
            max_dump_mb: ini.get_int("Report", "MaxDumpMB").map_or(d.max_dump_mb, |v| v.max(0) as u64),
            extra_files: ini.get("Report", "ExtraFiles").map(split_list).unwrap_or_default(),
        }
    }

    pub fn load(dir: &Path) -> Self {
        Ini::load(&dir.join(names::INI)).map_or_else(Self::default, |i| Self::from_ini(&i))
    }
}

/// Reads the run's event stream for the plugin in `dir`.
pub fn load_run(dir: &Path) -> io::Result<Run> {
    let bytes = std::fs::read(out_dir(dir).join(names::JSONL))?;
    Ok(Run::parse(&String::from_utf8_lossy(&bytes)))
}

/// Writes `summary.txt` (redacted when configured) and returns its path.
pub fn write_summary(dir: &Path, run: &Run, cfg: &ReportConfig) -> io::Result<PathBuf> {
    let text = summary::summary(run);
    let text = if cfg.redact { redact::Redactor::from_env().apply(&text) } else { text };
    let path = out_dir(dir).join(names::SUMMARY);
    std::fs::write(&path, text)?;
    Ok(path)
}

#[derive(Debug, Default)]
pub struct Outputs {
    pub summary: Option<PathBuf>,
    pub bundle: Option<PathBuf>,
}

/// After the game has exited: the summary, plus a bundle if the run crashed or ended hung.
pub fn after_exit(dir: &Path) -> io::Result<Outputs> {
    let cfg = ReportConfig::load(dir);
    let run = load_run(dir)?;
    let mut out = Outputs::default();
    if cfg.summary {
        out.summary = Some(write_summary(dir, &run, &cfg)?);
    }
    let hung = run.hangs.last().is_some_and(|h| h.ms.is_none()) && run.exit.is_none();
    if cfg.auto_bundle && (run.crashed() || hung) {
        let reason = if run.crashed() { "the game crashed" } else { "the game ended while not responding" };
        out.bundle = Some(bundle::build(dir, &run, &cfg, reason)?);
    }
    Ok(out)
}

/// On request (hotkey, CLI, live endpoint): a fresh summary and a bundle of everything so far.
pub fn on_request(dir: &Path, reason: &str) -> io::Result<Outputs> {
    let cfg = ReportConfig::load(dir);
    let run = load_run(dir)?;
    Ok(Outputs { summary: Some(write_summary(dir, &run, &cfg)?), bundle: Some(bundle::build(dir, &run, &cfg, reason)?) })
}
