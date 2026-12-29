# AGENTS.md

Guidance for AI coding agents working in this repository. Humans should start with [README.md](README.md) and
[CONTRIBUTING.md](CONTRIBUTING.md); this file adds what an agent needs to avoid breaking things or rebuilding what
already exists.

## What this is

Rusty's Panic Box (`panicbox` everywhere in code, files and crates) is a passive diagnostics plugin for modded
single-player Windows games. `Panicbox.asi` is loaded into the game by an ASI loader; `panicbox.exe` is an optional
command-line tool. It is game-agnostic: per-game behaviour lives only in game profiles.

| Path | Contents |
|---|---|
| `crates/panicbox` | The plugin (`cdylib` → `Panicbox.asi`), including the out-of-process dump helper that runs under `rundll32.exe` |
| `crates/panicbox-report` | Event parsing, suspect ranking, summary, redaction and report bundles (shared by the plugin's helper and the CLI) |
| `crates/panicbox-cli` | `panicbox.exe`: `summary`, `report`, `analyze`, `live`, `mcp` |
| `crates/panicbox-shared` | INI parsing, file names, the plugin–helper protocol |
| `crates/panicbox-sdk` | MIT-licensed mod SDK: Rust crate and the generated C header `include/panicbox.h` |
| `crates/panicbox-build` | Build-script support: Windows version resources for both binaries |
| `crates/panicbox-harness` | Windowed test process that reproduces crashes, hangs, hooks, SDK calls and so on |
| `xtask` | `cargo xtask dist`, `harness`, `header`, `events-doc` |
| `docs` | Event stream (`events.schema.json` and the generated `events.md`), live queries, SDK guide, game profiles, artwork |
| `.github` | CI, release, packaging script, cargo-about licence notices config, Renovate |

Each source file starts with a module doc comment (`//!`) explaining its design and constraints. Read it before
changing the file.

## Build and check

Windows x64 only for testing; the target `x86_64-pc-windows-gnu` (MinGW-w64) is set in `.cargo/config.toml`. Run what
CI runs, from the workspace root:

```powershell
cargo fmt --all -- --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo test --locked --workspace
cargo xtask header --check       # C header matches the SDK
cargo xtask events-doc --check   # docs/events.md matches docs/events.schema.json
cargo xtask harness              # release build, then the harness in dev, dev-crash and user configurations
```

The harness is the real end-to-end test: it loads the plugin, provokes each scenario, queries it through
`panicbox live` and `panicbox mcp`, analyses its crash dump, and validates every emitted event against the schema. A
change to plugin behaviour is not verified until the harness passes; add a harness scenario and an xtask check when the
behaviour only shows up inside a running process.

## Hard rules in the plugin

- **Never allocate, panic or take a non-reentrant lock** in anything reachable from the vectored exception handler, the
  unhandled-exception filter, loader notifications, `DllMain`, or SDK entry points. The faulting thread may hold the heap
  or loader lock. Use the existing allocation-free building blocks: `text` (formatting), `log` (text log), `jsonl`
  (events), `sync` (locks), `stack` (unwinding).
- **Observe, do not change** game behaviour. The vectored handler always returns `EXCEPTION_CONTINUE_SEARCH`; the
  unhandled-exception filter chains to whatever it replaced; detours call the original first. Anything invasive
  (detours, watchpoints, protection watch) is `dev`-profile only and off until the INI asks for it.
- **Never call `MiniDumpWriteDump` in the game process.** Dumps, summaries and bundles are written by the dump helper
  (`helper.rs`, `dumps.rs`) from a separate process, because in-process dumping deadlocks on the loader lock.
- Loader callbacks only copy into a fixed ring (`events.rs`); formatting happens later on the worker thread.
- Output goes into the `Panicbox\` folder next to the plugin; `Panicbox.ini` sits next to the plugin. No backwards
  compatibility with the project's former name (Blackbox) is kept.

## Do not reinvent

Prefer the official or well-maintained crate for a protocol or format over hand-written code; check `Cargo.lock` first,
as the workspace may already depend on one.

| Need | Use |
|---|---|
| MCP server | `rmcp` (official Rust SDK), in `crates/panicbox-cli/src/mcp.rs` |
| Command-line parsing | `clap` (derive, without colour or suggestions), in `crates/panicbox-cli/src/main.rs` |
| Minidump reading | `minidump`; PDB symbols: `pdb2`; PE parsing in the CLI: `object` |
| Stack unwinding in `panicbox analyze` | `framehop` (x64 PE unwind info, chained entries included); the stack-scan fallback is ours, as `framehop` has none |
| Instruction decoding (detours) | `iced-x86` |
| Zip bundles | `zip`; JSON (outside handlers): `serde_json` |
| Windows API | `windows-sys` |
| Event schema validation (xtask only) | `jsonschema` |
| Third-party licence notices | `cargo-about` with `.github/about.toml` and `.github/about.hbs` |

Inside the plugin's handler paths, crates that allocate are off-limits; use the in-tree allocation-free modules
instead. Two other components are hand-written on purpose:

- The inline detour engine (`crates/panicbox/src/detour.rs`) suspends the game's other threads while it patches code,
  which `retour` does not do.
- The INI reader (`crates/panicbox-shared/src/ini.rs`) skips a malformed line and keeps the rest. `rust-ini` rejects
  the whole file for an inline or indented comment, a line without `=` or an empty key, or merges the next line into a
  key or value (after a stray line, an indented comment or a trailing backslash with LF endings); a single typo would
  then lose every setting, `[General] Enabled=0` included. It also hashes with `RandomState`, which seeds from the
  system RNG, and it runs in `DllMain`.

Every new dependency must have a licence accepted in `.github/about.toml`, or packaging fails.

## Generated and paired files

- `crates/panicbox-sdk/include/panicbox.h`: generated by `cargo xtask header`. Edit the Rust SDK, never the header.
- `docs/events.md`: generated from `docs/events.schema.json` by `cargo xtask events-doc`. A change to an event or its
  fields means editing the schema (types and `description` text), then regenerating. Do not change the event output
  format without updating the schema; readers must keep ignoring unknown fields and events.
- Live-query commands are documented in `docs/live.md`, INI keys in the generated `Panicbox.ini` text (`DEFAULT_INI` in
  `crates/panicbox/src/config.rs`) and the README, game profiles in `docs/games.md` (a test checks every profile is
  documented). Update them with the code.
- Artwork PNGs in `docs/images` are rendered from the SVG sources next to them; see the README's Layout section.

## Conventions

- British English with Oxford spelling (`-ize`, `analyse`, `behaviour`, `licence` as a noun) in comments, docs and
  user-facing text.
- Every Rust source file starts with the AGPL-3.0-only header block used across the workspace; files in
  `crates/panicbox-sdk` use MIT.
- Comment only non-obvious constraints, invariants and workarounds; do not narrate code.
- LF line endings; follow `rustfmt.toml`.
- Pull request titles are Conventional Commits and become the changelog; see CONTRIBUTING.md for the types and the
  PR template.
- Workflows: per-job least-privilege `permissions`, actions pinned by full SHA with a version comment, `persist-credentials:
  false` on checkout, tool versions tracked by Renovate via `# renovate:` comments. CI lints them with actionlint and
  zizmor.
- Single-player games only: do not add anything that hides from or evades anti-cheat or anti-tamper (DRM).
