// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The files of `tests/fixtures/records`, written by the Python server's `user_manager`
//! (`tests/fixtures/write_records.py`), read and written again as it reads and writes them, and
//! the settings it gives each user.

use super::*;
use std::path::PathBuf;

fn fixtures() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/records")
}

fn json_file(name: &str) -> Value {
    serde_json::from_str(&std::fs::read_to_string(fixtures().join(name)).expect("a fixture"))
        .expect("JSON")
}

fn directory() -> Directory {
    Directory::load(
        &fixtures().join("keys"),
        &fixtures().join("groups"),
        "/staff",
    )
    .expect("the records")
}

/// A document as JSON reads it, so a float the Python server wrote compares with one read here.
fn comparable(value: &Value) -> Value {
    serde_json::from_str(&value.to_string()).expect("JSON")
}

#[test]
fn a_user_file_is_written_as_the_python_server_writes_it() {
    let Value::Object(users) = json_file("users.json") else {
        panic!("an object")
    };
    for (name, record) in users {
        let settings = record["settings"].as_object().expect("settings");
        let written =
            std::fs::read_to_string(fixtures().join("keys/users").join(&name)).expect("the file");
        assert_eq!(
            render_user_file(record["public_key"].as_str().expect("a key"), settings),
            written,
            "{name}"
        );
    }
}

#[test]
fn a_user_file_reads_back_as_its_settings_over_the_defaults() {
    let Value::Object(users) = json_file("users.json") else {
        panic!("an object")
    };
    let directory = directory();
    for (name, record) in users {
        let user = directory.get(&name).expect("the user");
        assert_eq!(
            user.public_key,
            record["public_key"].as_str().expect("a key").trim(),
            "{name}"
        );
        let settings = Value::Object(user.settings.expect("settings"));
        for (key, value) in record["settings"].as_object().expect("settings") {
            if key != "group" && key != "groups" {
                assert_eq!(comparable(&settings[key]), *value, "{name}: {key}");
            }
        }
    }
    let root = directory.get("root").expect("an administrator");
    assert!(
        root.is_admin
            && root.settings.is_none()
            && root.public_key.starts_with("-----BEGIN PUBLIC KEY-----")
    );
    assert!(
        directory
            .get(ADMIN)
            .expect("the built-in administrator")
            .is_admin,
        "with no file of its own"
    );
    assert!(directory.get("nobody").is_none());
}

#[test]
fn the_settings_a_user_runs_under_are_the_python_servers() {
    let Value::Object(expected) = json_file("effective.json") else {
        panic!("an object")
    };
    let directory = directory();
    for (name, cases) in expected {
        for case in cases.as_array().expect("cases") {
            let provider_groups = case["provider_groups"].as_array().map(Vec::as_slice);
            let label = format!("{name} with {}", case["provider_groups"]);
            let effective = Value::Object(directory.effective_settings(&name, provider_groups));
            assert_eq!(comparable(&effective), case["effective"], "{label}");
            let keys: Vec<&String> = effective.as_object().expect("an object").keys().collect();
            let order: Vec<&String> = case["effective"]
                .as_object()
                .expect("an object")
                .keys()
                .collect();
            assert_eq!(keys, order, "the order of {label}");
            assert_eq!(
                Value::Bool(directory.held(&name, provider_groups)),
                case["held"],
                "held: {label}"
            );
            assert_eq!(
                json!(directory.groups_of(&name, provider_groups)),
                case["groups"],
                "groups: {label}"
            );
        }
    }
}
