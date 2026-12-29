<!-- Generated from events.schema.json by `cargo xtask events-doc`; do not edit by hand. -->

# Event stream (`events.jsonl`)

> This page is generated from [`events.schema.json`](events.schema.json), a JSON Schema (draft 2020-12) for one line of the file: edit the schema, not this page, and run `cargo xtask events-doc`. `cargo xtask harness` validates every event the harness produces against the schema.

Panicbox writes one JSON object per line to `Panicbox\events.jsonl` next to the plugin; the previous run is kept as `events.prev.jsonl`. The summary, suspect ranking and report bundle are built from this file, and other tools can read it the same way. This schema describes one line; the event is selected by `ev`.

## Conventions

- Every event has `t` (seconds since the plugin loaded, three decimals), `tid` (the thread that wrote it) and `ev` (the event name). The fields below come after those.
- Addresses are strings: `module+0xOFFSET`, `anon@BASE+0xOFFSET` for private memory (hook trampolines, generated code), or `0x...` when nothing is mapped there. Raw 64-bit values are upper-case hex strings (`"0x7FF6..."`) so they survive readers that parse numbers as doubles.
- Stacks (`stack`, `scan`, `caller`, `chain`, `loader`) are arrays of address strings, innermost first. `caller` starts at the first frame outside Panicbox; in the SDK events (`hook`, `breadcrumb`, `bundle_file`) it is instead the name of the module that called the SDK.
- Durations and percentages are numbers with three decimals, or `null` if the value was not finite.
- Optional fields are omitted when they do not apply.
- Readers should ignore unknown fields and events; new ones may be added in any release. The schema therefore allows additional properties everywhere, and a line with an unknown `ev` only has to have the common fields. A line that would not fit the plugin's fixed buffer is replaced by `{"t":…,"ev":"truncated"}`, which has no `tid`, rather than written incomplete. `process_end` has no `tid` either: the dump helper writes it after the game has exited.
- `system` is true for modules under the Windows directory.

## Events

Field types:

- address: Code or data address: `module+0xOFFSET`, `anon@BASE+0xOFFSET` for private memory, or `0x...` when nothing is mapped there (`0x0` for null).
- hex string: Raw 64-bit value as an upper-case hex string, so it survives readers that parse numbers as doubles.
- stack: Address strings, innermost frame first.
- number or `null`: Number with three decimals; `null` if the value was not finite.

### Run

#### `start`

First event of a run.

| Field | Type | Required | Description |
|---|---|---|---|
| `version` | string | yes |  |
| `local_time` | string | yes |  |
| `pid` | integer | yes |  |
| `exe` | string | yes |  |
| `exe_name` | string | yes |  |
| `exe_version` | string | yes |  |
| `os` | string | yes |  |
| `wine` | string | yes | Empty outside Wine/Proton. |
| `profile` | `dev`, `user` | yes |  |
| `game_profile` | string | yes | Empty when no built-in game profile applies. |

#### `exit`

Plugin detach. Missing if the process was killed, or if the game ended its own process without the usual shutdown (see `process_end`).

| Field | Type | Required | Description |
|---|---|---|---|
| `reason` | `process_exit`, `unload` | yes | `process_exit` when the process is exiting, `unload` when the plugin was unloaded (`FreeLibrary`). |
| `exceptions` | integer | yes | Exceptions seen in total. |
| `sites` | integer | yes | Distinct exception sites. |
| `hangs` | integer | yes | Hangs detected. |
| `longest_hang_ms` | number or `null` | yes |  |
| `crashed` | boolean | yes | An unhandled exception was reported. |

#### `process_end`

The game's exit code, appended by the dump helper after the process has ended; always the last line. Has no `tid`. Missing if the dump helper was not running (`[Dumps] CrashDumps=0` with both `[Report] Summary=0` and `[Report] AutoBundle=0`) or was itself killed.

| Field | Type | Required | Description |
|---|---|---|---|
| `exit_code` | hex string | yes | Process exit code, eight hex digits: `0x00000000` for a normal exit, an NTSTATUS such as `0xC0000409` when the process was ended by a failure. |
| `name` | string | yes | Readable status name; empty when unknown. |

#### `truncated`

Replaces an event that would not fit the plugin's fixed buffer, rather than writing it incomplete. Has only `t` and `ev`, no `tid`.

No other fields.

### Modules and windows

#### `module`

Modules present at start, then each load and unload. `unload` has only `action`, `path`, `name` and `base`.

| Field | Type | Required | Description |
|---|---|---|---|
| `action` | `initial`, `load`, `unload` | yes | `initial` for the modules present at start. |
| `path` | string | yes |  |
| `name` | string | yes |  |
| `base` | hex string | yes |  |
| `size` | integer | no | Not on `unload`. |
| `version` | string | no | Not on `unload`. |
| `system` | boolean | no | Not on `unload`. |
| `loader` | stack | no | The stack that loaded the module; on `load` only, when a caller outside system DLLs was found. |

#### `window`

A new visible top-level window, or the one chosen as the main window.

| Field | Type | Required | Description |
|---|---|---|---|
| `what` | `new`, `main` | yes | `new` for a newly seen window, `main` for the one chosen as the main window. |
| `hwnd` | hex string | yes |  |
| `class` | string | yes |  |
| `title` | string | yes |  |
| `tid` | integer | yes | The window's thread. It repeats the common key, so the line has `tid` twice; readers that keep the last duplicate see the window's thread. |
| `wndproc` | address | yes |  |

#### `wndproc_changed`

The main window's procedure was replaced (subclassing).

| Field | Type | Required | Description |
|---|---|---|---|
| `from` | address | yes |  |
| `to` | address | yes | The new procedure, usually the subclassing module. |

### Exceptions and crashes

#### `exception`

First occurrence of an exception site.

| Field | Type | Required | Description |
|---|---|---|---|
| `serial` | integer | yes | Distinct-site number; 0 for `crash`. |
| `code` | hex string | yes |  |
| `name` | string | yes | Readable exception name; empty when unknown. |
| `at` | address | yes | The faulting instruction. |
| `site` | address | yes | Where the exception was raised: the throwing module's frame for exceptions raised through `RaiseException`, otherwise `at`. |
| `module` | string | yes | Module containing `site`; empty when unknown. |
| `system` | boolean | yes |  |
| `access` | `read`, `write`, `execute`, `?` | no | Access violations and in-page errors only: the kind of access. |
| `target` | hex string | no | The address accessed; with `access`. |
| `null_call` | `true` | no | Present (and true) only for a call through a null or low pointer. |
| `thrower` | address | no | The image that threw an MSVC C++ exception. |
| `thread_start` | address | yes | Start address of the thread. |
| `thread_name` | string | yes | Thread description; empty if none. |
| `stack` | stack | no | Omitted for stack overflows. |
| `scan` | stack | no | Code addresses found by scanning the stack, for when unwinding is cut short; omitted with `stack`. |

#### `crash`

Unhandled exception: the process is about to end. `serial` is 0, and `stack` and `scan` are omitted for a stack overflow.

Fields as [`exception`](#exception).

#### `exception_counts`

Periodically, for the sites seen since the previous one: `count` is cumulative, `delta` the increase.

| Field | Type | Required | Description |
|---|---|---|---|
| `total` | integer | yes | Exceptions seen in total. |
| `sites_total` | integer | yes | Distinct exception sites. |
| `sites` | array of objects | yes | Sites whose count changed since the previous event, most active first. |
| `sites[].code` | hex string | yes |  |
| `sites[].name` | string | yes |  |
| `sites[].site` | address | yes |  |
| `sites[].module` | string | yes |  |
| `sites[].system` | boolean | yes |  |
| `sites[].count` | integer | yes | Cumulative count for the site. |
| `sites[].delta` | integer | yes | Increase since the previous `exception_counts`. |

#### `uef_replaced`

Something replaced Panicbox's unhandled-exception filter (Panicbox re-installs it and chains to the replacement).

| Field | Type | Required | Description |
|---|---|---|---|
| `by` | address | yes | The filter that replaced it. |

### Hangs, samples and markers

#### `hang_start`

The main window stopped answering.

| Field | Type | Required | Description |
|---|---|---|---|
| `thread` | integer | yes | The window thread. |
| `ms` | number or `null` | yes | Time since the window last answered. |

#### `hang_end`

It answered again; `ms` is the total stall.

Fields as [`hang_start`](#hang_start).

#### `sample`

A stack sample of the window thread.

| Field | Type | Required | Description |
|---|---|---|---|
| `kind` | `hang`, `mark` | yes | `hang` during a hang, `mark` for a marker. |
| `thread` | integer | yes |  |
| `elapsed_ms` | number or `null` | yes | Time into the hang; 0 for a marker. |
| `stack` | stack | yes |  |

#### `mark`

The marker hotkey or a live `mark` command: `n` for the hotkey, or `source` and `text` for live marks.

| Field | Type | Required | Description |
|---|---|---|---|
| `n` | integer | no | Marker hotkey press number. |
| `source` | `live` | no |  |
| `text` | string | no | The live mark's text. |

#### `threads`

Periodic thread report.

| Field | Type | Required | Description |
|---|---|---|---|
| `alive` | integer | yes |  |
| `cpu_pct` | number or `null` | yes | CPU use as a percentage of one core. |
| `interval_s` | number or `null` | yes | Length of the interval measured. |
| `forced` | boolean | yes | Requested by a marker rather than the interval. |
| `by_module` | array of objects | yes | Threads grouped by the module of their start address, busiest first. |
| `by_module[].module` | string | yes |  |
| `by_module[].cpu_pct` | number or `null` | yes |  |
| `by_module[].threads` | integer | yes |  |

### Dumps and reports

#### `dump`

The helper wrote (or failed to write) a minidump.

| Field | Type | Required | Description |
|---|---|---|---|
| `tag` | string | yes | What the dump is for, such as `unhandled`, `hang` or `firstchance1_C0000005`. |
| `path` | string | yes |  |
| `ok` | boolean | yes |  |
| `ms` | number or `null` | yes | Time taken. |

#### `report_request`

A report bundle was requested (hotkey or live query).

| Field | Type | Required | Description |
|---|---|---|---|
| `why` | `hotkey`, `live` | yes |  |

#### `report`

The helper finished the bundle.

| Field | Type | Required | Description |
|---|---|---|---|
| `path` | string | yes | Empty when the bundle failed. |
| `ok` | boolean | yes |  |

### Code integrity (`dev`)

#### `patch`

Code differs from its snapshot or disk image.

| Field | Type | Required | Description |
|---|---|---|---|
| `module` | string | yes |  |
| `offset` | hex string | yes | Offset of the change in the module. |
| `len` | integer | yes | Bytes changed. |
| `restored` | boolean | yes |  |
| `chain` | stack | yes | Follows the jumps from the patched code. |
| `owner` | string | yes | Last named module in `chain`; empty if none. |
| `registered_owner` | string | no | From a mod's SDK `register_hook`. |
| `registered_purpose` | string | no | From a mod's SDK `register_hook`. |

#### `iat`

An import of the game exe resolves outside system DLLs.

| Field | Type | Required | Description |
|---|---|---|---|
| `dll` | string | yes |  |
| `function` | string | yes | Import name, `#ordinal`, or `?`. |
| `target` | address | yes |  |
| `changed` | boolean | yes | The import changed since the previous scan; false on the first scan. |

#### `protect`

A protection change on a module listed in `[Protect] WatchModules`.

| Field | Type | Required | Description |
|---|---|---|---|
| `module` | string | yes |  |
| `offset` | hex string | yes | Offset of the range in the module. |
| `size` | hex string | yes |  |
| `new` | string | yes | New protection. |
| `old` | string | yes | Previous protection; `?` when unknown. |
| `status` | hex string | yes | NTSTATUS. |
| `caller` | stack | yes |  |

### Watched calls and watchpoints (`dev`, opt-in)

#### `exec_alloc`

Private memory allocated as, or changed to, executable (`[Detours] ExecAlloc`).

| Field | Type | Required | Description |
|---|---|---|---|
| `via` | `alloc`, `protect` | yes | `alloc` for an allocation, `protect` for a protection change. |
| `base` | hex string | yes |  |
| `size` | integer | yes |  |
| `protection` | string | yes |  |
| `caller` | stack | yes |  |

#### `wndproc_set`

`SetWindowLongPtr(GWLP_WNDPROC)` on any window (`[Detours] WndProc`).

| Field | Type | Required | Description |
|---|---|---|---|
| `hwnd` | hex string | yes |  |
| `proc` | address | yes |  |
| `previous` | address | yes |  |
| `caller` | stack | yes |  |

#### `uef_set`

`SetUnhandledExceptionFilter` (`[Detours] Uef`).

| Field | Type | Required | Description |
|---|---|---|---|
| `filter` | address | yes |  |
| `previous` | address | yes |  |
| `caller` | stack | yes |  |

#### `veh_add`

`AddVectoredExceptionHandler` (`[Detours] Veh`).

| Field | Type | Required | Description |
|---|---|---|---|
| `handler` | address | yes |  |
| `first` | boolean | yes | Added as the first handler rather than the last. |
| `caller` | stack | yes |  |

#### `watch_hit`

A hardware watchpoint from `[Watch] Addresses` fired.

| Field | Type | Required | Description |
|---|---|---|---|
| `watch` | string | yes | The watch as configured, `module+0xOFFSET`. |
| `kind` | `write`, `read/write`, `execute` | yes |  |
| `at` | address | yes | For data watchpoints, the instruction after the access. |
| `value` | hex string | no | For data watchpoints, the value afterwards; execute watchpoints have none. |
| `caller` | stack | yes |  |

### Mods (SDK)

#### `hook`

A mod registered a hook.

| Field | Type | Required | Description |
|---|---|---|---|
| `target` | address | yes |  |
| `owner` | string | yes |  |
| `purpose` | string | yes |  |
| `caller` | string | yes | Module that called the SDK; empty if unknown. |

#### `breadcrumb`

A mod left a note.

| Field | Type | Required | Description |
|---|---|---|---|
| `source` | string | yes |  |
| `text` | string | yes |  |
| `caller` | string | yes | Module that called the SDK; empty if unknown. |

#### `context`

A mod set a context value.

| Field | Type | Required | Description |
|---|---|---|---|
| `source` | string | yes |  |
| `key` | string | yes |  |
| `value` | string | no | Omitted when the value was cleared. |

#### `bundle_file`

A mod asked for a file in the report bundle.

| Field | Type | Required | Description |
|---|---|---|---|
| `source` | string | yes |  |
| `path` | string | yes | The file to add. |
| `caller` | string | yes | Module that called the SDK; empty if unknown. |
