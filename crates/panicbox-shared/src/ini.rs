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

//! Minimal INI reader shared by the plugin, the dumper and the CLI.
//!
//! Hand-written rather than `rust-ini`: a malformed line is skipped instead of failing the whole file or merging
//! into the next key, so a typo cannot lose `[General] Enabled=0`; values (Windows paths included) are kept literally.

use std::path::Path;

/// Integer in decimal or `0x` hex, optionally negative.
pub fn parse_int(s: &str) -> Option<i64> {
    let (neg, s) = s.strip_prefix('-').map_or((false, s), |r| (true, r));
    let v = match s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        Some(h) => i64::from_str_radix(h, 16).ok()?,
        None => s.parse().ok()?,
    };
    Some(if neg { -v } else { v })
}

/// Comma- or semicolon-separated list, trimmed, empty items dropped.
pub fn split_list(v: &str) -> Vec<String> {
    v.split([',', ';']).map(str::trim).filter(|s| !s.is_empty()).map(str::to_string).collect()
}

/// `[Section]`, `Key=Value`, `;`/`#` comment lines; names are case-insensitive and the last duplicate wins.
#[derive(Default, Debug)]
pub struct Ini {
    entries: Vec<(String, String, String)>,
}

impl Ini {
    pub fn parse(text: &str) -> Self {
        let mut entries = Vec::new();
        let mut section = String::new();
        for line in text.trim_start_matches('\u{feff}').lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with(';') || line.starts_with('#') {
                continue;
            }
            if let Some(s) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
                section = s.trim().to_string();
            } else if let Some((k, v)) = line.split_once('=') {
                entries.push((section.clone(), k.trim().to_string(), v.trim().to_string()));
            }
        }
        Self { entries }
    }

    pub fn load(path: &Path) -> Option<Self> {
        std::fs::read(path).ok().map(|b| Self::parse(&String::from_utf8_lossy(&b)))
    }

    pub fn get(&self, section: &str, key: &str) -> Option<&str> {
        self.entries
            .iter()
            .rev()
            .find(|(s, k, _)| s.eq_ignore_ascii_case(section) && k.eq_ignore_ascii_case(key))
            .map(|(_, _, v)| v.as_str())
    }

    pub fn get_int(&self, section: &str, key: &str) -> Option<i64> {
        self.get(section, key).and_then(parse_int)
    }

    pub fn get_bool(&self, section: &str, key: &str) -> Option<bool> {
        match self.get(section, key)?.to_ascii_lowercase().as_str() {
            "1" | "true" | "yes" | "on" => Some(true),
            "0" | "false" | "no" | "off" => Some(false),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_sections_case_insensitively() {
        let ini = Ini::parse("\u{feff}; c\n[A]\nk = 0x10\n[b]\nK=yes\nk=no\n");
        assert_eq!(ini.get_int("a", "K"), Some(16));
        assert_eq!(ini.get_bool("B", "k"), Some(false));
        assert_eq!(split_list(" x.dll ;y.dll,, "), ["x.dll", "y.dll"]);
        assert_eq!(parse_int("-0X1f"), Some(-31));
    }
}
