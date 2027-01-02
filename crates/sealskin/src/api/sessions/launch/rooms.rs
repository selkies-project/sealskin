// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A room starting another application of its session: the Python server's `test_launch.py`'s room
//! cases, on the Kubernetes stand-in.

use std::sync::{Arc, OnceLock};

use super::*;
use crate::kubernetes::tests::fake::Fake;
use crate::kubernetes::tests::{Call, Stand, server_with};

/// A server on the stand-in whose storage claim is mounted at its `storage_path`, `alice` with
/// `settings`, and `app-1`.
async fn server(
    dir: &Path,
    fake: &Fake,
    settings: &Value,
    around: Option<Arc<OnceLock<Shared>>>,
) -> (Stand, Shared) {
    let handler = fake.handler();
    let handler: crate::kubernetes::tests::Handler = match around.clone() {
        None => handler,
        Some(app) => Arc::new(move |call: &Call| {
            if call.method == "POST"
                && call.target.ends_with("/pods")
                && let Some(app) = app.get()
            {
                // The owner stops the room while the app starts.
                app.sessions
                    .write()
                    .expect("not poisoned")
                    .shift_remove("s");
            }
            handler(call)
        }),
    };
    let stand = Stand::start(handler).await;
    let app = server_with(dir, stand.kube(dir), &[("session_isolation", "true")]);
    if let Some(around) = around {
        let _ = around.set(app.clone());
    }
    let storage = format!("{}/", app.settings.storage_path);
    fake.with(|state| {
        let pod = state.pods.get_mut("sealskin-0").expect("its pod");
        pod["spec"]["containers"][0]["volumeMounts"][1]["mountPath"] = json!(storage);
    });
    crate::kubernetes::sessions::inspect_self_as(
        &app,
        app.kube.get().expect("a client"),
        "sealskin-0",
    )
    .await
    .expect("its pod");
    app.users
        .write()
        .expect("not poisoned")
        .create_user("alice", None, settings.as_object().expect("a map"))
        .expect("alice");
    install(&app, "app-1", json!({})).await;
    (stand, app)
}

async fn install(app: &Shared, id: &str, more: Value) {
    let mut overrides = json!({ "name": id, "logo": "", "url": "", "provider": "docker", "provider_config": {
        "image": "x", "port": 3000, "nvidia_support": false, "dri3_support": true, "type": "app",
        "url_support": false, "open_support": false, "extensions": [],
    } });
    let mut record = json!({
        "id": id, "source": "Nowhere", "source_app_id": id, "app_template": "Default", "users": [],
        "groups": [], "auto_update": true, "home_directories": true, "is_meta_app": false,
    });
    for (key, value) in more.as_object().into_iter().flatten() {
        match key.as_str() {
            "docker_overrides" => overrides["provider_config"][key] = value.clone(),
            "home_directories" | "is_meta_app" | "home_template_name" | "app_template"
            | "users" => {
                record[key] = value.clone();
            }
            _ => overrides[key] = value.clone(),
        }
    }
    record["overrides"] = overrides;
    let Value::Object(record) = record else {
        unreachable!("an object literal")
    };
    assert!(app.catalog.write().await.set_record(record).is_some());
}

/// A room of `alice` running `app-1` in `home`.
fn seed(app: &Shared, home: &Path, shared: Option<&Path>) {
    app.sessions.write().expect("not poisoned").insert(
        "s".into(),
        json!({
            "username": "alice", "provider_app_id": "app-1", "instance_id": "c1", "access_token": "t",
            "host_mount_path": home.to_string_lossy(), "shared_files_path": shared.map(Path::to_string_lossy),
            "container_registry": { "app-1": { "instance_id": "c1" } },
        }),
    );
}

fn live(app: &Shared, field: &str) -> Value {
    app.sessions.read().expect("not poisoned")["s"][field].clone()
}

#[tokio::test]
async fn a_room_swap_caps_resources_and_keeps_the_network_rule() {
    let (fake, dir) = (Fake::default(), tempfile::tempdir().expect("a directory"));
    let settings = json!({ "session_cpus": 2, "session_memory_mb": 512 });
    let (_stand, app) = server(dir.path(), &fake, &settings, None).await;
    install(
        &app,
        "app-2",
        json!({ "docker_overrides": { "nano_cpus": 4_000_000_000_i64 } }),
    )
    .await;
    seed(
        &app,
        &new_ephemeral_dir(&app, "").expect("a directory"),
        None,
    );
    let info = ensure_container_for_session(&app, "s", "app-2", None)
        .await
        .expect("started");
    assert_eq!(info["app_id"], "app-2");
    assert_eq!(
        live(&app, "container_registry")["app-2"]["instance_id"],
        info["instance_id"]
    );
    let limits =
        fake.with(|state| state.posted[0]["spec"]["containers"][0]["resources"]["limits"].clone());
    assert_eq!(limits["cpu"], "2000m");
    assert_eq!(limits["memory"], "536870912");
    // A second ask reuses the running container.
    assert_eq!(
        ensure_container_for_session(&app, "s", "app-2", None)
            .await
            .expect("kept"),
        info
    );
    assert_eq!(fake.with(|state| state.posted.len()), 1);

    install(
        &app,
        "app-3",
        json!({ "docker_overrides": { "network_mode": "host" } }),
    )
    .await;
    app.sessions.write().expect("not poisoned")["s"]["vpn"] =
        json!({ "key": "k", "profile": "p", "endpoint": "e" });
    let refused = ensure_container_for_session(&app, "s", "app-3", None)
        .await
        .expect_err("refused");
    assert_eq!(refused.status, StatusCode::BAD_REQUEST);
    assert!(
        refused
            .detail
            .as_str()
            .is_some_and(|detail| detail.contains("network mode"))
    );
    for (session, target, status) in [("nope", "app-2", 404), ("s", "gone", 404)] {
        let refused = ensure_container_for_session(&app, session, target, None)
            .await
            .expect_err("refused");
        assert_eq!(refused.status.as_u16(), status);
    }
}

#[tokio::test]
async fn a_room_swap_keeps_a_home_only_where_a_first_launch_would() {
    for (meta, home_directories, allowed, kept) in [
        (false, true, true, true),
        (false, false, true, false),
        (false, true, false, false),
        (true, false, true, true),
        (true, false, false, false),
    ] {
        let (fake, dir) = (Fake::default(), tempfile::tempdir().expect("a directory"));
        let settings = json!({ "persistent_storage": allowed });
        let (_stand, app) = server(dir.path(), &fake, &settings, None).await;
        let template = Path::new(&app.settings.home_templates_path).join("tmpl");
        std::fs::create_dir_all(&template).expect("a template");
        std::fs::write(template.join("seeded"), "x").expect("a seeded file");
        let mut more = json!({ "home_directories": home_directories, "is_meta_app": meta });
        if meta {
            more["home_template_name"] = json!("tmpl");
        }
        install(&app, "app-2", more).await;
        let first = dir.path().join("home");
        std::fs::create_dir_all(&first).expect("a home");
        seed(&app, &first, None);
        ensure_container_for_session(&app, "s", "app-2", None)
            .await
            .expect("started");
        let home = PathBuf::from(live(&app, "host_mount_path").as_str().expect("a home"));
        let ephemeral = ephemeral_base(&app);
        let case = (meta, home_directories, allowed);
        assert_eq!(!home.starts_with(&ephemeral), kept, "{case:?}");
        assert_eq!(home.join("seeded").exists(), meta, "{case:?}");
        assert!(first.is_dir());
    }
}

#[tokio::test]
async fn a_restarted_application_is_told_who_has_the_stream_by_then() {
    let (fake, dir) = (Fake::default(), tempfile::tempdir().expect("a directory"));
    let (_stand, app) = server(dir.path(), &fake, &json!({}), None).await;
    let home = new_ephemeral_dir(&app, "").expect("a directory");
    seed(&app, &home, None);
    crate::api::cluster::restart_app(&app, "s", "app-1", None)
        .await
        .expect("restarted");
    assert_ne!(
        live(&app, "container_registry")["app-1"]["instance_id"],
        "c1"
    );
    let pushes = app.rooms.pushes("s");
    assert!(pushes.asked.load(std::sync::atomic::Ordering::SeqCst) > 0);
}

#[tokio::test]
async fn every_cleanroom_home_of_a_room_lives_until_the_session_ends() {
    let (fake, dir) = (Fake::default(), tempfile::tempdir().expect("a directory"));
    let settings = json!({ "persistent_storage": true });
    let (_stand, app) = server(dir.path(), &fake, &settings, None).await;
    let first = new_ephemeral_dir(&app, "").expect("a directory");
    seed(&app, &first, None);
    let mut homes = vec![first];
    for app_id in ["app-2", "app-3"] {
        install(&app, app_id, json!({})).await;
        ensure_container_for_session(&app, "s", app_id, None)
            .await
            .expect("started");
        homes.push(PathBuf::from(
            live(&app, "host_mount_path").as_str().expect("a home"),
        ));
    }
    assert_eq!(
        homes.iter().collect::<std::collections::HashSet<_>>().len(),
        3
    );
    assert_eq!(
        live(&app, "cleanroom_homes").as_array().map(Vec::len),
        Some(3)
    );
    crate::api::cluster::stop_container_in_session(&app, "s", "app-2")
        .await
        .expect("stopped");
    assert!(live(&app, "container_registry").get("app-2").is_none());
    assert!(homes.iter().all(|home| home.is_dir()));
    super::super::stop_session(&app, "s").await;
    for _ in 0..100 {
        if homes.iter().all(|home| !home.exists()) {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert!(homes.iter().all(|home| !home.exists()));
}

#[tokio::test]
async fn a_room_app_that_starts_after_its_session_stopped_goes_and_brings_nothing_back() {
    let (fake, dir) = (Fake::default(), tempfile::tempdir().expect("a directory"));
    let around = Arc::new(OnceLock::new());
    let (_stand, app) = server(dir.path(), &fake, &json!({}), Some(around)).await;
    install(&app, "app-2", json!({})).await;
    seed(
        &app,
        &new_ephemeral_dir(&app, "").expect("a directory"),
        None,
    );
    let ended = ensure_container_for_session(&app, "s", "app-2", None)
        .await
        .expect_err("ended");
    assert_eq!(ended.status, StatusCode::CONFLICT);
    assert_eq!(ended.detail, json!("The session ended."));
    let started = fake.with(|state| state.posted[0]["metadata"]["name"].clone());
    assert_eq!(
        fake.with(|state| state.deleted.clone()),
        [started.as_str().expect("a name")]
    );
    assert!(!app.sessions.read().expect("not poisoned").contains_key("s"));
}

#[tokio::test]
async fn a_room_is_held_to_the_limits_of_the_app_it_shows() {
    use crate::quota::overdue;
    let (fake, dir) = (Fake::default(), tempfile::tempdir().expect("a directory"));
    let (_stand, app) = server(dir.path(), &fake, &json!({}), None).await;
    let template = json!({ "name": "Short", "settings": {}, "session_hours": 1 });
    app.templates
        .write()
        .expect("not poisoned")
        .save(template.as_object().expect("a map"))
        .expect("saved");
    install(&app, "short", json!({ "app_template": "Short" })).await;
    seed(
        &app,
        &new_ephemeral_dir(&app, "").expect("a directory"),
        None,
    );
    {
        let mut sessions = app.sessions.write().expect("not poisoned");
        sessions["s"]["created_at"] = json!(crate::running::now() - 1.5 * 3600.0);
    }
    super::super::presence::seen_at("s", crate::running::now());
    let alone = super::super::presence::alone_seconds;
    assert!(overdue(&app, alone).is_empty());
    // What a room's swap does: start the other app's container and show it.
    let entry = ensure_container_for_session(&app, "s", "short", None)
        .await
        .expect("started");
    assert_eq!(entry["template_limits"], json!({ "session_hours": 1.0 }));
    app.sessions.write().expect("not poisoned")["s"]["provider_app_id"] = json!("short");
    assert_eq!(
        overdue(&app, alone),
        [(
            "s".to_owned(),
            "it reached the session length of 1.0 hour(s)".to_owned()
        )]
    );
    app.sessions.write().expect("not poisoned")["s"]["provider_app_id"] = json!("app-1");
    assert!(overdue(&app, alone).is_empty());
}

#[tokio::test]
async fn a_file_reaches_a_rooms_kept_shared_files_from_a_cleanroom_app() {
    let (fake, dir) = (Fake::default(), tempfile::tempdir().expect("a directory"));
    let settings = json!({ "persistent_storage": true });
    let (_stand, app) = server(dir.path(), &fake, &settings, None).await;
    let shared = Path::new(&app.settings.storage_path).join("alice/_sealskin_shared_files");
    std::fs::create_dir_all(&shared).expect("the shared files");
    install(&app, "app-2", json!({ "home_directories": false })).await;
    let first = dir.path().join("home");
    std::fs::create_dir_all(&first).expect("a home");
    seed(&app, &first, Some(&shared));
    ensure_container_for_session(&app, "s", "app-2", None)
        .await
        .expect("started");
    let home = PathBuf::from(live(&app, "host_mount_path").as_str().expect("a home"));
    assert!(home.starts_with(ephemeral_base(&app)));
    // The session's shared files stay where a file sent to it lands, and the new app mounts them.
    assert_eq!(
        live(&app, "shared_files_path"),
        json!(shared.to_string_lossy())
    );
    let mounts =
        fake.with(|state| state.posted[0]["spec"]["containers"][0]["volumeMounts"].clone());
    assert!(
        mounts.as_array().into_iter().flatten().any(|mount| {
            mount["mountPath"]
                .as_str()
                .is_some_and(|path| path.ends_with("/Desktop/files"))
                && mount["subPath"]
                    .as_str()
                    .is_some_and(|sub| sub.ends_with("alice/_sealskin_shared_files"))
        }),
        "{mounts}"
    );
    // A file sent to the session lands there.
    let upload = "0e000000-0000-4000-8000-000000000001";
    let chunks = Path::new(&app.settings.upload_dir)
        .join("alice")
        .join(upload);
    std::fs::create_dir_all(&chunks).expect("an upload");
    std::fs::write(chunks.join("chunk_0"), "sent").expect("a chunk");
    let alice = SignedIn {
        username: "alice".into(),
        is_admin: false,
        held: false,
        effective: app
            .users
            .read()
            .expect("not poisoned")
            .effective_settings("alice", None),
        groups: Vec::new(),
        provider_groups: Vec::new(),
        via: "key".into(),
        expires: None,
        sid: None,
        key_id: None,
        forwarded: false,
    };
    let Value::Object(body) =
        json!({ "upload_id": upload, "total_chunks": 1, "filename": "note.txt" })
    else {
        unreachable!("an object literal")
    };
    super::super::own::send_file(
        axum::extract::State(app.clone()),
        alice,
        Param("s".to_owned()),
        crate::api::Document(body),
    )
    .await
    .expect("sent");
    assert_eq!(
        std::fs::read(shared.join("note.txt")).ok().as_deref(),
        Some(&b"sent"[..])
    );
}

/// `ann` in a group that ends a session after 2 hours, or 10 minutes with nobody connected, and
/// `root`, an administrator in it: their names on the server, and the Kiosk app on `template`.
async fn timed(app: &Shared, template: Value) {
    {
        let mut users = app.users.write().expect("not poisoned");
        let Value::Object(limits) = json!({ "session_hours": 2, "session_idle_minutes": 10 })
        else {
            unreachable!("an object literal")
        };
        users.write_group("timed", &limits).expect("the group");
        for (name, extra) in [
            ("ann", json!({ "groups": ["timed"] })),
            ("root", json!({ "groups": ["timed"], "admin": true })),
        ] {
            let mut settings = crate::users::default_user_settings();
            settings.extend(extra.as_object().cloned().unwrap_or_default());
            users.create_user(name, None, &settings).expect("a user");
        }
    }
    let mut template = template;
    template["name"] = json!("Kiosk");
    template["settings"] = json!({ "TITLE": "Kiosk" });
    app.templates
        .write()
        .expect("not poisoned")
        .save(template.as_object().expect("a map"))
        .expect("saved");
    install(
        app,
        "kiosk",
        json!({ "app_template": "Kiosk", "home_directories": false, "users": ["all"] }),
    )
    .await;
}

/// Start the Kiosk app as `username`, and the session's id.
async fn launch_kiosk(app: &Shared, username: &str) -> String {
    let started = kiosk_answer(app, username, "key").await;
    started["session_id"].as_str().expect("an id").to_owned()
}

/// What the launch of the Kiosk app answers `username`, signed in by `via`.
async fn kiosk_answer(app: &Shared, username: &str, via: &str) -> Value {
    let (effective, is_admin) = {
        let users = app.users.read().expect("not poisoned");
        let user = users.get(username).expect("a user");
        (users.effective_settings(username, None), user.is_admin)
    };
    let user = SignedIn {
        username: username.into(),
        is_admin,
        held: false,
        effective,
        groups: Vec::new(),
        provider_groups: Vec::new(),
        via: via.into(),
        expires: None,
        sid: None,
        key_id: None,
        forwarded: false,
    };
    let request = LaunchRequest {
        application_id: "kiosk".into(),
        ..LaunchRequest::default()
    };
    launch_application(app, request, &user, None)
        .await
        .expect("started")
}

fn limits_of(app: &Shared, session_id: &str) -> Value {
    let sessions = app.sessions.read().expect("not poisoned");
    let data = &sessions[session_id];
    data["container_registry"][data["provider_app_id"].as_str().unwrap_or_default()]
        ["template_limits"]
        .clone()
}

fn age(app: &Shared, session_id: &str, hours: f64) {
    app.sessions.write().expect("not poisoned")[session_id]["created_at"] =
        json!(crate::running::now() - hours * 3600.0);
}

#[tokio::test]
async fn an_unset_template_leaves_the_session_its_users_and_groups_limits() {
    use super::super::presence::{alone_seconds, seen_at};
    use crate::quota::{overdue, watched};
    let (fake, dir) = (Fake::default(), tempfile::tempdir().expect("a directory"));
    let (_stand, app) = server(dir.path(), &fake, &json!({}), None).await;
    timed(&app, json!({})).await;
    let session = launch_kiosk(&app, "ann").await;
    assert_eq!(limits_of(&app, &session), json!({}));
    assert_eq!(watched(&app), std::slice::from_ref(&session));
    age(&app, &session, 1.5);
    assert!(overdue(&app, alone_seconds).is_empty());
    seen_at(&session, crate::running::now() - 11.0 * 60.0);
    assert_eq!(
        overdue(&app, alone_seconds),
        [(
            session.clone(),
            "nobody was connected to it for 10 minute(s)".to_owned()
        )]
    );
    age(&app, &session, 2.5);
    assert_eq!(
        overdue(&app, alone_seconds),
        [(
            session,
            "it reached the session length of 2 hour(s)".to_owned()
        )]
    );
}

#[tokio::test]
async fn an_administrators_session_stays_under_no_limit() {
    use super::super::presence::{alone_seconds, seen_at};
    use crate::quota::{overdue, watched};
    let (fake, dir) = (Fake::default(), tempfile::tempdir().expect("a directory"));
    let (_stand, app) = server(dir.path(), &fake, &json!({}), None).await;
    timed(
        &app,
        json!({ "session_hours": 1, "session_idle_minutes": 1 }),
    )
    .await;
    let session = launch_kiosk(&app, "root").await;
    assert_eq!(
        limits_of(&app, &session),
        json!({ "session_hours": 1.0, "session_idle_minutes": 1.0 })
    );
    age(&app, &session, 5.0);
    seen_at(&session, crate::running::now() - 5.0 * 3600.0);
    assert!(watched(&app).is_empty() && overdue(&app, alone_seconds).is_empty());
}

#[tokio::test]
async fn a_session_keeps_the_limits_its_template_held_when_it_started() {
    use super::super::presence::alone_seconds;
    use crate::quota::overdue;
    let (fake, dir) = (Fake::default(), tempfile::tempdir().expect("a directory"));
    let (_stand, app) = server(dir.path(), &fake, &json!({}), None).await;
    timed(&app, json!({ "session_hours": 1 })).await;
    let session = launch_kiosk(&app, "ann").await;
    assert_eq!(limits_of(&app, &session), json!({ "session_hours": 1.0 }));
    let Value::Object(longer) =
        json!({ "name": "Kiosk", "settings": { "TITLE": "Kiosk" }, "session_hours": 8 })
    else {
        unreachable!("an object literal")
    };
    app.templates
        .write()
        .expect("not poisoned")
        .save(&longer)
        .expect("saved");
    age(&app, &session, 1.5);
    assert_eq!(
        overdue(&app, alone_seconds),
        [(
            session,
            "it reached the session length of 1.0 hour(s)".to_owned()
        )]
    );
}

/// The `low_limits` of `username`'s sessions as an administrator's list has them.
async fn listed_low_limits(app: &Shared, state: &Path) -> Vec<Value> {
    use crate::api::tests::{call_full, root_key, sign_in, web};
    let mut headers = web(app);
    headers.push(("cookie", sign_in(app, &root_key(state)).await.0));
    let (status, _, listed) = call_full(app, "GET", "/api/admin/sessions", &headers, "").await;
    assert_eq!(status, StatusCode::OK, "{listed}");
    listed[0]["sessions"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|session| session["low_limits"].clone())
        .collect()
}

#[tokio::test]
async fn a_launch_and_the_administrators_list_tell_limits_the_cluster_set_too_low() {
    let (fake, dir) = (Fake::default(), tempfile::tempdir().expect("a directory"));
    let (_stand, app) = server(dir.path(), &fake, &json!({}), None).await;
    timed(&app, json!({})).await;
    let answer = kiosk_answer(&app, "ann", "key").await;
    assert_eq!(answer.get("low_limits"), None);
    let small = json!({ "cpu": "100m", "memory": "1Gi" });
    fake.with(|state| state.default_limits = small.clone());
    let answer = kiosk_answer(&app, "ann", "key").await;
    assert_eq!(answer["low_limits"], small);
    let logged = &app.kube.get().expect("a client").low_limits;
    assert!(
        logged
            .lock()
            .expect("the limits")
            .contains("cpu 100m and memory 1Gi")
    );
    assert_eq!(
        listed_low_limits(&app, dir.path()).await,
        [small, Value::Null]
    );
}

#[tokio::test]
async fn a_launch_says_whether_only_an_origin_apart_serves_its_session() {
    let (fake, dir) = (Fake::default(), tempfile::tempdir().expect("a directory"));
    let (_stand, app) = server(dir.path(), &fake, &json!({}), None).await;
    timed(&app, json!({})).await;
    for (via, own) in [("key", false), ("app_key", true), ("oidc", true)] {
        let answer = kiosk_answer(&app, "ann", via).await;
        assert_eq!(answer["own_origin"], json!(own), "{via}");
        let session = answer["session_id"].as_str().expect("an id");
        let sessions = app.sessions.read().expect("not poisoned");
        let kept = crate::users::truthy(sessions[session].get("own_origin"));
        assert_eq!(kept, own, "{via}");
    }
}

/// What became of the session of a launch whose client went away while its instance started.
enum Afterwards {
    /// The client asked how the launch ended.
    Asked,
    /// Somebody opened the session.
    Opened,
    /// Neither.
    Nobody,
}

#[tokio::test]
async fn a_launch_whose_client_went_away_still_starts_its_session() {
    use tower::ServiceExt as _;
    const LAUNCH: &str = "123e4567-e89b-12d3-a456-426614174000";
    for after in [Afterwards::Asked, Afterwards::Opened, Afterwards::Nobody] {
        let (fake, dir) = (Fake::default(), tempfile::tempdir().expect("a directory"));
        let (_stand, app) = server(dir.path(), &fake, &json!({}), None).await;
        timed(&app, json!({})).await;
        let key = {
            let users = app.users.read().expect("not poisoned");
            let mut keys = app.keys.lock().expect("not poisoned");
            let made = keys.create(&users, "ann", "phone", None, "ann");
            let Ok((key, _)) = made.expect("written") else {
                panic!("ann may have a key");
            };
            key
        };
        let request = axum::http::Request::post("/api/launch/simple")
            .header("x-sealskin-secret", app.proxy_secret.clone())
            .header("authorization", format!("Bearer {key}"))
            .header("x-sealskin-app", "extension")
            .header("content-type", "application/json")
            .body(axum::body::Body::from(
                json!({ "application_id": "kiosk", "launch_id": LAUNCH }).to_string(),
            ))
            .expect("a request");
        let seen = || app.running.progress(LAUNCH, "ann").unwrap_or_default();
        let running = || {
            let sessions = app.sessions.read().expect("not poisoned");
            sessions.keys().next().cloned()
        };
        let starting = async {
            while seen()["stage"] != json!("starting") {
                tokio::task::yield_now().await;
            }
        };
        // The client goes away while the session's instance starts: its request is dropped here.
        tokio::select! {
            biased;
            () = starting => {}
            answer = crate::api::router(app.clone()).oneshot(request) => {
                panic!("answered {:?} before the instance started", answer.map(|answer| answer.status()))
            }
        }
        assert!(running().is_none());
        let moment = std::time::Duration::from_millis(10);
        for _ in 0..500 {
            if running().is_some() {
                break;
            }
            tokio::time::sleep(moment).await;
        }
        let session = running().expect("the launch was carried through");
        match after {
            Afterwards::Asked => {
                while seen()["stage"] != json!("ready") {
                    tokio::time::sleep(moment).await;
                }
            }
            Afterwards::Opened => assert!(app.running.opened(&session)),
            Afterwards::Nobody => {
                for _ in 0..500 {
                    if running().is_none() {
                        break;
                    }
                    tokio::time::sleep(moment).await;
                }
                assert!(running().is_none(), "the session outlived its client");
                while seen()["stage"] != json!("failed") {
                    tokio::time::sleep(moment).await;
                }
                assert_eq!(seen()["error"], json!(super::ABANDONED));
                continue;
            }
        }
        tokio::time::sleep(super::RETURN_WAIT * 2).await;
        assert_eq!(running(), Some(session));
        assert_eq!(seen()["stage"], json!("ready"));
    }
}
