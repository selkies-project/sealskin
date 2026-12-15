// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A model's fields checked one by one, in its order, as pydantic checks them in lax mode, the
//! first fault at its place and in pydantic's words: what the Python server's routes that answer
//! `"<loc>: <msg>"` of a refusal's first error show.
//!
//! A field the body leaves out takes its default, unchecked; `None` is no value of a field that
//! does not take it. Text is held to its fewest and most characters, then its pattern; a list
//! to its most items before its items are read, and to its fewest after.

use std::cmp::Ordering;

use regex::Regex;
use serde_json::{Map, Value};

/// Why a model refused a value: where, and pydantic's message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Fault {
    /// The place, outermost first.
    pub loc: Vec<String>,
    /// What pydantic says of it.
    pub msg: String,
}

impl Fault {
    /// A fault of the value itself.
    #[must_use]
    pub fn new(msg: impl Into<String>) -> Self {
        Self {
            loc: Vec::new(),
            msg: msg.into(),
        }
    }

    /// A `ValueError` a validator raised, as pydantic words it.
    #[must_use]
    pub fn value(msg: &str) -> Self {
        Self::new(format!("Value error, {msg}"))
    }

    /// The fault, placed under `part`.
    #[must_use]
    pub fn under(mut self, part: &str) -> Self {
        self.loc.insert(0, part.to_owned());
        self
    }

    /// `<loc>: <msg>`, or the message alone for a fault of the whole.
    #[must_use]
    pub fn words(&self) -> String {
        if self.loc.is_empty() {
            self.msg.clone()
        } else {
            format!("{}: {}", self.loc.join("."), self.msg)
        }
    }
}

/// A value or its first fault.
pub type Checked<T> = Result<T, Fault>;

fn plural(count: usize, one: &str) -> String {
    if count == 1 {
        one.to_owned()
    } else {
        format!("{one}s")
    }
}

/// A value at `name` of a body: the given one, or none for the default.
fn given<'a>(body: &'a Map<String, Value>, name: &str) -> Option<&'a Value> {
    body.get(name)
}

/// Text as a `str` field takes it.
///
/// # Errors
///
/// No string.
pub fn as_text(value: &Value) -> Checked<String> {
    value
        .as_str()
        .map(str::to_owned)
        .ok_or_else(|| Fault::new("Input should be a valid string"))
}

/// Text held to its fewest and most characters and its pattern.
///
/// # Errors
///
/// No string, or one outside its bounds or pattern.
pub fn text_within(
    value: &Value,
    fewest: usize,
    most: usize,
    pattern: Option<&str>,
) -> Checked<String> {
    let text = as_text(value)?;
    let count = text.chars().count();
    if count < fewest {
        return Err(Fault::new(format!(
            "String should have at least {fewest} {}",
            plural(fewest, "character")
        )));
    }
    if count > most {
        return Err(Fault::new(format!(
            "String should have at most {most} {}",
            plural(most, "character")
        )));
    }
    if let Some(pattern) = pattern
        && !Regex::new(pattern).is_ok_and(|compiled| compiled.is_match(&text))
    {
        return Err(Fault::new(format!(
            "String should match pattern '{pattern}'"
        )));
    }
    Ok(text)
}

/// A text field of a body, its default where the body leaves it out.
///
/// # Errors
///
/// As [`text_within`], placed at the field; a required field left out.
pub fn text(
    body: &Map<String, Value>,
    name: &str,
    default: Option<&str>,
    fewest: usize,
    most: usize,
    pattern: Option<&str>,
) -> Checked<String> {
    match (given(body, name), default) {
        (None, Some(default)) => Ok(default.to_owned()),
        (None, None) => Err(Fault::new("Field required").under(name)),
        (Some(value), _) => {
            text_within(value, fewest, most, pattern).map_err(|fault| fault.under(name))
        }
    }
}

/// A whole number as an `int` field takes it in lax mode.
///
/// # Errors
///
/// What is no whole number.
pub fn as_integer(value: &Value) -> Checked<i64> {
    match value {
        Value::Bool(flag) => Ok(i64::from(*flag)),
        Value::Number(number) => {
            if let Some(whole) = number.as_i64() {
                return Ok(whole);
            }
            let float = number.as_f64().unwrap_or(f64::NAN);
            if float.fract() != 0.0 || !float.is_finite() {
                return Err(Fault::new(
                    "Input should be a valid integer, got a number with a fractional part",
                ));
            }
            if float.abs() >= 9.223_372_036_854_775e18 {
                return Err(Fault::new(
                    "Unable to parse input string as an integer, exceeded maximum size",
                ));
            }
            #[expect(clippy::cast_possible_truncation, reason = "a whole number within i64")]
            Ok(float as i64)
        }
        Value::String(text) => {
            let trimmed = text.trim();
            trimmed
                .parse::<i64>()
                .ok()
                .or_else(|| {
                    trimmed
                        .parse::<f64>()
                        .ok()
                        .filter(|float| float.fract() == 0.0 && float.abs() < 9.2e18)
                        .map(|float| {
                            #[expect(clippy::cast_possible_truncation, reason = "a whole number")]
                            let whole = float as i64;
                            whole
                        })
                })
                .ok_or_else(|| {
                    Fault::new(
                        "Input should be a valid integer, unable to parse string as an integer",
                    )
                })
        }
        _ => Err(Fault::new("Input should be a valid integer")),
    }
}

/// An integer field of a body, held to `ge` and `le`.
///
/// # Errors
///
/// No whole number, or one outside its bounds, placed at the field.
pub fn integer(
    body: &Map<String, Value>,
    name: &str,
    default: Option<i64>,
    least: i64,
    most: i64,
) -> Checked<i64> {
    let value = match (given(body, name), default) {
        (None, Some(default)) => return Ok(default),
        (None, None) => return Err(Fault::new("Field required").under(name)),
        (Some(value), _) => value,
    };
    let whole = as_integer(value).map_err(|fault| fault.under(name))?;
    if whole > most {
        return Err(
            Fault::new(format!("Input should be less than or equal to {most}")).under(name),
        );
    }
    if whole < least {
        return Err(
            Fault::new(format!("Input should be greater than or equal to {least}")).under(name),
        );
    }
    Ok(whole)
}

/// A number as a `float` field takes it in lax mode.
///
/// # Errors
///
/// What is no number.
pub fn as_number(value: &Value) -> Checked<f64> {
    match value {
        Value::Bool(flag) => Ok(f64::from(u8::from(*flag))),
        Value::Number(number) => number
            .as_f64()
            .ok_or_else(|| Fault::new("Input should be a valid number")),
        Value::String(text) => {
            let trimmed = text.trim();
            let lowered = trimmed.to_lowercase();
            match lowered.trim_start_matches(['+', '-']) {
                "inf" | "infinity" => Ok(if lowered.starts_with('-') {
                    f64::NEG_INFINITY
                } else {
                    f64::INFINITY
                }),
                _ => trimmed.parse::<f64>().map_err(|_| {
                    Fault::new("Input should be a valid number, unable to parse string as a number")
                }),
            }
        }
        _ => Err(Fault::new("Input should be a valid number")),
    }
}

/// A float field of a body, held to `ge` and `le`, each written as the model declares it.
///
/// # Errors
///
/// No number, or one outside its bounds, placed at the field.
pub fn number(
    body: &Map<String, Value>,
    name: &str,
    least: (f64, &str),
    most: (f64, &str),
) -> Checked<f64> {
    let value = given(body, name).ok_or_else(|| Fault::new("Field required").under(name))?;
    let float = as_number(value).map_err(|fault| fault.under(name))?;
    if !matches!(
        float.partial_cmp(&most.0),
        Some(Ordering::Less | Ordering::Equal)
    ) {
        return Err(
            Fault::new(format!("Input should be less than or equal to {}", most.1)).under(name),
        );
    }
    if !matches!(
        float.partial_cmp(&least.0),
        Some(Ordering::Greater | Ordering::Equal)
    ) {
        return Err(Fault::new(format!(
            "Input should be greater than or equal to {}",
            least.1
        ))
        .under(name));
    }
    Ok(float)
}

/// A switch as a `bool` field takes it in lax mode.
///
/// # Errors
///
/// What is no switch.
pub fn as_switch(value: &Value) -> Checked<bool> {
    let refused = || Fault::new("Input should be a valid boolean, unable to interpret input");
    match value {
        Value::Bool(flag) => Ok(*flag),
        Value::Number(number) => match number.as_f64() {
            Some(0.0) => Ok(false),
            Some(1.0) => Ok(true),
            _ => Err(refused()),
        },
        Value::String(text) => match text.to_lowercase().as_str() {
            "1" | "on" | "t" | "true" | "y" | "yes" => Ok(true),
            "0" | "off" | "f" | "false" | "n" | "no" => Ok(false),
            _ => Err(refused()),
        },
        _ => Err(Fault::new("Input should be a valid boolean")),
    }
}

/// A switch field of a body.
///
/// # Errors
///
/// No switch, placed at the field.
pub fn switch(body: &Map<String, Value>, name: &str, default: bool) -> Checked<bool> {
    given(body, name).map_or(Ok(default), |value| {
        as_switch(value).map_err(|fault| fault.under(name))
    })
}

/// A list field of a body, each item read by `item`, held to `fewest` and `most` items.
///
/// # Errors
///
/// No list, too many or too few items, or an item refused, placed at the field.
pub fn list<T>(
    body: &Map<String, Value>,
    name: &str,
    default: Option<Vec<T>>,
    fewest: usize,
    most: usize,
    item: impl Fn(&Value) -> Checked<T>,
) -> Checked<Vec<T>> {
    let value = match (given(body, name), default) {
        (None, Some(default)) => return Ok(default),
        (None, None) => return Err(Fault::new("Field required").under(name)),
        (Some(value), _) => value,
    };
    items(value, fewest, most, item).map_err(|fault| fault.under(name))
}

/// A list, each item read by `item`, held to `fewest` and `most` items.
///
/// # Errors
///
/// No list, too many or too few items, or an item refused.
pub fn items<T>(
    value: &Value,
    fewest: usize,
    most: usize,
    item: impl Fn(&Value) -> Checked<T>,
) -> Checked<Vec<T>> {
    let Value::Array(values) = value else {
        return Err(Fault::new("Input should be a valid list"));
    };
    if values.len() > most {
        return Err(Fault::new(format!(
            "List should have at most {most} {} after validation, not {}",
            plural(most, "item"),
            values.len()
        )));
    }
    let taken = values
        .iter()
        .enumerate()
        .map(|(index, value)| item(value).map_err(|fault| fault.under(&index.to_string())))
        .collect::<Checked<Vec<T>>>()?;
    if taken.len() < fewest {
        return Err(Fault::new(format!(
            "List should have at least {fewest} {} after validation, not {}",
            plural(fewest, "item"),
            taken.len()
        )));
    }
    Ok(taken)
}

/// A dictionary, as a `dict[str, Any]` field takes it.
///
/// # Errors
///
/// No dictionary.
pub fn as_object(value: &Value) -> Checked<Map<String, Value>> {
    value
        .as_object()
        .cloned()
        .ok_or_else(|| Fault::new("Input should be a valid dictionary"))
}

/// A nested model's body, as a field of that model takes it.
///
/// # Errors
///
/// No dictionary.
pub fn as_model<'a>(value: &'a Value, model: &str) -> Checked<&'a Map<String, Value>> {
    value.as_object().ok_or_else(|| {
        Fault::new(format!(
            "Input should be a valid dictionary or instance of {model}"
        ))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn body(value: &Value) -> Map<String, Value> {
        value.as_object().cloned().unwrap_or_default()
    }

    #[test]
    fn faults_are_worded_and_placed_as_pydantic_places_them() {
        let refused = |value: Value| {
            number(
                &body(&json!({ "f": value })),
                "f",
                (-90.0, "-90"),
                (90.0, "90"),
            )
            .map_err(|fault| fault.words())
        };
        assert_eq!(refused(json!(true)), Ok(1.0));
        assert_eq!(
            refused(json!("x")),
            Err("f: Input should be a valid number, unable to parse string as a number".into())
        );
        assert_eq!(
            refused(json!(null)),
            Err("f: Input should be a valid number".into())
        );
        assert_eq!(
            refused(json!("inf")),
            Err("f: Input should be less than or equal to 90".into())
        );
        let short = |value: Value| {
            text(&body(&json!({ "s": value })), "s", Some(""), 0, 1, None)
                .map_err(|fault| fault.words())
        };
        assert_eq!(
            short(json!("ab")),
            Err("s: String should have at most 1 character".into())
        );
        let few = |value: Value| {
            list(
                &body(&json!({ "l": value })),
                "l",
                Some(vec![]),
                1,
                2,
                as_text,
            )
            .map_err(|fault| fault.words())
        };
        assert_eq!(
            few(json!([1])),
            Err("l.0: Input should be a valid string".into())
        );
        assert_eq!(
            few(json!([])),
            Err("l: List should have at least 1 item after validation, not 0".into())
        );
        assert_eq!(
            few(json!([1, 2, 3])),
            Err("l: List should have at most 2 items after validation, not 3".into())
        );
        assert_eq!(
            few(json!("ab")),
            Err("l: Input should be a valid list".into())
        );
        assert_eq!(as_integer(&json!("1.0")), Ok(1));
        assert_eq!(as_integer(&json!(true)), Ok(1));
        assert!(as_integer(&json!(1.5)).is_err());
        assert_eq!(
            switch(&body(&json!({ "b": 2 })), "b", true).map_err(|fault| fault.words()),
            Err("b: Input should be a valid boolean, unable to interpret input".into())
        );
    }
}
