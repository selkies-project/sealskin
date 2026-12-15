// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The routes of sessions, uploads, files, and shares, driven through the router.

use std::path::Path;

use axum::http::StatusCode;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use serde_json::{Value, json};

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
    seed_share(state.path(), "s1", Some("right"), None);
    let app = start_with(state.path(), &[]);
    let (status, headers, _) = call_full(&app, "GET", "/public/s1", &[], "").await;
    assert_eq!(status, StatusCode::OK);
    assert!(headers.get("content-disposition").is_none());
    let (status, _, _) = call_full(&app, "GET", "/public/download/s1", &[], "").await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, location) = try_password(&app, "s1", "right").await;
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
    seed_share(state.path(), "s1", Some("right"), None);
    seed_share(state.path(), "s2", Some("right"), None);
    let app = start_with(state.path(), &[]);
    for _ in 0..super::shares::PASSWORD_ATTEMPTS {
        assert_eq!(
            try_password(&app, "s1", "wrong").await.0,
            StatusCode::UNAUTHORIZED
        );
    }
    assert_eq!(
        try_password(&app, "s1", "right").await.0,
        StatusCode::TOO_MANY_REQUESTS
    );
    assert_eq!(
        try_password(&app, "s2", "right").await.0,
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
        try_password(&app, "s1", "right").await.0,
        StatusCode::SEE_OTHER
    );
}

#[tokio::test]
async fn a_download_token_ends_with_its_share() {
    let state = tempfile::tempdir().expect("a directory");
    seed_share(state.path(), "s1", Some("right"), None);
    let app = start_with(state.path(), &[]);
    let (_, location) = try_password(&app, "s1", "right").await;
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
