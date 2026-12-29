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

//! `panicbox analyze`: reads a minidump and prints the exception, the faulting thread's stack and the loaded modules,
//! with names from the modules' export tables and, when a matching PDB is found, their debug symbols.
//!
//! Module code is read from the files on disk (a minidump normally has stacks but not code), so analysis works best on
//! the machine that wrote the dump. Stacks are unwound by `framehop` with the modules' x64 unwind data (`.pdata` and the
//! unwind info it points to, chained entries included) and the stack memory in the dump; where that fails (code outside
//! any module, such as hook trampolines), the rest of the stack is scanned for return addresses that follow a call
//! instruction, and those frames are marked as scanned.

use framehop::x86_64::{CacheX86_64, Reg, UnwindRegsX86_64, UnwinderX86_64};
use framehop::{FrameAddress, ModuleSectionInfo};
use minidump::{
    Minidump, MinidumpException, MinidumpMemoryList, MinidumpMiscInfo, MinidumpModule, MinidumpModuleList, MinidumpSystemInfo,
    MinidumpThreadList, Module,
};
use object::{Object, ObjectSection, SectionKind};
use pdb2::FallibleIterator;
use std::collections::HashMap;
use std::fmt::Write as _;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::Arc;

const STACK_SCAN_BYTES: u64 = 256 * 1024;
const MAX_FRAMES: usize = 32;
const MAX_FRAMES_OTHER: usize = 12;
/// Beyond this distance an export name says little about a mod's own code.
const MOD_EXPORT_REACH: u64 = 0x2000;

pub struct Options {
    pub dump: PathBuf,
    pub symbol_dirs: Vec<PathBuf>,
    pub all_threads: bool,
}

/// Code and names for one module, loaded on first use.
struct ModInfo {
    base: u64,
    size: u64,
    path: String,
    name: String,
    system: bool,
    /// The file's sections laid out at their RVAs; empty if the file could not be read.
    image: Arc<[u8]>,
    /// RVA ranges of the code sections.
    code: Vec<Range<u64>>,
    /// Exception directory (`RUNTIME_FUNCTION` table) as an RVA range.
    pdata: Range<u64>,
    /// Sorted `(rva, name)`.
    exports: Vec<(u64, String)>,
    /// Sorted `(rva, len, name)` from the PDB; empty without one.
    symbols: Vec<(u64, u64, String)>,
    pdb_note: String,
}

fn file_name(p: &str) -> &str {
    p.rsplit(['\\', '/']).next().unwrap_or(p)
}

fn is_system(p: &str) -> bool {
    let l = p.to_ascii_lowercase().replace('/', "\\");
    l.contains(":\\windows\\system32\\") || l.contains(":\\windows\\syswow64\\") || l.contains(":\\windows\\winsxs\\")
}

/// The module file as named in the dump, or with the same name in a symbol directory.
fn find_file(path: &str, dirs: &[PathBuf]) -> Option<PathBuf> {
    let p = PathBuf::from(path);
    if p.is_file() {
        return Some(p);
    }
    dirs.iter().map(|d| d.join(file_name(path))).find(|c| c.is_file())
}

fn load_pe(path: &Path, mi: &mut ModInfo) -> bool {
    let Ok(data) = std::fs::read(path) else { return false };
    let Ok(pe) = object::read::pe::PeFile64::parse(&*data) else { return false };
    let base = pe.relative_address_base();
    let mut image = Vec::new();
    for s in pe.sections() {
        let Ok(d) = s.data() else { continue };
        let rva = s.address() - base;
        // Sections beyond the module's mapped size in the dump would be a malformed or different file.
        if rva + d.len() as u64 > mi.size {
            continue;
        }
        let (start, end) = (rva as usize, rva as usize + d.len());
        if image.len() < end {
            image.resize(end, 0);
        }
        image[start..end].copy_from_slice(d);
        if s.kind() == SectionKind::Text {
            mi.code.push(rva..end as u64);
        }
    }
    mi.image = image.into();
    if let Some(d) = pe.data_directory(object::pe::IMAGE_DIRECTORY_ENTRY_EXCEPTION) {
        let (rva, size) = d.address_range();
        mi.pdata = u64::from(rva)..u64::from(rva) + u64::from(size);
    }
    let exports = &mut mi.exports;
    if let Ok(ex) = pe.exports() {
        exports.extend(ex.flatten().filter_map(|e| {
            let object::read::ExportTarget::Address { address } = e.target() else { return None };
            let name = match e.name() {
                object::read::NameOrOrdinal::Name(n) => String::from_utf8_lossy(n).into_owned(),
                object::read::NameOrOrdinal::Ordinal(o) => format!("#{o}"),
            };
            Some((address.checked_sub(base)?, name))
        }));
        exports.sort();
    }
    true
}

/// Public symbols and procedures of a PDB whose GUID matches the module's CodeView record.
fn load_pdb(path: &Path, want: &str) -> Result<Vec<(u64, u64, String)>, String> {
    let file = std::fs::File::open(path).map_err(|e| e.to_string())?;
    let mut pdb = pdb2::PDB::open(file).map_err(|e| e.to_string())?;
    let info = pdb.pdb_information().map_err(|e| e.to_string())?;
    let guid = info.guid.to_string().to_ascii_uppercase();
    if !want.is_empty() && guid != want {
        return Err(format!("{} does not match the module (GUID {guid}, module wants {want})", path.display()));
    }
    let map = pdb.address_map().map_err(|e| e.to_string())?;
    let mut out = Vec::new();
    let globals = pdb.global_symbols().map_err(|e| e.to_string())?;
    let mut it = globals.iter();
    while let Ok(Some(sym)) = it.next() {
        if let Ok(pdb2::SymbolData::Public(p)) = sym.parse()
            && p.function
            && let Some(rva) = p.offset.to_rva(&map)
        {
            out.push((u64::from(rva.0), 0, p.name.to_string().into_owned()));
        }
    }
    let dbi = pdb.debug_information().map_err(|e| e.to_string())?;
    let mut modules = dbi.modules().map_err(|e| e.to_string())?;
    while let Ok(Some(m)) = modules.next() {
        let Ok(Some(mi)) = pdb.module_info(&m) else { continue };
        let Ok(mut syms) = mi.symbols() else { continue };
        while let Ok(Some(sym)) = syms.next() {
            if let Ok(pdb2::SymbolData::Procedure(p)) = sym.parse()
                && let Some(rva) = p.offset.to_rva(&map)
            {
                out.push((u64::from(rva.0), u64::from(p.len), p.name.to_string().into_owned()));
            }
        }
    }
    // Procedures (with lengths) sort after publics at the same address and win in lookups.
    out.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.cmp(&b.1)));
    Ok(out)
}

impl ModInfo {
    fn load(m: &MinidumpModule, dirs: &[PathBuf]) -> Self {
        let path = m.code_file().into_owned();
        let mut mi = ModInfo {
            base: m.base_address(),
            size: m.size(),
            name: file_name(&path).to_string(),
            system: is_system(&path),
            path,
            image: Arc::from([]),
            code: Vec::new(),
            pdata: 0..0,
            exports: Vec::new(),
            symbols: Vec::new(),
            pdb_note: String::new(),
        };
        match find_file(&mi.path, dirs) {
            Some(f) => {
                if !load_pe(&f, &mut mi) {
                    mi.pdb_note = format!("{} could not be read as a 64-bit PE file", f.display());
                }
            }
            None => mi.pdb_note = "module file not found; frames are not verified".into(),
        }
        if !mi.system
            && let Some(pdb_path) = m.debug_file()
        {
            let want = m.debug_identifier().map(|d| d.uuid().to_string().to_ascii_uppercase()).unwrap_or_default();
            let mut candidates = vec![PathBuf::from(pdb_path.as_ref())];
            if let Some(f) = find_file(&mi.path, dirs) {
                candidates.push(f.with_file_name(file_name(&pdb_path)));
            }
            candidates.extend(dirs.iter().map(|d| d.join(file_name(&pdb_path))));
            match candidates.iter().find(|c| c.is_file()) {
                Some(c) => match load_pdb(c, &want) {
                    Ok(s) => {
                        mi.pdb_note = format!("symbols: {} ({} functions)", c.display(), s.len());
                        mi.symbols = s;
                    }
                    Err(e) => mi.pdb_note = format!("PDB not used: {e}"),
                },
                None if mi.pdb_note.is_empty() => mi.pdb_note = format!("no PDB ({} not found)", file_name(&pdb_path)),
                None => {}
            }
        }
        mi
    }

    fn code_at(&self, rva: u64, len: u64) -> Option<&[u8]> {
        let end = rva.checked_add(len)?;
        self.code.iter().find(|r| r.start <= rva && end <= r.end)?;
        self.image.get(rva as usize..end as usize)
    }

    /// The module for `framehop`, if its file was read.
    fn unwind_module(&self) -> Option<framehop::Module<Arc<[u8]>>> {
        if self.image.is_empty() {
            return None;
        }
        let pdata = self.image.get(self.pdata.start as usize..self.pdata.end as usize).unwrap_or_default();
        let sections = ImageSections { image: self.image.clone(), pdata: Some(pdata.into()) };
        Some(framehop::Module::new(self.name.clone(), self.base..self.base + self.size, self.base, sections))
    }

    /// Whether `rva` follows a call instruction: direct `E8 rel32`, or indirect `FF /2` with any ModRM form.
    fn after_call(&self, rva: u64) -> bool {
        if rva >= 5 && self.code_at(rva - 5, 5).is_some_and(|b| b[0] == 0xE8) {
            return true;
        }
        (2..=7u64).any(|len| {
            let Some(b) = rva.checked_sub(len).and_then(|r| self.code_at(r, len)) else { return false };
            let modrm = b[1];
            if b[0] != 0xFF || (modrm >> 3) & 7 != 2 {
                return false;
            }
            let (md, rm) = (modrm >> 6, modrm & 7);
            let sib = u64::from(md != 3 && rm == 4);
            let disp = match md {
                0 if rm == 5 => 4,
                0 if rm == 4 => b.get(2).map_or(0, |s| if s & 7 == 5 { 4 } else { 0 }),
                1 => 1,
                2 => 4,
                _ => 0,
            };
            2 + sib + disp == len
        })
    }

    fn name_for(&self, rva: u64) -> Option<String> {
        let i = self.symbols.partition_point(|s| s.0 <= rva);
        if i > 0 {
            let (start, len, name) = &self.symbols[i - 1];
            if *len == 0 || rva < start + len {
                return Some(format!("{name}+0x{:X}", rva - start));
            }
        }
        let i = self.exports.partition_point(|e| e.0 <= rva);
        if i > 0 {
            let (start, name) = &self.exports[i - 1];
            if self.system || rva - start <= MOD_EXPORT_REACH {
                return Some(format!("near {name}+0x{:X}", rva - start));
            }
        }
        None
    }
}

/// Section data for `framehop`, addressed by RVA. The whole image stands in for `.xdata` and `.text`, as unwind info is
/// not always in `.xdata` (MSVC puts it in `.rdata`) and `.pdata` is taken from the exception directory.
struct ImageSections {
    image: Arc<[u8]>,
    pdata: Option<Arc<[u8]>>,
}

impl ModuleSectionInfo<Arc<[u8]>> for ImageSections {
    fn base_svma(&self) -> u64 {
        0
    }

    fn section_svma_range(&mut self, name: &[u8]) -> Option<Range<u64>> {
        matches!(name, b".xdata" | b".text").then(|| 0..self.image.len() as u64)
    }

    fn section_data(&mut self, name: &[u8]) -> Option<Arc<[u8]>> {
        match name {
            b".pdata" => self.pdata.take(),
            b".xdata" | b".text" => Some(self.image.clone()),
            _ => None,
        }
    }
}

struct Analyzer {
    modules: Vec<ModInfo>,
    unwinder: UnwinderX86_64<Arc<[u8]>>,
}

impl Analyzer {
    fn new(modules: Vec<ModInfo>) -> Self {
        let mut unwinder = UnwinderX86_64::new();
        for m in modules.iter().filter_map(ModInfo::unwind_module) {
            unwinder.add_module(m);
        }
        Self { modules, unwinder }
    }

    fn module(&self, a: u64) -> Option<&ModInfo> {
        self.modules.iter().find(|m| a >= m.base && a < m.base + m.size)
    }

    fn fmt(&self, a: u64) -> String {
        match self.module(a) {
            Some(m) => match m.name_for(a - m.base) {
                Some(n) => format!("{}+0x{:X}  ({n})", m.name, a - m.base),
                None => format!("{}+0x{:X}", m.name, a - m.base),
            },
            None => format!("0x{a:X}"),
        }
    }

    /// Return-address candidates on the stack from `rsp` up: values that point just after a call instruction.
    fn scan(&self, rsp: u64, mem: &MinidumpMemoryList<'_>, frames: &mut Vec<(u64, Frame)>, max: usize) {
        let Some(region) = mem.memory_at_address(rsp) else { return };
        let end = (region.base_address + region.size).min(rsp + STACK_SCAN_BYTES);
        let mut at = rsp & !7;
        while at + 8 <= end && frames.len() < max {
            if let Some(v) = region.get_memory_at_address::<u64>(at)
                && let Some(m) = self.module(v)
                && m.after_call(v - m.base)
            {
                frames.push((v, Frame::Scanned));
            }
            at += 8;
        }
    }

    /// Unwinds from the context; continues by scanning when unwinding stops early.
    fn walk(
        &self,
        ctx: &minidump::MinidumpContext,
        mem: &MinidumpMemoryList<'_>,
        cache: &mut CacheX86_64,
        max: usize,
    ) -> Vec<(u64, Frame)> {
        const REGS: [(Reg, &str); 16] = [
            (Reg::RAX, "rax"),
            (Reg::RCX, "rcx"),
            (Reg::RDX, "rdx"),
            (Reg::RBX, "rbx"),
            (Reg::RSP, "rsp"),
            (Reg::RBP, "rbp"),
            (Reg::RSI, "rsi"),
            (Reg::RDI, "rdi"),
            (Reg::R8, "r8"),
            (Reg::R9, "r9"),
            (Reg::R10, "r10"),
            (Reg::R11, "r11"),
            (Reg::R12, "r12"),
            (Reg::R13, "r13"),
            (Reg::R14, "r14"),
            (Reg::R15, "r15"),
        ];
        let ip = ctx.get_instruction_pointer();
        let mut regs = UnwindRegsX86_64::new(ip, 0, 0);
        // All of them: unwind info may name any register as the frame pointer.
        for (r, n) in REGS {
            regs.set(r, ctx.get_register(n).unwrap_or(0));
        }
        let mut read = |a: u64| mem.memory_at_address(a).and_then(|m| m.get_memory_at_address::<u64>(a)).ok_or(());
        let mut frames = vec![(ip, Frame::Context)];
        let mut at = FrameAddress::from_instruction_pointer(ip);
        while frames.len() < max {
            let rsp = regs.sp();
            let next = match self.module(at.address()) {
                // A faulting call to a bad address (null function pointer): the return address was just pushed.
                None if frames.len() == 1 => read(rsp).ok().and_then(|ra| {
                    regs.set_sp(rsp + 8);
                    FrameAddress::from_return_address(ra)
                }),
                Some(m) if !m.image.is_empty() => self.unwinder.unwind_frame(at, &mut regs, cache, &mut read).ok().flatten(),
                _ => None,
            };
            let Some(next) = next.filter(|_| regs.sp() > rsp) else {
                self.scan(rsp + 8, mem, &mut frames, max);
                break;
            };
            at = next;
            frames.push((at.address(), Frame::Unwound));
            if self.module(at.address()).is_none() {
                // Code outside any module (a hook trampoline, generated code): no unwind data to continue with.
                self.scan(regs.sp(), mem, &mut frames, max);
                break;
            }
        }
        frames
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Frame {
    Context,
    Unwound,
    Scanned,
}
fn exception_name(code: u32) -> &'static str {
    match code {
        0xC000_0005 => "ACCESS_VIOLATION",
        0xC000_001D => "ILLEGAL_INSTRUCTION",
        0xC000_0094 => "INTEGER_DIVIDE_BY_ZERO",
        0xC000_00FD => "STACK_OVERFLOW",
        0xC000_0409 => "STACK_BUFFER_OVERRUN (fail fast)",
        0xC000_0374 => "HEAP_CORRUPTION",
        0x8000_0003 => "BREAKPOINT",
        0xE06D_7363 => "C++ exception (MSVC)",
        0xC000_0420 => "ASSERTION_FAILURE",
        0xC000_0602 => "FAIL_FAST",
        _ => "exception",
    }
}

pub fn analyze(opt: &Options) -> Result<String, String> {
    let dump = Minidump::read_path(&opt.dump).map_err(|e| format!("{}: {e}", opt.dump.display()))?;
    let sys: MinidumpSystemInfo = dump.get_stream().map_err(|e| format!("no system info: {e}"))?;
    let misc: Option<MinidumpMiscInfo> = dump.get_stream().ok();
    let mods: MinidumpModuleList = dump.get_stream().map_err(|e| format!("no module list: {e}"))?;
    let threads: MinidumpThreadList = dump.get_stream().map_err(|e| format!("no thread list: {e}"))?;
    let mem: MinidumpMemoryList = dump.get_stream().unwrap_or_default();
    let exc: Option<MinidumpException> = dump.get_stream().ok();
    let mut dirs = opt.symbol_dirs.clone();
    if let Some(d) = opt.dump.parent() {
        dirs.push(d.to_path_buf());
        // Dumps are written to `<game>\Panicbox\dumps`.
        if let Some(game) = d.ancestors().nth(2) {
            dirs.push(game.to_path_buf());
        }
    }
    let az = Analyzer::new(mods.iter().map(|m| ModInfo::load(m, &dirs)).collect());
    let mut cache = CacheX86_64::new();

    let mut out = String::new();
    let _ = writeln!(out, "Dump: {}", opt.dump.display());
    let crash_tid = exc.as_ref().map(|e| e.thread_id);
    if let Some(e) = &exc {
        let r = &e.raw.exception_record;
        let _ =
            write!(out, "Exception: {} (0x{:08X}) at {}", exception_name(r.exception_code), r.exception_code, az.fmt(r.exception_address));
        if r.exception_code == 0xC000_0005 && r.number_parameters >= 2 {
            let op = match r.exception_information[0] {
                0 => "read",
                1 => "write",
                8 => "execute",
                _ => "access",
            };
            let _ = write!(out, " [{op} 0x{:X}]", r.exception_information[1]);
        }
        let _ = writeln!(out, "\nThread: {}", e.thread_id);
    } else {
        let _ = writeln!(out, "No exception record (a hang or on-demand dump): every thread is listed.");
    }

    let mut by_tid: HashMap<u32, usize> = HashMap::new();
    for (i, t) in threads.threads.iter().enumerate() {
        by_tid.insert(t.raw.thread_id, i);
    }
    let mut order: Vec<usize> = (0..threads.threads.len()).collect();
    if let Some(i) = crash_tid.and_then(|t| by_tid.get(&t)) {
        order.retain(|j| j != i);
        order.insert(0, *i);
    }
    for (n, &i) in order.iter().enumerate() {
        let t = &threads.threads[i];
        let is_crash = Some(t.raw.thread_id) == crash_tid;
        if crash_tid.is_some() && !is_crash && !opt.all_threads {
            break;
        }
        // The exception context is the faulting state; the thread context is inside the dump writer's handler.
        let ctx = if is_crash { exc.as_ref().and_then(|e| e.context(&sys, misc.as_ref())) } else { None }
            .or_else(|| t.context(&sys, misc.as_ref()));
        let Some(ctx) = ctx else { continue };
        let max = if is_crash || n == 0 { MAX_FRAMES } else { MAX_FRAMES_OTHER };
        let _ = writeln!(out, "\n== Thread {}{} ==", t.raw.thread_id, if is_crash { " (crashed)" } else { "" });
        for (k, (a, kind)) in az.walk(&ctx, &mem, &mut cache, max).iter().enumerate() {
            let _ = writeln!(out, "  #{k:02} {}{}", az.fmt(*a), if *kind == Frame::Scanned { "  [scanned]" } else { "" });
        }
    }

    let _ = writeln!(out, "\n== Modules (non-system) ==");
    for m in az.modules.iter().filter(|m| !m.system) {
        let _ = writeln!(out, "  {:016X} {:>9X} {}", m.base, m.size, m.path);
        if !m.pdb_note.is_empty() {
            let _ = writeln!(out, "      {}", m.pdb_note);
        }
    }
    let n_sys = az.modules.iter().filter(|m| m.system).count();
    let _ = writeln!(out, "  (+{n_sys} system modules)");
    let _ = writeln!(out, "\nFrames marked [scanned] were found by scanning the stack and may be stale return addresses.");
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn module_with(code: &[u8]) -> ModInfo {
        let text = 0x1000..0x1000 + code.len() as u64;
        ModInfo {
            base: 0,
            size: 0x2000,
            path: String::new(),
            name: "m.dll".into(),
            system: false,
            image: [vec![0; 0x1000], code.to_vec()].concat().into(),
            code: vec![text],
            pdata: 0..0,
            exports: Vec::new(),
            symbols: Vec::new(),
            pdb_note: String::new(),
        }
    }

    #[test]
    fn recognises_call_forms() {
        let cases: &[&[u8]] = &[
            &[0xE8, 1, 2, 3, 4],       // call rel32
            &[0xFF, 0xD0],             // call rax
            &[0x41, 0xFF, 0xD3],       // call r11
            &[0xFF, 0x15, 1, 2, 3, 4], // call [rip+disp32]
            &[0xFF, 0x50, 0x08],       // call [rax+8]
            &[0xFF, 0x54, 0x24, 0x08], // call [rsp+8]
            &[0xFF, 0x90, 1, 2, 3, 4], // call [rax+disp32]
        ];
        for c in cases {
            let mut code = vec![0x90u8; 8];
            code.extend_from_slice(c);
            let m = module_with(&code);
            assert!(m.after_call(0x1000 + code.len() as u64), "{c:02X?}");
        }
        let m = module_with(&[0x90; 16]);
        assert!(!m.after_call(0x1008));
        // jmp rax (FF /4) is not a call.
        assert!(!module_with(&[0x90, 0x90, 0x90, 0x90, 0x90, 0x90, 0xFF, 0xE0]).after_call(0x1008));
    }
}
