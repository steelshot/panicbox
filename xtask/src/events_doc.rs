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

//! Renders `docs/events.md` from `docs/events.schema.json`.
//!
//! Events are listed in the order of the schema's `allOf` branches and grouped by their `x-group`, whose titles and
//! order come from the top-level `x-groups`. Fields keep the order of each `properties` object, so the schema is read
//! into an order-preserving tree rather than `serde_json::Value`, whose maps are sorted without `preserve_order`.

use serde::de::{Deserialize, Deserializer, MapAccess, SeqAccess, Visitor};
use std::fmt::Write;

/// JSON value with object members in document order.
enum J {
    Null,
    Bool(bool),
    Num(f64),
    Str(String),
    Arr(Vec<J>),
    Obj(Vec<(String, J)>),
}

impl J {
    fn get(&self, key: &str) -> Option<&J> {
        match self {
            J::Obj(m) => m.iter().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }

    fn as_str(&self) -> Option<&str> {
        if let J::Str(s) = self { Some(s) } else { None }
    }

    fn str(&self, key: &str) -> Option<&str> {
        self.get(key).and_then(J::as_str)
    }

    fn arr(&self, key: &str) -> &[J] {
        match self.get(key) {
            Some(J::Arr(a)) => a,
            _ => &[],
        }
    }

    fn members(&self, key: &str) -> &[(String, J)] {
        match self.get(key) {
            Some(J::Obj(m)) => m,
            _ => &[],
        }
    }

    fn literal(&self) -> String {
        match self {
            J::Null => "null".into(),
            J::Bool(b) => b.to_string(),
            J::Num(n) => n.to_string(),
            J::Str(s) => s.clone(),
            J::Arr(_) | J::Obj(_) => "…".into(),
        }
    }
}

impl<'de> Deserialize<'de> for J {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = J;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("JSON")
            }
            fn visit_unit<E>(self) -> Result<J, E> {
                Ok(J::Null)
            }
            fn visit_bool<E>(self, v: bool) -> Result<J, E> {
                Ok(J::Bool(v))
            }
            fn visit_i64<E>(self, v: i64) -> Result<J, E> {
                Ok(J::Num(v as f64))
            }
            fn visit_u64<E>(self, v: u64) -> Result<J, E> {
                Ok(J::Num(v as f64))
            }
            fn visit_f64<E>(self, v: f64) -> Result<J, E> {
                Ok(J::Num(v))
            }
            fn visit_str<E>(self, v: &str) -> Result<J, E> {
                Ok(J::Str(v.into()))
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut a: A) -> Result<J, A::Error> {
                let mut v = Vec::new();
                while let Some(x) = a.next_element()? {
                    v.push(x);
                }
                Ok(J::Arr(v))
            }
            fn visit_map<A: MapAccess<'de>>(self, mut a: A) -> Result<J, A::Error> {
                let mut m = Vec::new();
                while let Some(kv) = a.next_entry()? {
                    m.push(kv);
                }
                Ok(J::Obj(m))
            }
        }
        d.deserialize_any(V)
    }
}

struct Doc<'a> {
    defs: &'a [(String, J)],
}

impl<'a> Doc<'a> {
    fn def(&self, name: &str) -> Option<&'a J> {
        self.defs.iter().find(|(k, _)| k == name).map(|(_, v)| v)
    }

    fn ref_name(s: &J) -> Option<&str> {
        s.str("$ref").and_then(|r| r.strip_prefix("#/$defs/"))
    }

    /// Follows `$ref`s to the schema that holds the structure.
    fn resolve(&self, mut s: &'a J) -> &'a J {
        while let Some(t) = Self::ref_name(s).and_then(|n| self.def(n)) {
            s = t;
        }
        s
    }

    fn type_text(&self, s: &J) -> String {
        if let Some(J::Arr(values)) = s.get("enum") {
            return values.iter().map(|v| format!("`{}`", v.literal())).collect::<Vec<_>>().join(", ");
        }
        if let Some(c) = s.get("const") {
            return format!("`{}`", c.literal());
        }
        match Self::ref_name(s) {
            Some("address") => return "address".into(),
            Some("hex") => return "hex string".into(),
            Some("stack") => return "stack".into(),
            Some("count") => return "integer".into(),
            Some("real") => return "number or `null`".into(),
            Some(n) => {
                if let Some(t) = self.def(n) {
                    return self.type_text(t);
                }
            }
            None => {}
        }
        match s.get("type") {
            Some(J::Str(t)) if t == "array" => {
                let items = s.get("items").map(|i| self.resolve(i));
                match items {
                    Some(i) if !i.members("properties").is_empty() => "array of objects".into(),
                    Some(i) => format!("array of {}", self.type_text(i)),
                    None => "array".into(),
                }
            }
            Some(J::Str(t)) => t.clone(),
            Some(J::Arr(ts)) => ts.iter().map(J::literal).collect::<Vec<_>>().join(" or "),
            _ => "any".into(),
        }
    }

    /// One table row per field of `obj`, followed by rows for the fields of arrays of objects (`sites[].code`).
    fn rows(&self, obj: &J, prefix: &str, out: &mut String) {
        let required: Vec<&str> = obj.arr("required").iter().filter_map(J::as_str).collect();
        for (name, field) in obj.members("properties") {
            let desc = field.str("description").unwrap_or("");
            let req = if required.contains(&name.as_str()) { "yes" } else { "no" };
            let _ = writeln!(out, "| `{prefix}{name}` | {} | {req} | {} |", cell(&self.type_text(field)), cell(desc));
            let resolved = self.resolve(field);
            if let Some(items) = resolved.get("items").map(|i| self.resolve(i))
                && !items.members("properties").is_empty()
            {
                self.rows(items, &format!("{prefix}{name}[]."), out);
            }
        }
    }
}

/// Table cell text: one line, with `|` escaped.
fn cell(s: &str) -> String {
    s.replace('\n', " ").replace('|', "\\|")
}

pub fn render(schema_text: &str) -> Result<String, String> {
    let schema: J = serde_json::from_str(schema_text).map_err(|e| e.to_string())?;
    let doc = Doc { defs: schema.members("$defs") };
    let mut out = String::new();
    out.push_str("<!-- Generated from events.schema.json by `cargo xtask events-doc`; do not edit by hand. -->\n\n");
    let _ = writeln!(out, "# {}\n", schema.str("title").ok_or("schema has no title")?);
    out.push_str(
        "> This page is generated from [`events.schema.json`](events.schema.json), a JSON Schema (draft 2020-12) for one \
         line of the file: edit the schema, not this page, and run `cargo xtask events-doc`. `cargo xtask harness` \
         validates every event the harness produces against the schema.\n\n",
    );
    out.push_str(schema.str("description").ok_or("schema has no description")?.trim_end());
    out.push_str("\n\n## Events\n\nField types:\n\n");
    for (name, def) in [("address", "address"), ("hex string", "hex"), ("stack", "stack"), ("number or `null`", "real")] {
        let desc = doc.def(def).and_then(|d| d.str("description")).ok_or_else(|| format!("$defs/{def} has no description"))?;
        let _ = writeln!(out, "- {name}: {desc}");
    }

    let events: Vec<&str> =
        schema.arr("allOf").iter().filter_map(|b| b.get("if")?.get("properties")?.get("ev")?.get("const")).filter_map(J::as_str).collect();
    for ev in &events {
        let group = doc.def(ev).and_then(|d| d.str("x-group")).ok_or_else(|| format!("event {ev}: no $defs entry with an x-group"))?;
        if !schema.arr("x-groups").iter().any(|g| g.str("id") == Some(group)) {
            return Err(format!("event {ev}: x-group {group} is not listed in x-groups"));
        }
    }
    // Shared field definitions already rendered, by the event that rendered them.
    let mut shown: Vec<(&str, &str)> = Vec::new();
    for g in schema.arr("x-groups") {
        let id = g.str("id").ok_or("x-groups entry without an id")?;
        let _ = writeln!(out, "\n### {}", g.str("title").ok_or("x-groups entry without a title")?);
        for &ev in events.iter().filter(|ev| doc.def(ev).and_then(|d| d.str("x-group")) == Some(id)) {
            let def = doc.def(ev).expect("checked above");
            let _ = writeln!(out, "\n#### `{ev}`\n");
            let _ = writeln!(out, "{}\n", def.str("description").ok_or_else(|| format!("event {ev}: no description"))?.trim_end());
            if let Some(target) = Doc::ref_name(def) {
                let same = if doc.def(target).is_some_and(|t| t.get("x-group").is_some()) {
                    Some(target)
                } else {
                    shown.iter().find(|s| s.0 == target).map(|s| s.1)
                };
                if let Some(other) = same {
                    let _ = writeln!(out, "Fields as [`{other}`](#{other}).");
                    continue;
                }
                shown.push((target, ev));
            }
            let body = doc.resolve(def);
            if body.members("properties").is_empty() {
                out.push_str("No other fields.\n");
                continue;
            }
            out.push_str("| Field | Type | Required | Description |\n|---|---|---|---|\n");
            doc.rows(body, "", &mut out);
        }
    }
    Ok(out)
}
