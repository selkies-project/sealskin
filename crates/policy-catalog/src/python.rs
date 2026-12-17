// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The pieces of Python's standard library the catalogs were first written with, reproduced so
//! that the files come out byte for byte the same: `html.unescape`, `str.splitlines`,
//! `str.strip`, truth, and `json.dumps` with `ensure_ascii=False`.

use std::fmt::Write as _;
use std::sync::LazyLock;

use regex::{Captures, Regex};
use serde_json::{Map, Value};

/// `str.isspace`: Unicode's white space and the information separators `\x1c` to `\x1f`.
pub fn is_space(ch: char) -> bool {
    ch.is_whitespace() || ('\x1c'..='\x1f').contains(&ch)
}

/// `str.strip()`.
pub fn strip(text: &str) -> &str {
    text.trim_matches(is_space)
}

/// `str.splitlines()`: lines end at `\n`, `\r`, `\r\n`, `\v`, `\f`, `\x1c` to `\x1e`, `\x85`,
/// U+2028, and U+2029, and a break at the end opens no further line.
pub fn splitlines(text: &str) -> Vec<&str> {
    let mut lines = Vec::new();
    let mut start = 0;
    let mut chars = text.char_indices().peekable();
    while let Some((index, ch)) = chars.next() {
        let end = match ch {
            '\r' if chars.peek().is_some_and(|&(_, next)| next == '\n') => {
                chars.next();
                index + 2
            }
            '\n' | '\r' | '\x0b' | '\x0c' | '\x1c' | '\x1d' | '\x1e' | '\u{85}' | '\u{2028}'
            | '\u{2029}' => index + ch.len_utf8(),
            _ => continue,
        };
        lines.push(&text[start..index]);
        start = end;
    }
    if start < text.len() {
        lines.push(&text[start..]);
    }
    lines
}

/// Python's truth of a JSON value: null, false, zero, and empty text or collections are false.
pub fn truthy(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::Bool(flag)) => *flag,
        Some(Value::Number(number)) => number.as_f64().is_some_and(|number| number != 0.0),
        Some(Value::String(text)) => !text.is_empty(),
        Some(Value::Array(items)) => !items.is_empty(),
        Some(Value::Object(map)) => !map.is_empty(),
    }
}

static CHARREF: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"&(#[0-9]+;?|#[xX][0-9a-fA-F]+;?|[^\t\n\f <&#;]{1,32};?)").expect("a pattern")
});

/// `html.unescape`: every numeric and named character reference of HTML5 replaced, a named one
/// without its `;` by the longest name it starts with, as Python resolves them.
pub fn unescape(text: &str) -> String {
    if !text.contains('&') {
        return text.to_owned();
    }
    CHARREF
        .replace_all(text, |found: &Captures<'_>| reference(&found[1]))
        .into_owned()
}

fn reference(name: &str) -> String {
    if let Some(number) = name.strip_prefix('#') {
        let (digits, radix) = match number.strip_prefix(['x', 'X']) {
            Some(hex) => (hex, 16),
            None => (number, 10),
        };
        // Python's integers have no ceiling; anything past U+10FFFF is one answer.
        let code = digits
            .trim_end_matches(';')
            .chars()
            .filter_map(|digit| digit.to_digit(radix))
            .fold(0_u32, |total, digit| {
                total.saturating_mul(radix).saturating_add(digit)
            });
        return numeric(code);
    }
    if let Some(found) = entity(name) {
        return found;
    }
    let ends: Vec<usize> = name
        .char_indices()
        .map(|(index, _)| index)
        .skip(2)
        .collect();
    for &end in ends.iter().rev() {
        if let Some(found) = entity(&name[..end]) {
            return found + &name[end..];
        }
    }
    format!("&{name}")
}

/// A name of `html.entities.html5`, `;` included where it has one.
fn entity(name: &str) -> Option<String> {
    match markup5ever::data::NAMED_ENTITIES.get(name) {
        Some(&(first, second)) if first != 0 => Some(
            [first, second]
                .into_iter()
                .filter(|&code| code != 0)
                .filter_map(char::from_u32)
                .collect(),
        ),
        _ => None,
    }
}

/// What `html.unescape` makes of `&#<code>;`.
fn numeric(code: u32) -> String {
    let replaced = match code {
        0x00 => Some('\u{fffd}'),
        0x0d => Some('\r'),
        0x80 => Some('\u{20ac}'),
        0x82 => Some('\u{201a}'),
        0x83 => Some('\u{0192}'),
        0x84 => Some('\u{201e}'),
        0x85 => Some('\u{2026}'),
        0x86 => Some('\u{2020}'),
        0x87 => Some('\u{2021}'),
        0x88 => Some('\u{02c6}'),
        0x89 => Some('\u{2030}'),
        0x8a => Some('\u{0160}'),
        0x8b => Some('\u{2039}'),
        0x8c => Some('\u{0152}'),
        0x8e => Some('\u{017d}'),
        0x91 => Some('\u{2018}'),
        0x92 => Some('\u{2019}'),
        0x93 => Some('\u{201c}'),
        0x94 => Some('\u{201d}'),
        0x95 => Some('\u{2022}'),
        0x96 => Some('\u{2013}'),
        0x97 => Some('\u{2014}'),
        0x98 => Some('\u{02dc}'),
        0x99 => Some('\u{2122}'),
        0x9a => Some('\u{0161}'),
        0x9b => Some('\u{203a}'),
        0x9c => Some('\u{0153}'),
        0x9e => Some('\u{017e}'),
        0x9f => Some('\u{0178}'),
        // The C1 controls cp1252 leaves undefined stand for themselves.
        0x81 | 0x8d | 0x8f | 0x90 | 0x9d => char::from_u32(code),
        0xd800..=0xdfff | 0x11_0000.. => Some('\u{fffd}'),
        0x01..=0x08 | 0x0b | 0x0e..=0x1f | 0x7f..=0x9f | 0xfdd0..=0xfdef => None,
        _ if code & 0xfffe == 0xfffe => None,
        _ => char::from_u32(code),
    };
    replaced.map(String::from).unwrap_or_default()
}

/// How `json.dumps` lays a document out.
#[derive(Clone, Copy)]
pub enum Layout {
    /// `separators=(",", ":")`, keys in the order they were put in.
    Compact,
    /// `separators=(",", ":"), sort_keys=True`.
    CompactSorted,
    /// `indent=1`, keys in the order they were put in.
    Indented,
}

/// `json.dumps(value, ensure_ascii=False, ...)` in `layout`.
pub fn dumps(value: &Value, layout: Layout) -> String {
    let mut out = String::new();
    write_value(&mut out, value, layout, 0);
    out
}

fn write_value(out: &mut String, value: &Value, layout: Layout, depth: usize) {
    match value {
        Value::Null => out.push_str("null"),
        Value::Bool(flag) => out.push_str(if *flag { "true" } else { "false" }),
        Value::Number(number) => match number.as_f64() {
            Some(float) if number.is_f64() => out.push_str(&float_text(float)),
            _ => {
                let _ = write!(out, "{number}");
            }
        },
        Value::String(text) => write_string(out, text),
        Value::Array(items) => {
            if items.is_empty() {
                out.push_str("[]");
                return;
            }
            out.push('[');
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                newline(out, layout, depth + 1);
                write_value(out, item, layout, depth + 1);
            }
            newline(out, layout, depth);
            out.push(']');
        }
        Value::Object(map) => write_object(out, map, layout, depth),
    }
}

fn write_object(out: &mut String, map: &Map<String, Value>, layout: Layout, depth: usize) {
    if map.is_empty() {
        out.push_str("{}");
        return;
    }
    let mut entries: Vec<(&String, &Value)> = map.iter().collect();
    if matches!(layout, Layout::CompactSorted) {
        entries.sort_by(|left, right| left.0.cmp(right.0));
    }
    out.push('{');
    for (index, (key, item)) in entries.into_iter().enumerate() {
        if index > 0 {
            out.push(',');
        }
        newline(out, layout, depth + 1);
        write_string(out, key);
        out.push_str(if matches!(layout, Layout::Indented) {
            ": "
        } else {
            ":"
        });
        write_value(out, item, layout, depth + 1);
    }
    newline(out, layout, depth);
    out.push('}');
}

fn newline(out: &mut String, layout: Layout, depth: usize) {
    if matches!(layout, Layout::Indented) {
        out.push('\n');
        out.push_str(&" ".repeat(depth));
    }
}

fn write_string(out: &mut String, text: &str) {
    out.push('"');
    for ch in text.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\x08' => out.push_str("\\b"),
            '\x0c' => out.push_str("\\f"),
            '\0'..='\x1f' => {
                let _ = write!(out, "\\u{:04x}", u32::from(ch));
            }
            _ => out.push(ch),
        }
    }
    out.push('"');
}

/// `float.__repr__`, and JSON's names of the values it has no number for.
fn float_text(value: f64) -> String {
    if value.is_nan() {
        "NaN".into()
    } else if value.is_infinite() {
        if value > 0.0 { "Infinity" } else { "-Infinity" }.into()
    } else {
        sealskin_yaml::python_repr(value)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn unescapes_as_python() {
        // Expected texts from CPython 3.12's `html.unescape`.
        let cases = [
            ("no reference", "no reference"),
            ("&amp;&lt;&gt;&quot;&#39;", "&<>\"'"),
            ("&amp &ampx &notit; &notin; &not", "& &x ¬it; ∉ ¬"),
            ("&NotEqualTilde; &fjlig;", "\u{2242}\u{338} fj"),
            ("&unknown; &; &#; &#x; & amp", "&unknown; &; &#; &#x; & amp"),
            ("&#65&#x41;&#X41", "AAA"),
            (
                "&#0;&#13;&#x80;&#x81;&#x9f;",
                "\u{fffd}\r\u{20ac}\u{81}\u{178}",
            ),
            ("[&#1;&#x7f;&#xfdd0;&#xfffe;&#x10ffff;]", "[]"),
            (
                "&#xd800;&#x110000;&#99999999999999999999;",
                "\u{fffd}\u{fffd}\u{fffd}",
            ),
            ("&aacute&Aacute;&AElig", "áÁÆ"),
            ("&copy2026 &COPY;", "©2026 ©"),
        ];
        for (text, expected) in cases {
            assert_eq!(unescape(text), expected, "{text}");
        }
    }

    #[test]
    fn splits_and_strips_as_python() {
        assert_eq!(splitlines(""), Vec::<&str>::new());
        assert_eq!(splitlines("a\n"), ["a"]);
        assert_eq!(splitlines("a\n\nb"), ["a", "", "b"]);
        assert_eq!(splitlines("a\r\nb\rc\x0bd\x0ce"), ["a", "b", "c", "d", "e"]);
        assert_eq!(
            splitlines("a\x1cb\x1dc\x1ed\x1fe\u{85}f\u{2028}g\u{2029}h"),
            ["a", "b", "c", "d\x1fe", "f", "g", "h"]
        );
        assert_eq!(splitlines("\r\r\n"), ["", ""]);
        assert_eq!(strip("\x1c\x1f \u{a0}\u{3000}a b\u{85}\t\n"), "a b");
        assert_eq!(strip("\u{200b}a\u{180e}"), "\u{200b}a\u{180e}");
        // Every character `str.isspace` takes, from CPython 3.12.
        let python: Vec<u32> = [
            0x09, 0x0a, 0x0b, 0x0c, 0x0d, 0x1c, 0x1d, 0x1e, 0x1f, 0x20, 0x85, 0xa0, 0x1680, 0x2000,
            0x2001, 0x2002, 0x2003, 0x2004, 0x2005, 0x2006, 0x2007, 0x2008, 0x2009, 0x200a, 0x2028,
            0x2029, 0x202f, 0x205f, 0x3000,
        ]
        .into();
        let ours: Vec<u32> = (0..=0x10_ffff_u32)
            .filter_map(char::from_u32)
            .filter(|&ch| is_space(ch))
            .map(u32::from)
            .collect();
        assert_eq!(ours, python);
    }

    #[test]
    fn dumps_as_python() {
        let value = json!({
            "b": [1, -2, 1.0, 0.1, 1e16, 1.5e-5, 123_456_789.0, true, null],
            "a": "é\u{0}\u{1f}\u{7f}\u{2028}\"\\\n\r\t\u{8}\u{c}/",
            "c": {}, "d": [], "e": {"z": 1, "y": [{}]},
        });
        assert_eq!(
            dumps(&value, Layout::CompactSorted),
            "{\"a\":\"é\\u0000\\u001f\u{7f}\u{2028}\\\"\\\\\\n\\r\\t\\b\\f/\",\
             \"b\":[1,-2,1.0,0.1,1e+16,1.5e-05,123456789.0,true,null],\
             \"c\":{},\"d\":[],\"e\":{\"y\":[{}],\"z\":1}}"
        );
        assert_eq!(
            dumps(
                &json!({"z": 1, "a": [{"id": "x"}], "e": []}),
                Layout::Compact
            ),
            "{\"z\":1,\"a\":[{\"id\":\"x\"}],\"e\":[]}"
        );
        assert_eq!(
            dumps(
                &json!({"z": 1, "a": [{"id": "x"}], "e": []}),
                Layout::Indented
            ),
            "{\n \"z\": 1,\n \"a\": [\n  {\n   \"id\": \"x\"\n  }\n ],\n \"e\": []\n}"
        );
    }

    #[test]
    fn truth_is_python_truth() {
        for value in [
            json!(null),
            json!(false),
            json!(0),
            json!(0.0),
            json!(""),
            json!([]),
            json!({}),
        ] {
            assert!(!truthy(Some(&value)), "{value}");
        }
        for value in [
            json!(true),
            json!(-1),
            json!(0.5),
            json!(" "),
            json!([0]),
            json!({"": 0}),
        ] {
            assert!(truthy(Some(&value)), "{value}");
        }
        assert!(!truthy(None));
    }
}
