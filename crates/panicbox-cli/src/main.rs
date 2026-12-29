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

//! `panicbox`: command-line tools for the Panicbox diagnostics plugin.

mod analyze;
mod live;
mod mcp;

use clap::{Parser, Subcommand};
use panicbox_shared::names;
use std::io::{BufRead, Write};
use std::path::PathBuf;
use std::process::ExitCode;

/// Tools for Rusty's Panic Box, the diagnostics plugin.
#[derive(Parser)]
#[command(
    name = "panicbox",
    bin_name = "panicbox",
    version,
    arg_required_else_help = true,
    after_help = "DIR is the folder that contains Panicbox.asi, or its Panicbox output folder (default: the current folder).\n\
                  Live queries need Profile=dev or [Live] Enabled=1 in Panicbox.ini."
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Write and print Panicbox\summary.txt from Panicbox\events.jsonl
    Summary {
        /// The plugin's folder or its Panicbox output folder [default: the current folder]
        dir: Option<PathBuf>,
    },
    /// Write the summary and a report bundle (zip) for sharing
    Report {
        /// The plugin's folder or its Panicbox output folder [default: the current folder]
        dir: Option<PathBuf>,
    },
    /// Exception, stack and modules of a minidump, named from exports and matching PDBs
    Analyze {
        /// The minidump file
        dump: PathBuf,
        /// More folders to look for module files and PDBs in
        #[arg(long = "symbols", value_name = "DIR")]
        symbol_dirs: Vec<PathBuf>,
        /// List every thread, not only the one that crashed
        #[arg(long = "all")]
        all_threads: bool,
    },
    /// Query a running game; `live list` lists the running games with live queries enabled
    Live {
        /// The game's process id; needed when several games are running
        #[arg(long, value_name = "N")]
        pid: Option<u32>,
        /// status, exceptions, modules, threads, log [N], mark [TEXT], dump, report or config (see docs/live.md);
        /// without one, read commands from standard input
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        command: Vec<String>,
    },
    /// Model Context Protocol server on stdio, exposing the live queries as tools
    Mcp,
}

/// The plugin's folder; also accepts its output folder.
fn dir_arg(dir: Option<PathBuf>) -> PathBuf {
    let dir = dir.unwrap_or_else(|| std::env::current_dir().unwrap_or_default());
    let is_out = dir.file_name().is_some_and(|n| n.eq_ignore_ascii_case(names::OUT_DIR)) && dir.join(names::JSONL).is_file();
    match dir.parent() {
        Some(parent) if is_out => parent.to_path_buf(),
        _ => dir,
    }
}

fn run(cmd: Command) -> Result<(), String> {
    match cmd {
        Command::Summary { dir } => {
            let dir = dir_arg(dir);
            let cfg = panicbox_report::ReportConfig::load(&dir);
            let run = panicbox_report::load_run(&dir)
                .map_err(|e| format!("{}: {e}", panicbox_shared::out_dir(&dir).join(names::JSONL).display()))?;
            let path = panicbox_report::write_summary(&dir, &run, &cfg).map_err(|e| e.to_string())?;
            print!("{}", std::fs::read_to_string(&path).unwrap_or_default().replace("\r\n", "\n"));
            eprintln!("\nwritten to {}", path.display());
            Ok(())
        }
        Command::Report { dir } => {
            let dir = dir_arg(dir);
            let out = panicbox_report::on_request(&dir, "panicbox report (command line)").map_err(|e| e.to_string())?;
            if let Some(s) = out.summary {
                println!("summary: {}", s.display());
            }
            if let Some(b) = out.bundle {
                println!("bundle:  {}", b.display());
            }
            Ok(())
        }
        Command::Analyze { dump, symbol_dirs, all_threads } => {
            print!("{}", analyze::analyze(&analyze::Options { dump, symbol_dirs, all_threads })?);
            Ok(())
        }
        Command::Live { pid, command } => live_cmd(pid, &command),
        Command::Mcp => mcp::serve(),
    }
}

fn live_cmd(pid: Option<u32>, cmd: &[String]) -> Result<(), String> {
    // `--pid N list` sends `list` to that game instead.
    if pid.is_none() && cmd.first().is_some_and(|a| a == "list") {
        for pid in live::list_pids() {
            match live::query(Some(pid), "status") {
                Ok(s) => println!("{pid}\t{}\t{}", s["exe"].as_str().unwrap_or("?"), s["profile"].as_str().unwrap_or("?")),
                Err(e) => println!("{pid}\t({e})"),
            }
        }
        return Ok(());
    }
    let mut conn = live::Conn::open(live::pick(pid)?)?;
    if !cmd.is_empty() {
        let v = conn.query(&cmd.join(" "))?;
        println!("{}", serde_json::to_string_pretty(&v).unwrap_or_default());
        return if v["ev"] == "error" { Err(v["message"].as_str().unwrap_or("error").into()) } else { Ok(()) };
    }
    eprintln!("connected to pid {}; type help, or quit to leave", conn.pid);
    let stdin = std::io::stdin();
    loop {
        eprint!("> ");
        let _ = std::io::stderr().flush();
        let mut line = String::new();
        if stdin.lock().read_line(&mut line).map_err(|e| e.to_string())? == 0 || line.trim() == "quit" {
            return Ok(());
        }
        if line.trim().is_empty() {
            continue;
        }
        let value = conn.query(line.trim())?;
        println!("{}", serde_json::to_string_pretty(&value).unwrap_or_default());
    }
}

fn main() -> ExitCode {
    let cli = match Cli::try_parse() {
        Ok(cli) => cli,
        Err(e) => {
            let _ = e.print();
            // Help and version go to stdout and succeed; usage errors fail with 1 like every other error.
            return if e.use_stderr() { ExitCode::FAILURE } else { ExitCode::SUCCESS };
        }
    };
    match run(cli.command) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{e}");
            ExitCode::FAILURE
        }
    }
}
