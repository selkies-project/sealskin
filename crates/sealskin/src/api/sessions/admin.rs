// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Every user's sessions as an administrator has them, and the App Laboratory: the one session
//! of a meta-app an administrator of a web sign-in customizes at a time, its home template
//! mounted read-write, which no session list shows.

use std::collections::{BTreeMap, HashMap};
use std::path::Path;

use axum::Router;
use axum::extract::{Path as Param, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
use serde_json::{Map, Value, json};

use super::super::{Admin, Document, HttpError, Shared, answer, session_info};
use super::stop_session;
use crate::form::{Field, Kind};

pub(super) fn routes() -> Router<Shared> {
    Router::new()
        .route("/api/admin/lab", get(lab).delete(close_lab))
        .route("/api/admin/sessions", get(all_sessions))
        .route("/api/admin/sessions/{session_id}", delete(stop_any))
        .route("/api/admin/launch/meta_customize", post(meta_customize))
}

/// The App Laboratory session an administrator has open on this node.
pub(super) fn lab_session(app: &Shared, username: &str) -> Option<(String, Map<String, Value>)> {
    app.sessions
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .iter()
        .filter_map(|(id, data)| Some((id, data.as_object()?)))
        .find(|(_, data)| {
            crate::users::truthy(data.get("lab"))
                && data.get("username").and_then(Value::as_str) == Some(username)
        })
        .map(|(id, data)| (id.clone(), data.clone()))
}

/// `GET /api/admin/lab`: the caller's open App Laboratory session.
async fn lab(State(app): State<Shared>, Admin(user): Admin) -> Response {
    let session = lab_session(&app, &user.username)
        .map_or(Value::Null, |(id, data)| session_info(&app, &id, &data));
    answer(StatusCode::OK, &json!({ "session": session }))
}

/// The file count and size of a directory, links counted as themselves.
fn measure(path: &Path) -> (u64, u64) {
    let (mut files, mut size) = (0, 0);
    let mut pending = vec![path.to_path_buf()];
    while let Some(directory) = pending.pop() {
        for entry in std::fs::read_dir(&directory)
            .into_iter()
            .flatten()
            .flatten()
        {
            let Ok(metadata) = std::fs::symlink_metadata(entry.path()) else {
                continue;
            };
            if metadata.is_dir() {
                pending.push(entry.path());
            } else if !(metadata.is_symlink() && entry.path().is_dir()) {
                files += 1;
                size += metadata.len();
            }
        }
    }
    (files, size)
}

/// `DELETE /api/admin/lab`: stop the caller's App Laboratory session, which keeps what it
/// changed as the meta-app's template, reporting its stages to `progress_id` where given.
async fn close_lab(
    State(app): State<Shared>,
    Admin(user): Admin,
    Query(query): Query<HashMap<String, String>>,
) -> Result<Response, HttpError> {
    let launch_id = query.get("progress_id").map(|id| json!(id));
    let followed = app.running.begin(launch_id.as_ref(), &user.username);
    let followed = followed.as_deref();
    let mut kept = (0, 0);
    if let Some((session_id, data)) = lab_session(&app, &user.username) {
        let name = data
            .get("app_name")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        app.running.step(followed, "stopping", &[("app", &name)]);
        stop_session(&app, &session_id).await;
        let template = data
            .get("host_mount_path")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        if !template.is_empty() && Path::new(&template).is_dir() {
            app.running.step(followed, "saving", &[("app", &name)]);
            kept = tokio::task::spawn_blocking(move || measure(Path::new(&template)))
                .await
                .unwrap_or_default();
        }
    }
    let result = json!({ "files": kept.0, "bytes": kept.1 });
    if let Value::Object(result) = &result {
        app.running.finish(followed, result.clone(), "");
    }
    Ok(answer(StatusCode::OK, &result))
}

/// `GET /api/admin/sessions`: every session but the App Laboratory's, by user, the newest first.
async fn all_sessions(
    State(app): State<Shared>,
    method: axum::http::Method,
    axum::Extension(raw): axum::Extension<super::super::RawTarget>,
    Admin(admin): Admin,
) -> Response {
    let mut by_user: BTreeMap<String, Vec<Value>> = BTreeMap::new();
    {
        let sessions = app
            .sessions
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for (id, data) in sessions.iter() {
            let Some(data) = data.as_object() else {
                continue;
            };
            if crate::users::truthy(data.get("lab")) {
                continue;
            }
            let username = data
                .get("username")
                .and_then(Value::as_str)
                .unwrap_or("unknown")
                .to_owned();
            let mut info = session_info(&app, id, data);
            // The others' sessions open at the session itself, a room's too.
            info["session_url"] = json!(format!(
                "/{id}/?access_token={}",
                data.get("access_token")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
            ));
            if let Some(low) =
                crate::quota::shown_entry(data).and_then(|entry| entry.get("low_limits"))
            {
                info["low_limits"] = low.clone();
            }
            by_user.entry(username).or_default().push(info);
        }
    }
    for answer in super::super::cluster::gather(&app, &method, &raw.0, &admin).await {
        for entry in answer.as_array().into_iter().flatten() {
            let username = entry["username"].as_str().unwrap_or_default().to_owned();
            let sessions = entry["sessions"].as_array().cloned().unwrap_or_default();
            by_user.entry(username).or_default().extend(sessions);
        }
    }
    let listed: Vec<Value> = by_user
        .into_iter()
        .map(|(username, mut sessions)| {
            let created = |value: &Value| value["created_at"].as_f64().unwrap_or_default();
            sessions.sort_by(|a, b| created(b).total_cmp(&created(a)));
            json!({ "username": username, "sessions": sessions })
        })
        .collect();
    answer(StatusCode::OK, &listed)
}

/// `DELETE /api/admin/sessions/{session_id}`: stop any user's session.
async fn stop_any(
    State(app): State<Shared>,
    Admin(_): Admin,
    Param(session_id): Param<String>,
) -> Result<Response, HttpError> {
    let known = app
        .sessions
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .contains_key(&session_id);
    if !known {
        return Err(HttpError::new(StatusCode::NOT_FOUND, "Session not found."));
    }
    stop_session(&app, &session_id).await;
    Ok(StatusCode::NO_CONTENT.into_response())
}

/// `POST /api/admin/launch/meta_customize`: a meta-app launched with its home template mounted
/// read-write; an administrator of a web sign-in has one such session at a time.
async fn meta_customize(
    State(app): State<Shared>,
    Admin(user): Admin,
    Document(body): Document,
) -> Result<Response, HttpError> {
    let followed = app.running.begin(body.get("launch_id"), &user.username);
    let answered = async {
        let taken = super::model(
            "LaunchMetaCustomizeRequest",
            &[
                Field::required("application_id", Kind::Text),
                Field::optional("language", Kind::Text),
                Field::optional("timezone", Kind::Text),
                Field::optional("selected_gpu", Kind::Text),
                Field::with_default("wayland_mode", Kind::Bool, json!(true)),
            ],
            &body,
        )?;
        // A key-file client frames its customization session and tracks it itself.
        let open_already = (user.via != "key")
            .then(|| lab_session(&app, &user.username))
            .flatten();
        if let Some((_, data)) = open_already {
            return Err(HttpError::new(
                StatusCode::CONFLICT,
                &format!(
                    "An App Laboratory session for '{}' is open. Close it before starting another.",
                    data.get("app_name")
                        .and_then(Value::as_str)
                        .unwrap_or("None")
                ),
            ));
        }
        let app_id = super::text(&taken, "application_id");
        let meta = app
            .catalog
            .read()
            .await
            .app(app_id)
            .cloned()
            .filter(|installed| {
                crate::users::truthy(installed.get("is_meta_app"))
                    && crate::users::truthy(installed.get("home_template_name"))
            });
        let Some(meta) = meta else {
            return Err(HttpError::new(
                StatusCode::BAD_REQUEST,
                "This endpoint is only for customizing meta applications.",
            ));
        };
        let template = Path::new(&app.settings.home_templates_path)
            .join(meta["home_template_name"].as_str().unwrap_or_default());
        let optional = |name: &str| taken.get(name).and_then(Value::as_str).map(str::to_owned);
        let request = super::launch::LaunchRequest {
            application_id: app_id.to_owned(),
            language: optional("language"),
            selected_gpu: optional("selected_gpu"),
            forced_rw_mount: Some(template),
            wayland: crate::users::truthy(taken.get("wayland_mode")),
            timezone: optional("timezone"),
            ..super::launch::LaunchRequest::default()
        };
        super::launch::launch_application(&app, request, &user, followed.as_deref())
            .await
            .map(|result| answer(StatusCode::OK, &result))
    }
    .await;
    if let Err(refused) = &answered {
        let detail = refused
            .detail
            .as_str()
            .map_or_else(|| refused.detail.to_string(), str::to_owned);
        app.running.finish(followed.as_deref(), Map::new(), &detail);
    }
    answered
}
