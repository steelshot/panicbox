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

//! Code-integrity watch (dev profile). Each watched module keeps reference bytes of its executable sections: the
//! relocated on-disk image for DLLs, and an early in-memory snapshot for the exe. It also keeps the bytes seen at the
//! previous scan, so only new changes are reported. Each patch's jump chain is resolved to the module that owns it.

use crate::addr::{fmt_addr, mod_of, nearest_export};
use crate::mem::{DIR_BASERELOC, DIR_IMPORT, Pe, SCN_MEM_EXECUTE, read_self, read_self_u64, readable};
use crate::state::cfg;
use crate::sync::Racy;
use crate::text::{Sb, to_wide};
use crate::{clock, jsonl, log, wr};
use windows_sys::Win32::System::LibraryLoader::{GetModuleFileNameW, GetModuleHandleW};

struct Section {
    rva: u32,
    size: u32,
    orig: Vec<u8>,
    last: Vec<u8>,
    name: String,
}

struct Watch {
    name: String,
    name_w: Vec<u16>,
    base: usize,
    sections: Vec<Section>,
    tried: bool,
    ok: bool,
    from_disk: bool,
}

/// Populated during attach (exe snapshot) before the worker starts; worker-thread-only afterwards.
static WATCHES: Racy<Vec<Watch>> = Racy::new(Vec::new());

fn watches() -> &'static mut Vec<Watch> {
    unsafe { &mut *WATCHES.get() }
}

/// Snapshot of the exe's code, taken at attach before later-loading plugins get a chance to patch it.
pub fn snapshot_exe() {
    if !cfg().exe_text_diff {
        return;
    }
    let base = unsafe { GetModuleHandleW(core::ptr::null()) } as usize;
    let t0 = clock::now_ms();
    let mut w = Watch {
        name: crate::state::exe_name().to_string(),
        name_w: Vec::new(),
        base,
        sections: Vec::new(),
        tried: true,
        ok: false,
        from_disk: false,
    };
    if let Some(pe) = unsafe { Pe::mapped(base) } {
        for s in pe.sections().filter(|s| s.characteristics & SCN_MEM_EXECUTE != 0) {
            let mut orig = vec![0u8; s.virtual_size as usize];
            for (i, chunk) in orig.chunks_mut(0x10000).enumerate() {
                if !read_self(base + s.virtual_address as usize + i * 0x10000, chunk) {
                    chunk.fill(0);
                }
            }
            let last = orig.clone();
            w.sections.push(Section { rva: s.virtual_address, size: s.virtual_size, orig, last, name: s.name_str().to_string() });
        }
    }
    w.ok = !w.sections.is_empty();
    let total: u64 = w.sections.iter().map(|s| u64::from(s.size)).sum();
    log!(
        "exe code snapshot: {} executable sections, {:.1} MB, {:.0} ms (taken at plugin load)",
        w.sections.len(),
        total as f64 / 1_048_576.0,
        clock::now_ms() - t0
    );
    watches().push(w);
}

/// Worker: registers the `DiskModules` list.
pub fn add_disk_modules() {
    if !cfg().disk_compare {
        return;
    }
    for name in &cfg().disk_modules {
        if watches().iter().any(|w| w.name.eq_ignore_ascii_case(name)) {
            continue;
        }
        watches().push(Watch {
            name: name.clone(),
            name_w: to_wide(name),
            base: 0,
            sections: Vec::new(),
            tried: false,
            ok: false,
            from_disk: true,
        });
    }
}

/// Maps the module's file as the loader would (sections at their RVAs, relocated to `base`) and keeps its executable
/// sections as the reference.
fn build_disk_image(w: &mut Watch) -> bool {
    let mut path = [0u16; 260];
    let l = unsafe { GetModuleFileNameW(w.base as _, path.as_mut_ptr(), 260) } as usize;
    if l == 0 {
        return false;
    }
    let Ok(file) = std::fs::read(String::from_utf16_lossy(&path[..l])) else { return false };
    let Some(fpe) = Pe::parse(&file) else { return false };
    let img_size = fpe.size_of_image() as usize;
    let mut img = vec![0u8; img_size];
    let hdr = (fpe.size_of_headers() as usize).min(file.len()).min(img_size);
    img[..hdr].copy_from_slice(&file[..hdr]);
    let sections: Vec<_> = fpe.sections().collect();
    for s in &sections {
        let n = if s.virtual_size == 0 { s.raw_size } else { s.raw_size.min(s.virtual_size) } as usize;
        let (src, dst) = (s.raw_ptr as usize, s.virtual_address as usize);
        if src + n <= file.len() && dst + n <= img_size {
            img[dst..dst + n].copy_from_slice(&file[src..src + n]);
        }
    }
    let delta = (w.base as u64).wrapping_sub(fpe.image_base());
    let (rva, size) = fpe.dir(DIR_BASERELOC);
    if delta != 0 && rva != 0 && size != 0 {
        let (mut p, end) = (rva as usize, (rva as usize + size as usize).min(img_size));
        while p + 8 <= end {
            let page = u32::from_le_bytes(img[p..p + 4].try_into().unwrap_or_default()) as usize;
            let block = u32::from_le_bytes(img[p + 4..p + 8].try_into().unwrap_or_default()) as usize;
            if block < 8 || p + block > end {
                break;
            }
            for e in img[p + 8..p + block].as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c)).collect::<Vec<_>>() {
                let at = page + usize::from(e & 0xFFF);
                match e >> 12 {
                    // IMAGE_REL_BASED_DIR64
                    10 if at + 8 <= img_size => {
                        let v = u64::from_le_bytes(img[at..at + 8].try_into().unwrap_or_default()).wrapping_add(delta);
                        img[at..at + 8].copy_from_slice(&v.to_le_bytes());
                    }
                    // IMAGE_REL_BASED_HIGHLOW
                    3 if at + 4 <= img_size => {
                        let v = u32::from_le_bytes(img[at..at + 4].try_into().unwrap_or_default()).wrapping_add(delta as u32);
                        img[at..at + 4].copy_from_slice(&v.to_le_bytes());
                    }
                    _ => {}
                }
            }
            p += block;
        }
    }
    for s in sections.iter().filter(|s| s.characteristics & SCN_MEM_EXECUTE != 0) {
        // "fothk" holds function-override thunks that the Windows loader rewrites at load time.
        if s.name.starts_with(b"fothk") {
            continue;
        }
        let rva = s.virtual_address as usize;
        let size = (if s.virtual_size != 0 { s.virtual_size } else { s.raw_size } as usize).min(img_size.saturating_sub(rva));
        let orig = img[rva..rva + size].to_vec();
        w.sections.push(Section { rva: s.virtual_address, size: size as u32, last: orig.clone(), orig, name: s.name_str().to_string() });
    }
    !w.sections.is_empty()
}

/// Final destination of the jump a hook usually writes at `p`, and the jump's length.
fn jump_target(p: usize) -> (usize, usize) {
    let mut b = [0u8; 16];
    if !read_self(p, &mut b) {
        return (0, 0);
    }
    let i32_at = |o: usize| i32::from_le_bytes(b[o..o + 4].try_into().unwrap_or_default()) as isize;
    let u64_at = |o: usize| u64::from_le_bytes(b[o..o + 8].try_into().unwrap_or_default()) as usize;
    match b {
        [0xE9, ..] => (p.wrapping_add(5).wrapping_add_signed(i32_at(1)), 5),
        [0xEB, d, ..] => (p.wrapping_add(2).wrapping_add_signed(d as i8 as isize), 2),
        [0xFF, 0x25, ..] => (read_self_u64(p.wrapping_add(6).wrapping_add_signed(i32_at(2))).unwrap_or(0) as usize, 6),
        // mov rax, imm64; jmp rax
        [0x48, 0xB8, _, _, _, _, _, _, _, _, 0xFF, 0xE0, ..] => (u64_at(2), 12),
        // mov r11, imm64; jmp r11
        [0x49, 0xBB, _, _, _, _, _, _, _, _, 0x41, 0xFF, 0xE3, ..] => (u64_at(2), 13),
        // push lo32; mov dword [rsp+4], hi32; ret
        [0x68, _, _, _, _, 0xC7, 0x44, 0x24, 0x04, _, _, _, _, 0xC3, ..] => {
            let lo = u32::from_le_bytes(b[1..5].try_into().unwrap_or_default()) as usize;
            let hi = u32::from_le_bytes(b[9..13].try_into().unwrap_or_default()) as usize;
            (lo | hi << 32, 14)
        }
        [0xCC, ..] => (0, 1),
        _ => (0, 0),
    }
}

fn describe_hook(sb: &mut Sb<'_>, at: usize) {
    // The changed range may start inside the jump instruction (e.g. only its displacement differs).
    for back in 0..=4 {
        let (mut t, len) = jump_target(at - back);
        if t == 0 || len <= back {
            continue;
        }
        wr!(sb, " -> jmp {}", fmt_addr(t));
        for _ in 0..3 {
            let (t2, _) = jump_target(t);
            if t2 == 0 {
                break;
            }
            wr!(sb, " -> {}", fmt_addr(t2));
            t = t2;
        }
        return;
    }
}

/// `patch` event: the jump chain is followed to its end and the last module on it is reported as the owner.
fn emit_patch(module: &str, offset: usize, len: usize, restored: bool, at: usize) {
    let mut chain = [0usize; 4];
    let mut n = 0;
    if !restored {
        for back in 0..=4 {
            let (t, l) = jump_target(at - back);
            if t != 0 && l > back {
                chain[0] = t;
                n = 1;
                while n < chain.len() {
                    let (t2, _) = jump_target(chain[n - 1]);
                    if t2 == 0 {
                        break;
                    }
                    chain[n] = t2;
                    n += 1;
                }
                break;
            }
        }
    }
    let owner = chain[..n].iter().rev().find_map(|&a| mod_of(a).filter(|m| !m.name.as_str().starts_with("anon@")));
    if let Some(o) = &owner {
        for m in chain[..n].iter().filter_map(|&a| mod_of(a)).filter(|m| m.name.as_str().starts_with("anon@")) {
            crate::addr::note_anon_owner(m.base, o.name.as_str());
        }
    }
    let mut buf = [0u8; 2048];
    let mut e = jsonl::begin(&mut buf, "patch");
    e.str("module", module)
        .hex("offset", offset as u64)
        .int("len", len as u64)
        .bool("restored", restored)
        .frames("chain", &chain[..n])
        .str("owner", owner.as_ref().map_or("", |m| m.name.as_str()));
    if let Some(r) = crate::sdk::hook_owner(at) {
        e.str("registered_owner", r.owner).str("registered_purpose", r.purpose);
    }
    e.emit();
}

const MAX_PATCH_LINES: usize = 300;

fn scan_watch(w: &mut Watch, lines: &mut usize) {
    let mut cur = [0u8; 0x1000];
    let b = w.base;
    for s in &mut w.sections {
        let mut changed = 0u64;
        for off in (0..s.size as usize).step_by(0x1000) {
            let n = (s.size as usize - off).min(0x1000);
            if !read_self(b + s.rva as usize + off, &mut cur[..n]) || cur[..n] == s.last[off..off + n] {
                continue;
            }
            // Ranges that changed since the last scan, merging gaps of up to 8 bytes.
            let mut i = 0;
            while i < n {
                if cur[i] == s.last[off + i] {
                    i += 1;
                    continue;
                }
                let (start, mut end, mut gap) = (i, i + 1, 0);
                for j in i + 1..n {
                    if cur[j] != s.last[off + j] {
                        end = j + 1;
                        gap = 0;
                    } else {
                        gap += 1;
                        if gap > 8 {
                            break;
                        }
                    }
                }
                i = end;
                changed += (end - start) as u64;
                if *lines >= MAX_PATCH_LINES {
                    continue;
                }
                *lines += 1;
                let restored = cur[start..end] == s.orig[off + start..off + end];
                let at = b + s.rva as usize + off + start;
                let mut buf = [0u8; 1024];
                let mut sb = Sb::new(&mut buf);
                wr!(sb, "{} {}+0x{:X}", if restored { "RESTORED" } else { "PATCH" }, w.name, at - b);
                if w.from_disk
                    && let Some(e) = nearest_export(b, at)
                {
                    wr!(sb, " ({e})");
                }
                wr!(sb, " len={}", end - start);
                if !restored {
                    let show = (end - start).min(16);
                    wr!(sb, " orig=");
                    s.orig[off + start..off + start + show].iter().for_each(|x| wr!(sb, "{x:02X}"));
                    wr!(sb, " new=");
                    cur[start..start + show].iter().for_each(|x| wr!(sb, "{x:02X}"));
                    describe_hook(&mut sb, at);
                }
                log::block(sb.bytes());
                emit_patch(&w.name, at - b, end - start, restored, at);
            }
            s.last[off..off + n].copy_from_slice(&cur[..n]);
        }
        if changed > 0 {
            log!("  {} {}: {changed} bytes changed since previous scan", w.name, s.name);
        }
    }
}

/// Worker: one scan of every watched module.
pub fn scan_all() {
    let mut lines = 0;
    for w in watches().iter_mut() {
        if !w.tried {
            let m = unsafe { GetModuleHandleW(w.name_w.as_ptr()) };
            if m.is_null() {
                continue;
            }
            w.tried = true;
            w.base = m as usize;
            let t0 = clock::now_ms();
            w.ok = build_disk_image(w);
            log!(
                "watch {} @{:X}: {} ({:.0} ms)",
                w.name,
                w.base,
                if w.ok { "reference built from disk" } else { "could not build reference" },
                clock::now_ms() - t0
            );
        }
        // Skip modules that were unloaded or reloaded elsewhere.
        if w.ok && (!w.from_disk || unsafe { GetModuleHandleW(w.name_w.as_ptr()) } as usize == w.base) {
            scan_watch(w, &mut lines);
        }
    }
    if lines >= MAX_PATCH_LINES {
        log!("  (patch report truncated at {MAX_PATCH_LINES} lines this scan)");
    }
}

/// Worker-thread-only: IAT values seen at the previous scan.
static IAT_PREV: Racy<Vec<usize>> = Racy::new(Vec::new());

/// Logs exe import-table entries that resolve outside system DLLs: at the first call all of them, afterwards only
/// entries that changed.
pub fn scan_exe_iat(first: bool) {
    if !cfg().iat_watch {
        return;
    }
    let base = unsafe { GetModuleHandleW(core::ptr::null()) } as usize;
    let Some(pe) = (unsafe { Pe::mapped(base) }) else { return };
    let (dir, _) = pe.dir(DIR_IMPORT);
    if dir == 0 {
        return;
    }
    let prev = unsafe { &mut *IAT_PREV.get() };
    let (mut idx, mut foreign) = (0usize, 0);
    let mut d = dir as usize;
    while let (Some(oft), Some(name), Some(ft)) = (pe.u32(d), pe.u32(d + 12), pe.u32(d + 16)) {
        if name == 0 {
            break;
        }
        let dll = pe.cstr(name as usize).unwrap_or("?");
        for k in 0.. {
            let slot = base + ft as usize + k * 8;
            if !readable(slot, 8) {
                break;
            }
            let v = unsafe { *(slot as *const usize) };
            if v == 0 {
                break;
            }
            let changed = prev.get(idx).is_some_and(|&p| p != v);
            if first {
                prev.push(v);
            } else if let Some(p) = prev.get_mut(idx) {
                *p = v;
            }
            idx += 1;
            if !(first || changed) || mod_of(v).is_some_and(|m| m.system) {
                continue;
            }
            let mut func = crate::text::FixedStr::<128>::new();
            match pe.u64(oft as usize + k * 8) {
                Some(t) if oft != 0 && t & (1 << 63) != 0 => wr!(func, "#{}", t & 0xFFFF),
                Some(t) if oft != 0 => wr!(func, "{}", pe.cstr(t as usize + 2).unwrap_or("?")),
                _ => wr!(func, "?"),
            }
            log!("IAT exe {dll}!{func} -> {}{}", fmt_addr(v), if first { "" } else { " (changed)" });
            let mut buf = [0u8; 1024];
            jsonl::begin(&mut buf, "iat").str("dll", dll).str("function", func).addr("target", v).bool("changed", !first).emit();
            foreign += 1;
        }
        d += 20;
    }
    if first {
        log!("IAT exe: {idx} entries, {foreign} resolve outside system DLLs");
    }
}
