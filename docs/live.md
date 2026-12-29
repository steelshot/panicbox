# Live queries and MCP

With `Profile=dev`, or `[Live] Enabled=1` in any profile, Panicbox serves a named pipe while the game runs:

```
\\.\pipe\panicbox-<pid>
```

The pipe is local only (remote clients are rejected) and takes one client at a time; others wait. The default named-pipe
security applies: processes of the same user, and administrators, can connect.

## Protocol

Send one command per line (UTF-8, `\n`-terminated). Each command gets exactly one line back: a JSON object with the
common `t`, `tid` and `ev` fields of the [event stream](events.md), where `ev` is the command name, or `error` with
`command` and `message`. `quit` closes the connection.

| Command | Response fields |
|---|---|
| `help` | `commands` |
| `status` | `version`, `pid`, `exe`, `dir`, `profile`, `game_profile`, `exceptions`, `exception_sites`, `crashed`, `report_pending` |
| `exceptions` | `sites`: `[{code, name, count, site, module, system, desc}]`, most frequent first; `truncated` |
| `modules` | `modules`: `[{name, base, size, system, path}]` |
| `threads` | `threads`: `[{tid, start, name}]` |
| `log [N]` | `lines`: the last `N` lines of `Panicbox\panicbox.log` (default 50, at most 2000) |
| `mark [TEXT]` | `ok`. Writes a marker to the log and event stream and requests a thread report. |
| `dump` | `requested`. Writes a minidump now; the game keeps running. Returns when the dump is written. |
| `report` | `accepted`, `done`, `path`. Builds a summary and a report bundle of the run so far; returns when it is written. |
| `config` | `ini`: the contents of `Panicbox.ini` |

Responses are capped at 1 MiB; long lists stop early.

## `panicbox live`

```sh
panicbox live list                       # running games with the pipe open: pid, exe, profile
panicbox live status                     # one command against the only running game
panicbox live --pid 1234 log 200         # choose a game when several are running
panicbox live                            # interactive: read commands from standard input
```

## `panicbox mcp`

`panicbox mcp` is a [Model Context Protocol](https://modelcontextprotocol.io) server on standard input and output
(newline-delimited JSON-RPC 2.0). It lets an assistant in an editor or chat client inspect a running modded game.

Tools: `list_games`, `status`, `exceptions`, `modules`, `threads`, `log_tail` (`lines`), `mark` (`text`), `dump`,
`report` and `config`. All but `list_games` take an optional `pid`, needed only when more than one game is running.
Results come back as text and as `structuredContent`.

The server is built on [`rmcp`](https://github.com/modelcontextprotocol/rust-sdk), the official Rust SDK, which
handles the protocol itself. Both protocol eras are supported: clients that open with `initialize` (revisions 2024-11-05
to 2025-11-25) and clients that send the protocol version in each request's `_meta` and may call `server/discover`
(2026-07-28).

Example client configuration (the exact format depends on the client):

```json
{
  "mcpServers": {
    "panicbox": { "command": "C:\\Games\\MyGame\\panicbox.exe", "args": ["mcp"] }
  }
}
```

`dump` and `report` write files into the `Panicbox\` folder; everything else only reads.
