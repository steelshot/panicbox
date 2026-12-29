# Game profiles

Panicbox works with any game that loads it. A built-in game profile only adds per-game defaults, such as exceptions
the game raises routinely, that would otherwise need `Panicbox.ini` changes. Every value a profile supplies can still
be overridden or extended in `Panicbox.ini`.

## Supported games

| Game | Executables | What the profile adds |
|---|---|---|
| Crimson Desert | `CrimsonDesert.exe` | Quiets the single-step exceptions (`0x80000004`) the game raises in `CrimsonDesert.exe` as an anti-debugging measure. |

## Selecting a profile

`[General] GameProfile` in `Panicbox.ini`:

- `auto` (the default): use the profile whose executable name matches the game's, ignoring case.
- `none`: use no profile.
- A profile name from the table, such as `Crimson Desert`: use that profile regardless of the executable name, for
  example when the game's executable has been renamed.

The profile in use is written to `Panicbox\panicbox.log`, the `start` event ([events](events.md)) and the live `status` query
([live queries](live.md)).

## Where the code is

All profile code is in the `panicbox` crate:

| What | Where |
|---|---|
| The profiles: `GAME_PROFILES` and `GameProfile` | [`crates/panicbox/src/config.rs`](../crates/panicbox/src/config.rs) |
| Selection: `game_profile_for` (`auto`) and the `GameProfile` key in `Config::from_ini` | [`crates/panicbox/src/config.rs`](../crates/panicbox/src/config.rs) |
| Merging profile values into the settings: `Config::defaults`, then `Config::from_ini` for `Panicbox.ini` overrides | [`crates/panicbox/src/config.rs`](../crates/panicbox/src/config.rs) |
| Using `main_window_class`: main-window selection | [`crates/panicbox/src/window.rs`](../crates/panicbox/src/window.rs) |
| Reporting the profile in use: the text log and the `start` event | [`crates/panicbox/src/worker.rs`](../crates/panicbox/src/worker.rs) |
| Reporting the profile in use: the live `status` query | [`crates/panicbox/src/live.rs`](../crates/panicbox/src/live.rs) |
| Tests: profile selection, and that this page lists every profile | `config.rs` tests `game_profile_selection_and_quiet_exceptions` and `every_game_profile_is_documented` |

## Profile fields

Each `GameProfile` has:

| Field | Effect | `Panicbox.ini` equivalent |
|---|---|---|
| `name` | Shown in logs and reports; accepted by `GameProfile`. | — |
| `exe_names` | Executables matched by `GameProfile=auto`, ignoring case. | — |
| `quiet_exceptions` | `(module, code)` pairs that are counted but never detailed or dumped. | `[Exceptions] Quiet` (adds to the profile's) |
| `main_window_class` | Window class preferred as the game's main window, which hang detection and subclassing checks watch. Without it, the largest visible top-level window is used. | `[General] MainWindowClass` |
| `extra_disk_modules` | Modules added to the `dev` code-integrity comparison against their on-disk images. | `[CodeScan] DiskModules` (replaces the list) |

## Adding a game

1. Confirm the setting is needed for the game generally, not for one player's setup or mod list. Per-player settings
   belong in `Panicbox.ini`.
2. Add a `GameProfile` to `GAME_PROFILES`, with a comment explaining each non-obvious value, such as why an exception
   is benign.
3. Add the game to the table above. A test fails if a profile's name or executables are missing from this page.
4. Open a `feat(config): add <game> profile` pull request, and describe how you checked the profile against the game.
