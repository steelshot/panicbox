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

//! Module inventory: every loaded module with version, timestamp and size.

use crate::addr::is_system_path;
use crate::text::{FixedStr, Wide, wide_file_name, wlen};
use crate::{jsonl, log, wr};
use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE, SYSTEMTIME};
use windows_sys::Win32::Storage::FileSystem::{
    GetFileAttributesExW, GetFileExInfoStandard, GetFileVersionInfoSizeW, GetFileVersionInfoW, VS_FIXEDFILEINFO, VerQueryValueW,
    WIN32_FILE_ATTRIBUTE_DATA,
};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, MODULEENTRY32W, Module32FirstW, Module32NextW, TH32CS_SNAPMODULE,
};
use windows_sys::Win32::System::Time::FileTimeToSystemTime;

/// `a.b.c.d` from the file's version resource. `path` must be NUL-terminated.
pub fn file_version(path: &[u16]) -> FixedStr<64> {
    let mut s = FixedStr::new();
    unsafe {
        let mut dummy = 0;
        let size = GetFileVersionInfoSizeW(path.as_ptr(), &mut dummy);
        if size == 0 {
            return s;
        }
        let mut buf = vec![0u8; size as usize];
        let mut fi: *const u8 = core::ptr::null();
        let mut l = 0u32;
        let root = [u16::from(b'\\'), 0];
        if GetFileVersionInfoW(path.as_ptr(), 0, size, buf.as_mut_ptr().cast()) == 0
            || VerQueryValueW(buf.as_ptr().cast(), root.as_ptr(), (&raw mut fi).cast(), &mut l) == 0
            || (l as usize) < size_of::<VS_FIXEDFILEINFO>()
        {
            return s;
        }
        // VerQueryValueW points into `buf`. Copy the block out of `buf` by offset, so a malformed resource can
        // never make this read outside it; the signature marks a real VS_FIXEDFILEINFO.
        let block = (fi as usize).checked_sub(buf.as_ptr() as usize).and_then(|at| buf.get(at..)?.get(..size_of::<VS_FIXEDFILEINFO>()));
        if let Some(block) = block {
            let f = core::ptr::read_unaligned(block.as_ptr().cast::<VS_FIXEDFILEINFO>());
            if f.dwSignature == 0xFEEF_04BD {
                wr!(
                    s,
                    "{}.{}.{}.{}",
                    f.dwFileVersionMS >> 16,
                    f.dwFileVersionMS & 0xFFFF,
                    f.dwFileVersionLS >> 16,
                    f.dwFileVersionLS & 0xFFFF
                );
            }
        }
    }
    s
}

/// Logs one module line and emits a `module` event. `path` may lack a NUL terminator; `loader` is the call chain that
/// loaded it, if known.
pub fn describe_module(path: &[u16], base: usize, size: usize, prefix: &str, loader: &[usize]) {
    let mut p = path[..wlen(path)].to_vec();
    p.push(0);
    let sys = is_system_path(&p);
    let mut ver = FixedStr::<64>::new();
    let mut extra = FixedStr::<128>::new();
    if !sys {
        ver = file_version(&p);
        if !ver.is_empty() {
            wr!(extra, " v{ver}");
        }
        unsafe {
            let mut fa: WIN32_FILE_ATTRIBUTE_DATA = core::mem::zeroed();
            if GetFileAttributesExW(p.as_ptr(), GetFileExInfoStandard, (&raw mut fa).cast()) != 0 {
                let mut st: SYSTEMTIME = core::mem::zeroed();
                FileTimeToSystemTime(&fa.ftLastWriteTime, &mut st);
                wr!(
                    extra,
                    " modified {:04}-{:02}-{:02} {:02}:{:02} size {}",
                    st.wYear,
                    st.wMonth,
                    st.wDay,
                    st.wHour,
                    st.wMinute,
                    (u64::from(fa.nFileSizeHigh) << 32) | u64::from(fa.nFileSizeLow)
                );
            }
        }
    }
    log!("{prefix} {base:016X} {size:8X} {}{}{extra}", if sys { "[sys] " } else { "" }, Wide(&p));
    let mut buf = [0u8; 4096];
    let mut e = jsonl::begin(&mut buf, "module");
    e.str(
        "action",
        match prefix {
            "LOAD" => "load",
            "UNLOAD" => "unload",
            _ => "initial",
        },
    )
    .str("path", Wide(&p))
    .str("name", Wide(wide_file_name(&p)))
    .hex("base", base as u64)
    .int("size", size as u64)
    .str("version", ver)
    .bool("system", sys);
    if !loader.is_empty() {
        e.frames("loader", loader);
    }
    e.emit();
}

pub fn list_modules() {
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPMODULE, 0);
        if snap == INVALID_HANDLE_VALUE {
            return;
        }
        let mut me: MODULEENTRY32W = core::mem::zeroed();
        me.dwSize = size_of::<MODULEENTRY32W>() as u32;
        let mut n = 0;
        log!("---- modules at start ----");
        let mut ok = Module32FirstW(snap, &mut me);
        while ok != 0 {
            describe_module(&me.szExePath, me.modBaseAddr as usize, me.modBaseSize as usize, "MOD", &[]);
            n += 1;
            ok = Module32NextW(snap, &mut me);
        }
        CloseHandle(snap);
        log!("---- {n} modules ----");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::text::to_wide;

    #[test]
    fn reads_a_system_dll_version() {
        let windir = std::env::var("SystemRoot").unwrap();
        let path = to_wide(&format!("{windir}\\System32\\kernel32.dll"));
        let v = file_version(&path);
        assert_eq!(v.as_str().split('.').filter(|p| p.parse::<u16>().is_ok()).count(), 4, "got {:?}", v.as_str());
        assert!(file_version(&to_wide("C:\\does-not-exist.dll")).is_empty());
    }
}
