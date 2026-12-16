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

const IMAGE: &str = "lscr.io/linuxserver/firefox:latest";

/// A recipe of one step `a` of `kind` with `fields`, rendered for a family and distribution.
fn one(kind: &str, family: &str, distro: &str, fields: Value) -> Value {
    let mut step = json!({ "id": "a", "kind": kind });
    step.as_object_mut()
        .unwrap()
        .extend(fields.as_object().cloned().unwrap_or_default());
    let body = json!({ "app_id": "firefox", "steps": [step] });
    let recipe = crate::bakery::recipe(body.as_object().unwrap()).unwrap();
    render(&recipe, IMAGE, family, false, distro, "/config")
}

fn text(rendered: &Value) -> &str {
    rendered["dockerfile"].as_str().unwrap()
}

fn troubled(rendered: &Value) -> bool {
    !rendered["problems"].as_array().unwrap().is_empty()
}

#[test]
fn an_application_comes_from_where_its_distribution_gets_it() {
    let app = |name: &str| json!({ "options": { "app": name } });
    let debian = one("app", "debian", "debian", app("chromium"));
    let debian = text(&debian);
    assert!(
        !debian.contains("add-apt-repository")
            && debian.contains("grep -lE '^Exec=[^ ]*chromium'")
            && debian.contains("--no-sandbox|")
    );
    assert!(
        debian.contains("> /etc/xdg/mimeapps.list")
            && debian.contains("<command>chromium --no-sandbox</command>")
    );
    assert!(
        text(&one("app", "debian", "ubuntu", app("chromium")))
            .contains("add-apt-repository -y ppa:xtradeb/apps")
    );
    let fedora = one(
        "app",
        "fedora",
        "fedora",
        json!({ "options": { "app": "chromium", "menu": false, "default": false } }),
    );
    let fedora = text(&fedora);
    assert!(
        fedora.contains("Exec=[^ ]*chromium-browser")
            && !fedora.contains("mimeapps")
            && !fedora.contains("menu.xml")
    );
    let chrome = one("app", "debian", "ubuntu", app("chrome"));
    let chrome = text(&chrome);
    assert!(chrome.contains("signed-by=/etc/apt/keyrings/google-chrome.asc"));
    assert!(chrome.find("sources.list.d") < chrome.find("apt-get update"));
    assert!(
        text(&one("app", "debian", "debian", app("firefox")))
            .contains("Pin: origin packages.mozilla.org")
    );
    assert!(troubled(&one("app", "alpine", "alpine", app("chrome"))));
    let offered = kits::offers("alpine", "alpine");
    let apps = offered["apps"].as_object().unwrap();
    assert!(!apps.contains_key("chrome") && apps.contains_key("firefox"));
}

#[test]
fn a_personal_package_archive_is_an_ubuntu_step() {
    let step = json!({ "options": { "ppas": ["ppa:libretro/stable"] }, "packages": ["retroarch"] });
    assert!(
        text(&one("ppa", "debian", "ubuntu", step.clone()))
            .contains("add-apt-repository -y ppa:libretro/stable")
    );
    assert!(troubled(&one("ppa", "debian", "debian", step)));
    assert!(troubled(&one(
        "ppa",
        "debian",
        "ubuntu",
        json!({ "options": { "ppas": ["x; id"] }, "packages": ["a"] })
    )));
    assert_eq!(kits::offers("debian", "debian")["hidden"], json!(["ppa"]));
    assert_eq!(kits::offers("debian", "ubuntu")["hidden"], json!([]));
}

#[test]
fn a_development_kit_installs_its_packages_outside_the_home_directory() {
    let kit = |kit: &str, packages: Value| {
        let mut fields = json!({ "options": { "kit": kit } });
        if !packages.is_null() {
            fields["packages"] = packages;
        }
        one("devkit", "debian", "debian", fields)
    };
    let python = kit("python", json!(["requests>=2"]));
    let python = text(&python);
    assert!(python.contains("/opt/venv/bin/pip install --no-cache-dir \\\n    'requests>=2'"));
    assert!(python.contains("ENV PATH=\"${PATH}:/opt/venv/bin\""));
    assert!(!text(&kit("python", Value::Null)).contains("ENV"));
    assert!(
        text(&kit("node", json!(["typescript"])))
            .contains("nodejs && \\\n  if ! command -v npm >/dev/null; then")
    );
    assert!(
        text(&kit("go", json!(["github.com/junegunn/fzf"])))
            .contains("github.com/junegunn/fzf@latest")
    );
    assert!(troubled(&kit("java", json!(["x"]))));
    assert!(troubled(&kit("python", json!(["a; id"]))));
}

#[test]
fn the_start_of_a_session_and_of_its_container_are_files_of_the_image() {
    let replaced = one(
        "launch",
        "debian",
        "debian",
        json!({ "script": "app --flag\n" }),
    );
    let replaced = text(&replaced);
    assert!(
        replaced.contains("'app --flag'")
            && replaced.contains("do cp /tmp/autostart \"$file\"; done")
    );
    assert!(
        text(&one(
            "launch",
            "debian",
            "debian",
            json!({ "options": { "placement": "before" }, "script": "xterm &" })
        ))
        .contains("cat /tmp/autostart \"$file\" > /tmp/autostart.new")
    );
    let once = one(
        "startup",
        "debian",
        "debian",
        json!({ "options": { "name": "Fix Perms" }, "script": "chown abc /data" }),
    );
    let once = text(&once);
    assert!(
        once.contains("'#!/usr/bin/with-contenv bash'")
            && once.contains("chmod 755 /custom-cont-init.d/fix-perms")
    );
    assert!(!once.contains("/custom-services.d/a"));
    assert!(
        text(&one(
            "startup",
            "debian",
            "debian",
            json!({ "options": { "mode": "service" }, "script": "#!/bin/sh\nexec sleep 1" })
        ))
        .contains("/custom-services.d/sealskin-a")
    );
    assert!(troubled(&one("launch", "debian", "debian", json!({}))));
    assert!(troubled(&one(
        "startup",
        "debian",
        "debian",
        json!({ "script": "  \n" })
    )));
}
