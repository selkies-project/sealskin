// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The YAML of `tests/fixtures/yaml`, written by PyYAML (`tests/fixtures/write_yaml.py`), written
//! again here byte for byte and read back as the same documents.

use super::*;
use std::path::PathBuf;

fn fixtures() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/yaml")
}

/// Every case: its name, its document, and what PyYAML wrote of it with and without `allow_unicode`.
fn cases() -> Vec<(String, Value, String, String)> {
    let mut names: Vec<String> = std::fs::read_dir(fixtures())
        .expect("the fixtures")
        .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
        .filter_map(|name| name.strip_suffix(".json").map(str::to_owned))
        .filter(|name| name != "floats")
        .collect();
    names.sort();
    assert!(names.len() >= 10, "{names:?}");
    names
        .into_iter()
        .map(|name| {
            let read = |suffix: &str| {
                std::fs::read_to_string(fixtures().join(format!("{name}{suffix}")))
                    .expect("a fixture")
            };
            let document = serde_json::from_str(&read(".json")).expect("JSON");
            (name.clone(), document, read(".yml"), read(".ascii.yml"))
        })
        .collect()
}

#[test]
fn a_document_is_written_as_pyyaml_writes_it() {
    for (name, document, unicode, ascii) in cases() {
        assert_eq!(dump(&document, true), unicode, "{name}.yml");
        assert_eq!(dump(&document, false), ascii, "{name}.ascii.yml");
    }
}

/// The document with the floats JSON cannot tell from integers read as JSON reads them.
fn comparable(value: &Value) -> Value {
    serde_json::from_str(&value.to_string()).expect("JSON")
}

/// The document with U+0085 as PyYAML reads back the one it wrote: a space.
fn without_next_line(value: &Value) -> Value {
    match value {
        Value::String(text) => Value::String(text.replace('\u{85}', " ")),
        Value::Array(items) => Value::Array(items.iter().map(without_next_line).collect()),
        Value::Object(map) => Value::Object(
            map.iter()
                .map(|(key, item)| (key.clone(), without_next_line(item)))
                .collect(),
        ),
        other => other.clone(),
    }
}

#[test]
fn what_pyyaml_wrote_reads_back_as_the_document() {
    for (name, document, unicode, ascii) in cases() {
        let document = without_next_line(&document);
        let (unicode, ascii) = (
            without_next_line(&parse(&unicode).expect("YAML")),
            without_next_line(&parse(&ascii).expect("YAML")),
        );
        assert_eq!(comparable(&unicode), document, "{name}.yml");
        assert_eq!(comparable(&ascii), document, "{name}.ascii.yml");
    }
}

#[test]
fn a_float_is_written_as_python_writes_it() {
    let pairs: Vec<(f64, String)> = serde_json::from_str(
        &std::fs::read_to_string(fixtures().join("floats.json")).expect("floats"),
    )
    .expect("JSON");
    for (value, written) in pairs {
        assert_eq!(dump(&Value::from(value), true), written, "{value:e}");
    }
    assert_eq!(float_text(f64::NAN), ".nan");
    assert_eq!(float_text(f64::INFINITY), ".inf");
    assert_eq!(float_text(f64::NEG_INFINITY), "-.inf");
}

#[test]
fn a_plain_scalar_is_read_as_yaml_1_1_resolves_it() {
    let document = parse(
        "a: yes\nb: Off\nc: 017\nd: 0x1F\ne: 1_000\nf: 1:30\ng: 1e5\nh: 1.5e+3\ni: ~\nj:\nk: 2026-01-01\n\
         l: '017'\nm: !!str 12\nn: .inf\no: 0b101\np: -0\nq: 190:20:30.15\n",
    )
    .expect("YAML");
    let expected = serde_json::json!({
        "a": true, "b": false, "c": 15, "d": 31, "e": 1000, "f": 90, "g": "1e5", "h": 1500.0, "i": null, "j": null,
        "k": "2026-01-01", "l": "017", "m": "12", "n": null, "o": 5, "p": 0, "q": 685_230.15,
    });
    assert_eq!(document, expected);
}

#[test]
fn aliases_of_aliases_fill_neither_the_memory_nor_the_stack() {
    // Nine of nine of nine: a few hundred bytes for some millions of values.
    let mut wide = "a0: &a0 [x,x,x,x,x,x,x,x,x]\n".to_owned();
    for level in 1..7 {
        let repeated = vec![format!("*a{}", level - 1); 9].join(",");
        wide.push_str(&format!("a{level}: &a{level} [{repeated}]\n"));
    }
    let refused = |text: &str| parse(text).err().map(|error| error.to_string());
    assert_eq!(
        refused(&wide).as_deref(),
        Some("its aliases repeat too much")
    );
    // Each document as deep as the parser takes one, inside the next.
    let mut deep = String::from("a0: &a0 x\n");
    for level in 1..60 {
        deep.push_str(&format!(
            "a{level}: &a{level} {}*a{}{}\n",
            "[".repeat(240),
            level - 1,
            " ]".repeat(240)
        ));
    }
    assert_eq!(refused(&deep).as_deref(), Some("its aliases nest too deep"));
}

#[test]
fn anchors_aliases_and_merges_are_read_as_pyyaml_reads_them() {
    let document =
        parse("base: &b {x: 1, y: 2}\nmore:\n  <<: *b\n  y: 3\nlist: [*b]\n").expect("YAML");
    assert_eq!(document["more"], serde_json::json!({"x": 1, "y": 3}));
    assert_eq!(document["list"][0], serde_json::json!({"x": 1, "y": 2}));
    assert!(
        parse("a: !python/object x\n").is_err(),
        "a tag the safe loader refuses"
    );
    assert_eq!(parse("").expect("empty"), Value::Null);
    assert_eq!(parse("---\n...\n").expect("empty document"), Value::Null);
}

#[test]
fn comments_are_passed_over() {
    let text = "# heading\nsettings: # trailing\n  # above\n  - name: A # after\n    default: 3\n# closing\n";
    assert_eq!(
        parse(text).expect("YAML"),
        serde_json::json!({ "settings": [{ "name": "A", "default": 3 }] })
    );
}

#[test]
fn a_text_with_a_unicode_line_break_reads_back_as_it_was_written() {
    for text in [
        "a\u{2028}b",
        "\u{2029}",
        "a\u{2028}",
        "a\u{2028}\nb",
        "a\n\u{2028}b",
        "it's\u{2028}\u{2028}so",
    ] {
        for document in [
            Value::from(text),
            serde_json::json!({ "note": [text], text: 1 }),
        ] {
            let written = dump(&document, true);
            assert_eq!(parse(&written).expect("YAML"), document, "{written:?}");
        }
    }
    // As PyYAML reads them.
    assert_eq!(
        parse("- 'a \u{85}  b'\n- 'a \u{2028} \u{85} b'\n- 'a\r\n\r\n  b\u{2029}'\n")
            .expect("YAML"),
        serde_json::json!(["a b", "a\u{2028}\nb", "a\nb\u{2029}"])
    );
}

#[test]
fn what_follows_the_document_is_an_error() {
    // The first item of each is a whole document to the parser.
    for text in [
        "  - id: a\n- id: b\n",
        "  a: 1\nb: 2\n",
        "a: 1\n---\nb: 2\n",
        "a: 1\n...\nb: 2\n",
    ] {
        assert!(parse(text).is_err(), "{text:?}");
    }
    assert_eq!(
        parse("---\na: 1\n...\n# the end\n").expect("YAML"),
        serde_json::json!({"a": 1})
    );
}

#[test]
fn an_integer_past_64_bits_is_a_float() {
    assert_eq!(
        parse("[99999999999999999999, -99999999999999999999, 18446744073709551615, 0xFFFFFFFFFFFFFFFFF]")
            .expect("YAML"),
        serde_json::json!([1e20, -1e20, u64::MAX, 295_147_905_179_352_830_000.0])
    );
    let decimal = format!("1{}", "0".repeat(60));
    assert_eq!(parse(&decimal).expect("YAML"), serde_json::json!(1e60));
}

#[test]
fn any_number_of_comments_stands_before_a_value() {
    let comments = "  # c\n".repeat(2_000);
    for (value, read) in [
        ("  a: 1\n", serde_json::json!({"key": {"a": 1}})),
        ("  - 1\n", serde_json::json!({"key": [1]})),
        ("b: 2\n", serde_json::json!({"key": null, "b": 2})),
    ] {
        let text = format!("key:\n{comments}{value}");
        assert_eq!(parse(&text).expect("YAML"), read, "{value:?}");
        let text = format!("- key:\n{comments}  {value}");
        assert!(parse(&text).is_ok(), "{value:?}");
    }
    let text = format!("-\n{comments}  a\n");
    assert_eq!(parse(&text).expect("YAML"), serde_json::json!(["a"]));
}

#[test]
fn a_block_scalar_the_text_ends_in_gets_no_line_feed() {
    for (text, read) in [
        ("key: |\n  text", "text"),
        ("key: >\n  text", "text"),
        ("key: |+\n  text", "text"),
        ("key: |\n  text\n", "text\n"),
    ] {
        assert_eq!(parse(text).expect("YAML")["key"], read, "{text:?}");
    }
}

#[test]
fn an_empty_key_in_a_flow_sequence_is_a_pair() {
    for (text, read) in [
        ("[? a : v]", serde_json::json!([{"a": "v"}])),
        ("[? : v]", parse("[{? : v}]").expect("YAML")),
        ("[? :]", parse("[{? :}]").expect("YAML")),
    ] {
        assert_eq!(parse(text).expect("YAML"), read, "{text:?}");
    }
}
