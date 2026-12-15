// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Sessions and what runs in them: launches and their progress, the sessions of a user and of
//! every user, a session's own pages and the proxy's questions about them, chunked uploads, the
//! file manager, and public shares, as the Python server's `routers/launch.py`, `sessions.py`,
//! `internal.py`, `uploads.py`, `files.py`, `shares.py`, and the session and App Laboratory
//! routes of `admin.py` answer them.
//!
//! [`sealed`] are the routes a key-file client reaches through the session's envelope, [`open`]
//! those the proxy and anyone reach, and [`ROUTES`] their paths in the order the Python server
//! registers them, for the methods Starlette's `allow` names.

use axum::Router;
use axum::http::StatusCode;
use serde_json::{Map, Value, json};

use super::{HttpError, Shared, SignedIn};
use crate::form::{self, Field};
use crate::users::truthy;

mod files;
mod shares;
mod uploads;

#[cfg(test)]
mod tests;

pub(super) use shares::forget_owner;

/// The paths of the routes, `{}` for a segment a parameter takes and `{uuid}` for one a UUID
/// does, each with the methods of the first route the Python server registers on it.
pub(super) const ROUTES: &[(&str, &str)] = &[
    ("/api/upload/initiate", "POST"),
    ("/api/upload/chunk", "POST"),
    ("/api/upload/to_storage", "POST"),
    ("/api/files/download/chunk/{}", "GET"),
    ("/api/files/create_folder/{}", "POST"),
    ("/api/files/delete/{}", "POST"),
    ("/api/files/delete_status/{}", "GET"),
    ("/api/files/list/{}", "GET"),
    ("/api/files/upload_to_dir/{}", "POST"),
    ("/api/files/launch_from_storage", "POST"),
    ("/api/files/share", "POST"),
    ("/api/files/shares", "GET"),
    ("/api/files/share/{}", "DELETE"),
    ("/public/download/{}", "GET"),
    ("/public/{}", "GET"),
];

/// The routes a key-file client reaches sealed.
pub(super) fn sealed() -> Router<Shared> {
    uploads::routes()
        .merge(files::routes())
        .merge(shares::routes())
}

/// The routes reached unsealed: the proxy's, a session's pages, and the public shares.
pub(super) fn open() -> Router<Shared> {
    shares::public_routes()
}

/// Start the jobs of sessions and shares: expired shares removed every
/// `share_cleanup_interval_seconds`.
pub(super) fn start_jobs(app: &Shared) {
    let shares = app.clone();
    tokio::spawn(async move {
        let seconds = u64::try_from(shares.settings.share_cleanup_interval_seconds).unwrap_or(600);
        loop {
            tokio::time::sleep(std::time::Duration::from_secs(seconds.max(1))).await;
            shares::cleanup_expired(&shares);
        }
    });
}

/// A body as a request model takes it, refused 422 as the routes word it.
fn model(
    name: &str,
    fields: &[Field],
    body: &Map<String, Value>,
) -> Result<Map<String, Value>, HttpError> {
    form::validate(name, fields, body).map_err(|why| {
        HttpError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            &format!("Invalid request body: {why}"),
        )
    })
}

/// A field of a taken body as text.
fn text<'a>(taken: &'a Map<String, Value>, name: &str) -> &'a str {
    taken.get(name).and_then(Value::as_str).unwrap_or_default()
}

/// A query parameter FastAPI refuses: 422 with its list.
fn query_refusal(kind: &str, name: &str, message: &str, input: Option<&str>) -> HttpError {
    HttpError {
        status: StatusCode::UNPROCESSABLE_ENTITY,
        detail: json!([{ "type": kind, "loc": ["query", name], "msg": message, "input": input }]),
    }
}

/// An `int` query parameter as FastAPI takes it, with its default and bounds.
fn query_int(
    query: &std::collections::HashMap<String, String>,
    name: &str,
    default: Option<i64>,
    least: Option<i64>,
    most: Option<i64>,
) -> Result<i64, HttpError> {
    let Some(given) = query.get(name) else {
        return default.ok_or_else(|| query_refusal("missing", name, "Field required", None));
    };
    let number: i64 = given.trim().parse().map_err(|_| {
        query_refusal(
            "int_parsing",
            name,
            "Input should be a valid integer, unable to parse string as an integer",
            Some(given),
        )
    })?;
    if let Some(least) = least.filter(|least| number < *least) {
        return Err(query_refusal(
            "greater_than_equal",
            name,
            &format!("Input should be greater than or equal to {least}"),
            Some(given),
        ));
    }
    if let Some(most) = most.filter(|most| number > *most) {
        return Err(query_refusal(
            "less_than_equal",
            name,
            &format!("Input should be less than or equal to {most}"),
            Some(given),
        ));
    }
    Ok(number)
}

/// Refuse to add to the storage of a user at their `storage_limit`; `quota.check_storage`.
async fn check_storage(app: &Shared, user: &SignedIn) -> Result<(), HttpError> {
    let limit = user.effective.get("storage_limit");
    let Some(gigabytes) = limit.and_then(Value::as_f64) else {
        return Ok(());
    };
    if user.is_admin || gigabytes < 0.0 {
        return Ok(());
    }
    #[expect(
        clippy::cast_precision_loss,
        reason = "Python compares the int as a float"
    )]
    let used = app.storage_usage.current(&user.username).await as f64;
    if used >= gigabytes * 1024f64.powi(3) {
        return Err(HttpError::new(
            StatusCode::FORBIDDEN,
            &format!(
                "Storage limit reached: {:.1} of {} GB used. Delete files to continue.",
                used / 1024f64.powi(3),
                limit.map(ToString::to_string).unwrap_or_default()
            ),
        ));
    }
    Ok(())
}

/// A user with persistent storage and public sharing, or an administrator with storage;
/// `security.verify_public_sharing_enabled`.
fn may_share(user: &SignedIn) -> Result<(), HttpError> {
    if !truthy(user.effective.get("persistent_storage")) {
        return Err(HttpError::new(
            StatusCode::FORBIDDEN,
            "Persistent storage is disabled for this account.",
        ));
    }
    if user.is_admin || truthy(user.effective.get("public_sharing")) {
        return Ok(());
    }
    Err(HttpError::new(
        StatusCode::FORBIDDEN,
        "Public file sharing is disabled for this account.",
    ))
}
