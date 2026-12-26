// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The API, answered as the Python server's FastAPI application answers it.
//!
//! A refusal is `{"detail": ...}` with its status, as FastAPI's `HTTPException` writes it, and a
//! route nobody serves answers 404 `Not Found`, a method a route does not take 405 `Method Not
//! Allowed` with its `allow`.
//!
//! A path with one slash too many is sent on to the route's with a 307. A `GET` route takes no
//! `HEAD`.
//!
//! The routes of a key-file client are sealed ([`sealed`], the Python server's `EncryptedRoute`):
//! a request names its crypto session in `X-Session-ID` and its body is that session's envelope
//! ([`Document`]); the JSON a handler answers with is sealed for the session, and a refusal goes
//! back as it is. A request with no session that came through this node's proxy, so over TLS, is
//! of the plain lane and is answered as it is; any other is refused before the handler runs. A
//! request that is not a `GET` and carries `X-Idempotency-Key` runs once per session or
//! credential: a retry gets the first answer, waiting for it while the first still runs.
//!
//! [`SignedIn`] authenticates a request as `security.verify_token` does ([`credentials`]).

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::Router;
use axum::body::{Body, Bytes, to_bytes};
use axum::extract::{FromRequest, FromRequestParts, Query, Request, State};
use axum::http::request::Parts;
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{any, delete, get, post, put};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use base64::engine::{DecodePaddingMode, GeneralPurpose, GeneralPurposeConfig};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use tokio::sync::OnceCell;

use crate::e2ee::{self, Envelope};
use crate::jwt;
use crate::quota;
use crate::server::App;
use crate::users::{self, truthy};

/// The application's state, as the handlers take it.
type Shared = Arc<App>;

/// Marks a refusal, which a sealed route passes back as it is.
#[derive(Clone, Copy)]
struct Raised;

/// Marks the refusal of a write another node got in ahead of, which wakes the store's watcher.
#[derive(Clone, Copy)]
struct Conflicted;

/// A refusal: `{"detail": ...}` with its status, as FastAPI's `HTTPException` answers.
#[derive(Debug)]
pub struct HttpError {
    status: StatusCode,
    detail: Value,
}

impl HttpError {
    /// A refusal with a status and what it says.
    #[must_use]
    pub fn new(status: StatusCode, detail: &str) -> Self {
        Self {
            status,
            detail: Value::String(detail.to_owned()),
        }
    }
}

impl IntoResponse for HttpError {
    fn into_response(self) -> Response {
        let conflicted =
            self.status == StatusCode::CONFLICT && self.detail == crate::store::CONFLICT;
        let mut response =
            (self.status, json_body(&json!({ "detail": self.detail }))).into_response();
        response.extensions_mut().insert(Raised);
        if conflicted {
            response.extensions_mut().insert(Conflicted);
        }
        response
    }
}

/// A JSON answer as Starlette's `JSONResponse` writes one: compact, `application/json`.
fn json_body(value: &impl Serialize) -> Response {
    let body = serde_json::to_vec(value).unwrap_or_else(|_| b"null".to_vec());
    (
        [(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/json"),
        )],
        body,
    )
        .into_response()
}

/// A JSON answer with a status.
fn answer(status: StatusCode, value: &impl Serialize) -> Response {
    (status, json_body(value)).into_response()
}

/// The paths of the handshake, which take no session.
const HANDSHAKE_PATHS: [&str; 2] = ["/api/handshake/initiate", "/api/handshake/exchange"];
/// The one route a held user may call.
const STATUS_PATH: &str = "/api/admin/status";
/// Seconds an idempotent answer is kept.
const IDEMPOTENCY_SECONDS: u64 = 600;
/// What a sealed route answers a request with no session it may take.
const SESSION_REQUIRED: &str = "Secure session required. Encryption key missing or invalid.";

/// The API's routes.
pub fn router(app: Shared) -> Router {
    let admin_routes = Router::new()
        .route("/api/admin/data", post(accounts::management_data))
        .route("/api/admin/users", post(accounts::create_user))
        .route(
            "/api/admin/users/{username}",
            put(accounts::update_user).delete(accounts::delete_user),
        )
        .route(
            "/api/admin/users/{username}/approve",
            post(accounts::approve_user),
        )
        .route("/api/admin/admins", post(accounts::create_admin))
        .route(
            "/api/admin/admins/{username}",
            delete(accounts::delete_admin),
        )
        .route(
            "/api/admin/users/{username}/homedirs",
            get(accounts::user_homes).post(accounts::create_user_home),
        )
        .route(
            "/api/admin/users/{username}/homedirs/{home_name}",
            delete(accounts::delete_user_home),
        )
        .route(
            "/api/admin/admins/{username}/homedirs",
            get(accounts::admin_homes).post(accounts::create_admin_home),
        )
        .route(
            "/api/admin/admins/{username}/homedirs/{home_name}",
            delete(accounts::delete_admin_home),
        )
        .route("/api/admin/groups", post(accounts::create_group))
        .route(
            "/api/admin/groups/{group_name}",
            put(accounts::update_group).delete(accounts::delete_group),
        )
        .route(
            "/api/admin/users/{username}/keys",
            get(auth::list_user_keys).delete(auth::revoke_user_keys),
        )
        .route(
            "/api/admin/users/{username}/keys/{key_id}",
            delete(auth::revoke_user_key),
        )
        .route(
            "/api/admin/apps/stores",
            get(apps::list_stores).post(apps::add_store),
        )
        .route(
            "/api/admin/apps/stores/{store_name}",
            put(apps::update_store).delete(apps::delete_store),
        )
        .route("/api/admin/apps/available", get(apps::available_apps))
        .route(
            "/api/admin/apps/installed",
            get(apps::list_installed).post(apps::install_app),
        )
        .route(
            "/api/admin/apps/installed/{app_id}",
            put(apps::replace_app)
                .patch(apps::patch_app)
                .delete(apps::delete_app),
        )
        .route(
            "/api/admin/apps/installed/{app_id}/check_update",
            post(apps::check_update),
        )
        .route(
            "/api/admin/apps/installed/{app_id}/pull_latest",
            post(apps::pull_latest),
        )
        .route("/api/admin/apps/meta", post(apps::create_meta_app))
        .route(
            "/api/admin/apps/templates",
            get(apps::list_templates).post(apps::save_template),
        )
        .route(
            "/api/admin/apps/templates/{template_name}",
            delete(apps::delete_template),
        )
        .route(
            "/api/admin/branding",
            get(branding::read_brands)
                .put(branding::write_branding)
                .delete(branding::reset_branding),
        )
        .route(
            "/api/admin/branding/{kind}",
            post(branding::upload_picture).delete(branding::delete_picture),
        )
        .merge(manage::admin_routes())
        .merge(vpn::admin_routes())
        .merge(bakery::admin_routes())
        .merge(cluster::admin_routes())
        .layer(middleware::from_fn_with_state(
            app.clone(),
            accounts::announce_changes,
        ));
    let sealed_routes = Router::new()
        .route(STATUS_PATH, post(admin_status))
        .route("/api/sessions", get(my_sessions))
        .route(
            "/api/homedirs",
            get(accounts::my_homes).post(accounts::create_my_home),
        )
        .route(
            "/api/homedirs/{home_name}",
            delete(accounts::delete_my_home),
        )
        .route("/api/branding", get(branding::get_branding))
        .route("/api/applications", post(applications::list_applications))
        .route("/api/app_icon/{app_id}", get(applications::app_icon))
        .merge(manage::user_routes())
        .merge(cluster::user_routes())
        .merge(admin_routes)
        .merge(sessions::sealed(&app))
        .layer(middleware::from_fn_with_state(
            app.clone(),
            cluster::send_on,
        ))
        .layer(middleware::from_fn_with_state(app.clone(), sealed));
    let routes = Router::new()
        .route("/api/handshake/initiate", post(initiate))
        .route("/api/handshake/exchange", post(exchange))
        .route("/api/ui/version", get(ui_version))
        .route("/api/ui/template_schema", get(ui::get_template_schema))
        .route("/", get(ui::web_app))
        .route("/ui/", get(ui::web_app_moved).fallback(ui::ui_static))
        .route(
            "/ui/index.html",
            get(ui::web_app_moved).fallback(ui::ui_static),
        )
        .route(
            "/ui/manifest.webmanifest",
            get(ui::manifest).fallback(ui::ui_static),
        )
        .route(
            "/ui/opensearch.xml",
            get(ui::opensearch).fallback(ui::ui_static),
        )
        .route("/ui/{*path}", any(ui::ui_static))
        .route("/api/logos/{name}", get(applications::logo))
        .route("/app/{app_id}", get(entry::address_slash))
        .route("/app/{app_id}/", get(entry::address_page))
        .route("/app/{app_id}/manifest.json", get(entry::manifest))
        .route("/app/{app_id}/icon.png", get(entry::icon))
        .route("/api/branding/logo", get(branding::logo))
        .route("/api/branding/wallpaper", get(branding::wallpaper))
        .route("/api/auth/config", get(auth::sign_in_config))
        .route("/api/auth/proxy", get(auth::proxy_check))
        .route("/api/auth/key", post(auth::key_sign_in))
        .route("/api/auth/signout", post(auth::sign_out))
        .route("/api/auth/register", post(providers::register))
        .route("/api/auth/oidc/login", get(providers::oidc_login))
        .route("/api/auth/oidc/callback", get(providers::oidc_callback))
        .route(
            "/api/auth/oidc/backchannel-logout",
            post(providers::oidc_backchannel_logout),
        )
        .route(
            "/api/auth/oidc/frontchannel-logout",
            get(providers::oidc_frontchannel_logout),
        )
        .route("/api/auth/saml/login", get(providers::saml_login))
        .route("/api/auth/saml/acs", post(providers::saml_acs))
        .route("/api/auth/saml/done", get(providers::saml_done))
        .route("/api/auth/saml/metadata", get(providers::saml_metadata))
        .route(
            "/api/auth/saml/slo",
            get(providers::saml_logout).post(providers::saml_logout),
        )
        .route("/api/keys", get(auth::list_keys).post(auth::make_key))
        .route("/api/keys/{key_id}", delete(auth::revoke_key))
        // Static before a parameter in axum, where Starlette takes the routes in order.
        .route(
            "/api/keys/wake",
            post(auth::wake_keys).delete(auth::revoke_wake),
        )
        .merge(sealed_routes)
        .merge(manage::public_routes())
        .merge(cluster::open_routes())
        .merge(sessions::open())
        .fallback(not_found)
        .method_not_allowed_fallback(|| async {
            HttpError::new(StatusCode::METHOD_NOT_ALLOWED, "Method Not Allowed")
        })
        .with_state(app.clone());
    // Around the routing, not under it: `HEAD` is renamed before a route is chosen.
    Router::new()
        .fallback_service(routes)
        .layer(middleware::from_fn_with_state(app, as_starlette))
        .layer(middleware::from_fn(access_log))
        .layer(middleware::from_fn(to_its_end))
}

/// Run a request that changes something to its end, though its client goes away first: a proxy
/// that gave up on a long launch leaves it to be followed by its progress, and work cut off
/// halfway would leave its containers and its lease behind. The work can ask [`client_left`].
async fn to_its_end(request: Request, next: Next) -> Response {
    if request.method().is_safe() {
        return next.run(request).await;
    }
    let left = Arc::new(AtomicBool::new(false));
    let waiting = Waiting(left.clone());
    let ended = tokio::spawn(LEFT.scope(left, next.run(request))).await;
    drop(waiting);
    match ended {
        Ok(response) => response,
        Err(ended) => match ended.try_into_panic() {
            Ok(panic) => std::panic::resume_unwind(panic),
            // Only a server that stops cancels it.
            Err(_) => StatusCode::SERVICE_UNAVAILABLE.into_response(),
        },
    }
}

tokio::task_local! {
    /// Whether the client of the request a task answers went away.
    static LEFT: Arc<AtomicBool>;
}

/// Marks a request's client as gone when dropped, which its connection does as it closes.
struct Waiting(Arc<AtomicBool>);

impl Drop for Waiting {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

/// Whether the client of the request being answered has gone away.
fn client_left() -> bool {
    LEFT.try_with(|left| left.load(Ordering::Relaxed))
        .unwrap_or(false)
}

/// uvicorn's access line, which the Python server lets through at `DEBUG` alone (it mutes
/// uvicorn's loggers otherwise): `client - "METHOD path?query HTTP/1.1" status`.
async fn access_log(request: Request, next: Next) -> Response {
    if log::max_level() < log::LevelFilter::Debug {
        return next.run(request).await;
    }
    let peer = request
        .extensions()
        .get::<axum::extract::ConnectInfo<std::net::SocketAddr>>()
        .map(|info| info.0);
    let client = uvicorn_client(peer, request.headers())
        .map(|(host, port)| format!("{host}:{port}"))
        .unwrap_or_default();
    let target = request
        .uri()
        .path_and_query()
        .map_or("/", |target| target.as_str())
        .replace('"', "%22");
    let version = match request.version() {
        axum::http::Version::HTTP_10 => "1.0",
        _ => "1.1",
    };
    let socket = request
        .headers()
        .get(header::UPGRADE)
        .is_some_and(|upgrade| upgrade.as_bytes().eq_ignore_ascii_case(b"websocket"));
    let line = format!(
        "{client} - \"{} {target} HTTP/{version}\"",
        request.method()
    );
    let response = next.run(request).await;
    let status = response.status().as_u16();
    // uvicorn's websockets protocol logs a socket on its error logger, not as an access.
    match (socket, status) {
        (true, 101) => {
            crate::log_as!(
                "uvicorn.error",
                info,
                "{client} - \"WebSocket {target}\" [accepted]"
            );
            crate::log_as!("uvicorn.error", info, "connection open");
        }
        (true, status) => {
            crate::log_as!(
                "uvicorn.error",
                info,
                "{client} - \"WebSocket {target}\" {status}"
            );
        }
        (false, status) => crate::log_as!("uvicorn.access", info, "{line} {status}"),
    }
    response
}

/// The client uvicorn's `proxy_headers` gives a request: its peer, or for a peer at 127.0.0.1 or
/// ::1, the last address `X-Forwarded-For` names that is neither (the first where all are), with
/// the port it names or 0.
fn uvicorn_client(
    peer: Option<std::net::SocketAddr>,
    headers: &HeaderMap,
) -> Option<(String, u16)> {
    let peer = peer?;
    let host = match peer.ip() {
        std::net::IpAddr::V6(v6) => v6
            .to_ipv4_mapped()
            .map_or(std::net::IpAddr::V6(v6), std::net::IpAddr::V4),
        v4 => v4,
    };
    let trusted = |host: &str| {
        host.parse::<std::net::IpAddr>().is_ok_and(|address| {
            address == std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST)
                || address == std::net::IpAddr::V6(std::net::Ipv6Addr::LOCALHOST)
        })
    };
    let own = (host.to_string(), peer.port());
    if !trusted(&own.0) {
        return Some(own);
    }
    let forwarded: Vec<String> = headers
        .get_all("x-forwarded-for")
        .iter()
        .map(|value| {
            value
                .as_bytes()
                .iter()
                .map(|byte| char::from(*byte))
                .collect()
        })
        .collect();
    if forwarded.is_empty() {
        return Some(own);
    }
    let joined = forwarded.join(", ");
    let hosts: Vec<&str> = joined.split(',').map(str::trim).collect();
    let parse = |value: &str| -> (String, u16) {
        if let Some(rest) = value.strip_prefix('[') {
            return match rest.find(']') {
                None => (value.to_owned(), 0),
                Some(end) => match &rest[end + 1..] {
                    "" => (rest[..end].to_owned(), 0),
                    after => match after.strip_prefix(':') {
                        Some(port) => (rest[..end].to_owned(), port.parse().unwrap_or(0)),
                        None => (value.to_owned(), 0),
                    },
                },
            };
        }
        if value.matches(':').count() == 1
            && let Some((host, port)) = value.rsplit_once(':')
        {
            return match port.parse() {
                Ok(port) => (host.to_owned(), port),
                Err(_) => (value.to_owned(), 0),
            };
        }
        (value.to_owned(), 0)
    };
    let found = hosts
        .iter()
        .rev()
        .map(|value| parse(value))
        .find(|(host, _)| !trusted(host))
        .unwrap_or_else(|| parse(hosts[0]));
    Some(if found.0.is_empty() { own } else { found })
}

/// Start the jobs the server runs on a timer, as the Python server's lifespan starts them, and
/// with `cached`, for a start on the store catalogs of an earlier one, the refresh of those.
pub fn start_jobs(app: &Shared, cached: bool) {
    sessions::start_jobs(app);
    if cached {
        let app = app.clone();
        tokio::spawn(async move { apps::refresh_stores(&app).await });
    }
    apps::start_update_job(app);
    crate::prootapps::sync::reconcile(app);
    let baked = app.clone();
    tokio::spawn(async move {
        crate::bakery::builds::reconcile(&baked).await;
        loop {
            tokio::time::sleep(crate::bakery::builds::PRUNE_INTERVAL).await;
            crate::bakery::builds::prune(&baked).await;
        }
    });
    if crate::store::remote().is_some() {
        watch_store(app);
    } else if app.settings.watch_config_files {
        watch_paths(app);
    }
    let polled = app.clone();
    tokio::spawn(async move {
        loop {
            crate::cluster::peer::refresh_peers(&polled, std::time::Duration::from_secs(5), false)
                .await;
            let seconds = u64::try_from(polled.settings.peer_poll_seconds).unwrap_or(10);
            tokio::time::sleep(std::time::Duration::from_secs(seconds.max(1))).await;
        }
    });
}

/// The records' paths an administrator may edit on this node, each with its key in the store.
fn watch_targets(settings: &crate::settings::Settings) -> Vec<(std::path::PathBuf, &'static str)> {
    use std::path::PathBuf;
    let keys = std::path::Path::new(&settings.keys_base_path);
    vec![
        (
            PathBuf::from(&settings.installed_apps_path),
            "installed_apps.yml",
        ),
        (PathBuf::from(&settings.app_stores_path), "app_stores.yml"),
        (
            PathBuf::from(&settings.app_templates_path),
            "app_templates/",
        ),
        (
            PathBuf::from(&settings.proot_catalogs_path),
            "proot_catalogs.yml",
        ),
        (
            PathBuf::from(&settings.browser_policies_path),
            "browser_policies.yml",
        ),
        (
            PathBuf::from(&settings.collaboration_profiles_path),
            "collaboration_profiles.yml",
        ),
        (
            PathBuf::from(&settings.vpn_profiles_path),
            "vpn_profiles.yml",
        ),
        (PathBuf::from(&settings.bakery_path), "bakery/"),
        (keys.join("users"), "keys/users"),
        (keys.join("admins"), "keys/admins"),
        (PathBuf::from(&settings.groups_base_path), "groups/"),
        (PathBuf::from(&settings.cluster_path), "cluster/"),
        (PathBuf::from(&settings.branding_path), "branding/"),
        (PathBuf::from(&settings.dashboards_path), "dashboards/"),
    ]
}

/// The records whose files changed among `changed`, by their keys: a file target by its own
/// path unless it holds this server's last write, a directory by anything under it.
fn changed_keys(
    targets: &[(std::path::PathBuf, &'static str)],
    changed: &std::collections::HashSet<std::path::PathBuf>,
) -> std::collections::HashSet<String> {
    targets
        .iter()
        .filter(|(target, _)| {
            changed
                .iter()
                .any(|path| path == target || path.starts_with(target))
                && !(target.is_file() && crate::persistence::written_by_us(target))
        })
        .map(|(_, key)| (*key).to_owned())
        .collect()
}

/// Watch the records' files on this node and read again what an edit changed, as the Python
/// server's `persistence.watch_paths` does with `watch_config_files`: a batch of changes is taken
/// once quiet for 200 ms, or 500 ms after its first.
fn watch_paths(app: &Shared) {
    let targets: Vec<_> = watch_targets(&app.settings)
        .into_iter()
        .filter_map(|(target, key)| Some((std::path::absolute(&target).ok()?, key)))
        .collect();
    let (sender, mut events) = tokio::sync::mpsc::unbounded_channel();
    let watcher = notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
        use notify::EventKind;
        use notify::event::{MetadataKind, ModifyKind};
        // A file read, as a reload reads them, is no change: watchfiles passes over the same.
        if let Ok(event) = event
            && matches!(
                event.kind,
                EventKind::Create(_) | EventKind::Modify(_) | EventKind::Remove(_)
            )
            && !matches!(
                event.kind,
                EventKind::Modify(ModifyKind::Metadata(MetadataKind::AccessTime))
            )
        {
            let _ = sender.send(event.paths);
        }
    });
    let mut watcher = match watcher {
        Ok(watcher) => watcher,
        Err(error) => {
            crate::log_as!(
                "app.persistence",
                error,
                "Configuration watcher stopped unexpectedly: {error}"
            );
            return;
        }
    };
    let mut roots: Vec<std::path::PathBuf> = Vec::new();
    for (target, _) in &targets {
        let root = if target.is_dir() {
            target.clone()
        } else {
            target
                .parent()
                .map(std::path::Path::to_path_buf)
                .unwrap_or_default()
        };
        let _ = std::fs::create_dir_all(&root);
        if !roots.contains(&root) {
            roots.push(root);
        }
    }
    for root in &roots {
        if let Err(error) =
            notify::Watcher::watch(&mut watcher, root, notify::RecursiveMode::Recursive)
        {
            log::error!("Could not watch {}: {error}", root.display());
        }
    }
    let mut named: Vec<String> = targets
        .iter()
        .map(|(target, _)| target.display().to_string())
        .collect();
    named.sort();
    crate::log_as!(
        "app.persistence",
        info,
        "Watching configuration paths for changes: {}",
        named.join(", ")
    );
    let watched = app.clone();
    tokio::spawn(async move {
        let _watcher = watcher;
        while let Some(first) = events.recv().await {
            let mut changed: std::collections::HashSet<std::path::PathBuf> =
                first.into_iter().collect();
            // watchfiles' step and debounce: a batch ends after 200 ms without a change, or 500 ms
            // after its first.
            let ends = tokio::time::Instant::now() + std::time::Duration::from_millis(500);
            loop {
                let quiet =
                    (tokio::time::Instant::now() + std::time::Duration::from_millis(200)).min(ends);
                match tokio::time::timeout_at(quiet, events.recv()).await {
                    Ok(Some(more)) => changed.extend(more),
                    _ => break,
                }
            }
            let keys = changed_keys(&targets, &changed);
            if !keys.is_empty() {
                cluster::reload(&watched, &keys).await;
            }
        }
    });
}

/// Poll the remote store and read again what another node changed, every `store_poll_seconds` or
/// at once when woken, as the Python server's `persistence.watch_store` does. A node that started
/// on its copy of the records, the store away, writes its own record once the store answers.
fn watch_store(app: &Shared) {
    let watched = app.clone();
    crate::log_as!(
        "app.persistence",
        info,
        "Polling the object store for changes every {} s.",
        app.settings.store_poll_seconds
    );
    tokio::spawn(async move {
        let mut pending = !crate::store::remote().is_some_and(|store| store.reachable());
        loop {
            let changed = tokio::task::spawn_blocking(|| {
                crate::store::remote().map(|store| {
                    let changed = store.changed();
                    store.forget_reads(&changed);
                    (changed, store.reachable())
                })
            })
            .await
            .ok()
            .flatten();
            if let Some((changed, reachable)) = changed {
                if pending && reachable {
                    pending = !catch_up(&watched).await;
                }
                if !changed.is_empty() {
                    cluster::reload(&watched, &changed).await;
                }
            }
            let seconds = u64::try_from(watched.settings.store_poll_seconds).unwrap_or(15);
            let _ = tokio::time::timeout(
                std::time::Duration::from_secs(seconds.max(1)),
                watched.cluster.store_wake.notified(),
            )
            .await;
        }
    });
}

/// Finish what a start without the store left undone, and read again everything it served from
/// its copy, as the Python server's `_catch_up` does: whether it did.
async fn catch_up(app: &Shared) -> bool {
    let records = app.clone();
    let synced = tokio::task::spawn_blocking(move || {
        crate::store::verify().map_err(|error| error.to_string())?;
        let settings = &records.settings;
        records
            .keys
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .ensure_root_key(
                &settings.root_key,
                std::path::Path::new(&settings.root_key_path),
            )
            .map_err(|error| error.to_string())?;
        crate::cluster::register_self(&records);
        crate::cluster::apply_registry(&records);
        crate::cluster::adopt_local_homes(&records);
        Ok::<(), String>(())
    })
    .await
    .unwrap_or_else(|error| Err(error.to_string()));
    if let Err(error) = synced {
        log::warn!("Could not catch up with the shared records: {error}");
        return false;
    }
    let every = [
        "installed_apps.yml",
        "app_stores.yml",
        "app_templates/",
        "proot_catalogs.yml",
        "browser_policies.yml",
        "collaboration_profiles.yml",
        "vpn_profiles.yml",
        "bakery/",
        "keys/users",
        "keys/admins",
        "groups/",
        "cluster/",
        "branding/",
        "dashboards/",
    ];
    // As `_catch_up` raises at a record it cannot read: the next round tries again.
    let failed =
        cluster::read_again(app, &every.iter().map(|key| (*key).to_owned()).collect()).await;
    if let Some((_, error)) = failed.first() {
        log::warn!("Could not catch up with the shared records: {error}");
        return false;
    }
    log::info!("The shared records answer again; this node caught up with them.");
    true
}

/// What the shutdown leaves done once the server stopped listening: the catalogs' syncs stopped,
/// this node's usage counted and written.
pub async fn shut_down(app: &Shared) {
    log::info!("API server shutting down...");
    crate::prootapps::sync::stop(app);
    crate::bakery::builds::stop(app);
    sessions::shut_down(app).await;
    log::info!("Background tasks stopped.");
}

/// The sessions reconciled with the backend, as the start does it before it listens.
pub async fn reconcile_sessions(app: &Shared) {
    sessions::reconcile_sessions(app).await;
}

/// The paths of the routes, `{}` for a segment a parameter takes, each with the methods of the
/// route the Python server registers first on it, which Starlette's `allow` names alone.
const ROUTES: &[(&str, &str)] = &[
    ("/api/handshake/initiate", "POST"),
    ("/api/handshake/exchange", "POST"),
    ("/api/ui/version", "GET"),
    (STATUS_PATH, "POST"),
    ("/api/sessions", "GET"),
    ("/api/homedirs", "GET"),
    ("/api/homedirs/{}", "DELETE"),
    ("/api/admin/data", "POST"),
    ("/api/admin/users", "POST"),
    ("/api/admin/users/{}", "PUT"),
    ("/api/admin/users/{}/approve", "POST"),
    ("/api/admin/users/{}/homedirs", "GET"),
    ("/api/admin/users/{}/homedirs/{}", "DELETE"),
    ("/api/admin/admins", "POST"),
    ("/api/admin/admins/{}", "DELETE"),
    ("/api/admin/admins/{}/homedirs", "GET"),
    ("/api/admin/admins/{}/homedirs/{}", "DELETE"),
    ("/api/admin/groups", "POST"),
    ("/api/admin/groups/{}", "PUT"),
    ("/api/auth/config", "GET"),
    ("/api/auth/proxy", "GET"),
    ("/api/auth/key", "POST"),
    ("/api/auth/signout", "POST"),
    ("/api/auth/oidc/login", "GET"),
    ("/api/auth/oidc/callback", "GET"),
    ("/api/auth/oidc/backchannel-logout", "POST"),
    ("/api/auth/oidc/frontchannel-logout", "GET"),
    ("/api/auth/saml/login", "GET"),
    ("/api/auth/saml/acs", "POST"),
    ("/api/auth/saml/done", "GET"),
    ("/api/auth/saml/metadata", "GET"),
    ("/api/auth/saml/slo", "GET, POST"),
    ("/api/auth/register", "POST"),
    ("/api/keys", "GET"),
    ("/api/keys/{}", "DELETE"),
    ("/api/keys/wake", "POST"),
    ("/api/admin/users/{}/keys", "GET"),
    ("/api/admin/users/{}/keys/{}", "DELETE"),
    ("/api/applications", "POST"),
    ("/api/app_icon/{}", "GET"),
    ("/api/logos/{}", "GET"),
    ("/api/admin/apps/stores", "GET"),
    ("/api/admin/apps/stores/{}", "PUT"),
    ("/api/admin/apps/available", "GET"),
    ("/api/admin/apps/installed", "GET"),
    ("/api/admin/apps/installed/{}", "PUT"),
    ("/api/admin/apps/installed/{}/check_update", "POST"),
    ("/api/admin/apps/installed/{}/pull_latest", "POST"),
    ("/api/admin/apps/meta", "POST"),
    ("/api/ui/template_schema", "GET"),
    ("/ui/manifest.webmanifest", "GET"),
    ("/ui/opensearch.xml", "GET"),
    ("/", "GET"),
    ("/ui/", "GET"),
    ("/ui/index.html", "GET"),
    ("/app/{}", "GET"),
    ("/app/{}/", "GET"),
    ("/app/{}/manifest.json", "GET"),
    ("/app/{}/icon.png", "GET"),
    ("/api/branding/logo", "GET"),
    ("/api/branding/wallpaper", "GET"),
    ("/api/branding", "GET"),
    ("/api/admin/apps/templates", "GET"),
    ("/api/admin/apps/templates/{}", "DELETE"),
    ("/api/admin/branding", "GET"),
    ("/api/admin/branding/{}", "POST"),
];

/// The first route whose path a request's is, a parameter taking any one segment that is not
/// empty: the methods Starlette's `allow` names for it.
fn route_of(path: &str) -> Option<&'static str> {
    let mut all = ROUTES
        .iter()
        .chain(manage::routes())
        .chain(vpn::ROUTES)
        .chain(bakery::ROUTES)
        .chain(cluster::ROUTES)
        .chain(sessions::ROUTES);
    all.find_map(|(pattern, methods)| {
        let (mut given, mut wanted) = (path.split('/'), pattern.split('/'));
        loop {
            match (given.next(), wanted.next()) {
                (None, None) => return Some(*methods),
                (Some(segment), Some("{}")) if !segment.is_empty() => {}
                (Some(segment), Some("{uuid}")) if crate::running::is_uuid(segment) => {}
                (Some(_), Some("{*}")) => return Some(*methods),
                (Some(segment), Some(expected)) if segment == expected => {}
                _ => return None,
            }
        }
    })
}

/// A path nobody serves: 404, or, where the path with its final slash taken off or put on is a
/// route's, a 307 there, as Starlette's `redirect_slashes` answers.
async fn not_found(request: Request) -> Response {
    let path = request.uri().path();
    let scheme = scheme_of(&request);
    let other = match path.strip_suffix('/') {
        Some(stripped) => stripped.to_owned(),
        None => format!("{path}/"),
    };
    if path != "/" && route_of(&other).is_some() {
        let stripped = other.as_str();
        let host = header_text(request.headers(), "host").unwrap_or_default();
        let query = request
            .uri()
            .query()
            .map(|query| format!("?{query}"))
            .unwrap_or_default();
        if let Ok(location) = HeaderValue::from_str(&format!("{scheme}://{host}{stripped}{query}"))
        {
            return (
                StatusCode::TEMPORARY_REDIRECT,
                [(header::LOCATION, location)],
            )
                .into_response();
        }
    }
    HttpError::new(StatusCode::NOT_FOUND, "Not Found").into_response()
}

/// The scheme a request arrived with: `X-Forwarded-Proto` where the loopback proxy sends it, as
/// uvicorn's `proxy_headers` believes it from `127.0.0.1` and `::1` alone, `http` otherwise.
#[derive(Clone)]
struct Scheme(String);

fn scheme_of(request: &Request) -> String {
    request
        .extensions()
        .get::<Scheme>()
        .map_or_else(|| "http".to_owned(), |scheme| scheme.0.clone())
}

/// The scheme [`Scheme`] gives a request from its peer and headers.
fn forwarded_scheme(request: &Request) -> Option<String> {
    let peer = request
        .extensions()
        .get::<axum::extract::ConnectInfo<std::net::SocketAddr>>()?
        .0
        .ip();
    let peer = match peer {
        std::net::IpAddr::V6(v6) => v6.to_ipv4_mapped().map_or(peer, std::net::IpAddr::V4),
        v4 => v4,
    };
    if !matches!(peer.to_string().as_str(), "127.0.0.1" | "::1") {
        return None;
    }
    let value = request
        .headers()
        .get_all("x-forwarded-proto")
        .iter()
        .next_back()?
        .to_str()
        .ok()?
        .trim()
        .to_owned();
    matches!(value.as_str(), "http" | "https" | "ws" | "wss").then_some(value)
}

mod accounts;
mod applications;
pub(crate) mod apps;
mod auth;
mod bakery;
mod branding;
mod cluster;
mod credentials;
mod dashboards;
mod entry;
mod forms;
mod manage;
mod policies;
mod profiles;
mod proot;
mod providers;
pub mod proxy_auth;
pub(crate) use providers::quoteattr;
mod sessions;
mod ui;

pub(crate) use sessions::launch::available_gpus;
mod vpn;

/// What a decoded path escapes again: what a URI's path cannot hold, and `%`.
const PATH_ESCAPED: &percent_encoding::AsciiSet = &percent_encoding::CONTROLS
    .add(b' ')
    .add(b'"')
    .add(b'#')
    .add(b'%')
    .add(b'<')
    .add(b'>')
    .add(b'?')
    .add(b'[')
    .add(b'\\')
    .add(b']')
    .add(b'^')
    .add(b'`')
    .add(b'{')
    .add(b'|')
    .add(b'}');

/// Starlette's routing where axum's differs: a `GET` route takes no `HEAD`, so `HEAD` is answered
/// as a method no route takes, `allow` names the methods of the first route on the path alone, and
/// routes are matched on the path decoded.
async fn as_starlette(State(app): State<Shared>, mut request: Request, next: Next) -> Response {
    let original = ui::Original(request.method().clone());
    request.extensions_mut().insert(original);
    let raw = request
        .uri()
        .path_and_query()
        .map_or_else(|| request.uri().path().to_owned(), ToString::to_string);
    request.extensions_mut().insert(RawTarget(raw));
    let request = match peer_body(&app, request).await {
        Ok(request) => request,
        Err(refused) => return refused.into_response(),
    };
    let mut request = request;
    if request.method() == Method::HEAD {
        // A method no route serves; hyper still answers the client's `HEAD` with no body.
        *request.method_mut() = Method::OPTIONS;
    }
    if request.uri().path().contains('%') {
        // uvicorn decodes the path before Starlette matches it: the routing sees it decoded, and
        // what a URI cannot hold, `%` included, escaped again for the path parameters to decode.
        let decoded =
            percent_encoding::percent_decode_str(request.uri().path()).decode_utf8_lossy();
        let path = percent_encoding::utf8_percent_encode(&decoded, PATH_ESCAPED).to_string();
        let query = request
            .uri()
            .query()
            .map(|query| format!("?{query}"))
            .unwrap_or_default();
        if let Ok(uri) = format!("{path}{query}").parse() {
            *request.uri_mut() = uri;
        }
    }
    let first = route_of(request.uri().path());
    if let Some(scheme) = forwarded_scheme(&request) {
        request.extensions_mut().insert(Scheme(scheme));
    }
    let mut response = next.run(request).await;
    if response.extensions().get::<Conflicted>().is_some() {
        // What this node holds of the record is stale: read what the other node wrote now.
        app.cluster.store_wake.notify_one();
    }
    let mounted = response.extensions().get::<ui::Mounted>().is_some();
    if mounted && response.status() != StatusCode::METHOD_NOT_ALLOWED {
        // axum names a method router's methods on what its fallback answers; the mount's
        // answers carry no `allow` but its refusal's.
        response.headers_mut().remove(header::ALLOW);
    }
    if response.headers().contains_key(header::ALLOW)
        && !mounted
        && let Some(methods) = first
    {
        response
            .headers_mut()
            .insert(header::ALLOW, HeaderValue::from_static(methods));
    }
    response
}

/// The path and query of a request as they came in, before the routing decoded them, which a
/// peer token's signature binds.
#[derive(Clone)]
struct RawTarget(String);

/// The body of another node's request whose token binds it, read before the routes take it.
#[derive(Clone)]
struct PeerBody(Bytes);

/// A request an approved node signed on the peer listener with its body bound, the body kept for
/// the signature check; any other's body is left to its route.
async fn peer_body(app: &App, request: Request) -> Result<Request, HttpError> {
    let claims = header_text(request.headers(), "authorization")
        .and_then(|value| value.strip_prefix(crate::cluster::SCHEME))
        .and_then(|rest| rest.strip_prefix(' '))
        .and_then(|token| jwt::unverified_claims(token).ok());
    let bound = claims.is_some_and(|claims| {
        let issuer = crate::yaml::python_str(claims.get("iss").unwrap_or(&Value::Null));
        claims.get("b").and_then(Value::as_str) != Some("-")
            && crate::cluster::peer::on_peer_listener(app, request.headers())
            && app.cluster.is_approved(Some(&issuer))
    });
    if !bound {
        return Ok(request);
    }
    let (mut parts, body) = request.into_parts();
    let body = to_bytes(body, usize::MAX).await.map_err(|_| {
        HttpError::new(
            StatusCode::BAD_REQUEST,
            "The request body could not be read.",
        )
    })?;
    parts.extensions.insert(PeerBody(body.clone()));
    Ok(Request::from_parts(parts, Body::from(body)))
}

fn header_text<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers.get(name).and_then(|value| value.to_str().ok())
}

/// Whether a request is of the plain lane: no crypto session, and through this node's proxy.
fn is_plain(app: &App, headers: &HeaderMap) -> bool {
    header_text(headers, "x-session-id").is_none_or(str::is_empty)
        && app.via_proxy(header_text(headers, "x-sealskin-secret"))
}

/// An answer a sealed route kept: its status, body, and type, and whether it was a refusal.
#[derive(Clone)]
struct Captured {
    status: StatusCode,
    body: Bytes,
    content_type: String,
    raised: bool,
    conflicted: bool,
}

/// An idempotent answer, running or kept, and when it was first asked for.
type Pending = (Instant, Arc<OnceCell<Captured>>);

/// The idempotent answers, kept and running.
#[derive(Default)]
struct Idempotency {
    cells: Mutex<HashMap<String, Pending>>,
}

static IDEMPOTENCY: std::sync::LazyLock<Idempotency> =
    std::sync::LazyLock::new(Idempotency::default);

async fn capture(next: Next, request: Request) -> Captured {
    let response = next.run(request).await;
    let raised = response.extensions().get::<Raised>().is_some();
    let conflicted = response.extensions().get::<Conflicted>().is_some();
    let status = response.status();
    let content_type = header_text(response.headers(), "content-type")
        .unwrap_or_default()
        .to_owned();
    let body = to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap_or_default();
    Captured {
        status,
        body,
        content_type,
        raised,
        conflicted,
    }
}

/// The credential a plain request is signed in by: every header one may be, the trusted proxy's
/// included.
fn plain_principal(app: &App, headers: &HeaderMap) -> String {
    let mut names = vec!["cookie", "authorization", "x-sealskin-remote"];
    for name in [
        &app.settings.proxy_auth_user_header,
        &app.settings.proxy_auth_groups_header,
    ] {
        if !name.trim().is_empty() {
            names.push(name.trim());
        }
    }
    let credential: Vec<String> = names
        .iter()
        .map(|name| format!("{name}={}", header_text(headers, name).unwrap_or_default()))
        .collect();
    let hash =
        aws_lc_rs::digest::digest(&aws_lc_rs::digest::SHA256, credential.join("\0").as_bytes());
    let hex: String = hash
        .as_ref()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    format!("plain:{hex}")
}

/// The Python server's `EncryptedRoute` (see the module's account).
async fn sealed(State(app): State<Shared>, request: Request, next: Next) -> Response {
    let headers = request.headers().clone();
    let path = request.uri().path().to_owned();
    let session_id = header_text(&headers, "x-session-id")
        .unwrap_or_default()
        .to_owned();
    let key = if session_id.is_empty() {
        None
    } else {
        app.crypto.touch(&session_id)
    };
    let plain = is_plain(&app, &headers);
    if !HANDSHAKE_PATHS.contains(&path.as_str()) && key.is_none() && !plain {
        crate::log_as!(
            "app.security",
            warn,
            "Security: Request to {path} has invalid/missing session key."
        );
        return answer(
            StatusCode::BAD_REQUEST,
            &json!({ "detail": SESSION_REQUIRED }),
        );
    }
    let idempotency_key = header_text(&headers, "x-idempotency-key")
        .unwrap_or_default()
        .trim()
        .to_owned();
    let captured = if (key.is_some() || plain)
        && !idempotency_key.is_empty()
        && request.method() != Method::GET
    {
        let principal = if plain {
            plain_principal(&app, &headers)
        } else {
            session_id.clone()
        };
        let cache_key = format!("{principal}:{}:{path}:{idempotency_key}", request.method());
        let cell = {
            let mut cells = IDEMPOTENCY
                .cells
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let limit = Duration::from_secs(IDEMPOTENCY_SECONDS);
            cells.retain(|_, (stamp, cell)| stamp.elapsed() < limit || !cell.initialized());
            let cell = cells.get(&cache_key).map(|(_, cell)| cell.clone());
            if let Some(cell) = &cell {
                let key: String = idempotency_key.chars().take(8).collect();
                if cell.initialized() {
                    crate::log_as!(
                        "app.security",
                        info,
                        "Idempotent replay for {path} (key {key})"
                    );
                } else {
                    crate::log_as!(
                        "app.security",
                        info,
                        "Idempotent wait for in-flight {path} (key {key})"
                    );
                }
            }
            cell.unwrap_or_else(|| {
                let cell = Arc::new(OnceCell::new());
                cells.insert(cache_key.clone(), (Instant::now(), cell.clone()));
                cell
            })
        };
        let captured = cell.get_or_init(|| capture(next, request)).await.clone();
        // A refusal or a failure is not kept: the retry runs again.
        if captured.raised || captured.status.is_server_error() {
            IDEMPOTENCY
                .cells
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .remove(&cache_key);
        }
        captured
    } else {
        capture(next, request).await
    };
    if captured.raised {
        return rebuilt(&captured);
    }
    let is_json = captured.content_type.starts_with("application/json");
    if plain || !(is_json && !captured.body.is_empty()) {
        return rebuilt(&captured);
    }
    if let Some(key) = key {
        return match e2ee::seal(&key, &captured.body) {
            Some(envelope) => answer(captured.status, &envelope),
            None => {
                crate::log_as!(
                    "app.security",
                    error,
                    "Encryption Error for {path}: the session's key does not seal"
                );
                answer(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    &json!({ "detail": "Encryption failed server-side." }),
                )
            }
        };
    }
    crate::log_as!(
        "app.security",
        error,
        "Security Block: Prevented unencrypted JSON response for {path}."
    );
    answer(
        StatusCode::BAD_REQUEST,
        &json!({ "detail": SESSION_REQUIRED }),
    )
}

/// A kept answer as the Python server rebuilds it: its status, body, and type alone.
fn rebuilt(captured: &Captured) -> Response {
    let mut response = (captured.status, Body::from(captured.body.clone())).into_response();
    if let Ok(value) = HeaderValue::from_str(&captured.content_type)
        && !captured.content_type.is_empty()
    {
        response.headers_mut().insert(header::CONTENT_TYPE, value);
    }
    if captured.conflicted {
        response.extensions_mut().insert(Conflicted);
    }
    response
}

/// A request's JSON body, opened from the session's envelope or, on the plain lane, as it came.
pub struct Document(pub Map<String, Value>);

impl FromRequest<Shared> for Document {
    type Rejection = HttpError;

    async fn from_request(request: Request, app: &Shared) -> Result<Self, Self::Rejection> {
        let headers = request.headers().clone();
        let body = to_bytes(request.into_body(), usize::MAX)
            .await
            .map_err(|_| {
                HttpError::new(StatusCode::BAD_REQUEST, "The request body is not JSON.")
            })?;
        if is_plain(app, &headers) {
            return match serde_json::from_slice(&body) {
                Ok(Value::Object(document)) => Ok(Self(document)),
                Ok(_) => Err(HttpError::new(
                    StatusCode::BAD_REQUEST,
                    "The request body is not a JSON object.",
                )),
                Err(_) => Err(HttpError::new(
                    StatusCode::BAD_REQUEST,
                    "The request body is not JSON.",
                )),
            };
        }
        let crypto_session = header_text(&headers, "x-session-id").unwrap_or_default();
        let key = (!crypto_session.is_empty())
            .then(|| app.crypto.touch(crypto_session))
            .flatten();
        let key = key.ok_or_else(|| {
            HttpError::new(StatusCode::BAD_REQUEST, "Invalid or missing session ID")
        })?;
        let refused = |why: &str| {
            crate::log_as!(
                "app.security",
                warn,
                "Failed to decrypt request for session {}...: {why}",
                crypto_session.get(..8).unwrap_or(crypto_session)
            );
            HttpError::new(StatusCode::BAD_REQUEST, "Failed to decrypt request")
        };
        let envelope: Envelope =
            serde_json::from_slice(&body).map_err(|error| refused(&error.to_string()))?;
        let plaintext = e2ee::open(&key, &envelope)
            .ok_or_else(|| refused("the envelope does not open with the session's key"))?;
        // Python's `json.loads` of the plaintext may be any document; the routes take objects.
        match serde_json::from_slice(&plaintext) {
            Ok(Value::Object(document)) => Ok(Self(document)),
            Ok(_) => Err(refused("the request is not a JSON object")),
            Err(error) => Err(refused(&error.to_string())),
        }
    }
}

/// An authenticated caller, as `security.verify_token` gives it.
#[derive(Clone, Debug)]
pub struct SignedIn {
    /// The name.
    pub username: String,
    /// An administrator.
    pub is_admin: bool,
    /// Waits for an administrator to place it in a group.
    pub held: bool,
    /// The settings its requests run under.
    pub effective: Map<String, Value>,
    /// The groups it is in.
    pub groups: Vec<String>,
    /// The groups the identity provider or proxy named, sorted.
    pub provider_groups: Vec<String>,
    /// How it signed in: `key`, `app_key`, `root`, `oidc`, `saml`, or `proxy`.
    pub via: String,
    /// When a web sign-in ends.
    pub expires: Option<f64>,
    /// The id of the web sign-in.
    pub sid: Option<String>,
    /// The id of the application key.
    pub key_id: Option<String>,
    /// Sent on by another node, which this node answers itself.
    pub forwarded: bool,
}

/// What a held user's requests would run under: nothing, until an administrator lets them in.
fn held_settings() -> Map<String, Value> {
    let Value::Object(held) = json!({
        "persistent_storage": false,
        "public_sharing": false,
        "edit_templates": false,
        "gpu": false,
        "home_migration": false,
        "session_limit": 0,
        "pools": [],
        "vpn": false,
    }) else {
        unreachable!("an object literal")
    };
    held
}

/// The record of an authenticated user, or the refusal of an unknown or inactive one; the
/// Python server's `_signed_in`.
fn signed_in(
    app: &App,
    username: &str,
    via: &str,
    provider_groups: &[Value],
    admin: bool,
) -> Result<SignedIn, HttpError> {
    let directory = app
        .users
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let user = directory
        .get(username)
        .ok_or_else(|| HttpError::new(StatusCode::UNAUTHORIZED, "Invalid token."))?;
    let mut effective = directory.effective_settings(username, Some(provider_groups));
    let is_admin = user.is_admin || admin || truthy(effective.get("admin"));
    let mut held = false;
    if is_admin {
        let mut admin_settings = users::default_user_settings();
        admin_settings.insert("admin".into(), Value::Bool(true));
        let groups = effective
            .get("groups")
            .filter(|groups| truthy(Some(groups)))
            .cloned()
            .unwrap_or_else(|| json!([]));
        admin_settings.insert("groups".into(), groups);
        admin_settings.insert(
            "proot_catalog".into(),
            effective
                .get("proot_catalog")
                .cloned()
                .unwrap_or(Value::Null),
        );
        let profiles = effective
            .get("collaboration_profiles")
            .filter(|profiles| truthy(Some(profiles)))
            .cloned();
        admin_settings.insert(
            "collaboration_profiles".into(),
            profiles.unwrap_or_else(|| json!([])),
        );
        for key in users::APP_KEY_SETTINGS {
            if let Some(value) = effective.get(key) {
                admin_settings.insert(key.into(), value.clone());
            }
        }
        effective = admin_settings;
    } else if !truthy(effective.get("active")) {
        return Err(HttpError::new(
            StatusCode::FORBIDDEN,
            "User account is inactive.",
        ));
    } else if directory.held(username, Some(provider_groups)) {
        held = true;
        effective.extend(held_settings());
    }
    let text_list = |value: Option<&Value>| -> Vec<String> {
        value
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| item.as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default()
    };
    let mut provider: Vec<String> = provider_groups
        .iter()
        .filter_map(|group| group.as_str().map(str::to_owned))
        .collect();
    provider.sort();
    Ok(SignedIn {
        username: username.to_owned(),
        is_admin,
        held,
        groups: text_list(effective.get("groups")),
        effective,
        provider_groups: provider,
        via: via.to_owned(),
        expires: None,
        sid: None,
        key_id: None,
        forwarded: false,
    })
}

fn now() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0.0, |elapsed| elapsed.as_secs_f64())
}

/// A key-file client's signed token; the Python server's `_key_user`.
fn key_user(app: &App, headers: &HeaderMap) -> Result<SignedIn, HttpError> {
    let authorization = header_text(headers, "authorization").unwrap_or_default();
    let token = match authorization.strip_prefix("Bearer ") {
        Some(token) if app.settings.legacy_auth => token,
        _ => {
            return Err(HttpError::new(
                StatusCode::UNAUTHORIZED,
                "Authorization header missing or invalid",
            ));
        }
    };
    let claims = jwt::unverified_claims(token)
        .map_err(|_| HttpError::new(StatusCode::UNAUTHORIZED, "Invalid token format."))?;
    let username = claims
        .get("sub")
        .and_then(Value::as_str)
        .filter(|name| !name.is_empty())
        .ok_or_else(|| HttpError::new(StatusCode::UNAUTHORIZED, "Token missing username claim."))?;
    let user = app
        .users
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(username);
    let public_key = user
        .map(|user| user.public_key)
        .filter(|key| !key.is_empty())
        .ok_or_else(|| HttpError::new(StatusCode::UNAUTHORIZED, "Invalid token."))?;
    let refused = || {
        HttpError::new(
            StatusCode::UNAUTHORIZED,
            "Invalid token signature or claims.",
        )
    };
    let der = crate::keys::public_key_der(&public_key).map_err(|_| refused())?;
    let claims = jwt::verify(token, &der, now()).map_err(|_| refused())?;
    // The token rides outside the envelope, so it names the crypto session it was signed for.
    match claims.get("sid") {
        None | Some(Value::Null) => {
            if !app.via_proxy(header_text(headers, "x-sealskin-secret")) {
                return Err(HttpError::new(
                    StatusCode::UNAUTHORIZED,
                    "Token names no session.",
                ));
            }
        }
        Some(sid) => {
            let sid = match sid {
                Value::String(text) => text.clone(),
                other => other.to_string(),
            };
            let given = header_text(headers, "x-session-id").unwrap_or_default();
            if aws_lc_rs::constant_time::verify_slices_are_equal(sid.as_bytes(), given.as_bytes())
                .is_err()
            {
                return Err(HttpError::new(
                    StatusCode::UNAUTHORIZED,
                    "Token names another session.",
                ));
            }
        }
    }
    signed_in(app, username, "key", &[], false)
}

/// Where the extractor that signs a request in leaves the caller's name for a middleware around
/// the handler, so a request is authenticated once.
#[derive(Clone, Default)]
struct Caller(Arc<Mutex<Option<String>>>);

/// The user a request another node sent on acts as, once its peer token is verified.
#[derive(Clone)]
struct Forwarded(SignedIn);

/// A query read into `T` as Starlette's `QueryParams` hands a model its values: each name's last.
pub(crate) struct LastQuery<T>(pub T);

impl<T: serde::de::DeserializeOwned, S: Send + Sync> FromRequestParts<S> for LastQuery<T> {
    type Rejection = HttpError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Self::Rejection> {
        let Query(pairs) = Query::<Vec<(String, String)>>::from_request_parts(parts, state)
            .await
            .map_err(|rejection| HttpError::new(StatusCode::BAD_REQUEST, &rejection.body_text()))?;
        let last: Map<String, Value> = pairs
            .into_iter()
            .map(|(name, value)| (name, Value::String(value)))
            .collect();
        serde_json::from_value(Value::Object(last))
            .map(Self)
            .map_err(|error| HttpError::new(StatusCode::BAD_REQUEST, &error.to_string()))
    }
}

impl FromRequestParts<Shared> for SignedIn {
    type Rejection = HttpError;

    async fn from_request_parts(parts: &mut Parts, app: &Shared) -> Result<Self, Self::Rejection> {
        if parts.extensions.get::<credentials::Arrived>().is_none() {
            parts
                .extensions
                .insert(credentials::Arrived(std::time::Instant::now()));
        }
        // A peer token is good once: the user it gave is kept for the rest of the request.
        let user = match parts.extensions.get::<Forwarded>() {
            Some(Forwarded(user)) => user.clone(),
            None => {
                if is_plain(app, &parts.headers) {
                    providers::refresh(app, &parts.headers).await;
                }
                credentials::verify_token(app, parts).await?
            }
        };
        if user.forwarded {
            parts.extensions.insert(Forwarded(user.clone()));
        }
        if let Some(Caller(slot)) = parts.extensions.get::<Caller>().filter(|_| !user.forwarded) {
            *slot
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(user.username.clone());
        }
        if user.held && parts.uri.path() != STATUS_PATH {
            return Err(HttpError::new(
                StatusCode::FORBIDDEN,
                "This account waits for an administrator to place it in a group.",
            ));
        }
        Ok(user)
    }
}

/// An administrator, as `security.verify_admin` requires one.
pub struct Admin(pub SignedIn);

impl FromRequestParts<Shared> for Admin {
    type Rejection = HttpError;

    async fn from_request_parts(parts: &mut Parts, app: &Shared) -> Result<Self, Self::Rejection> {
        let user = SignedIn::from_request_parts(parts, app).await?;
        if !user.is_admin {
            return Err(HttpError::new(
                StatusCode::FORBIDDEN,
                "Admin privileges required.",
            ));
        }
        Ok(Self(user))
    }
}

/// `POST /api/handshake/initiate`'s and `/exchange`'s most body: a wrapped key and an ML-KEM
/// ciphertext are a few kilobytes, and the routes answer anyone.
const HANDSHAKE_BODY_MAX: usize = 16 * 1024;

async fn bounded_body(request: Request) -> Result<Bytes, HttpError> {
    let too_large = || HttpError::new(StatusCode::PAYLOAD_TOO_LARGE, "Handshake body too large.");
    let declared = header_text(request.headers(), "content-length").unwrap_or_default();
    if !declared.is_empty()
        && declared.bytes().all(|byte| byte.is_ascii_digit())
        && declared
            .parse::<u64>()
            .map_or(true, |length| length > 16 * 1024)
    {
        return Err(too_large());
    }
    to_bytes(request.into_body(), HANDSHAKE_BODY_MAX)
        .await
        .map_err(|_| too_large())
}

/// Python's `base64.b64decode(value, validate=True)`: the standard alphabet with its padding,
/// whatever the unused bits of the last character.
pub(crate) const STRICT: GeneralPurpose = GeneralPurpose::new(
    &base64::alphabet::STANDARD,
    GeneralPurposeConfig::new()
        .with_decode_allow_trailing_bits(true)
        .with_decode_padding_mode(DecodePaddingMode::RequireCanonical),
);

fn invalid_body() -> HttpError {
    HttpError::new(StatusCode::UNPROCESSABLE_ENTITY, "Invalid handshake body.")
}

fn handshake_bytes(value: &str, size: Option<usize>) -> Result<Vec<u8>, HttpError> {
    let decoded = STRICT.decode(value).map_err(|_| invalid_body())?;
    if size.is_some_and(|size| decoded.len() != size) {
        return Err(invalid_body());
    }
    Ok(decoded)
}

/// A version 2 client's opening; a version 1 client sends no body.
#[derive(Deserialize)]
struct InitiateRequest {
    #[serde(default)]
    client_random: Option<String>,
    #[serde(default)]
    kem: Vec<String>,
}

async fn initiate(State(app): State<Shared>, request: Request) -> Result<Response, HttpError> {
    let body = bounded_body(request).await?;
    let opening = if body.trim_ascii().is_empty() {
        app.handshakes.begin(&app.key, None, &[])
    } else {
        let opening: Value = serde_json::from_slice(&body).map_err(|_| invalid_body())?;
        if !opening.is_object() {
            return Err(invalid_body());
        }
        let opening: InitiateRequest =
            serde_json::from_value(opening).map_err(|_| invalid_body())?;
        let valid = opening
            .client_random
            .as_ref()
            .is_none_or(|random| random.chars().count() == 44)
            && opening.kem.len() <= 8
            && opening.kem.iter().all(|name| name.chars().count() <= 32);
        if !valid {
            return Err(invalid_body());
        }
        match opening.client_random {
            None => app.handshakes.begin(&app.key, None, &[]),
            Some(random) => {
                let random = handshake_bytes(&random, Some(e2ee::RANDOM_BYTES))?;
                app.handshakes.begin(&app.key, Some(&random), &opening.kem)
            }
        }
    };
    let opening = opening.map_err(|error| {
        log::error!("Could not answer a handshake: {error}");
        HttpError::new(StatusCode::INTERNAL_SERVER_ERROR, "Internal Server Error")
    })?;
    Ok(answer(StatusCode::OK, &opening))
}

/// The client's wrapped secret, and for version 2 its handshake.
#[derive(Deserialize)]
struct ExchangeRequest {
    encrypted_session_key: String,
    #[serde(default)]
    handshake_id: Option<String>,
    #[serde(default)]
    kem_ciphertext: Option<String>,
}

async fn exchange(State(app): State<Shared>, request: Request) -> Result<Response, HttpError> {
    let body = bounded_body(request).await?;
    let request: Value = serde_json::from_slice(&body).map_err(|_| invalid_body())?;
    if !request.is_object() {
        return Err(invalid_body());
    }
    let request: ExchangeRequest = serde_json::from_value(request).map_err(|_| invalid_body())?;
    let length = |value: &Option<String>, most: usize| {
        value
            .as_ref()
            .is_none_or(|text| text.chars().count() <= most)
    };
    if request.encrypted_session_key.chars().count() > 1024
        || !length(&request.handshake_id, 24)
        || !length(&request.kem_ciphertext, 1452)
    {
        return Err(invalid_body());
    }
    let ttl =
        Duration::from_secs(u64::try_from(app.settings.crypto_session_ttl_seconds).unwrap_or(0));
    if let Some(handshake_id) = &request.handshake_id {
        let wrapped = handshake_bytes(&request.encrypted_session_key, None)?;
        let kem_ciphertext = request
            .kem_ciphertext
            .as_deref()
            .map(|text| handshake_bytes(text, None))
            .transpose()?;
        let (key, confirmation) = app
            .handshakes
            .complete(&app.key, handshake_id, &wrapped, kem_ciphertext.as_deref())
            .map_err(|refused| {
                crate::log_as!(
                    "app.routers.handshake",
                    warn,
                    "Refused an E2EE handshake: {}",
                    refused.0
                );
                HttpError::new(
                    StatusCode::BAD_REQUEST,
                    "The handshake was refused; start it again.",
                )
            })?;
        let crypto_session = app.crypto.register(key.to_vec(), ttl);
        let agreed = if kem_ciphertext.is_some() {
            "ML-KEM-768 and RSA"
        } else {
            "RSA alone"
        };
        crate::log_as!(
            "app.routers.handshake",
            info,
            "E2EE handshake (version 2, {agreed}) successful. New crypto session: {}...",
            &crypto_session[..8]
        );
        return Ok(answer(
            StatusCode::OK,
            &json!({ "session_id": crypto_session, "confirm": STANDARD.encode(confirmation) }),
        ));
    }
    // Python's `b64decode` without `validate` skips what is not of the alphabet.
    let lenient: String = request
        .encrypted_session_key
        .chars()
        .filter(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '+' | '/' | '='))
        .collect();
    let refused = || HttpError::new(StatusCode::BAD_REQUEST, "Failed to decrypt session key");
    let wrapped = STRICT
        .decode(lenient.trim_end_matches('='))
        .or_else(|_| STRICT.decode(&lenient))
        .map_err(|_| refused())?;
    let key = app.key.unwrap(&wrapped).map_err(|error| {
        crate::log_as!(
            "app.routers.handshake",
            error,
            "Failed to decrypt session key during handshake: {error}"
        );
        refused()
    })?;
    let crypto_session = app.crypto.register(key, ttl);
    crate::log_as!(
        "app.routers.handshake",
        info,
        "E2EE handshake successful. New crypto session: {}...",
        &crypto_session[..8]
    );
    Ok(answer(
        StatusCode::OK,
        &json!({ "session_id": crypto_session }),
    ))
}

/// The protocol of the bridge between the served UI and the shells.
const BRIDGE_VERSION: u32 = 1;

async fn ui_version(State(app): State<Shared>) -> Response {
    answer(
        StatusCode::OK,
        &json!({ "version": app.version, "bridge": BRIDGE_VERSION }),
    )
}

/// The CPU model and the storage's size and use, as the status reports them.
fn system_stats(app: &App) -> (Value, Value) {
    match nix::sys::statvfs::statvfs(app.settings.storage_path.as_str()) {
        Ok(stats) => {
            let fragment = u128::from(stats.fragment_size());
            let total = u128::from(stats.blocks()) * fragment;
            let used = u128::from(stats.blocks().saturating_sub(stats.blocks_free())) * fragment;
            (
                json!(u64::try_from(total).unwrap_or(u64::MAX)),
                json!(u64::try_from(used).unwrap_or(u64::MAX)),
            )
        }
        Err(error) => {
            crate::log_as!(
                "app.docker_utils",
                error,
                "Failed to get system stats: {error}"
            );
            (Value::Null, Value::Null)
        }
    }
}

/// When the proxy's TLS certificate ends, seconds since the epoch; none for no readable one.
pub(crate) fn proxy_cert_not_after(path: &str) -> Option<f64> {
    let read = std::fs::read(path)
        .map_err(|error| crate::fsutil::python_os_error(&error, std::path::Path::new(path)))
        .and_then(|data| {
            let (_, pem) =
                x509_parser::pem::parse_x509_pem(&data).map_err(|error| error.to_string())?;
            let certificate = pem.parse_x509().map_err(|error| error.to_string())?;
            Ok(certificate.validity().not_after.timestamp())
        });
    match read {
        Ok(seconds) => seconds.to_string().parse().ok(),
        Err(error) => {
            crate::log_as!(
                "app.security",
                warn,
                "Could not read proxy certificate {path}: {error}"
            );
            None
        }
    }
}

/// Log the proxy's TLS certificate as expired, or as ending within 14 days.
pub fn warn_if_cert_expiring(path: &str) {
    let Some(ends) = proxy_cert_not_after(path) else {
        return;
    };
    let remaining = (ends - crate::cluster::now()) / 86400.0;
    if remaining < 0.0 {
        log::error!(
            "The proxy TLS certificate at {path} EXPIRED {:.0} day(s) ago. HTTPS clients will fail with 'Failed to fetch' until it is renewed.",
            -remaining
        );
    } else if remaining < 14.0 {
        log::warn!("The proxy TLS certificate at {path} expires in {remaining:.0} day(s).");
    }
}

#[derive(Deserialize)]
struct StatusQuery {
    #[serde(default)]
    storage: Option<String>,
}

/// The caller's role, settings, and host statistics.
async fn admin_status(
    State(app): State<Shared>,
    LastQuery(query): LastQuery<StatusQuery>,
    user: SignedIn,
) -> Result<Response, HttpError> {
    let settings = accounts::settings_view(&user.effective)?;
    let storage = crate::form::query_bool("storage", query.storage.as_deref())
        .map_err(apps::query_list)?
        .unwrap_or_default();
    let storage_used = if storage && truthy(user.effective.get("persistent_storage")) {
        json!(app.storage_usage.used(&user.username).await)
    } else {
        Value::Null
    };
    let gpus = if truthy(user.effective.get("gpu")) {
        json!(crate::kubernetes::gpus::listed(&app).await)
    } else {
        json!([])
    };
    let (disk_total, disk_used) = system_stats(&app);
    let sign_out_url = if user.via == "proxy" {
        app.settings.proxy_auth_logout_url.clone()
    } else {
        String::new()
    };
    Ok(answer(
        StatusCode::OK,
        &json!({
            "is_admin": user.is_admin,
            "held": user.held,
            "username": user.username,
            "settings": settings,
            "via": user.via,
            "key_files": app.settings.legacy_auth,
            "sign_out_url": sign_out_url,
            "session_domain": app.settings.session_domain,
            "session_host": app.settings.session_host().unwrap_or_default(),
            "session_isolation": app.settings.session_isolation,
            "clustered": app.cluster.is_clustered(),
            "node_id": app.node_id,
            "allowance": quota::allowance(
                &app,
                &user.username,
                user.is_admin,
                &user.effective,
            ),
            "provider_groups": user.provider_groups,
            "expires": user.expires,
            "storage_used": storage_used,
            "gpus": gpus,
            "vpns": crate::vpn::choices_for(
                &app.vpn.read(),
                &user.username,
                &crate::vpn::groups_of(&user.groups, &user.effective),
                &user.effective,
            ),
            "cpu_model": app.cpu_model,
            "disk_total": disk_total,
            "disk_used": disk_used,
            "proxy_cert_expires_at": proxy_cert_not_after(&app.settings.proxy_cert_path),
        }),
    ))
}

/// The address a client loads a picture from: a web address under the name `/api/logos/` serves
/// it by, anything else as it is.
fn logo(address: &str) -> String {
    if !address.starts_with("http://") && !address.starts_with("https://") {
        return address.to_owned();
    }
    let hash = aws_lc_rs::digest::digest(&aws_lc_rs::digest::SHA256, address.as_bytes());
    let name: String = hash
        .as_ref()
        .iter()
        .take(16)
        .map(|byte| format!("{byte:02x}"))
        .collect();
    format!("/api/logos/{name}")
}

/// A session as its owner's list shows it; the Python server's `session_info`.
fn session_info(app: &App, session_id: &str, data: &Map<String, Value>) -> Value {
    let text = |name: &str| {
        data.get(name)
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned()
    };
    let url = if truthy(data.get("is_collaboration")) {
        format!("/room/{session_id}?token={}", text("controller_token"))
    } else {
        format!("/{session_id}/?access_token={}", text("access_token"))
    };
    let mount = text("host_mount_path");
    let ephemeral = format!(
        "{}/sealskin_ephemeral/",
        app.settings.storage_path.trim_end_matches('/')
    );
    let home = if mount.is_empty() || mount.starts_with(&ephemeral) {
        String::new()
    } else {
        mount.rsplit('/').next().unwrap_or_default().to_owned()
    };
    let gpu_config = data.get("gpu_config").filter(|config| truthy(Some(config)));
    let gpu_device = gpu_config
        .and_then(|config| config.get("device"))
        .filter(|device| truthy(Some(device)))
        .or_else(|| data.get("selected_gpu").filter(|gpu| truthy(Some(gpu))))
        .map(|device| {
            device
                .as_str()
                .map_or_else(|| device.to_string(), str::to_owned)
        })
        .unwrap_or_default();
    json!({
        "session_id": session_id,
        "app_id": data.get("provider_app_id"),
        "app_name": data.get("app_name"),
        "app_logo": logo(&text("app_logo")),
        "created_at": data.get("created_at"),
        "session_url": url,
        "launch_context": data.get("launch_context"),
        "is_collaboration": truthy(data.get("is_collaboration")),
        "own_origin": truthy(data.get("own_origin")),
        "node": app.node_name,
        "home": home,
        "gpu": gpu_config.is_some(),
        "gpu_device": gpu_device,
        "vpn": data.get("vpn").and_then(|vpn| vpn.get("name")).and_then(Value::as_str).unwrap_or_default(),
        "language": text("language"),
        "wayland_mode": data.get("wayland_mode").is_none_or(|mode| truthy(Some(mode))),
    })
}

/// The caller's sessions, newest first, those on the cluster's other nodes among them.
async fn my_sessions(
    State(app): State<Shared>,
    method: Method,
    axum::Extension(raw): axum::Extension<RawTarget>,
    user: SignedIn,
) -> Response {
    let mut mine: Vec<Value> = app
        .sessions
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .iter()
        .filter_map(|(id, data)| Some((id, data.as_object()?)))
        .filter(|(_, data)| {
            data.get("username").and_then(Value::as_str) == Some(user.username.as_str())
                && !truthy(data.get("lab"))
        })
        .map(|(id, data)| session_info(&app, id, data))
        .collect();
    for answer in cluster::gather(&app, &method, &raw.0, &user).await {
        mine.extend(answer.as_array().cloned().unwrap_or_default());
    }
    mine.sort_by(|a, b| {
        let created = |value: &Value| value["created_at"].as_f64().unwrap_or(0.0);
        created(b).total_cmp(&created(a))
    });
    answer(StatusCode::OK, &mine)
}

#[cfg(test)]
pub(crate) mod tests;
