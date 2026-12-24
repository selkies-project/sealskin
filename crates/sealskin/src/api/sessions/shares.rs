// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Public shares: a copy of a file of a home directory under `public_storage_path`, kept for its
//! owner to list and remove, and the pages anyone downloads it from, a password asked first
//! where it has one.
//!
//! A password is held as salted scrypt (`scrypt$<salt>$<hash>`, N 2^14, r 8, p 1, 32 bytes) and
//! exchanged for a one-time download address that lasts [`DOWNLOAD_TOKEN_TTL`] seconds; a share
//! takes [`PASSWORD_ATTEMPTS`] wrong ones per [`PASSWORD_WINDOW`], each costing a 16 MiB scrypt.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use axum::Router;
use axum::body::{Bytes, to_bytes};
use axum::extract::{Path as Param, Request, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use serde_json::{Map, Value, json};

use super::super::{Document, HttpError, Shared, SignedIn, answer};
use super::files::{home_base, validated_path};
use super::{may_share, model, text};
use crate::form::{Field, Kind};
use crate::fsutil;
use crate::running::{Running, now};

/// Seconds a download address lasts.
const DOWNLOAD_TOKEN_TTL: f64 = 60.0;
/// Wrong passwords a share takes per window.
pub(super) const PASSWORD_ATTEMPTS: usize = 5;
/// The window, in seconds.
pub(super) const PASSWORD_WINDOW: u64 = 60;
/// The page that asks for a share's password.
const PASSWORD_PAGE: &str = include_str!("../../../assets/public_password.html");

pub(super) fn routes() -> Router<Shared> {
    Router::new()
        .route("/api/files/share", post(create))
        .route("/api/files/shares", get(list))
        .route("/api/files/share/{share_id}", delete(remove))
}

pub(super) fn public_routes() -> Router<Shared> {
    Router::new()
        .route("/public/download/{token}", get(download))
        .route("/public/{share_id}", get(page).post(unlock))
}

/// A password hashed as the Python server's `hash_share_password` hashes it.
pub(super) fn hash_password(password: &str) -> String {
    let salt: [u8; 16] = aws_lc_rs::rand::generate(&aws_lc_rs::rand::SystemRandom::new())
        .expect("the system's random source")
        .expose();
    let digest = scrypt_of(password, &salt).unwrap_or_default();
    format!(
        "scrypt${}${}",
        STANDARD.encode(salt),
        STANDARD.encode(digest)
    )
}

fn scrypt_of(password: &str, salt: &[u8]) -> Option<[u8; 32]> {
    let params = scrypt::Params::new(14, 8, 1).ok()?;
    let mut out = [0u8; 32];
    scrypt::scrypt(password.as_bytes(), salt, &params, &mut out).ok()?;
    Some(out)
}

/// Whether a password is the one a stored `scrypt$salt$hash` holds.
fn verify_password(password: &str, stored: &str) -> bool {
    let Some(rest) = stored.strip_prefix("scrypt$") else {
        return false;
    };
    let Some((salt, hash)) = rest.split_once('$') else {
        return false;
    };
    let decode = |text: &str| {
        let kept: String = text
            .chars()
            .filter(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '+' | '/' | '='))
            .collect();
        super::super::STRICT.decode(kept).ok()
    };
    let (Some(salt), Some(expected)) = (decode(salt), decode(hash)) else {
        return false;
    };
    scrypt_of(password, &salt).is_some_and(|candidate| {
        aws_lc_rs::constant_time::verify_slices_are_equal(&candidate, &expected).is_ok()
    })
}

/// A share as its owner sees it: `PublicShareInfo`.
fn share_info(share_id: &str, metadata: &Map<String, Value>) -> Value {
    json!({
        "share_id": share_id,
        "original_filename": metadata["original_filename"],
        "size_bytes": metadata["size_bytes"],
        "created_at": metadata["created_at"],
        "expiry_timestamp": metadata.get("expiry_timestamp").cloned().unwrap_or(Value::Null),
        "has_password": metadata.get("password_hash").and_then(Value::as_str).is_some_and(|hash| !hash.is_empty()),
        "url": format!("/public/{share_id}"),
    })
}

fn shares_path(app: &Shared) -> PathBuf {
    PathBuf::from(&app.settings.public_shares_metadata_path)
}

/// `POST /api/files/share`: copy a file into public storage and keep a share of it.
async fn create(
    State(app): State<Shared>,
    user: SignedIn,
    Document(body): Document,
) -> Result<Response, HttpError> {
    may_share(&user)?;
    let taken = model(
        "ShareFileRequest",
        &[
            Field::required("home_dir", Kind::Text),
            Field::required("path", Kind::Text),
            Field::optional("password", Kind::Text),
            Field::optional("expiry_hours", Kind::Int),
        ],
        &body,
    )?;
    let username = user.username.clone();
    let home = text(&taken, "home_dir");
    if !super::super::cluster::stays_here(&app, &user)
        && let Some(node) = app
            .cluster
            .node_of_home(&username, home)
            .filter(|node| *node != app.cluster.node_id)
            .and_then(|node| app.cluster.node(&node))
    {
        let node = node.get("name").map(crate::yaml::python_str);
        return Err(HttpError::new(
            StatusCode::CONFLICT,
            &format!(
                "The home directory '{home}' is on node '{}'. A file can be shared only from the node that holds it.",
                node.unwrap_or_default()
            ),
        ));
    }
    let source = validated_path(&app, &username, home, text(&taken, "path"), true)?;
    let not_a_file = || HttpError::new(StatusCode::BAD_REQUEST, "Path does not point to a file.");
    if !source.is_file() {
        return Err(not_a_file());
    }
    let share_id = crate::catalog::random_uuid();
    let base = home_base(&app, &username, home)?;
    let public = PathBuf::from(&app.settings.public_storage_path);
    let target = public.join(&share_id);
    let from = source.clone();
    let published = tokio::task::spawn_blocking(move || -> Result<u64, fsutil::Refusal> {
        let mut builder = std::fs::DirBuilder::new();
        std::os::unix::fs::DirBuilderExt::mode(builder.recursive(true), 0o700);
        builder.create(&public)?;
        // Copied from the object opened and checked inside the home, never from the path again.
        let fd = fsutil::open_within(&base, &from, nix::fcntl::OFlag::O_RDONLY, 0o644)?;
        let mut file = std::fs::File::from(fd);
        let metadata = file.metadata()?;
        if !metadata.is_file() {
            return Err(std::io::Error::from(std::io::ErrorKind::IsADirectory).into());
        }
        let mut out = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&target)?;
        std::io::copy(&mut file, &mut out)?;
        Ok(metadata.len())
    })
    .await
    .map_err(|error| super::super::accounts::internal(&error.to_string()))?;
    let size = match published {
        Ok(size) => size,
        Err(fsutil::Refusal::Outside) => return Err(not_a_file()),
        Err(fsutil::Refusal::Io(error)) => {
            log::error!("Failed to create share for user '{username}': {error}");
            return Err(HttpError::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Failed to create share.",
            ));
        }
    };
    let hours = taken["expiry_hours"].as_i64().filter(|hours| *hours > 0);
    #[expect(
        clippy::cast_precision_loss,
        reason = "Python multiplies the int as a float"
    )]
    let expiry = hours.map(|hours| now() + hours as f64 * 3600.0);
    let password = text(&taken, "password");
    let hash = (!password.is_empty()).then(|| hash_password(password));
    let filename = source
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let record = Running::share_record(&username, &filename, size, hash, expiry);
    let info = share_info(&share_id, &record);
    app.running
        .shares
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .insert(share_id, record);
    app.running.save_shares(&shares_path(&app));
    Ok(answer(StatusCode::OK, &info))
}

/// `GET /api/files/shares`: the caller's shares, the newest first.
async fn list(State(app): State<Shared>, user: SignedIn) -> Result<Response, HttpError> {
    may_share(&user)?;
    let shares = app
        .running
        .shares
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut listed: Vec<Value> = shares
        .iter()
        .filter(|(_, metadata)| metadata["owner_username"].as_str() == Some(&user.username))
        .map(|(share_id, metadata)| share_info(share_id, metadata))
        .collect();
    let created = |value: &Value| value["created_at"].as_f64().unwrap_or_default();
    listed.sort_by(|a, b| created(b).total_cmp(&created(a)));
    Ok(answer(StatusCode::OK, &listed))
}

/// The public copy of a share's file.
fn share_file(app: &Shared, share_id: &str) -> Option<PathBuf> {
    fsutil::safe_join(
        Path::new(&app.settings.public_storage_path),
        &[fsutil::basename(share_id)],
    )
}

/// Remove the public copy of a shared file, logging a failure.
pub(in crate::api) fn remove_share_file(app: &Shared, share_id: &str) {
    let Some(path) = share_file(app, share_id) else {
        log::error!(
            "Refusing to delete share file for invalid id {}",
            crate::users::python_repr(share_id)
        );
        return;
    };
    if path.exists()
        && let Err(error) = std::fs::remove_file(&path)
    {
        log::error!("Error deleting share file for {share_id}: {error}");
    }
}

/// `DELETE /api/files/share/{share_id}`: one of the caller's shares.
async fn remove(
    State(app): State<Shared>,
    user: SignedIn,
    Param(share_id): Param<String>,
) -> Result<Response, HttpError> {
    may_share(&user)?;
    let denied = |status| HttpError::new(status, "Share not found or permission denied.");
    {
        let shares = app
            .running
            .shares
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let metadata = shares
            .get(&share_id)
            .ok_or_else(|| denied(StatusCode::NOT_FOUND))?;
        if metadata["owner_username"].as_str() != Some(&user.username) {
            return Err(denied(StatusCode::FORBIDDEN));
        }
    }
    remove_share_file(&app, &share_id);
    forget(&app, &[share_id]);
    Ok(StatusCode::NO_CONTENT.into_response())
}

/// Drop shares and their wrong passwords, and write the shares that are left.
fn forget(app: &Shared, share_ids: &[String]) {
    {
        let mut shares = app
            .running
            .shares
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut failures = app
            .running
            .password_failures
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for share_id in share_ids {
            shares.shift_remove(share_id);
            failures.remove(share_id);
        }
    }
    app.running.save_shares(&shares_path(app));
}

/// Remove every share a deleted user made, the shared copies with them.
pub(in crate::api) fn forget_owner(app: &Shared, username: &str) {
    let owned: Vec<String> = app
        .running
        .shares
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .iter()
        .filter(|(_, metadata)| metadata["owner_username"].as_str() == Some(username))
        .map(|(share_id, _)| share_id.clone())
        .collect();
    if owned.is_empty() {
        return;
    }
    for share_id in &owned {
        remove_share_file(app, share_id);
    }
    forget(app, &owned);
}

/// Remove the expired shares and the download tokens past their end.
pub(in crate::api) fn cleanup_expired(app: &Shared) {
    let now = now();
    app.running
        .download_tokens
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .retain(|_, (_, expires)| *expires >= now);
    let expired: Vec<String> = app
        .running
        .shares
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .iter()
        .filter(|(_, metadata)| {
            metadata
                .get("expiry_timestamp")
                .and_then(Value::as_f64)
                .is_some_and(|expiry| expiry != 0.0 && expiry < now)
        })
        .map(|(share_id, _)| share_id.clone())
        .collect();
    if expired.is_empty() {
        return;
    }
    log::info!("Found {} expired share(s) to clean up.", expired.len());
    for share_id in &expired {
        remove_share_file(app, share_id);
    }
    forget(app, &expired);
    log::info!("Expired share cleanup complete.");
}

/// An HTML answer as Starlette's `HTMLResponse` writes it.
fn html(status: StatusCode, content: String) -> Response {
    let mut response = (status, content).into_response();
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/html; charset=utf-8"),
    );
    response
}

fn expired_page() -> Response {
    html(
        StatusCode::GONE,
        "<h1>This link has expired.</h1>".to_owned(),
    )
}

/// The password prompt, 401 with what was wrong where something was.
fn password_page(share_id: &str, error: &str) -> Response {
    let page = PASSWORD_PAGE
        .replace("{{SHARE_ID}}", &super::html_escape(share_id))
        .replace("{{ERROR_MESSAGE}}", &super::html_escape(error));
    let status = if error.is_empty() {
        StatusCode::OK
    } else {
        StatusCode::UNAUTHORIZED
    };
    html(status, page)
}

/// A share's record, or 404.
fn share_or_404(app: &Shared, share_id: &str) -> Result<Map<String, Value>, HttpError> {
    app.running
        .shares
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(share_id)
        .cloned()
        .ok_or_else(|| HttpError::new(StatusCode::NOT_FOUND, "Share not found."))
}

fn expired(metadata: &Map<String, Value>) -> bool {
    metadata
        .get("expiry_timestamp")
        .and_then(Value::as_f64)
        .is_some_and(|expiry| expiry != 0.0 && expiry < now())
}

/// Python's `urllib.parse.quote` with `/` safe.
fn quote(text: &str) -> String {
    percent_encoding::utf8_percent_encode(text, QUOTED).to_string()
}

const QUOTED: &percent_encoding::AsciiSet = &percent_encoding::NON_ALPHANUMERIC
    .remove(b'_')
    .remove(b'.')
    .remove(b'-')
    .remove(b'~')
    .remove(b'/');

/// The shared file as a download no browser runs or shows.
fn file_response(
    app: &Shared,
    share_id: &str,
    metadata: &Map<String, Value>,
    headers: &HeaderMap,
) -> Result<Response, HttpError> {
    let missing = || HttpError::new(StatusCode::NOT_FOUND, "Shared file not found on disk.");
    let path = share_file(app, share_id).ok_or_else(missing)?;
    if !path.exists() {
        return Err(missing());
    }
    let mut response = super::super::ui::download(&path, "application/octet-stream", headers);
    let filename = metadata["original_filename"].as_str().unwrap_or_default();
    let quoted = quote(filename);
    let disposition = if quoted == filename {
        format!("attachment; filename=\"{filename}\"")
    } else {
        format!("attachment; filename*=utf-8''{quoted}")
    };
    let answer_headers = response.headers_mut();
    for (name, value) in [
        ("x-content-type-options", "nosniff"),
        ("content-security-policy", "sandbox; default-src 'none'"),
        ("cache-control", "no-store"),
    ] {
        answer_headers.insert(name, HeaderValue::from_static(value));
    }
    if let Ok(value) = HeaderValue::from_str(&disposition) {
        answer_headers.insert(header::CONTENT_DISPOSITION, value);
    }
    Ok(response)
}

/// `GET /public/download/{token}`: a protected share, by a one-time address.
async fn download(
    State(app): State<Shared>,
    Param(token): Param<String>,
    headers: HeaderMap,
) -> Result<Response, HttpError> {
    let taken = app
        .running
        .download_tokens
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .remove(&token)
        .filter(|(_, expires)| *expires >= now());
    let (share_id, _) = taken.ok_or_else(|| {
        HttpError::new(StatusCode::FORBIDDEN, "Invalid or expired download token.")
    })?;
    let metadata = share_or_404(&app, &share_id)?;
    if expired(&metadata) {
        return Ok(expired_page());
    }
    file_response(&app, &share_id, &metadata, &headers)
}

/// `GET /public/{share_id}`: a share, or the prompt for its password.
async fn page(
    State(app): State<Shared>,
    Param(share_id): Param<String>,
    headers: HeaderMap,
) -> Result<Response, HttpError> {
    let metadata = share_or_404(&app, &share_id)?;
    if expired(&metadata) {
        return Ok(expired_page());
    }
    if metadata
        .get("password_hash")
        .and_then(Value::as_str)
        .is_some_and(|hash| !hash.is_empty())
    {
        return Ok(password_page(&share_id, ""));
    }
    file_response(&app, &share_id, &metadata, &headers)
}

/// The `password` field of a form, as FastAPI's `Form(...)` takes it: an empty one is missing.
///
/// # Errors
///
/// A multipart body that is none.
fn form_password(headers: &HeaderMap, body: &Bytes) -> Result<Option<String>, String> {
    Ok(super::super::forms::fields(headers, body)?
        .remove("password")
        .filter(|value| !value.is_empty()))
}

/// The most a share's password form may be: it is read for anyone.
const UNLOCK_BODY_MAX: usize = 64 * 1024;

/// `POST /public/{share_id}`: a share's password, exchanged for a one-time download address.
async fn unlock(
    State(app): State<Shared>,
    Param(share_id): Param<String>,
    request: Request,
) -> Result<Response, HttpError> {
    let headers = request.headers().clone();
    let body = to_bytes(request.into_body(), UNLOCK_BODY_MAX)
        .await
        .map_err(|_| HttpError::new(StatusCode::PAYLOAD_TOO_LARGE, "The form is too large."))?;
    let Some(password) = form_password(&headers, &body)
        .map_err(|why| HttpError::new(StatusCode::BAD_REQUEST, &why))?
    else {
        return Err(HttpError {
            status: StatusCode::UNPROCESSABLE_ENTITY,
            detail: json!([{ "type": "missing", "loc": ["body", "password"], "msg": "Field required", "input": null }]),
        });
    };
    let metadata = share_or_404(&app, &share_id)?;
    if expired(&metadata) {
        return Ok(expired_page());
    }
    let Some(hash) = metadata
        .get("password_hash")
        .and_then(Value::as_str)
        .filter(|hash| !hash.is_empty())
        .map(str::to_owned)
    else {
        return Err(HttpError::new(
            StatusCode::BAD_REQUEST,
            "This share is not password protected.",
        ));
    };
    let window = Duration::from_secs(PASSWORD_WINDOW);
    // One at a time, so right passwords given at once do not spend the budget between them; and
    // counted before it is checked, since a client that leaves meanwhile ends this, not the check.
    let _alone = app.running.password_check.lock().await;
    let tried = Instant::now();
    {
        let mut failures = app
            .running
            .password_failures
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let tries = failures
            .entry(share_id.clone())
            .or_insert_with(VecDeque::new);
        if tries.len() == PASSWORD_ATTEMPTS
            && tries.front().is_some_and(|first| first.elapsed() < window)
        {
            let mut response = html(
                StatusCode::TOO_MANY_REQUESTS,
                "<h1>Too many attempts. Try again in a minute.</h1>".to_owned(),
            );
            response.headers_mut().insert(
                header::RETRY_AFTER,
                HeaderValue::from_str(&PASSWORD_WINDOW.to_string())
                    .unwrap_or(HeaderValue::from_static("60")),
            );
            return Ok(response);
        }
        if tries.len() == PASSWORD_ATTEMPTS {
            tries.pop_front();
        }
        tries.push_back(tried);
    }
    let matched = tokio::task::spawn_blocking(move || verify_password(&password, &hash))
        .await
        .unwrap_or(false);
    if matched {
        if let Some(tries) = app
            .running
            .password_failures
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get_mut(&share_id)
            && let Some(at) = tries.iter().position(|at| *at == tried)
        {
            tries.remove(at);
        }
        let token = crate::application_keys::token_urlsafe(32);
        app.running
            .download_tokens
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(token.clone(), (share_id, now() + DOWNLOAD_TOKEN_TTL));
        let mut response = StatusCode::SEE_OTHER.into_response();
        if let Ok(location) = HeaderValue::from_str(&format!("/public/download/{token}")) {
            response.headers_mut().insert(header::LOCATION, location);
        }
        return Ok(response);
    }
    Ok(password_page(
        &share_id,
        "Incorrect password. Please try again.",
    ))
}

#[cfg(test)]
mod tests {

    #[test]
    fn a_password_the_python_server_hashed_is_taken() {
        let fixture: serde_json::Value = serde_json::from_slice(
            &std::fs::read(
                std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("tests/fixtures/shares/password.json"),
            )
            .expect("the fixture"),
        )
        .expect("JSON");
        let (password, stored) = (
            fixture["password"].as_str().expect("a password"),
            fixture["stored"].as_str().expect("a hash"),
        );
        assert!(verify_password(password, stored));
        assert!(!verify_password(&format!("{password} "), stored));
    }

    use super::*;

    #[test]
    fn a_password_is_held_as_salted_scrypt() {
        let password = crate::catalog::random_uuid();
        let stored = hash_password(&password);
        assert!(stored.starts_with("scrypt$"));
        assert_ne!(
            stored,
            hash_password(&password),
            "each hash has its own salt"
        );
        assert!(verify_password(&password, &stored));
        assert!(!verify_password(&crate::catalog::random_uuid(), &stored));
        assert!(!verify_password(&password, "plain"));
        assert!(!verify_password(&password, "scrypt$nope"));
    }

    #[test]
    fn a_disposition_quotes_as_python_quotes() {
        assert_eq!(quote("report \"Q3\".txt"), "report%20%22Q3%22.txt");
        assert_eq!(quote("a/b-c_d.e~f"), "a/b-c_d.e~f");
    }

    #[test]
    fn a_form_password_is_taken_as_fastapi_takes_it() {
        let mut headers = HeaderMap::new();
        headers.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/x-www-form-urlencoded"),
        );
        let given = |headers: &HeaderMap, body: &'static str| {
            form_password(headers, &Bytes::from_static(body.as_bytes())).expect("a form")
        };
        assert_eq!(given(&headers, "password=a%20b").as_deref(), Some("a b"));
        assert_eq!(given(&headers, "password="), None);
        assert_eq!(given(&headers, "other=1"), None);
        headers.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("multipart/form-data; boundary=b"),
        );
        let body =
            "--b\r\nContent-Disposition: form-data; name=\"password\"\r\n\r\nsecret\r\n--b--\r\n";
        assert_eq!(given(&headers, body).as_deref(), Some("secret"));
    }
}
