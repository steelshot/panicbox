# Mod SDK

Mods can tell Panicbox what they do, so its reports name them instead of only following jumps. The SDK is a small C ABI
exported by the plugin. Mods never link against Panicbox: they look up its export at run time and do nothing when it is
absent, so one mod build works with or without Panicbox installed.

The SDK (`crates/panicbox-sdk`, including the generated `include/panicbox.h`) is MIT-licensed, so closed-source mods can
use it.

## Functions

| Function | Use |
|---|---|
| `register_hook(target, owner, purpose)` | "I patched the code at `target`." Code-integrity reports and the suspect ranking then credit the mod by name and show the purpose. Call it after installing each hook, with the address that was overwritten. |
| `breadcrumb(source, text)` | A short note about what the mod is doing ("loading preset X"). Appears in the log, and recent breadcrumbs count towards the suspect ranking when a crash follows. At most 20,000 per run. |
| `set_context(source, key, value)` | A key/value pair describing the mod's state; the latest value per key is kept and shown in the summary. A null `value` clears the key. |
| `add_file(source, path)` | Adds a file (the mod's own log, its config) to the report bundle, under `mods/<source>/`. |

`source` and `owner` are the mod's name. All strings are NUL-terminated UTF-8. Every function may be called from any
thread, including from `DllMain`, and never blocks for long. The plugin keeps at most 256 hooks, 128 context keys and
64 extra files; calls beyond that return `PANICBOX_E_FULL`.

## C and C++

Copy `include/panicbox.h` into your project. `panicbox_api()` finds the plugin among the loaded modules, whatever its
file name, and returns the table or `NULL`:

```c
#include "panicbox.h"

static void report_hook(void *target) {
    const PanicboxApi *pb = panicbox_api();
    if (pb) {
        pb->register_hook(target, "MyMod", "camera distance");
        pb->breadcrumb("MyMod", "camera hook installed");
    }
}
```

Call `panicbox_api()` when you need it rather than once at start-up: your mod may load before the plugin. The result
stays valid for the life of the process once it is non-null.

## Rust

```toml
[dependencies]
panicbox-sdk = { git = "…" }
```

```rust
if let Some(pb) = panicbox_sdk::api() {
    unsafe { (pb.register_hook)(target.cast(), c"MyMod".as_ptr(), c"camera distance".as_ptr()) };
}
```

## Versioning

`PanicboxGetApi(min_version)` returns null if the plugin is older than `min_version`. Later versions only append
fields to `PanicboxApi`; check `size` before using a field added after the version you built against.

## Regenerating the header

The header is generated from the Rust definitions:

```sh
cargo xtask header           # rewrite include/panicbox.h
cargo xtask header --check   # fail if it is out of date
```
