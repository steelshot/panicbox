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

//! The report bundle: one zip with the summary, logs, event stream, stats, this run's dumps (size-capped) and any
//! files mods or the user asked to include. Text files are redacted; a manifest lists what was included and skipped.

use crate::redact::Redactor;
use crate::run::Run;
use crate::{ReportConfig, summary};
use panicbox_shared::names;
use std::fmt::Write as _;
use std::fs::File;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, DateTime, ZipWriter};

const TEXT_EXTENSIONS: &[&str] = &["log", "txt", "ini", "json", "jsonl", "csv", "cfg", "toml", "xml", "yaml", "yml", "md"];
const MAX_EXTRA_FILE: u64 = 64 << 20;

fn is_text(p: &Path) -> bool {
    p.extension().and_then(|e| e.to_str()).is_some_and(|e| TEXT_EXTENSIONS.iter().any(|t| t.eq_ignore_ascii_case(e)))
}

/// Civil date from days since 1970-01-01 (Howard Hinnant's algorithm).
fn civil(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

/// UTC `(year, month, day, hour, minute, second)`.
fn utc(t: std::time::SystemTime) -> (i64, u32, u32, u32, u32, u32) {
    let secs = t.duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs()) as i64;
    let (y, mo, d) = civil(secs.div_euclid(86_400));
    let s = secs.rem_euclid(86_400) as u32;
    (y, mo, d, s / 3600, s % 3600 / 60, s % 60)
}

fn zip_time(t: std::time::SystemTime) -> DateTime {
    let (y, mo, d, h, mi, s) = utc(t);
    DateTime::from_date_and_time(y.clamp(1980, 2107) as u16, mo as u8, d as u8, h as u8, mi as u8, s as u8).unwrap_or_default()
}

pub fn stamp(t: std::time::SystemTime) -> String {
    let (y, mo, d, h, mi, s) = utc(t);
    format!("{y:04}{mo:02}{d:02}-{h:02}{mi:02}{s:02}Z")
}

struct Bundle<'a> {
    zip: ZipWriter<File>,
    redactor: Option<&'a Redactor>,
    manifest: String,
    names: Vec<String>,
}

impl Bundle<'_> {
    fn options(path: Option<&Path>) -> SimpleFileOptions {
        let mtime = path.and_then(|p| p.metadata().ok()).and_then(|m| m.modified().ok()).unwrap_or_else(std::time::SystemTime::now);
        SimpleFileOptions::default().compression_method(CompressionMethod::Deflated).large_file(true).last_modified_time(zip_time(mtime))
    }

    /// Unique name inside the archive.
    fn entry_name(&mut self, wanted: &str) -> String {
        let mut name = wanted.replace('\\', "/");
        let mut n = 2;
        while self.names.iter().any(|x| x.eq_ignore_ascii_case(&name)) {
            name = match wanted.rsplit_once('.') {
                Some((stem, ext)) => format!("{stem}_{n}.{ext}"),
                None => format!("{wanted}_{n}"),
            };
            n += 1;
        }
        self.names.push(name.clone());
        name
    }

    fn add_text(&mut self, name: &str, text: &str) -> io::Result<()> {
        let name = self.entry_name(name);
        self.zip.start_file(&name, Self::options(None))?;
        let text = self.redactor.map_or_else(|| text.to_string(), |r| r.apply(text));
        self.zip.write_all(text.as_bytes())
    }

    /// Adds a file from disk under `name`, recording the outcome in the manifest.
    fn add_file(&mut self, path: &Path, name: &str, max: u64) {
        let size = match path.metadata() {
            Ok(m) if m.is_file() => m.len(),
            Ok(_) => return self.skip(path, "not a file"),
            Err(e) => return self.skip(path, &e.to_string()),
        };
        if size > max {
            return self.skip(path, &format!("{} MB exceeds the {} MB limit", size >> 20, max >> 20));
        }
        let res = if is_text(path) {
            std::fs::read(path).and_then(|b| {
                let name = self.entry_name(name);
                self.zip.start_file(&name, Self::options(Some(path)))?;
                let text = String::from_utf8_lossy(&b);
                let text = self.redactor.map_or_else(|| text.to_string(), |r| r.apply(&text));
                self.zip.write_all(text.as_bytes()).map(|()| name)
            })
        } else {
            File::open(path).and_then(|mut f| {
                let name = self.entry_name(name);
                self.zip.start_file(&name, Self::options(Some(path)))?;
                io::copy(&mut f, &mut self.zip).map(|_| name)
            })
        };
        match res {
            Ok(entry) => {
                let _ = writeln!(self.manifest, "included  {entry}  ({} KB) from {}", size.div_ceil(1024), self.shown(path));
            }
            Err(e) => self.skip(path, &e.to_string()),
        }
    }

    fn skip(&mut self, path: &Path, why: &str) {
        let _ = writeln!(self.manifest, "skipped   {}: {why}", self.shown(path));
    }

    fn shown(&self, p: &Path) -> String {
        let s = p.display().to_string();
        self.redactor.map_or_else(|| s.clone(), |r| r.apply(&s))
    }
}

/// Expands `%VAR%` references.
pub fn expand_env(s: &str) -> String {
    let mut out = String::new();
    let mut rest = s;
    while let Some(a) = rest.find('%') {
        out.push_str(&rest[..a]);
        let after = &rest[a + 1..];
        match after.find('%') {
            Some(b) => {
                out.push_str(&std::env::var(&after[..b]).unwrap_or_default());
                rest = &after[b + 1..];
            }
            None => {
                out.push_str(&rest[a..]);
                rest = "";
            }
        }
    }
    out.push_str(rest);
    out
}

/// `ExtraFiles` entries: relative to `dir`, `%VAR%` expanded, `*` allowed in the file name.
fn expand_pattern(dir: &Path, pattern: &str) -> Vec<PathBuf> {
    let p = PathBuf::from(expand_env(pattern));
    let p = if p.is_absolute() { p } else { dir.join(p) };
    let Some(file) = p.file_name().and_then(|f| f.to_str()).filter(|f| f.contains('*')) else { return vec![p] };
    let (pre, post) = file.split_once('*').unwrap_or((file, ""));
    let (pre, post) = (pre.to_ascii_lowercase(), post.to_ascii_lowercase());
    let parent = p.parent().map(Path::to_path_buf).unwrap_or_default();
    let mut v: Vec<PathBuf> = std::fs::read_dir(&parent)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|e| {
            e.file_name().and_then(|n| n.to_str()).is_some_and(|n| {
                let n = n.to_ascii_lowercase();
                n.len() >= pre.len() + post.len() && n.starts_with(&pre) && n.ends_with(&post)
            })
        })
        .collect();
    v.sort();
    v
}

/// Dumps of this run in inclusion order: the crash dump first, then hang dumps, then first-chance dumps; newest first
/// within each group.
fn dump_order(run: &Run) -> Vec<PathBuf> {
    let rank = |tag: &str| match tag {
        t if t.starts_with("unhandled") => 0,
        t if t.starts_with("hang") => 1,
        _ => 2,
    };
    let mut d: Vec<_> = run.dumps.iter().enumerate().filter(|(_, d)| d.ok && !d.path.is_empty()).collect();
    d.sort_by_key(|(i, d)| (rank(&d.tag), std::cmp::Reverse(*i)));
    d.into_iter().map(|(_, d)| PathBuf::from(&d.path)).collect()
}

/// Writes the bundle for the plugin in `dir` into `<dir>\Panicbox\reports\` and returns its path.
pub fn build(dir: &Path, run: &Run, cfg: &ReportConfig, reason: &str) -> io::Result<PathBuf> {
    let out = panicbox_shared::out_dir(dir);
    let reports = out.join(names::REPORTS_DIR);
    std::fs::create_dir_all(&reports)?;
    let exe = Path::new(run.exe_name()).file_stem().and_then(|s| s.to_str()).unwrap_or("game").to_string();
    let final_path = reports.join(format!("Panicbox_report_{exe}_{}.zip", stamp(std::time::SystemTime::now())));
    let tmp = final_path.with_extension("zip.partial");
    let redactor = cfg.redact.then(Redactor::from_env);
    let mut b =
        Bundle { zip: ZipWriter::new(File::create(&tmp)?), redactor: redactor.as_ref(), manifest: String::new(), names: Vec::new() };

    b.add_text(names::SUMMARY, &summary::summary(run))?;
    for name in [names::LOG, names::JSONL, names::CSV] {
        b.add_file(&out.join(name), name, u64::MAX);
    }
    b.add_file(&dir.join(names::INI), names::INI, u64::MAX);
    let mut budget = cfg.max_dump_mb << 20;
    for d in dump_order(run) {
        let size = d.metadata().map_or(0, |m| m.len());
        if size > budget {
            b.skip(&d, &format!("dump size limit (MaxDumpMB={}) reached", cfg.max_dump_mb));
            continue;
        }
        budget -= size;
        let name = format!("dumps/{}", d.file_name().and_then(|n| n.to_str()).unwrap_or("dump.dmp"));
        b.add_file(&d, &name, u64::MAX);
    }
    for (source, path) in &run.bundle_files {
        let p = PathBuf::from(path);
        let p = if p.is_absolute() { p } else { dir.join(p) };
        let name = format!("mods/{}/{}", sanitize(source), p.file_name().and_then(|n| n.to_str()).unwrap_or("file"));
        b.add_file(&p, &name, MAX_EXTRA_FILE);
    }
    for pattern in &cfg.extra_files {
        for p in expand_pattern(dir, pattern) {
            let name = format!("extra/{}", p.file_name().and_then(|n| n.to_str()).unwrap_or("file"));
            b.add_file(&p, &name, MAX_EXTRA_FILE);
        }
    }
    let header = format!(
        "Panicbox report bundle\r\nreason: {reason}\r\nredaction: {}\r\nMinidumps contain raw process memory and are not redacted.\r\n\r\n",
        if cfg.redact { "user name, computer name and profile path replaced in text files" } else { "off" }
    );
    let manifest = header + &b.manifest.replace('\n', "\r\n");
    b.add_text("manifest.txt", &manifest)?;
    b.zip.finish()?;
    std::fs::rename(&tmp, &final_path)?;
    Ok(final_path)
}

fn sanitize(s: &str) -> String {
    let s: String = s.chars().map(|c| if c.is_alphanumeric() || matches!(c, '-' | '_' | '.') { c } else { '_' }).take(64).collect();
    if s.is_empty() { "unknown".into() } else { s }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn civil_dates() {
        assert_eq!(civil(0), (1970, 1, 1));
        assert_eq!(civil(20_819), (2027, 1, 1));
        assert_eq!(civil(11_016), (2000, 2, 29));
    }

    #[test]
    fn builds_bundle_with_redaction_and_limits() {
        let dir = std::env::temp_dir().join(format!("panicbox-bundle-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let out = panicbox_shared::out_dir(&dir);
        let dumps = out.join(names::DUMPS_DIR);
        std::fs::create_dir_all(&dumps).unwrap();
        let user = std::env::var("USERNAME").unwrap_or_default();
        std::fs::write(dir.join(names::INI), "[Report]\r\n").unwrap();
        std::fs::write(out.join(names::LOG), format!("log by {user}\r\n")).unwrap();
        std::fs::write(dumps.join("a_unhandled.dmp"), vec![1u8; 2 << 20]).unwrap();
        std::fs::write(dumps.join("b_hang.dmp"), vec![2u8; 1 << 19]).unwrap();
        std::fs::write(dir.join("modlog.txt"), "mod says hi").unwrap();
        let dump = |n: &str, tag: &str| {
            format!(r#"{{"t":1,"ev":"dump","tag":"{tag}","ok":true,"path":{}}}"#, serde_json::to_string(&dumps.join(n)).unwrap())
        };
        let jsonl = format!(
            "{{\"t\":0,\"ev\":\"start\",\"exe_name\":\"game.exe\"}}\n{}\n{}\n{{\"t\":2,\"ev\":\"bundle_file\",\"source\":\"My Mod\",\"path\":\"modlog.txt\"}}\n",
            dump("b_hang.dmp", "hang"),
            dump("a_unhandled.dmp", "unhandled")
        );
        std::fs::write(out.join(names::JSONL), &jsonl).unwrap();
        let run = Run::parse(&jsonl);
        let cfg = ReportConfig { max_dump_mb: 1, ..ReportConfig::default() };
        let zip_path = build(&dir, &run, &cfg, "test").unwrap();
        assert_eq!(zip_path.parent(), Some(out.join(names::REPORTS_DIR).as_path()));
        let mut z = zip::ZipArchive::new(File::open(&zip_path).unwrap()).unwrap();
        let names: Vec<String> = z.file_names().filter_map(Result::ok).map(|n| n.into_owned()).collect();
        assert!(names.contains(&"dumps/b_hang.dmp".to_string()), "{names:?}");
        assert!(!names.contains(&"dumps/a_unhandled.dmp".to_string()));
        assert!(names.contains(&"mods/My_Mod/modlog.txt".to_string()));
        assert!(names.contains(&names::INI.to_string()) && names.contains(&names::JSONL.to_string()), "{names:?}");
        let mut log = String::new();
        io::Read::read_to_string(&mut z.by_name(names::LOG).unwrap(), &mut log).unwrap();
        if user.chars().count() >= 3 {
            assert!(!log.contains(&user) && log.contains("<user>"), "{log}");
        }
        let mut manifest = String::new();
        io::Read::read_to_string(&mut z.by_name("manifest.txt").unwrap(), &mut manifest).unwrap();
        assert!(manifest.contains("dump size limit"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
