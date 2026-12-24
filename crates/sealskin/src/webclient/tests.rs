// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The web client taken out of an image: the Python server's `test_webclient.py`'s unpacking and
//! dashboard cases, on archives as the engine's copy API and a pod write them.

use std::io::Write as _;
use std::os::unix::fs::PermissionsExt as _;

use serde_json::json;

use super::*;

/// A tar of `files` (name, mode, content), its names written as given.
fn archive(files: &[(&str, u32, &str)], gzip: bool) -> Vec<u8> {
    let mut builder = tar::Builder::new(Vec::new());
    for (name, mode, content) in files {
        let mut header = tar::Header::new_ustar();
        header.as_old_mut().name[..name.len()].copy_from_slice(name.as_bytes());
        header.set_size(content.len() as u64);
        header.set_mode(*mode);
        header.set_mtime(1_700_000_000);
        header.set_entry_type(tar::EntryType::Regular);
        header.set_cksum();
        builder
            .append(&header, content.as_bytes())
            .expect("appended");
    }
    let data = builder.into_inner().expect("an archive");
    if !gzip {
        return data;
    }
    let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    encoder.write_all(&data).expect("compressed");
    encoder.finish().expect("compressed")
}

fn names(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .expect("a directory")
        .map(|entry| {
            entry
                .expect("an entry")
                .file_name()
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    names.sort();
    names
}

#[test]
fn bzip2_xz_and_lzma_exports_are_read_as_tarfile_reads_them() {
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/webclient");
    let files: Value =
        serde_json::from_slice(&std::fs::read(fixtures.join("files.json")).expect("the files"))
            .expect("JSON");
    for kind in ["bz2", "xz", "lzma"] {
        let bundle = tempfile::tempdir().expect("a directory");
        let data = std::fs::read(fixtures.join(format!("client.tar.{kind}"))).expect("an archive");
        unpack(&data, bundle.path(), "selkies").expect("unpacked");
        for (name, text) in files.as_object().expect("a map") {
            let read = std::fs::read_to_string(bundle.path().join(name)).expect("a file");
            assert_eq!(read, text.as_str().expect("text"), "{kind} {name}");
        }
    }
}

#[test]
fn the_client_is_unpacked_and_served_by_dashboard() {
    let bundle = tempfile::tempdir().expect("a directory");
    let data = archive(
        &[
            ("./selkies-dashboard/index.html", 0o644, "<html>"),
            ("./selkies-dashboard-wish/index.html", 0o644, "<wish>"),
        ],
        true,
    );
    unpack(&data, bundle.path(), "selkies").expect("unpacked");
    let read = |path: PathBuf| std::fs::read_to_string(path.join("index.html")).expect("a page");
    assert_eq!(read(bundle.path().join("selkies-dashboard")), "<html>");
    let env = |value: Value| value.as_object().cloned().expect("an object");
    let picked =
        |given: Value| dashboard_dir(bundle.path(), Some(&env(given))).expect("a dashboard");
    assert!(
        picked(json!({ "DASHBOARD": "selkies-dashboard-wish" }))
            .ends_with("selkies-dashboard-wish")
    );
    assert!(picked(json!({})).ends_with("selkies-dashboard"));
    assert!(picked(json!({ "DASHBOARD": "missing" })).ends_with("selkies-dashboard"));
    assert_eq!(
        bundle_dir("/n", "sha256:abc123"),
        PathBuf::from("/n/web/abc123")
    );
}

#[test]
fn a_copy_of_the_directory_itself_is_taken_as_its_contents() {
    let bundle = tempfile::tempdir().expect("a directory");
    let data = archive(
        &[
            ("selkies/selkies-dashboard/index.html", 0o644, "<html>"),
            ("selkies/www/icon.png", 0o644, "x"),
        ],
        false,
    );
    unpack(&data, bundle.path(), "selkies").expect("unpacked");
    assert_eq!(names(bundle.path()), ["selkies-dashboard", "www"]);
    assert_eq!(
        dashboard_dir(bundle.path(), None),
        Some(bundle.path().join("selkies-dashboard"))
    );
    let single = tempfile::tempdir().expect("a directory");
    let data = archive(
        &[
            ("selkies/web/index.html", 0o644, "<html>"),
            ("selkies/aaa/index.html", 0o644, "<other>"),
        ],
        false,
    );
    unpack(&data, single.path(), "selkies").expect("unpacked");
    assert_eq!(
        dashboard_dir(single.path(), None),
        Some(single.path().join("web"))
    );
    let none = tempfile::tempdir().expect("a directory");
    unpack(
        &archive(&[("./readme.txt", 0o644, "no client")], false),
        none.path(),
        "selkies",
    )
    .expect("unpacked");
    assert_eq!(dashboard_dir(none.path(), None), None);
}

#[test]
fn an_export_that_escapes_the_bundle_is_refused_whole() {
    let around = tempfile::tempdir().expect("a directory");
    let place = tempfile::tempdir_in(around.path()).expect("a directory");
    let bundle = place.path().join("bundle");
    std::fs::create_dir(&bundle).expect("a directory");
    let data = archive(
        &[
            ("./selkies-dashboard/index.html", 0o644, "<html>"),
            ("../outside.html", 0o644, "x"),
        ],
        true,
    );
    let refused = unpack(&data, &bundle, "selkies").expect_err("refused");
    assert!(refused.contains("outside the bundle"), "{refused}");
    assert!(names(&bundle).is_empty(), "nothing is written");
    assert!(!place.path().join("outside.html").exists());
    let mut builder = tar::Builder::new(Vec::new());
    let mut header = tar::Header::new_ustar();
    header.set_entry_type(tar::EntryType::Symlink);
    header.set_size(0);
    builder
        .append_link(&mut header, "selkies/web/up", "../../../etc")
        .expect("appended");
    let data = builder.into_inner().expect("an archive");
    let refused = unpack(&data, &bundle, "selkies").expect_err("refused");
    assert!(refused.contains("links outside the bundle"), "{refused}");
    // Links that pass a lexical check one by one and lead out together.
    let mut builder = tar::Builder::new(Vec::new());
    for (name, link) in [("d/l", ".."), ("d/l/m", "../..")] {
        let mut header = tar::Header::new_ustar();
        header.set_entry_type(tar::EntryType::Symlink);
        header.set_size(0);
        builder
            .append_link(&mut header, name, link)
            .expect("appended");
    }
    let mut header = tar::Header::new_ustar();
    header.set_size(1);
    header.set_mode(0o644);
    header.set_entry_type(tar::EntryType::Regular);
    builder
        .append_data(&mut header, "d/l/m/x", &b"x"[..])
        .expect("appended");
    let data = builder.into_inner().expect("an archive");
    let refused = unpack(&data, &bundle, "selkies").expect_err("refused");
    assert_eq!(refused, "The export places 'd/l/m' outside the bundle.");
    // A link whose target climbs out through a name that does not exist yet.
    let fresh = place.path().join("fresh");
    std::fs::create_dir(&fresh).expect("a directory");
    let mut builder = tar::Builder::new(Vec::new());
    for (name, link) in [("d/l", ".."), ("d/l/leak", "n/../../x")] {
        let mut header = tar::Header::new_ustar();
        header.set_entry_type(tar::EntryType::Symlink);
        header.set_size(0);
        builder
            .append_link(&mut header, name, link)
            .expect("appended");
    }
    let data = builder.into_inner().expect("an archive");
    let refused = unpack(&data, &fresh, "selkies").expect_err("refused");
    assert_eq!(refused, "The export places 'd/l/leak' outside the bundle.");
    assert!(!place.path().join("x").exists() && !around.path().join("x").exists());
}

#[test]
fn a_link_that_another_turns_outward_stays_inside_the_bundle() {
    for (links, escaped) in [
        // `a` leads inside until `b` exists.
        (
            &[("web/p/q/a", "b/../root_key"), ("web/p/q/b", "../..")][..],
            "p/q/a",
        ),
        // `c` leads inside as written, outside once normalized.
        (
            &[("web/l", "."), ("web/x", "p/q/r"), ("web/l/c", "x/../..")],
            "c/root_key",
        ),
    ] {
        let place = tempfile::tempdir().expect("a directory");
        let bundle = place.path().join("bundle");
        std::fs::create_dir_all(bundle.join("p/q/r")).expect("a directory");
        std::fs::write(place.path().join("root_key"), "secret").expect("written");
        let mut builder = tar::Builder::new(Vec::new());
        for (name, link) in links {
            let mut header = tar::Header::new_ustar();
            header.set_entry_type(tar::EntryType::Symlink);
            header.set_size(0);
            header.set_path(name).expect("a name");
            header.set_link_name_literal(link).expect("a link");
            header.set_cksum();
            builder.append(&header, std::io::empty()).expect("appended");
        }
        let data = builder.into_inner().expect("an archive");
        let unpacked = unpack(&data, &bundle, "web");
        let read = std::fs::read_to_string(bundle.join(escaped));
        assert!(read.is_err(), "{unpacked:?}: {read:?}");
    }
}

#[test]
fn files_are_unpacked_as_the_data_filter_unpacks_them() {
    let bundle = tempfile::tempdir().expect("a directory");
    let data = archive(
        &[
            ("selkies/web/index.html", 0o4777, "<html>"),
            ("selkies/web/plain.js", 0o466, "x"),
            ("selkies/web/own.css", 0o640, "y"),
        ],
        false,
    );
    let mut builder = tar::Builder::new(data[..data.len() - 1024].to_vec());
    let mut header = tar::Header::new_ustar();
    header.set_entry_type(tar::EntryType::Symlink);
    header.set_size(0);
    builder
        .append_link(&mut header, "selkies/web/latest.html", "index.html")
        .expect("appended");
    let mut fifo = tar::Header::new_ustar();
    fifo.set_entry_type(tar::EntryType::Fifo);
    fifo.set_size(0);
    builder
        .append_data(&mut fifo, "selkies/web/pipe", std::io::empty())
        .expect("appended");
    let data = builder.into_inner().expect("an archive");
    unpack(&data, bundle.path(), "selkies").expect("unpacked");
    let web = bundle.path().join("web");
    let mode = |name: &str| {
        std::fs::metadata(web.join(name))
            .expect("a file")
            .permissions()
            .mode()
            & 0o7777
    };
    assert_eq!(mode("index.html"), 0o755);
    assert_eq!(mode("plain.js"), 0o644);
    assert_eq!(mode("own.css"), 0o640);
    assert_eq!(
        std::fs::read_link(web.join("latest.html")).expect("a link"),
        PathBuf::from("index.html")
    );
    assert!(!web.join("pipe").exists(), "a pipe is passed over");
    let modified = std::fs::metadata(web.join("own.css"))
        .and_then(|meta| meta.modified())
        .expect("a time");
    assert_eq!(
        modified,
        std::time::UNIX_EPOCH + Duration::from_secs(1_700_000_000)
    );
}

#[test]
fn prune_keeps_the_digests_in_use() {
    let dir = tempfile::tempdir().expect("a directory");
    for name in ["aaa", "bbb", ".export-tmp"] {
        std::fs::create_dir_all(dir.path().join(name)).expect("a bundle");
    }
    prune(dir.path(), &["sha256:aaa".to_owned()].into());
    assert_eq!(names(dir.path()), [".export-tmp", "aaa"]);
}

/// A server with `app-1` installed on `image`, whose record holds `entry`.
async fn installed(dir: &Path, entry: Value) -> std::sync::Arc<App> {
    let app = crate::api::tests::start_with(dir, &[("default_provider", "docker")]);
    let Value::Object(record) = json!({
        "id": "app-1", "source": "Nowhere", "source_app_id": "x", "app_template": "Default", "users": [],
        "groups": [], "auto_update": false, "home_directories": true, "is_meta_app": false,
        "overrides": { "name": "App", "logo": "", "url": "", "provider": "docker", "provider_config": {
            "image": "img:latest", "port": 3000, "nvidia_support": false, "dri3_support": true,
            "type": "app", "url_support": false, "open_support": false, "extensions": [],
        } },
    }) else {
        unreachable!("an object literal")
    };
    assert!(app.catalog.write().await.set_record(record).is_some());
    let Value::Object(entry) = entry else {
        unreachable!("an object literal")
    };
    let mut images = app.running.images.lock().expect("not poisoned");
    images.insert("img:latest".into(), entry);
    images.insert(
        "removed:latest".into(),
        json!({ "id": "sha256:stale" })
            .as_object()
            .cloned()
            .unwrap_or_default(),
    );
    drop(images);
    app
}

#[tokio::test]
async fn the_digests_in_use_are_the_images_and_the_running_sessions_bundles() {
    let dir = tempfile::tempdir().expect("a directory");
    let app = installed(
        dir.path(),
        json!({ "id": "sha256:old", "pinned": "sha256:pinned-new" }),
    )
    .await;
    let root = bundles_root(&app.settings.node_state_path);
    app.sessions.write().expect("not poisoned").insert(
        "live".into(),
        json!({ "web_root": root.join("def/selkies-dashboard").to_string_lossy() }),
    );
    let mut used: Vec<String> = digests_in_use(&app).into_iter().collect();
    used.sort();
    // A newly pinned digest takes precedence over a stale id.
    assert_eq!(used, ["def", "sha256:pinned-new", "sha256:stale"]);
}

#[tokio::test]
async fn prune_unused_drops_removed_images_and_spares_bundles_while_unsure() {
    let dir = tempfile::tempdir().expect("a directory");
    let app = installed(dir.path(), json!({ "id": "sha256:kept" })).await;
    let root = bundles_root(&app.settings.node_state_path);
    for name in ["kept", "stale", "orphan"] {
        std::fs::create_dir_all(root.join(name)).expect("a bundle");
    }
    // An in-flight pull skips pruning.
    app.running
        .pulling
        .lock()
        .expect("not poisoned")
        .insert("img:latest".into());
    prune_unused(&app).await;
    assert_eq!(names(&root), ["kept", "orphan", "stale"]);
    app.running.pulling.lock().expect("not poisoned").clear();
    // The removed application's record goes, and with it its bundle.
    prune_unused(&app).await;
    assert_eq!(names(&root), ["kept"]);
    assert!(
        !app.running
            .images
            .lock()
            .expect("not poisoned")
            .contains_key("removed:latest")
    );
    // A record that lacks its id is asked of the engine first: one that does not answer skips
    // pruning, and one that knows no such image leaves no bundle in use. Which of the two this host
    // gives depends on whether it runs an engine, so the expectation is taken from the engine.
    app.running.images.lock().expect("not poisoned").insert(
        "img:latest".into(),
        json!({ "id": null })
            .as_object()
            .cloned()
            .unwrap_or_default(),
    );
    std::fs::create_dir_all(root.join("orphan")).expect("a bundle");
    let expected: &[&str] = match crate::provider::local_image_info("img:latest", "").await {
        Err(_) => &["kept", "orphan"],
        Ok(None) => &[],
        Ok(Some(_)) => return,
    };
    prune_unused(&app).await;
    assert_eq!(names(&root), expected);
}

use crate::docker::stand_in::{self, Engine};

/// The client the stand-in exports: two dashboards, as an image of Selkies holds them.
fn dashboards() -> Vec<u8> {
    archive(
        &[
            ("./selkies-dashboard/index.html", 0o644, "<html>"),
            ("./selkies-dashboard-wish/index.html", 0o644, "<wish>"),
        ],
        true,
    )
}

/// A server whose engine is a stand-in holding `images` (reference, id), exporting `client`.
async fn engine_of(
    dir: &Path,
    images: &[(&str, &str)],
    client: Vec<u8>,
) -> (Arc<App>, stand_in::Running) {
    let app = crate::api::tests::start_with(dir, &[("default_provider", "docker")]);
    let engine = Engine {
        images: images
            .iter()
            .map(|(name, id)| ((*name).to_owned(), (*id).to_owned()))
            .collect(),
        pulled: Some("sha256:pulled".into()),
        archives: [(app.settings.web_client_path.clone(), client)].into(),
        ..Engine::default()
    };
    (app, stand_in::start(engine).await)
}

/// Read an image's record anew, as the start and a refresh of it do.
async fn refresh(app: &App, image: &str) {
    let info = crate::backend::local_image_info(app, image)
        .await
        .expect("an answer");
    app.running.record_image(image, info.as_ref());
}

fn record_of(app: &App, image: &str) -> Value {
    Value::Object(app.running.images.lock().expect("not poisoned")[image].clone())
}

#[tokio::test]
async fn the_client_is_exported_once_per_image_and_served_by_dashboard() {
    let dir = tempfile::tempdir().expect("a directory");
    let (app, engine) =
        engine_of(dir.path(), &[("img:latest", "sha256:abc123")], dashboards()).await;
    let bundle = ensure(&app, "img:latest").await.expect("a bundle");
    assert_eq!(
        bundle,
        Path::new(&app.settings.node_state_path).join("web/abc123")
    );
    assert_eq!(
        std::fs::read_to_string(bundle.join("selkies-dashboard/index.html")).expect("read"),
        "<html>"
    );
    assert_eq!(ensure(&app, "img:latest").await.expect("a bundle"), bundle);
    assert_eq!(engine.held().exports, 1);
    let wish = json!({ "DASHBOARD": "selkies-dashboard-wish" });
    let wish = wish.as_object().expect("an object");
    let root = root_for_session(&app, "img:latest", wish, true).await;
    assert_eq!(
        root,
        Ok(Some(
            bundle
                .join("selkies-dashboard-wish")
                .to_string_lossy()
                .into_owned()
        ))
    );
}

#[tokio::test]
async fn an_image_without_a_digest_is_pulled_first() {
    let dir = tempfile::tempdir().expect("a directory");
    let (app, engine) = engine_of(dir.path(), &[], dashboards()).await;
    ensure(&app, "img:latest").await.expect("a bundle");
    assert_eq!(engine.held().pulls, 1);
    assert!(bundle_dir(&app.settings.node_state_path, "sha256:pulled").is_dir());
}

#[tokio::test]
async fn a_session_that_needs_the_client_fails_without_it() {
    let dir = tempfile::tempdir().expect("a directory");
    let readme = archive(&[("./readme.txt", 0o644, "no client here")], true);
    let (app, _engine) = engine_of(dir.path(), &[("img:latest", "sha256:abc123")], readme).await;
    let refused = root_for_session(&app, "img:latest", &Map::new(), true)
        .await
        .expect_err("refused");
    assert!(refused.contains("no web client"), "{refused}");
    // A key-file session, or one on its own origin, falls back to the container's page.
    assert_eq!(
        root_for_session(&app, "img:latest", &Map::new(), false).await,
        Ok(None)
    );
}

#[tokio::test]
async fn an_update_keeps_the_client_of_an_installed_image() {
    let dir = tempfile::tempdir().expect("a directory");
    let (app, _engine) =
        engine_of(dir.path(), &[("img:latest", "sha256:abc123")], dashboards()).await;
    let bundle = ensure(&app, "img:latest").await.expect("a bundle");
    refresh(&app, "img:latest").await;
    prune(
        &bundles_root(&app.settings.node_state_path),
        &digests_in_use(&app),
    );
    assert!(bundle.is_dir());
}

#[tokio::test]
async fn cached_image_metadata_keeps_the_exported_client_across_prunes() {
    let dir = tempfile::tempdir().expect("a directory");
    let (app, engine) =
        engine_of(dir.path(), &[("img:latest", "sha256:abc123")], dashboards()).await;
    let root = bundles_root(&app.settings.node_state_path);
    let pruned = || prune(&root, &digests_in_use(&app));
    // A record of an older server's, with `sha` and no `id`, is read anew.
    app.running.images.lock().expect("not poisoned").insert(
        "img:latest".into(),
        json!({ "sha": "stale", "digests": [] })
            .as_object()
            .cloned()
            .unwrap_or_default(),
    );
    refresh(&app, "img:latest").await;
    let record = record_of(&app, "img:latest");
    assert_eq!(
        (&record["id"], &record["sha"]),
        (&json!("sha256:abc123"), &json!("abc123"))
    );
    let bundle = ensure(&app, "img:latest").await.expect("a bundle");
    pruned();
    assert!(bundle.is_dir());
    ensure(&app, "img:latest").await.expect("a bundle");
    assert_eq!(engine.held().exports, 1);
    // Scheduled pulls keep the bundle and export nothing again while the digest stays.
    for _ in 0..2 {
        crate::api::apps::pull_and_cache(&app, "img:latest").await;
        pruned();
    }
    assert!(bundle.is_dir());
    assert_eq!(engine.held().exports, 1);
    // A pull that brings a new digest exports its client; the old one stays while a session uses
    // it.
    app.sessions.write().expect("not poisoned").insert(
        "live".into(),
        json!({ "web_root": bundle.join("selkies-dashboard").to_string_lossy() }),
    );
    engine
        .held()
        .images
        .insert("img:latest".into(), "sha256:def456".into());
    crate::api::apps::pull_and_cache(&app, "img:latest").await;
    let new_bundle = bundle_dir(&app.settings.node_state_path, "sha256:def456");
    pruned();
    assert!(bundle.is_dir() && new_bundle.is_dir());
    assert_eq!(engine.held().exports, 2);
    app.sessions.write().expect("not poisoned").clear();
    pruned();
    assert!(!bundle.exists() && new_bundle.is_dir());
    refresh(&app, "missing:latest").await;
    let record = record_of(&app, "missing:latest");
    assert_eq!(
        (&record["id"], &record["sha"]),
        (&Value::Null, &Value::Null)
    );
}

#[tokio::test]
async fn ensure_and_prune_track_installed_apps_and_drop_removed_ones() {
    let dir = tempfile::tempdir().expect("a directory");
    let app = installed(
        dir.path(),
        json!({ "id": null, "sha": null, "digests": [] }),
    )
    .await;
    let engine = Engine {
        pulled: Some("sha256:pulled".into()),
        archives: [(app.settings.web_client_path.clone(), dashboards())].into(),
        ..Engine::default()
    };
    let engine = stand_in::start(engine).await;
    let node = app.settings.node_state_path.clone();
    std::fs::create_dir_all(bundle_dir(&node, "sha256:stale")).expect("a bundle");
    // The first launch pulls a missing image and records its id, so a prune spares the bundle.
    let bundle = ensure(&app, "img:latest").await.expect("a bundle");
    assert_eq!(engine.held().pulls, 1);
    assert_eq!(record_of(&app, "img:latest")["id"], "sha256:pulled");
    // A tag no application runs, a baked one, is exported but not recorded.
    let baked = "sealskin-bakery/app-1:key";
    engine
        .held()
        .images
        .insert(baked.into(), "sha256:pulled".into());
    assert_eq!(ensure(&app, baked).await.expect("a bundle"), bundle);
    assert!(
        !app.running
            .images
            .lock()
            .expect("not poisoned")
            .contains_key(baked)
    );
    prune_unused(&app).await;
    assert!(bundle.is_dir());
    assert!(!bundle_dir(&node, "sha256:stale").exists());
    assert!(
        !app.running
            .images
            .lock()
            .expect("not poisoned")
            .contains_key("removed:latest")
    );
    let set = |record: Value| {
        app.running.images.lock().expect("not poisoned").insert(
            "img:latest".into(),
            record.as_object().cloned().unwrap_or_default(),
        );
    };
    // A record that lacks its id, as after a reload, is read again before the prune.
    set(json!({ "id": null, "sha": null, "digests": [] }));
    prune_unused(&app).await;
    assert_eq!(record_of(&app, "img:latest")["id"], "sha256:pulled");
    assert!(bundle.is_dir());
    // On Kubernetes, a newly pinned digest takes precedence over a stale id.
    set(json!({ "id": "sha256:old", "pinned": "sha256:pinned-new" }));
    let used = digests_in_use(&app);
    assert!(used.contains("sha256:pinned-new") && !used.contains("sha256:old"));
    // An engine that does not answer skips the prune and keeps every bundle.
    set(json!({ "id": null, "sha": null, "digests": [] }));
    engine.held().away = true;
    prune_unused(&app).await;
    assert!(bundle.is_dir());
    engine.held().away = false;
    // A pull running before, or starting while the images are asked after, skips the prune.
    let orphan = bundle_dir(&node, "sha256:orphan");
    std::fs::create_dir_all(&orphan).expect("a bundle");
    let pulling = || {
        app.running
            .pulling
            .lock()
            .expect("not poisoned")
            .insert("img:latest".into())
    };
    pulling();
    prune_unused(&app).await;
    assert!(orphan.is_dir());
    app.running.pulling.lock().expect("not poisoned").clear();
    let starting = Arc::clone(&app);
    engine.held().on_inspect = Some(Box::new(move || {
        starting
            .running
            .pulling
            .lock()
            .expect("not poisoned")
            .insert("img:latest".into());
    }));
    prune_unused(&app).await;
    assert!(orphan.is_dir());
    app.running.pulling.lock().expect("not poisoned").clear();
}

#[test]
fn a_hard_link_stays_inside_the_bundle() {
    use tar::EntryType::{Link, Symlink};
    for (directory, entries, escaped) in [
        // Checked beneath `web/web`, linked beneath the bundle.
        (
            "p/q/r",
            &[
                (Symlink, "web/web", "p/q/r"),
                (Link, "web/x/y/h", "web/../../root_key"),
            ][..],
            "x/y/h",
        ),
        // `p/b` leads inside, and outside once it is linked to the top.
        (
            "p",
            &[
                (Symlink, "web/p/b", "../root_key"),
                (Link, "web/h", "web/p/b"),
            ],
            "h",
        ),
    ] {
        let place = tempfile::tempdir().expect("a directory");
        let bundle = place.path().join("bundle");
        std::fs::create_dir_all(bundle.join(directory)).expect("a directory");
        std::fs::write(place.path().join("root_key"), "secret").expect("written");
        let mut builder = tar::Builder::new(Vec::new());
        for (kind, name, link) in entries {
            let mut header = tar::Header::new_ustar();
            header.set_entry_type(*kind);
            header.set_size(0);
            header.set_path(name).expect("a name");
            header.set_link_name_literal(link).expect("a link");
            header.set_cksum();
            builder.append(&header, std::io::empty()).expect("appended");
        }
        let data = builder.into_inner().expect("an archive");
        assert!(unpack(&data, &bundle, "web").is_err(), "{escaped}");
        assert!(std::fs::read_to_string(bundle.join(escaped)).is_err());
    }
}
