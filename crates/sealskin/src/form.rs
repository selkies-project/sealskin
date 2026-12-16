// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Request bodies taken as the Python server's pydantic models take them, in lax mode: a switch
//! from `true`, `1`, or `"yes"`, a whole number from `3.0` or `"3"`, a number from a whole one
//! (written back as a float), text from text alone, and a list from a list. What a model does not
//! name is dropped, what it names comes back in its order with its default where the body leaves
//! it out, and anything else is refused with pydantic's own account of it ([`Invalid`]): its error
//! types, messages, contexts, and `str(ValidationError)` with the input's `repr`, as pydantic
//! 2.14 writes them, or the list FastAPI answers a route's 422 with.

use std::cmp::Ordering;
use std::fmt;

use serde_json::{Map, Number, Value, json};

/// The pydantic release whose messages these are; its documentation's address names it.
const PYDANTIC: &str = "2.14";

/// What a field takes.
#[derive(Clone, Copy, Debug)]
pub enum Kind {
    /// `bool`.
    Bool,
    /// `int`.
    Int,
    /// `float`.
    Float,
    /// `str`.
    Text,
    /// `list[str]`.
    Texts,
    /// `Any`.
    Any,
    /// `dict[str, Any]`.
    Dict,
    /// A nested model: its class name and its fields.
    Model(&'static str, fn() -> Vec<Field>),
    /// A list of a nested model: its class name and its fields.
    Models(&'static str, fn() -> Vec<Field>),
}

/// Why a model's own check refused a value: pydantic's error type, message, and context.
#[derive(Clone, Debug, PartialEq)]
pub struct Fault {
    /// The error type.
    pub kind: &'static str,
    /// The message.
    pub msg: String,
    /// The context FastAPI lists, if any.
    pub ctx: Option<Value>,
}

impl Fault {
    /// A validator's `ValueError(message)`.
    #[must_use]
    pub fn value(message: &str) -> Self {
        Self {
            kind: "value_error",
            msg: format!("Value error, {message}"),
            ctx: Some(json!({ "error": {} })),
        }
    }

    /// An error of another type.
    #[must_use]
    pub fn new(kind: &'static str, msg: &str, ctx: Option<Value>) -> Self {
        Self {
            kind,
            msg: msg.to_owned(),
            ctx,
        }
    }
}

/// One field of a model.
#[derive(Clone, Debug)]
pub struct Field {
    /// Its name.
    pub name: &'static str,
    /// What it takes.
    pub kind: Kind,
    /// Whether `None` is taken.
    pub optional: bool,
    /// Its default; none for a field the body must carry.
    pub default: Option<Value>,
    /// The regular expression text must match, as the Python model writes it.
    pub pattern: Option<&'static str>,
    /// The only texts a `Literal` takes.
    pub literal: Option<&'static [&'static str]>,
    /// The fewest and most characters text, or items a list, may have.
    pub length: Option<(usize, usize)>,
    /// What a number must be above, and at most.
    pub range: Option<(f64, f64)>,
    /// The model's own check of the value taken, which may change it, or why it is refused.
    pub check: Option<fn(Value) -> Result<Value, Fault>>,
}

impl Field {
    const fn new(name: &'static str, kind: Kind, optional: bool, default: Option<Value>) -> Self {
        Self {
            name,
            kind,
            optional,
            default,
            pattern: None,
            literal: None,
            length: None,
            range: None,
            check: None,
        }
    }

    /// A field the body must carry.
    #[must_use]
    pub const fn required(name: &'static str, kind: Kind) -> Self {
        Self::new(name, kind, false, None)
    }

    /// A field with a default.
    #[must_use]
    pub const fn with_default(name: &'static str, kind: Kind, default: Value) -> Self {
        Self::new(name, kind, false, Some(default))
    }

    /// A field that also takes `None`, its default.
    #[must_use]
    pub const fn optional(name: &'static str, kind: Kind) -> Self {
        Self::new(name, kind, true, Some(Value::Null))
    }

    /// The field, its text or list held to between `fewest` and `most` characters or items.
    #[must_use]
    pub const fn length(mut self, fewest: usize, most: usize) -> Self {
        self.length = Some((fewest, most));
        self
    }

    /// The field, its number held above `floor` and to `most` at most.
    #[must_use]
    pub const fn above(mut self, floor: f64, most: f64) -> Self {
        self.range = Some((floor, most));
        self
    }

    /// The field, its value passed through the model's own check.
    #[must_use]
    pub const fn checked(mut self, check: fn(Value) -> Result<Value, Fault>) -> Self {
        self.check = Some(check);
        self
    }

    /// The field, its text held to a pattern.
    #[must_use]
    pub const fn matching(mut self, pattern: &'static str) -> Self {
        self.pattern = Some(pattern);
        self
    }

    /// The field, a `Literal` of these texts.
    #[must_use]
    pub const fn one_of(mut self, texts: &'static [&'static str]) -> Self {
        self.literal = Some(texts);
        self
    }
}

/// One error as pydantic reports it.
#[derive(Clone, Debug, PartialEq)]
pub struct Error {
    /// The error type.
    pub kind: &'static str,
    /// Where: field names and list indices.
    pub loc: Vec<Value>,
    /// The message.
    pub msg: String,
    /// The value refused.
    pub input: Value,
    /// The error's context, if it has one.
    pub ctx: Option<Value>,
}

/// What pydantic would refuse: a model's `ValidationError`.
#[derive(Clone, Debug, PartialEq)]
pub struct Invalid {
    /// The model's class name.
    pub model: String,
    /// Each error, in the order pydantic finds them.
    pub errors: Vec<Error>,
}

impl Invalid {
    /// The list FastAPI answers a route's 422 with: each error, its place under `prefix`.
    #[must_use]
    pub fn detail(&self, prefix: &str) -> Value {
        Value::Array(
            self.errors
                .iter()
                .map(|error| listed(error, prefix))
                .collect(),
        )
    }
}

/// An error as FastAPI lists it, its place under `prefix` where there is one.
#[must_use]
pub fn listed(error: &Error, prefix: &str) -> Value {
    let mut loc = if prefix.is_empty() {
        Vec::new()
    } else {
        vec![Value::from(prefix)]
    };
    loc.extend(error.loc.iter().cloned());
    let mut item =
        json!({ "type": error.kind, "loc": loc, "msg": error.msg, "input": error.input });
    if let (Some(ctx), Value::Object(item)) = (&error.ctx, &mut item) {
        item.insert("ctx".into(), ctx.clone());
    }
    item
}

impl fmt::Display for Invalid {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let count = self.errors.len();
        let plural = if count == 1 { "" } else { "s" };
        write!(
            formatter,
            "{count} validation error{plural} for {}",
            self.model
        )?;
        for error in &self.errors {
            let loc: Vec<String> = error
                .loc
                .iter()
                .map(|part| {
                    part.as_str()
                        .map_or_else(|| part.to_string(), str::to_owned)
                })
                .collect();
            if !loc.is_empty() {
                write!(formatter, "\n{}", loc.join("."))?;
            }
            write!(
                formatter,
                "\n  {} [type={}, input_value={}, input_type={}]\n    For further information visit https://errors.pydantic.dev/{PYDANTIC}/v/{}",
                error.msg,
                error.kind,
                truncated(&repr(&error.input)),
                python_type(&error.input),
                error.kind,
            )?;
        }
        Ok(())
    }
}

/// pydantic's cut of a long `repr`: its first 25 and last 24 characters.
fn truncated(text: &str) -> String {
    let count = text.chars().count();
    if count <= 50 {
        return text.to_owned();
    }
    let head: String = text.chars().take(25).collect();
    let tail: String = text.chars().skip(count - 24).collect();
    format!("{head}...{tail}")
}

/// The name of the Python type JSON reads `value` as.
#[must_use]
pub fn python_type(value: &Value) -> &'static str {
    match value {
        Value::Null => "NoneType",
        Value::Bool(_) => "bool",
        Value::Number(number) if number.is_f64() => "float",
        Value::Number(_) => "int",
        Value::String(_) => "str",
        Value::Array(_) => "list",
        Value::Object(_) => "dict",
    }
}

/// Python's `repr` of what JSON reads `value` as.
#[must_use]
pub fn repr(value: &Value) -> String {
    match value {
        Value::Null => "None".into(),
        Value::Bool(true) => "True".into(),
        Value::Bool(false) => "False".into(),
        Value::Number(number) => number
            .as_f64()
            .filter(|_| number.is_f64())
            .map_or_else(|| number.to_string(), python_float),
        Value::String(text) => python_str(text),
        Value::Array(items) => format!(
            "[{}]",
            items.iter().map(repr).collect::<Vec<_>>().join(", ")
        ),
        Value::Object(object) => format!(
            "{{{}}}",
            object
                .iter()
                .map(|(key, item)| format!("{}: {}", python_str(key), repr(item)))
                .collect::<Vec<_>>()
                .join(", ")
        ),
    }
}

/// Python's `repr` of a float: the shortest digits that read back, fixed from 1e-4 up to 1e16.
#[must_use]
pub fn python_float(number: f64) -> String {
    if number.is_nan() {
        return "nan".into();
    }
    if number.is_infinite() {
        return if number > 0.0 { "inf" } else { "-inf" }.into();
    }
    // `{:e}` is the shortest round trip: `d[.ddd]e<exponent>`.
    let scientific = format!("{:e}", number.abs());
    let (mantissa, exponent) = scientific.split_once('e').unwrap_or((&scientific, "0"));
    let exponent: i32 = exponent.parse().unwrap_or(0);
    let digits: String = mantissa.chars().filter(char::is_ascii_digit).collect();
    let sign = if number.is_sign_negative() { "-" } else { "" };
    if (-4..16).contains(&exponent) {
        let point = exponent + 1;
        let text = if point <= 0 {
            format!("0.{}{digits}", "0".repeat(point.unsigned_abs() as usize))
        } else {
            let point = point as usize;
            if digits.len() <= point {
                format!("{digits}{}.0", "0".repeat(point - digits.len()))
            } else {
                format!("{}.{}", &digits[..point], &digits[point..])
            }
        };
        format!("{sign}{text}")
    } else {
        let mantissa = if digits.len() == 1 {
            digits
        } else {
            format!("{}.{}", &digits[..1], &digits[1..])
        };
        let mark = if exponent < 0 { '-' } else { '+' };
        format!("{sign}{mantissa}e{mark}{:02}", exponent.unsigned_abs())
    }
}

/// Whether Python's `str.isprintable` holds for `character`, as far as the general categories it
/// refuses (Cc, Cf, Co, Zl, Zp, and Zs but the space) go; unassigned code points read as printable.
fn printable(character: char) -> bool {
    let code = u32::from(character);
    !(character.is_control()
        || matches!(code,
            0xa0 | 0xad | 0x600..=0x605 | 0x61c | 0x6dd | 0x70f | 0x890..=0x891 | 0x8e2
            | 0x1680 | 0x180e | 0x2000..=0x200f | 0x2028..=0x202f | 0x205f..=0x2064
            | 0x2066..=0x206f | 0x3000 | 0xe000..=0xf8ff | 0xfeff | 0xfff9..=0xfffb
            | 0x110bd | 0x110cd | 0x13430..=0x1343f | 0x1bca0..=0x1bca3 | 0x1d173..=0x1d17a
            | 0xe0001 | 0xe0020..=0xe007f | 0xf0000..=0xffffd | 0x100000..=0x10fffd))
}

/// Python's `repr` of a string.
#[must_use]
pub fn python_str(text: &str) -> String {
    let quote = if text.contains('\'') && !text.contains('"') {
        '"'
    } else {
        '\''
    };
    let mut out = String::with_capacity(text.len() + 2);
    out.push(quote);
    for character in text.chars() {
        match character {
            '\\' => out.push_str("\\\\"),
            '\t' => out.push_str("\\t"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            _ if character == quote => {
                out.push('\\');
                out.push(character);
            }
            _ if character == ' ' || (character.is_ascii() && !character.is_ascii_control()) => {
                out.push(character);
            }
            _ if !character.is_ascii() && printable(character) => out.push(character),
            _ => {
                let code = u32::from(character);
                if code <= 0xff {
                    out.push_str(&format!("\\x{code:02x}"));
                } else if code <= 0xffff {
                    out.push_str(&format!("\\u{code:04x}"));
                } else {
                    out.push_str(&format!("\\U{code:08x}"));
                }
            }
        }
    }
    out.push(quote);
    out
}

const TRUE_WORDS: [&str; 6] = ["1", "on", "t", "true", "y", "yes"];
const FALSE_WORDS: [&str; 6] = ["0", "off", "f", "false", "n", "no"];

fn whole(number: f64) -> Option<Value> {
    // Within i64, where a float holds every whole number exactly up to 2^53.
    (number.fract() == 0.0 && number.abs() < 9.223_372_036_854_775e18).then(|| {
        #[expect(clippy::cast_possible_truncation, reason = "a whole number within i64")]
        Value::from(number as i64)
    })
}

fn float(number: f64) -> Option<Value> {
    Number::from_f64(number).map(Value::Number)
}

/// Text as Python's `int` and `float` read digits: `_` only between two digits, dropped.
fn digits_of(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    for (index, &byte) in bytes.iter().enumerate() {
        if byte == b'_' {
            let between = index > 0
                && bytes[index - 1].is_ascii_digit()
                && bytes.get(index + 1).is_some_and(u8::is_ascii_digit);
            if !between {
                return None;
            }
        } else {
            out.push(char::from(byte));
        }
    }
    Some(out)
}

/// A whole number from text as pydantic reads one: Python's `int` of the text without its
/// surrounding white space, and a decimal point followed by zeros alone taken too.
fn int_text(text: &str) -> Option<Value> {
    let text = digits_of(text.trim())?;
    let (whole_part, fraction) = text.split_once('.').unwrap_or((&text, ""));
    if !fraction.bytes().all(|byte| byte == b'0') {
        return None;
    }
    let unsigned = whole_part.strip_prefix(['+', '-']).unwrap_or(whole_part);
    if unsigned.is_empty() || !unsigned.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    whole_part
        .trim_start_matches('+')
        .parse::<i64>()
        .ok()
        .map(Value::from)
}

/// A number from text as Python's `float` reads one; a value JSON cannot hold is refused.
fn float_text(text: &str) -> Option<Value> {
    let text = digits_of(text.trim())?;
    let body = text.strip_prefix(['+', '-']).unwrap_or(&text);
    let numeric = !body.is_empty()
        && body
            .bytes()
            .all(|byte| byte.is_ascii_digit() || matches!(byte, b'.' | b'e' | b'E' | b'+' | b'-'))
        && body.bytes().any(|byte| byte.is_ascii_digit());
    if !numeric {
        return None;
    }
    text.parse::<f64>()
        .ok()
        .filter(|number| number.is_finite())
        .and_then(float)
}

/// `nan`, `inf`, or `infinity` (any case, signed) as Python's `float` reads them; JSON holds none.
fn non_finite(text: &str) -> Option<f64> {
    let text = text.trim().to_lowercase();
    let (negative, body) = match text.strip_prefix('-') {
        Some(body) => (true, body),
        None => (false, text.strip_prefix('+').unwrap_or(&text)),
    };
    let number = match body {
        "nan" => f64::NAN,
        "inf" | "infinity" => f64::INFINITY,
        _ => return None,
    };
    Some(if negative { -number } else { number })
}

/// An error at `loc` of `kind` with pydantic's own message for it.
fn error(kind: &'static str, msg: &str, loc: &[Value], input: &Value, ctx: Option<Value>) -> Error {
    Error {
        kind,
        loc: loc.to_vec(),
        msg: msg.to_owned(),
        input: input.clone(),
        ctx,
    }
}

/// A value as a field of a scalar `kind` takes it, or pydantic's error type and message.
fn coerce(kind: Kind, value: &Value) -> Result<Value, (&'static str, &'static str)> {
    const BOOL: (&str, &str) = ("bool_type", "Input should be a valid boolean");
    const BOOL_PARSING: (&str, &str) = (
        "bool_parsing",
        "Input should be a valid boolean, unable to interpret input",
    );
    const INT: (&str, &str) = ("int_type", "Input should be a valid integer");
    const FLOAT: (&str, &str) = ("float_type", "Input should be a valid number");
    match (kind, value) {
        (Kind::Bool, Value::Bool(_)) => Ok(value.clone()),
        (Kind::Bool, Value::Number(number)) => match number.as_f64() {
            Some(0.0) => Ok(Value::Bool(false)),
            Some(1.0) => Ok(Value::Bool(true)),
            Some(other) if number.is_f64() && other.fract() != 0.0 => Err(BOOL),
            _ => Err(BOOL_PARSING),
        },
        (Kind::Bool, Value::String(text)) => {
            let lowered = text.to_lowercase();
            if TRUE_WORDS.contains(&lowered.as_str()) {
                Ok(Value::Bool(true))
            } else if FALSE_WORDS.contains(&lowered.as_str()) {
                Ok(Value::Bool(false))
            } else {
                Err(BOOL_PARSING)
            }
        }
        (Kind::Bool, _) => Err(BOOL),
        (Kind::Int, Value::Bool(flag)) => Ok(Value::from(i64::from(*flag))),
        (Kind::Int, Value::Number(number)) if number.is_i64() || number.is_u64() => {
            Ok(value.clone())
        }
        (Kind::Int, Value::Number(number)) => number.as_f64().and_then(whole).ok_or((
            "int_from_float",
            "Input should be a valid integer, got a number with a fractional part",
        )),
        (Kind::Int, Value::String(text)) => int_text(text).ok_or((
            "int_parsing",
            "Input should be a valid integer, unable to parse string as an integer",
        )),
        (Kind::Int, _) => Err(INT),
        (Kind::Float, Value::Bool(flag)) => float(f64::from(u8::from(*flag))).ok_or(FLOAT),
        (Kind::Float, Value::Number(number)) => number.as_f64().and_then(float).ok_or(FLOAT),
        (Kind::Float, Value::String(text)) => float_text(text).ok_or((
            "float_parsing",
            "Input should be a valid number, unable to parse string as a number",
        )),
        (Kind::Float, _) => Err(FLOAT),
        (Kind::Text, Value::String(_)) => Ok(value.clone()),
        (Kind::Text, _) => Err(("string_type", "Input should be a valid string")),
        (Kind::Dict, Value::Object(_)) => Ok(value.clone()),
        (Kind::Dict, _) => Err(("dict_type", "Input should be a valid dictionary")),
        (Kind::Any, _) => Ok(value.clone()),
        (Kind::Texts | Kind::Model(..) | Kind::Models(..), _) => {
            unreachable!("lists and models are taken by `take`")
        }
    }
}

/// A bound as Python wrote it in the model: a whole number without a decimal point.
fn bound(number: f64) -> String {
    whole(number).map_or_else(|| python_float(number), |whole| whole.to_string())
}

/// A bound in an error's context: a float for a float field, else as written.
fn bound_value(kind: Kind, number: f64) -> Value {
    match kind {
        Kind::Float => float(number).unwrap_or(Value::Null),
        _ => whole(number)
            .or_else(|| float(number))
            .unwrap_or(Value::Null),
    }
}

fn plural(count: usize) -> &'static str {
    if count == 1 { "" } else { "s" }
}

/// A number held to `range` as pydantic holds it: the upper bound first, so `nan` fails there.
fn bounded(
    kind: Kind,
    (floor, most): (f64, f64),
    number: f64,
    input: &Value,
    loc: &[Value],
) -> Option<Error> {
    if !matches!(
        number.partial_cmp(&most),
        Some(Ordering::Less | Ordering::Equal)
    ) {
        return Some(error(
            "less_than_equal",
            &format!("Input should be less than or equal to {}", bound(most)),
            loc,
            input,
            Some(json!({ "le": bound_value(kind, most) })),
        ));
    }
    if number.partial_cmp(&floor) != Some(Ordering::Greater) {
        return Some(error(
            "greater_than",
            &format!("Input should be greater than {}", bound(floor)),
            loc,
            input,
            Some(json!({ "gt": bound_value(kind, floor) })),
        ));
    }
    None
}

/// A list's length held to the field's, before its items are read, as pydantic holds it.
fn list_length(field: &Field, items: &[Value], input: &Value, loc: &[Value]) -> Option<Error> {
    let (fewest, most) = field.length?;
    let count = items.len();
    if count < fewest {
        return Some(error(
            "too_short",
            &format!(
                "List should have at least {fewest} item{} after validation, not {count}",
                plural(fewest)
            ),
            loc,
            input,
            Some(json!({ "field_type": "List", "min_length": fewest, "actual_length": count })),
        ));
    }
    if count > most {
        return Some(error(
            "too_long",
            &format!(
                "List should have at most {most} item{} after validation, not {count}",
                plural(most)
            ),
            loc,
            input,
            Some(json!({ "field_type": "List", "max_length": most, "actual_length": count })),
        ));
    }
    None
}

/// The constraints of `field` on the value it took, or the first it fails.
fn constrain(field: &Field, value: &Value, input: &Value, loc: &[Value]) -> Option<Error> {
    if let (Some((fewest, most)), Value::String(text)) = (field.length, value) {
        let count = text.chars().count();
        if count < fewest {
            return Some(error(
                "string_too_short",
                &format!(
                    "String should have at least {fewest} character{}",
                    plural(fewest)
                ),
                loc,
                input,
                Some(json!({ "min_length": fewest })),
            ));
        }
        if count > most {
            return Some(error(
                "string_too_long",
                &format!(
                    "String should have at most {most} character{}",
                    plural(most)
                ),
                loc,
                input,
                Some(json!({ "max_length": most })),
            ));
        }
    }
    if let (Some(pattern), Value::String(text)) = (field.pattern, value)
        && !regex::Regex::new(pattern).is_ok_and(|compiled| compiled.is_match(text))
    {
        return Some(error(
            "string_pattern_mismatch",
            &format!("String should match pattern '{pattern}'"),
            loc,
            input,
            Some(json!({ "pattern": pattern })),
        ));
    }
    let (range, number) = (field.range?, value.as_f64()?);
    bounded(field.kind, range, number, input, loc)
}

/// pydantic's `Literal` message: each text's `repr`, the last after `or`.
fn expected(texts: &[&str]) -> String {
    let quoted: Vec<String> = texts.iter().map(|text| python_str(text)).collect();
    match quoted.split_last() {
        Some((last, rest)) if !rest.is_empty() => format!("{} or {last}", rest.join(", ")),
        Some((last, _)) => last.clone(),
        None => String::new(),
    }
}

fn take(field: &Field, value: &Value, loc: &[Value], errors: &mut Vec<Error>) -> Option<Value> {
    let at = |index: usize| {
        let mut inner = loc.to_vec();
        inner.push(Value::from(index));
        inner
    };
    if let Some(texts) = field.literal
        && !value.as_str().is_some_and(|text| texts.contains(&text))
    {
        let wanted = expected(texts);
        errors.push(error(
            "literal_error",
            &format!("Input should be {wanted}"),
            loc,
            value,
            Some(json!({ "expected": wanted })),
        ));
        return None;
    }
    let taken = match field.kind {
        Kind::Model(class, fields) => match value {
            Value::Object(body) => Value::Object(collect(&fields(), body, loc, errors)?),
            _ => {
                errors.push(model_type(class, loc, value));
                return None;
            }
        },
        Kind::Models(class, fields) => match value {
            Value::Array(items) => {
                if let Some(refused) = list_length(field, items, value, loc) {
                    errors.push(refused);
                    return None;
                }
                let fields = fields();
                let before = errors.len();
                let taken: Vec<Value> = items
                    .iter()
                    .enumerate()
                    .filter_map(|(index, item)| match item {
                        Value::Object(body) => {
                            collect(&fields, body, &at(index), errors).map(Value::Object)
                        }
                        _ => {
                            errors.push(model_type(class, &at(index), item));
                            None
                        }
                    })
                    .collect();
                if errors.len() > before {
                    return None;
                }
                Value::Array(taken)
            }
            _ => {
                errors.push(error(
                    "list_type",
                    "Input should be a valid list",
                    loc,
                    value,
                    None,
                ));
                return None;
            }
        },
        Kind::Texts => match value {
            Value::Array(items) => {
                if let Some(refused) = list_length(field, items, value, loc) {
                    errors.push(refused);
                    return None;
                }
                let before = errors.len();
                for (index, item) in items.iter().enumerate() {
                    if !item.is_string() {
                        errors.push(error(
                            "string_type",
                            "Input should be a valid string",
                            &at(index),
                            item,
                            None,
                        ));
                    }
                }
                if errors.len() > before {
                    return None;
                }
                value.clone()
            }
            _ => {
                errors.push(error(
                    "list_type",
                    "Input should be a valid list",
                    loc,
                    value,
                    None,
                ));
                return None;
            }
        },
        Kind::Float
            if field.range.is_some() && float_text(value.as_str().unwrap_or("x")).is_none() =>
        {
            if let Some(number) = value.as_str().and_then(non_finite) {
                let refused = bounded(
                    field.kind,
                    field.range.unwrap_or_default(),
                    number,
                    value,
                    loc,
                )
                .unwrap_or_else(|| {
                    error(
                        "float_parsing",
                        "Input should be a valid number, unable to parse string as a number",
                        loc,
                        value,
                        None,
                    )
                });
                errors.push(refused);
                return None;
            }
            match coerce(Kind::Float, value) {
                Ok(value) => value,
                Err((kind, msg)) => {
                    errors.push(error(kind, msg, loc, value, None));
                    return None;
                }
            }
        }
        kind => match coerce(kind, value) {
            Ok(value) => value,
            Err((kind, msg)) => {
                errors.push(error(kind, msg, loc, value, None));
                return None;
            }
        },
    };
    if let Some(refused) = constrain(field, &taken, value, loc) {
        errors.push(refused);
        return None;
    }
    match field.check.map_or(Ok(taken.clone()), |check| check(taken)) {
        Ok(value) => Some(value),
        Err(fault) => {
            errors.push(Error {
                kind: fault.kind,
                loc: loc.to_vec(),
                msg: fault.msg,
                input: value.clone(),
                ctx: fault.ctx,
            });
            None
        }
    }
}

fn model_type(class: &str, loc: &[Value], value: &Value) -> Error {
    error(
        "model_type",
        &format!("Input should be a valid dictionary or instance of {class}"),
        loc,
        value,
        Some(json!({ "class_name": class })),
    )
}

fn collect(
    fields: &[Field],
    body: &Map<String, Value>,
    prefix: &[Value],
    errors: &mut Vec<Error>,
) -> Option<Map<String, Value>> {
    let before = errors.len();
    let mut taken = Map::new();
    for field in fields {
        let mut loc = prefix.to_vec();
        loc.push(Value::from(field.name));
        let value = match (body.get(field.name), &field.default) {
            (None, Some(default)) => Some(default.clone()),
            (None, None) => {
                errors.push(error(
                    "missing",
                    "Field required",
                    &loc,
                    &Value::Object(body.clone()),
                    None,
                ));
                None
            }
            (Some(Value::Null), _) if field.optional => Some(Value::Null),
            (Some(value), _) => take(field, value, &loc, errors),
        };
        if let Some(value) = value {
            taken.insert(field.name.into(), value);
        }
    }
    (errors.len() == before).then_some(taken)
}

/// A body as a model takes it: its fields in order, defaults filling what it leaves out.
///
/// # Errors
///
/// What pydantic would refuse, error by error.
pub fn check(
    model: &str,
    fields: &[Field],
    body: &Map<String, Value>,
) -> Result<Map<String, Value>, Invalid> {
    let mut errors = Vec::new();
    collect(fields, body, &[], &mut errors).ok_or_else(|| Invalid {
        model: model.to_owned(),
        errors,
    })
}

/// A body as a model takes it, as [`check`] does.
///
/// # Errors
///
/// What pydantic would refuse, as `str(ValidationError)` writes it.
pub fn validate(
    model: &str,
    fields: &[Field],
    body: &Map<String, Value>,
) -> Result<Map<String, Value>, String> {
    check(model, fields, body).map_err(|invalid| invalid.to_string())
}

/// A model's own check of the whole model failing with `message`, as pydantic writes it.
#[must_use]
pub fn model_error(model: &str, message: &str, body: &Map<String, Value>) -> Invalid {
    let fault = Fault::value(message);
    Invalid {
        model: model.to_owned(),
        errors: vec![Error {
            kind: fault.kind,
            loc: Vec::new(),
            msg: fault.msg,
            input: Value::Object(body.clone()),
            ctx: fault.ctx,
        }],
    }
}

#[cfg(test)]
mod tests;

/// Where and why Python's `json.loads` of `text` fails, as CPython's decoder reports it: the
/// character index and the message; none where it reads the text.
#[must_use]
pub fn json_error(text: &str) -> Option<(usize, &'static str)> {
    let chars: Vec<char> = text.chars().collect();
    let start = skip(&chars, 0);
    let end = match value_at(&chars, start) {
        Ok(end) => end,
        Err(None) => return Some((start, "Expecting value")),
        Err(Some(failure)) => return Some(failure),
    };
    let end = skip(&chars, end);
    (end != chars.len()).then_some((end, "Extra data"))
}

fn skip(chars: &[char], mut at: usize) -> usize {
    while chars
        .get(at)
        .is_some_and(|c| matches!(c, ' ' | '\t' | '\n' | '\r'))
    {
        at += 1;
    }
    at
}

/// The end of the value at `at`; `Err(None)` where no value starts there (Python's
/// `StopIteration`), else the error that ends the read.
fn value_at(chars: &[char], at: usize) -> Result<usize, Option<(usize, &'static str)>> {
    let word = |word: &str| {
        let length = word.chars().count();
        chars
            .get(at..at + length)
            .is_some_and(|got| got.iter().copied().eq(word.chars()))
    };
    match chars.get(at) {
        None => Err(None),
        Some('"') => string_end(chars, at + 1).map_err(Some),
        Some('{') => object_end(chars, at + 1).map_err(Some),
        Some('[') => array_end(chars, at + 1).map_err(Some),
        Some('n') if word("null") => Ok(at + 4),
        Some('t') if word("true") => Ok(at + 4),
        Some('f') if word("false") => Ok(at + 5),
        Some('N') if word("NaN") => Ok(at + 3),
        Some('I') if word("Infinity") => Ok(at + 8),
        Some('-')
            if chars
                .get(at + 1..at + 9)
                .is_some_and(|got| got.iter().copied().eq("Infinity".chars())) =>
        {
            Ok(at + 9)
        }
        Some(_) => number_end(chars, at).ok_or(None),
    }
}

/// `-?(0|[1-9][0-9]*)(\.[0-9]+)?([eE][-+]?[0-9]+)?` at `at`.
fn number_end(chars: &[char], at: usize) -> Option<usize> {
    let digit = |index: usize| chars.get(index).is_some_and(char::is_ascii_digit);
    let mut end = at + usize::from(chars.get(at) == Some(&'-'));
    match chars.get(end) {
        Some('0') => end += 1,
        Some('1'..='9') => {
            while digit(end) {
                end += 1;
            }
        }
        _ => return None,
    }
    if chars.get(end) == Some(&'.') && digit(end + 1) {
        end += 1;
        while digit(end) {
            end += 1;
        }
    }
    if matches!(chars.get(end), Some('e' | 'E')) {
        let mut exponent = end + 1;
        if matches!(chars.get(exponent), Some('+' | '-')) {
            exponent += 1;
        }
        if digit(exponent) {
            end = exponent;
            while digit(end) {
                end += 1;
            }
        }
    }
    Some(end)
}

fn string_end(chars: &[char], begin: usize) -> Result<usize, (usize, &'static str)> {
    let mut at = begin;
    loop {
        match chars.get(at) {
            None => return Err((begin - 1, "Unterminated string starting at")),
            Some('"') => return Ok(at + 1),
            Some('\\') => match chars.get(at + 1) {
                None => return Err((begin - 1, "Unterminated string starting at")),
                Some('"' | '\\' | '/' | 'b' | 'f' | 'n' | 'r' | 't') => at += 2,
                Some('u') => {
                    let hex = chars
                        .get(at + 2..at + 6)
                        .is_some_and(|hex| hex.iter().all(char::is_ascii_hexdigit));
                    if !hex {
                        return Err((at + 1, "Invalid \\uXXXX escape"));
                    }
                    at += 6;
                }
                Some(_) => return Err((at, "Invalid \\escape")),
            },
            Some(c) if u32::from(*c) < 0x20 => return Err((at, "Invalid control character at")),
            Some(_) => at += 1,
        }
    }
}

fn object_end(chars: &[char], at: usize) -> Result<usize, (usize, &'static str)> {
    const NAME: &str = "Expecting property name enclosed in double quotes";
    let mut at = skip(chars, at);
    if chars.get(at) == Some(&'}') {
        return Ok(at + 1);
    }
    loop {
        if chars.get(at) != Some(&'"') {
            return Err((at, NAME));
        }
        at = skip(chars, string_end(chars, at + 1)?);
        if chars.get(at) != Some(&':') {
            return Err((at, "Expecting ':' delimiter"));
        }
        let start = skip(chars, at + 1);
        at = skip(
            chars,
            value_at(chars, start)
                .map_err(|failure| failure.unwrap_or((start, "Expecting value")))?,
        );
        match chars.get(at) {
            Some('}') => return Ok(at + 1),
            Some(',') => at = skip(chars, at + 1),
            _ => return Err((at, "Expecting ',' delimiter")),
        }
    }
}

fn array_end(chars: &[char], at: usize) -> Result<usize, (usize, &'static str)> {
    let mut at = skip(chars, at);
    if chars.get(at) == Some(&']') {
        return Ok(at + 1);
    }
    loop {
        let start = at;
        at = skip(
            chars,
            value_at(chars, start)
                .map_err(|failure| failure.unwrap_or((start, "Expecting value")))?,
        );
        match chars.get(at) {
            Some(']') => return Ok(at + 1),
            Some(',') => at = skip(chars, at + 1),
            _ => return Err((at, "Expecting ',' delimiter")),
        }
    }
}

/// The list FastAPI answers a query parameter it refuses with: one error at `query.<name>`.
#[must_use]
pub fn query_detail(
    kind: &'static str,
    name: &str,
    msg: &str,
    input: Option<&str>,
    ctx: Option<Value>,
) -> Value {
    let error = Error {
        kind,
        loc: vec![Value::from(name)],
        msg: msg.to_owned(),
        input: input.map_or(Value::Null, Value::from),
        ctx,
    };
    Value::Array(vec![listed(&error, "query")])
}

/// A `bool` query parameter as FastAPI reads it: none where it is absent.
///
/// # Errors
///
/// The list FastAPI answers text no switch is read from with.
pub fn query_bool(name: &str, given: Option<&str>) -> Result<Option<bool>, Value> {
    given
        .map(|text| match coerce(Kind::Bool, &Value::from(text)) {
            Ok(value) => Ok(value.as_bool().unwrap_or_default()),
            Err((kind, msg)) => Err(query_detail(kind, name, msg, Some(text), None)),
        })
        .transpose()
}

/// An `int` query parameter as FastAPI reads it: none where it is absent.
///
/// # Errors
///
/// The list FastAPI answers text no whole number is read from with.
pub fn query_int(name: &str, given: Option<&str>) -> Result<Option<i64>, Value> {
    given
        .map(|text| {
            int_text(text)
                .and_then(|value| value.as_i64())
                .ok_or_else(|| {
                    query_detail(
                        "int_parsing",
                        name,
                        "Input should be a valid integer, unable to parse string as an integer",
                        Some(text),
                        None,
                    )
                })
        })
        .transpose()
}
