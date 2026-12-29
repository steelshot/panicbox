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

//! Inline detours for the opt-in dev features (protection watch, watched calls). Only ever installed when the INI asks
//! for them.
//!
//! The target's first instructions (at least 5 bytes) are replaced by a `jmp rel32` to a relay page allocated within
//! ±1.5 GiB; the relay jumps to the hook. The stolen instructions are re-encoded (RIP-relative operands and branches
//! fixed up) into a trampoline on the same page, followed by a jump back, and the hook calls the original through it.
//! Other threads are suspended while the bytes change, and the patch is retried if one of them is executing them.

use crate::mem::read_self;
use core::sync::atomic::{
    AtomicU32, AtomicUsize,
    Ordering::{Relaxed, Release},
};
use iced_x86::{BlockEncoder, BlockEncoderOptions, Decoder, DecoderOptions, FlowControl, InstructionBlock};
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::System::Diagnostics::Debug::{CONTEXT_CONTROL_AMD64, FlushInstructionCache, GetThreadContext};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next,
};
use windows_sys::Win32::System::Memory::{
    MEM_COMMIT, MEM_FREE, MEM_RESERVE, PAGE_EXECUTE_READ, PAGE_EXECUTE_READWRITE, PAGE_READWRITE, VirtualAlloc, VirtualProtect,
};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, GetCurrentProcessId, GetCurrentThreadId, OpenThread, ResumeThread, Sleep, SuspendThread, THREAD_GET_CONTEXT,
    THREAD_SUSPEND_RESUME, TLS_OUT_OF_INDEXES, TlsAlloc, TlsGetValue, TlsSetValue,
};

// ---------------------------------------------------------------- re-entrancy guard

static GUARD: AtomicU32 = AtomicU32::new(TLS_OUT_OF_INDEXES);

/// Allocates the TLS slot shared by every hook. Runs during attach, before any hook is installed.
pub fn init() {
    GUARD.store(unsafe { TlsAlloc() }, Relaxed);
}

/// Set while Panicbox itself is calling a hooked function, or a hook is already logging on this thread. Hooks only
/// call the original then.
pub fn guarded() -> bool {
    let t = GUARD.load(Relaxed);
    t == TLS_OUT_OF_INDEXES || !unsafe { TlsGetValue(t) }.is_null()
}

/// Marks the current thread as inside Panicbox until the returned value is dropped. Nests.
pub fn enter() -> Guard {
    let t = GUARD.load(Relaxed);
    let prev = if t == TLS_OUT_OF_INDEXES { 0 } else { (unsafe { TlsGetValue(t) }) as usize };
    if t != TLS_OUT_OF_INDEXES {
        unsafe { TlsSetValue(t, 1 as _) };
    }
    Guard(prev)
}

pub struct Guard(usize);

impl Drop for Guard {
    fn drop(&mut self) {
        let t = GUARD.load(Relaxed);
        if t != TLS_OUT_OF_INDEXES {
            unsafe { TlsSetValue(t, self.0 as _) };
        }
    }
}

// ---------------------------------------------------------------- installation

const ABS_JMP_LEN: usize = 14;
const RELAY_OFFSET: usize = 0;
const TRAMPOLINE_OFFSET: usize = 16;
const PAGE: usize = 4096;
const REACH: usize = 0x6000_0000;
const GRANULARITY: usize = 0x1_0000;

fn abs_jmp(to: usize) -> [u8; ABS_JMP_LEN] {
    let mut j = [0xFF, 0x25, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
    j[6..].copy_from_slice(&(to as u64).to_le_bytes());
    j
}

fn is_free(a: usize) -> bool {
    crate::mem::query_any(a).is_some_and(|m| m.State == MEM_FREE)
}

/// A read-write page within `REACH` of `near`, so a `jmp rel32` and RIP-relative operands reach it.
fn alloc_near(near: usize) -> Option<usize> {
    let start = near & !(GRANULARITY - 1);
    let try_at = |a: usize| -> Option<usize> {
        if !is_free(a) {
            return None;
        }
        let p = unsafe { VirtualAlloc(a as *const _, PAGE, MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE) } as usize;
        (p != 0).then_some(p)
    };
    let mut a = start.saturating_sub(GRANULARITY);
    while a > GRANULARITY && start - a < REACH {
        if let Some(p) = try_at(a) {
            return Some(p);
        }
        a -= GRANULARITY;
    }
    let mut a = start + GRANULARITY;
    while a - start < REACH && a < 0x7FFF_FFFF_0000 {
        if let Some(p) = try_at(a) {
            return Some(p);
        }
        a += GRANULARITY;
    }
    None
}

/// Runs `patch` with every other thread of the process suspended. Returns false, without patching, if a thread keeps
/// executing inside `[lo, hi)`. Nothing in between allocates: a suspended thread may hold the heap lock.
fn with_threads_suspended(lo: usize, hi: usize, patch: impl Fn()) -> bool {
    const MAX: usize = 2048;
    let me = unsafe { GetCurrentThreadId() };
    let pid = unsafe { GetCurrentProcessId() };
    for _attempt in 0..50 {
        let mut handles: [HANDLE; MAX] = [core::ptr::null_mut(); MAX];
        let mut n = 0;
        let snap = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0) };
        if snap == INVALID_HANDLE_VALUE {
            return false;
        }
        unsafe {
            let mut te: THREADENTRY32 = core::mem::zeroed();
            te.dwSize = size_of::<THREADENTRY32>() as u32;
            let mut ok = Thread32First(snap, &mut te);
            while ok != 0 && n < MAX {
                if te.th32OwnerProcessID == pid && te.th32ThreadID != me {
                    let h = OpenThread(THREAD_SUSPEND_RESUME | THREAD_GET_CONTEXT, 0, te.th32ThreadID);
                    if !h.is_null() {
                        if SuspendThread(h) != u32::MAX {
                            handles[n] = h;
                            n += 1;
                        } else {
                            CloseHandle(h);
                        }
                    }
                }
                ok = Thread32Next(snap, &mut te);
            }
            CloseHandle(snap);
        }
        let busy = handles[..n].iter().any(|&h| {
            let mut c = crate::stack::AlignedContext::zeroed();
            c.0.ContextFlags = CONTEXT_CONTROL_AMD64;
            unsafe { GetThreadContext(h, &mut c.0) != 0 && (c.0.Rip as usize) >= lo && (c.0.Rip as usize) < hi }
        });
        if !busy {
            patch();
        }
        for &h in &handles[..n] {
            unsafe {
                ResumeThread(h);
                CloseHandle(h);
            }
        }
        if !busy {
            return true;
        }
        unsafe { Sleep(1) };
    }
    false
}

/// Detours `target` to `hook`. `orig` receives the address to call the original through before the patch goes live:
/// the hook can run during the final `VirtualProtect`, which may itself be the detoured function.
pub fn install(target: usize, hook: usize, orig: &AtomicUsize) -> Result<(), &'static str> {
    let _g = enter();
    if target == 0 {
        return Err("function not found");
    }
    let mut code = [0u8; 64];
    if !read_self(target, &mut code) {
        return Err("target not readable");
    }
    let mut dec = Decoder::with_ip(64, &code, target as u64, DecoderOptions::NONE);
    let mut instrs = Vec::new();
    let mut stolen = 0usize;
    while stolen < 5 {
        let ins = dec.decode();
        if ins.is_invalid() {
            return Err("could not decode the function start");
        }
        let last = stolen + ins.len() >= 5;
        match ins.flow_control() {
            FlowControl::Next | FlowControl::ConditionalBranch | FlowControl::Call | FlowControl::IndirectCall => {}
            // A jump or return may only end the stolen bytes (for example when another tool already hooked it).
            FlowControl::UnconditionalBranch | FlowControl::IndirectBranch | FlowControl::Return if last => {}
            _ => return Err("function too short to detour"),
        }
        stolen += ins.len();
        instrs.push(ins);
    }
    let page = alloc_near(target).ok_or("no free memory near the function")?;
    let tramp = page + TRAMPOLINE_OFFSET;
    let encoded = BlockEncoder::encode(64, InstructionBlock::new(&instrs, tramp as u64), BlockEncoderOptions::NONE)
        .map_err(|_| "could not relocate the function start")?
        .code_buffer;
    if TRAMPOLINE_OFFSET + encoded.len() + ABS_JMP_LEN > PAGE {
        return Err("relocated code too large");
    }
    unsafe {
        let p = page as *mut u8;
        core::ptr::copy_nonoverlapping(abs_jmp(hook).as_ptr(), p.add(RELAY_OFFSET), ABS_JMP_LEN);
        core::ptr::copy_nonoverlapping(encoded.as_ptr(), p.add(TRAMPOLINE_OFFSET), encoded.len());
        core::ptr::copy_nonoverlapping(abs_jmp(target + stolen).as_ptr(), p.add(TRAMPOLINE_OFFSET + encoded.len()), ABS_JMP_LEN);
        let mut old = 0;
        VirtualProtect(p.cast(), PAGE, PAGE_EXECUTE_READ, &mut old);
        FlushInstructionCache(GetCurrentProcess(), p.cast(), PAGE);
    }
    let mut patch = [0x90u8; 16];
    patch[0] = 0xE9;
    let rel = (page + RELAY_OFFSET) as isize - (target as isize + 5);
    patch[1..5].copy_from_slice(&(rel as i32).to_le_bytes());
    let mut old = 0;
    if unsafe { VirtualProtect(target as *const _, stolen, PAGE_EXECUTE_READWRITE, &mut old) } == 0 {
        return Err("could not make the function writable");
    }
    orig.store(tramp, Release);
    let done = with_threads_suspended(target, target + stolen, || unsafe {
        core::ptr::copy_nonoverlapping(patch.as_ptr(), target as *mut u8, stolen);
    });
    unsafe {
        VirtualProtect(target as *const _, stolen, old, &mut old);
        FlushInstructionCache(GetCurrentProcess(), target as *const _, stolen);
    }
    if done { Ok(()) } else { Err("a thread kept executing the function start") }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[inline(never)]
    extern "system" fn add(a: u64, b: u64) -> u64 {
        std::hint::black_box(a).wrapping_mul(3).wrapping_add(std::hint::black_box(b))
    }

    static ORIG: AtomicUsize = AtomicUsize::new(0);

    extern "system" fn hooked(a: u64, b: u64) -> u64 {
        let orig = unsafe { core::mem::transmute::<usize, extern "system" fn(u64, u64) -> u64>(ORIG.load(Relaxed)) };
        orig(a, b) + 1000
    }

    #[test]
    fn detours_and_calls_through() {
        init();
        let f: extern "system" fn(u64, u64) -> u64 = std::hint::black_box(add);
        assert_eq!(f(2, 1), 7);
        install(add as *const () as usize, hooked as *const () as usize, &ORIG).unwrap();
        assert_eq!(f(2, 1), 1007);
    }
}
