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
    )
    .expect("readable");
    (directory, recipes)
}

const MOTD: &str = "5f6860c8504e5ed65e3e4dc3f8d91d657372777f1e8363bd23fbeffe3b4004a2";

#[test]
fn recipes_and_bakes_are_written_without_their_defaults_as_the_python_server_writes_them() {
    let (directory, recipes) = place();
    let steps = json!([
        { "id": "tools", "kind": "packages", "note": "Command line tools", "packages": ["curl", "jq"] },
        { "id": "motd", "kind": "files", "files": ["motd.txt"], "dest": "/etc/motd" },
        { "id": "e1", "kind": "env", "env": [{ "name": "EDITOR", "value": "vi" }, { "name": "X" }], "enabled": false, "options": { "a": 1, "b": "s", "c": ["l"] } },
    ]);
    let files = json!([{ "name": "motd.txt", "hash": MOTD, "size": 39 }, { "name": "z", "hash": "0".repeat(64) }]);
    let bake = recipe(&body(json!({
        "app_id": "firefox", "mode": "guided", "enabled": false, "family": "debian", "revision": 4,
        "steps": steps, "files": files, "recipe_id": "r1", "version": 2,
    })))
    .expect("a bake");
    let kept_recipe = book(&body(json!({
        "id": "r1", "name": "Tools", "base_app_id": "firefox",
        "versions": [
            { "version": 1, "dockerfile": "FROM x\n", "mode": "dockerfile" },
            { "version": 2, "saved_at": 1_765_900_000.25, "family": "debian", "steps": steps, "files": files },
        ],
    })))
    .expect("a recipe");
    let mut kept = recipes.write();
    kept.bakes.insert("firefox".into(), Value::Object(bake));
    kept.recipes.insert("r1".into(), Value::Object(kept_recipe));
    recipes.save(&kept).expect("saved");
    // yaml.safe_dump({"recipes": [recipe.model_dump(exclude_defaults=True)],
    //   "bakes": [{"app_id": ...} | bake.model_dump(exclude_defaults=True)],
    //   "mirror": sha256(recipes.yml), "replaces": ""}, sort_keys=False)
    let python = "recipes:\n- id: r1\n  name: Tools\n  base_app_id: firefox\n  versions:\n  - mode: dockerfile\n    dockerfile: 'FROM x\n\n      '\n    version: 1\n  - family: debian\n    steps:\n    - id: tools\n      kind: packages\n      note: Command line tools\n      packages:\n      - curl\n      - jq\n    - id: motd\n      kind: files\n      files:\n      - motd.txt\n      dest: /etc/motd\n    - id: e1\n      kind: env\n      enabled: false\n      env:\n      - name: EDITOR\n        value: vi\n      - name: X\n      options:\n        a: true\n        b: s\n        c:\n        - l\n    files:\n    - name: motd.txt\n      hash: 5f6860c8504e5ed65e3e4dc3f8d91d657372777f1e8363bd23fbeffe3b4004a2\n      size: 39\n    - name: z\n      hash: '0000000000000000000000000000000000000000000000000000000000000000'\n    version: 2\n    saved_at: 1765900000.25\nbakes:\n- app_id: firefox\n  family: debian\n  steps:\n  - id: tools\n    kind: packages\n    note: Command line tools\n    packages:\n    - curl\n    - jq\n  - id: motd\n    kind: files\n    files:\n    - motd.txt\n    dest: /etc/motd\n  - id: e1\n    kind: env\n    enabled: false\n    env:\n    - name: EDITOR\n      value: vi\n    - name: X\n    options:\n      a: true\n      b: s\n      c:\n      - l\n  files:\n  - name: motd.txt\n    hash: 5f6860c8504e5ed65e3e4dc3f8d91d657372777f1e8363bd23fbeffe3b4004a2\n    size: 39\n  - name: z\n    hash: '0000000000000000000000000000000000000000000000000000000000000000'\n  enabled: false\n  recipe_id: r1\n  version: 2\nmirror: 23dec63084032d236abda184869a098b231a11498f16140f09df0ce20b5d1f53\nreplaces: ''\n";
    let written =
        std::fs::read_to_string(directory.path().join("bakery/library.yml")).expect("written");
    assert_eq!(written, python);
    // persistence.dump_yaml({"recipes": [bakery._mirrored(bake)]}): what an older node reads.
    let older = "recipes:\n- app_id: firefox\n  family: debian\n  steps:\n  - id: tools\n    kind: packages\n    note: Command line tools\n    packages:\n    - curl\n    - jq\n  - id: motd\n    kind: files\n    files:\n    - motd.txt\n    dest: /etc/motd\n  - id: e1\n    kind: env\n    enabled: false\n    env:\n    - name: EDITOR\n      value: vi\n    - name: X\n    options:\n      a: true\n      b: s\n      c:\n      - l\n  files:\n  - name: motd.txt\n    hash: 5f6860c8504e5ed65e3e4dc3f8d91d657372777f1e8363bd23fbeffe3b4004a2\n    size: 39\n  - name: z\n    hash: '0000000000000000000000000000000000000000000000000000000000000000'\n  enabled: false\n";
    let written =
        std::fs::read_to_string(directory.path().join("bakery/recipes.yml")).expect("written");
    assert_eq!(written, older);
    drop(kept);
    let again = Recipes::load(
        &directory.path().join("bakery"),
        &directory.path().join("node"),
    )
    .expect("readable");
    assert_eq!(again.get("firefox"), recipes.get("firefox"));
    assert_eq!(again.recipe("r1"), recipes.recipe("r1"));
}

fn installed(id: &str, name: &str, base: Option<&str>) -> Map<String, Value> {
    let mut record = body(json!({
        "id": id, "source": "test", "source_app_id": "firefox", "users": ["all"], "groups": ["all"],
        "app_template": "Default", "browser_policy": null, "auto_update": true, "home_directories": true,
        "is_meta_app": false, "base_app_id": null, "home_template_name": null,
        "overrides": {
            "name": name, "logo": "", "url": "", "provider": "docker",
            "provider_config": {
                "image": "lscr.io/linuxserver/firefox:latest", "port": 3000, "type": "browser", "extensions": [],
                "nvidia_support": false, "dri3_support": false, "url_support": false, "open_support": false,
            },
        },
    }));
    if let Some(base) = base {
        record.extend(body(json!({ "is_meta_app": true, "base_app_id": base, "home_template_name": format!("meta_{id}") })));
    }
    record
}

#[test]
fn recipes_kept_with_their_applications_become_recipes_of_their_own_at_version_one() {
    let (directory, recipes) = place();
    let mut catalog = crate::catalog::Catalog::default();
    for record in [
        installed("firefox", "Firefox", None),
        installed("variant", "Variant", Some("firefox")),
    ] {
        assert!(catalog.set_record(record).is_some());
    }
    let kept = recipes.save_file("motd.txt", b"hello").expect("kept");
    let old = json!({ "recipes": [
        { "app_id": "firefox", "steps": [{ "id": "s1", "kind": "run", "script": "true" }], "revision": 3 },
        { "app_id": "variant", "mode": "dockerfile", "dockerfile": "ARG BASE_IMAGE\nFROM ${BASE_IMAGE}\n", "files": [kept] },
        { "app_id": "ghost", "enabled": false, "revision": 1 },
    ] });
    persistence::write_yaml(&directory.path().join("bakery/recipes.yml"), &old).expect("written");
    recipes.reload(&catalog).expect("readable");
    let read = recipes.read();
    let bakes: Vec<(&String, Value)> = read
        .bakes
        .iter()
        .map(|(id, bake)| {
            (
                id,
                json!([bake["recipe_id"], bake["version"], bake["enabled"]]),
            )
        })
        .collect();
    assert_eq!(
        bakes,
        [
            (&"firefox".to_owned(), json!(["firefox", 1, true])),
            (&"variant".to_owned(), json!(["variant", 1, true])),
            (&"ghost".to_owned(), json!(["ghost", 1, false])),
        ]
    );
    let named: Vec<Value> = read
        .recipes
        .values()
        .map(|recipe| {
            json!([
                recipe["id"],
                recipe["name"],
                recipe["base_app_id"],
                recipe["versions"][0]["version"]
            ])
        })
        .collect();
    assert_eq!(
        named,
        [
            json!(["firefox", "Firefox", "firefox", 1]),
            json!(["variant", "Variant", "firefox", 1]),
            json!(["ghost", "ghost", "ghost", 1]),
        ]
    );
    for (id, recipe) in &read.recipes {
        let version = recipe["versions"][0].as_object().expect("a version");
        assert_eq!(
            content_of(version),
            content_of(read.bakes[id].as_object().expect("a bake"))
        );
    }
    recipes.save(&read).expect("saved");
    drop(read);
    let before = (recipes.read().recipes.clone(), recipes.read().bakes.clone());
    let keys = |name: &str| {
        persistence::read_yaml(&directory.path().join("bakery").join(name))
            .expect("read")
            .as_object()
            .map(|document| document.keys().cloned().collect::<Vec<_>>())
    };
    assert_eq!(
        keys(LIBRARY_NAME),
        Some(
            ["recipes", "bakes", "mirror", "replaces"]
                .map(str::to_owned)
                .to_vec()
        )
    );
    assert_eq!(keys(RECIPES_NAME), Some(vec!["recipes".to_owned()]));
    recipes
        .reload(&crate::catalog::Catalog::default())
        .expect("readable");
    assert_eq!(
        (recipes.read().recipes.clone(), recipes.read().bakes.clone()),
        before
    );
}

#[test]
fn each_save_that_changes_a_recipe_is_a_version_and_the_last_ones_are_kept() {
    let mut kept = book(&body(json!({ "id": "r", "name": "Tools", "base_app_id": "firefox", "versions": [{ "version": 1 }] })))
        .expect("a recipe");
    let draft = |text: &str| content(&body(json!({ "dockerfile": text }))).expect("content");
    for number in 2..6 {
        assert!(add_version(&mut kept, &draft(&format!("# {number}")), 3));
    }
    assert!(!add_version(&mut kept, &draft("# 5"), 3));
    let numbers = |kept: &Map<String, Value>| -> Vec<Value> {
        kept["versions"]
            .as_array()
            .expect("versions")
            .iter()
            .map(|version| json!([version["version"], version["dockerfile"]]))
            .collect()
    };
    assert_eq!(
        numbers(&kept),
        [json!([3, "# 3"]), json!([4, "# 4"]), json!([5, "# 5"])]
    );
    assert!(
        kept["versions"][2]["saved_at"]
            .as_f64()
            .is_some_and(|saved| saved > 0.0)
    );
    // Going back to a version saves it again as the newest.
    let first = kept["versions"][0].as_object().cloned().expect("a version");
    assert!(add_version(&mut kept, &first, 3));
    assert_eq!(
        numbers(&kept),
        [json!([4, "# 4"]), json!([5, "# 5"]), json!([6, "# 3"])]
    );
    assert!(
        book(&body(
            json!({ "id": "r", "name": "Tools", "base_app_id": "firefox", "versions": [] })
        ))
        .is_err()
    );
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
        .bakes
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

#[test]
fn a_meta_app_runs_the_bake_of_the_application_it_was_made_from() {
    let (_directory, recipes) = place();
    let packages = |app_id: &str, name: &str| {
        Value::Object(
            recipe(&body(
                json!({ "app_id": app_id, "steps": [{ "kind": "packages", "packages": [name] }] }),
            ))
            .expect("a recipe"),
        )
    };
    let base = body(json!({ "id": "firefox", "provider_config": { "image": "a:1" } }));
    let meta = body(
        json!({ "id": "variant", "base_app_id": "firefox", "home_template_name": "meta_variant", "provider_config": { "image": "a:1" } }),
    );
    recipes
        .write()
        .bakes
        .insert("firefox".into(), packages("firefox", "vim"));
    let taken = |recipes: &Recipes| {
        recipes
            .recipe_for(&meta, Some(&base))
            .map(|recipe| recipe["app_id"].clone())
    };
    assert_eq!(taken(&recipes), Some(json!("firefox")));
    recipes
        .write()
        .bakes
        .insert("variant".into(), packages("variant", "git"));
    assert_eq!(taken(&recipes), Some(json!("variant")));
}

#[test]
fn deleting_a_baked_application_leaves_its_recipe() {
    let (directory, recipes) = place();
    {
        let mut kept = recipes.write();
        kept.recipes.insert(
            "r".into(),
            json!({ "id": "r", "name": "Tools", "base_app_id": "firefox", "versions": [{ "version": 1 }] }),
        );
        kept.bakes.insert(
            "variant".into(),
            json!({ "app_id": "variant", "recipe_id": "r", "version": 1 }),
        );
    }
    recipes.forget("variant").expect("forgotten");
    let again = Recipes::load(
        &directory.path().join("bakery"),
        &directory.path().join("node"),
    )
    .expect("readable");
    assert!(again.read().bakes.is_empty());
    assert_eq!(again.read().recipes.keys().collect::<Vec<_>>(), ["r"]);
}

#[test]
fn what_an_older_node_writes_is_taken_into_the_library_and_never_overwrites_it() {
    let (directory, recipes) = place();
    let version = |number: i64, text: &str, at: f64| json!({ "version": number, "dockerfile": text, "saved_at": at });
    let mut kept = recipes.write();
    kept.recipes.insert(
        "tools".into(),
        Value::Object(
            book(&body(
                json!({ "id": "tools", "name": "Tools", "base_app_id": "firefox",
                "versions": [version(1, "# 1", 1.0), version(2, "# 2", 2.0)] }),
            ))
            .expect("a recipe"),
        ),
    );
    for (app_id, number, text, enabled) in
        [("firefox", 1, "# 1", true), ("variant", 2, "# 2", false)]
    {
        let bake = recipe(&body(
            json!({ "app_id": app_id, "dockerfile": text, "enabled": enabled,
            "recipe_id": "tools", "version": number }),
        ))
        .expect("a bake");
        kept.bakes.insert(app_id.into(), Value::Object(bake));
    }
    recipes.save(&kept).expect("saved");
    drop(kept);
    let bakery = directory.path().join("bakery");
    assert_eq!(
        std::fs::read_to_string(bakery.join(RECIPES_NAME)).expect("written"),
        "recipes:\n- app_id: firefox\n  dockerfile: '# 1'\n- app_id: variant\n  dockerfile: '# 2'\n  enabled: false\n"
    );
    let library = std::fs::read_to_string(bakery.join(LIBRARY_NAME)).expect("written");
    // An older node edits firefox's recipe, deletes variant's, and bakes ghost: it writes
    // recipes.yml alone, as its save does.
    persistence::write_yaml(
        &bakery.join(RECIPES_NAME),
        &json!({ "recipes": [
            { "app_id": "firefox", "dockerfile": "# 1, edited", "revision": 1 },
            { "app_id": "ghost", "dockerfile": "# ghost", "revision": 1 },
        ] }),
    )
    .expect("written");
    recipes
        .reload(&crate::catalog::Catalog::default())
        .expect("readable");
    assert_eq!(
        std::fs::read_to_string(bakery.join(LIBRARY_NAME)).expect("kept"),
        library
    );
    let read = recipes.read();
    let versions: Vec<Value> = read.recipes["tools"]["versions"]
        .as_array()
        .expect("versions")
        .iter()
        .map(|version| {
            json!([
                version["version"],
                version["dockerfile"],
                version["saved_at"]
            ])
        })
        .collect();
    assert_eq!(
        versions,
        [
            json!([1, "# 1", 1.0]),
            json!([2, "# 2", 2.0]),
            json!([3, "# 1, edited", 0.0])
        ]
    );
    let baked: Vec<Value> = read
        .bakes
        .iter()
        .map(|(id, bake)| {
            json!([
                id,
                bake["recipe_id"],
                bake["version"],
                bake["dockerfile"],
                bake["enabled"]
            ])
        })
        .collect();
    assert_eq!(
        baked,
        [
            json!(["firefox", "tools", 3, "# 1, edited", true]),
            json!(["ghost", "ghost", 1, "# ghost", true])
        ]
    );
    assert_eq!(
        read.recipes["ghost"]["versions"][0]["dockerfile"],
        "# ghost"
    );
    // Once a newer node saves, the two files agree and reading them again changes nothing.
    recipes.save(&read).expect("saved");
    let before = (read.recipes.clone(), read.bakes.clone());
    drop(read);
    recipes
        .reload(&crate::catalog::Catalog::default())
        .expect("readable");
    assert_eq!(
        (recipes.read().recipes.clone(), recipes.read().bakes.clone()),
        before
    );
}

#[test]
fn a_read_between_the_two_writes_of_a_save_takes_no_change_from_the_copy_it_replaces() {
    let (directory, recipes) = place();
    let mut kept = recipes.write();
    kept.recipes.insert(
        "tools".into(),
        Value::Object(
            book(&body(
                json!({ "id": "tools", "name": "Tools", "base_app_id": "firefox",
                "versions": [{ "version": 1, "dockerfile": "# 1" }] }),
            ))
            .expect("a recipe"),
        ),
    );
    let bake = |number: i64, text: &str| {
        Value::Object(
            recipe(&body(json!({ "app_id": "firefox", "dockerfile": text, "recipe_id": "tools", "version": number })))
                .expect("a bake"),
        )
    };
    kept.bakes.insert("firefox".into(), bake(1, "# 1"));
    recipes.save(&kept).expect("saved");
    let legacy = directory.path().join("bakery").join(RECIPES_NAME);
    let before = std::fs::read(&legacy).expect("written");
    let draft = |text: &str| content(&body(json!({ "dockerfile": text }))).expect("content");
    let tools = kept.recipes["tools"].as_object_mut().expect("a recipe");
    assert!(add_version(tools, &draft("# 2"), 10));
    kept.bakes.insert("firefox".into(), bake(2, "# 2"));
    recipes.save(&kept).expect("saved");
    let expected = (kept.recipes.clone(), kept.bakes.clone());
    drop(kept);
    // Another node reads after library.yml was written and before recipes.yml was.
    std::fs::write(&legacy, &before).expect("written");
    recipes
        .reload(&crate::catalog::Catalog::default())
        .expect("readable");
    assert_eq!(
        (recipes.read().recipes.clone(), recipes.read().bakes.clone()),
        expected
    );
    // The next save writes the copy again; one that changes no baked application leaves it alone.
    let mut kept = recipes.write();
    recipes.save(&kept).expect("saved");
    assert_ne!(std::fs::read(&legacy).expect("written"), before);
    let file = std::fs::File::options()
        .write(true)
        .open(&legacy)
        .expect("opened");
    file.set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(1))
        .expect("set");
    let tools = kept.recipes["tools"].as_object_mut().expect("a recipe");
    assert!(add_version(tools, &draft("# 3"), 10));
    recipes.save(&kept).expect("saved");
    assert_eq!(
        std::fs::metadata(&legacy)
            .expect("there")
            .modified()
            .expect("a time"),
        std::time::UNIX_EPOCH + std::time::Duration::from_secs(1)
    );
}
