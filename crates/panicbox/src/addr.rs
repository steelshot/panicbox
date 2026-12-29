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

//! Resolving addresses to `module+0xoffset` (or `anon@base+0xoffset` for private memory such as hook trampolines).

use crate::mem::{self, Pe};
use crate::sync::Racy;
use crate::text::{FixedStr, Wide, wide_contains, wide_file_name, wide_starts_with_ignore_case};
use crate::wr;
use core::sync::atomic::{AtomicUsize, Ordering::*};
use windows_sys::Win32::System::LibraryLoader::GetModuleFileNameW;
use windows_sys::Win32::System::Memory::MEM_IMAGE;
use windows_sys::Win32::System::SystemInformation::{GetSystemDirectoryW, GetWindowsDirectoryW};

const MAX_PATH: usize = 260;

/// Written once during attach, before any other plugin thread exists; read-only afterwards.
static SYS_DIR: Racy<[u16; MAX_PATH]> = Racy::new([0; MAX_PATH]);
static WIN_DIR: Racy<[u16; MAX_PATH]> = Racy::new([0; MAX_PATH]);

pub fn init() {
    unsafe {
        GetSystemDirectoryW((*SYS_DIR.get()).as_mut_ptr(), MAX_PATH as u32);
        GetWindowsDirectoryW((*WIN_DIR.get()).as_mut_ptr(), MAX_PATH as u32);
    }
}

pub fn is_system_path(p: &[u16]) -> bool {
    let (sys, win) = unsafe { (&*SYS_DIR.get(), &*WIN_DIR.get()) };
    wide_starts_with_ignore_case(p, sys)
        || (wide_starts_with_ignore_case(p, win)
            && (wide_contains(p, "\\WinSxS\\") || wide_contains(p, "\\winsxs\\") || wide_contains(p, "\\SysWOW64\\")))
}

pub struct ModInfo {
    pub base: usize,
    pub name: FixedStr<160>,
    pub system: bool,
}

pub fn mod_of(a: usize) -> Option<ModInfo> {
    if a < 0x10000 {
        return None;
    }
    let m = mem::query(a)?;
    let base = m.AllocationBase as usize;
    let mut name = FixedStr::new();
    if m.Type == MEM_IMAGE {
        let mut p = [0u16; MAX_PATH];
        let l = unsafe { GetModuleFileNameW(base as _, p.as_mut_ptr(), MAX_PATH as u32) } as usize;
        if l > 0 {
            wr!(name, "{}", Wide(wide_file_name(&p[..l])));
            return Some(ModInfo { base, name, system: is_system_path(&p[..l]) });
        }
    }
    wr!(name, "anon@{base:X}");
    Some(ModInfo { base, name, system: false })
}

pub fn fmt_addr(a: usize) -> FixedStr<200> {
    let mut s = FixedStr::new();
    match mod_of(a) {
        _ if a == 0 => wr!(s, "0x0"),
        Some(m) => wr!(s, "{}+0x{:X}", m.name, a - m.base),
        None => wr!(s, "0x{a:X}"),
    }
    s
}

#[derive(Clone, Copy)]
struct AnonOwner {
    base: usize,
    owner: FixedStr<64>,
}
const MAX_ANON: usize = 64;
/// Private allocations that patch chains lead through (relays, trampolines), with the module the chain ends in.
/// Entries are written by the worker thread only and never change once published through `NANON`.
static ANON: Racy<[AnonOwner; MAX_ANON]> = Racy::new([AnonOwner { base: 0, owner: FixedStr::new() }; MAX_ANON]);
static NANON: AtomicUsize = AtomicUsize::new(0);

/// Worker thread: records that private memory at allocation base `base` is hook code belonging to `owner`.
pub fn note_anon_owner(base: usize, owner: &str) {
    let n = NANON.load(Acquire);
    let table = unsafe { &mut *ANON.get() };
    if n >= MAX_ANON || table[..n].iter().any(|e| e.base == base) {
        return;
    }
    table[n].base = base;
    table[n].owner = FixedStr::new();
    wr!(table[n].owner, "{owner}");
    NANON.store(n + 1, Release);
}

pub fn anon_owner(base: usize) -> Option<FixedStr<64>> {
    let n = NANON.load(Acquire);
    unsafe { &(&*ANON.get())[..n] }.iter().find(|e| e.base == base).map(|e| e.owner)
}

/// `near Export+0xNN` for addresses inside a mapped module, for readable names in system DLLs.
pub fn nearest_export(base: usize, a: usize) -> Option<FixedStr<140>> {
    export_within(base, a, usize::MAX)
}

/// Like `nearest_export`, but only if `a` is at most `reach` bytes past the export.
pub fn export_within(base: usize, a: usize, reach: usize) -> Option<FixedStr<140>> {
    let pe = unsafe { Pe::mapped(base)? };
    let (name, off) = pe.nearest_export(u32::try_from(a.checked_sub(base)?).ok()?)?;
    if off as usize > reach {
        return None;
    }
    let mut s = FixedStr::new();
    wr!(s, "near {name}+0x{off:X}");
    Some(s)
}
