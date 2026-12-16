// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use super::*;
use serde_json::json;

fn inner() -> Vec<Field> {
    vec![Field::required("a", Kind::Int)]
}

fn not_bad(value: Value) -> Result<Value, Fault> {
    if value == json!("bad") {
        return Err(Fault::value("no bad v"));
    }
    Ok(value)
}

/// `M` of `write_validation.py`.
fn model() -> Vec<Field> {
    vec![
        Field::with_default("s", Kind::Text, json!("xy"))
            .length(2, 4)
            .matching("^[a-z]+$"),
        Field::with_default("b", Kind::Bool, json!(true)),
        Field::with_default("i", Kind::Int, json!(0)),
        Field::with_default("f", Kind::Float, json!(0.0)),
        Field::with_default("t", Kind::Texts, json!([])),
        Field::with_default("d", Kind::Dict, json!({})),
        Field::with_default("any", Kind::Any, Value::Null),
        Field::with_default("lit", Kind::Text, json!("guided")).one_of(&["guided", "dockerfile"]),
        Field::optional("o", Kind::Text),
        Field::optional("n", Kind::Model("Inner", inner)),
        Field::with_default("ns", Kind::Models("Inner", inner), json!([])).length(0, 2),
        Field::with_default("g", Kind::Float, json!(1.0)).above(0.0, 10.0),
        Field::with_default("gi", Kind::Int, json!(1)).above(-2.0, 1000.0),
        Field::with_default("v", Kind::Text, json!("ok")).checked(not_bad),
        Field::required("r", Kind::Text),
    ]
}

#[test]
fn bodies_are_taken_and_refused_as_pydantic_takes_and_refuses_them() {
    let cases: Vec<Value> = serde_json::from_str(include_str!(
        "../../tests/fixtures/validation/pydantic.json"
    ))
    .unwrap();
    let fields = model();
    let mut differ = Vec::new();
    for case in &cases {
        let body = case["body"].as_object().unwrap();
        let answer = check("M", &fields, body);
        let same = match (&answer, case.get("ok")) {
            (Ok(taken), Some(Value::Object(dumped))) => {
                // Python's dump of a float field is a float; a number JSON cannot hold is refused here.
                dumped.values().all(|value| value != "<<not finite>>")
                    && dumped.iter().all(|(name, value)| {
                        taken.get(name).is_some_and(|got| {
                            got == value
                                || got.as_f64().is_some_and(|got| Some(got) == value.as_f64())
                        })
                    })
            }
            (Err(_), Some(Value::Object(dumped))) => {
                dumped.values().any(|value| value == "<<not finite>>")
            }
            (Err(invalid), None) => {
                invalid.to_string() == case["str"] && invalid.detail("") == case["errors"]
            }
            _ => false,
        };
        if !same {
            differ.push(format!(
                "{}: {answer:?}\n  python: {}",
                case["body"],
                case.get("ok").unwrap_or(&case["str"])
            ));
        }
    }
    assert!(
        differ.is_empty(),
        "{} of {} differ:\n{}",
        differ.len(),
        cases.len(),
        differ.join("\n")
    );
}

#[test]
fn values_are_written_as_python_writes_them() {
    for (value, written) in [
        (json!(1.0), "1.0"),
        (json!(1e16), "1e+16"),
        (json!(1.5e16), "1.5e+16"),
        (json!(1e-5), "1e-05"),
        (json!(0.0001), "0.0001"),
        (json!(-2.5), "-2.5"),
        (json!(123_456.789), "123456.789"),
        (json!(12_345_678_901_234_567_u64), "12345678901234567"),
        (json!("it's"), "\"it's\""),
        (json!("both ' and \""), "'both \\' and \"'"),
        (
            json!("\u{7f}\u{a0}é\u{200b}\u{1f600}"),
            "'\\x7f\\xa0é\\u200b\u{1f600}'",
        ),
        (json!({ "a": [true, null] }), "{'a': [True, None]}"),
    ] {
        assert_eq!(repr(&value), written);
    }
    assert_eq!(
        truncated(&"x".repeat(51)),
        format!("{}...{}", "x".repeat(25), "x".repeat(24))
    );
    assert_eq!(truncated(&"x".repeat(50)), "x".repeat(50));
}

#[test]
fn a_model_check_reads_as_pydantic_writes_it() {
    let body = json!({ "a": 1 });
    assert_eq!(
        model_error("P", "both off", body.as_object().unwrap()).to_string(),
        "1 validation error for P\n  Value error, both off [type=value_error, input_value={'a': 1}, input_type=dict]\n    For further information visit https://errors.pydantic.dev/2.14/v/value_error"
    );
}
