// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Reference and overrides: the cases of the Python server's `test_config_store.py` that resolve,
//! record, migrate, and read stores.

use super::*;

fn object(value: Value) -> Map<String, Value> {
    value.as_object().cloned().expect("an object")
}

fn store_app() -> Value {
    json!({
        "id": "firefox",
        "name": "Firefox",
        "logo": "https://example.invalid/firefox.png",
        "url": "https://example.invalid/firefox",
        "provider": "docker",
        "provider_config": {
            "image": "lscr.io/linuxserver/firefox:latest",
            "port": 3000,
            "nvidia_support": true,
            "dri3_support": true,
            "type": "browser",
            "url_support": true,
            "open_support": false,
            "extensions": [["html", "htm"], "pdf"],
            "autostart": false,
        },
    })
}

/// A catalog with one store whose cache holds the Firefox entry, as `store_with_firefox` makes it.
fn with_firefox(directory: &Path) -> Catalog {
    let mut settings = Settings::read(|_| None);
    let root = directory.to_string_lossy();
    settings.app_stores_path = format!("{root}/app_stores.yml");
    settings.installed_apps_path = format!("{root}/installed_apps.yml");
    settings.app_store_cache_path = format!("{root}/cache");
    settings.autostart_cache_path = format!("{root}/autostart");
    settings.app_resource_path = "https://example.invalid/apps.yml".into();
    let mut catalog = Catalog::load(&settings);
    catalog.stores = vec![store("Test Store", "https://example.invalid/apps.yml")];
    let cache = catalog.cache_file("Test Store").expect("a cache file");
    std::fs::write(cache, yaml::dump(&json!({ "apps": [store_app()] }), true)).expect("written");
    catalog.load_entries();
    catalog
}

fn record_of(value: Value) -> Map<String, Value> {
    record(object(value)).expect("a record")
}

#[test]
fn deep_merge_and_diff_roundtrip() {
    let base = object(json!({ "a": 1, "nested": { "x": 1, "y": [1, 2] }, "list": [1] }));
    let overrides = object(json!({ "nested": { "y": [3] }, "list": [2], "new": "v" }));
    let merged = deep_merge(&base, &overrides);
    assert_eq!(
        Value::Object(merged.clone()),
        json!({ "a": 1, "nested": { "x": 1, "y": [3] }, "list": [2], "new": "v" })
    );
    assert_eq!(diff_overrides(&merged, &base), overrides);
    assert!(diff_overrides(&base, &base).is_empty());
    assert!(python_eq(
        &json!({ "a": [1, true] }),
        &json!({ "a": [1.0, 1] })
    ));
}

#[test]
fn resolve_app_merges_store_entry_with_overrides() {
    let directory = tempfile::tempdir().expect("a directory");
    let catalog = with_firefox(directory.path());
    let app = catalog
        .resolve(&record_of(json!({
            "id": "app-1", "source": "Test Store", "source_app_id": "firefox", "app_template": "Default", "users": ["all"],
            "overrides": { "name": "My Firefox", "provider_config": { "env": [{ "name": "FOO", "value": "bar" }] } },
        })))
        .expect("resolved");
    assert_eq!(app["name"], json!("My Firefox"));
    assert_eq!(
        app["provider_config"]["image"],
        json!("lscr.io/linuxserver/firefox:latest")
    );
    assert_eq!(
        app["provider_config"]["extensions"],
        json!(["html", "htm", "pdf"])
    );
    assert_eq!(app["provider_config"]["env"][0]["name"], json!("FOO"));
    assert_eq!(app["users"], json!(["all"]));
    assert!(
        app["logo"]
            .as_str()
            .is_some_and(|logo| logo.starts_with(logos::ROUTE))
    );
}

#[test]
fn resolve_app_without_store_entry_is_skipped() {
    let directory = tempfile::tempdir().expect("a directory");
    let catalog = with_firefox(directory.path());
    let missing = record_of(
        json!({ "id": "x", "source": "Missing", "source_app_id": "nope", "overrides": { "name": "n" } }),
    );
    assert!(catalog.resolve(&missing).is_none());
}

#[test]
fn record_from_app_keeps_only_changes() {
    let directory = tempfile::tempdir().expect("a directory");
    let catalog = with_firefox(directory.path());
    let mut entry = catalog.entries["Test Store"]["firefox"].clone();
    entry["provider_config"]["port"] = json!(3001);
    let mut body = object(json!({
        "id": "app-2", "source": "Test Store", "source_app_id": "firefox", "app_template": "Default",
        "home_directories": true, "users": ["alice"], "groups": [],
    }));
    for key in STORE_ENTRY_FIELDS {
        body.insert(key.into(), entry[key].clone());
    }
    let app = installed(body).expect("an app");
    let kept = catalog.record_from_app(&app).expect("a record");
    assert_eq!(
        kept["overrides"],
        json!({ "provider_config": { "port": 3001 } })
    );
    assert_eq!(kept["users"], json!(["alice"]));
}

#[test]
fn legacy_snapshot_is_migrated_and_file_rewritten() {
    let directory = tempfile::tempdir().expect("a directory");
    let mut catalog = with_firefox(directory.path());
    let mut legacy = object(store_app());
    legacy["provider_config"]["extensions"] = json!(["html", "htm", "pdf"]);
    legacy["provider_config"]["env"] = json!([{ "name": "A", "value": "1" }]);
    legacy.extend(object(json!({
        "id": "legacy-1", "source": "Test Store", "source_app_id": "firefox", "home_directories": true,
        "users": ["all"], "groups": [], "auto_update": true, "app_template": "Default", "is_meta_app": false,
        "name": "Renamed Firefox",
    })));
    legacy.insert(
        "logo".into(),
        json!(logos::local("https://example.invalid/firefox.png", false)),
    );
    persistence::write_yaml(&catalog.paths.installed, &json!([legacy])).expect("written");
    catalog.load_installed();
    let kept = catalog.record("legacy-1").expect("migrated");
    assert_eq!(
        kept["overrides"],
        json!({ "name": "Renamed Firefox", "provider_config": { "env": [{ "name": "A", "value": "1" }] } })
    );
    assert_eq!(
        catalog.app("legacy-1").expect("resolved")["name"],
        json!("Renamed Firefox")
    );
    let on_disk = persistence::read_yaml(&catalog.paths.installed).expect("read");
    assert_eq!(on_disk[0]["overrides"], kept["overrides"]);
    assert!(!yaml::dump(&on_disk, true).contains("image"));
}

#[test]
fn store_update_applies_after_reload() {
    let directory = tempfile::tempdir().expect("a directory");
    let mut catalog = with_firefox(directory.path());
    catalog.set_record(record_of(
        json!({ "id": "app-3", "source": "Test Store", "source_app_id": "firefox" }),
    ));
    let image = |catalog: &Catalog| {
        catalog.app("app-3").expect("resolved")["provider_config"]["image"]
            .as_str()
            .expect("an image")
            .to_owned()
    };
    assert!(image(&catalog).ends_with(":latest"));
    let mut updated = store_app();
    updated["provider_config"]["image"] = json!("lscr.io/linuxserver/firefox:2.0");
    let cache = catalog.cache_file("Test Store").expect("a cache file");
    std::fs::write(cache, yaml::dump(&json!({ "apps": [updated] }), true)).expect("written");
    catalog.load_entries();
    catalog.resolve_all();
    assert!(image(&catalog).ends_with(":2.0"));
}

#[tokio::test]
async fn the_autostart_refresh_fetches_a_few_at_a_time_over_one_client() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    let socket = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("a port");
    let port = socket.local_addr().expect("an address").port();
    let counter = || std::sync::Arc::new(AtomicUsize::new(0));
    let (running, most, opened) = (counter(), counter(), counter());
    let (counting, peak, accepted) = (running.clone(), most.clone(), opened.clone());
    // Answers every script after a moment, and leaves one unanswered.
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = socket.accept().await {
            accepted.fetch_add(1, Ordering::SeqCst);
            let (counting, peak) = (counting.clone(), peak.clone());
            tokio::spawn(async move {
                let mut request = vec![0u8; 4096];
                while let Ok(read @ 1..) = stream.read(&mut request).await {
                    let text = String::from_utf8_lossy(&request[..read]).into_owned();
                    let path = text
                        .split_whitespace()
                        .nth(1)
                        .unwrap_or_default()
                        .to_owned();
                    let now = counting.fetch_add(1, Ordering::SeqCst) + 1;
                    peak.fetch_max(now, Ordering::SeqCst);
                    tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                    counting.fetch_sub(1, Ordering::SeqCst);
                    if path.ends_with("/app7-wayland") {
                        return;
                    }
                    let body = "#!/bin/sh\n";
                    let head = format!("HTTP/1.1 200 OK\r\ncontent-length: {}\r\n\r\n", body.len());
                    let _ = stream.write_all(head.as_bytes()).await;
                    let _ = stream.write_all(body.as_bytes()).await;
                }
            });
        }
    });
    let directory = tempfile::tempdir().expect("a directory");
    let mut catalog = with_firefox(directory.path());
    catalog.stores.push(store(
        "Big Store",
        &format!("http://127.0.0.1:{port}/apps.yml"),
    ));
    let apps: Vec<Value> = (0..30)
        .map(|n| json!({ "id": format!("app{n}"), "name": format!("App {n}"), "provider_config": { "image": "x", "autostart": true } }))
        .collect();
    let cache = catalog.cache_file("Big Store").expect("a cache file");
    std::fs::write(cache, yaml::dump(&json!({ "apps": apps }), true)).expect("written");
    catalog.load_entries();
    let scripts = catalog.autostart_directory().join("Big Store");
    refresh_autostart_caches(&tokio::sync::RwLock::new(catalog)).await;
    let most = most.load(Ordering::SeqCst);
    assert!(1 < most && most <= AUTOSTART_FETCHES, "{most}");
    // One more for the one left unanswered, and one may open while another comes free.
    let opened = opened.load(Ordering::SeqCst);
    assert!(
        opened <= 2 * AUTOSTART_FETCHES,
        "{opened} connections for 60 scripts"
    );
    assert_eq!(
        std::fs::read_to_string(scripts.join("app0-wayland")).expect("a script"),
        "#!/bin/sh\n"
    );
    assert!(scripts.join("app7").exists() && !scripts.join("app7-wayland").exists());
}

#[tokio::test]
async fn a_refresh_leaves_a_store_that_was_removed_or_moved_meanwhile() {
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    // A refresh fetches the pictures of every address handed out, another test's as well.
    let _turn = logos::tests::TURNS.lock().await;
    let directory = tempfile::tempdir().expect("a directory");
    let mut catalog = with_firefox(directory.path());
    let socket = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("a port");
    let port = socket.local_addr().expect("an address").port();
    let url = format!("http://127.0.0.1:{port}/apps.yml");
    let names = ["Kept", "Moved", "Gone"];
    catalog.stores = names.iter().map(|name| store(name, &url)).collect();
    let files = names.map(|name| catalog.cache_file(name).expect("a cache file"));
    for file in &files {
        std::fs::write(file, "apps: []").expect("written");
    }
    let catalog = std::sync::Arc::new(tokio::sync::RwLock::new(catalog));
    let asking = catalog.clone();
    let refresh = tokio::spawn(async move { refresh_store_caches(&asking).await });
    let mut asked = Vec::new();
    for _ in names {
        asked.push(socket.accept().await.expect("a request").0);
    }
    {
        let mut held = catalog.write().await;
        held.set_store_url("Moved", "https://example.invalid/new.yml");
        held.remove_store("Gone").expect("removed");
    }
    for mut stream in asked {
        let mut request = [0u8; 4096];
        let _ = stream.read(&mut request).await.expect("a request");
        stream
            .write_all(
                b"HTTP/1.1 200 OK\r\ncontent-length: 14\r\nconnection: close\r\n\r\napps: [] # new",
            )
            .await
            .expect("answered");
    }
    refresh.await.expect("refreshed");
    let kept = files.map(|file| std::fs::read_to_string(file).ok());
    assert_eq!(
        kept.each_ref().map(Option::as_deref),
        [Some("apps: [] # new"), Some("apps: []"), None]
    );
}

#[tokio::test]
async fn a_refresh_prefetches_the_stores_pictures_and_prunes_the_rest() {
    let _turn = logos::tests::TURNS.lock().await;
    let (port, seen) = crate::fetch::tests::listener(vec![(
        "/firefox.png",
        200,
        "image/png",
        b"\x89PNG\r\n\x1a\n picture".to_vec(),
    )])
    .await;
    let picture = format!("http://127.0.0.1:{port}/firefox.png");
    let mut entry = store_app();
    entry["logo"] = json!(picture);
    let document = yaml::dump(&json!({ "apps": [entry] }), true).into_bytes();
    let (store_port, _) =
        crate::fetch::tests::listener(vec![("/apps.yml", 200, "text/yaml", document)]).await;
    let directory = tempfile::tempdir().expect("a directory");
    let mut catalog = with_firefox(directory.path());
    catalog.stores = vec![store(
        "Test Store",
        &format!("http://127.0.0.1:{store_port}/apps.yml"),
    )];
    // A test's listener is on the loopback address: the trusted path stands in for the public one.
    let _ = logos::local(&picture, true);
    let logos = directory.path().join("cache/logos");
    std::fs::create_dir_all(&logos).expect("a directory");
    let stale = logos.join(format!("{}.png", "0".repeat(32)));
    std::fs::write(&stale, b"").expect("written");
    refresh_store_caches(&tokio::sync::RwLock::new(catalog)).await;
    let asked: Vec<String> = seen
        .lock()
        .expect("the notes")
        .iter()
        .map(|(path, _)| path.clone())
        .collect();
    assert_eq!(asked, ["/firefox.png"]);
    assert!(
        std::fs::read_dir(&logos)
            .expect("the logos")
            .filter_map(Result::ok)
            .any(|file| file
                .file_name()
                .to_string_lossy()
                .starts_with(&logos::name_of(&picture)))
    );
    assert!(!stale.exists());
}

#[test]
fn apps_sessions_and_links_hand_out_the_served_address() {
    let directory = tempfile::tempdir().expect("a directory");
    let catalog = with_firefox(directory.path());
    let address = "https://example.invalid/firefox.png";
    let served = logos::local(address, false);
    assert_eq!(
        catalog.entries["Test Store"]["firefox"]["logo"],
        json!(served)
    );
    let record = record_of(json!({
        "id": "app-1", "source": "Test Store", "source_app_id": "firefox", "app_template": "Default",
        "users": ["all"], "overrides": { "logo": address },
    }));
    assert_eq!(
        catalog.resolve(&record).expect("resolved")["logo"],
        json!(served)
    );
    let updated = catalog
        .apply_partial_update(&record, &object(json!({ "logo": address })))
        .expect("updated");
    assert_eq!(updated["overrides"], json!({}));
}

#[test]
fn invalid_record_does_not_wipe_list() {
    let directory = tempfile::tempdir().expect("a directory");
    let mut catalog = with_firefox(directory.path());
    let records = json!([
        { "id": "ok", "source": "Test Store", "source_app_id": "firefox" },
        { "id": "bad", "source": null },
        "garbage",
    ]);
    persistence::write_yaml(&catalog.paths.installed, &records).expect("written");
    catalog.load_installed();
    assert_eq!(
        catalog
            .apps()
            .map(|app| app["id"].clone())
            .collect::<Vec<_>>(),
        [json!("ok")]
    );
}

#[test]
fn apply_partial_update_records_what_differs_from_the_store() {
    let directory = tempfile::tempdir().expect("a directory");
    let catalog = with_firefox(directory.path());
    let held =
        record_of(json!({ "id": "app-4", "source": "Test Store", "source_app_id": "firefox" }));
    let updated = catalog
        .apply_partial_update(&held, &object(json!({ "users": ["bob"], "name": "Bob's Firefox", "provider_config": { "port": 4000 } })))
        .expect("updated");
    assert_eq!(updated["users"], json!(["bob"]));
    assert_eq!(
        updated["overrides"],
        json!({ "name": "Bob's Firefox", "provider_config": { "port": 4000 } })
    );
    let reverted = catalog
        .apply_partial_update(
            &updated,
            &object(json!({ "provider_config": { "port": 3000 } })),
        )
        .expect("updated");
    assert_eq!(reverted["overrides"], json!({ "name": "Bob's Firefox" }));
}

#[test]
fn store_app_ids_that_are_not_names_never_enter_the_catalog() {
    let apps = extract_apps(&json!({
        "apps": [{ "id": "../../keys/admin" }, { "id": "/etc/passwd" }, { "id": ".." }, { "id": 7 }, { "id": "firefox" }]
    }))
    .expect("a catalog");
    assert_eq!(
        apps.iter().map(|app| app["id"].clone()).collect::<Vec<_>>(),
        [json!("firefox")]
    );
    assert_eq!(
        extract_apps(&json!({ "kind": "x" })),
        Err("App store YAML has an invalid format.".to_owned())
    );
}

#[test]
fn a_store_sets_only_the_docker_overrides_that_stay_in_the_container() {
    let directory = tempfile::tempdir().expect("a directory");
    let catalog = with_firefox(directory.path());
    let mut entry = store_app();
    entry["provider_config"]["docker_overrides"] = json!({
        "privileged": true, "volumes": ["/:/host"], "cap_add": ["SYS_ADMIN"], "pid_mode": "host",
        "security_opt": ["seccomp=unconfined", "apparmor=unconfined", "systempaths=unconfined"], "shm_size": "2g",
    });
    entry["provider_config"]["env"] = json!([
        { "name": "TITLE", "value": "x" }, { "name": "LD_PRELOAD", "value": "/x.so" },
        // The container takes `name=value`, so this one would set `BASH_ENV`.
        { "name": "BASH_ENV=/config/x", "value": "" },
    ]);
    let apps = catalog
        .process(&yaml::dump(&json!({ "apps": [entry] }), true), "Test Store")
        .expect("a catalog");
    assert_eq!(
        apps[0]["provider_config"]["docker_overrides"],
        json!({ "security_opt": ["seccomp=unconfined", "apparmor=unconfined"], "shm_size": "2g" })
    );
    assert_eq!(
        apps[0]["provider_config"]["env"],
        json!([{ "name": "TITLE", "value": "x" }])
    );
    let held = record_of(json!({
        "id": "app-4", "source": "Test Store", "source_app_id": "firefox", "app_template": "Default", "users": ["all"],
        "overrides": { "provider_config": { "docker_overrides": { "privileged": true } } },
    }));
    assert_eq!(
        catalog.resolve(&held).expect("resolved")["provider_config"]["docker_overrides"],
        json!({ "privileged": true })
    );
}

#[test]
fn a_uuid_is_of_version_four() {
    let id = random_uuid();
    assert_eq!(id.len(), 36);
    assert_eq!(&id[14..15], "4");
    assert!(matches!(&id[19..20], "8" | "9" | "a" | "b"));
}

#[test]
fn a_write_another_node_got_in_ahead_of_is_told_and_a_file_failure_logged() {
    let conflict = std::io::Error::other(crate::store::CONFLICT);
    assert_eq!(
        told(&conflict, "Failed"),
        Err(crate::store::CONFLICT.to_owned())
    );
    let away = std::io::Error::other("The object store did not answer: refused.");
    assert!(told(&away, "Failed").is_err());
    let disk = std::io::Error::from(std::io::ErrorKind::PermissionDenied);
    assert_eq!(told(&disk, "Failed"), Ok(()));
}

#[test]
fn an_entry_that_does_not_validate_is_kept_when_the_file_is_written_again() {
    let directory = tempfile::tempdir().expect("a directory");
    let mut catalog = with_firefox(directory.path());
    let path = directory.path().join("installed_apps.yml");
    let edited =
        "- id: a\n  source: Test Store\n  source_app_id: firefox\n- id: b\n  source: Test Store\n";
    std::fs::write(&path, edited).expect("written");
    catalog.load_installed();
    assert_eq!(catalog.records.keys().collect::<Vec<_>>(), ["a"]);
    catalog.save_installed().expect("written");
    assert_eq!(
        std::fs::read_to_string(directory.path().join(".installed_apps.yml.unread")).expect("kept"),
        edited
    );
}

#[test]
fn stores_that_cannot_be_read_leave_those_read_before() {
    let directory = tempfile::tempdir().expect("a directory");
    let mut catalog = with_firefox(directory.path());
    std::fs::write(
        directory.path().join("app_stores.yml"),
        "  - name: x\n- name: y\n",
    )
    .expect("written");
    catalog.reload_stores("https://example.invalid/apps.yml");
    assert!(catalog.store("Test Store").is_some());
}
