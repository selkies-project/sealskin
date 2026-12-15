// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use super::*;

fn body(value: Value) -> Map<String, Value> {
    value.as_object().cloned().expect("an object")
}

fn place() -> (tempfile::TempDir, Recipes) {
    let directory = tempfile::tempdir().expect("a directory");
    let recipes = Recipes::load(
        &directory.path().join("bakery"),
        &directory.path().join("node"),
    );
    (directory, recipes)
}

const MOTD: &str = "5f6860c8504e5ed65e3e4dc3f8d91d657372777f1e8363bd23fbeffe3b4004a2";

#[test]
fn a_recipe_is_written_without_its_defaults_as_the_python_server_writes_it() {
    let (directory, recipes) = place();
    let taken = recipe(&body(json!({
        "app_id": "firefox", "mode": "guided", "enabled": false, "family": "debian", "revision": 4,
        "steps": [
            { "id": "tools", "kind": "packages", "note": "Command line tools", "packages": ["curl", "jq"] },
            { "id": "motd", "kind": "files", "files": ["motd.txt"], "dest": "/etc/motd" },
            { "id": "e1", "kind": "env", "env": [{ "name": "EDITOR", "value": "vi" }, { "name": "X" }], "enabled": false, "options": { "a": 1, "b": "s", "c": ["l"] } },
        ],
        "files": [{ "name": "motd.txt", "hash": MOTD, "size": 39 }, { "name": "z", "hash": "0".repeat(64) }],
    })))
    .expect("a recipe");
    let mut kept = recipes.write();
    kept.insert("firefox".into(), Value::Object(taken));
    recipes.save(&kept).expect("saved");
    // yaml.safe_dump({"recipes": [recipe.model_dump(exclude_defaults=True) | {"app_id": ...}]}, sort_keys=False)
    let python = "recipes:\n- app_id: firefox\n  family: debian\n  steps:\n  - id: tools\n    kind: packages\n    note: Command line tools\n    packages:\n    - curl\n    - jq\n  - id: motd\n    kind: files\n    files:\n    - motd.txt\n    dest: /etc/motd\n  - id: e1\n    kind: env\n    enabled: false\n    env:\n    - name: EDITOR\n      value: vi\n    - name: X\n    options:\n      a: true\n      b: s\n      c:\n      - l\n  files:\n  - name: motd.txt\n    hash: 5f6860c8504e5ed65e3e4dc3f8d91d657372777f1e8363bd23fbeffe3b4004a2\n    size: 39\n  - name: z\n    hash: '0000000000000000000000000000000000000000000000000000000000000000'\n  enabled: false\n  revision: 4\n";
    let written =
        std::fs::read_to_string(directory.path().join("bakery/recipes.yml")).expect("written");
    assert_eq!(written, python);
    drop(kept);
    let again = Recipes::load(
        &directory.path().join("bakery"),
        &directory.path().join("node"),
    );
    assert_eq!(again.get("firefox"), recipes.get("firefox"));
}

#[test]
fn a_step_without_an_id_is_given_one_and_a_step_of_no_kind_is_refused() {
    let taken = recipe(&body(
        json!({ "app_id": "a", "steps": [{ "kind": "run", "script": "true" }] }),
    ))
    .expect("a recipe");
    let id = taken["steps"][0]["id"].as_str().expect("an id");
    assert!(id.len() == 8 && id.bytes().all(|byte| byte.is_ascii_hexdigit()));
    assert_eq!(taken["mode"], "guided");
    assert_eq!(taken["steps"][0]["action"], "save");
    assert!(
        recipe(&body(
            json!({ "app_id": "a", "steps": [{ "kind": "teleport" }] })
        ))
        .is_err()
    );
    assert!(recipe(&body(json!({ "app_id": "a", "mode": "magic" }))).is_err());
    assert!(recipe(&body(json!({ "app_id": "a", "steps": "none" }))).is_err());
}

#[test]
fn what_a_recipe_names_is_checked_before_it_is_kept() {
    let (_directory, recipes) = place();
    let kept = recipes
        .save_file(
            "docs/motd.txt",
            include_bytes!("../../../../tests/parity/fixtures/bakery/motd.txt"),
        )
        .expect("kept");
    assert_eq!(
        kept,
        json!({ "name": "motd.txt", "hash": MOTD, "size": 39 })
    );
    let check = |value: Value, installed: bool| {
        recipes
            .validate(&recipe(&body(value)).expect("a recipe"), installed)
            .map_err(|RecipeError(why)| why)
    };
    assert_eq!(
        check(
            json!({ "app_id": "a", "files": [{ "name": "motd.txt", "hash": MOTD }] }),
            true
        ),
        Ok(())
    );
    assert_eq!(
        check(json!({ "app_id": "a" }), false),
        Err("The recipe's application is not installed.".into())
    );
    assert_eq!(
        check(json!({ "app_id": "a", "family": "bsd" }), true),
        Err("'bsd' is not a distribution family: alpine, arch, debian, fedora.".into())
    );
    assert_eq!(
        check(
            json!({ "app_id": "a", "files": [{ "name": "missing.txt", "hash": "0".repeat(64) }] }),
            true
        ),
        Err("The file 'missing.txt' is not on the server; upload it again.".into())
    );
    assert_eq!(
        check(
            json!({ "app_id": "a", "files": [{ "name": "motd.txt", "hash": "../recipes.yml" }] }),
            true
        ),
        Err("A recipe file is named by its SHA-256.".into())
    );
    assert_eq!(
        check(
            json!({ "app_id": "a", "files": [{ "name": "motd.txt", "hash": MOTD }, { "name": "motd.txt", "hash": MOTD }] }),
            true
        ),
        Err("'motd.txt' is not a file name, or is there twice.".into())
    );
    for name in ["docs/..", "..", ".", &"x".repeat(129), "a\u{1}b"] {
        assert_eq!(
            recipes.save_file(name, b"x"),
            Err(RecipeError(
                "A file's name is at most 128 characters, with no slash.".into()
            )),
            "{name:?}"
        );
    }
}

#[test]
fn an_image_this_node_never_built_is_pending_and_a_build_cut_short_is_what_came_before() {
    let (directory, recipes) = place();
    assert_eq!(recipes.status_of("firefox")["state"], "pending");
    assert_eq!(recipes.last_log("firefox"), Vec::<String>::new());
    let state = directory.path().join("node/bakery");
    std::fs::create_dir_all(&state).expect("a folder");
    std::fs::write(
        state.join("firefox.yml"),
        "state: building\nimage: sealskin.local/bake/firefox:1\n",
    )
    .expect("written");
    std::fs::write(state.join("firefox.log"), "Step 1\nDone\n").expect("written");
    let status = recipes.status_of("firefox");
    assert_eq!(
        (status["state"].clone(), status["built_at"].clone()),
        (json!("ready"), json!(0.0))
    );
    assert_eq!(recipes.last_log("firefox"), ["Step 1", "Done"]);
}

#[test]
fn a_meta_app_runs_the_bake_of_the_application_it_was_made_from_while_their_images_agree() {
    let (_directory, recipes) = place();
    let taken = recipe(&body(
        json!({ "app_id": "firefox", "steps": [{ "kind": "packages", "packages": ["vim"] }] }),
    ))
    .expect("a recipe");
    recipes
        .write()
        .insert("firefox".into(), Value::Object(taken));
    let base = body(json!({ "id": "firefox", "provider_config": { "image": "a:1" } }));
    let same = body(
        json!({ "id": "variant", "base_app_id": "firefox", "provider_config": { "image": "a:1" } }),
    );
    let other = body(
        json!({ "id": "other", "base_app_id": "firefox", "provider_config": { "image": "b:1" } }),
    );
    assert!(recipes.recipe_for(&base, None).is_some());
    assert_eq!(
        recipes
            .recipe_for(&same, Some(&base))
            .map(|r| r["app_id"].clone()),
        Some(json!("firefox"))
    );
    assert!(recipes.recipe_for(&other, Some(&base)).is_none());
}
