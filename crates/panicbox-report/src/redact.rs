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

//! Removes the username, computer name and profile path from text before it leaves the machine. Applies to the
//! summary and to every text file copied into a bundle. Minidumps are binary and are not redacted.

/// Replacement rules, longest first so a profile path is replaced before the username inside it.
#[derive(Debug, Default, Clone)]
pub struct Redactor {
    rules: Vec<(String, String, bool)>,
}

impl Redactor {
    /// Rules for the current user, from `USERPROFILE`, `USERNAME` and `COMPUTERNAME`.
    pub fn from_env() -> Self {
        let get = |k: &str| std::env::var(k).ok().filter(|v| !v.trim().is_empty());
        Self::new(get("USERPROFILE").as_deref(), get("USERNAME").as_deref(), get("COMPUTERNAME").as_deref())
    }

    pub fn new(profile: Option<&str>, user: Option<&str>, computer: Option<&str>) -> Self {
        let mut rules = Vec::new();
        if let Some(p) = profile {
            let p = p.trim_end_matches(['\\', '/']);
            rules.push((p.to_string(), "%USERPROFILE%".to_string(), false));
            // The same path as it appears inside JSON strings, and with forward slashes.
            rules.push((p.replace('\\', "\\\\"), "%USERPROFILE%".to_string(), false));
            rules.push((p.replace('\\', "/"), "%USERPROFILE%".to_string(), false));
        }
        // Very short names would match inside ordinary words.
        if let Some(u) = user.filter(|u| u.chars().count() >= 3) {
            rules.push((u.to_string(), "<user>".to_string(), true));
        }
        if let Some(c) = computer.filter(|c| c.chars().count() >= 3) {
            rules.push((c.to_string(), "<computer>".to_string(), true));
        }
        rules.sort_by_key(|r| std::cmp::Reverse(r.0.len()));
        Self { rules }
    }

    pub fn is_empty(&self) -> bool {
        self.rules.is_empty()
    }

    pub fn apply(&self, text: &str) -> String {
        let mut out = text.to_string();
        for (from, to, word) in &self.rules {
            out = replace_ci(&out, from, to, *word);
        }
        out
    }
}

fn is_word(c: Option<char>) -> bool {
    c.is_some_and(|c| c.is_alphanumeric() || c == '_')
}

/// ASCII-case-insensitive replacement; with `word`, only where `from` is not part of a longer word.
fn replace_ci(text: &str, from: &str, to: &str, word: bool) -> String {
    if from.is_empty() {
        return text.to_string();
    }
    let lower = text.to_ascii_lowercase();
    let needle = from.to_ascii_lowercase();
    let mut out = String::with_capacity(text.len());
    let mut last = 0;
    let mut pos = 0;
    while let Some(i) = lower[pos..].find(&needle).map(|i| i + pos) {
        let end = i + needle.len();
        let bounded = !word || (!is_word(text[..i].chars().next_back()) && !is_word(text[end..].chars().next()));
        if bounded {
            out.push_str(&text[last..i]);
            out.push_str(to);
            last = end;
        }
        pos = if bounded { end } else { i + text[i..].chars().next().map_or(1, char::len_utf8) };
    }
    out.push_str(&text[last..]);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacts_paths_and_names() {
        let r = Redactor::new(Some("C:\\Users\\Alice\\"), Some("Alice"), Some("ALICE-PC"));
        let t = r"exe C:\users\alice\Games\x.exe json C:\\Users\\Alice\\a fwd C:/Users/Alice/b by alice on alice-pc, Alicent";
        assert_eq!(r.apply(t), r"exe %USERPROFILE%\Games\x.exe json %USERPROFILE%\\a fwd %USERPROFILE%/b by <user> on <computer>, Alicent");
    }

    #[test]
    fn ignores_short_names() {
        let r = Redactor::new(None, Some("al"), None);
        assert!(r.is_empty());
        assert_eq!(r.apply("al"), "al");
    }
}
