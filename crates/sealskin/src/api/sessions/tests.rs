// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The routes of sessions, uploads, files, and shares, driven through the router.

use std::path::Path;

use axum::http::StatusCode;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use serde_json::{Map, Value, json};

use super::super::Shared;
use super::super::tests::{call_full, root_key, sign_in, start_with, web};

/// A server on a state directory of its own, and the administrator's web sign-in on it.
async fn signed_in(state: &Path) -> (Shared, Vec<(&'static str, String)>) {
    let app = start_with(state, &[]);
    let (cookie, _) = sign_in(&app, &root_key(state)).await;
    let mut headers = web(&app);
    headers.push(("cookie", cookie));
    (app, headers)
}

async fn post(
    app: &Shared,
    headers: &[(&str, String)],
    path: &str,
    body: Value,
) -> (StatusCode, Value) {
    let (status, _, answer) = call_full(app, "POST", path, headers, &body.to_string()).await;
    (status, answer)
}

async fn start_upload(app: &Shared, headers: &[(&str, String)], size: u64) -> String {
    let (status, answer) = post(
        app,
        headers,
        "/api/upload/initiate",
        json!({ "filename": "f.bin", "total_size": size }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    answer["upload_id"].as_str().expect("an id").to_owned()
}

async fn send(
    app: &Shared,
    headers: &[(&str, String)],
    upload: &str,
    index: u64,
    data: &[u8],
) -> StatusCode {
    let body = json!({ "upload_id": upload, "chunk_index": index, "chunk_data_b64": STANDARD.encode(data) });
    post(app, headers, "/api/upload/chunk", body).await.0
}

#[tokio::test]
async fn the_chunks_hold_no_more_than_the_upload_declared() {
    let state = tempfile::tempdir().expect("a directory");
    let (app, headers) = signed_in(state.path()).await;
    let upload = start_upload(&app, &headers, 10).await;
    assert_eq!(
        send(&app, &headers, &upload, 0, &[b'x'; 6]).await,
        StatusCode::OK
    );
    assert_eq!(
        send(&app, &headers, &upload, 0, &[b'y'; 6]).await,
        StatusCode::OK,
        "sent again, it replaces itself"
    );
    assert_eq!(
        send(&app, &headers, &upload, 1, &[b'z'; 6]).await,
        StatusCode::PAYLOAD_TOO_LARGE
    );
    assert_eq!(
        send(&app, &headers, &upload, 1, &[b'z'; 4]).await,
        StatusCode::OK
    );
    assert_eq!(
        send(&app, &headers, &upload, 2, b"").await,
        StatusCode::BAD_REQUEST,
        "an empty chunk belongs to an empty file alone"
    );
    assert_eq!(
        send(&app, &headers, &upload, 10, b"q").await,
        StatusCode::BAD_REQUEST,
        "no index reaches the declared size"
    );
    let big = start_upload(&app, &headers, 64 * 1024 * 1024).await;
    assert_eq!(
        send(
            &app,
            &headers,
            &big,
            0,
            &vec![b'q'; super::uploads::MAX_CHUNK_BYTES + 1]
        )
        .await,
        StatusCode::PAYLOAD_TOO_LARGE
    );
}

/// The `chunk_*` files of an upload of the administrator's, by name, with their sizes.
fn chunks(app: &Shared, upload: &str) -> Vec<(String, u64)> {
    let directory = Path::new(&app.settings.upload_dir)
        .join("admin")
        .join(upload);
    let mut found: Vec<(String, u64)> = std::fs::read_dir(directory)
        .expect("the upload")
        .filter_map(|entry| {
            let entry = entry.ok()?;
            let name = entry.file_name().into_string().ok()?;
            name.starts_with("chunk_")
                .then(|| Some((name, entry.metadata().ok()?.len())))
                .flatten()
        })
        .collect();
    found.sort();
    found
}

#[tokio::test]
async fn simultaneous_chunks_cannot_exceed_declared_size() {
    let state = tempfile::tempdir().expect("a directory");
    let (app, headers) = signed_in(state.path()).await;
    let upload = start_upload(&app, &headers, 10).await;
    let (first, second) = tokio::join!(
        send(&app, &headers, &upload, 0, &[b'x'; 9]),
        send(&app, &headers, &upload, 1, &[b'y'; 9]),
    );
    let mut answers = [first, second];
    answers.sort();
    assert_eq!(answers, [StatusCode::OK, StatusCode::PAYLOAD_TOO_LARGE]);
    let held: u64 = chunks(&app, &upload).iter().map(|(_, size)| size).sum();
    assert_eq!(held, 9);
    // Two chunks admitted before either is written: the second is held to the first's bytes.
    let other = start_upload(&app, &headers, 10).await;
    let directory = Path::new(&app.settings.upload_dir)
        .join("admin")
        .join(&other);
    let admit = |name: &str, index: i64| {
        super::uploads::admit_chunk(&app, &directory, name, index, 9, app.running.ticket(), 100)
    };
    assert!(admit("chunk_0", 0).is_ok());
    assert_eq!(
        admit("chunk_1", 1).map_err(|refused| refused.status),
        Err(StatusCode::PAYLOAD_TOO_LARGE)
    );
}

#[tokio::test]
async fn empty_chunks_and_indices_past_the_file_make_no_entries() {
    let state = tempfile::tempdir().expect("a directory");
    let (app, headers) = signed_in(state.path()).await;
    let upload = start_upload(&app, &headers, 10).await;
    assert_eq!(
        send(&app, &headers, &upload, 5, b"").await,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        send(&app, &headers, &upload, 10, b"x").await,
        StatusCode::BAD_REQUEST,
        "ten bytes hold ten one-byte chunks at most"
    );
    assert_eq!(send(&app, &headers, &upload, 9, b"x").await, StatusCode::OK);
    let empty = start_upload(&app, &headers, 0).await;
    assert_eq!(send(&app, &headers, &empty, 0, b"").await, StatusCode::OK);
    assert_eq!(
        send(&app, &headers, &empty, 1, b"").await,
        StatusCode::BAD_REQUEST
    );
    // At most two chunks: a third name is refused, a chunk sent again replaces itself.
    let directory = Path::new(&app.settings.upload_dir)
        .join("admin")
        .join(&upload);
    let admit = |name: &str, index: i64| {
        super::uploads::admit_chunk(&app, &directory, name, index, 1, app.running.ticket(), 2)
            .map_err(|refused| refused.status)
    };
    assert_eq!(admit("chunk_0", 0), Ok(()));
    std::fs::write(directory.join("chunk_0"), b"x").expect("written");
    app.running.writing.lock().expect("the writes").clear();
    assert_eq!(admit("chunk_1", 1), Err(StatusCode::PAYLOAD_TOO_LARGE));
    assert_eq!(admit("chunk_0", 0), Ok(()));
    let names: Vec<String> = chunks(&app, &upload)
        .into_iter()
        .map(|(name, _)| name)
        .collect();
    assert_eq!(names, ["chunk_0", "chunk_9"]);
}

#[tokio::test]
async fn a_user_holds_a_bounded_number_of_uploads_and_old_ones_go() {
    let state = tempfile::tempdir().expect("a directory");
    let (app, headers) = signed_in(state.path()).await;
    let mut opened = Vec::new();
    for _ in 0..super::uploads::MAX_OPEN_UPLOADS {
        opened.push(start_upload(&app, &headers, 1).await);
    }
    let body = json!({ "filename": "f.bin", "total_size": 1 });
    assert_eq!(
        post(&app, &headers, "/api/upload/initiate", body.clone())
            .await
            .0,
        StatusCode::TOO_MANY_REQUESTS
    );
    let stale = Path::new(&app.settings.upload_dir)
        .join("admin")
        .join(&opened[0]);
    let old = std::time::SystemTime::now() - std::time::Duration::from_secs(25 * 3600);
    std::fs::File::open(&stale)
        .and_then(|directory| directory.set_modified(old))
        .expect("aged");
    assert_eq!(
        post(&app, &headers, "/api/upload/initiate", body).await.0,
        StatusCode::OK
    );
    assert!(!stale.exists());
}

/// Uploads that broke off do not keep a user from uploading: the one idle the longest gives way,
/// never one that is under way.
#[tokio::test]
async fn an_upload_that_broke_off_gives_way_at_the_limit() {
    let state = tempfile::tempdir().expect("a directory");
    let (app, headers) = signed_in(state.path()).await;
    let root = Path::new(&app.settings.upload_dir).join("admin");
    let mut opened = Vec::new();
    for _ in 0..super::uploads::MAX_OPEN_UPLOADS {
        opened.push(root.join(start_upload(&app, &headers, 2).await));
    }
    let idle = |upload: &Path, minutes: u64| {
        let since = std::time::SystemTime::now() - std::time::Duration::from_secs(minutes * 60);
        std::fs::File::open(upload)
            .and_then(|directory| directory.set_modified(since))
            .expect("aged");
    };
    let start = || async {
        let body = json!({ "filename": "f.bin", "total_size": 1 });
        post(&app, &headers, "/api/upload/initiate", body).await.0
    };
    idle(&opened[3], 20);
    assert_eq!(start().await, StatusCode::TOO_MANY_REQUESTS);
    for (upload, minutes) in [(4, 40), (5, 90), (6, 60)] {
        idle(&opened[upload], minutes);
    }
    // The longest idle one is writing a chunk that is slow to reach the disk.
    let slow = (1, "chunk_0".to_owned(), 1);
    let writing = || app.running.writing.lock().expect("the writes");
    writing().insert(opened[5].clone(), vec![slow]);
    // The server ended while it deleted the files of one that had given way.
    std::fs::create_dir(root.join("gone-before")).expect("a directory");
    assert_eq!(start().await, StatusCode::OK);
    let left = std::fs::read_dir(&root).expect("the uploads").count();
    assert_eq!(left, super::uploads::MAX_OPEN_UPLOADS);
    let gone = || -> Vec<usize> {
        (0..opened.len())
            .filter(|at| !opened[*at].exists())
            .collect()
    };
    assert_eq!(gone(), [6]);
    // A chunk that arrives has the upload under way again.
    writing().clear();
    let resumed = opened[5]
        .file_name()
        .expect("an id")
        .to_string_lossy()
        .into_owned();
    assert_eq!(
        send(&app, &headers, &resumed, 0, b"x").await,
        StatusCode::OK
    );
    assert_eq!(start().await, StatusCode::OK);
    assert_eq!(gone(), [4, 6]);
    assert_eq!(start().await, StatusCode::TOO_MANY_REQUESTS);
}

/// An upload its user gives up frees its place at once, also while it is put together, of which
/// nothing is kept, or a chunk of it is written.
#[tokio::test]
async fn an_upload_given_up_frees_its_place() {
    let state = tempfile::tempdir().expect("a directory");
    let (app, headers) = signed_in(state.path()).await;
    let root = Path::new(&app.settings.upload_dir).join("admin");
    let mut opened = Vec::new();
    for _ in 0..super::uploads::MAX_OPEN_UPLOADS {
        opened.push(start_upload(&app, &headers, 3).await);
    }
    let give_up = async |upload: &str| {
        let path = format!("/api/upload/{upload}");
        call_full(&app, "DELETE", &path, &headers, "").await.0
    };
    let held = || -> Vec<String> {
        std::fs::read_dir(&root)
            .expect("the uploads")
            .map(|entry| {
                entry
                    .expect("an entry")
                    .file_name()
                    .to_string_lossy()
                    .into()
            })
            .collect()
    };
    for index in 0..3 {
        let sent = send(&app, &headers, &opened[0], index, b"x").await;
        assert_eq!(sent, StatusCode::OK);
    }
    // Reading the second chunk lasts as long as the pipe is open.
    let second = root.join(&opened[0]).join("chunk_1");
    std::fs::remove_file(&second).expect("removed");
    nix::unistd::mkfifo(&second, nix::sys::stat::Mode::S_IRWXU).expect("a pipe");
    let pipe = std::fs::File::options()
        .read(true)
        .write(true)
        .open(&second);
    let pipe = pipe.expect("opened");
    let body = json!({ "filename": "new", "upload_id": opened[0], "total_chunks": 3, "home_name": "_sealskin_shared_files" });
    let ((status, answer), ()) = tokio::join!(
        post(&app, &headers, "/api/upload/to_storage", body),
        async {
            while !held().iter().any(|name| name.starts_with("reassembled-")) {
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
            assert_eq!(give_up(&opened[0]).await, StatusCode::NO_CONTENT);
            drop(pipe);
        }
    );
    assert_eq!(status, StatusCode::NOT_FOUND, "{answer}");
    let writing = || app.running.writing.lock().expect("the writes");
    let slow = (1, "chunk_0".to_owned(), 1);
    writing().insert(root.join(&opened[1]), vec![slow]);
    assert_eq!(give_up(&opened[1]).await, StatusCode::NO_CONTENT);
    let mut left = held();
    left.sort();
    let mut others = opened[2..].to_vec();
    others.sort();
    assert_eq!(left, others);
    start_upload(&app, &headers, 1).await;
    start_upload(&app, &headers, 1).await;
    // What comes after for one that is gone.
    let late = send(&app, &headers, &opened[1], 1, b"x").await;
    assert_eq!(late, StatusCode::NOT_FOUND);
    assert_eq!(give_up(&opened[1]).await, StatusCode::NOT_FOUND);
    assert_eq!(give_up("initiated").await, StatusCode::BAD_REQUEST);
}

/// The shared files of a user no session of whom ever ran: listed as empty, and written to.
#[tokio::test]
async fn shared_files_are_there_before_the_first_session() {
    for by in ["list", "folder", "upload", "storage"] {
        let state = tempfile::tempdir().expect("a directory");
        let (app, headers) = signed_in(state.path()).await;
        let list = "/api/files/list/_sealskin_shared_files";
        if by == "folder" {
            let made = post(
                &app,
                &headers,
                "/api/files/create_folder/_sealskin_shared_files",
                json!({ "path": "/", "folder_name": "new" }),
            )
            .await;
            assert_eq!(made.0, StatusCode::OK, "{made:?}");
        }
        if matches!(by, "upload" | "storage") {
            let upload = start_upload(&app, &headers, 1).await;
            assert_eq!(send(&app, &headers, &upload, 0, b"x").await, StatusCode::OK);
            let mut body = json!({ "path": "/", "filename": "new", "upload_id": upload, "total_chunks": 1, "home_name": "_sealskin_shared_files" });
            let path = if by == "upload" {
                "/api/files/upload_to_dir/_sealskin_shared_files"
            } else {
                body.as_object_mut().expect("an object").remove("path");
                "/api/upload/to_storage"
            };
            let placed = post(&app, &headers, path, body).await;
            assert_eq!(placed.0, StatusCode::OK, "{placed:?}");
        }
        let (status, _, answer) = call_full(&app, "GET", list, &headers, "").await;
        assert_eq!(status, StatusCode::OK, "{answer}");
        let names: Vec<_> = answer["items"]
            .as_array()
            .expect("items")
            .iter()
            .map(|item| item["name"].clone())
            .collect();
        assert_eq!(
            names,
            if by == "list" {
                vec![]
            } else {
                vec![json!("new")]
            }
        );
    }
}

/// A share of the file `shared`, under a password where one is given, written as the server
/// keeps shares, before the server starts.
fn seed_share(state: &Path, share_id: &str, password: Option<&str>, expiry: Option<f64>) {
    let public = state.join("storage/public_storage_path");
    std::fs::create_dir_all(&public).expect("a directory");
    std::fs::write(public.join(share_id), "shared").expect("the file");
    let path = state.join("storage/public_shares_metadata_path");
    let mut shares = crate::persistence::read_yaml(&path).unwrap_or(Value::Null);
    if !shares.is_object() {
        shares = json!({});
    }
    shares[share_id] = json!({
        "owner_username": "owner",
        "original_filename": "f.txt",
        "created_at": crate::running::now(),
        "size_bytes": 6,
        "password_hash": password.map(super::shares::hash_password),
        "expiry_timestamp": expiry,
    });
    crate::persistence::write_yaml(&path, &shares).expect("the shares");
}

async fn try_password(app: &Shared, share_id: &str, password: &str) -> (StatusCode, String) {
    let form = vec![(
        "content-type",
        "application/x-www-form-urlencoded".to_owned(),
    )];
    let (status, headers, _) = call_full(
        app,
        "POST",
        &format!("/public/{share_id}"),
        &form,
        &format!("password={password}"),
    )
    .await;
    let location = headers
        .get("location")
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_owned();
    (status, location)
}

#[tokio::test]
async fn a_protected_share_hands_its_file_to_a_one_time_token_alone() {
    let state = tempfile::tempdir().expect("a directory");
    let right = crate::catalog::random_uuid();
    seed_share(state.path(), "s1", Some(right.as_str()), None);
    let app = start_with(state.path(), &[]);
    let (status, headers, _) = call_full(&app, "GET", "/public/s1", &[], "").await;
    assert_eq!(status, StatusCode::OK);
    assert!(headers.get("content-disposition").is_none());
    let (status, _, _) = call_full(&app, "GET", "/public/download/s1", &[], "").await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, location) = try_password(&app, "s1", &right).await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    let (status, headers, _) = call_full(&app, "GET", &location, &[], "").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        headers
            .get("content-disposition")
            .and_then(|value| value.to_str().ok()),
        Some("attachment; filename=\"f.txt\"")
    );
    let (status, _, _) = call_full(&app, "GET", &location, &[], "").await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn password_failures_spend_a_per_share_budget() {
    let state = tempfile::tempdir().expect("a directory");
    let right = crate::catalog::random_uuid();
    seed_share(state.path(), "s1", Some(right.as_str()), None);
    seed_share(state.path(), "s2", Some(right.as_str()), None);
    let app = start_with(state.path(), &[]);
    for _ in 0..super::shares::PASSWORD_ATTEMPTS {
        assert_eq!(
            try_password(&app, "s1", &crate::catalog::random_uuid())
                .await
                .0,
            StatusCode::UNAUTHORIZED
        );
    }
    assert_eq!(
        try_password(&app, "s1", &right).await.0,
        StatusCode::TOO_MANY_REQUESTS
    );
    assert_eq!(
        try_password(&app, "s2", &right).await.0,
        StatusCode::SEE_OTHER
    );
    if let Some(first) = app
        .running
        .password_failures
        .lock()
        .expect("the failures")
        .get_mut("s1")
        .and_then(|tries| tries.front_mut())
    {
        *first -= std::time::Duration::from_secs(super::shares::PASSWORD_WINDOW);
    }
    assert_eq!(
        try_password(&app, "s1", &right).await.0,
        StatusCode::SEE_OTHER
    );
}

#[tokio::test]
async fn passwords_tried_side_by_side_spend_the_same_budget() {
    let state = tempfile::tempdir().expect("a directory");
    seed_share(state.path(), "s1", Some("right"), None);
    let app = start_with(state.path(), &[]);
    let tries = (0..4 * super::shares::PASSWORD_ATTEMPTS)
        .map(|index| {
            let app = app.clone();
            async move { try_password(&app, "s1", &format!("wrong-{index}")).await.0 }
        })
        .collect::<Vec<_>>();
    let answers = futures_util::future::join_all(tries).await;
    let checked = answers
        .iter()
        .filter(|status| **status == StatusCode::UNAUTHORIZED)
        .count();
    assert_eq!(checked, super::shares::PASSWORD_ATTEMPTS, "{answers:?}");
}

#[tokio::test]
async fn right_passwords_given_side_by_side_all_open_the_share() {
    let state = tempfile::tempdir().expect("a directory");
    seed_share(state.path(), "s1", Some("right"), None);
    let app = start_with(state.path(), &[]);
    let tries = (0..4 * super::shares::PASSWORD_ATTEMPTS)
        .map(|_| {
            let app = app.clone();
            async move { try_password(&app, "s1", "right").await.0 }
        })
        .collect::<Vec<_>>();
    let answers = futures_util::future::join_all(tries).await;
    assert!(
        answers
            .iter()
            .all(|status| *status == StatusCode::SEE_OTHER),
        "{answers:?}"
    );
}

#[tokio::test]
async fn a_download_token_ends_with_its_share() {
    let state = tempfile::tempdir().expect("a directory");
    let right = crate::catalog::random_uuid();
    seed_share(state.path(), "s1", Some(right.as_str()), None);
    let app = start_with(state.path(), &[]);
    let (_, location) = try_password(&app, "s1", &right).await;
    app.running
        .shares
        .lock()
        .expect("the shares")
        .get_mut("s1")
        .expect("the share")
        .insert(
            "expiry_timestamp".into(),
            json!(crate::running::now() - 1.0),
        );
    let (status, _, _) = call_full(&app, "GET", &location, &[], "").await;
    assert_eq!(status, StatusCode::GONE);
}

#[tokio::test]
async fn expired_shares_are_cleaned_up_and_the_rest_kept_in_order() {
    let state = tempfile::tempdir().expect("a directory");
    seed_share(state.path(), "kept", None, None);
    seed_share(state.path(), "old", None, Some(1.0));
    seed_share(
        state.path(),
        "last",
        None,
        Some(crate::running::now() + 3600.0),
    );
    let app = start_with(state.path(), &[]);
    super::shares::cleanup_expired(&app);
    let shares = app.running.shares.lock().expect("the shares");
    assert_eq!(shares.keys().collect::<Vec<_>>(), ["kept", "last"]);
    assert!(
        !state
            .path()
            .join("storage/public_storage_path/old")
            .exists()
    );
}

#[tokio::test]
async fn the_file_manager_makes_lists_and_deletes_inside_a_home() {
    let state = tempfile::tempdir().expect("a directory");
    let (app, headers) = signed_in(state.path()).await;
    let (status, _) = post(
        &app,
        &headers,
        "/api/homedirs",
        json!({ "home_name": "work" }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let (status, _) = post(
        &app,
        &headers,
        "/api/files/create_folder/work",
        json!({ "path": "/", "folder_name": "d" }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    for _ in 0..2 {
        let upload = start_upload(&app, &headers, 2).await;
        assert_eq!(
            send(&app, &headers, &upload, 0, b"up").await,
            StatusCode::OK
        );
        let (status, answer) = post(
            &app,
            &headers,
            "/api/files/upload_to_dir/work",
            json!({ "path": "/d", "filename": "up.txt", "upload_id": upload, "total_chunks": 1 }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{answer}");
    }
    let (status, _, listed) =
        call_full(&app, "GET", "/api/files/list/work?path=/d", &headers, "").await;
    assert_eq!(status, StatusCode::OK);
    let paths: Vec<&str> = listed["items"]
        .as_array()
        .expect("items")
        .iter()
        .filter_map(|item| item["path"].as_str())
        .collect();
    assert_eq!(paths, ["/d/up-1.txt", "/d/up.txt"]);
    let (_, started) = post(
        &app,
        &headers,
        "/api/files/delete/work",
        json!({ "paths": ["/d"] }),
    )
    .await;
    let task = started["task_id"].as_str().expect("a task").to_owned();
    let mut status = Value::Null;
    for _ in 0..50 {
        let (_, _, answer) = call_full(
            &app,
            "GET",
            &format!("/api/files/delete_status/{task}"),
            &headers,
            "",
        )
        .await;
        status = answer["status"].clone();
        if status == "completed" {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert_eq!(status, "completed");
    assert!(
        !state
            .path()
            .join("storage/storage_path/admin/work/d")
            .exists()
    );
}

const SID: &str = "3487533d-0e2d-47e1-a1a9-9620aee90512";

/// Sessions written as the server keeps them, before the server starts.
fn seed_sessions(state: &Path, sessions: &Value) {
    let path = state.join("config/.config/sealskin/sessions.yml");
    std::fs::create_dir_all(path.parent().expect("a parent")).expect("a directory");
    crate::persistence::write_yaml(&path, sessions).expect("the sessions");
}

fn proxied(app: &Shared, host: &str, cookie: Option<&str>) -> Vec<(&'static str, String)> {
    let mut headers = vec![
        ("x-sealskin-secret", app.proxy_secret.clone()),
        ("host", host.to_owned()),
    ];
    if let Some(cookie) = cookie {
        headers.push(("cookie", cookie.to_owned()));
    }
    headers
}

#[tokio::test]
async fn the_first_exchange_settles_the_origin_and_a_room_stays_on_the_shared_one() {
    let shared = "sealskin.example:8443";
    let own = format!("{SID}.sealskin.example:8443");
    for (first, other) in [(own.as_str(), shared), (shared, own.as_str())] {
        let state = tempfile::tempdir().expect("a directory");
        seed_sessions(
            state.path(),
            &json!({ SID: { "access_token": "tok", "ip": "10.0.0.2", "port": 3000, "custom_user": "u", "password": "p" } }),
        );
        let app = start_with(state.path(), &[]);
        let cookie = format!("sealskin_session_token_{SID}=tok");
        let exchange = format!("/{SID}/?access_token=tok");
        let resolve = format!("/internal/resolve_session/{SID}");
        let (status, headers, _) =
            call_full(&app, "GET", &exchange, &proxied(&app, first, None), "").await;
        assert_eq!(status, StatusCode::SEE_OTHER);
        assert_eq!(
            headers
                .get("location")
                .and_then(|value| value.to_str().ok()),
            Some(format!("/{SID}/").as_str())
        );
        let own_origin = app.sessions.read().expect("the sessions")[SID]["own_origin"].clone();
        assert_eq!(own_origin, json!(first == own));
        let (status, headers, _) = call_full(
            &app,
            "GET",
            &resolve,
            &proxied(&app, first, Some(&cookie)),
            "",
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            headers
                .get("x-upstream-auth")
                .and_then(|value| value.to_str().ok()),
            Some("Basic dTpw")
        );
        let (status, _, _) =
            call_full(&app, "GET", &exchange, &proxied(&app, other, None), "").await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        let (status, _, _) = call_full(
            &app,
            "GET",
            &resolve,
            &proxied(&app, other, Some(&cookie)),
            "",
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN);
    }
    let state = tempfile::tempdir().expect("a directory");
    seed_sessions(
        state.path(),
        &json!({ SID: { "access_token": "tok", "ip": "10.0.0.2", "port": 3000, "is_collaboration": true } }),
    );
    let app = start_with(state.path(), &[]);
    let exchange = format!("/{SID}/?access_token=tok");
    let (status, _, _) = call_full(&app, "GET", &exchange, &proxied(&app, &own, None), "").await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert!(
        app.sessions.read().expect("the sessions")[SID]
            .get("own_origin")
            .is_none()
    );
    let (status, _, _) = call_full(&app, "GET", &exchange, &proxied(&app, shared, None), "").await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert_eq!(
        app.sessions.read().expect("the sessions")[SID]["own_origin"],
        json!(false)
    );
}

const WEB_CLIENT_NEEDED: &str = "A session of a web sign-in on the web app's origin, or on the name sessions share, is served by the server's copy of the application's web client, which this server could not export from the image (see SEALSKIN_WEB_CLIENT_PATH).";
const OWN_ORIGIN_NEEDED: &str = "A session of a web sign-in opens on an origin apart from the web app: <session id>.<domain>, which needs wildcard DNS and a certificate for it, or the one name of SEALSKIN_SESSION_HOST, which does not. The browser reached this server on neither (see SEALSKIN_SESSION_DOMAIN and SEALSKIN_SESSION_ISOLATION).";

/// The test's session: its proxy's own credentials, with `extra` fields beside them.
fn origin_session(state: &Path, extra: &Value) -> Value {
    let mut session = json!({ "access_token": "tok", "ip": "10.0.0.2", "port": 3000, "custom_user": "u", "password": "p" });
    for (name, value) in extra.as_object().into_iter().flatten() {
        session[name] = value.clone();
    }
    seed_sessions(state, &json!({ SID: session }));
    session
}

/// A directory holding an exported web client's page.
fn web_client(state: &Path) -> String {
    let client = state.join("web/abc/selkies-dashboard");
    std::fs::create_dir_all(&client).expect("a directory");
    std::fs::write(client.join("index.html"), "<html>").expect("written");
    client.to_string_lossy().into_owned()
}

#[tokio::test]
async fn a_web_sign_in_session_opens_on_its_own_origin_alone_where_isolation_is_on() {
    let state = tempfile::tempdir().expect("a directory");
    let root = web_client(state.path());
    origin_session(state.path(), &json!({ "native": true, "web_root": root }));
    let app = start_with(state.path(), &[("session_isolation", "true")]);
    let exchange = format!("/{SID}/?access_token=tok");
    let (status, _, refused) = call_full(
        &app,
        "GET",
        &exchange,
        &proxied(&app, "sealskin.example:8443", None),
        "",
    )
    .await;
    assert_eq!(
        (status, &refused["detail"]),
        (StatusCode::FORBIDDEN, &json!(OWN_ORIGIN_NEEDED))
    );
}

#[tokio::test]
async fn a_web_sign_in_session_needs_the_exported_client_on_the_shared_origin() {
    let state = tempfile::tempdir().expect("a directory");
    origin_session(state.path(), &json!({ "native": true }));
    let app = start_with(state.path(), &[("session_isolation", "false")]);
    let shared = "sealskin.example:8443";
    let exchange = format!("/{SID}/?access_token=tok");
    let (status, _, refused) =
        call_full(&app, "GET", &exchange, &proxied(&app, shared, None), "").await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert!(
        refused["detail"]
            .as_str()
            .is_some_and(|detail| detail.contains("web client")),
        "{refused}"
    );
    let root = web_client(state.path());
    if let Some(Value::Object(record)) = app.sessions.write().expect("the sessions").get_mut(SID) {
        record.insert("web_root".into(), json!(root));
    }
    let (status, _, _) = call_full(&app, "GET", &exchange, &proxied(&app, shared, None), "").await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert_eq!(
        app.sessions.read().expect("the sessions")[SID]["own_origin"],
        json!(false)
    );
    let cookie = format!("sealskin_session_token_{SID}=tok");
    let resolve = format!("/internal/resolve_session/{SID}");
    let (status, headers, _) = call_full(
        &app,
        "GET",
        &resolve,
        &proxied(&app, shared, Some(&cookie)),
        "",
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        headers
            .get("x-web-root")
            .and_then(|value| value.to_str().ok()),
        Some(root.as_str())
    );
}

#[tokio::test]
async fn sessions_open_on_the_one_name_they_share_from_the_nodes_client_alone() {
    let state = tempfile::tempdir().expect("a directory");
    origin_session(state.path(), &json!({ "native": true }));
    let app = start_with(state.path(), &[("session_host", "Sessions.example")]);
    let (web_app, sessions) = ("sealskin.example:8443", "sessions.example:8443");
    let exchange = format!("/{SID}/?access_token=tok");
    let resolve = format!("/internal/resolve_session/{SID}");
    let cookie = format!("sealskin_session_token_{SID}=tok");
    let ask = |path: String, host: &'static str, cookie: Option<String>| {
        let app = app.clone();
        async move {
            call_full(
                &app,
                "GET",
                &path,
                &proxied(&app, host, cookie.as_deref()),
                "",
            )
            .await
        }
    };
    let edit = |fields: Value| {
        if let Some(Value::Object(record)) =
            app.sessions.write().expect("the sessions").get_mut(SID)
        {
            record.extend(fields.as_object().cloned().unwrap_or_default());
        }
    };
    // Without the exported client the container's own page would run beside the other sessions.
    let (status, _, refused) = ask(exchange.clone(), sessions, None).await;
    assert_eq!(
        (status, &refused["detail"]),
        (StatusCode::FORBIDDEN, &json!(WEB_CLIENT_NEEDED))
    );
    let root = web_client(state.path());
    edit(json!({ "web_root": root }));
    let (status, _, refused) = ask(exchange.clone(), web_app, None).await;
    assert_eq!(
        (status, &refused["detail"]),
        (StatusCode::FORBIDDEN, &json!(OWN_ORIGIN_NEEDED))
    );
    let (status, headers, _) = ask(exchange, sessions, None).await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    let set = headers
        .get("set-cookie")
        .and_then(|value| value.to_str().ok());
    assert!(
        set.is_some_and(|set| set.contains(&format!("Path=/{SID};")) && !set.contains("Domain")),
        "{set:?}"
    );
    let (status, headers, _) = ask(resolve.clone(), sessions, Some(cookie.clone())).await;
    assert_eq!(status, StatusCode::OK);
    assert!(headers.contains_key("x-web-root"));
    let (status, _, _) = ask(resolve.clone(), web_app, Some(cookie.clone())).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    // Whoever launched it, a session whose client is gone is not handed to its container there.
    for native in [true, false] {
        edit(json!({ "native": native, "web_root": "/nowhere" }));
        let (status, _, _) = ask(resolve.clone(), sessions, Some(cookie.clone())).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "native {native}");
    }
}

#[tokio::test]
async fn a_container_served_session_does_not_open_for_a_web_sign_in_on_the_shared_origin() {
    let state = tempfile::tempdir().expect("a directory");
    origin_session(state.path(), &json!({}));
    let app = start_with(state.path(), &[("proxy_auth_user_header", "Remote-User")]);
    let (shared, own) = (
        "sealskin.example:8443",
        format!("{SID}.sealskin.example:8443"),
    );
    let token = format!("sealskin_session_token_{SID}=tok");
    let signed_in = format!("{token}; {}=anything", crate::sso::SESSION_COOKIE);
    let resolve = format!("/internal/resolve_session/{SID}");
    let status = |host: String, cookie: String, extra: Option<(&'static str, String)>| {
        let app = app.clone();
        let resolve = resolve.clone();
        async move {
            let mut headers = proxied(&app, &host, Some(&cookie));
            headers.extend(extra);
            call_full(&app, "GET", &resolve, &headers, "").await.0
        }
    };
    assert_eq!(
        status(shared.into(), token.clone(), None).await,
        StatusCode::OK
    );
    assert_eq!(
        status(shared.into(), signed_in.clone(), None).await,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        status(
            shared.into(),
            token.clone(),
            Some(("remote-user", "bob".into()))
        )
        .await,
        StatusCode::FORBIDDEN
    );
    // On its own origin no web sign-in travels with the request, and none is looked for.
    let edit = |fields: Value| {
        if let Some(Value::Object(record)) =
            app.sessions.write().expect("the sessions").get_mut(SID)
        {
            record.extend(fields.as_object().cloned().unwrap_or_default());
        }
    };
    edit(json!({ "own_origin": true }));
    assert_eq!(status(own.clone(), signed_in, None).await, StatusCode::OK);
    // A web sign-in's session whose exported client went missing is not handed to its container either.
    edit(json!({ "native": true, "own_origin": false, "web_root": "/nowhere" }));
    assert_eq!(
        status(shared.into(), token, None).await,
        StatusCode::FORBIDDEN
    );
}

#[tokio::test]
async fn with_isolation_a_web_sign_in_session_stays_off_the_shared_origin() {
    let state = tempfile::tempdir().expect("a directory");
    origin_session(
        state.path(),
        &json!({ "native": true, "web_root": "/nowhere" }),
    );
    let app = start_with(state.path(), &[("session_isolation", "true")]);
    let (shared, own) = (
        "sealskin.example:8443",
        format!("{SID}.sealskin.example:8443"),
    );
    let exchange = format!("/{SID}/?access_token=tok");
    let (status, _, refused) =
        call_full(&app, "GET", &exchange, &proxied(&app, shared, None), "").await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert!(
        refused["detail"]
            .as_str()
            .is_some_and(|detail| detail.contains("an origin apart from the web app")),
        "{refused}"
    );
    let (status, _, _) = call_full(&app, "GET", &exchange, &proxied(&app, &own, None), "").await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    // A client this node has none of leaves the container to serve its page.
    let cookie = format!("sealskin_session_token_{SID}=tok");
    let resolve = format!("/internal/resolve_session/{SID}");
    let (status, headers, _) = call_full(
        &app,
        "GET",
        &resolve,
        &proxied(&app, &own, Some(&cookie)),
        "",
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(headers.get("x-web-root").is_none());
}

#[tokio::test]
async fn a_stopped_session_page_closes_its_tab() {
    use tower::ServiceExt as _;
    let state = tempfile::tempdir().expect("a directory");
    let ui = state.path().join("ui");
    std::fs::create_dir_all(ui.join("i18n")).expect("a directory");
    for (name, text) in [
        (
            "en.0000.js",
            "export default {\"options\": {\"status\": {\"sessionStopped\": \"Stopped.\"}}};\n",
        ),
        (
            "de.1111.js",
            "export default {\"options\": {\"status\": {\"sessionStopped\": \"Beendet <b>.\"}}};\n",
        ),
        // A file that is not the build's module is passed over for the next language.
        (
            "fr.2222.js",
            "{\"options\": {\"status\": {\"sessionStopped\": \"Arrêtée.\"}}}",
        ),
    ] {
        std::fs::write(ui.join("i18n").join(name), text).expect("written");
    }
    let app = start_with(state.path(), &[("ui_path", &ui.to_string_lossy())]);
    let resolve = format!("/internal/resolve_session/{SID}");
    let page = |language: Option<&'static str>| {
        let app = app.clone();
        let resolve = resolve.clone();
        async move {
            let mut request = axum::http::Request::get(&resolve)
                .header("x-sealskin-secret", app.proxy_secret.clone())
                .header("host", "sealskin.example:8443");
            if let Some(language) = language {
                request = request
                    .header("sec-fetch-dest", "document")
                    .header("accept-language", language);
            }
            let response = super::super::router(app.clone())
                .oneshot(request.body(axum::body::Body::empty()).expect("a request"))
                .await
                .expect("an answer");
            let status = response.status();
            let body = axum::body::to_bytes(response.into_body(), usize::MAX)
                .await
                .expect("a body");
            (status, String::from_utf8_lossy(&body).into_owned())
        }
    };
    let (status, text) = page(Some("fr, de-DE;q=0.8")).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert!(
        text.contains("<script>close()</script>") && text.contains("Beendet &lt;b&gt;."),
        "{text}"
    );
    assert!(page(Some("../../x")).await.1.contains("<p>Stopped.</p>"));
    let (status, text) = page(None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(
        serde_json::from_str::<Value>(&text).ok(),
        Some(json!({ "detail": "Session not found." }))
    );
}

#[tokio::test]
async fn forward_auth_accepts_each_token_and_nothing_else() {
    let state = tempfile::tempdir().expect("a directory");
    seed_sessions(
        state.path(),
        &json!({ SID: {
            "ip": "10.0.0.2", "port": 3000, "access_token": "access", "is_collaboration": true,
            "controller_token": "controller", "viewers": [{"token": "viewer"}],
        } }),
    );
    let app = start_with(state.path(), &[]);
    let headers = proxied(&app, "sealskin.example", None);
    let resolve = format!("/internal/resolve_session/{SID}");
    for query in ["?access_token=access", "?token=controller", "?token=viewer"] {
        let (status, _, _) =
            call_full(&app, "GET", &format!("{resolve}{query}"), &headers, "").await;
        assert_eq!(status, StatusCode::OK, "{query}");
    }
    for query in [
        "",
        "?access_token=wrong",
        "?token=wrong",
        "?access_token=%C3%A9",
        "?token=%C3%A9",
    ] {
        let (status, _, _) =
            call_full(&app, "GET", &format!("{resolve}{query}"), &headers, "").await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{query}");
    }
    for query in [
        "",
        "?access_token=wrong",
        "?access_token=%C3%A9",
        "?token=controller",
    ] {
        let (status, _, _) = call_full(&app, "GET", &format!("/{SID}/{query}"), &headers, "").await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{query}");
    }
    let (status, _, _) = call_full(&app, "GET", &format!("{resolve}?token=viewer"), &[], "").await;
    assert_eq!(status, StatusCode::FORBIDDEN, "not through the proxy");
}

#[tokio::test]
async fn a_session_pages_manifest_and_icons_answer_its_cookies_alone() {
    let state = tempfile::tempdir().expect("a directory");
    seed_sessions(
        state.path(),
        &json!({ SID: {
            "access_token": "access", "provider_app_id": "absent", "is_collaboration": true,
            "controller_token": "controller", "viewers": [{"token": "viewer"}],
        } }),
    );
    let app = start_with(state.path(), &[]);
    let own = format!("sealskin_session_token_{SID}");
    let collab = format!("collab_token_{SID}");
    let paths: Vec<String> = ["manifest.json", "icon.png", "icon-512.png", "favicon.ico"]
        .iter()
        .map(|name| format!("/{SID}/{name}"))
        .collect();
    let refused = [
        String::new(),
        format!("{own}=wrong"),
        format!("{collab}=wrong"),
        "sealskin_session_token=access".to_owned(),
        format!("{own}=controller"),
    ];
    for cookie in &refused {
        for path in &paths {
            let (status, _, _) =
                call_full(&app, "GET", path, &[("cookie", cookie.clone())], "").await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{path} {cookie}");
        }
    }
    for cookie in [
        format!("{own}=access"),
        format!("{collab}=controller"),
        format!("{collab}=viewer"),
    ] {
        for path in &paths {
            let (status, _, answer) =
                call_full(&app, "GET", path, &[("cookie", cookie.clone())], "").await;
            // Past the cookie, the application the session shows is gone.
            assert_eq!(status, StatusCode::NOT_FOUND, "{path} {cookie}");
            assert_eq!(answer["detail"], "Application not found.");
        }
    }
    let (status, _, _) = call_full(&app, "POST", &paths[0], &[], "").await;
    assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED);
    let (status, _, _) = call_full(&app, "GET", "/not-a-session/manifest.json", &[], "").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn deleting_a_user_ends_their_sessions_uploads_and_shares() {
    let state = tempfile::tempdir().expect("a directory");
    seed_sessions(
        state.path(),
        &json!({ "s1": { "username": "carol" }, "s2": { "username": "dave" } }),
    );
    seed_share(state.path(), "sh-carol", None, None);
    seed_share(state.path(), "sh-dave", None, None);
    let path = state.path().join("storage/public_shares_metadata_path");
    let mut shares = crate::persistence::read_yaml(&path).expect("the shares");
    shares["sh-carol"]["owner_username"] = json!("carol");
    shares["sh-dave"]["owner_username"] = json!("dave");
    crate::persistence::write_yaml(&path, &shares).expect("the shares");
    let (app, headers) = signed_in(state.path()).await;
    let (status, answer) = post(
        &app,
        &headers,
        "/api/admin/users",
        json!({ "username": "carol", "settings": { "active": true, "group": "default" } }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{answer}");
    let upload = Path::new(&app.settings.upload_dir).join("carol/u1");
    std::fs::create_dir_all(&upload).expect("an upload");
    let (status, _, _) = call_full(&app, "DELETE", "/api/admin/users/carol", &headers, "").await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let sessions = app.sessions.read().expect("the sessions").clone();
    assert!(!sessions.contains_key("s1") && sessions.contains_key("s2"));
    assert!(!upload.exists());
    let kept = app.running.shares.lock().expect("the shares").clone();
    assert!(!kept.contains_key("sh-carol") && kept.contains_key("sh-dave"));
    assert!(
        !state
            .path()
            .join("storage/public_storage_path/sh-carol")
            .exists()
    );
}

/// A container that answers its screenshot with a picture of `width` by `height`, or refuses
/// with 501 where `width` is 0; the requests it saw, their first lines and `Authorization`.
async fn container(
    width: u32,
    height: u32,
) -> (u16, std::sync::Arc<std::sync::Mutex<Vec<(String, String)>>>) {
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("a port");
    let port = listener.local_addr().expect("an address").port();
    let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let kept = seen.clone();
    let mut png = Vec::new();
    if width > 0 {
        image::RgbImage::from_pixel(width, height, image::Rgb([40, 80, 120]))
            .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .expect("a picture");
    }
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let mut request = vec![0u8; 8192];
            let read = stream.read(&mut request).await.unwrap_or_default();
            let text = String::from_utf8_lossy(&request[..read]).into_owned();
            let line = text.lines().next().unwrap_or_default().to_owned();
            let auth = text
                .lines()
                .find_map(|line| {
                    line.strip_prefix("authorization: ")
                        .or_else(|| line.strip_prefix("Authorization: "))
                })
                .unwrap_or_default()
                .to_owned();
            kept.lock().expect("seen").push((line, auth));
            let head = if png.is_empty() {
                "HTTP/1.1 501 Not Implemented\r\ncontent-length: 0\r\nconnection: close\r\n\r\n"
                    .to_owned()
            } else {
                format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: image/png\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                    png.len()
                )
            };
            let _ = stream.write_all(head.as_bytes()).await;
            let _ = stream.write_all(&png).await;
        }
    });
    (port, seen)
}

#[tokio::test]
async fn a_thumbnail_is_the_shrunk_screenshot_asked_with_the_sessions_credentials() {
    let (port, seen) = container(1600, 900).await;
    let state = tempfile::tempdir().expect("a directory");
    seed_sessions(
        state.path(),
        &json!({ SID: {
            "username": "admin", "ip": "127.0.0.1", "port": port, "custom_user": "u", "password": "p",
            "master_token": "m", "controller_token": "c",
        } }),
    );
    let (app, headers) = signed_in(state.path()).await;
    let path = format!("/api/sessions/{SID}/screenshot");
    let (status, _, first) = call_full(&app, "GET", &path, &headers, "").await;
    assert_eq!(status, StatusCode::OK, "{first}");
    assert!(
        first["image"]
            .as_str()
            .is_some_and(|image| image.starts_with("data:image/jpeg;base64,"))
    );
    assert_eq!(
        (first["width"].as_u64(), first["height"].as_u64()),
        (Some(640), Some(360))
    );
    {
        let seen = seen.lock().expect("seen");
        // In a room the basic login owns the Authorization header, so the controller token rides the query.
        assert_eq!(
            seen[0].0,
            format!("GET /{SID}/api/screenshot?token=c HTTP/1.1")
        );
        assert!(seen[0].1.starts_with("Basic "));
    }
    let (_, _, again) = call_full(&app, "GET", &path, &headers, "").await;
    assert_eq!(
        again, first,
        "within the fresh window every page gets the same capture"
    );
    let (_, _, fresh) = call_full(&app, "GET", &format!("{path}?fresh=true"), &headers, "").await;
    assert_eq!(fresh["width"], 640);
    assert_eq!(seen.lock().expect("seen").len(), 2);
    // Past the fresh window a page is shown a new capture.
    age_screenshot(&app, 5.0).await;
    call_full(&app, "GET", &path, &headers, "").await;
    assert_eq!(seen.lock().expect("seen").len(), 3);
    // Outside a room the basic login is the only credential; without one, the master token is the
    // bearer.
    sessions_of(&app)[SID]
        .as_object_mut()
        .expect("a session")
        .remove("master_token");
    app.running
        .screenshots
        .lock()
        .expect("the captures")
        .clear();
    call_full(&app, "GET", &path, &headers, "").await;
    {
        let seen = seen.lock().expect("seen");
        assert_eq!(seen[3].0, format!("GET /{SID}/api/screenshot HTTP/1.1"));
        assert!(seen[3].1.starts_with("Basic "));
    }
    {
        let mut sessions = sessions_of(&app);
        sessions[SID]["custom_user"] = json!("");
        sessions[SID]["master_token"] = json!("m");
    }
    app.running
        .screenshots
        .lock()
        .expect("the captures")
        .clear();
    call_full(&app, "GET", &path, &headers, "").await;
    let seen = seen.lock().expect("seen");
    assert_eq!(seen[4].0, format!("GET /{SID}/api/screenshot HTTP/1.1"));
    assert_eq!(seen[4].1, "Bearer m");
}

/// Make the kept capture of [`SID`] `seconds` older.
async fn age_screenshot(app: &Shared, seconds: f64) {
    let kept = app.running.screenshots.lock().expect("the captures")[SID].clone();
    if let Some((taken, _)) = kept.lock().await.as_mut() {
        *taken -= seconds;
    }
}

#[tokio::test]
async fn a_container_without_screenshots_is_left_alone_for_a_while() {
    let (port, seen) = container(0, 0).await;
    let state = tempfile::tempdir().expect("a directory");
    seed_sessions(
        state.path(),
        &json!({ SID: { "username": "admin", "ip": "127.0.0.1", "port": port, "custom_user": "u", "password": "p" } }),
    );
    let (app, headers) = signed_in(state.path()).await;
    let path = format!("/api/sessions/{SID}/screenshot");
    for _ in 0..2 {
        let (status, _, answer) = call_full(&app, "GET", &path, &headers, "").await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(
            answer["detail"],
            "The session has no screenshot to show yet."
        );
    }
    assert_eq!(seen.lock().expect("seen").len(), 1);
    // What is kept for a session that ended goes with it, at the next ask of any session's.
    let session = sessions_of(&app).remove(SID).expect("the session");
    let other = SID.replace("3487", "9999");
    sessions_of(&app).insert(other.clone(), session.clone());
    call_full(
        &app,
        "GET",
        &format!("/api/sessions/{other}/screenshot"),
        &headers,
        "",
    )
    .await;
    assert!(
        !app.running
            .screenshots
            .lock()
            .expect("the captures")
            .contains_key(SID)
    );
    let (port, _) = container(320, 200).await;
    let mut session = session;
    session["port"] = json!(port);
    sessions_of(&app).insert(SID.into(), session);
    let (status, _, shown) = call_full(&app, "GET", &path, &headers, "").await;
    assert_eq!((status, &shown["width"]), (StatusCode::OK, &json!(320)));
}

#[tokio::test]
async fn only_the_owner_is_shown_a_sessions_thumbnail() {
    let (port, _) = container(800, 600).await;
    let other = SID.replace("3487", "9999");
    let state = tempfile::tempdir().expect("a directory");
    seed_sessions(
        state.path(),
        &json!({
            SID: { "username": "admin", "ip": "127.0.0.1", "port": port, "custom_user": "u", "password": "p" },
            other.clone(): { "username": "alice", "ip": "127.0.0.1", "port": port },
        }),
    );
    let (app, headers) = signed_in(state.path()).await;
    let path = format!("/api/sessions/{SID}/screenshot");
    let (status, _, shown) = call_full(&app, "GET", &path, &headers, "").await;
    assert_eq!((status, &shown["height"]), (StatusCode::OK, &json!(480)));
    let (status, _, _) = call_full(&app, "GET", &format!("{path}?fresh=1"), &headers, "").await;
    assert_eq!(status, StatusCode::OK);
    let (status, _, _) = call_full(
        &app,
        "GET",
        &format!("/api/sessions/{other}/screenshot"),
        &headers,
        "",
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _, _) = call_full(&app, "GET", &path, &[], "").await;
    assert!(
        [StatusCode::BAD_REQUEST, StatusCode::UNAUTHORIZED].contains(&status),
        "{status}"
    );
}

/// A Selkies that lists the pages connected to it: its answer a status, or the list of pages.
async fn listing(
    answer: std::sync::Arc<std::sync::Mutex<Value>>,
) -> (u16, std::sync::Arc<std::sync::Mutex<Vec<(String, String)>>>) {
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("a port");
    let port = listener.local_addr().expect("an address").port();
    let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let kept = seen.clone();
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let mut request = vec![0u8; 8192];
            let read = stream.read(&mut request).await.unwrap_or_default();
            let text = String::from_utf8_lossy(&request[..read]).into_owned();
            let line = text.lines().next().unwrap_or_default().to_owned();
            let auth = text
                .lines()
                .find_map(|line| {
                    line.to_lowercase()
                        .strip_prefix("authorization: ")
                        .map(str::to_owned)
                })
                .unwrap_or_default();
            kept.lock().expect("seen").push((line, auth));
            let given = answer.lock().expect("the answer").clone();
            let (status, body) = match given.as_u64() {
                Some(status) => (status, String::new()),
                None => (200, json!({ "sessions": given }).to_string()),
            };
            let head = format!(
                "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                body.len()
            );
            let _ = stream.write_all(head.as_bytes()).await;
            let _ = stream.write_all(body.as_bytes()).await;
        }
    });
    (port, seen)
}

fn sessions_of(app: &Shared) -> std::sync::RwLockWriteGuard<'_, serde_json::Map<String, Value>> {
    app.sessions.write().expect("the sessions")
}

#[tokio::test]
async fn a_session_is_held_to_its_limits_and_alone_from_the_pass_that_finds_no_page() {
    use super::presence::{alone_seconds, seen_at, watch};
    use crate::quota::{overdue, watched};
    let now = crate::running::now;
    let state = tempfile::tempdir().expect("a directory");
    let app = start_with(state.path(), &[]);
    {
        let mut users = app.users.write().expect("the users");
        let mut timed = serde_json::Map::new();
        timed.insert("session_hours".into(), json!(2));
        timed.insert("session_idle_minutes".into(), json!(10));
        users.write_group("timed", &timed).expect("the group");
        for (name, extra) in [
            ("ann", json!({ "groups": ["timed"] })),
            ("cy", json!({})),
            ("root", json!({ "groups": ["timed"], "admin": true })),
        ] {
            let mut settings = crate::users::default_user_settings();
            settings.extend(extra.as_object().cloned().unwrap_or_default());
            users.create_user(name, None, &settings).expect("a user");
        }
    }
    let shown =
        |limits: Value| json!({ "kiosk": { "instance_id": "c", "template_limits": limits } });
    let session = |username: &str, hours_ago: f64, limits: Value| {
        json!({
            "username": username, "created_at": now() - hours_ago * 3600.0,
            "provider_app_id": "kiosk", "container_registry": shown(limits),
        })
    };
    // A template's hours end a session sooner than its group's, and outlast them.
    sessions_of(&app).insert(
        "short".into(),
        session("ann", 0.5, json!({ "session_hours": 1.0 })),
    );
    sessions_of(&app).insert(
        "long".into(),
        session("ann", 3.0, json!({ "session_hours": 4.0 })),
    );
    seen_at("short", now());
    seen_at("long", now());
    assert!(overdue(&app, alone_seconds).is_empty());
    sessions_of(&app).insert(
        "short".into(),
        session("ann", 1.5, json!({ "session_hours": 1.0 })),
    );
    sessions_of(&app).insert(
        "long".into(),
        session("ann", 4.5, json!({ "session_hours": 4.0 })),
    );
    assert_eq!(
        overdue(&app, alone_seconds),
        [
            (
                "short".to_owned(),
                "it reached the session length of 1.0 hour(s)".to_owned()
            ),
            (
                "long".to_owned(),
                "it reached the session length of 4.0 hour(s)".to_owned()
            ),
        ]
    );
    sessions_of(&app).clear();
    // A template's idle minutes alone have a session of a user with no limit watched and ended.
    sessions_of(&app).insert(
        "cy".into(),
        session("cy", 0.0, json!({ "session_idle_minutes": 5.0 })),
    );
    assert_eq!(watched(&app), ["cy"]);
    seen_at("cy", now() - 4.0 * 60.0);
    assert!(overdue(&app, alone_seconds).is_empty());
    seen_at("cy", now() - 6.0 * 60.0);
    assert_eq!(
        overdue(&app, alone_seconds),
        [(
            "cy".to_owned(),
            "nobody was connected to it for 5.0 minute(s)".to_owned()
        )]
    );
    sessions_of(&app).clear();
    // An unset template leaves the group's limits; a negative one lifts them; an administrator has none.
    sessions_of(&app).insert("ann".into(), session("ann", 1.5, json!({})));
    sessions_of(&app).insert(
        "lifted".into(),
        session(
            "ann",
            100.0,
            json!({ "session_hours": -1, "session_idle_minutes": -1 }),
        ),
    );
    sessions_of(&app).insert(
        "root".into(),
        session(
            "root",
            5.0,
            json!({ "session_hours": 1.0, "session_idle_minutes": 1.0 }),
        ),
    );
    assert_eq!(watched(&app), ["ann"]);
    seen_at("lifted", now() - 100.0 * 3600.0);
    seen_at("root", now() - 5.0 * 3600.0);
    seen_at("ann", now());
    assert!(overdue(&app, alone_seconds).is_empty());
    seen_at("ann", now() - 11.0 * 60.0);
    assert_eq!(
        overdue(&app, alone_seconds),
        [(
            "ann".to_owned(),
            "nobody was connected to it for 10 minute(s)".to_owned()
        )]
    );
    sessions_of(&app).insert("ann".into(), session("ann", 2.5, json!({})));
    assert_eq!(
        overdue(&app, alone_seconds)[0].1,
        "it reached the session length of 2 hour(s)"
    );
    // A room is held to the limits of the application it shows.
    let mut room = session("ann", 1.5, json!({}));
    room["container_registry"]["short"] =
        json!({ "instance_id": "d", "template_limits": { "session_hours": 1.0 } });
    sessions_of(&app).clear();
    sessions_of(&app).insert("room".into(), room.clone());
    seen_at("room", now());
    assert!(overdue(&app, alone_seconds).is_empty());
    room["provider_app_id"] = json!("short");
    sessions_of(&app).insert("room".into(), room);
    assert_eq!(
        overdue(&app, alone_seconds),
        [(
            "room".to_owned(),
            "it reached the session length of 1.0 hour(s)".to_owned()
        )]
    );
    sessions_of(&app).clear();

    // Presence: a page connected, then none; a container that does not say counts as connected.
    let answer = std::sync::Arc::new(std::sync::Mutex::new(
        json!([{ "id": "1", "role": "controller" }]),
    ));
    let (port, seen) = listing(answer.clone()).await;
    let quiet = std::sync::Arc::new(std::sync::Mutex::new(json!(404)));
    let (silent, _) = listing(quiet.clone()).await;
    sessions_of(&app).insert(
        "s".into(),
        json!({ "ip": "127.0.0.1", "port": port, "custom_user": "u", "password": "p", "username": "ann", "created_at": now() }),
    );
    let ids = ["s".to_owned()];
    watch(&app, &ids).await;
    {
        let seen = seen.lock().expect("seen");
        assert_eq!(seen[0].0, "GET /s/api/sessions HTTP/1.1");
        assert!(seen[0].1.starts_with("basic "));
    }
    seen_at("s", now() - 600.0);
    watch(&app, &ids).await;
    assert!(alone_seconds("s") < 5.0);
    *answer.lock().expect("the answer") = json!([]);
    seen_at("s", now() - 600.0);
    watch(&app, &ids).await;
    assert!(alone_seconds("s") >= 600.0);
    watch(&app, &[]).await;
    assert!(alone_seconds("s") == 0.0);
    sessions_of(&app).insert(
        "s".into(),
        json!({
            "ip": "127.0.0.1", "port": port, "username": "ann",
            "container_registry": {
                "a": { "ip": "127.0.0.1", "port": silent },
                "b": { "ip": "127.0.0.1", "port": port },
            },
        }),
    );
    watch(&app, &ids).await;
    seen_at("s", now() - 600.0);
    watch(&app, &ids).await;
    assert!(
        alone_seconds("s") < 5.0,
        "a container that does not say counts as connected"
    );
    *quiet.lock().expect("the answer") = json!([]);
    seen_at("s", now() - 600.0);
    watch(&app, &ids).await;
    assert!(alone_seconds("s") >= 600.0);
}

/// A server syncing shared files through its own store, which holds two of alice's files, and
/// where alice's shared files are.
fn shared_files(state: &Path, own: &[(&str, &str)]) -> (Shared, std::path::PathBuf) {
    let mut settings = own.to_vec();
    settings.push(("files_sync", "on"));
    let app = start_with(state, &settings);
    crate::store::put(&app, "files/alice/report.pdf", b"report", None, false).expect("put");
    crate::store::put(&app, "files/alice/notes/todo.txt", b"todo", None, false).expect("put");
    let root = state.join("storage/alice/_sealskin_shared_files");
    (app, root)
}

fn partials(root: &Path) -> usize {
    std::fs::read_dir(root)
        .map(|entries| {
            entries
                .filter_map(Result::ok)
                .filter(|entry| entry.file_name().to_string_lossy().contains(".partial-"))
                .count()
        })
        .unwrap_or_default()
}

#[tokio::test]
async fn one_shared_file_is_fetched_on_its_own_and_a_pull_brings_the_rest() {
    use crate::filesync::{pull, pull_file};
    let state = tempfile::tempdir().expect("a directory");
    let (app, root) = shared_files(state.path(), &[]);
    assert!(pull_file(&app, "alice", &root, "report.pdf").await);
    assert_eq!(
        std::fs::read(root.join("report.pdf")).expect("read"),
        b"report"
    );
    assert!(!root.join("notes/todo.txt").exists());
    assert_eq!(partials(&root), 0);
    assert!(!pull_file(&app, "alice", &root, "missing.txt").await);
    assert!(!pull_file(&app, "alice", &root, "../../etc/passwd").await);
    pull(&app, "alice", &root).await;
    assert_eq!(
        std::fs::read(root.join("notes/todo.txt")).expect("read"),
        b"todo"
    );
    // A file current here is not fetched again, and a changed one is.
    crate::store::put(&app, "files/alice/report.pdf", b"report v2", None, false).expect("put");
    assert!(pull_file(&app, "alice", &root, "report.pdf").await);
    assert_eq!(
        std::fs::read(root.join("report.pdf")).expect("read"),
        b"report v2"
    );
    // Off with one node, a launch looks at the disk alone.
    let lone = tempfile::tempdir().expect("a directory");
    let (app, root) = shared_files(lone.path(), &[("files_sync", "auto")]);
    assert!(!crate::filesync::enabled(&app));
    assert!(!pull_file(&app, "alice", &root, "report.pdf").await);
}

#[tokio::test]
async fn a_node_that_lost_its_manifest_keeps_beside_the_store_only_what_differs() {
    use crate::filesync::{pull, sync};
    let state = tempfile::tempdir().expect("a directory");
    let (app, root) = shared_files(state.path(), &[]);
    pull(&app, "alice", &root).await;
    let manifest = Path::new(&app.settings.node_state_path).join("files/alice.yml");
    std::fs::remove_file(&manifest).expect("removed");
    // As long as the store's, and not the same.
    std::fs::write(root.join("notes/todo.txt"), b"done").expect("written");
    let before = std::fs::metadata(root.join("report.pdf")).expect("there");
    sync(&app, "alice", &root).await;
    let names = |directory: &Path| {
        let mut names: Vec<String> = std::fs::read_dir(directory)
            .expect("a directory")
            .filter_map(Result::ok)
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    };
    assert_eq!(names(&root), ["notes", "report.pdf"]);
    let kept = format!("todo.txt.conflict-{}", app.node_id);
    assert_eq!(names(&root.join("notes")), ["todo.txt", kept.as_str()]);
    assert_eq!(
        std::fs::read(root.join("notes").join(&kept)).expect("read"),
        b"done"
    );
    use std::os::unix::fs::MetadataExt as _;
    let after = std::fs::metadata(root.join("report.pdf")).expect("there");
    assert_eq!(before.ino(), after.ino(), "not written again");
    let known = crate::persistence::read_yaml(&manifest).expect("read");
    assert_eq!(known["report.pdf"]["size"], 6);
}

#[tokio::test]
async fn a_file_another_node_sends_while_this_one_syncs_keeps_both_versions() {
    let state = tempfile::tempdir().expect("a directory");
    let (app, root) = shared_files(state.path(), &[]);
    std::fs::create_dir_all(&root).expect("a directory");
    let (first, last) = ("files/alice/a000", "files/alice/z");
    let mut ahead = false;
    for round in 0..20 {
        // Sent in the order of their names, so the last is still to go once the first is there.
        for at in 0..200 {
            std::fs::write(root.join(format!("a{at:03}")), format!("{round}")).expect("written");
        }
        std::fs::write(root.join("z"), format!("here {round}")).expect("written");
        let before = crate::store::list(&app, first);
        let known = crate::store::list(&app, last);
        let theirs = async {
            while crate::store::list(&app, first) == before {
                tokio::task::yield_now().await;
            }
            let tag = known.get(last).and_then(Value::as_str);
            crate::store::put(&app, last, b"there", tag, tag.is_none()).is_ok()
        };
        let sent = crate::filesync::sync(&app, "alice", &root);
        ahead = tokio::join!(sent, theirs).1;
        if ahead {
            let kept = root.join(format!("z.conflict-{}", app.node_id));
            assert_eq!(std::fs::read(root.join("z")).expect("read"), b"there");
            assert_eq!(
                std::fs::read_to_string(kept).expect("kept"),
                format!("here {round}")
            );
            break;
        }
    }
    assert!(ahead, "the other node was never first");
}

#[tokio::test]
async fn shared_files_are_sealed_under_a_key_of_the_users_own_and_shredded_with_the_user() {
    use crate::filecrypt::{self, MAGIC};
    use crate::filesync::{forget, pull, sync};
    let store_key = "a-long-random-string-every-node-holds";
    let state = tempfile::tempdir().expect("a directory");
    let (app, root) = shared_files(state.path(), &[("store_key", store_key)]);
    std::fs::create_dir_all(&root).expect("a directory");
    std::fs::write(root.join("secret.txt"), b"the content").expect("written");
    sync(&app, "alice", &root).await;
    let (sealed, _) = crate::store::get(&app, "files/alice/secret.txt")
        .expect("read")
        .expect("sent");
    assert!(sealed.starts_with(MAGIC));
    assert!(!sealed.windows(11).any(|window| window == b"the content"));
    let cluster = app.settings.cluster_path.clone();
    let wrapped = crate::persistence::read_yaml(&Path::new(&cluster).join("file_keys/alice.yml"))
        .expect("read");
    assert_eq!(wrapped["key_id"], filecrypt::key_id(store_key));
    assert_ne!(
        filecrypt::user_key(store_key, &cluster, "alice").expect("a key"),
        filecrypt::user_key(store_key, &cluster, "bob").expect("a key")
    );
    // Another node (its own manifest) reads them, and a file sent before the key was set as it is.
    let manifest = Path::new(&app.settings.node_state_path).join("files/alice.yml");
    std::fs::remove_file(&manifest).expect("removed");
    let elsewhere = state.path().join("other/_sealskin_shared_files");
    pull(&app, "alice", &elsewhere).await;
    assert_eq!(
        std::fs::read(elsewhere.join("secret.txt")).expect("read"),
        b"the content"
    );
    assert_eq!(
        std::fs::read(elsewhere.join("report.pdf")).expect("read"),
        b"report"
    );
    // Under another cluster key the sealed file is left alone on both sides.
    let other = tempfile::tempdir().expect("a directory");
    let (third, third_root) = shared_files(other.path(), &[("store_key", "another-key")]);
    crate::store::put(&third, "files/alice/secret.txt", &sealed, None, false).expect("put");
    crate::persistence::write_yaml(
        &Path::new(&third.settings.cluster_path).join("file_keys/alice.yml"),
        &wrapped,
    )
    .expect("written");
    filecrypt::reset();
    pull(&third, "alice", &third_root).await;
    assert!(!third_root.join("secret.txt").exists());
    assert_eq!(
        std::fs::read(third_root.join("report.pdf")).expect("read"),
        b"report"
    );
    filecrypt::reset();
    let (forgotten, name) = (app.clone(), "alice");
    tokio::task::spawn_blocking(move || forget(&forgotten, name))
        .await
        .expect("joined")
        .expect("forgotten");
    assert!(crate::store::list(&app, "files/alice/").is_empty());
    assert!(
        crate::persistence::read_yaml(&Path::new(&cluster).join("file_keys/alice.yml"))
            .expect("read")
            .is_null()
    );
}

#[tokio::test]
async fn a_pull_never_writes_through_a_link_a_session_left_in_the_shared_files() {
    use crate::filesync::{pull, pull_file, sync};
    use std::os::unix::fs::symlink;
    let state = tempfile::tempdir().expect("a directory");
    crate::logging::captured::start();
    let (app, root) = shared_files(state.path(), &[]);
    let outside = state.path().join("outside");
    std::fs::create_dir_all(&outside).expect("a directory");
    std::fs::create_dir_all(&root).expect("a directory");
    symlink(&outside, root.join("link")).expect("a link");
    symlink(outside.join("target.txt"), root.join("linked.txt")).expect("a link");
    let planted = format!("planted.txt.partial-{}", app.node_id);
    symlink(outside.join("partial.txt"), root.join(planted)).expect("a link");
    for (key, data) in [
        ("files/alice/link/planted.txt", &b"owned"[..]),
        ("files/alice/linked.txt", b"owned"),
        ("files/alice/planted.txt", b"fine"),
    ] {
        crate::store::put(&app, key, data, None, false).expect("put");
    }
    pull(&app, "alice", &root).await;
    let empty = |path: &Path| std::fs::read_dir(path).expect("listed").next().is_none();
    assert!(empty(&outside));
    assert!(root.join("linked.txt").is_symlink());
    assert_eq!(
        std::fs::read(root.join("planted.txt")).expect("read"),
        b"fine"
    );
    let warned = crate::logging::captured::containing("were not placed")
        .iter()
        .filter(|line| line.contains("link/planted.txt"))
        .count();
    assert_eq!(warned, 1);
    assert!(!pull_file(&app, "alice", &root, "link/planted.txt").await);
    assert!(!pull_file(&app, "alice", &root, "linked.txt").await);
    assert!(empty(&outside));
    // What the directory holds is still sent, links aside.
    sync(&app, "alice", &root).await;
    let listed = crate::store::list(&app, "files/alice/");
    assert!(listed.contains_key("files/alice/planted.txt"));
    assert!(listed.contains_key("files/alice/linked.txt"));
}

#[tokio::test]
async fn only_a_session_alone_past_its_users_limit_is_overdue() {
    use super::presence::{alone_seconds, seen_at};
    use crate::quota::{overdue, watched};
    let now = crate::running::now;
    let state = tempfile::tempdir().expect("a directory");
    let app = start_with(state.path(), &[]);
    {
        let mut users = app.users.write().expect("the users");
        for (name, extra) in [
            ("ann", json!({ "session_idle_minutes": 5 })),
            ("bob", json!({ "session_idle_minutes": -1 })),
            ("root", json!({ "session_idle_minutes": 5, "admin": true })),
        ] {
            let mut settings = crate::users::default_user_settings();
            settings.extend(extra.as_object().cloned().unwrap_or_default());
            users.create_user(name, None, &settings).expect("a user");
        }
    }
    for name in ["ann", "bob", "root"] {
        sessions_of(&app).insert(
            format!("limit-{name}"),
            json!({ "ip": "10.0.0.1", "port": 3000, "custom_user": "u", "password": "p", "username": name, "created_at": now() }),
        );
    }
    assert_eq!(watched(&app), ["limit-ann"]);
    seen_at("limit-ann", now() - 200.0);
    assert!(overdue(&app, alone_seconds).is_empty());
    seen_at("limit-ann", now() - 400.0);
    assert_eq!(
        overdue(&app, alone_seconds),
        [(
            "limit-ann".to_owned(),
            "nobody was connected to it for 5 minute(s)".to_owned()
        )]
    );
}

/// The signed-in user's home `home1` and bob's, as `test_files_swap.py` lays them out: the
/// server, the sign-in's headers, and the two homes.
async fn two_homes(
    state: &Path,
) -> (
    Shared,
    Vec<(&'static str, String)>,
    std::path::PathBuf,
    std::path::PathBuf,
) {
    let (app, headers) = signed_in(state).await;
    let (status, _) = post(
        &app,
        &headers,
        "/api/homedirs",
        json!({ "home_name": "home1" }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let storage = Path::new(&app.settings.storage_path);
    let mine = std::fs::read_dir(storage)
        .expect("the storage")
        .filter_map(Result::ok)
        .map(|entry| entry.path().join("home1"))
        .find(|home| home.is_dir())
        .expect("the home");
    let bob = storage.join("bob/home1");
    for root in [&mine, &bob] {
        std::fs::create_dir_all(root.join("d")).expect("a home");
    }
    for (path, text) in [
        (mine.join("a.txt"), "alice's"),
        (mine.join("d/f.txt"), "alice's"),
        (bob.join("secret.txt"), "bob's secret"),
        (bob.join("d/f.txt"), "bob's file"),
        (bob.join("d/bob-only.txt"), "bob's file"),
    ] {
        std::fs::write(path, text).expect("a file");
    }
    std::fs::create_dir_all(&app.settings.public_storage_path).expect("public storage");
    (app, headers, mine, bob)
}

/// Once `path` is validated, move it, or the directory `up` levels above it, aside and put a
/// link to `target` in its place, as a session's user can.
fn swap_after_validation(path: &Path, target: &Path, up: usize) {
    let path = std::fs::canonicalize(path).expect("a path");
    super::files::SWAPS
        .lock()
        .expect("the swaps")
        .push((path, up, target.to_owned()));
}

#[tokio::test]
async fn a_download_reads_no_other_users_file() {
    let state = tempfile::tempdir().expect("a directory");
    let (app, headers, mine, bob) = two_homes(state.path()).await;
    swap_after_validation(&mine.join("a.txt"), &bob.join("secret.txt"), 0);
    let (status, _, answer) = call_full(
        &app,
        "GET",
        "/api/files/download/chunk/home1?path=/a.txt&chunk_index=0",
        &headers,
        "",
    )
    .await;
    assert!(!status.is_success(), "{status} {answer}");
}

#[tokio::test]
async fn a_public_share_publishes_no_other_users_file() {
    let state = tempfile::tempdir().expect("a directory");
    let (app, headers, mine, bob) = two_homes(state.path()).await;
    swap_after_validation(&mine.join("a.txt"), &bob.join("secret.txt"), 0);
    let (status, answer) = post(
        &app,
        &headers,
        "/api/files/share",
        json!({ "home_dir": "home1", "path": "/a.txt" }),
    )
    .await;
    assert!(!status.is_success(), "{status} {answer}");
    for entry in std::fs::read_dir(&app.settings.public_storage_path).expect("listed") {
        let path = entry.expect("an entry").path();
        assert_ne!(
            std::fs::read(&path).ok().as_deref(),
            Some(&b"bob's secret"[..])
        );
    }
}

#[tokio::test]
async fn an_upload_writes_nothing_into_another_users_storage() {
    let state = tempfile::tempdir().expect("a directory");
    let (app, headers, mine, bob) = two_homes(state.path()).await;
    swap_after_validation(&mine.join("d"), &bob.join("d"), 0);
    let upload = start_upload(&app, &headers, 14).await;
    assert_eq!(
        send(&app, &headers, &upload, 0, b"alice's upload").await,
        StatusCode::OK
    );
    let (status, answer) = post(
        &app,
        &headers,
        "/api/files/upload_to_dir/home1",
        json!({ "path": "/d", "filename": "x.txt", "upload_id": upload, "total_chunks": 1 }),
    )
    .await;
    assert!(!status.is_success(), "{status} {answer}");
    assert!(!bob.join("d/x.txt").exists());
}

#[tokio::test]
async fn a_download_through_a_swapped_directory_reads_no_other_users_file() {
    let state = tempfile::tempdir().expect("a directory");
    let (app, headers, mine, bob) = two_homes(state.path()).await;
    swap_after_validation(&mine.join("d/f.txt"), &bob.join("d"), 1);
    let (status, _, answer) = call_full(
        &app,
        "GET",
        "/api/files/download/chunk/home1?path=/d/f.txt&chunk_index=0",
        &headers,
        "",
    )
    .await;
    assert!(!status.is_success(), "{status} {answer}");
}

#[tokio::test]
async fn a_delete_removes_nothing_of_another_users() {
    let state = tempfile::tempdir().expect("a directory");
    let (app, headers, mine, bob) = two_homes(state.path()).await;
    swap_after_validation(&mine.join("d/f.txt"), &bob.join("d"), 1);
    let (_, started) = post(
        &app,
        &headers,
        "/api/files/delete/home1",
        json!({ "paths": ["/d/f.txt"] }),
    )
    .await;
    let task = started["task_id"].as_str().expect("a task").to_owned();
    for _ in 0..50 {
        let (_, _, answer) = call_full(
            &app,
            "GET",
            &format!("/api/files/delete_status/{task}"),
            &headers,
            "",
        )
        .await;
        if answer["status"] != "pending" && answer["status"] != "running" {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert!(bob.join("d/f.txt").exists());
}

#[tokio::test]
async fn a_new_folder_lands_in_no_other_users_tree() {
    let state = tempfile::tempdir().expect("a directory");
    let (app, headers, mine, bob) = two_homes(state.path()).await;
    swap_after_validation(&mine.join("d"), &bob.join("d"), 0);
    let (status, answer) = post(
        &app,
        &headers,
        "/api/files/create_folder/home1",
        json!({ "path": "/d", "folder_name": "new" }),
    )
    .await;
    assert!(!status.is_success(), "{status} {answer}");
    assert!(!bob.join("d/new").exists());
}

#[tokio::test]
async fn a_listing_shows_nothing_of_another_users() {
    let state = tempfile::tempdir().expect("a directory");
    let (app, headers, mine, bob) = two_homes(state.path()).await;
    swap_after_validation(&mine.join("d"), &bob.join("d"), 0);
    let (status, _, listed) =
        call_full(&app, "GET", "/api/files/list/home1?path=/d", &headers, "").await;
    let names: Vec<&str> = if status == StatusCode::OK {
        listed["items"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|item| item["name"].as_str())
            .collect()
    } else {
        Vec::new()
    };
    assert!(!names.contains(&"bob-only.txt"), "{listed}");
}

fn signed_in_as(app: &Shared, username: &str) -> crate::api::SignedIn {
    crate::api::SignedIn {
        username: username.into(),
        is_admin: false,
        held: false,
        effective: app
            .users
            .read()
            .expect("the users")
            .effective_settings(username, None),
        groups: Vec::new(),
        provider_groups: Vec::new(),
        via: "key".into(),
        expires: None,
        sid: None,
        key_id: None,
        forwarded: false,
    }
}

#[tokio::test]
async fn a_running_session_takes_an_address_only_from_its_owner_and_only_a_web_one() {
    use crate::docker::stand_in::{self, Reply};
    let state = tempfile::tempdir().expect("a directory");
    let app = start_with(state.path(), &[("default_provider", "docker")]);
    let Value::Object(record) = json!({
        "id": "ff", "source": "Test Store", "source_app_id": "firefox", "app_template": "Default",
        "users": ["all"], "groups": [], "auto_update": true, "home_directories": true, "is_meta_app": false,
        "overrides": { "name": "Firefox", "logo": "", "url": "", "provider": "docker", "provider_config": {
            "image": "x", "port": 3000, "nvidia_support": false, "dri3_support": true, "type": "browser",
            "url_support": true, "open_support": false, "extensions": [],
        } },
    }) else {
        unreachable!("an object literal")
    };
    assert!(app.catalog.write().await.set_record(record).is_some());
    sessions_of(&app).insert(
        "s1".into(),
        json!({ "username": "alice", "provider_app_id": "ff", "instance_id": "c1", "app_name": "Firefox" }),
    );
    sessions_of(&app).insert(
        "s2".into(),
        json!({ "username": "alice", "provider_app_id": "gone", "instance_id": "c2" }),
    );
    // An engine whose session opens an address unless it names `refused`.
    let engine = stand_in::start(stand_in::Engine {
        on_call: Some(Box::new(|call| {
            match (call.method.as_str(), call.path.as_str()) {
                ("GET", "/version") => None,
                ("POST", "/containers/c1/exec") => {
                    let refused = call.body.as_ref().is_some_and(|body| {
                        body["Cmd"]
                            .as_array()
                            .and_then(|command| command.last())
                            .and_then(Value::as_str)
                            .is_some_and(|url| url.contains("refused"))
                    });
                    Some(Reply::Json(
                        201,
                        json!({ "Id": if refused { "refused" } else { "opened" } }),
                    ))
                }
                ("GET", "/exec/refused/json") => Some(Reply::Json(200, json!({ "ExitCode": 1 }))),
                ("GET", "/exec/opened/json") => Some(Reply::Json(200, json!({ "ExitCode": 0 }))),
                ("POST", _) => Some(Reply::Text(200, String::new())),
                _ => Some(Reply::Json(200, json!({ "Id": "c1" }))),
            }
        })),
        ..stand_in::Engine::default()
    })
    .await;
    let (alice, bob) = (signed_in_as(&app, "alice"), signed_in_as(&app, "bob"));
    let open = |session: &str, url: &str, user: &crate::api::SignedIn| {
        let Value::Object(body) = json!({ "url": url }) else {
            unreachable!("an object literal")
        };
        super::own::open_url(
            axum::extract::State(app.clone()),
            user.clone(),
            axum::extract::Path(session.to_owned()),
            crate::api::Document(body),
        )
    };
    let opened = open("s1", "http://wiki.lan/a?b=c", &alice)
        .await
        .expect("opened");
    assert_eq!(opened.status(), StatusCode::OK);
    assert_eq!(
        sessions_of(&app)["s1"]["launch_context"],
        json!({ "type": "url", "value": "http://wiki.lan/a?b=c" })
    );
    for (session, url, user, code) in [
        ("s1", "http://wiki.lan/", &bob, 404),
        ("nope", "http://wiki.lan/", &alice, 404),
        ("s1", "--remote-debugging-port=9222", &alice, 422),
        ("s1", "javascript:alert(1)", &alice, 422),
        ("s1", "http://a b", &alice, 422),
        ("s2", "http://wiki.lan/", &alice, 409),
        ("s1", "http://refused.lan/", &alice, 409),
    ] {
        let refused = open(session, url, user).await.expect_err("refused");
        assert_eq!(refused.status.as_u16(), code, "{session} {url}");
    }
    let handed = || -> Vec<Value> {
        engine
            .held()
            .calls
            .iter()
            .filter(|call| call.method == "POST" && call.path == "/containers/c1/exec")
            .filter_map(|call| call.body.clone())
            .collect()
    };
    assert_eq!(handed().len(), 2);
    assert_eq!(
        handed()[0]["Cmd"]
            .as_array()
            .and_then(|command| command.last()),
        Some(&json!("http://wiki.lan/a?b=c"))
    );
    // The address travels as an argument of its own, never inside the script's text.
    let forged = r#"http://x/";touch /tmp/p;""#;
    crate::provider::open_url("c1", forged)
        .await
        .expect("handed");
    let command = &handed()[2]["Cmd"];
    assert_eq!(
        (
            &command[0],
            &command[1],
            command.as_array().and_then(|cmd| cmd.last())
        ),
        (&json!("bash"), &json!("-c"), Some(&json!(forged)))
    );
    assert!(!command[2].as_str().unwrap_or_default().contains("touch"));
}

/// The engine stand-in, its containers this server made `listed`, each `(id, running, created)`,
/// with what each of `mounts` has mounted; answering 500 to everything where `listed` is none.
async fn reconciling(
    listed: Option<Vec<(&'static str, bool, String)>>,
    mounts: Map<String, Value>,
) -> crate::docker::stand_in::Running {
    use crate::docker::stand_in::{self, Reply};
    let on_call = move |call: &stand_in::Call| {
        let Some(listed) = &listed else {
            return Some(Reply::Json(
                500,
                json!({ "message": "backend unreachable" }),
            ));
        };
        if matches!(call.path.as_str(), "/version" | "/_ping") {
            return None;
        }
        if call.path == "/containers/json" {
            if call.query.contains("sealskin-vpn") {
                return Some(Reply::Json(200, json!([])));
            }
            let ids: Vec<Value> = listed
                .iter()
                .map(|(id, _, _)| json!({ "Id": id }))
                .collect();
            return Some(Reply::Json(200, Value::Array(ids)));
        }
        let id = call
            .path
            .trim_start_matches("/containers/")
            .split('/')
            .next()
            .unwrap_or_default();
        Some(
            match (
                call.method.as_str(),
                listed.iter().find(|(known, _, _)| *known == id),
            ) {
                ("GET", Some((_, running, created))) => Reply::Json(
                    200,
                    json!({ "Id": id, "Created": created, "State": { "Status": if *running { "running" } else { "exited" } }, "Mounts": mounts.get(id).cloned().unwrap_or(Value::Null) }),
                ),
                ("GET", None) => Reply::Json(404, json!({ "message": "No such container" })),
                _ => Reply::Text(204, String::new()),
            },
        )
    };
    stand_in::start(stand_in::Engine {
        on_call: Some(Box::new(on_call)),
        ..stand_in::Engine::default()
    })
    .await
}

/// The containers the engine was asked to stop: a running one stops, as it goes once stopped,
/// and one that ended is removed.
fn stopped(engine: &crate::docker::stand_in::Running) -> Vec<String> {
    engine
        .held()
        .calls
        .iter()
        .filter(|call| {
            call.method == "DELETE" || (call.method == "POST" && call.path.ends_with("/stop"))
        })
        .map(|call| {
            call.path
                .trim_start_matches("/containers/")
                .split('/')
                .next()
                .unwrap_or_default()
                .to_owned()
        })
        .collect()
}

#[tokio::test]
async fn ended_sessions_stop_and_orphans_go() {
    let state = tempfile::tempdir().expect("a directory");
    let app = start_with(state.path(), &[("default_provider", "docker")]);
    let ephemeral = Path::new(&app.settings.storage_path)
        .join("sealskin_ephemeral")
        .join("0f000000-0000-4000-8000-000000000001");
    std::fs::create_dir_all(&ephemeral).expect("a cleanroom home");
    sessions_of(&app).insert(
        "live".into(),
        json!({ "instance_id": "a", "container_registry": { "app1": { "instance_id": "a" }, "app2": { "instance_id": "b" } } }),
    );
    sessions_of(&app).insert(
        "dead".into(),
        json!({ "instance_id": "c", "provider_app_id": "app1", "container_registry": { "app1": { "instance_id": "c" } },
            "host_mount_path": ephemeral.to_string_lossy() }),
    );
    // Of launches a server that ended left behind, and of one another server may have there.
    let [strays, young, others] = ["stray", "starting", "other"].map(|name| {
        let path = Path::new(&app.settings.storage_path)
            .join("sealskin_ephemeral")
            .join(name);
        std::fs::create_dir_all(path.join("Desktop")).expect("a cleanroom home");
        path
    });
    let mounted =
        |path: &Path| json!([{ "Source": path }, { "Source": app.settings.storage_path }]);
    let mounts = Map::from_iter([
        ("stray".to_owned(), mounted(&strays)),
        ("starting".to_owned(), mounted(&young)),
    ]);
    let old = "2020-01-01T00:00:00Z".to_owned();
    let listed = vec![
        ("a", true, old.clone()),
        ("b", false, old.clone()),
        ("c", false, old.clone()),
        ("stray", true, old),
        ("starting", true, jiff::Timestamp::now().to_string()),
    ];
    let engine = reconciling(Some(listed), mounts).await;
    super::reconcile_sessions(&app).await;
    let kept: Vec<String> = sessions_of(&app).keys().cloned().collect();
    assert_eq!(kept, ["live"]);
    assert_eq!(
        sessions_of(&app)["live"]["container_registry"],
        json!({ "app1": { "instance_id": "a" } })
    );
    for _ in 0..100 {
        if !ephemeral.exists() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert!(!ephemeral.exists());
    assert_eq!(stopped(&engine), ["c", "stray"]);
    assert!(!strays.exists(), "its storage goes with it");
    assert!(young.exists() && others.exists());
}

#[tokio::test]
async fn backend_outage_changes_nothing() {
    let state = tempfile::tempdir().expect("a directory");
    let app = start_with(state.path(), &[("default_provider", "docker")]);
    sessions_of(&app).insert("s".into(), json!({ "instance_id": "gone" }));
    let engine = reconciling(None, Map::new()).await;
    super::reconcile_sessions(&app).await;
    assert!(sessions_of(&app).contains_key("s"));
    assert!(stopped(&engine).is_empty());
}

#[tokio::test]
async fn a_room_guests_requests_are_resolved_by_their_place() {
    let state = tempfile::tempdir().expect("a directory");
    let root = state.path().join("client");
    std::fs::create_dir_all(&root).expect("a directory");
    std::fs::write(root.join("index.html"), "x").expect("written");
    seed_sessions(
        state.path(),
        &json!({ SID: {
            "access_token": "tok", "ip": "127.0.0.1", "port": 1, "is_collaboration": true, "controller_token": "c",
            "own_origin": false, "custom_user": "u", "password": "p", "viewers": [
                { "token": "in", "username": "A", "admitted": true },
                { "token": "out", "username": "B", "admitted": false },
            ],
        } }),
    );
    let app = start_with(state.path(), &[]);
    let resolve = async |query: &str, socket: bool| {
        let mut headers = proxied(&app, "sealskin.example:8443", None);
        if socket {
            headers.push(("sec-websocket-version", "13".to_owned()));
        }
        let path = format!("/internal/resolve_session/{SID}?{query}");
        let (status, answer, _) = call_full(&app, "GET", &path, &headers, "").await;
        let told = ["x-upstream-host", "x-upstream-auth"].map(|name| answer.contains_key(name));
        assert_eq!(told[0], told[1]);
        (status.as_u16(), told[0])
    };
    for exported in [false, true] {
        if exported {
            app.sessions.write().expect("not poisoned")[SID]["web_root"] = json!(root);
        }
        for (query, seated) in [
            ("token=c", true),
            ("token=in", true),
            ("token=out", false),
            ("access_token=tok&token=out", true),
        ] {
            for socket in [false, true] {
                // The server's own copy of the web client is open to them, and nothing else is.
                let status = if seated || (exported && !socket) {
                    200
                } else {
                    503
                };
                assert_eq!(
                    resolve(query, socket).await,
                    (status, seated),
                    "{query}, a socket: {socket}, exported: {exported}"
                );
            }
        }
    }
}
