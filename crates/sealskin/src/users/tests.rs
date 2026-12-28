// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The files of `tests/fixtures/records`, written by the Python server's `user_manager`
//! (`tests/fixtures/write_records.py`), read and written again as it reads and writes them, and
//! the settings it gives each user.

use super::*;
use std::path::{Path, PathBuf};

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

/// A directory on files of its own, with the groups and users of the Python server's
/// `test_policy.py`.
fn policy(root: &Path) -> Directory {
    let (keys, groups) = (root.join("keys"), root.join("groups"));
    let mut directory = Directory::load(&keys, &groups, "").expect("an empty directory");
    for (name, settings) in [
        (
            "staff",
            json!({"gpu": false, "session_limit": 2, "sso_groups": ["employees"]}),
        ),
        (
            "power",
            json!({"gpu": true, "session_limit": 5, "public_sharing": true}),
        ),
    ] {
        directory
            .write_group(name, settings.as_object().expect("an object"))
            .expect("written");
    }
    directory
}

fn settings_with(extra: &Value) -> Map<String, Value> {
    let mut settings = default_user_settings();
    settings.extend(extra.as_object().expect("an object").clone());
    settings
}

#[test]
fn no_group_file_may_take_a_reserved_name_and_the_default_group_stays() {
    let root = tempfile::tempdir().expect("a directory");
    let mut directory = policy(root.path());
    for name in RESERVED_GROUP_NAMES {
        assert!(matches!(
            directory.write_group(name, &Map::new()),
            Err(Refused::Invalid(_))
        ));
    }
    assert!(matches!(
        directory.delete_group(DEFAULT_GROUP),
        Err(Refused::Invalid(_))
    ));
    assert!(!directory.groups().contains_key(DEFAULT_GROUP));
    directory.delete_group("staff").expect("deleted");
    assert!(matches!(
        directory.delete_group("staff"),
        Err(Refused::Invalid(why)) if why == "Group 'staff' not found."
    ));
}

fn names(list: &[&str]) -> Vec<String> {
    list.iter().map(|name| (*name).to_owned()).collect()
}

fn named(list: &[&str]) -> Vec<Value> {
    list.iter().map(|name| json!(name)).collect()
}

#[test]
fn a_user_in_no_group_keeps_their_own_settings_and_is_judged_by_the_default_group() {
    let root = tempfile::tempdir().expect("a directory");
    let mut directory = policy(root.path());
    directory
        .create_user(
            "bob",
            Some(""),
            &settings_with(&json!({"group": "staff", "public_sharing": true})),
        )
        .expect("made");
    directory
        .create_user(
            "carol",
            Some(""),
            &settings_with(&json!({"session_limit": 3, "gpu": false})),
        )
        .expect("made");
    let effective = directory.effective_settings("carol", None);
    assert_eq!(
        json!([
            effective["session_limit"],
            effective["gpu"],
            effective["groups"],
            effective["group"]
        ]),
        json!([3, false, ["default"], "default"])
    );
    assert!(directory.groups_of("carol", None).is_empty());
    // The group of an older record's `none` is no group.
    directory
        .update_user_settings(
            "carol",
            &settings_with(&json!({"group": "none", "groups": ["none", "default"]})),
        )
        .expect("updated");
    let again =
        Directory::load(&root.path().join("keys"), &root.path().join("groups"), "").expect("read");
    let stored = again
        .get("carol")
        .expect("carol")
        .settings
        .expect("settings");
    assert_eq!(
        (&stored["groups"], &stored["group"]),
        (&json!([]), &json!("default"))
    );
}

#[test]
fn a_user_a_sign_in_creates_in_no_group_is_held_until_grouped_or_approved() {
    let root = tempfile::tempdir().expect("a directory");
    let mut directory = policy(root.path());
    directory
        .ensure_user(
            "erin",
            "oidc",
            "oidc https://idp sub-9",
            &names(&["nobody"]),
            true,
            true,
        )
        .expect("made");
    let approved = |directory: &Directory, name: &str| {
        directory
            .get(name)
            .expect("the user")
            .settings
            .expect("settings")
            .get("approved")
            .cloned()
    };
    assert_eq!(approved(&directory, "erin"), Some(json!(false)));
    assert!(directory.held("erin", Some(&named(&["nobody"]))));
    // A group the provider names later lets the user in, as does one by mapping.
    assert!(!directory.held("erin", Some(&named(&["power"]))));
    assert!(!directory.held("erin", Some(&named(&["employees"]))));
    directory
        .update_user_settings("erin", &settings_with(&json!({"groups": ["power"]})))
        .expect("updated");
    assert!(!directory.held("erin", None));
    directory
        .update_user_settings("erin", &default_user_settings())
        .expect("updated");
    assert!(directory.held("erin", None));
    assert_eq!(approved(&directory, "erin"), Some(json!(false)));
    directory.approve("erin", &[]).expect("approved");
    assert!(!directory.held("erin", None));
    assert_eq!(approved(&directory, "erin"), Some(json!(true)));
    assert_eq!(
        directory.effective_settings("erin", None)["groups"],
        json!(["default"])
    );
    // Off, the setting stops holding new users and releases nobody already held.
    directory
        .ensure_user("ed", "proxy", "", &[], true, true)
        .expect("made");
    assert!(directory.held("ed", None));
    directory
        .ensure_user("frank", "proxy", "", &[], true, false)
        .expect("made");
    assert_eq!(approved(&directory, "frank"), None);
    assert!(!directory.held("frank", None));
    assert!(directory.held("ed", None));
}

#[test]
fn a_user_the_provider_puts_in_a_group_or_an_administrator_made_is_never_held() {
    let root = tempfile::tempdir().expect("a directory");
    policy(root.path());
    // The provider's administrator group counts as a group, with no SealSkin group of that name.
    let mut directory = Directory::load(
        &root.path().join("keys"),
        &root.path().join("groups"),
        "/sealskin-admins",
    )
    .expect("read");
    directory
        .ensure_user(
            "gina",
            "oidc",
            "oidc https://idp sub-2",
            &names(&["employees"]),
            true,
            true,
        )
        .expect("made");
    let settings = directory
        .get("gina")
        .expect("gina")
        .settings
        .expect("settings");
    assert_eq!(settings["approved"], json!(false));
    assert!(!directory.held("gina", None));
    directory
        .ensure_user(
            "greg",
            "oidc",
            "oidc https://idp sub-4",
            &names(&["sealskin-admins"]),
            true,
            true,
        )
        .expect("made");
    assert!(!directory.held("greg", None));
    assert!(!directory.held("greg", Some(&named(&["sealskin-admins"]))));
    assert!(directory.held("greg", Some(&named(&["nobody"]))));
    // As the dashboard lists them: held, and whether they administer.
    let listed = |name: &str| (directory.held(name, None), directory.administers(name));
    assert_eq!(listed("gina"), (false, false));
    assert_eq!(listed("greg"), (false, true));
    directory
        .create_user("hank", Some(""), &default_user_settings())
        .expect("made");
    assert!(!directory.held("hank", None));
    assert!(!directory.held(ADMIN, None));
}

#[test]
fn an_inactive_account_is_no_administrator_but_by_its_own_switch() {
    let root = tempfile::tempdir().expect("a directory");
    let mut directory = policy(root.path());
    directory
        .write_group(
            "chiefs",
            json!({"admin": true, "sso_groups": ["idp-chiefs"]})
                .as_object()
                .expect("an object"),
        )
        .expect("written");
    let mut directory = Directory::load(
        &root.path().join("keys"),
        &root.path().join("groups"),
        "sealskin-admins",
    )
    .expect("read");
    for (name, groups, own) in [
        ("greg", vec!["sealskin-admins"], json!({})),
        ("hugo", vec!["idp-chiefs"], json!({})),
        ("ida", vec![], json!({"groups": ["chiefs"]})),
        ("jane", vec!["sealskin-admins"], json!({"admin": true})),
        ("kim", vec!["employees"], json!({})),
    ] {
        directory
            .ensure_user(name, "proxy", "", &names(&groups), true, false)
            .expect("made");
        let mut judged = |active: bool| {
            let mut settings = settings_with(&own);
            settings.insert("active".into(), json!(active));
            directory
                .update_user_settings(name, &settings)
                .expect("saved");
            (directory.administers(name), directory.shut_out(name))
        };
        let (admin, own) = (name != "kim", name == "jane");
        assert_eq!(judged(true), (admin, false), "{name}, active");
        assert_eq!(judged(false), (own, !own), "{name}, inactive");
    }
    assert!(!directory.shut_out(ADMIN));
}

#[test]
fn the_groups_a_refresh_names_take_the_place_of_those_kept() {
    let root = tempfile::tempdir().expect("a directory");
    let mut directory = policy(root.path());
    directory
        .ensure_user("kim", "oidc", "idp 1", &names(&["employees"]), true, false)
        .expect("made");
    assert_eq!(directory.groups_of("kim", None), ["staff"]);
    directory
        .note_provider_groups("kim", &names(&["/power", " "]))
        .expect("kept");
    assert_eq!(directory.groups_of("kim", None), ["power"]);
    directory.reload().expect("read");
    assert_eq!(directory.groups_of("kim", None), ["power"]);
    directory.note_provider_groups("kim", &[]).expect("kept");
    assert!(directory.groups_of("kim", None).is_empty());
    // Nobody is made by it.
    directory
        .note_provider_groups("nobody", &names(&["power"]))
        .expect("passed over");
    assert!(directory.get("nobody").is_none());
}

#[test]
fn the_catalog_is_the_users_own_else_the_first_groups() {
    let root = tempfile::tempdir().expect("a directory");
    let mut directory = policy(root.path());
    for (name, settings) in [
        ("staff", json!({"proot_catalog": "cat-staff"})),
        ("lab", json!({"proot_catalog": "cat-lab"})),
        ("plain", json!({"gpu": false})),
    ] {
        directory
            .write_group(name, settings.as_object().expect("an object"))
            .expect("written");
    }
    for (name, settings) in [
        ("alice", json!({"groups": ["plain", "lab", "staff"]})),
        (
            "bob",
            json!({"groups": ["staff"], "proot_catalog": "cat-own"}),
        ),
        ("carol", json!({})),
    ] {
        directory
            .create_user(name, Some(""), &settings_with(&settings))
            .expect("made");
    }
    directory
        .write_user_file(
            "dan",
            "",
            &settings_with(&json!({"admin": true, "proot_catalog": "cat-own"})),
        )
        .expect("written");
    directory.reload().expect("read");
    let catalog = |name: &str| directory.effective_settings(name, None)["proot_catalog"].clone();
    assert_eq!(catalog("alice"), json!("cat-lab"));
    assert_eq!(catalog("bob"), json!("cat-own"));
    assert_eq!(catalog("carol"), Value::Null);
    let dan = directory.effective_settings("dan", None);
    assert_eq!(
        (&dan["admin"], &dan["proot_catalog"]),
        (&json!(true), &json!("cat-own"))
    );
}

#[test]
fn approving_places_the_user_in_the_groups_named_beside_those_the_record_has() {
    let root = tempfile::tempdir().expect("a directory");
    let mut directory = policy(root.path());
    let held = settings_with(&json!({"groups": ["power"], "approved": false}));
    directory
        .create_user("erin", Some(""), &held)
        .expect("made");
    assert!(matches!(
        directory.approve("erin", &["power".into(), "nobody".into()]),
        Err(Refused::Invalid(why)) if why == "No group named 'nobody'."
    ));
    assert_eq!(
        directory
            .get("erin")
            .expect("erin")
            .settings
            .expect("settings")["approved"],
        json!(false)
    );
    directory
        .approve("erin", &["staff".into(), "power".into()])
        .expect("approved");
    let stored = directory
        .get("erin")
        .expect("erin")
        .settings
        .expect("settings");
    assert_eq!(
        (&stored["approved"], &stored["groups"]),
        (&json!(true), &json!(["power", "staff"]))
    );
    assert!(!directory.held("erin", None));
    assert_eq!(
        directory.effective_settings("erin", None)["session_limit"],
        json!(2)
    );
    assert!(matches!(
        directory.approve("nobody", &[]),
        Err(Refused::Invalid(_))
    ));
}

#[test]
fn updating_a_user_keeps_what_the_server_records_on_them() {
    let root = tempfile::tempdir().expect("a directory");
    let mut directory = policy(root.path());
    let bound = settings_with(
        &json!({"auth": {"saml": "saml idp dave"}, "provider_groups": ["employees"]}),
    );
    directory
        .create_user("dave", Some(""), &bound)
        .expect("made");
    directory
        .update_user_settings("dave", &settings_with(&json!({"session_limit": 1})))
        .expect("updated");
    let stored = directory
        .get("dave")
        .expect("dave")
        .settings
        .expect("settings");
    assert_eq!(stored["auth"], json!({"saml": "saml idp dave"}));
    assert_eq!(stored["session_limit"], json!(1));
    assert_eq!(directory.groups_of("dave", None), ["staff"]);
}

#[test]
fn names_a_file_cannot_take_are_refused() {
    let root = tempfile::tempdir().expect("a directory");
    let mut directory = policy(root.path());
    for name in [
        "alice\n",
        "al ice",
        "../x",
        "",
        "sealskin_uploads",
        &"a".repeat(129),
    ] {
        assert!(
            matches!(
                directory.create_user(name, Some(""), &Map::new()),
                Err(Refused::Invalid(_))
            ),
            "{name:?}"
        );
    }
    let storage = root.path().join("storage");
    assert!(matches!(
        create_home_dir(&storage, "alice", "home\n"),
        Err(Refused::Invalid(_))
    ));
    create_home_dir(&storage, "alice", "work").expect("made");
    assert!(storage.join("alice/work/Desktop/files").is_dir());
    assert!(matches!(
        create_home_dir(&storage, "alice", "work"),
        Err(Refused::Invalid(why)) if why == "Home directory 'work' already exists for user 'alice'."
    ));
    assert_eq!(home_dirs(&storage, "alice"), ["work"]);
    assert!(matches!(
        delete_home_dir(&storage, "alice", "my.home"),
        Err(Refused::Invalid(why)) if why == "Invalid home directory name."
    ));
    delete_home_dir(&storage, "alice", "work").expect("deleted");
    assert!(home_dirs(&storage, "alice").is_empty());
}

#[test]
fn users_are_listed_in_the_order_they_came_until_a_restart_sorts_them() {
    let root = tempfile::tempdir().expect("a directory");
    let mut directory = policy(root.path());
    for name in ["carol", "alice", "bob"] {
        directory
            .create_user(name, Some(""), &Map::new())
            .expect("made");
    }
    directory
        .create_admin(
            "root2",
            Some("-----BEGIN PUBLIC KEY-----\nx\n-----END PUBLIC KEY-----\n"),
        )
        .expect("made");
    let names = |directory: &Directory| -> Vec<String> {
        directory
            .plain_users()
            .map(|user| user.username.clone())
            .collect()
    };
    assert_eq!(names(&directory), ["carol", "alice", "bob"]);
    directory
        .delete_user("alice", &root.path().join("storage"))
        .expect("deleted");
    assert_eq!(names(&directory), ["carol", "bob"]);
    let restarted =
        Directory::load(&root.path().join("keys"), &root.path().join("groups"), "").expect("read");
    assert_eq!(names(&restarted), ["bob", "carol"]);
    assert_eq!(
        restarted
            .admins()
            .map(|user| user.username.as_str())
            .collect::<Vec<_>>(),
        ["root2"]
    );
    assert!(matches!(
        directory.delete_user("root2", Path::new("/nonexistent")),
        Err(Refused::Invalid(why)) if why == "Cannot delete an admin user."
    ));
}

#[test]
fn a_body_is_taken_as_the_settings_models_take_it() {
    let body = json!({"session_cpus": 2, "storage_limit": "3", "active": "yes", "extra": 1});
    let taken = crate::form::validate(
        "UserSettings",
        &user_settings_fields(),
        body.as_object().expect("an object"),
    )
    .expect("valid");
    let names: Vec<&String> = taken.keys().collect();
    assert_eq!(names.first().map(|name| name.as_str()), Some("active"));
    assert_eq!(names.last().map(|name| name.as_str()), Some("approved"));
    assert_eq!(taken["session_cpus"].to_string(), "2.0");
    assert_eq!(
        (&taken["storage_limit"], &taken["active"]),
        (&json!(3), &json!(true))
    );
    assert_eq!(
        taken["session_hours"],
        json!(-1),
        "a default is kept as it is"
    );
    let group = crate::form::validate(
        "GroupSettings",
        &group_settings_fields(),
        json!({"allowance_period": "year"})
            .as_object()
            .expect("an object"),
    );
    assert!(group.is_err());
    let group = crate::form::validate("GroupSettings", &group_settings_fields(), &Map::new())
        .expect("valid");
    assert_eq!(group.len(), 32);
    assert_eq!(
        (&group["gpu"], &group["pools"], &group["sso_groups"]),
        (&Value::Null, &json!([]), &json!([]))
    );
}
