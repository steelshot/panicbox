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

//! `panicbox mcp`: a Model Context Protocol server on stdio exposing live queries as tools, so an assistant can inspect a
//! running modded game. Built on the official Rust SDK (`rmcp`), which handles the transport, the `initialize` and
//! per-request (`_meta`, `server/discover`) lifecycles and protocol version negotiation.

use crate::live;
use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::{CallToolResult, ContentBlock, Implementation, ServerCapabilities, ServerConfig};
use rmcp::{ServerHandler, ServiceExt, tool, tool_handler, tool_router};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};

const INSTRUCTIONS: &str = "Inspects games running with the Panicbox diagnostics plugin (live queries must be enabled: Profile=dev \
or [Live] Enabled=1). Call list_games first; pass pid when more than one game is running. Exception sites, threads and \
modules use module+0xoffset addresses.";

#[derive(Deserialize, JsonSchema)]
struct Target {
    /// Game process id (optional when exactly one game is running)
    pid: Option<u32>,
}

#[derive(Deserialize, JsonSchema)]
struct LogTail {
    /// Game process id (optional when exactly one game is running)
    pid: Option<u32>,
    /// Number of lines (default 50, max 2000)
    lines: Option<u64>,
}

#[derive(Deserialize, JsonSchema)]
struct Mark {
    /// Game process id (optional when exactly one game is running)
    pid: Option<u32>,
    /// Marker text
    text: Option<String>,
}

fn query(pid: Option<u32>, line: &str) -> Result<Value, String> {
    let v = live::query(pid, line)?;
    if v["ev"] == "error" {
        return Err(v["message"].as_str().unwrap_or("error").to_string());
    }
    Ok(v)
}

/// Runs a pipe query off the runtime thread: `dump` and `report` block until the game has written its files. Calls are
/// serialized because the plugin serves one pipe client at a time, and a slow `report` would otherwise make concurrent
/// calls give up waiting for the pipe.
async fn run(f: impl FnOnce() -> Result<Value, String> + Send + 'static) -> CallToolResult {
    static PIPE: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let call = move || {
        let _guard = PIPE.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        f()
    };
    match tokio::task::spawn_blocking(call).await.unwrap_or_else(|e| Err(e.to_string())) {
        Ok(v) => CallToolResult::structured(v),
        Err(e) => CallToolResult::error(vec![ContentBlock::text(e)]),
    }
}

async fn command(pid: Option<u32>, line: String) -> CallToolResult {
    run(move || query(pid, &line)).await
}

#[derive(Clone)]
struct Panicbox;

#[tool_router]
impl Panicbox {
    #[tool(description = "Running games with Panicbox live queries enabled: pid, exe and profile.")]
    async fn list_games(&self) -> CallToolResult {
        run(|| {
            let games: Vec<Value> = live::list_pids()
                .into_iter()
                .map(|p| match live::query(Some(p), "status") {
                    Ok(s) => json!({ "pid": p, "exe": s["exe"], "profile": s["profile"], "game_profile": s["game_profile"] }),
                    Err(e) => json!({ "pid": p, "error": e }),
                })
                .collect();
            Ok(json!({ "games": games }))
        })
        .await
    }

    #[tool(description = "Panicbox version, exe, profile, exception totals and whether the game crashed.")]
    async fn status(&self, Parameters(a): Parameters<Target>) -> CallToolResult {
        command(a.pid, "status".into()).await
    }

    #[tool(description = "Exception sites seen so far, most frequent first: code, count, site, module.")]
    async fn exceptions(&self, Parameters(a): Parameters<Target>) -> CallToolResult {
        command(a.pid, "exceptions".into()).await
    }

    #[tool(description = "Loaded modules with base, size, path and whether they are system DLLs.")]
    async fn modules(&self, Parameters(a): Parameters<Target>) -> CallToolResult {
        command(a.pid, "modules".into()).await
    }

    #[tool(description = "Threads with start address and name.")]
    async fn threads(&self, Parameters(a): Parameters<Target>) -> CallToolResult {
        command(a.pid, "threads".into()).await
    }

    #[tool(description = "Last lines of the plugin's text log (Panicbox\\panicbox.log).")]
    async fn log_tail(&self, Parameters(a): Parameters<LogTail>) -> CallToolResult {
        command(a.pid, format!("log {}", a.lines.unwrap_or(50))).await
    }

    #[tool(description = "Writes a marker into the log and requests a thread report, to line up events with something seen in game.")]
    async fn mark(&self, Parameters(a): Parameters<Mark>) -> CallToolResult {
        command(a.pid, format!("mark {}", a.text.unwrap_or_default())).await
    }

    #[tool(description = "Writes a minidump of the game now (it keeps running).")]
    async fn dump(&self, Parameters(a): Parameters<Target>) -> CallToolResult {
        command(a.pid, "dump".into()).await
    }

    #[tool(description = "Builds a summary and a shareable report bundle (zip) of the run so far and returns its path.")]
    async fn report(&self, Parameters(a): Parameters<Target>) -> CallToolResult {
        command(a.pid, "report".into()).await
    }

    #[tool(description = "The Panicbox.ini in use.")]
    async fn config(&self, Parameters(a): Parameters<Target>) -> CallToolResult {
        command(a.pid, "config".into()).await
    }
}

#[tool_handler]
impl ServerHandler for Panicbox {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new("panicbox", env!("CARGO_PKG_VERSION")))
            .with_instructions(INSTRUCTIONS)
    }
}

pub fn serve() -> Result<(), String> {
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().map_err(|e| e.to_string())?;
    rt.block_on(async {
        let service = Panicbox.serve(rmcp::transport::stdio()).await.map_err(|e| e.to_string())?;
        service.waiting().await.map_err(|e| e.to_string())?;
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    /// Exchanges newline-delimited messages with the server; returns the responses in order.
    fn exchange(requests: &[Value]) -> Vec<Value> {
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        rt.block_on(async {
            let (client, server) = tokio::io::duplex(1 << 16);
            tokio::spawn(async move { Panicbox.serve(server).await.unwrap().waiting().await });
            let (rd, mut wr) = tokio::io::split(client);
            let mut lines = BufReader::new(rd).lines();
            let mut out = Vec::new();
            for r in requests {
                wr.write_all(format!("{r}\n").as_bytes()).await.unwrap();
                if r.get("id").is_some() {
                    out.push(serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap());
                }
            }
            out
        })
    }

    #[test]
    fn serves_both_eras() {
        let legacy = exchange(&[
            json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize",
                "params": { "protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": { "name": "t", "version": "0" } } }),
            json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }),
            json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list" }),
        ]);
        assert_eq!(legacy[0]["result"]["protocolVersion"], "2025-06-18");
        assert_eq!(legacy[0]["result"]["serverInfo"]["name"], "panicbox");
        assert_eq!(legacy[0]["result"]["instructions"], INSTRUCTIONS);
        let tools = legacy[1]["result"]["tools"].as_array().unwrap();
        let names: Vec<&str> = tools.iter().filter_map(|t| t["name"].as_str()).collect();
        assert_eq!(names.len(), 10, "{names:?}");
        let log = tools.iter().find(|t| t["name"] == "log_tail").unwrap();
        assert!(log["inputSchema"]["properties"]["lines"].is_object() && log["inputSchema"]["properties"]["pid"].is_object());

        let meta = json!({ "io.modelcontextprotocol/protocolVersion": "2026-07-28",
            "io.modelcontextprotocol/clientInfo": { "name": "t", "version": "0" }, "io.modelcontextprotocol/clientCapabilities": {} });
        let modern = exchange(&[json!({ "jsonrpc": "2.0", "id": 1, "method": "server/discover", "params": { "_meta": meta } })]);
        assert!(modern[0]["result"]["supportedVersions"].as_array().unwrap().iter().any(|v| v == "2026-07-28"), "{modern:?}");
    }
}
