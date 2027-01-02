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

use std::path::{Path, PathBuf};

use axum::Router;
use axum::http::StatusCode;
use serde_json::{Map, Value, json};

use super::{HttpError, Shared, SignedIn};
use crate::form::{self, Field};
use crate::users::truthy;

mod admin;
mod files;
pub(in crate::api) mod launch;
mod own;
mod pages;
mod presence;
mod shares;
mod uploads;

#[cfg(test)]
mod tests;

#[cfg(test)]
pub(super) use launch::{gpu_kinds, place};
pub(super) use pages::{on_session_origin, owner_may_use, token_matches};
pub(super) use shares::forget_owner;
pub(super) use uploads::upload_path;
pub(super) use uploads::{reassemble, take_reassembled};

/// The paths of the routes, `{}` for a segment a parameter takes and `{uuid}` for one a UUID
/// does, each with the methods of the first route the Python server registers on it.
pub(super) const ROUTES: &[(&str, &str)] = &[
    ("/api/launch/simple", "POST"),
    ("/api/launch/url", "POST"),
    ("/api/launch/file", "POST"),
    ("/api/launch/file_path", "POST"),
    ("/api/launch/progress/{}", "GET"),
    ("/api/admin/lab", "GET"),
    ("/api/admin/launch/meta_customize", "POST"),
    ("/api/admin/sessions", "GET"),
    ("/api/admin/sessions/{}", "DELETE"),
    ("/api/sessions/{}", "DELETE"),
    ("/api/sessions/{}/end_unopened", "POST"),
    ("/api/sessions/{}/screenshot", "GET"),
    ("/api/sessions/{}/open_url", "POST"),
    ("/api/sessions/{}/send_file", "POST"),
    ("/api/upload/initiate", "POST"),
    ("/api/upload/chunk", "POST"),
    ("/api/upload/to_storage", "POST"),
    ("/api/upload/{}", "DELETE"),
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
    ("/internal/route/{}", "GET"),
    ("/internal/resolve_session/{}", "GET"),
    ("/{uuid}/manifest.json", "GET"),
    ("/{uuid}/icon.png", "GET"),
    ("/{uuid}/icon-512.png", "GET"),
    ("/{uuid}/favicon.ico", "GET"),
    ("/{uuid}/", "GET"),
    ("/public/download/{}", "GET"),
    ("/public/{}", "GET"),
];

/// The routes a key-file client reaches sealed.
pub(super) fn sealed(app: &Shared) -> Router<Shared> {
    let admin = admin::routes().layer(axum::middleware::from_fn_with_state(
        app.clone(),
        super::accounts::announce_changes,
    ));
    launch::routes()
        .merge(own::routes())
        .merge(uploads::routes())
        .merge(files::routes())
        .merge(shares::routes())
        .merge(admin)
}

/// The routes reached unsealed: the proxy's, a session's pages, and the public shares.
pub(super) fn open() -> Router<Shared> {
    pages::routes().merge(shares::public_routes())
}

/// Where cleanroom sessions keep their storage.
pub(in crate::api) fn ephemeral_base(app: &Shared) -> PathBuf {
    Path::new(&app.settings.storage_path).join("sealskin_ephemeral")
}

/// Write the sessions' records.
pub(in crate::api) async fn save_sessions(app: &Shared) {
    let _turn = app.running.saving.lock().await;
    let snapshot = Value::Object(
        app.sessions
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone(),
    );
    let path = PathBuf::from(&app.settings.sessions_db_path);
    let count = snapshot.as_object().map_or(0, Map::len);
    let written =
        tokio::task::spawn_blocking(move || crate::persistence::write_yaml(&path, &snapshot)).await;
    match written {
        Ok(Ok(())) => crate::log_as!(
            "app.config_store",
            debug,
            "Saved {count} session(s) to disk."
        ),
        Ok(Err(error)) => crate::log_as!(
            "app.config_store",
            error,
            "Failed to save sessions to disk: {error}"
        ),
        Err(error) => crate::log_as!(
            "app.config_store",
            error,
            "Failed to save sessions to disk: {error}"
        ),
    }
}

/// Stop every container of a session and remove its cleanroom storage, as `stop_session` does.
pub(in crate::api) async fn stop_session(app: &Shared, session_id: &str) {
    log::info!("[{session_id}] Stopping session...");
    super::cluster::notify_session_ended(app, session_id);
    let removed = app
        .sessions
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .shift_remove(session_id);
    app.running.opened(session_id);
    let Some(Value::Object(session)) = removed else {
        log::warn!("Attempted to stop session {session_id}, but it was not found in the database.");
        return;
    };
    let field = |name: &str| {
        session
            .get(name)
            .and_then(Value::as_str)
            .unwrap_or_default()
    };
    crate::audit::record(
        &app.settings.node_state_path,
        "stop",
        field("username"),
        &[
            ("session", json!(session_id)),
            (
                "app",
                session.get("app_name").cloned().unwrap_or(Value::Null),
            ),
        ],
    );
    let entries = session.get("container_registry").and_then(Value::as_object);
    let mut registry: Vec<(String, String)> = entries
        .into_iter()
        .flatten()
        .map(|(app_id, entry)| {
            let instance = entry["instance_id"].as_str().unwrap_or_default();
            (app_id.clone(), instance.to_owned())
        })
        .collect();
    if registry.is_empty() && session.contains_key("provider_app_id") {
        registry.push((
            field("provider_app_id").to_owned(),
            field("instance_id").to_owned(),
        ));
    }
    for (app_id, instance_id) in &registry {
        if let Err(error) = crate::backend::stop(app, instance_id).await {
            log::error!("[{session_id}] Failed to stop container for app {app_id}: {error}");
        }
    }
    crate::backend::release_session_network(app, session_id).await;
    save_sessions(app).await;
    let own = session
        .get("vpn")
        .filter(|vpn| crate::users::truthy(Some(vpn)));
    for entry in entries
        .into_iter()
        .flatten()
        .map(|(_, entry)| &entry["vpn"])
    {
        if crate::users::truthy(Some(entry))
            && entry.get("spoke_public_key") != own.and_then(|vpn| vpn.get("spoke_public_key"))
        {
            crate::vpn::gateways::release(app, entry).await;
        }
    }
    if let Some(own) = own {
        crate::vpn::gateways::release(app, own).await;
    }
    let ephemeral = ephemeral_base(app);
    let shared = Path::new(field("shared_files_path"));
    if !shared.as_os_str().is_empty()
        && !(shared.starts_with(&ephemeral) && shared != ephemeral)
        && !field("username").is_empty()
    {
        crate::filesync::push_later(app, field("username"), shared);
    }
    let mut paths = vec![
        field("host_mount_path").to_owned(),
        field("shared_files_path").to_owned(),
    ];
    paths.extend(
        session
            .get("cleanroom_homes")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|path| path.as_str().map(str::to_owned)),
    );
    let mut seen = std::collections::HashSet::new();
    for path in paths {
        let inside = Path::new(&path).starts_with(&ephemeral) && Path::new(&path) != ephemeral;
        if inside && seen.insert(path.clone()) {
            // Deleting a cleanroom home on network storage takes long; nobody waits for it.
            tokio::task::spawn_blocking(move || {
                let _ = crate::fsutil::remove_dir_all(Path::new(&path));
            });
        }
    }
    log::info!("[{session_id}] Session stopped and cleaned up successfully.");
}

/// Python's `html.escape`, quotes included.
pub(in crate::api) fn html_escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#x27;")
}

/// Seconds between two passes of [`end_shut_out_streams`].
const SHUT_OUT_SECONDS: u64 = 15;

/// Close the pages still connected to the sessions of users who may no longer use them, and the
/// sockets of their rooms: a stream is authorized as it opens, so one that was open would go on.
/// `before` counts the passes in a row that found a session so; one is acted on from its second,
/// so a directory that could not be read whole for a moment ends nothing.
pub(super) async fn end_shut_out_streams(
    app: &Shared,
    before: &mut std::collections::HashMap<String, u64>,
) {
    let mut shut_out: Vec<(String, Map<String, Value>)> = {
        let sessions = app
            .sessions
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        sessions
            .iter()
            .filter_map(|(session_id, data)| Some((session_id.clone(), data.as_object()?.clone())))
            .collect()
    };
    shut_out.retain(|(_, data)| owner_may_use(app, data).is_err());
    let closing = shut_out
        .iter()
        .filter_map(|(session_id, data)| Some((session_id, data, *before.get(session_id)?)))
        .map(async |(session_id, data, passes)| {
            app.rooms
                .close(session_id, &json!({ "type": "session_ended" }));
            match presence::close_pages(session_id, data).await {
                Some(0) => {}
                Some(closed) => {
                    log::info!("[{session_id}] Closed {closed} page(s): the user is inactive.");
                }
                None if passes == 1 => log::warn!(
                    "[{session_id}] The user is inactive, and the session's Selkies lists no pages \
                     to close: one that is open stays so until the session is stopped."
                ),
                None => {}
            }
        });
    futures_util::future::join_all(closing).await;
    *before = shut_out
        .into_iter()
        .map(|(session_id, _)| {
            let passes = before.get(&session_id).map_or(1, |passes| passes + 1);
            (session_id, passes)
        })
        .collect();
}

/// Seconds between two passes of [`reconcile_sessions`].
const RECONCILE_SECONDS: u64 = 30;
/// Between two looks at the VPN gateways sessions use, and at the router of the sessions' own
/// networks, whose sessions reach nothing while one is down.
const MEND_INTERVAL: std::time::Duration = std::time::Duration::from_secs(2);
/// The same while one is coming up.
const MEND_SOON: std::time::Duration = std::time::Duration::from_secs(1);

/// Stop sessions whose instance ended and remove instances no session references, as
/// `reconcile_sessions` does: an instance of another app in a room is dropped from its session
/// when it ends, a backend that cannot be asked skips the pass, and an unreferenced instance is
/// left alone for the backend's grace ([`crate::backend::orphan_grace`]), while a launch may still
/// own it. The sessions' own networks and the VPN gateways are kept in step with the sessions
/// after ([`crate::backend::reconcile_session_networks`], [`crate::vpn::gateways::reconcile`]). Sessions past their limits are ended first
/// ([`crate::quota::overdue`]), and the helper containers a killed server left are removed last
/// ([`crate::backend::reap_helpers`]). A node that runs no sessions needs no backend to ask.
pub(super) async fn reconcile_sessions(app: &Shared) {
    app.usage.tick(app);
    presence::watch(app, &crate::quota::watched(app)).await;
    for (session_id, reason) in crate::quota::overdue(app, presence::alone_seconds) {
        log::info!("[{session_id}] Ending the session: {reason}.");
        stop_session(app, &session_id).await;
    }
    let instance_name = app
        .running
        .host
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .instance_name
        .clone();
    let idle_frontend = !crate::cluster::runs_sessions(&app.settings)
        && app
            .sessions
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .is_empty();
    if idle_frontend && (crate::backend::kube(app).is_some() || !crate::docker::answers().await) {
        return;
    }
    let mut referenced = std::collections::HashSet::new();
    let mut changed = false;
    let pass = async {
        let owned = crate::backend::managed_instances(app, &instance_name).await?;
        let snapshot = app
            .sessions
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        for (session_id, data) in &snapshot {
            let instance = data["instance_id"].as_str().unwrap_or_default().to_owned();
            let registry: Vec<(String, String)> = data["container_registry"]
                .as_object()
                .into_iter()
                .flatten()
                .map(|(app_id, entry)| {
                    (
                        app_id.clone(),
                        entry["instance_id"].as_str().unwrap_or_default().to_owned(),
                    )
                })
                .collect();
            referenced.extend(registry.iter().map(|(_, id)| id.clone()));
            referenced.insert(instance.clone());
            if instance.is_empty() || !crate::backend::is_running(app, &instance).await? {
                log::info!("[{session_id}] Session instance ended; stopping the session.");
                stop_session(app, session_id).await;
                continue;
            }
            for (app_id, entry) in registry {
                if entry != instance && !crate::backend::is_running(app, &entry).await? {
                    log::info!("[{session_id}] Instance of app {app_id} ended.");
                    if let Some(Value::Object(registry)) = app
                        .sessions
                        .write()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .get_mut(session_id)
                        .and_then(|data| data.get_mut("container_registry"))
                    {
                        registry.shift_remove(&app_id);
                        changed = true;
                    }
                }
            }
        }
        Ok::<_, String>(owned)
    }
    .await;
    let owned = match pass {
        Ok(owned) => owned,
        Err(error) => {
            log::warn!("Could not reconcile sessions with the backend: {error}");
            return;
        }
    };
    if changed {
        save_sessions(app).await;
    }
    let cutoff = crate::running::now() - crate::backend::orphan_grace(app);
    for (instance, created) in owned {
        if !referenced.contains(&instance) && created < cutoff {
            log::info!("Removing instance {instance}, which no session references.");
            // A cleanroom's storage goes with it, as with a session that ends.
            let cleanroom = crate::backend::mounted_of(app, &instance, &ephemeral_base(app)).await;
            if let Err(error) = crate::backend::stop(app, &instance).await {
                log::error!("Could not remove instance {instance}: {error}");
                continue;
            }
            for path in cleanroom {
                let _ = crate::fsutil::remove_tree(path).await;
            }
        }
    }
    crate::backend::reconcile_session_networks(app).await;
    crate::vpn::gateways::reconcile(app).await;
    crate::backend::reap_helpers(app).await;
}

/// Write this node's usage.
async fn write_usage(app: &Shared) {
    let flushed = app.clone();
    let _ = tokio::task::spawn_blocking(move || {
        flushed
            .usage
            .flush(Path::new(&flushed.settings.cluster_path), &flushed.node_id);
    })
    .await;
}

/// Write this node's usage, and sync the shared files of its running sessions.
async fn flush_usage(app: &Shared) {
    write_usage(app).await;
    let ephemeral = ephemeral_base(app);
    let shared: std::collections::BTreeSet<(String, String)> = app
        .sessions
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .values()
        .filter_map(|data| {
            let username = data.get("username").and_then(Value::as_str)?;
            let path = data.get("shared_files_path").and_then(Value::as_str)?;
            let inside = Path::new(path).starts_with(&ephemeral) && Path::new(path) != ephemeral;
            (!username.is_empty() && !path.is_empty() && !inside)
                .then(|| (username.to_owned(), path.to_owned()))
        })
        .collect();
    for (username, path) in shared {
        crate::filesync::sync(app, &username, Path::new(&path)).await;
    }
}

/// Seconds a stop waits for the helper containers at work, within the ten Docker gives it.
const HELPERS_SECONDS: u64 = 5;

/// What the shutdown leaves done: this node's usage counted and written, and no helper container
/// begun and not removed.
pub(super) async fn shut_down(app: &Shared) {
    app.usage.tick(app);
    write_usage(app).await;
    crate::provider::helpers::settled(std::time::Duration::from_secs(HELPERS_SECONDS)).await;
}

/// Start the jobs of sessions and shares: the reconcile pass every [`RECONCILE_SECONDS`], the end
/// of shut-out users' streams every [`SHUT_OUT_SECONDS`], the router of the sessions' networks and
/// the VPN gateways looked at every [`MEND_INTERVAL`], the usage written and shared files synced
/// every `usage_flush_seconds`, and expired shares removed every
/// `share_cleanup_interval_seconds`.
pub(super) fn start_jobs(app: &Shared) {
    super::cluster::lapse_absent(app);
    let usage = app.clone();
    tokio::spawn(async move {
        let seconds = u64::try_from(usage.settings.usage_flush_seconds).unwrap_or(300);
        loop {
            tokio::time::sleep(std::time::Duration::from_secs(seconds.max(1))).await;
            flush_usage(&usage).await;
        }
    });
    let reconciled = app.clone();
    tokio::spawn(async move {
        let interval = std::time::Duration::from_secs(RECONCILE_SECONDS);
        loop {
            let (begun, mut mended) = (tokio::time::Instant::now(), false);
            while begun.elapsed() < interval {
                tokio::time::sleep(MEND_INTERVAL).await;
                // Once between two passes: one that ends again and again is started with those.
                mended = mended || crate::backend::mend_session_networks(&reconciled).await;
            }
            reconcile_sessions(&reconciled).await;
        }
    });
    let watched = app.clone();
    tokio::spawn(async move {
        let mut before = std::collections::HashMap::new();
        loop {
            tokio::time::sleep(std::time::Duration::from_secs(SHUT_OUT_SECONDS)).await;
            end_shut_out_streams(&watched, &mut before).await;
        }
    });
    let mended = app.clone();
    tokio::spawn(async move {
        loop {
            let coming = crate::vpn::gateways::mend(&mended).await;
            tokio::time::sleep(if coming { MEND_SOON } else { MEND_INTERVAL }).await;
        }
    });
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
fn query_refusal(kind: &'static str, name: &str, message: &str, input: Option<&str>) -> HttpError {
    super::apps::query_list(crate::form::query_detail(kind, name, message, input, None))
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
    let number = super::apps::query_number(Some(given), name, 0)?;
    if let Some(least) = least.filter(|least| number < *least) {
        return Err(super::apps::query_list(crate::form::query_detail(
            "greater_than_equal",
            name,
            &format!("Input should be greater than or equal to {least}"),
            Some(given),
            Some(json!({ "ge": least })),
        )));
    }
    if let Some(most) = most.filter(|most| number > *most) {
        return Err(super::apps::query_list(crate::form::query_detail(
            "less_than_equal",
            name,
            &format!("Input should be less than or equal to {most}"),
            Some(given),
            Some(json!({ "le": most })),
        )));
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
