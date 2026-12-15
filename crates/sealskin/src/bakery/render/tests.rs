// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

#![expect(clippy::unwrap_used, reason = "tests")]

use super::*;

#[test]
fn recipes_are_rendered_as_python_renders_them() {
    let cases: Value =
        serde_json::from_str(include_str!("../../../tests/fixtures/bakery/render.json")).unwrap();
    let cases = cases.as_array().unwrap();
    assert_eq!(cases.len(), 26);
    for (index, case) in cases.iter().enumerate() {
        let got = render(
            case["recipe"].as_object().unwrap(),
            case["image"].as_str().unwrap(),
            case["family"].as_str().unwrap(),
            case["portable"].as_bool().unwrap(),
            case["distro"].as_str().unwrap(),
            "/config",
        );
        let expected = &case["rendered"];
        if got["dockerfile"] != expected["dockerfile"] {
            let (got, expected) = (
                got["dockerfile"].as_str().unwrap(),
                expected["dockerfile"].as_str().unwrap(),
            );
            let line = got
                .lines()
                .zip(expected.lines())
                .position(|(a, b)| a != b)
                .unwrap_or(0);
            panic!(
                "case {index}: line {line}:\n  rust:   {:?}\n  python: {:?}",
                got.lines().nth(line),
                expected.lines().nth(line)
            );
        }
        assert_eq!(got, *expected, "case {index}");
    }
}

#[test]
fn scripts_os_releases_and_offers_are_pythons() {
    let fixture: Value =
        serde_json::from_str(include_str!("../../../tests/fixtures/bakery/scripts.json")).unwrap();
    for case in fixture["join_script"].as_array().unwrap() {
        assert_eq!(
            json!(join_script(case["script"].as_str().unwrap())),
            case["commands"],
            "{case}"
        );
    }
    for case in fixture["os_release"].as_array().unwrap() {
        let fields = parse_os_release(case["text"].as_str().unwrap());
        assert_eq!(Value::Object(fields.clone()), case["fields"], "{case}");
        assert_eq!(json!(family_of(&fields)), case["family"], "{case}");
    }
    for case in fixture["offers"].as_array().unwrap() {
        assert_eq!(
            kits::offers(
                case["family"].as_str().unwrap(),
                case["distro"].as_str().unwrap()
            ),
            case["offers"],
            "{case}"
        );
    }
}

#[test]
fn a_step_problem_is_its_sentence_with_the_steps_value() {
    assert_eq!(
        StepError::about("file_missing", "x.txt").message(),
        "The file 'x.txt' is not among the recipe's files."
    );
    assert_eq!(
        StepError::new("no_files").message(),
        "Add at least one file."
    );
}
