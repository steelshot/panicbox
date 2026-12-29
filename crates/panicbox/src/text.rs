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

//! Allocation-free text building. Everything that can run inside an exception handler formats into these.

use core::fmt;

fn append(buf: &mut [u8], n: &mut usize, s: &str) {
    let room = buf.len().saturating_sub(*n);
    let mut take = s.len().min(room);
    while take > 0 && !s.is_char_boundary(take) {
        take -= 1;
    }
    buf[*n..*n + take].copy_from_slice(&s.as_bytes()[..take]);
    *n += take;
}

/// Truncating writer over a borrowed buffer.
pub struct Sb<'a> {
    buf: &'a mut [u8],
    n: usize,
}

impl<'a> Sb<'a> {
    pub fn new(buf: &'a mut [u8]) -> Self {
        Self { buf, n: 0 }
    }

    pub fn bytes(&self) -> &[u8] {
        &self.buf[..self.n]
    }

    pub fn len(&self) -> usize {
        self.n
    }

    /// Bytes still free; 0 means the content may have been truncated.
    pub fn room(&self) -> usize {
        self.buf.len() - self.n
    }

    pub fn is_empty(&self) -> bool {
        self.n == 0
    }
}

impl fmt::Write for Sb<'_> {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        append(self.buf, &mut self.n, s);
        Ok(())
    }
}

/// Truncating fixed-capacity string.
#[derive(Clone, Copy)]
pub struct FixedStr<const N: usize> {
    buf: [u8; N],
    n: usize,
}

impl<const N: usize> FixedStr<N> {
    pub const fn new() -> Self {
        Self { buf: [0; N], n: 0 }
    }

    pub fn as_str(&self) -> &str {
        // Only whole UTF-8 sequences are ever appended.
        core::str::from_utf8(&self.buf[..self.n]).unwrap_or("")
    }

    pub fn is_empty(&self) -> bool {
        self.n == 0
    }

    pub fn truncate_at_last(&mut self, c: u8) {
        if let Some(p) = self.buf[..self.n].iter().rposition(|&b| b == c) {
            self.n = p;
        }
    }
}

impl<const N: usize> Default for FixedStr<N> {
    fn default() -> Self {
        Self::new()
    }
}

impl<const N: usize> fmt::Write for FixedStr<N> {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        append(&mut self.buf, &mut self.n, s);
        Ok(())
    }
}

impl<const N: usize> fmt::Display for FixedStr<N> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// `write!` that ignores the (infallible) result.
#[macro_export]
macro_rules! wr {
    ($dst:expr, $($arg:tt)*) => {{
        use ::core::fmt::Write as _;
        let _ = $dst.write_fmt(format_args!($($arg)*));
    }};
}

/// Displays a UTF-16 slice (up to the first NUL) without allocating.
pub struct Wide<'a>(pub &'a [u16]);

impl fmt::Display for Wide<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let end = self.0.iter().position(|&c| c == 0).unwrap_or(self.0.len());
        for c in char::decode_utf16(self.0[..end].iter().copied()) {
            fmt::Write::write_char(f, c.unwrap_or(char::REPLACEMENT_CHARACTER))?;
        }
        Ok(())
    }
}

/// Length up to the first NUL.
pub fn wlen(w: &[u16]) -> usize {
    w.iter().position(|&c| c == 0).unwrap_or(w.len())
}

fn fold(c: u16) -> u16 {
    if (u16::from(b'A')..=u16::from(b'Z')).contains(&c) { c + 32 } else { c }
}

/// ASCII-case-insensitive comparison of a UTF-16 name with a UTF-8 name.
pub fn wide_eq_ignore_case(w: &[u16], s: &str) -> bool {
    let w = &w[..wlen(w)];
    let mut it = s.encode_utf16();
    for &c in w {
        match it.next() {
            Some(d) if fold(c) == fold(d) => {}
            _ => return false,
        }
    }
    it.next().is_none()
}

/// ASCII-case-insensitive prefix test on UTF-16 strings.
pub fn wide_starts_with_ignore_case(w: &[u16], prefix: &[u16]) -> bool {
    let p = &prefix[..wlen(prefix)];
    !p.is_empty() && w.len() >= p.len() && w.iter().zip(p).all(|(&a, &b)| fold(a) == fold(b))
}

pub fn wide_contains(w: &[u16], needle: &str) -> bool {
    let n: [u16; 32] = {
        let mut a = [0u16; 32];
        for (i, c) in needle.encode_utf16().take(32).enumerate() {
            a[i] = c;
        }
        a
    };
    let nl = needle.encode_utf16().count().min(32);
    nl > 0 && w[..wlen(w)].windows(nl).any(|win| win == &n[..nl])
}

/// The file-name part of a path.
pub fn wide_file_name(p: &[u16]) -> &[u16] {
    let p = &p[..wlen(p)];
    match p.iter().rposition(|&c| c == u16::from(b'\\') || c == u16::from(b'/')) {
        Some(i) => &p[i + 1..],
        None => p,
    }
}

/// Truncating, always NUL-terminated UTF-16 buffer for building Win32 paths without allocating.
pub struct FixedWide<const N: usize> {
    pub buf: [u16; N],
    n: usize,
}

impl<const N: usize> FixedWide<N> {
    pub const fn new() -> Self {
        Self { buf: [0; N], n: 0 }
    }

    pub fn push_wide(&mut self, w: &[u16]) {
        for &c in &w[..wlen(w)] {
            if self.n + 1 >= N {
                break;
            }
            self.buf[self.n] = c;
            self.n += 1;
        }
        self.buf[self.n.min(N - 1)] = 0;
    }

    pub fn as_ptr(&self) -> *const u16 {
        self.buf.as_ptr()
    }
}

impl<const N: usize> Default for FixedWide<N> {
    fn default() -> Self {
        Self::new()
    }
}

impl<const N: usize> fmt::Write for FixedWide<N> {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        let mut tmp = [0u16; 2];
        for ch in s.chars() {
            let enc = ch.encode_utf16(&mut tmp);
            if self.n + enc.len() >= N {
                break;
            }
            self.buf[self.n..self.n + enc.len()].copy_from_slice(enc);
            self.n += enc.len();
        }
        self.buf[self.n.min(N - 1)] = 0;
        Ok(())
    }
}

/// NUL-terminated UTF-16 for passing to Win32 (allocates; not for hot paths).
pub fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(core::iter::once(0)).collect()
}

/// UTF-16 to `String` (allocates; not for hot paths).
pub fn from_wide(w: &[u16]) -> String {
    String::from_utf16_lossy(&w[..wlen(w)])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn truncates_on_char_boundary() {
        let mut s = FixedStr::<5>::new();
        wr!(s, "ab\u{e9}\u{e9}");
        assert_eq!(s.as_str(), "ab\u{e9}");
    }

    #[test]
    fn wide_helpers() {
        let w = to_wide("C:\\Games\\CrimsonDesert.exe");
        assert_eq!(from_wide(wide_file_name(&w)), "CrimsonDesert.exe");
        assert!(wide_eq_ignore_case(wide_file_name(&w), "crimsondesert.EXE"));
        assert!(!wide_eq_ignore_case(wide_file_name(&w), "crimsondesert"));
        assert!(wide_starts_with_ignore_case(&w, &to_wide("c:\\games")));
        assert!(wide_contains(&w, "Desert"));
    }
}
