![Rusty's Panic Box: crash diagnostics. Why did it crash?](docs/images/banner.png)

# Rusty's Panic Box

Rusty's Panic Box (Panicbox for short) is a drop-in diagnostics plugin (`.asi`) for modded single-player Windows games. It loads into the game through an ASI
loader and records what the game and its mods do: exceptions, crashes, hangs, loaded modules, threads and windows and,
for developers, code patches, memory-protection changes, sensitive API calls and hardware watchpoints. When something
breaks, it writes a short summary that names the likely culprit and a zip bundle to send to the mod author.

Panicbox attaches to any process that loads it and is not tied to any game. Some games have a
[built-in profile](docs/games.md) that adds game-specific defaults, such as exceptions the game raises routinely.

> [!WARNING]
> **Single-player games only. Use at your own risk.**
> Panicbox reads the game's memory, suspends its threads and, in the `dev` profile, can patch system functions and set
> debug registers. Anti-cheat and anti-tamper systems may treat that as cheating, or as tampering with the game or its
> DRM. Using it with online or multiplayer games, or any game protected by anti-cheat, is your choice and is
> unsupported: **you will likely be banned**, and nobody involved in this project will help, compensate or take
> responsibility. Panicbox makes no attempt to hide from or evade anti-cheat or anti-tamper. It is provided without
> warranty of any kind; see [LICENSE](LICENSE).

## Who it is for

- **Players**: install it when a mod author asks, play until the problem happens, and send the report bundle from
  `Panicbox\reports\`.
- **Mod authors**: switch to `Profile=dev` for hook auditing, watched calls, watchpoints, live queries and dump
  analysis while developing or chasing a bug.
- **Mods**: optionally report their hooks, state and log files through the [SDK](docs/sdk.md), so reports name them.

## How it works

The plugin runs inside the game. Minidumps, the summary and report bundles are written by a helper process, which the
plugin starts once by running itself under the system's `rundll32.exe`: writing a dump from inside the game can
deadlock, and the helper outlives the game, so it can still summarize a run that ended in a crash.

```mermaid
flowchart LR
    subgraph game["Game process"]
        loader["ASI loader"] --> plugin["Panicbox.asi"]
        mods["Mods"] -. "SDK (optional)" .-> plugin
    end
    plugin -- "starts once;<br/>dump requests" --> helper["Dump helper<br/>(rundll32.exe)"]
    plugin -- "log, events, stats" --> folder[("Panicbox folder")]
    helper -- "dumps, summary,<br/>report bundles" --> folder
    cli["panicbox.exe"] -- "live queries<br/>(local named pipe)" --> plugin
    assistant["AI assistant"] -- "MCP" --> cli
    cli -- "summary, report,<br/>analyze" --> folder
```

When the game crashes:

```mermaid
sequenceDiagram
    participant Game
    participant Plugin as Panicbox.asi
    participant Helper as Dump helper
    Game->>Plugin: Unhandled exception
    Plugin->>Plugin: Log the crash, registers and stacks
    Plugin->>Helper: Request a minidump
    Helper->>Game: Write the dump from outside the process
    Plugin->>Game: Chain to the filter it replaced
    Game-->>Helper: Process exits
    Helper->>Helper: Write summary.txt and a report bundle
```

## What it records

✓ is on by default, *opt-in* is off until enabled in `Panicbox.ini`, and ✗ is not available in that profile.

| Area | `user` | `dev` | What is recorded |
|---|:-:|:-:|---|
| Exceptions | ✓ | ✓ | A vectored handler (always `CONTINUE_SEARCH`) counts every exception by code and site, details the first occurrence of each site with registers and stacks, and summarizes counts periodically. C++ exceptions are attributed to the throwing module. `dev` details more sites (300 rather than 100). |
| Crashes | ✓ | ✓ | An unhandled-exception filter that chains to whatever it replaced writes a final report and a minidump. |
| Dumps | ✓ | ✓ | Written out of process by the dump helper, because in-process `MiniDumpWriteDump` can deadlock on the loader lock. The helper is built into `Panicbox.asi` and runs under the system's `rundll32.exe`. Crash and hang dumps by default; `dev` also dumps the first two first-chance access violations, illegal instructions or heap corruptions (`[Dumps] MaxFirstChanceDumps`). |
| Hangs | ✓ | ✓ | A heartbeat to the game's main window; a stall logs samples of the window thread and, after a longer stall, writes a dump. |
| Modules | ✓ | ✓ | Every load and unload with version, size and the call chain that loaded it. |
| Windows | ✓ | ✓ | New top-level windows, and main-window subclassing with the module responsible. |
| Threads | ✓ | ✓ | CPU per thread grouped by start module. |
| Thread sampling | opt-in | ✓ | Briefly suspends the busiest threads to sample their stacks (`[Threads] SampleBusyThreads`). |
| Stats | ✓ | ✓ | `stats.csv`: CPU, memory, handles, threads, heartbeat latency, exception rate and hang state. |
| Summary and bundle | ✓ | ✓ | After the game exits, the helper writes `summary.txt` (outcome, crash, likely culprits, hangs, top exception sites, patches, mods). After a crash or hang, or on Ctrl + marker key, it also writes a zip bundle. |
| Code integrity | opt-in | ✓ | `[CodeScan]`: diffs the game exe's code against a load-time snapshot, and system/graphics DLLs against their on-disk images; resolves each patch's jump chain to its owning module. Watches the exe's import table. |
| Protection watch | ✗ | opt-in | `[Protect] WatchModules`: every protection change on the named modules, with the caller. |
| Watched calls | ✗ | opt-in | `[Detours]`: who creates executable memory, replaces window procedures, or installs exception filters and vectored handlers. |
| Watchpoints | ✗ | opt-in | `[Watch] Addresses`: up to four hardware watchpoints (`module+0xoffset`), logging the instruction and stack that wrote, read or executed the address. |
| Live queries | opt-in | ✓ | `[Live] Enabled`: a local named pipe for `panicbox live` and the MCP server. |
| Marker | ✓ | ✓ | A hotkey (Scroll Lock by default) writes a marker and thread samples, tying the log to "it stuttered just now". |

Panicbox observes; it does not change game behaviour. The `dev`-only features above are the exception: they patch the
start of system functions (calling the original first) or use the CPU's debug registers, which conflicts with debuggers
and with mods that hook through hardware breakpoints.

## Installing

1. Copy `Panicbox.asi` into the folder your ASI loader loads plugins from. Rename it `!Panicbox.asi` if your loader
   loads alphabetically, so that it starts before the mods it watches.
2. Start the game. `Panicbox.ini` is created next to the plugin with commented defaults, and everything Panicbox
   writes goes into a `Panicbox\` folder beside it.

The plugin is the only file the game needs, so mod managers that deploy only `.asi` files install everything.
`panicbox.exe`, the command-line tool, is optional, ships in its own `Panicbox-CLI` ZIP and can live anywhere.
[GitHub releases](https://github.com/steelshot/panicbox/releases) link VirusTotal scans of both ZIPs when the scan
succeeds.

To uninstall, delete `Panicbox.asi` (or `!Panicbox.asi`), `Panicbox.ini` and the `Panicbox\` folder, and
`panicbox.exe` if you installed it. Panicbox changes nothing else on the system.

## Output

In the `Panicbox\` folder next to the plugin:

| File | Contents |
|---|---|
| `summary.txt` | Readable summary of the last run, written after the game exits |
| `reports\*.zip` | Report bundles: summary, log, events, stats, settings, dumps (size-capped) and files mods asked for |
| `panicbox.log` | Detailed text log (previous run: `panicbox.prev.log`) |
| `events.jsonl` | Machine-readable events, documented in [docs/events.md](docs/events.md) (previous run: `events.prev.jsonl`) |
| `stats.csv` | Periodic process statistics (previous run: `stats.prev.csv`) |
| `dumps\` | Minidumps |

Usernames, the profile folder and the computer name are redacted from summaries and bundles by default
(`[Report] Redact`).

## Configuration

Every key in `Panicbox.ini` is optional. The generated file documents each one. The main ones are:

- `[General] Enabled=0` disables the plugin without removing it.
- `[General] Profile=user|dev` selects the feature set; individual keys override it.
- `[General] Processes` / `ExcludeProcesses` restrict which processes it attaches to. Crash handlers such as
  `crashpad_handler.exe` are excluded by default.
- `[General] GameProfile=auto|none|<name>` controls the [built-in game profiles](docs/games.md), which supply
  known-benign exceptions, dumper locations and similar per-game defaults.
- `[Report]`: `Summary`, `AutoBundle`, `BundleHotkey`, `Redact`, `MaxDumpMB` and `ExtraFiles` (more files to bundle).
- `[Detours]` (`ExecAlloc`, `WndProc`, `Uef`, `Veh`), `[Watch] Addresses` and `[Protect] WatchModules` are `dev`-only
  and off by default. They are ignored, with a note in the log, in the `user` profile.
- `[Live] Enabled` serves live queries; on by default in `dev`.

## Command-line tool

```sh
panicbox summary [DIR]                 # rebuild summary.txt from events.jsonl (DIR: plugin or Panicbox folder)
panicbox report [DIR]                  # summary plus a report bundle, for a run that ended without one
panicbox analyze DUMP [--symbols DIR]  # exception, unwound stack and modules of a minidump; --all for every thread
panicbox live list | status | ...      # query a running game (see docs/live.md)
panicbox mcp                           # MCP server exposing live queries to assistants
```

`analyze` reads module code and unwind data from the files on disk, so it works best on the machine that wrote the
dump. It names frames from export tables and, for modules built with MSVC, from a matching PDB found next to the module
or in a `--symbols` directory.

## For mod authors

- [docs/sdk.md](docs/sdk.md): report hooks, breadcrumbs, context and files from your mod (C header and Rust crate, MIT).
- [docs/events.md](docs/events.md): the event stream schema, and its [JSON Schema](docs/events.schema.json).
- [docs/live.md](docs/live.md): the live-query pipe and the MCP server.
- [docs/games.md](docs/games.md): the built-in game profiles and how to add one.

## Building

Rust (stable, edition 2024) with the `x86_64-pc-windows-gnu` target and a MinGW-w64 toolchain (for example WinLibs).
The target is set in `.cargo/config.toml`, so it also cross-builds from Linux with MinGW installed.

```sh
cargo xtask dist             # release build, staged in target/dist/
cargo xtask harness          # dist, then runs the test harness in several configurations and checks the output
cargo xtask header [--check] # regenerate (or check) the SDK's C header
cargo test --locked --workspace
```

The harness is a small windowed process that loads the plugin and reproduces the cases it should catch: a call through a
null pointer, C++ exceptions, a busy thread, thread churn, inline hooks, SDK calls, executable allocations, a watched
write, a hang, window subclassing and, optionally, a crash. The checks also query it through `panicbox live` and
`panicbox mcp`, and analyse its crash dump. Its window never takes focus.

See [CONTRIBUTING.md](CONTRIBUTING.md) for all CI checks, pull request conventions, and release setup.

## Layout

| Path | Contents |
|---|---|
| `crates/panicbox` | The plugin (`cdylib`, staged as `Panicbox.asi`), including the dump helper that writes minidumps, summaries and bundles |
| `crates/panicbox-report` | Event parsing, suspect ranking, summary, redaction and bundles |
| `crates/panicbox-cli` | `panicbox.exe`: summary, report, analyze, live and mcp |
| `crates/panicbox-build` | Build-script support: Windows version information for the binaries |
| `crates/panicbox-sdk` | MIT-licensed mod SDK: Rust crate and generated C header |
| `crates/panicbox-shared` | INI parsing, file names and the plugin–helper protocol |
| `crates/panicbox-harness` | Test process |
| `xtask` | Build, staging, header generation and harness checks |
| `docs` | Event schema, live queries, SDK guide, game profiles, and the artwork in `docs/images` |

The artwork in `docs/images` has SVG sources: `banner.svg` (2000×400, README), `banner-nexus.svg` (1300×372, Nexus Mods
header), `icon.svg` (640×640) and `recorder.svg` (the flight recorder alone on a transparent background). The recorder is a
`<symbol>` copied verbatim between the `recorder:begin` and `recorder:end` markers in each file; keep the copies identical.
Text uses Impact and Bahnschrift, so render on Windows, for example with headless Edge:

```powershell
& "${env:ProgramFiles(x86)}\Microsoft\Edge\Application\msedge.exe" --headless --disable-gpu --hide-scrollbars `
  --default-background-color=00000000 --window-size=1300,372 --screenshot="$PWD\docs\images\banner-nexus.png" `
  "file:///$($PWD.Path.Replace('\', '/'))/docs/images/banner-nexus.svg"
```

## Known limitations

- x64 Windows only. Running under Wine/Proton is untested; the log notes the Wine version when there is one.
- Raw syscalls bypass the protection watch and the watched calls.
- Watchpoints are applied to threads that exist or start normally; threads created with the "skip thread attach" flag
  only get them on the next change.
- The suspect ranking is a heuristic. Treat it as a starting point, not a verdict.

## Privacy policy

This program will not transfer any information to other networked systems unless specifically requested by the user
or the person installing or operating it.

- Logs, summaries, dumps and report bundles stay on disk until you share them. Summaries and bundles redact usernames,
  the profile folder and the computer name by default.
- Live queries use a local named pipe that rejects remote clients.
- If you connect `panicbox mcp` to an AI assistant, whatever the assistant queries is sent to that assistant's
  provider under its own privacy policy.

## Licence

Rusty's Panic Box is licensed under the [GNU Affero General Public License v3.0 only](LICENSE). The SDK in `crates/panicbox-sdk`
is licensed under the [MIT licence](crates/panicbox-sdk/LICENSE), so closed-source mods can use it; open-sourcing your
mod is still encouraged. Each release ZIP includes `THIRD-PARTY-LICENSES.txt`, the licences and copyright notices of the
open-source crates compiled into that binary.
