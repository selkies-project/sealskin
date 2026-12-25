// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! YAML as the Python server reads and writes it, so that either server takes up the other's files.
//!
//! Reading is PyYAML's `safe_load`: the events of granit-parser (serde-saphyr's YAML parser) built
//! into a [`Value`] that keeps the order of every mapping, each plain scalar resolved by the YAML
//! 1.1 rules PyYAML resolves by (`yes` and `off` are flags, `017` is octal, `1e5` is text, `1:30` is
//! sexagesimal), where a YAML 1.2 reader would read some of what PyYAML writes unquoted as another
//! type. A date or time stays its text, a decimal integer past 64 bits is read as a float, and an
//! infinite or undefined float, which JSON cannot hold, is read as null. U+0085, U+2028, and U+2029,
//! line breaks to YAML 1.1 and text to the parser, are folded as PyYAML folds them in a
//! single-quoted scalar, the one place it writes them bare, and are text anywhere else. A text of
//! more than one document is refused.
//!
//! Writing is PyYAML's `safe_dump` with `sort_keys=False`, reproduced byte for byte: block
//! collections with two-space indentation and the sequences of a mapping not indented under its
//! key, empty collections as `[]` and `{}`, and each scalar in the style PyYAML's emitter chooses for
//! it (plain where the text reads back as the same string, single-quoted where plain would not,
//! double-quoted for what single quotes cannot hold), folded at 80 columns as PyYAML folds.
//! `allow_unicode` is PyYAML's switch of the same name: without it, every character beyond ASCII
//! is escaped in double quotes. A float is written as Python's `repr` writes it.

use std::collections::HashMap;
use std::fmt::Write as _;
use std::sync::LazyLock;

use granit_parser::{Event, Parser, Span};
use regex::Regex;
pub use serde_json::Value;
use serde_json::{Map, Number};

/// Why a text is not a document PyYAML would load.
#[derive(Debug)]
pub struct Error(String);

impl std::fmt::Display for Error {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for Error {}

impl Error {
    /// An error of the server's own reading of a document.
    #[must_use]
    pub fn new(why: &str) -> Self {
        Self(why.to_owned())
    }
}

/// Bytes of values a document's anchors and aliases may copy. PyYAML's aliases are references; here
/// each is a value of its own, so a few lines of aliases to aliases would fill the memory.
const COPIES_MAX: usize = 64 * 1024 * 1024;
/// How deep a document may nest once its aliases are filled in: the parser holds the text itself
/// to less, and a value is copied and dropped on the thread's stack.
const DEPTH_MAX: usize = 512;
/// Why a document past [`COPIES_MAX`] is refused.
const REPEATED: &str = "its aliases repeat too much";

/// Parse the one document of a text as `yaml.safe_load` does; an empty text is null.
///
/// # Errors
///
/// The parser's account of text that is not YAML, a second document, an alias of no anchor,
/// aliases that copy more than 64 MiB or nest deeper than 512, or a tag PyYAML's safe loader refuses.
pub fn parse(text: &str) -> Result<Value, Error> {
    let mut loader = Loader {
        text,
        // Comments mean nothing here, and the parser would refuse a long run of them before a value.
        // A block scalar the text ends in gets no line feed, as PyYAML gives it none.
        events: Parser::new_from_str_with_options(
            text,
            granit_parser::options! {
                emit_comments: false,
                block_scalar_eof_without_line_feed: true,
            },
        ),
        anchors: HashMap::new(),
        copied: 0,
        depth: 0,
    };
    let mut document = None;
    // To the end: what follows the document is an error to report, not values to lose.
    loop {
        match loader.next()? {
            None | Some((Event::StreamEnd { .. }, _)) => return Ok(document.unwrap_or_default()),
            Some((Event::DocumentStart { .. }, _)) if document.is_some() => {
                return Err(Error("a text of more than one document".into()));
            }
            Some((Event::DocumentStart { .. }, _)) => {
                document = Some(match loader.next()? {
                    None | Some((Event::DocumentEnd { .. }, _)) => Value::Null,
                    Some((event, span)) => loader.node(event, &span)?,
                });
            }
            Some(_) => {}
        }
    }
}

struct Loader<'input> {
    text: &'input str,
    events: Parser<'input, granit_parser::StrInput<'input>>,
    anchors: HashMap<usize, Anchored>,
    /// The bytes copied so far, held to [`COPIES_MAX`].
    copied: usize,
    /// The collections open around the node being read.
    depth: usize,
}

/// A value an alias may repeat, with about the bytes it takes and how deep it nests.
struct Anchored {
    value: Value,
    bytes: usize,
    depth: usize,
}

/// About the bytes a value takes, and how deep it nests.
fn extent(value: &Value) -> (usize, usize) {
    const NODE: usize = 64;
    let (bytes, depth) = match value {
        Value::String(text) => return (NODE + text.len(), 0),
        Value::Array(items) => items.iter().fold((0, 0), |(bytes, depth), item| {
            let (more, below) = extent(item);
            (bytes + more, depth.max(below))
        }),
        Value::Object(map) => map.iter().fold((0, 0), |(bytes, depth), (key, item)| {
            let (more, below) = extent(item);
            (bytes + NODE + key.len() + more, depth.max(below))
        }),
        _ => return (NODE, 0),
    };
    (NODE + bytes, depth + 1)
}

impl<'input> Loader<'input> {
    fn next(&mut self) -> Result<Option<(Event<'input>, Span)>, Error> {
        self.events
            .next()
            .transpose()
            .map_err(|error| Error(error.to_string()))
    }

    fn node(&mut self, event: Event<'input>, span: &Span) -> Result<Value, Error> {
        let (value, anchor) = match event {
            Event::Alias { anchor_id, .. } => {
                let anchored = self
                    .anchors
                    .get(&anchor_id)
                    .ok_or_else(|| Error("an alias of no anchor".into()))?;
                if self.depth + anchored.depth > DEPTH_MAX {
                    return Err(Error("its aliases nest too deep".into()));
                }
                self.copied = self.copied.saturating_add(anchored.bytes);
                if self.copied > COPIES_MAX {
                    return Err(Error(REPEATED.into()));
                }
                return Ok(anchored.value.clone());
            }
            Event::Scalar {
                value,
                style,
                anchor_id,
                tag,
                ..
            } => {
                let tag = tag.map(|tag| (tag.is_yaml_core_schema(), tag.suffix().to_owned()));
                let folded = style
                    .is_single_quoted()
                    .then(|| span.slice(self.text))
                    .flatten()
                    .filter(|raw| raw.contains(['\u{85}', '\u{2028}', '\u{2029}']))
                    .map(single_quoted);
                let text = folded.as_deref().unwrap_or(&value);
                (scalar(text, style.is_plain(), tag)?, anchor_id)
            }
            Event::SequenceStart { anchor_id, .. } => {
                let mut items = Vec::new();
                self.depth += 1;
                loop {
                    match self.next()? {
                        Some((Event::SequenceEnd { .. }, _)) | None => break,
                        Some((event, span)) => items.push(self.node(event, &span)?),
                    }
                }
                self.depth -= 1;
                (Value::Array(items), anchor_id)
            }
            Event::MappingStart { anchor_id, .. } => {
                self.depth += 1;
                let map = self.mapping()?;
                self.depth -= 1;
                (Value::Object(map), anchor_id)
            }
            other => return Err(Error(format!("unexpected {other:?}"))),
        };
        if anchor > 0 {
            let (bytes, depth) = extent(&value);
            self.copied = self.copied.saturating_add(bytes);
            if self.copied > COPIES_MAX {
                return Err(Error(REPEATED.into()));
            }
            self.anchors.insert(
                anchor,
                Anchored {
                    value: value.clone(),
                    bytes,
                    depth,
                },
            );
        }
        Ok(value)
    }

    /// A mapping's pairs, its `<<` merges first as PyYAML's `flatten_mapping` puts them.
    fn mapping(&mut self) -> Result<Map<String, Value>, Error> {
        let mut merged = Map::new();
        let mut own = Map::new();
        loop {
            let (key, span) = match self.next()? {
                Some((Event::MappingEnd { .. }, _)) | None => break,
                Some(event) => event,
            };
            let merge = matches!(&key, Event::Scalar { value, style, tag: None, .. } if style.is_plain() && value == "<<");
            let key = key_text(&self.node(key, &span)?);
            let value = match self.next()? {
                Some((event, span)) => self.node(event, &span)?,
                None => Value::Null,
            };
            if merge {
                let sources = match value {
                    Value::Array(items) => items,
                    single => vec![single],
                };
                // The first of a list wins, as PyYAML merges them.
                for source in sources.into_iter().rev() {
                    let Value::Object(source) = source else {
                        return Err(Error("a merge of no mapping".into()));
                    };
                    merged.extend(source);
                }
            } else {
                own.insert(key, value);
            }
        }
        if merged.is_empty() {
            return Ok(own);
        }
        merged.extend(own);
        Ok(merged)
    }
}

/// The text of a single-quoted scalar, given with its quotes, as PyYAML's `scan_flow_scalar` reads
/// it: `''` is a quote, and blanks around a line break go, with a lone `\n` or U+0085 read as a
/// space and U+2028 and U+2029 kept.
fn single_quoted(raw: &str) -> String {
    let inner = raw.strip_prefix('\'').unwrap_or(raw);
    let inner = inner.strip_suffix('\'').unwrap_or(inner);
    let mut out = String::new();
    let mut rest = inner.chars().peekable();
    // The blanks read since the last character, and the line breaks after them.
    let (mut blanks, mut breaks) = (String::new(), Vec::new());
    loop {
        match rest.next() {
            Some(blank @ (' ' | '\t')) => {
                if breaks.is_empty() {
                    blanks.push(blank);
                }
            }
            Some(br @ ('\r' | '\n' | '\u{85}' | '\u{2028}' | '\u{2029}')) => {
                if br == '\r' {
                    rest.next_if_eq(&'\n');
                }
                breaks.push(if matches!(br, '\r' | '\u{85}') {
                    '\n'
                } else {
                    br
                });
            }
            next => {
                match breaks.as_slice() {
                    [] => out.push_str(&blanks),
                    ['\n'] => out.push(' '),
                    ['\n', more @ ..] | more => out.extend(more),
                }
                blanks.clear();
                breaks.clear();
                let Some(ch) = next else {
                    return out;
                };
                if ch == '\'' {
                    rest.next_if_eq(&'\'');
                }
                out.push(ch);
            }
        }
    }
}

/// A key as the text a [`Map`] holds: a string as it is, anything else as JSON writes it.
fn key_text(key: &Value) -> String {
    match key {
        Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

/// A scalar as PyYAML's `SafeConstructor` builds it: a quoted one, or one tagged `!!str`, is text;
/// a plain one, or one with another core tag, is what the tag or the implicit resolver makes it.
fn scalar(text: &str, plain: bool, tag: Option<(bool, String)>) -> Result<Value, Error> {
    let kind = match tag {
        Some((true, suffix)) => suffix,
        Some((false, suffix)) => {
            return Err(Error(format!(
                "the tag !{suffix} is not one of the safe loader's"
            )));
        }
        None if !plain => return Ok(Value::String(text.to_owned())),
        None => resolve(text).to_owned(),
    };
    Ok(match kind.as_str() {
        "null" => Value::Null,
        "bool" => Value::Bool(matches!(
            text.to_lowercase().as_str(),
            "yes" | "true" | "on"
        )),
        "int" => int_value(text).ok_or_else(|| Error(format!("{text} is no integer")))?,
        "float" => float_value(text).map_or(Value::Null, Value::Number),
        _ => Value::String(text.to_owned()),
    })
}

/// The type the implicit resolver gives a plain scalar: `null`, `bool`, `int`, `float`, or `str`
/// (a timestamp, merge key, or value key, which the server's files hold as text, included).
fn resolve(text: &str) -> &'static str {
    let first = text.chars().next();
    let candidates = [Some(text), text.strip_suffix('\n')];
    RESOLVERS
        .iter()
        .find(|(_, starts, pattern)| {
            let applies = first.map_or(starts.contains('~'), |ch| starts.contains(ch));
            applies
                && candidates
                    .iter()
                    .flatten()
                    .any(|candidate| pattern.is_match(candidate))
        })
        .map_or("str", |(kind, _, _)| match *kind {
            "null" | "bool" | "int" | "float" => kind,
            _ => "str",
        })
}

/// Sexagesimal digits, `a:b:c`, as PyYAML adds them up.
fn sexagesimal(text: &str) -> Option<f64> {
    let mut total = 0.0;
    for part in text.split(':') {
        total = total * 60.0 + part.parse::<f64>().ok()?;
    }
    Some(total)
}

/// An integer as PyYAML's `construct_yaml_int` reads it, a decimal one past 64 bits as a float.
fn int_value(text: &str) -> Option<Value> {
    let cleaned = text.replace('_', "");
    let (negative, digits) = match cleaned.as_bytes().first() {
        Some(b'-') => (true, &cleaned[1..]),
        Some(b'+') => (false, &cleaned[1..]),
        _ => (false, cleaned.as_str()),
    };
    let magnitude: i128 = if digits == "0" {
        0
    } else if let Some(binary) = digits.strip_prefix("0b") {
        i128::from_str_radix(binary, 2).ok()?
    } else if let Some(hex) = digits.strip_prefix("0x") {
        i128::from_str_radix(hex, 16).ok()?
    } else if let Some(octal) = digits.strip_prefix('0') {
        i128::from_str_radix(octal, 8).ok()?
    } else if digits.contains(':') {
        let mut total: i128 = 0;
        for part in digits.split(':') {
            total = total.checked_mul(60)?.checked_add(part.parse().ok()?)?;
        }
        total
    } else {
        match digits.parse() {
            Ok(magnitude) => magnitude,
            Err(_) => return float_value(text).map(Value::Number),
        }
    };
    let value = if negative { -magnitude } else { magnitude };
    i64::try_from(value)
        .map(Value::from)
        .ok()
        .or_else(|| u64::try_from(value).map(Value::from).ok())
        .or_else(|| Number::from_f64(value as f64).map(Value::Number))
}

/// A float as PyYAML's `construct_yaml_float` reads it; none for the infinite and undefined.
fn float_value(text: &str) -> Option<Number> {
    let cleaned = text.replace('_', "").to_lowercase();
    let (sign, digits) = match cleaned.as_bytes().first() {
        Some(b'-') => (-1.0, &cleaned[1..]),
        Some(b'+') => (1.0, &cleaned[1..]),
        _ => (1.0, cleaned.as_str()),
    };
    let magnitude = if digits.contains(':') {
        sexagesimal(digits)?
    } else {
        digits.parse::<f64>().ok()?
    };
    Number::from_f64(sign * magnitude)
}

/// Write a document as `yaml.safe_dump(data, sort_keys=False, allow_unicode=allow_unicode)` does.
#[must_use]
pub fn dump(value: &Value, allow_unicode: bool) -> String {
    let mut emitter = Emitter {
        allow_unicode,
        whitespace: true,
        indention: true,
        ..Emitter::default()
    };
    emitter.node(value, Context::Root);
    emitter.indent_line();
    // A plain scalar at the root is closed, so that nothing appended reads as its continuation.
    if emitter.open_ended {
        emitter.indicator("...", true, false, false);
        emitter.indent_line();
    }
    emitter.out
}

/// The widest line PyYAML writes before folding a scalar.
const BEST_WIDTH: usize = 80;
/// PyYAML's indentation step.
const BEST_INDENT: usize = 2;
/// The length a key written as a simple `key:` stays under: its text and the `!!str` of its tag,
/// which PyYAML counts though it writes no tag.
const SIMPLE_KEY_LENGTH: usize = 128;
/// The length of `!!str`.
const STR_TAG_LENGTH: usize = 5;

/// Where a node is written, which decides its style.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Context {
    Root,
    Sequence,
    MappingKey,
    MappingValue,
}

#[derive(Default)]
struct Emitter {
    out: String,
    allow_unicode: bool,
    indents: Vec<Option<usize>>,
    indent: Option<usize>,
    column: usize,
    whitespace: bool,
    indention: bool,
    open_ended: bool,
    root_context: bool,
    mapping_context: bool,
    simple_key_context: bool,
    flow_level: usize,
}

/// A scalar as the emitter writes it: its text, and whether it reads back as itself unquoted.
struct Scalar {
    text: String,
    plain_implicit: bool,
}

impl Emitter {
    fn write(&mut self, text: &str) {
        self.column += text.chars().count();
        self.out.push_str(text);
    }

    fn line_break(&mut self) {
        self.whitespace = true;
        self.indention = true;
        self.column = 0;
        self.out.push('\n');
    }

    /// PyYAML's `write_indent`.
    fn indent_line(&mut self) {
        let indent = self.indent.unwrap_or(0);
        if !self.indention || self.column > indent || (self.column == indent && !self.whitespace) {
            self.line_break();
        }
        if self.column < indent {
            self.whitespace = true;
            let pad = " ".repeat(indent - self.column);
            self.write(&pad);
        }
    }

    /// PyYAML's `write_indicator`.
    fn indicator(
        &mut self,
        indicator: &str,
        need_whitespace: bool,
        whitespace: bool,
        indention: bool,
    ) {
        let data = if self.whitespace || !need_whitespace {
            indicator.to_owned()
        } else {
            format!(" {indicator}")
        };
        self.whitespace = whitespace;
        self.indention = self.indention && indention;
        self.open_ended = false;
        self.write(&data);
    }

    fn increase_indent(&mut self, flow: bool, indentless: bool) {
        self.indents.push(self.indent);
        match self.indent {
            None => self.indent = Some(if flow { BEST_INDENT } else { 0 }),
            Some(indent) if !indentless => self.indent = Some(indent + BEST_INDENT),
            Some(_) => {}
        }
    }

    fn decrease_indent(&mut self) {
        self.indent = self.indents.pop().flatten();
    }

    fn node(&mut self, value: &Value, context: Context) {
        self.root_context = context == Context::Root;
        self.mapping_context = matches!(context, Context::MappingKey | Context::MappingValue);
        self.simple_key_context = context == Context::MappingKey;
        match value {
            Value::Array(items) if items.is_empty() => self.empty_flow("[", "]"),
            Value::Object(map) if map.is_empty() => self.empty_flow("{", "}"),
            Value::Array(items) => {
                let indentless = self.mapping_context && !self.indention;
                self.increase_indent(false, indentless);
                for item in items {
                    self.indent_line();
                    self.indicator("-", true, false, true);
                    self.node(item, Context::Sequence);
                }
                self.decrease_indent();
            }
            Value::Object(map) => {
                self.increase_indent(false, false);
                for (key, item) in map {
                    self.indent_line();
                    let key = Value::String(key.clone());
                    if self.simple_key(&key) {
                        self.node(&key, Context::MappingKey);
                        self.indicator(":", false, false, false);
                        self.node(item, Context::MappingValue);
                    } else {
                        self.indicator("?", true, false, true);
                        self.node(&key, Context::MappingValue);
                        self.indent_line();
                        self.indicator(":", true, false, true);
                        self.node(item, Context::MappingValue);
                    }
                }
                self.decrease_indent();
            }
            scalar => {
                let scalar = represent(scalar);
                self.scalar(&scalar);
            }
        }
    }

    fn empty_flow(&mut self, open: &str, close: &str) {
        self.indicator(open, true, true, false);
        self.flow_level += 1;
        self.increase_indent(true, false);
        self.flow_level -= 1;
        self.decrease_indent();
        self.indicator(close, false, false, false);
    }

    /// PyYAML's `check_simple_key`: a key written as `key:` rather than `? key`.
    fn simple_key(&self, key: &Value) -> bool {
        let scalar = represent(key);
        let analysis = analyze(&scalar.text, self.allow_unicode);
        scalar.text.chars().count() + STR_TAG_LENGTH < SIMPLE_KEY_LENGTH
            && !analysis.empty
            && !analysis.multiline
    }

    fn scalar(&mut self, scalar: &Scalar) {
        // A scalar's continuation lines are indented a step under the node it belongs to.
        self.increase_indent(true, false);
        self.scalar_text(scalar);
        self.decrease_indent();
    }

    fn scalar_text(&mut self, scalar: &Scalar) {
        let analysis = analyze(&scalar.text, self.allow_unicode);
        let split = !self.simple_key_context;
        let plain = scalar.plain_implicit
            && !(self.simple_key_context && (analysis.empty || analysis.multiline))
            && ((self.flow_level > 0 && analysis.allow_flow_plain)
                || (self.flow_level == 0 && analysis.allow_block_plain));
        if plain {
            self.plain(&scalar.text, split);
        } else if analysis.allow_single_quoted && !(self.simple_key_context && analysis.multiline) {
            self.single_quoted(&scalar.text, split);
        } else {
            self.double_quoted(&scalar.text, split);
        }
    }

    fn plain(&mut self, text: &str, split: bool) {
        if self.root_context {
            self.open_ended = true;
        }
        if text.is_empty() {
            return;
        }
        if !self.whitespace {
            self.write(" ");
        }
        self.whitespace = false;
        self.indention = false;
        let chars: Vec<char> = text.chars().collect();
        let (mut spaces, mut breaks) = (false, false);
        let mut start = 0;
        for end in 0..=chars.len() {
            let ch = chars.get(end).copied();
            if spaces {
                if ch != Some(' ') {
                    if start + 1 == end && self.column > BEST_WIDTH && split {
                        self.indent_line();
                        self.whitespace = false;
                        self.indention = false;
                    } else {
                        let data: String = chars[start..end].iter().collect();
                        self.write(&data);
                    }
                    start = end;
                }
            } else if breaks {
                if !ch.is_some_and(is_break) {
                    if chars[start] == '\n' {
                        self.line_break();
                    }
                    for br in &chars[start..end] {
                        self.raw_break(*br);
                    }
                    self.indent_line();
                    self.whitespace = false;
                    self.indention = false;
                    start = end;
                }
            } else if ch.is_none_or(|ch| ch == ' ' || is_break(ch)) {
                let data: String = chars[start..end].iter().collect();
                self.write(&data);
                start = end;
            }
            if let Some(ch) = ch {
                spaces = ch == ' ';
                breaks = is_break(ch);
            }
        }
    }

    /// A line break written as the text holds it.
    fn raw_break(&mut self, br: char) {
        if br == '\n' {
            self.line_break();
        } else {
            self.whitespace = true;
            self.indention = true;
            self.column = 0;
            self.out.push(br);
        }
    }

    fn single_quoted(&mut self, text: &str, split: bool) {
        self.indicator("'", true, false, false);
        let chars: Vec<char> = text.chars().collect();
        let (mut spaces, mut breaks) = (false, false);
        let mut start = 0;
        for end in 0..=chars.len() {
            let ch = chars.get(end).copied();
            if spaces {
                if ch != Some(' ') {
                    if start + 1 == end
                        && self.column > BEST_WIDTH
                        && split
                        && start != 0
                        && end != chars.len()
                    {
                        self.indent_line();
                    } else {
                        let data: String = chars[start..end].iter().collect();
                        self.write(&data);
                    }
                    start = end;
                }
            } else if breaks {
                if !ch.is_some_and(is_break) {
                    if chars[start] == '\n' {
                        self.line_break();
                    }
                    for br in &chars[start..end] {
                        self.raw_break(*br);
                    }
                    self.indent_line();
                    start = end;
                }
            } else if ch.is_none_or(|ch| ch == ' ' || ch == '\'' || is_break(ch)) && start < end {
                let data: String = chars[start..end].iter().collect();
                self.write(&data);
                start = end;
            }
            if ch == Some('\'') {
                self.write("''");
                start = end + 1;
            }
            if let Some(ch) = ch {
                spaces = ch == ' ';
                breaks = is_break(ch);
            }
        }
        self.indicator("'", false, false, false);
    }

    fn double_quoted(&mut self, text: &str, split: bool) {
        self.indicator("\"", true, false, false);
        let chars: Vec<char> = text.chars().collect();
        let mut start = 0;
        for end in 0..=chars.len() {
            let ch = chars.get(end).copied();
            let escaped = ch.is_none_or(|ch| {
                matches!(
                    ch,
                    '"' | '\\' | '\u{85}' | '\u{2028}' | '\u{2029}' | '\u{FEFF}'
                ) || !(('\x20'..='\x7E').contains(&ch)
                    || (self.allow_unicode
                        && (('\u{A0}'..='\u{D7FF}').contains(&ch)
                            || ('\u{E000}'..='\u{FFFD}').contains(&ch))))
            });
            if escaped {
                if start < end {
                    let data: String = chars[start..end].iter().collect();
                    self.write(&data);
                    start = end;
                }
                if let Some(ch) = ch {
                    let data = escape(ch);
                    self.write(&data);
                    start = end + 1;
                }
            }
            // `start` is past `end` right after an escape, which PyYAML counts as a column less.
            let pending = end.cast_signed() - start.cast_signed();
            if 0 < end
                && end + 1 < chars.len()
                && (ch == Some(' ') || start >= end)
                && self.column.cast_signed() + pending > BEST_WIDTH.cast_signed()
                && split
            {
                let mut data: String = chars[start.min(end)..end].iter().collect();
                data.push('\\');
                if start < end {
                    start = end;
                }
                self.write(&data);
                self.indent_line();
                self.whitespace = false;
                self.indention = false;
                if chars.get(start) == Some(&' ') {
                    self.write("\\");
                }
            }
        }
        self.indicator("\"", false, false, false);
    }
}

fn is_break(ch: char) -> bool {
    matches!(ch, '\n' | '\u{85}' | '\u{2028}' | '\u{2029}')
}

fn is_blank_or_end(ch: Option<char>) -> bool {
    ch.is_none_or(|ch| {
        matches!(
            ch,
            '\0' | ' ' | '\t' | '\r' | '\n' | '\u{85}' | '\u{2028}' | '\u{2029}'
        )
    })
}

/// A character in double quotes, as PyYAML escapes it.
fn escape(ch: char) -> String {
    let short = match ch {
        '\0' => Some('0'),
        '\x07' => Some('a'),
        '\x08' => Some('b'),
        '\x09' => Some('t'),
        '\x0A' => Some('n'),
        '\x0B' => Some('v'),
        '\x0C' => Some('f'),
        '\x0D' => Some('r'),
        '\x1B' => Some('e'),
        '"' => Some('"'),
        '\\' => Some('\\'),
        '\u{85}' => Some('N'),
        '\u{A0}' => Some('_'),
        '\u{2028}' => Some('L'),
        '\u{2029}' => Some('P'),
        _ => None,
    };
    let code = u32::from(ch);
    match short {
        Some(letter) => format!("\\{letter}"),
        None if code <= 0xFF => format!("\\x{code:02X}"),
        None if code <= 0xFFFF => format!("\\u{code:04X}"),
        None => format!("\\U{code:08X}"),
    }
}

/// What PyYAML's `analyze_scalar` finds of a scalar's text: the styles it may take.
struct Analysis {
    empty: bool,
    multiline: bool,
    allow_flow_plain: bool,
    allow_block_plain: bool,
    allow_single_quoted: bool,
}

fn analyze(text: &str, allow_unicode: bool) -> Analysis {
    let chars: Vec<char> = text.chars().collect();
    if chars.is_empty() {
        return Analysis {
            empty: true,
            multiline: false,
            allow_flow_plain: false,
            allow_block_plain: true,
            allow_single_quoted: true,
        };
    }
    let (mut block_indicators, mut flow_indicators, mut line_breaks, mut special) =
        (false, false, false, false);
    let (mut leading_space, mut leading_break, mut trailing_space, mut trailing_break) =
        (false, false, false, false);
    let (mut break_space, mut space_break) = (false, false);
    if text.starts_with("---") || text.starts_with("...") {
        block_indicators = true;
        flow_indicators = true;
    }
    let mut preceded_by_whitespace = true;
    let mut followed_by_whitespace = chars.len() == 1 || is_blank_or_end(chars.get(1).copied());
    let (mut previous_space, mut previous_break) = (false, false);
    let last = chars.len() - 1;
    for (index, &ch) in chars.iter().enumerate() {
        if index == 0 {
            if "#,[]{}&*!|>'\"%@`".contains(ch) {
                flow_indicators = true;
                block_indicators = true;
            }
            if ch == '?' || ch == ':' {
                flow_indicators = true;
                if followed_by_whitespace {
                    block_indicators = true;
                }
            }
            if ch == '-' && followed_by_whitespace {
                flow_indicators = true;
                block_indicators = true;
            }
        } else {
            if ",?[]{}".contains(ch) {
                flow_indicators = true;
            }
            if ch == ':' {
                flow_indicators = true;
                if followed_by_whitespace {
                    block_indicators = true;
                }
            }
            if ch == '#' && preceded_by_whitespace {
                flow_indicators = true;
                block_indicators = true;
            }
        }
        if is_break(ch) {
            line_breaks = true;
        }
        if !(ch == '\n' || ('\x20'..='\x7E').contains(&ch)) {
            let printable = (ch == '\u{85}'
                || ('\u{A0}'..='\u{D7FF}').contains(&ch)
                || ('\u{E000}'..='\u{FFFD}').contains(&ch)
                || ('\u{10000}'..'\u{10FFFF}').contains(&ch))
                && ch != '\u{FEFF}';
            if !printable || !allow_unicode {
                special = true;
            }
        }
        if ch == ' ' {
            leading_space |= index == 0;
            trailing_space |= index == last;
            break_space |= previous_break;
            previous_space = true;
            previous_break = false;
        } else if is_break(ch) {
            leading_break |= index == 0;
            trailing_break |= index == last;
            space_break |= previous_space;
            previous_space = false;
            previous_break = true;
        } else {
            previous_space = false;
            previous_break = false;
        }
        preceded_by_whitespace = is_blank_or_end(Some(ch));
        // Of the next character: whether the one after it is a blank or the end.
        followed_by_whitespace =
            index + 2 >= chars.len() || is_blank_or_end(chars.get(index + 2).copied());
    }
    let (mut allow_flow_plain, mut allow_block_plain, mut allow_single_quoted) = (true, true, true);
    if leading_space || leading_break || trailing_space || trailing_break {
        allow_flow_plain = false;
        allow_block_plain = false;
    }
    if break_space {
        allow_flow_plain = false;
        allow_block_plain = false;
        allow_single_quoted = false;
    }
    if space_break || special {
        allow_flow_plain = false;
        allow_block_plain = false;
        allow_single_quoted = false;
    }
    if line_breaks {
        allow_flow_plain = false;
        allow_block_plain = false;
    }
    if flow_indicators {
        allow_flow_plain = false;
    }
    if block_indicators {
        allow_block_plain = false;
    }
    Analysis {
        empty: false,
        multiline: line_breaks,
        allow_flow_plain,
        allow_block_plain,
        allow_single_quoted,
    }
}

/// The YAML 1.1 implicit types PyYAML resolves a plain scalar to, each with the first characters
/// it is tried on.
static RESOLVERS: LazyLock<Vec<(&'static str, &'static str, Regex)>> = LazyLock::new(|| {
    let pattern = |text: &str| Regex::new(text).expect("regex");
    vec![
        (
            "bool",
            "yYnNtTfFoO",
            pattern(
                r"^(?:yes|Yes|YES|no|No|NO|true|True|TRUE|false|False|FALSE|on|On|ON|off|Off|OFF)$",
            ),
        ),
        (
            "float",
            "-+0123456789.",
            pattern(
                r"^(?:[-+]?(?:[0-9][0-9_]*)\.[0-9_]*(?:[eE][-+][0-9]+)?|\.[0-9][0-9_]*(?:[eE][-+][0-9]+)?|[-+]?[0-9][0-9_]*(?::[0-5]?[0-9])+\.[0-9_]*|[-+]?\.(?:inf|Inf|INF)|\.(?:nan|NaN|NAN))$",
            ),
        ),
        (
            "int",
            "-+0123456789",
            pattern(
                r"^(?:[-+]?0b[0-1_]+|[-+]?0[0-7_]+|[-+]?(?:0|[1-9][0-9_]*)|[-+]?0x[0-9a-fA-F_]+|[-+]?[1-9][0-9_]*(?::[0-5]?[0-9])+)$",
            ),
        ),
        ("merge", "<", pattern(r"^(?:<<)$")),
        ("null", "~nN", pattern(r"^(?:~|null|Null|NULL|)$")),
        (
            "timestamp",
            "0123456789",
            pattern(
                r"^(?:[0-9][0-9][0-9][0-9]-[0-9][0-9]-[0-9][0-9]|[0-9][0-9][0-9][0-9]-[0-9][0-9]?-[0-9][0-9]?(?:[Tt]|[ \t]+)[0-9][0-9]?:[0-9][0-9]:[0-9][0-9](?:\.[0-9]*)?(?:[ \t]*(?:Z|[-+][0-9][0-9]?(?::[0-9][0-9])?))?)$",
            ),
        ),
        ("value", "=", pattern(r"^(?:=)$")),
        ("yaml", "!&*", pattern(r"^(?:!|&|\*)$")),
    ]
});

/// Whether PyYAML reads `text`, written plain, back as a string: no implicit type claims it.
fn reads_as_string(text: &str) -> bool {
    let first = text.chars().next();
    // Python's `$` also matches before a final line break.
    let candidates = [Some(text), text.strip_suffix('\n')];
    !RESOLVERS.iter().any(|(_, starts, pattern)| {
        let applies = first.map_or(starts.contains('~'), |ch| starts.contains(ch));
        applies
            && candidates
                .iter()
                .flatten()
                .any(|candidate| pattern.is_match(candidate))
    })
}

/// A value of the document as PyYAML's `SafeRepresenter` gives it to the emitter.
fn represent(value: &Value) -> Scalar {
    match value {
        Value::Null => Scalar {
            text: "null".into(),
            plain_implicit: true,
        },
        Value::Bool(flag) => Scalar {
            text: if *flag { "true" } else { "false" }.into(),
            plain_implicit: true,
        },
        Value::Number(number) => {
            let text = if let Some(float) = number.as_f64().filter(|_| number.is_f64()) {
                float_text(float)
            } else {
                number.to_string()
            };
            Scalar {
                text,
                plain_implicit: true,
            }
        }
        Value::String(text) => Scalar {
            text: text.clone(),
            plain_implicit: reads_as_string(text),
        },
        // Collections are written by the emitter itself.
        Value::Array(_) | Value::Object(_) => Scalar {
            text: String::new(),
            plain_implicit: false,
        },
    }
}

/// A float as PyYAML writes it: Python's `repr`, lower-cased, with `.0` before an exponent of a
/// mantissa that has no point.
#[must_use]
pub fn float_text(value: f64) -> String {
    if value.is_nan() {
        return ".nan".into();
    }
    if value.is_infinite() {
        return if value > 0.0 { ".inf" } else { "-.inf" }.into();
    }
    let text = python_repr(value);
    if !text.contains('.') && text.contains('e') {
        text.replacen('e', ".0e", 1)
    } else {
        text
    }
}

/// Python's `str()` of a document's value: text as it is, and anything else as its `repr`.
#[must_use]
pub fn python_str(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        other => python_value_repr(other),
    }
}

fn python_value_repr(value: &Value) -> String {
    match value {
        Value::Null => "None".into(),
        Value::Bool(flag) => if *flag { "True" } else { "False" }.into(),
        Value::Number(number) if number.is_f64() => {
            let float = number.as_f64().unwrap_or_default();
            if float.is_finite() {
                python_repr(float)
            } else if float.is_nan() {
                "nan".into()
            } else if float > 0.0 {
                "inf".into()
            } else {
                "-inf".into()
            }
        }
        Value::Number(number) => number.to_string(),
        Value::String(text) => {
            // `repr` quotes with `'` unless the text holds one and no `"`.
            let quote = if text.contains('\'') && !text.contains('"') {
                '"'
            } else {
                '\''
            };
            let mut out = String::from(quote);
            for ch in text.chars() {
                match ch {
                    '\\' => out.push_str("\\\\"),
                    '\n' => out.push_str("\\n"),
                    '\r' => out.push_str("\\r"),
                    '\t' => out.push_str("\\t"),
                    _ if ch == quote => {
                        out.push('\\');
                        out.push(ch);
                    }
                    _ if (ch as u32) < 0x20 || ch as u32 == 0x7f => {
                        out.push_str(&format!("\\x{:02x}", ch as u32));
                    }
                    _ => out.push(ch),
                }
            }
            out.push(quote);
            out
        }
        Value::Array(items) => format!(
            "[{}]",
            items
                .iter()
                .map(python_value_repr)
                .collect::<Vec<_>>()
                .join(", ")
        ),
        Value::Object(map) => format!(
            "{{{}}}",
            map.iter()
                .map(|(key, item)| format!(
                    "{}: {}",
                    python_value_repr(&Value::String(key.clone())),
                    python_value_repr(item)
                ))
                .collect::<Vec<_>>()
                .join(", ")
        ),
    }
}

/// Python's `repr` of a finite float: the shortest digits that read back as it, in positional
/// notation for decimal exponents from -4 to 15 and in scientific notation otherwise.
#[must_use]
pub fn python_repr(value: f64) -> String {
    // Rust's `{:e}` gives the same shortest digits: `d.ddde<exponent>`.
    let scientific = format!("{value:e}");
    let (mantissa, exponent) = scientific
        .split_once('e')
        .unwrap_or((scientific.as_str(), "0"));
    let exponent: i32 = exponent.parse().unwrap_or(0);
    let negative = mantissa.starts_with('-');
    let digits: String = mantissa.chars().filter(char::is_ascii_digit).collect();
    let digits = if digits.len() > 1 {
        digits.trim_end_matches('0').to_owned()
    } else {
        digits
    };
    let digits = if digits.is_empty() {
        "0".to_owned()
    } else {
        digits
    };
    let mut out = String::new();
    if negative {
        out.push('-');
    }
    if (-4..16).contains(&exponent) {
        let point = exponent + 1;
        if point <= 0 {
            out.push_str("0.");
            out.push_str(&"0".repeat(usize::try_from(-point).unwrap_or(0)));
            out.push_str(&digits);
        } else {
            let point = usize::try_from(point).unwrap_or(0);
            if digits.len() <= point {
                out.push_str(&digits);
                out.push_str(&"0".repeat(point - digits.len()));
                out.push_str(".0");
            } else {
                out.push_str(&digits[..point]);
                out.push('.');
                out.push_str(&digits[point..]);
            }
        }
    } else {
        out.push_str(&digits[..1]);
        if digits.len() > 1 {
            out.push('.');
            out.push_str(&digits[1..]);
        }
        let sign = if exponent < 0 { '-' } else { '+' };
        let _ = write!(out, "e{sign}{:02}", exponent.unsigned_abs());
    }
    out
}
