// Copyright (c) 2026 Džiugas Eiva
//
// SPDX-License-Identifier: MIT
//
// Permission is hereby granted, free of charge, to any person obtaining a copy
// of this software and associated documentation files (the "Software"), to deal
// in the Software without restriction, including without limitation the rights
// to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
// copies of the Software, and to permit persons to whom the Software is
// furnished to do so, subject to the following conditions:
//
// The above copyright notice and this permission notice shall be included in all
// copies or substantial portions of the Software.
//
// THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
// IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
// FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
// AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
// LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
// OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
// SOFTWARE.

//! C ABI that the Panicbox plugin exports for mods.
//!
//! Mods never link against Panicbox. They look for the exported `PanicboxGetApi` function at run time and do nothing
//! when it is absent, so the same mod build works with or without Panicbox installed. [`api`] does that lookup for Rust
//! mods; C and C++ mods use `include/panicbox.h`, which is generated from this crate.
//!
//! What a mod reports shows up in Panicbox's log, its JSONL event stream, the post-crash summary and the report bundle:
//!
//! - [`PanicboxApi::register_hook`]: "I patched this address". Code-integrity reports then name the mod and the
//!   purpose instead of only following the jump.
//! - [`PanicboxApi::breadcrumb`]: a short note about what the mod is doing ("loading preset X").
//! - [`PanicboxApi::set_context`]: a key/value pair describing the mod's state; the latest value per key is kept.
//! - [`PanicboxApi::add_file`]: a file (such as the mod's own log) to include in the report bundle.
//!
//! All strings are NUL-terminated UTF-8. Every function may be called from any thread, including from `DllMain`.
#![no_std]

use core::ffi::{c_char, c_void};

/// Version of the `PanicboxApi` layout described here. Newer plugins keep older layouts working by only appending
/// fields; check `PanicboxApi::size` before using a field added after version 1.
pub const PANICBOX_API_VERSION: u32 = 1;

/// Success.
pub const PANICBOX_OK: i32 = 0;
/// A required pointer was null or a string was not valid.
pub const PANICBOX_E_INVALID: i32 = -1;
/// A fixed-size table in the plugin is full.
pub const PANICBOX_E_FULL: i32 = -2;

/// Signature of the exported `PanicboxGetApi`. Returns null if the plugin is inactive in this process or older than
/// `min_version`.
pub type PanicboxGetApiFn = unsafe extern "C" fn(min_version: u32) -> *const PanicboxApi;

/// Function table returned by `PanicboxGetApi`. Valid for the lifetime of the process.
#[repr(C)]
pub struct PanicboxApi {
    /// `sizeof(PanicboxApi)` as built into the plugin.
    pub size: u32,
    /// `PANICBOX_API_VERSION` of the plugin.
    pub version: u32,
    /// Records that `owner` patched code at `target` (the address that was overwritten) for `purpose`.
    /// Returns `PANICBOX_OK`, `PANICBOX_E_INVALID` or `PANICBOX_E_FULL`.
    pub register_hook: unsafe extern "C" fn(target: *const c_void, owner: *const c_char, purpose: *const c_char) -> i32,
    /// Logs a short note from `source` (the mod's name). The plugin keeps at most 20,000 per run.
    pub breadcrumb: unsafe extern "C" fn(source: *const c_char, text: *const c_char),
    /// Sets `key` to `value` for `source`; a null `value` clears the key.
    /// Returns `PANICBOX_OK`, `PANICBOX_E_INVALID` or `PANICBOX_E_FULL`.
    pub set_context: unsafe extern "C" fn(source: *const c_char, key: *const c_char, value: *const c_char) -> i32,
    /// Asks for the file at `path` to be added to the report bundle.
    /// Returns `PANICBOX_OK`, `PANICBOX_E_INVALID` or `PANICBOX_E_FULL`.
    pub add_file: unsafe extern "C" fn(source: *const c_char, path: *const c_char) -> i32,
}

#[cfg(windows)]
mod discover {
    use super::{PANICBOX_API_VERSION, PanicboxApi, PanicboxGetApiFn};
    use core::ffi::c_void;

    unsafe extern "system" {
        fn GetCurrentProcess() -> *mut c_void;
        fn K32EnumProcessModules(process: *mut c_void, modules: *mut *mut c_void, cb: u32, needed: *mut u32) -> i32;
        fn GetProcAddress(module: *mut c_void, name: *const u8) -> *mut c_void;
    }

    /// Finds the plugin among the loaded modules whatever its file name is (`Panicbox.asi`, `!Panicbox.asi`, ...).
    pub fn api() -> Option<&'static PanicboxApi> {
        let mut mods = [core::ptr::null_mut::<c_void>(); 1024];
        let mut needed = 0u32;
        unsafe {
            if K32EnumProcessModules(GetCurrentProcess(), mods.as_mut_ptr(), size_of_val(&mods) as u32, &mut needed) == 0 {
                return None;
            }
            let n = (needed as usize / size_of::<*mut c_void>()).min(mods.len());
            for &m in &mods[..n] {
                let f = GetProcAddress(m, c"PanicboxGetApi".as_ptr().cast());
                if !f.is_null() {
                    let get = core::mem::transmute::<*mut c_void, PanicboxGetApiFn>(f);
                    return get(PANICBOX_API_VERSION).as_ref();
                }
            }
        }
        None
    }
}

/// The plugin's API table, or `None` when Panicbox is not loaded or not active. Call it when needed rather than once at
/// start-up: a mod may load before the plugin.
#[cfg(windows)]
pub use discover::api;
