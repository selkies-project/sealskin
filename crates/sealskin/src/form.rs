// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Request bodies taken as the Python server's pydantic models take them, in lax mode: a switch
//! from `true`, `1`, or `"yes"`, a whole number from `3.0` or `"3"`, a number from a whole one
//! (written back as a float), text from text alone, and a list from a list. What a model does not
//! name is dropped, what it names comes back in its order with its default where the body leaves
//! it out, and anything else is refused with what was wrong.

use serde_json::{Map, Number, Value};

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
    /// A nested model, by its fields.
    Model(fn() -> Vec<Field>),
    /// A list of a nested model.
    Models(fn() -> Vec<Field>),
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
    /// The regular expression text must match.
    pub pattern: Option<&'static str>,
    /// The fewest and most characters text may have.
    pub length: Option<(usize, usize)>,
    /// What a number must be above, and at most.
    pub range: Option<(f64, f64)>,
    /// The model's own check of the value taken, which may change it, or why it is refused.
    pub check: Option<fn(Value) -> Result<Value, String>>,
}

impl Field {
    /// A field the body must carry.
    #[must_use]
    pub const fn required(name: &'static str, kind: Kind) -> Self {
        Self {
            name,
            kind,
            optional: false,
            default: None,
            pattern: None,
            length: None,
            range: None,
            check: None,
        }
    }

    /// A field with a default.
    #[must_use]
    pub const fn with_default(name: &'static str, kind: Kind, default: Value) -> Self {
        Self {
            name,
            kind,
            optional: false,
            default: Some(default),
            pattern: None,
            length: None,
            range: None,
            check: None,
        }
    }

    /// A field that also takes `None`, its default.
    #[must_use]
    pub const fn optional(name: &'static str, kind: Kind) -> Self {
        Self {
            name,
            kind,
            optional: true,
            default: Some(Value::Null),
            pattern: None,
            length: None,
            range: None,
            check: None,
        }
    }

    /// The field, its text held to between `fewest` and `most` characters.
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
    pub const fn checked(mut self, check: fn(Value) -> Result<Value, String>) -> Self {
        self.check = Some(check);
        self
    }

    /// The field, its text held to a pattern.
    #[must_use]
    pub const fn matching(mut self, pattern: &'static str) -> Self {
        self.pattern = Some(pattern);
        self
    }
}

const TRUE_WORDS: [&str; 6] = ["1", "on", "t", "true", "y", "yes"];
const FALSE_WORDS: [&str; 6] = ["0", "off", "f", "false", "n", "no"];

fn whole(number: f64) -> Option<Value> {
    // Within i64, where a float holds every whole number exactly up to 2^53.
    (number.fract() == 0.0 && number.abs() < 9.007_199_254_740_992e15).then(|| {
        #[expect(clippy::cast_possible_truncation, reason = "a whole number within i64")]
        Value::from(number as i64)
    })
}

fn float(number: f64) -> Option<Value> {
    Number::from_f64(number).map(Value::Number)
}

/// A value as a field of `kind` takes it, or why not.
fn coerce(kind: Kind, value: &Value) -> Result<Value, &'static str> {
    match (kind, value) {
        (Kind::Bool, Value::Bool(_)) => Ok(value.clone()),
        (Kind::Bool, Value::Number(number)) => match number.as_f64() {
            Some(0.0) => Ok(Value::Bool(false)),
            Some(1.0) => Ok(Value::Bool(true)),
            _ => Err("Input should be a valid boolean"),
        },
        (Kind::Bool, Value::String(text)) => {
            let lowered = text.to_lowercase();
            if TRUE_WORDS.contains(&lowered.as_str()) {
                Ok(Value::Bool(true))
            } else if FALSE_WORDS.contains(&lowered.as_str()) {
                Ok(Value::Bool(false))
            } else {
                Err("Input should be a valid boolean, unable to interpret input")
            }
        }
        (Kind::Int, Value::Bool(flag)) => Ok(Value::from(i64::from(*flag))),
        (Kind::Int, Value::Number(number)) if number.is_i64() || number.is_u64() => {
            Ok(value.clone())
        }
        (Kind::Int, Value::Number(number)) => number
            .as_f64()
            .and_then(whole)
            .ok_or("Input should be a valid integer, got a number with a fractional part"),
        (Kind::Int, Value::String(text)) => {
            text.trim().parse::<i64>().map(Value::from).map_err(
                |_| "Input should be a valid integer, unable to parse string as an integer",
            )
        }
        (Kind::Float, Value::Bool(flag)) => {
            float(f64::from(u8::from(*flag))).ok_or("Input should be a valid number")
        }
        (Kind::Float, Value::Number(number)) => number
            .as_f64()
            .and_then(float)
            .ok_or("Input should be a valid number"),
        (Kind::Float, Value::String(text)) => text
            .trim()
            .parse::<f64>()
            .ok()
            .filter(|number| number.is_finite())
            .and_then(float)
            .ok_or("Input should be a valid number, unable to parse string as a number"),
        (Kind::Text, Value::String(_)) => Ok(value.clone()),
        (Kind::Texts, Value::Array(items)) if items.iter().all(Value::is_string) => {
            Ok(value.clone())
        }
        (Kind::Texts, Value::Array(_)) => Err("Input should be a valid string"),
        (Kind::Texts, _) => Err("Input should be a valid list"),
        (Kind::Any, _) => Ok(value.clone()),
        (Kind::Dict, Value::Object(_)) => Ok(value.clone()),
        (Kind::Dict, _) => Err("Input should be a valid dictionary"),
        (Kind::Model(_) | Kind::Models(_), _) => unreachable!("nested models are taken by `take`"),
        (Kind::Text, _) => Err("Input should be a valid string"),
        (Kind::Bool, _) => Err("Input should be a valid boolean"),
        (Kind::Int, _) => Err("Input should be a valid integer"),
        (Kind::Float, _) => Err("Input should be a valid number"),
    }
}

/// A value held to the field's pattern, length, and range.
fn constrain(field: &Field, value: Value) -> Result<Value, &'static str> {
    if let (Some(pattern), Value::String(text)) = (field.pattern, &value)
        && !regex::Regex::new(pattern).is_ok_and(|pattern| pattern.is_match(text))
    {
        return Err("String should match pattern");
    }
    if let (Some((fewest, most)), Value::String(text)) = (field.length, &value) {
        let count = text.chars().count();
        if count < fewest {
            return Err("String should have more characters");
        }
        if count > most {
            return Err("String should have fewer characters");
        }
    }
    if let (Some((fewest, most)), Value::Array(items)) = (field.length, &value) {
        if items.len() < fewest {
            return Err("List should have more items after validation");
        }
        if items.len() > most {
            return Err("List should have fewer items after validation");
        }
    }
    if let (Some((floor, most)), Some(number)) = (field.range, value.as_f64()) {
        if number <= floor {
            return Err("Input should be greater than the floor");
        }
        if number > most {
            return Err("Input should be less than or equal to the most");
        }
    }
    Ok(value)
}

/// A value as a field takes it, nested models included; what was wrong goes into `errors` as
/// `<loc>\n  <why>` lines.
fn take(field: &Field, value: &Value, loc: &str, errors: &mut Vec<String>) -> Option<Value> {
    let taken = match field.kind {
        Kind::Model(fields) => match value {
            Value::Object(body) => Value::Object(collect(&fields(), body, loc, errors)?),
            _ => {
                errors.push(format!(
                    "{loc}\n  Input should be a valid dictionary or instance"
                ));
                return None;
            }
        },
        Kind::Models(fields) => match value {
            Value::Array(items) => {
                let fields = fields();
                let before = errors.len();
                let taken: Vec<Value> = items
                    .iter()
                    .enumerate()
                    .filter_map(|(index, item)| match item {
                        Value::Object(body) => {
                            collect(&fields, body, &format!("{loc}.{index}"), errors)
                                .map(Value::Object)
                        }
                        _ => {
                            errors.push(format!(
                                "{loc}.{index}\n  Input should be a valid dictionary or instance"
                            ));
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
                errors.push(format!("{loc}\n  Input should be a valid list"));
                return None;
            }
        },
        kind => match coerce(kind, value) {
            Ok(value) => value,
            Err(why) => {
                errors.push(format!("{loc}\n  {why}"));
                return None;
            }
        },
    };
    let taken = constrain(field, taken).map_err(str::to_owned);
    match taken.and_then(|value| field.check.map_or(Ok(value.clone()), |check| check(value))) {
        Ok(value) => Some(value),
        Err(why) => {
            errors.push(format!("{loc}\n  {why}"));
            None
        }
    }
}

/// The fields of a model taken from a body, or none where one was refused.
fn collect(
    fields: &[Field],
    body: &Map<String, Value>,
    prefix: &str,
    errors: &mut Vec<String>,
) -> Option<Map<String, Value>> {
    let before = errors.len();
    let mut taken = Map::new();
    for field in fields {
        let loc = if prefix.is_empty() {
            field.name.to_owned()
        } else {
            format!("{prefix}.{}", field.name)
        };
        let value = match (body.get(field.name), &field.default) {
            (None, Some(default)) => Some(default.clone()),
            (None, None) => {
                errors.push(format!("{loc}\n  Field required"));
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
/// What pydantic would refuse, as `<count> validation error(s) for <model>` and a line a field.
pub fn validate(
    model: &str,
    fields: &[Field],
    body: &Map<String, Value>,
) -> Result<Map<String, Value>, String> {
    let mut errors = Vec::new();
    if let Some(taken) = collect(fields, body, "", &mut errors) {
        return Ok(taken);
    }
    let count = errors.len();
    let plural = if count == 1 { "" } else { "s" };
    Err(format!(
        "{count} validation error{plural} for {model}\n{}",
        errors.join("\n")
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn one(kind: Kind, value: Value) -> Result<Value, String> {
        let fields = [Field::required("x", kind)];
        let Value::Object(body) = json!({ "x": value }) else {
            unreachable!("an object literal")
        };
        validate("M", &fields, &body).map(|taken| taken["x"].clone())
    }

    #[test]
    fn values_are_taken_as_pydantic_takes_them_in_lax_mode() {
        assert_eq!(one(Kind::Bool, json!("Yes")), Ok(json!(true)));
        assert_eq!(one(Kind::Bool, json!(0)), Ok(json!(false)));
        assert!(one(Kind::Bool, json!(2)).is_err());
        assert!(one(Kind::Bool, json!("maybe")).is_err());
        assert_eq!(one(Kind::Int, json!(3.0)), Ok(json!(3)));
        assert_eq!(one(Kind::Int, json!("3")), Ok(json!(3)));
        assert_eq!(one(Kind::Int, json!(true)), Ok(json!(1)));
        assert!(one(Kind::Int, json!(3.5)).is_err());
        assert_eq!(
            one(Kind::Float, json!(2)).map(|v| v.to_string()),
            Ok("2.0".into())
        );
        assert_eq!(one(Kind::Float, json!("2")), Ok(json!(2.0)));
        assert!(one(Kind::Text, json!(3)).is_err());
        assert!(one(Kind::Texts, json!("x")).is_err());
        assert!(one(Kind::Texts, json!(null)).is_err());
        assert!(one(Kind::Texts, json!([1])).is_err());
    }

    #[test]
    fn defaults_fill_the_model_in_its_order_and_other_keys_are_dropped() {
        let fields = [
            Field::with_default("a", Kind::Int, json!(-1)),
            Field::optional("b", Kind::Text).matching("^(day|week)$"),
            Field::required("c", Kind::Bool),
        ];
        let Value::Object(body) = json!({ "z": 1, "c": "on", "b": null }) else {
            unreachable!("an object literal")
        };
        let taken = validate("M", &fields, &body).expect("valid");
        assert_eq!(
            Value::Object(taken),
            json!({ "a": -1, "b": null, "c": true })
        );
        let Value::Object(body) = json!({ "b": "year" }) else {
            unreachable!("an object literal")
        };
        let refused = validate("M", &fields, &body).expect_err("refused");
        assert!(
            refused.starts_with("2 validation errors for M\nb\n"),
            "{refused}"
        );
    }
}
