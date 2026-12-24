// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The templates: the cases of the Python server's `test_config_store.py` and
//! `test_template_limits.py` that keep and check them.

use super::*;

fn object(value: Value) -> Map<String, Value> {
    value.as_object().cloned().expect("an object")
}

fn templates() -> (tempfile::TempDir, Templates) {
    let directory = tempfile::tempdir().expect("a directory");
    let templates = Templates::load(
        &directory.path().join("user"),
        &directory.path().join("none"),
    );
    (directory, templates)
}

fn template(value: Value) -> Map<String, Value> {
    form::validate("AppTemplate", &template_fields(), &object(value)).expect("a template")
}

fn given(value: &Value) -> Vec<String> {
    TEMPLATE_LIMITS
        .iter()
        .filter(|limit| value.get(**limit).is_some())
        .map(|limit| (*limit).to_owned())
        .collect()
}

#[test]
fn a_blank_default_is_written_where_there_is_none() {
    let (directory, templates) = templates();
    assert_eq!(
        templates.listed(),
        [
            json!({ "name": "Default", "settings": {}, "session_hours": null, "session_idle_minutes": null })
        ]
    );
    assert_eq!(
        std::fs::read_to_string(directory.path().join("user/default.yml")).expect("written"),
        "name: Default\nsettings: {}\n"
    );
}

#[test]
fn template_save_reuses_hand_edited_file() {
    let (directory, mut templates) = templates();
    let odd = directory.path().join("user/whatever.yml");
    persistence::write_yaml(&odd, &json!({ "name": "Gaming", "settings": { "A": "1" } }))
        .expect("written");
    templates.reload();
    assert_eq!(templates.files["Gaming"], odd);
    templates
        .save(&template(
            json!({ "name": "Gaming", "settings": { "A": "2" } }),
        ))
        .expect("saved");
    assert_eq!(templates.get("Gaming")["settings"], json!({ "A": "2" }));
    assert_eq!(templates.files["Gaming"], odd);
    templates.delete("Gaming").expect("deleted");
    assert!(templates.get("Gaming").is_empty());
}

#[test]
fn migrate_legacy_template_settings_as_python_does() {
    let migrate = |value: Value| Value::Object(migrate_legacy_template_settings(&object(value)));
    assert_eq!(migrate(json!({})), json!({}));
    assert_eq!(
        migrate(json!({ "TITLE": "x", "SELKIES_VIDEO_CRF": "5-50" })),
        json!({ "TITLE": "x", "SELKIES_VIDEO_CRF": "5-50" })
    );
    assert_eq!(
        migrate(json!({
            "SELKIES_H264_CRF": "10-40", "SELKIES_H264_FULLCOLOR": "true", "SELKIES_H264_STREAMING_MODE": "true",
            "SELKIES_H264_PAINTOVER_CRF": "20", "SELKIES_H264_PAINTOVER_BURST_FRAMES": "3", "SELKIES_IS_MANUAL_RESOLUTION_MODE": "true",
        })),
        json!({
            "SELKIES_VIDEO_CRF": "10-40", "SELKIES_VIDEO_FULLCOLOR": "true", "SELKIES_VIDEO_STREAMING_MODE": "true",
            "SELKIES_VIDEO_PAINTOVER_CRF": "20", "SELKIES_VIDEO_PAINTOVER_BURST_FRAMES": "3", "SELKIES_MANUAL_RESOLUTION": "true",
        })
    );
    assert_eq!(
        migrate(json!({ "SELKIES_H264_CRF": "1-2", "SELKIES_VIDEO_CRF": "3-4" })),
        json!({ "SELKIES_VIDEO_CRF": "3-4" })
    );
    for (given, policy) in [
        (json!({ "SELKIES_CLIPBOARD_ENABLED": "false" }), "false"),
        (json!({ "SELKIES_CLIPBOARD_OUT_ENABLED": "false" }), "in"),
        (json!({ "SELKIES_CLIPBOARD_IN_ENABLED": "false" }), "out"),
        (
            json!({ "SELKIES_CLIPBOARD_IN_ENABLED": "true", "SELKIES_CLIPBOARD_OUT_ENABLED": "true" }),
            "true",
        ),
        (
            json!({ "SELKIES_CLIPBOARD_IN_ENABLED": "false", "SELKIES_ENABLE_CLIPBOARD": "in" }),
            "in",
        ),
    ] {
        assert_eq!(
            migrate(given.clone()),
            json!({ "SELKIES_ENABLE_CLIPBOARD": policy }),
            "{given}"
        );
    }
    assert_eq!(
        migrate(json!({ "SELKIES_ENCODER": "x264enc,x264enc-striped,jpeg" })),
        json!({ "SELKIES_ENCODER": "h264enc,jpeg" })
    );
    assert_eq!(
        migrate(json!({ "SELKIES_ENCODER": "h264enc-striped,vp9enc" })),
        json!({ "SELKIES_ENCODER": "h264enc,vp9enc" })
    );
    assert_eq!(
        migrate(json!({ "SELKIES_ENCODER": "x264enc,h264enc" })),
        json!({ "SELKIES_ENCODER": "h264enc" })
    );
    assert_eq!(
        migrate(json!({ "DASHBOARD": "selkies-dashboard-wish" })),
        json!({ "SELKIES_UI_LAYOUT": "wish,default,edge" })
    );
    assert_eq!(
        migrate(json!({ "DASHBOARD": "selkies-dashboard" })),
        json!({})
    );
    assert_eq!(
        migrate(json!({ "DASHBOARD": "selkies-dashboard-wish", "SELKIES_UI_LAYOUT": "edge" })),
        json!({ "SELKIES_UI_LAYOUT": "edge" })
    );
}

#[test]
fn load_app_templates_migrates_legacy_keys() {
    let (directory, mut templates) = templates();
    persistence::write_yaml(
        &directory.path().join("user/old.yml"),
        &json!({ "name": "Old", "settings": { "SELKIES_H264_CRF": "10-40", "SELKIES_CLIPBOARD_ENABLED": "false" } }),
    )
    .expect("written");
    templates.reload();
    assert_eq!(
        templates.get("Old")["settings"],
        json!({ "SELKIES_VIDEO_CRF": "10-40", "SELKIES_ENABLE_CLIPBOARD": "false" })
    );
}

#[test]
fn a_templates_limits_are_saved_and_loaded_and_unset_ones_left_out() {
    let (directory, mut templates) = templates();
    templates
        .save(&template(
            json!({ "name": "Kiosk", "settings": { "TITLE": "Kiosk" }, "session_hours": 3 }),
        ))
        .expect("saved");
    let path = directory.path().join("user/kiosk.yml");
    assert_eq!(
        std::fs::read_to_string(&path).expect("written"),
        "name: Kiosk\nsettings:\n  TITLE: Kiosk\nsession_hours: 3.0\n"
    );
    assert_eq!(
        Value::Object(templates.get("Kiosk")),
        json!({ "name": "Kiosk", "settings": { "TITLE": "Kiosk" }, "session_hours": 3.0 })
    );
    persistence::write_yaml(
        &directory.path().join("user/odd.yml"),
        &json!({ "name": "Odd", "settings": {}, "session_hours": "two", "session_idle_minutes": "15" }),
    )
    .expect("written");
    templates.reload();
    assert_eq!(
        Value::Object(templates.get("Odd")),
        json!({ "name": "Odd", "settings": {}, "session_idle_minutes": 15.0 })
    );
}

#[test]
fn only_an_administrator_sets_changes_or_deletes_a_templates_limits() {
    let (_directory, mut templates) = templates();
    templates
        .save(&template(
            json!({ "name": "Kiosk", "settings": {}, "session_hours": 2.0 }),
        ))
        .expect("saved");
    let check = |templates: &Templates, value: Value, administrator: bool| {
        checked_template(
            templates,
            template(value.clone()),
            &given(&value),
            administrator,
        )
    };
    let kept = check(
        &templates,
        json!({ "name": "Kiosk", "settings": { "TITLE": "New" } }),
        false,
    )
    .expect("taken");
    assert_eq!(
        (&kept["session_hours"], &kept["session_idle_minutes"]),
        (&json!(2.0), &Value::Null)
    );
    let same = check(&templates, json!({ "name": "Kiosk", "settings": {}, "session_hours": 2, "session_idle_minutes": null }), false).expect("taken");
    assert_eq!(same["session_hours"], json!(2.0));
    for change in [
        json!({ "session_hours": -1 }),
        json!({ "session_hours": null }),
        json!({ "session_idle_minutes": 30 }),
    ] {
        let mut value = object(json!({ "name": "Kiosk", "settings": {} }));
        value.extend(object(change.clone()));
        let refused = check(&templates, Value::Object(value), false).expect_err("refused");
        assert!(
            refused.0 == 403 && refused.1.contains("administrator"),
            "{change}"
        );
    }
    assert_eq!(
        check(
            &templates,
            json!({ "name": "New", "settings": {}, "session_hours": -1 }),
            false
        )
        .expect_err("refused")
        .0,
        403
    );
    let changed = check(&templates, json!({ "name": "Kiosk", "settings": {}, "session_hours": null, "session_idle_minutes": 15 }), true).expect("taken");
    assert_eq!(
        (&changed["session_hours"], &changed["session_idle_minutes"]),
        (&Value::Null, &json!(15.0))
    );
    let left_out = check(
        &templates,
        json!({ "name": "Kiosk", "settings": {}, "session_idle_minutes": 15 }),
        true,
    )
    .expect("taken");
    assert_eq!(
        (
            &left_out["session_hours"],
            &left_out["session_idle_minutes"]
        ),
        (&json!(2.0), &json!(15.0))
    );
    assert!(administrators_only(&templates.get("Kiosk")));
}

#[test]
fn an_editor_keeps_what_only_an_administrator_sets() {
    let stored = object(
        json!({ "DOCKER_PRIVILEGED": true, "CUSTOM_USER": "worker", "LD_PRELOAD": "/opt/x.so", "TITLE": "Work" }),
    );
    let merged = editor_settings(&stored, &object(json!({ "TITLE": "Desk" }))).expect("taken");
    assert_eq!(
        Value::Object(merged),
        json!({ "TITLE": "Desk", "DOCKER_PRIVILEGED": "true", "CUSTOM_USER": "worker", "LD_PRELOAD": "/opt/x.so" })
    );
    for (submitted, why) in [
        (
            json!({ "DOCKER_PRIVILEGED": "false" }),
            "Docker or Kubernetes",
        ),
        (json!({ "CUSTOM_USER": "root" }), "user, password"),
        (
            json!({ "LD_PRELOAD": "/tmp/evil.so", "BASH_ENV": "/tmp/rc" }),
            "set BASH_ENV, LD_PRELOAD in",
        ),
    ] {
        let refused = editor_settings(&stored, &object(submitted)).expect_err("refused");
        assert!(refused.0 == 403 && refused.1.contains(why), "{}", refused.1);
    }
    assert!(
        is_safe_name("Work Desk")
            && !is_safe_name("bad/name")
            && !is_safe_name(" .. ")
            && !is_safe_name("a\n")
    );
    assert_eq!(template_filename("Work Desk"), "work_desk.yml");
    assert_eq!(
        python_str(&json!([1, "a", true, null, 2.5])),
        "[1, 'a', True, None, 2.5]"
    );
}

#[test]
fn template_editors_keep_docker_and_identity_settings_to_administrators() {
    let stored = object(json!({ "TITLE": "Old", "DOCKER_DEVICES": "/dev/dri", "PUID": "1000" }));
    assert_eq!(
        Value::Object(editor_settings(&stored, &object(json!({ "TITLE": "New" }))).expect("taken")),
        json!({ "TITLE": "New", "DOCKER_DEVICES": "/dev/dri", "PUID": "1000" })
    );
    assert_eq!(
        editor_settings(
            &stored,
            &object(json!({ "PUID": 1000, "DOCKER_DEVICES": "/dev/dri" }))
        )
        .expect("taken")["PUID"],
        json!("1000")
    );
    for change in [
        json!({ "PUID": "0" }),
        json!({ "PGID": "0" }),
        json!({ "CUSTOM_USER": "abc" }),
        json!({ "PASSWORD": "x" }),
        json!({ "SUBFOLDER": "/" }),
        json!({ "SELKIES_MASTER_TOKEN": "t" }),
        json!({ "SELKIES_ALLOWED_ORIGINS": "*" }),
        // Handed over as `BASH_ENV=/config/x=y`, which names a file of the session's user.
        json!({ "BASH_ENV=/config/x": "y" }),
        json!({ "PASSWORD=x": "" }),
        json!({ "PATH\n": "/config" }),
        json!({ "BASH_FUNC_id%%": "() { /config/x; }" }),
        json!({ "SHELLOPTS": "xtrace", "PS4": "$(/config/x)" }),
    ] {
        let refused = editor_settings(&stored, &object(change.clone())).expect_err("refused");
        assert!(
            refused.0 == 403 && refused.1.contains("administrator"),
            "{change}: {}",
            refused.1
        );
    }
    let refused = editor_settings(&stored, &object(json!({ "DOCKER_PRIVILEGED": "true" })))
        .expect_err("refused");
    assert_eq!(refused.0, 403);
    let placed = object(json!({ "TITLE": "Old", "KUBERNETES_POD_TEMPLATE": "cad" }));
    assert_eq!(
        Value::Object(editor_settings(&placed, &object(json!({ "TITLE": "New" }))).expect("taken")),
        json!({ "TITLE": "New", "KUBERNETES_POD_TEMPLATE": "cad" })
    );
    for change in [
        json!({ "KUBERNETES_POD_TEMPLATE": "privileged" }),
        json!({ "KUBERNETES_ANYTHING": "x" }),
    ] {
        assert_eq!(
            editor_settings(&placed, &object(change.clone()))
                .expect_err("refused")
                .0,
            403,
            "{change}"
        );
    }
    let settings = crate::settings::Settings::read(|_| None);
    let base = crate::launch::session_base_env(&settings, "s", "u", "p", Some("m"), "Etc/UTC");
    assert!(RESERVED_ENV.iter().all(|name| base.contains_key(*name)));
}

#[test]
fn a_template_names_the_session_pod_template_outside_the_environment() {
    assert!(valid_pod_template_name("cad-workstation") && valid_pod_template_name("a.b-1"));
    for name in [
        "../secrets/x",
        "Cad",
        "-cad",
        "cad-",
        &"a".repeat(254),
        "cad/x",
        "cad?x",
    ] {
        assert!(!valid_pod_template_name(name), "{name}");
    }
}
