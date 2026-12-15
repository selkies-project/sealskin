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
}
