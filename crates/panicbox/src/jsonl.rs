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

//! Machine-readable event stream, `Panicbox\events.jsonl`: one JSON object per line, written next to the text log. The
//! summary and report bundle are built from it after the game exits. The schema is documented in `docs/events.md`.
//!
//! Like the text log, building an event never allocates, so events can be emitted from exception handlers.

use crate::addr::fmt_addr;
use crate::clock::now_sec;
use crate::text::Sb;
use crate::{log, wr};
use core::fmt::{self, Display, Write};
use windows_sys::Win32::System::Threading::GetCurrentThreadId;

/// Writes through to an `Sb`, escaping for the inside of a JSON string.
struct Esc<'s, 'b>(&'s mut Sb<'b>);

impl Write for Esc<'_, '_> {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        let mut plain = 0;
        for (i, c) in s.char_indices() {
            let esc: Option<&str> = match c {
                '"' => Some("\\\""),
                '\\' => Some("\\\\"),
                '\n' => Some("\\n"),
                '\r' => Some("\\r"),
                '\t' => Some("\\t"),
                c if (c as u32) < 0x20 => None,
                _ => continue,
            };
            self.0.write_str(&s[plain..i])?;
            match esc {
                Some(e) => self.0.write_str(e)?,
                None => write!(self.0, "\\u{:04x}", c as u32)?,
            }
            plain = i + c.len_utf8();
        }
        self.0.write_str(&s[plain..])
    }
}

/// One event being built. Fields are appended in call order; `emit` closes and writes it.
pub struct Ev<'a> {
    sb: Sb<'a>,
    comma: bool,
}

/// Starts an event with the common fields `t` (seconds since plugin load), `tid` and `ev`.
pub fn begin<'a>(buf: &'a mut [u8], ev: &str) -> Ev<'a> {
    let mut sb = Sb::new(buf);
    wr!(sb, "{{\"t\":{:.3},\"tid\":{},\"ev\":\"{ev}\"", now_sec(), unsafe { GetCurrentThreadId() });
    Ev { sb, comma: true }
}

impl Ev<'_> {
    fn key(&mut self, k: &str) {
        if self.comma {
            wr!(self.sb, ",");
        }
        if !k.is_empty() {
            wr!(self.sb, "\"{k}\":");
        }
        self.comma = true;
    }

    /// String field (any `Display`, escaped).
    pub fn str(&mut self, k: &str, v: impl Display) -> &mut Self {
        self.key(k);
        wr!(self.sb, "\"");
        wr!(Esc(&mut self.sb), "{v}");
        wr!(self.sb, "\"");
        self
    }

    /// Integer field.
    pub fn int(&mut self, k: &str, v: impl Into<i128>) -> &mut Self {
        self.key(k);
        wr!(self.sb, "{}", v.into());
        self
    }

    /// Float field; non-finite values become `null`.
    pub fn num(&mut self, k: &str, v: f64) -> &mut Self {
        self.key(k);
        if v.is_finite() {
            wr!(self.sb, "{v:.3}");
        } else {
            wr!(self.sb, "null");
        }
        self
    }

    pub fn bool(&mut self, k: &str, v: bool) -> &mut Self {
        self.key(k);
        wr!(self.sb, "{v}");
        self
    }

    /// `"0x..."` string, so 64-bit values survive JSON readers that use doubles.
    pub fn hex(&mut self, k: &str, v: u64) -> &mut Self {
        self.key(k);
        wr!(self.sb, "\"0x{v:X}\"");
        self
    }

    /// Address as `module+0xoffset`.
    pub fn addr(&mut self, k: &str, a: usize) -> &mut Self {
        self.str(k, fmt_addr(a))
    }

    /// Array of `module+0xoffset` strings.
    pub fn frames(&mut self, k: &str, fr: &[usize]) -> &mut Self {
        self.arr(k);
        for &f in fr {
            self.str("", fmt_addr(f));
        }
        self.end_arr()
    }

    /// Opens an array field; elements are added with an empty key.
    pub fn arr(&mut self, k: &str) -> &mut Self {
        self.key(k);
        wr!(self.sb, "[");
        self.comma = false;
        self
    }

    pub fn end_arr(&mut self) -> &mut Self {
        wr!(self.sb, "]");
        self.comma = true;
        self
    }

    /// Opens an object (as a field, or with an empty key as an array element).
    pub fn obj(&mut self, k: &str) -> &mut Self {
        self.key(k);
        wr!(self.sb, "{{");
        self.comma = false;
        self
    }

    pub fn end_obj(&mut self) -> &mut Self {
        wr!(self.sb, "}}");
        self.comma = true;
        self
    }

    /// Bytes left in the buffer; callers adding open-ended lists stop early when this runs low.
    pub fn room(&self) -> usize {
        self.sb.room()
    }

    /// Closes the object and returns it without writing it to the event stream (live query responses). `None` if it
    /// did not fit.
    pub fn finish(&mut self) -> Option<&[u8]> {
        if self.sb.room() < 2 {
            return None;
        }
        wr!(self.sb, "}}");
        Some(self.sb.bytes())
    }

    /// Closes and writes the event. An event that did not fit is replaced by a `truncated` marker rather than written
    /// as broken JSON.
    pub fn emit(&mut self) {
        if self.sb.room() < 2 {
            let mut small = [0u8; 160];
            let mut sb = Sb::new(&mut small);
            wr!(sb, "{{\"t\":{:.3},\"ev\":\"truncated\"}}", now_sec());
            log::jsonl(sb.bytes());
            return;
        }
        wr!(self.sb, "}}");
        log::jsonl(self.sb.bytes());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escapes_strings_and_nests() {
        let mut buf = [0u8; 512];
        let mut sb = Sb::new(&mut buf);
        wr!(Esc(&mut sb), "a\"b\\c\nd\u{1}é");
        assert_eq!(core::str::from_utf8(sb.bytes()).unwrap(), "a\\\"b\\\\c\\nd\\u0001é");

        let mut buf = [0u8; 512];
        let mut e = Ev { sb: Sb::new(&mut buf), comma: false };
        e.str("s", "x").int("i", -3).arr("a").str("", 1).obj("").bool("b", true).end_obj().end_arr().num("f", f64::NAN);
        assert_eq!(core::str::from_utf8(e.sb.bytes()).unwrap(), r#""s":"x","i":-3,"a":["1",{"b":true}],"f":null"#);
    }
}
