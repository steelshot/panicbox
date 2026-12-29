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

//! Heuristic "likely culprit" ranking. Each piece of evidence adds points to a module and records a reason a person can
//! check. The result is a hint for where to look first, not a verdict: a module can top the list because it was the
//! victim of someone else's bug.

use crate::run::{Run, frame_module};
use std::collections::HashMap;

#[derive(Debug, Clone)]
pub struct Suspect {
    pub module: String,
    pub version: String,
    pub score: u32,
    pub reasons: Vec<String>,
    /// The game's own executable; reported separately because "the game crashed in its own code" is often a symptom.
    pub is_game: bool,
}

/// Points below which a module is not listed.
pub const MIN_SCORE: u32 = 10;

struct Scorer<'a> {
    run: &'a Run,
    map: HashMap<String, Suspect>,
}

impl<'a> Scorer<'a> {
    /// Modules that are never suspects: system DLLs, anonymous memory and Panicbox itself.
    fn eligible(&self, module: &str) -> bool {
        let l = module.to_ascii_lowercase();
        !(module.is_empty() || l.starts_with("anon@") || l.starts_with("0x") || l.contains("panicbox") || self.run.is_system(module))
    }

    /// `anon@...` frames are usually hook trampolines; attribute them to the owner of a patch whose jump chain passes
    /// through the same region.
    fn resolve(&self, module: &str) -> String {
        if module.starts_with("anon@") {
            for p in &self.run.patches {
                if !p.owner.is_empty() && p.chain.iter().any(|c| frame_module(c) == module) {
                    return p.owner.clone();
                }
            }
        }
        module.to_string()
    }

    fn add(&mut self, module: &str, points: u32, reason: String) {
        let module = self.resolve(module);
        if !self.eligible(&module) {
            return;
        }
        let key = module.to_ascii_lowercase();
        let is_game = module.eq_ignore_ascii_case(self.run.exe_name());
        let version = self.run.module(&module).map(|m| m.version.clone()).unwrap_or_default();
        let s = self.map.entry(key).or_insert_with(|| Suspect { module: module.clone(), version, score: 0, reasons: Vec::new(), is_game });
        s.score += points;
        if !s.reasons.contains(&reason) {
            s.reasons.push(reason);
        }
    }

    /// Distinct eligible modules on a stack, innermost first.
    fn stack_modules(&self, frames: &[String]) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        for f in frames {
            let m = self.resolve(frame_module(f));
            if self.eligible(&m) && !out.iter().any(|o| o.eq_ignore_ascii_case(&m)) {
                out.push(m);
            }
        }
        out
    }
}

pub fn rank(run: &Run) -> Vec<Suspect> {
    let mut s = Scorer { run, map: HashMap::new() };

    if let Some(c) = &run.crash {
        let what = format!("{} ({})", c.name, c.code);
        s.add(&c.module, 60, format!("the crash happened inside it: {what} at {}", c.site));
        let mut stack = c.stack.clone();
        stack.extend(c.scan.iter().cloned());
        let on_stack = s.stack_modules(&stack);
        for (k, m) in on_stack.iter().enumerate().take(4) {
            if k == 0 && !m.eq_ignore_ascii_case(&c.module) {
                s.add(m, 40, "first mod code on the crashing thread's stack".into());
            } else if !m.eq_ignore_ascii_case(&c.module) {
                s.add(m, 10, "on the crashing thread's stack".into());
            }
        }
        let stack_mods: Vec<String> = stack.iter().map(|f| frame_module(f).to_ascii_lowercase()).collect();
        // Patches found by the code scan; a hook registered through the SDK names its module (the caller) and purpose.
        let mut covered: Vec<&crate::run::Hook> = Vec::new();
        for p in run.patches.iter().filter(|p| !p.restored) {
            let reg = run.registered_hook(&p.module, &p.offset);
            covered.extend(reg);
            let (owner, how) = match reg {
                Some(h) if !h.caller.is_empty() => (h.caller.clone(), format!(" (registered as \"{}\": {})", h.owner, h.purpose)),
                _ => (p.owner.clone(), String::new()),
            };
            if !owner.is_empty() && stack_mods.contains(&p.module.to_ascii_lowercase()) {
                s.add(&owner, 15, format!("hooks {}, which is on the crashing stack{how}", p.module));
            }
        }
        // Registered hooks the code scan did not see (it runs by default only in the dev profile).
        for h in run.hooks.iter().filter(|h| !covered.iter().any(|c| std::ptr::eq(*c, *h))) {
            let target = frame_module(&h.target).to_ascii_lowercase();
            if stack_mods.contains(&target) && !h.caller.is_empty() {
                s.add(
                    &h.caller,
                    15,
                    format!("registered a hook in {} (\"{}\"), which is on the crashing stack", frame_module(&h.target), h.purpose),
                );
            }
        }
        for m in run.modules.iter().filter(|m| m.loaded_at > 0.0 && c.t - m.loaded_at >= 0.0 && c.t - m.loaded_at <= 10.0) {
            s.add(&m.name, 5, format!("loaded {:.1} s before the crash", c.t - m.loaded_at));
        }
        if let Some(b) = run.breadcrumbs.iter().rev().find(|b| c.t - b.t >= 0.0 && c.t - b.t <= 5.0) {
            s.add(&b.source, 5, format!("was active just before the crash: \"{}\"", b.text));
        }
    }

    for h in &run.hangs {
        let dur = h.ms.map_or_else(|| "still hung at the end".to_string(), |ms| format!("{ms:.0} ms"));
        for sample in &h.samples {
            let mods = s.stack_modules(sample);
            if let Some(first) = mods.first() {
                s.add(first, 10, format!("innermost mod code on the window thread during a hang ({dur})"));
            }
            for m in mods.iter().skip(1).take(3) {
                s.add(m, 3, "on the window thread's stack during a hang".into());
            }
        }
    }

    for c in run.counts.values().filter(|c| matches!(c.code.as_str(), "0xC0000005" | "0xC000001D" | "0xC0000096" | "0xC0000374")) {
        if c.count > 0 {
            let points = (u64::BITS - (c.count as u64).leading_zeros()).min(10);
            s.add(&c.module, points, format!("{} first-chance {} at {}", c.count, c.name, c.site));
        }
    }

    let mut out: Vec<Suspect> = s.map.into_values().filter(|x| x.score >= MIN_SCORE).collect();
    out.sort_by(|a, b| b.score.cmp(&a.score).then_with(|| a.module.cmp(&b.module)));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const RUN: &str = r#"{"t":0,"ev":"start","exe_name":"game.exe"}
{"t":0,"ev":"module","action":"initial","name":"game.exe"}
{"t":0,"ev":"module","action":"initial","name":"ntdll.dll","system":true}
{"t":0,"ev":"module","action":"initial","name":"Panicbox.asi"}
{"t":1,"ev":"module","action":"load","name":"hooker.dll","version":"2.0"}
{"t":1,"ev":"module","action":"load","name":"victim.dll"}
{"t":2,"ev":"patch","module":"ntdll.dll","offset":"0x10","chain":["anon@7FF000+0x0","hooker.dll+0x50"],"owner":"hooker.dll"}
{"t":5,"ev":"crash","code":"0xC0000005","name":"ACCESS_VIOLATION","site":"ntdll.dll+0x20","module":"ntdll.dll","system":true,"stack":["ntdll.dll+0x20","anon@7FF000+0x8","victim.dll+0x99","game.exe+0x1"]}
"#;

    #[test]
    fn crash_in_system_code_blames_callers_and_hookers() {
        let r = rank(&Run::parse(RUN));
        let names: Vec<_> = r.iter().map(|s| s.module.as_str()).collect();
        // The trampoline frame resolves to hooker.dll, which is both first on the stack and hooks ntdll.
        assert_eq!(names[0], "hooker.dll");
        assert!(r[0].reasons.iter().any(|x| x.contains("hooks ntdll.dll")));
        assert!(names.contains(&"victim.dll"));
        assert!(!names.iter().any(|n| n.contains("ntdll") || n.contains("Panicbox")));
        assert!(r.iter().find(|s| s.module == "game.exe").is_some_and(|s| s.is_game));
    }

    #[test]
    fn registered_hook_is_attributed_once_to_its_module() {
        let run = format!(
            "{RUN}{}\n",
            r#"{"t":3,"ev":"hook","target":"ntdll.dll+0x10","owner":"Hooker Mod","purpose":"fix things","caller":"hooker.dll"}"#
        );
        let r = rank(&Run::parse(&run));
        assert!(!r.iter().any(|s| s.module == "Hooker Mod"));
        let h = r.iter().find(|s| s.module == "hooker.dll").unwrap();
        assert!(h.reasons.iter().any(|x| x.contains("registered as \"Hooker Mod\": fix things")));
        assert!(!h.reasons.iter().any(|x| x.starts_with("registered a hook")));
    }
}
