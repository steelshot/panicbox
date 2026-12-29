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

//! Memory probing and minimal PE32+ parsing (headers, sections, data directories) over a byte slice.

use windows_sys::Win32::System::Diagnostics::Debug::ReadProcessMemory;
use windows_sys::Win32::System::Memory::{
    MEM_COMMIT, MEMORY_BASIC_INFORMATION, PAGE_EXECUTE, PAGE_EXECUTE_READ, PAGE_EXECUTE_READWRITE, PAGE_EXECUTE_WRITECOPY, PAGE_GUARD,
    PAGE_NOACCESS, VirtualQuery,
};
use windows_sys::Win32::System::Threading::GetCurrentProcess;

pub fn query(a: usize) -> Option<MEMORY_BASIC_INFORMATION> {
    query_any(a).filter(|m| m.State == MEM_COMMIT)
}

/// Region information whatever its state (free, reserved or committed).
pub fn query_any(a: usize) -> Option<MEMORY_BASIC_INFORMATION> {
    unsafe {
        let mut m: MEMORY_BASIC_INFORMATION = core::mem::zeroed();
        (VirtualQuery(a as *const _, &mut m, size_of::<MEMORY_BASIC_INFORMATION>()) != 0).then_some(m)
    }
}

/// `len` bytes at `a` are committed, accessible and within one region.
pub fn readable(a: usize, len: usize) -> bool {
    query(a).is_some_and(|m| m.Protect & (PAGE_NOACCESS | PAGE_GUARD) == 0 && a + len <= m.BaseAddress as usize + m.RegionSize)
}

pub fn is_exec(a: usize) -> bool {
    query(a).is_some_and(|m| m.Protect & (PAGE_EXECUTE | PAGE_EXECUTE_READ | PAGE_EXECUTE_READWRITE | PAGE_EXECUTE_WRITECOPY) != 0)
}

/// Copies from our own address space without faulting on unreadable pages.
pub fn read_self(a: usize, out: &mut [u8]) -> bool {
    let mut got = 0usize;
    unsafe { ReadProcessMemory(GetCurrentProcess(), a as *const _, out.as_mut_ptr().cast(), out.len(), &mut got) != 0 && got == out.len() }
}

pub fn read_self_u64(a: usize) -> Option<u64> {
    let mut b = [0u8; 8];
    read_self(a, &mut b).then(|| u64::from_le_bytes(b))
}

/// Short protection name, e.g. `RX`, `RW+GUARD`.
pub fn prot_name(p: u32) -> crate::text::FixedStr<48> {
    use windows_sys::Win32::System::Memory::{PAGE_NOCACHE, PAGE_READONLY, PAGE_READWRITE, PAGE_WRITECOMBINE, PAGE_WRITECOPY};
    let base = match p & 0xFF {
        PAGE_NOACCESS => "NOACCESS",
        PAGE_READONLY => "R",
        PAGE_READWRITE => "RW",
        PAGE_WRITECOPY => "WC",
        PAGE_EXECUTE => "X",
        PAGE_EXECUTE_READ => "RX",
        PAGE_EXECUTE_READWRITE => "RWX",
        PAGE_EXECUTE_WRITECOPY => "WCX",
        0 => "0",
        _ => "?",
    };
    let mut s = crate::text::FixedStr::new();
    crate::wr!(
        s,
        "{base}{}{}{}",
        if p & PAGE_GUARD != 0 { "+GUARD" } else { "" },
        if p & PAGE_NOCACHE != 0 { "+NOCACHE" } else { "" },
        if p & PAGE_WRITECOMBINE != 0 { "+WRITECOMBINE" } else { "" }
    );
    s
}

pub const DIR_EXPORT: usize = 0;
pub const DIR_IMPORT: usize = 1;
pub const DIR_BASERELOC: usize = 5;
pub const SCN_MEM_EXECUTE: u32 = 0x2000_0000;

#[derive(Clone, Copy)]
pub struct Section {
    pub name: [u8; 8],
    pub virtual_size: u32,
    pub virtual_address: u32,
    pub raw_size: u32,
    pub raw_ptr: u32,
    pub characteristics: u32,
}

impl Section {
    pub fn name_str(&self) -> &str {
        let n = self.name.iter().position(|&b| b == 0).unwrap_or(8);
        core::str::from_utf8(&self.name[..n]).unwrap_or("?")
    }
}

/// A PE32+ (x64) image, either as a file or as mapped in memory.
pub struct Pe<'a> {
    pub data: &'a [u8],
    nt: usize,
}

impl<'a> Pe<'a> {
    pub fn parse(data: &'a [u8]) -> Option<Self> {
        let pe = Pe { data, nt: 0 };
        if pe.u16(0)? != 0x5A4D {
            return None;
        }
        let nt = pe.u32(0x3C)? as usize;
        let pe = Pe { data, nt };
        (pe.u32(nt)? == 0x4550 && pe.u16(nt + 4)? == 0x8664 && pe.u16(nt + 24)? == 0x20B).then_some(pe)
    }

    /// Views the image mapped at `base`. Only the headers are checked for readability up front; later reads assume
    /// the loader mapped every section, which holds for modules it loaded.
    ///
    /// # Safety
    /// `base` must be the base of a module that stays loaded while the returned value is used.
    pub unsafe fn mapped(base: usize) -> Option<Pe<'static>> {
        if !readable(base, 0x400) {
            return None;
        }
        let hdr = unsafe { core::slice::from_raw_parts(base as *const u8, 0x400) };
        let size = Pe::parse(hdr)?.size_of_image() as usize;
        Pe::parse(unsafe { core::slice::from_raw_parts(base as *const u8, size) })
    }

    pub fn u16(&self, off: usize) -> Option<u16> {
        Some(u16::from_le_bytes(self.data.get(off..off + 2)?.try_into().ok()?))
    }

    pub fn u32(&self, off: usize) -> Option<u32> {
        Some(u32::from_le_bytes(self.data.get(off..off + 4)?.try_into().ok()?))
    }

    pub fn u64(&self, off: usize) -> Option<u64> {
        Some(u64::from_le_bytes(self.data.get(off..off + 8)?.try_into().ok()?))
    }

    /// NUL-terminated ASCII at `off`.
    pub fn cstr(&self, off: usize) -> Option<&'a str> {
        let rest = self.data.get(off..)?;
        let n = rest.iter().take(512).position(|&b| b == 0)?;
        core::str::from_utf8(&rest[..n]).ok()
    }

    fn opt(&self) -> usize {
        self.nt + 24
    }

    pub fn image_base(&self) -> u64 {
        self.u64(self.opt() + 24).unwrap_or(0)
    }

    pub fn size_of_image(&self) -> u32 {
        self.u32(self.opt() + 56).unwrap_or(0)
    }

    pub fn size_of_headers(&self) -> u32 {
        self.u32(self.opt() + 60).unwrap_or(0)
    }

    /// (RVA, size) of a data directory.
    pub fn dir(&self, i: usize) -> (u32, u32) {
        let o = self.opt() + 112 + i * 8;
        (self.u32(o).unwrap_or(0), self.u32(o + 4).unwrap_or(0))
    }

    pub fn sections(&self) -> impl Iterator<Item = Section> + '_ {
        let n = self.u16(self.nt + 6).unwrap_or(0) as usize;
        let first = self.opt() + self.u16(self.nt + 20).unwrap_or(0) as usize;
        (0..n).filter_map(move |i| {
            let o = first + i * 40;
            Some(Section {
                name: self.data.get(o..o + 8)?.try_into().ok()?,
                virtual_size: self.u32(o + 8)?,
                virtual_address: self.u32(o + 12)?,
                raw_size: self.u32(o + 16)?,
                raw_ptr: self.u32(o + 20)?,
                characteristics: self.u32(o + 36)?,
            })
        })
    }

    /// Nearest exported name at or before `rva` (forwarders skipped), within 4 KiB.
    pub fn nearest_export(&self, rva: u32) -> Option<(&'a str, u32)> {
        let (dva, dsz) = self.dir(DIR_EXPORT);
        if dva == 0 || dsz == 0 {
            return None;
        }
        let ed = dva as usize;
        let count = self.u32(ed + 24)?;
        let (funcs, names, ords) = (self.u32(ed + 28)? as usize, self.u32(ed + 32)? as usize, self.u32(ed + 36)? as usize);
        let (mut best, mut best_name) = (0u32, None);
        for i in 0..count as usize {
            let ord = self.u16(ords + i * 2)? as usize;
            let f = self.u32(funcs + ord * 4)?;
            if f >= dva && f < dva + dsz {
                continue;
            }
            if f <= rva && f >= best {
                best = f;
                best_name = Some(self.u32(names + i * 4)?);
            }
        }
        let name = self.cstr(best_name? as usize)?;
        (rva - best <= 0x1000).then_some((name, rva - best))
    }
}
