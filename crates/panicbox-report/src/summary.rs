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

//! The human-readable run summary (`Panicbox\summary.txt`). The top part (outcome and likely culprits) is short
//! enough to paste into Discord or an issue; the rest gives a mod author the details.

use crate::rank::{Suspect, rank};
use crate::run::Run;
use std::fmt::Write;

fn duration(s: f64) -> String {
    let s = s.max(0.0) as u64;
    match s {
        0..60 => format!("{s} s"),
        60..3600 => format!("{}m {:02}s", s / 60, s % 60),
        _ => format!("{}h {:02}m", s / 3600, s % 3600 / 60),
    }
}

/// One-line outcome of the run.
pub fn outcome(run: &Run) -> String {
    let after = duration(run.last_t);
    if let Some(c) = &run.crash {
        let mut s = format!("CRASHED after {after}: {} ({}) in {}", c.name, c.code, if c.module.is_empty() { "?" } else { &c.module });
        if !c.access.is_empty() {
            let _ = write!(s, ", {} of {}", c.access, c.target);
        }
        if c.null_call {
            s.push_str(" (call through a null pointer)");
        }
        return s;
    }
    if run.hangs.last().is_some_and(|h| h.ms.is_none()) {
        return format!("HUNG: the game window stopped responding and the run ended {after} after start without recovering");
    }
    if let Some(end) = run.process_end.as_ref().filter(|e| e.is_failure()) {
        let name = if end.name.is_empty() { String::new() } else { format!(" ({})", end.name) };
        return format!(
            "CRASHED after {after}: the process ended with status {}{name}, but no exception reached Panicbox (for example a fail-fast or abort)",
            end.code_text()
        );
    }
    let code = run.process_end.as_ref().map(|e| e.code);
    let code_text = run.process_end.as_ref().map_or_else(String::new, |e| e.code_text());
    match (&run.exit, code) {
        (Some(e), _) if e.crashed => format!("CRASHED after {after} (reported at exit)"),
        (Some(_), None | Some(0)) => format!("exited normally after {after}"),
        (Some(_), Some(_)) => format!("exited after {after} with exit code {code_text}"),
        // Some games end their own process directly, so the plugin never sees the normal shutdown.
        (None, Some(0)) => format!("exited normally after {after} (the game ended its process without the usual shutdown)"),
        (None, Some(_)) => {
            format!(
                "ended after {after} with exit code {code_text} without a clean shutdown (killed, or the game ended itself with an error)"
            )
        }
        (None, None) => format!("ended after {after} without a clean shutdown (killed, terminated, or still running)"),
    }
}

fn suspect_lines(out: &mut String, suspects: &[Suspect], limit: usize) {
    if suspects.is_empty() {
        out.push_str("  No module stands out. Check the crash, hang and exception sections below.\n");
        return;
    }
    for (i, s) in suspects.iter().take(limit).enumerate() {
        let ver = if s.version.is_empty() { String::new() } else { format!(" v{}", s.version) };
        let game = if s.is_game { " (the game itself)" } else { "" };
        let _ = writeln!(out, "  {}. {}{ver}{game}  [score {}]", i + 1, s.module, s.score);
        for r in s.reasons.iter().take(4) {
            let _ = writeln!(out, "       - {r}");
        }
    }
}

/// The full summary text.
pub fn summary(run: &Run) -> String {
    let mut o = String::new();
    let st = run.start.clone().unwrap_or_default();
    let _ = writeln!(
        o,
        "Panicbox summary: {}{}{}",
        if st.exe_name.is_empty() { "unknown game" } else { &st.exe_name },
        if st.exe_version.is_empty() { String::new() } else { format!(" v{}", st.exe_version) },
        if st.local_time.is_empty() { String::new() } else { format!(", started {}", st.local_time.replace('T', " ")) }
    );
    let _ = writeln!(
        o,
        "Panicbox {} | profile {} | Windows {}{}",
        if st.version.is_empty() { "?" } else { &st.version },
        if st.profile.is_empty() { "?" } else { &st.profile },
        if st.os.is_empty() { "?" } else { &st.os },
        if st.wine.is_empty() { String::new() } else { format!(" (Wine {})", st.wine) }
    );
    let _ = writeln!(o, "Outcome: {}", outcome(run));
    let mods = run.modules.iter().filter(|m| !m.system && m.unloaded_at.is_none()).count();
    let _ = writeln!(
        o,
        "{} hang(s), {} exception(s) at {} site(s), {} non-system module(s) loaded",
        run.hangs.len(),
        run.total_exceptions,
        run.counts.len(),
        mods
    );

    let suspects = rank(run);
    o.push_str("\nLikely culprits (a hint from the evidence below, not a verdict):\n");
    suspect_lines(&mut o, &suspects, 5);

    if let Some(c) = &run.crash {
        let _ = writeln!(o, "\n== Crash ==\n  {} ({}) at {}", c.name, c.code, c.at);
        if c.site != c.at {
            let _ = writeln!(o, "  raised from {}", c.site);
        }
        if !c.access.is_empty() {
            let _ = writeln!(o, "  {} of address {}", c.access, c.target);
        }
        let _ = writeln!(
            o,
            "  thread started at {}{}",
            c.thread_start,
            if c.thread_name.is_empty() { String::new() } else { format!(" \"{}\"", c.thread_name) }
        );
        if !c.stack.is_empty() {
            o.push_str("  stack:\n");
            for (i, f) in c.stack.iter().take(16).enumerate() {
                let _ = writeln!(o, "    #{i:02} {f}");
            }
        }
        if !c.scan.is_empty() {
            let _ =
                writeln!(o, "  return addresses found on the stack: {}", c.scan.iter().take(10).cloned().collect::<Vec<_>>().join(", "));
        }
    }

    for d in run.dumps.iter().filter(|d| d.ok) {
        let _ = writeln!(o, "  dump ({}): {}", d.tag, d.path);
    }

    if !run.hangs.is_empty() {
        let longest = run.hangs.iter().filter_map(|h| h.ms).fold(0.0, f64::max);
        let _ = writeln!(o, "\n== Hangs ==\n  {} hang(s), longest {longest:.0} ms", run.hangs.len());
        for h in run.hangs.iter().rev().take(3) {
            let dur = h.ms.map_or_else(|| "unfinished".to_string(), |ms| format!("{ms:.0} ms"));
            let top = h.samples.first().map(|s| s.iter().take(6).cloned().collect::<Vec<_>>().join(" <- ")).unwrap_or_default();
            let _ = writeln!(o, "  at {}: {dur}; window thread: {top}", duration(h.t));
        }
    }

    if !run.counts.is_empty() {
        let mut sites: Vec<_> = run.counts.values().collect();
        sites.sort_by_key(|c| std::cmp::Reverse(c.count));
        o.push_str("\n== Most frequent exceptions ==\n");
        for c in sites.iter().take(10) {
            let _ = writeln!(o, "  x{:<8} {} ({}) at {}", c.count, c.name, c.code, c.site);
        }
    }

    let patches: Vec<_> = run.patches.iter().filter(|p| !p.restored).collect();
    if !patches.is_empty() {
        o.push_str("\n== Code patches (hooks) ==\n");
        let mut by_owner: Vec<(String, Vec<String>)> = Vec::new();
        for p in &patches {
            let owner = match (p.registered_owner.is_empty(), p.owner.is_empty()) {
                (false, _) => format!("{} (registered: {})", p.registered_owner, p.registered_purpose),
                (true, false) => p.owner.clone(),
                _ => "unknown owner".to_string(),
            };
            let at = format!("{}+{}", p.module, p.offset);
            match by_owner.iter_mut().find(|(o, _)| *o == owner) {
                Some((_, v)) => v.push(at),
                None => by_owner.push((owner, vec![at])),
            }
        }
        for (owner, sites) in by_owner {
            let more = if sites.len() > 6 { format!(" and {} more", sites.len() - 6) } else { String::new() };
            let _ = writeln!(o, "  {owner}: {}{more}", sites.iter().take(6).cloned().collect::<Vec<_>>().join(", "));
        }
    }

    if !run.wndproc_changes.is_empty() || !run.uef_replaced_by.is_empty() {
        o.push_str("\n== Takeovers ==\n");
        for (from, to) in &run.wndproc_changes {
            let _ = writeln!(o, "  main window procedure subclassed: {from} -> {to}");
        }
        for by in &run.uef_replaced_by {
            let _ = writeln!(o, "  crash filter replaced by {by}");
        }
    }

    if !run.caller_events.is_empty() {
        o.push_str("\n== Watched calls (dev detours) ==\n");
        let mut counts: Vec<((String, String), usize)> = Vec::new();
        for e in &run.caller_events {
            let k = (e.ev.clone(), run.first_mod_frame(&e.caller).to_string());
            match counts.iter_mut().find(|(c, _)| *c == k) {
                Some((_, n)) => *n += 1,
                None => counts.push((k, 1)),
            }
        }
        counts.sort_by_key(|c| std::cmp::Reverse(c.1));
        for ((ev, m), n) in counts.iter().take(12) {
            let _ = writeln!(o, "  {ev} x{n} from {}", if m.is_empty() { "?" } else { m });
        }
    }

    if !run.hooks.is_empty() || !run.context.is_empty() || !run.breadcrumbs.is_empty() {
        o.push_str("\n== Reported by mods (SDK) ==\n");
        for h in &run.hooks {
            let _ = writeln!(o, "  hook: {} at {} for \"{}\"", h.owner, h.target, h.purpose);
        }
        for ((src, k), v) in &run.context {
            let _ = writeln!(o, "  context: [{src}] {k} = {v}");
        }
        for b in run.breadcrumbs.iter().rev().take(10).rev() {
            let _ = writeln!(o, "  breadcrumb at {}: [{}] {}", duration(b.t), b.source, b.text);
        }
    }

    let mut loaded: Vec<_> = run.modules.iter().filter(|m| !m.system).collect();
    loaded.dedup_by(|a, b| a.name.eq_ignore_ascii_case(&b.name));
    if !loaded.is_empty() {
        let _ = writeln!(o, "\n== Non-system modules ({}) ==", loaded.len());
        for m in loaded {
            let when = if m.loaded_at > 0.0 { format!(" (loaded at {})", duration(m.loaded_at)) } else { String::new() };
            let gone = if m.unloaded_at.is_some() { " [unloaded]" } else { "" };
            let ver = if m.version.is_empty() { String::new() } else { format!(" v{}", m.version) };
            let _ = writeln!(o, "  {}{ver}{when}{gone}", m.name);
        }
    }
    if run.bad_lines > 0 {
        let _ = writeln!(o, "\n({} unreadable line(s) in the event stream were skipped)", run.bad_lines);
    }
    o.replace('\n', "\r\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn outcome_of(events: &str) -> (String, bool) {
        let run = Run::parse(&format!("{{\"t\":0.0,\"ev\":\"start\"}}\n{events}"));
        (outcome(&run), run.crashed())
    }

    #[test]
    fn outcome_uses_the_exit_code_when_the_plugin_saw_no_shutdown() {
        let (o, crashed) = outcome_of(r#"{"t":90.0,"ev":"process_end","exit_code":"0x00000000","name":""}"#);
        assert!(o.starts_with("exited normally after 1m 30s (the game ended its process"), "{o}");
        assert!(!crashed);

        let (o, crashed) = outcome_of(r#"{"t":5.0,"ev":"process_end","exit_code":"0x00000001","name":""}"#);
        assert!(o.starts_with("ended after 5 s with exit code 1 without a clean shutdown"), "{o}");
        assert!(!crashed);

        let (o, crashed) = outcome_of(r#"{"t":5.0,"ev":"process_end","exit_code":"0xFFFFFFFF","name":""}"#);
        assert!(o.contains("exit code 0xFFFFFFFF"), "{o}");
        assert!(!crashed);

        let (o, _) = outcome_of("");
        assert!(o.contains("without a clean shutdown (killed, terminated, or still running)"), "{o}");
    }

    #[test]
    fn outcome_reports_a_failure_status_as_a_crash() {
        let (o, crashed) = outcome_of(r#"{"t":5.0,"ev":"process_end","exit_code":"0xC0000409","name":"STACK_BUFFER_OVERRUN/FAST_FAIL"}"#);
        assert!(o.starts_with("CRASHED after 5 s: the process ended with status 0xC0000409 (STACK_BUFFER_OVERRUN/FAST_FAIL)"), "{o}");
        assert!(crashed);

        let (_, crashed) = outcome_of(r#"{"t":5.0,"ev":"process_end","exit_code":"0xC000013A","name":"CONTROL_C_EXIT"}"#);
        assert!(!crashed);
    }

    #[test]
    fn outcome_prefers_the_plugin_exit_event() {
        let exit = r#"{"t":9.0,"ev":"exit","reason":"process_exit","crashed":false}"#;
        let (o, _) = outcome_of(&format!("{exit}\n{}", r#"{"t":9.1,"ev":"process_end","exit_code":"0x00000000","name":""}"#));
        assert_eq!(o, "exited normally after 9 s");
        let (o, _) = outcome_of(&format!("{exit}\n{}", r#"{"t":9.1,"ev":"process_end","exit_code":"0x00000002","name":""}"#));
        assert_eq!(o, "exited after 9 s with exit code 2");
        let (o, _) = outcome_of(exit);
        assert_eq!(o, "exited normally after 9 s");
    }
}
