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

//! Process-wide state set once during attach.

use crate::config::Config;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

static CONFIG: OnceLock<Config> = OnceLock::new();
static PLUGIN: OnceLock<PathBuf> = OnceLock::new();
static EXE_NAME: OnceLock<String> = OnceLock::new();

pub fn init(config: Config, plugin: PathBuf, exe_name: String) {
    let _ = CONFIG.set(config);
    let _ = PLUGIN.set(plugin);
    let _ = EXE_NAME.set(exe_name);
}

/// Only valid after `init`; every hook and thread is installed after it.
pub fn cfg() -> &'static Config {
    CONFIG.get().expect("configuration is set before any hook or thread starts")
}

/// Full path of the plugin, whatever it was renamed to.
pub fn plugin_path() -> &'static Path {
    PLUGIN.get().map_or(Path::new(""), PathBuf::as_path)
}

/// Directory containing the plugin and its INI.
pub fn dir() -> &'static Path {
    plugin_path().parent().filter(|d| !d.as_os_str().is_empty()).unwrap_or(Path::new("."))
}

/// `Panicbox\` next to the plugin; all output goes here.
pub fn out_dir() -> &'static Path {
    static OUT: OnceLock<PathBuf> = OnceLock::new();
    OUT.get_or_init(|| panicbox_shared::out_dir(dir()))
}

pub fn exe_name() -> &'static str {
    EXE_NAME.get().map_or("", String::as_str)
}
