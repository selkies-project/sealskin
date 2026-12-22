// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A user's own sessions: stopping one, its thumbnail, handing it an address, and sending it a
//! file.
//!
//! A thumbnail is the desktop the session's container draws, asked of its Selkies at
//! `/<session id>/api/screenshot` with the session's credentials, scaled to [`WIDTH`] across and
//! handed over as a JPEG data URI. One capture serves every page that asks within
//! [`FRESH_SECONDS`]; a container that gives none is not asked again for [`RETRY_SECONDS`]
//! unless a page asks for a `fresh` one.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use axum::Router;
use axum::extract::{Path as Param, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use serde_json::{Map, Value, json};

use super::super::{Document, HttpError, Shared, SignedIn, answer};
use super::uploads::{place, reassemble, size_of};
use super::{ephemeral_base, model, stop_session, text};
use crate::form::{Field, Kind};
use crate::provider::host_port;
use crate::{audit, fsutil};

/// Width of a thumbnail in pixels.
const WIDTH: u32 = 640;
/// Seconds a thumbnail answers for before the container is asked again.
const FRESH_SECONDS: f64 = 4.0;
/// Seconds a container that gave no screenshot is left alone.
const RETRY_SECONDS: f64 = 20.0;
/// JPEG quality of a thumbnail.
const QUALITY: u8 = 72;
/// The most bytes of a screenshot read.
const MAX_BYTES: usize = 64 * 1024 * 1024;

/// What an address a session opens must be.
pub(super) const URL_PATTERN: &str = r"^(?:(?:https?|ftp)://|magnet:\?)[^\s\x00-\x1f\x7f]+$";

pub(super) fn routes() -> Router<Shared> {
    Router::new()
        .route("/api/sessions/{session_id}", delete(stop_mine))
        .route("/api/sessions/{session_id}/end_unopened", post(end_mine))
        .route("/api/sessions/{session_id}/screenshot", get(screenshot))
        .route("/api/sessions/{session_id}/open_url", post(open_url))
        .route("/api/sessions/{session_id}/send_file", post(send_file))
}

/// One of the caller's sessions, or 404.
fn mine(app: &Shared, session_id: &str, user: &SignedIn) -> Result<Map<String, Value>, HttpError> {
    app.sessions
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(session_id)
        .and_then(Value::as_object)
        .filter(|data| data.get("username").and_then(Value::as_str) == Some(&user.username))
        .cloned()
        .ok_or_else(|| {
            HttpError::new(
                StatusCode::NOT_FOUND,
                "Session not found or permission denied.",
            )
        })
}

/// `DELETE /api/sessions/{session_id}`: stop one of the caller's sessions.
async fn stop_mine(
    State(app): State<Shared>,
    user: SignedIn,
    Param(session_id): Param<String>,
) -> Result<Response, HttpError> {
    mine(&app, &session_id, &user)?;
    stop_session(&app, &session_id).await;
    Ok(StatusCode::NO_CONTENT.into_response())
}

/// `POST /api/sessions/{session_id}/end_unopened`: stop one of the caller's sessions unless it
/// was opened, as the node asks whose client left while this one launched it.
async fn end_mine(
    State(app): State<Shared>,
    user: SignedIn,
    Param(session_id): Param<String>,
) -> Result<Response, HttpError> {
    mine(&app, &session_id, &user)?;
    if end_unopened(&app, &session_id).await {
        Ok(StatusCode::NO_CONTENT.into_response())
    } else {
        Err(HttpError::new(
            StatusCode::CONFLICT,
            "The session was opened.",
        ))
    }
}

/// Stop a session this node started unless it was opened or has ended; whether it was stopped.
pub(super) async fn end_unopened(app: &Shared, session_id: &str) -> bool {
    if !app.running.opened(session_id) {
        return false;
    }
    log::info!("[{session_id}] Its client left during the launch and nobody opened it.");
    stop_session(app, session_id).await;
    true
}

/// The headers and query that let this server into a session's container API.
pub(super) fn credentials(session: &Map<String, Value>) -> (Vec<(&'static str, String)>, String) {
    let text = |name: &str| {
        session
            .get(name)
            .and_then(Value::as_str)
            .filter(|value| !value.is_empty())
    };
    let mut headers = Vec::new();
    let mut query = String::new();
    if let (Some(user), Some(password)) = (text("custom_user"), text("password")) {
        headers.push((
            "Authorization",
            format!("Basic {}", STANDARD.encode(format!("{user}:{password}"))),
        ));
    }
    if let Some(master) = text("master_token") {
        if headers.is_empty() {
            headers.push(("Authorization", format!("Bearer {master}")));
        } else if let Some(controller) = text("controller_token") {
            // Behind the basic login, secure mode takes a session token in the query.
            query = format!(
                "?token={}",
                url::form_urlencoded::byte_serialize(controller.as_bytes()).collect::<String>()
            );
        }
    }
    (headers, query)
}

/// A PNG scaled to [`WIDTH`] across as a JPEG data URI, with its size, as Pillow's
/// `thumbnail((WIDTH, WIDTH * 4), LANCZOS)`, `convert("RGB")`, and `save(..., "JPEG",
/// quality=QUALITY, optimize=True)` make it of a PNG in whichever mode Pillow opens it.
fn shrink(png: &[u8]) -> Result<Value, String> {
    let (width, height, pixels) =
        crate::pillow::png_pixels(png).ok_or_else(|| "cannot identify image file".to_owned())?;
    let (rgb, (width, height)) = crate::pillow::thumbnail_rgb(
        pixels,
        (width, height),
        (WIDTH, WIDTH * 4),
        crate::pillow::Filter::Lanczos,
    )?;
    let out = crate::pillow::jpeg::encode(&rgb, width, height, QUALITY)?;
    Ok(json!({
        "image": format!("data:image/jpeg;base64,{}", STANDARD.encode(out)),
        "width": width,
        "height": height,
    }))
}

/// Ask a session's container for a screenshot and shrink it; none where it gives none.
async fn capture(session_id: &str, session: &Map<String, Value>) -> Option<Value> {
    let ip = session
        .get("ip")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let port = session.get("port").cloned().unwrap_or(Value::Null);
    let (mut headers, query) = credentials(session);
    headers.push(("Accept-Encoding", "identity".into()));
    let url = format!(
        "http://{}/{session_id}/api/screenshot{query}",
        host_port(ip, &port)
    );
    let answer = match crate::fetch::get(
        &url,
        false,
        std::time::Duration::from_secs(15),
        "",
        &headers,
        Some(MAX_BYTES),
    )
    .await
    {
        Ok(answer) => answer,
        Err(error) => {
            let why = if crate::fetch::too_long(&error) {
                "the answer is too long."
            } else {
                &error
            };
            crate::log_as!(
                "app.screenshots",
                debug,
                "[{session_id}] No screenshot: {why}"
            );
            return None;
        }
    };
    let encoding = answer
        .headers
        .get("content-encoding")
        .and_then(|value| value.to_str().ok())
        .unwrap_or("identity")
        .trim()
        .to_lowercase();
    if !matches!(encoding.as_str(), "" | "identity") {
        return None;
    }
    if answer.status != 200 || answer.body.is_empty() {
        crate::log_as!(
            "app.screenshots",
            debug,
            "[{session_id}] No screenshot: {}",
            answer.status
        );
        return None;
    }
    let body = answer.body;
    let shrunk = tokio::task::spawn_blocking(move || shrink(&body))
        .await
        .ok()?;
    match shrunk {
        Ok(mut thumbnail) => {
            thumbnail["taken_at"] = json!(crate::running::now());
            Some(thumbnail)
        }
        Err(error) => {
            crate::log_as!(
                "app.screenshots",
                warn,
                "[{session_id}] Screenshot could not be read: {error}"
            );
            None
        }
    }
}

/// `GET /api/sessions/{session_id}/screenshot`: a thumbnail of one of the caller's sessions.
async fn screenshot(
    State(app): State<Shared>,
    user: SignedIn,
    Param(session_id): Param<String>,
    Query(query): Query<HashMap<String, String>>,
) -> Result<Response, HttpError> {
    let fresh = super::super::apps::query_flag(&query, "fresh")?;
    let session = mine(&app, &session_id, &user)?;
    let held = {
        let sessions = app
            .sessions
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut kept = app
            .running
            .screenshots
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        kept.retain(|id, _| sessions.contains_key(id));
        kept.entry(session_id.clone()).or_default().clone()
    };
    // Held across the capture, so pages asking at once share one; other sessions go on.
    let mut kept = held.lock().await;
    let now = crate::running::now();
    let result = match kept.as_ref() {
        Some((taken, result))
            if !fresh
                && now - taken
                    < if result.is_some() {
                        FRESH_SECONDS
                    } else {
                        RETRY_SECONDS
                    } =>
        {
            result.clone()
        }
        _ => {
            let result = capture(&session_id, &session).await;
            *kept = Some((crate::running::now(), result.clone()));
            result
        }
    };
    drop(kept);
    result
        .map(|thumbnail| answer(StatusCode::OK, &thumbnail))
        .ok_or_else(|| {
            HttpError::new(
                StatusCode::NOT_FOUND,
                "The session has no screenshot to show yet.",
            )
        })
}

/// `POST /api/sessions/{session_id}/open_url`: an address handed to one of the caller's running
/// sessions, which its application opens beside what it has open.
pub(in crate::api) async fn open_url(
    State(app): State<Shared>,
    user: SignedIn,
    Param(session_id): Param<String>,
    Document(body): Document,
) -> Result<Response, HttpError> {
    let taken = crate::form::validate(
        "OpenUrlRequest",
        &[Field::required("url", Kind::Text)
            .length(0, 8192)
            .matching(URL_PATTERN)],
        &body,
    )
    .map_err(|_| {
        HttpError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "The address is not one a session opens.",
        )
    })?;
    let url = text(&taken, "url").to_owned();
    let session = mine(&app, &session_id, &user)?;
    app.running.opened(&session_id);
    let app_id = session
        .get("provider_app_id")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let url_support = app
        .catalog
        .read()
        .await
        .app(app_id)
        .is_some_and(|installed| {
            crate::users::truthy(installed["provider_config"].get("url_support"))
        });
    let instance = session
        .get("instance_id")
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty())
        .map(str::to_owned);
    let (true, Some(instance)) = (url_support, instance) else {
        return Err(HttpError::new(
            StatusCode::CONFLICT,
            "The session's application opens no addresses.",
        ));
    };
    let took = match crate::backend::open_url(&app, &instance, &url).await {
        Ok(took) => took,
        // docker-py's client raises past the route's refusals: Starlette's plain 500.
        Err(error) => return Ok(super::super::apps::unhandled(&error)),
    };
    if !took {
        return Err(HttpError::new(
            StatusCode::CONFLICT,
            "Nothing in the session took the address.",
        ));
    }
    if let Some(data) = app
        .sessions
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get_mut(&session_id)
        .and_then(Value::as_object_mut)
    {
        data.insert(
            "launch_context".into(),
            json!({ "type": "url", "value": url }),
        );
    }
    audit::record(
        &app.settings.node_state_path,
        "open_url",
        &user.username,
        &[
            ("session", json!(session_id)),
            (
                "app",
                session.get("app_name").cloned().unwrap_or(Value::Null),
            ),
        ],
    );
    Ok(answer(StatusCode::OK, &json!({ "status": "opened" })))
}

/// `POST /api/sessions/{session_id}/send_file`: an upload placed in a running session's files.
pub(in crate::api) async fn send_file(
    State(app): State<Shared>,
    user: SignedIn,
    Param(session_id): Param<String>,
    Document(body): Document,
) -> Result<Response, HttpError> {
    let taken = model(
        "SendFileToSessionRequest",
        &[
            Field::required("filename", Kind::Text),
            Field::required("upload_id", Kind::Text),
            Field::required("total_chunks", Kind::Int),
        ],
        &body,
    )?;
    let session = mine(&app, &session_id, &user)?;
    app.running.opened(&session_id);
    let mount = session
        .get("host_mount_path")
        .and_then(Value::as_str)
        .filter(|path| !path.is_empty())
        .ok_or_else(|| {
            HttpError::new(
                StatusCode::BAD_REQUEST,
                "Cannot send files to this session as it has no mounted storage.",
            )
        })?
        .to_owned();
    let total = taken["total_chunks"].as_i64().unwrap_or_default();
    let reassembled = reassemble(&app, &user.username, text(&taken, "upload_id"), total).await?;
    // A room's shared files stay where its first app put them, whichever home is current.
    let shared = session
        .get("shared_files_path")
        .and_then(Value::as_str)
        .filter(|path| !path.is_empty());
    let ephemeral = ephemeral_base(&app);
    let persistent = !Path::new(shared.unwrap_or(&mount)).starts_with(&ephemeral);
    let destination: Option<PathBuf> = if persistent {
        fsutil::safe_join(
            Path::new(&app.settings.storage_path),
            &[&user.username, "_sealskin_shared_files"],
        )
    } else {
        let wanted = shared.map_or_else(
            || Path::new(&mount).join("Desktop").join("files"),
            PathBuf::from,
        );
        fsutil::resolve_within(&ephemeral, &wanted).ok()
    };
    let Some(destination) = destination else {
        let _ = fsutil::joined(tokio::task::spawn_blocking(move || {
            std::fs::remove_file(reassembled)
        }))
        .await;
        return Err(HttpError::new(
            StatusCode::BAD_REQUEST,
            "Session storage path is invalid.",
        ));
    };
    let _ = fsutil::make_dirs(destination.clone(), 0o755).await;
    let size = size_of(&reassembled);
    let filename = text(&taken, "filename");
    let actual = place(
        reassembled,
        destination.clone(),
        destination.clone(),
        filename,
    )
    .await?
    .map_err(|error| {
        log::error!("[{session_id}] Failed to move reassembled file to session storage: {error}");
        HttpError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Could not place file in session storage.",
        )
    })?;
    app.storage_usage.stored(&destination, size);
    let safe = fsutil::basename(filename);
    log::info!(
        "[{session_id}] User '{}' wrote file '{actual}' (as '{safe}') to session.",
        user.username
    );
    Ok(answer(
        StatusCode::OK,
        &json!({ "status": "success", "message": format!("File '{safe}' sent to session.") }),
    ))
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_screenshot_is_shrunk_to_the_jpeg_pillow_makes_of_it() {
        use base64::Engine as _;
        let folder =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/pictures");
        let expected: serde_json::Value = serde_json::from_slice(
            &std::fs::read(folder.join("thumbnails.json")).expect("the fixture"),
        )
        .expect("JSON");
        let expected = expected.as_object().expect("an object");
        assert_eq!(expected.len(), 9);
        for (name, kept) in expected {
            let png = std::fs::read(folder.join(name)).expect("a screenshot");
            if let Some(error) = kept.get("error") {
                assert_eq!(
                    super::shrink(&png).err().as_deref(),
                    error.as_str(),
                    "{name}"
                );
                continue;
            }
            let shrunk = super::shrink(&png).expect("a thumbnail");
            let image = shrunk["image"].as_str().expect("a data URI");
            let jpeg = base64::engine::general_purpose::STANDARD
                .decode(
                    image
                        .strip_prefix("data:image/jpeg;base64,")
                        .expect("a JPEG"),
                )
                .expect("base64");
            let hash = aws_lc_rs::digest::digest(&aws_lc_rs::digest::SHA256, &jpeg);
            let hex: String = hash
                .as_ref()
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect();
            assert_eq!(
                (&shrunk["width"], &shrunk["height"], hex.as_str()),
                (
                    &kept["width"],
                    &kept["height"],
                    kept["sha256"].as_str().expect("a hash")
                ),
                "{name}"
            );
        }
    }
}
