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

//! Minimal synchronization primitives that never allocate, so they are usable from exception handlers and loader
//! callbacks.

use core::cell::UnsafeCell;
use windows_sys::Win32::System::Threading::{
    AcquireSRWLockExclusive, CRITICAL_SECTION, EnterCriticalSection, InitializeCriticalSection, LeaveCriticalSection,
    ReleaseSRWLockExclusive, SRWLOCK, SRWLOCK_INIT,
};

/// Global state whose access discipline is documented at each use site (single owning thread, or guarded by a lock).
pub struct Racy<T>(UnsafeCell<T>);

// SAFETY: every `Racy` static documents which thread owns it or which lock guards it.
unsafe impl<T> Sync for Racy<T> {}

impl<T> Racy<T> {
    pub const fn new(v: T) -> Self {
        Self(UnsafeCell::new(v))
    }

    pub const fn get(&self) -> *mut T {
        self.0.get()
    }
}

/// Re-entrant lock. Used for log output because an exception handler may log on a thread that is already logging.
pub struct CritSec(UnsafeCell<CRITICAL_SECTION>);

// SAFETY: CRITICAL_SECTION is designed for cross-thread use once initialized.
unsafe impl Sync for CritSec {}

impl CritSec {
    pub const fn new() -> Self {
        // SAFETY: an all-zero CRITICAL_SECTION is a valid placeholder until `init` runs.
        Self(UnsafeCell::new(unsafe { core::mem::zeroed() }))
    }

    /// Must run once, before any other thread can call `lock`.
    pub fn init(&self) {
        unsafe { InitializeCriticalSection(self.0.get()) }
    }

    pub fn lock(&self) -> CritSecGuard<'_> {
        unsafe { EnterCriticalSection(self.0.get()) };
        CritSecGuard(self)
    }
}

pub struct CritSecGuard<'a>(&'a CritSec);

impl Drop for CritSecGuard<'_> {
    fn drop(&mut self) {
        unsafe { LeaveCriticalSection(self.0.0.get()) }
    }
}

/// Non-re-entrant lock protecting a value; const-initialisable.
pub struct SrwCell<T> {
    lock: UnsafeCell<SRWLOCK>,
    value: UnsafeCell<T>,
}

// SAFETY: the value is only reachable through the exclusive lock.
unsafe impl<T: Send> Sync for SrwCell<T> {}

impl<T> SrwCell<T> {
    pub const fn new(v: T) -> Self {
        Self { lock: UnsafeCell::new(SRWLOCK_INIT), value: UnsafeCell::new(v) }
    }

    pub fn with<R>(&self, f: impl FnOnce(&mut T) -> R) -> R {
        unsafe {
            AcquireSRWLockExclusive(self.lock.get());
            let r = f(&mut *self.value.get());
            ReleaseSRWLockExclusive(self.lock.get());
            r
        }
    }
}
