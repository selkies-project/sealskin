// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Launches and their progress, as the Python server's `routers/launch.py` and
//! `launch.launch_application` run them.
//!
//! A launch is checked against the user's limits (`routing.place_launch`, followed for its
//! progress where the request names it), then its home and shared files are settled, its GPU
//! chosen, its spec built ([`crate::launch`]), and the backend starts its container
//! ([`crate::provider::launch`]) or pod ([`crate::kubernetes::sessions::launch`]). What fails past the checks is told as an internal error, and the
//! cleanroom storage the launch made goes with it.
//!
//! The image's web client is exported once per digest ([`crate::webclient`]) and the session
//! served from this node's copy; a web sign-in's session without `session_isolation`, or on the
//! name of `session_host`, is refused where there is none.
//!
//! A launch through a VPN profile acquires the profile's gateway for the endpoint
//! ([`crate::vpn::gateways`]) and holds it until the session is registered; a launch that fails
//! past that lets it go.
//!
//! An application with a Bakery recipe runs the image this node baked of it
//! ([`crate::bakery::builds::image_for`]), waiting for the first build where there is none.
//!
//! A persistent launch brings the user's shared files up to date from the store behind it
//! ([`crate::filesync`]); a launch of one shared file fetches that file first.
//!
//! A collaboration room starts its other applications in the session through the same spec and
//! backend ([`ensure_container_for_session`]).

use std::path::{Path, PathBuf};

use axum::Router;
use axum::extract::{FromRequest, FromRequestParts, Path as Param, Request, State};
use axum::http::StatusCode;
use axum::response::Response;
use axum::routing::{get, post};
use serde_json::{Map, Value, json};

use super::super::cluster::InUse;
use super::super::{Document, HttpError, Shared, SignedIn, answer};
use super::{check_storage, ephemeral_base, model, save_sessions, text};
use crate::form::{Field, Kind};
use crate::launch::{self as spec, GPU_KINDS};
use crate::users::truthy;
use crate::{fsutil, homes, provider, users};

/// What an internal failure of a launch is told as.
const INTERNAL: &str = "An internal error occurred during application launch.";

pub(super) fn routes() -> Router<Shared> {
    Router::new()
        .route("/api/launch/progress/{launch_id}", get(progress))
        .route("/api/launch/simple", post(launch_simple))
        .route("/api/launch/url", post(launch_url))
        .route("/api/launch/file", post(launch_file))
        .route("/api/launch/file_path", post(launch_file_path))
}

/// `GET /api/launch/progress/{launch_id}`: where a launch the caller named is, asking the node it
/// was handed to.
async fn progress(
    State(app): State<Shared>,
    user: SignedIn,
    Param(launch_id): Param<String>,
) -> Result<Response, HttpError> {
    let mut view = app
        .running
        .progress(&launch_id, &user.username)
        .ok_or_else(|| HttpError::new(StatusCode::NOT_FOUND, "No such launch."))?;
    if let Some(node_id) = app.running.forwarded_to(&launch_id, &user.username) {
        use crate::cluster::peer;
        let call = peer::Call {
            act: Some(peer::acting(
                &user.username,
                &user.provider_groups,
                user.is_admin,
                &user.via,
            )),
            ..peer::Call::default()
        };
        let path = format!("/api/launch/progress/{launch_id}");
        let timeout = std::time::Duration::from_secs(5);
        if let Ok(remote) = peer::call(&app, &node_id, "GET", &path, call, timeout).await
            && remote.status == StatusCode::OK
            && let Ok(Value::Object(there)) = serde_json::from_slice::<Value>(&remote.body)
            && let Some(stage) = there.get("stage")
            && !matches!(stage.as_str(), Some("ready" | "failed"))
        {
            view["stage"] = stage.clone();
            if let (Some(detail), Some(Value::Object(remote))) =
                (view["detail"].as_object_mut(), there.get("detail"))
            {
                detail.extend(remote.clone());
            }
        }
    }
    Ok(answer(StatusCode::OK, &view))
}

/// The fields every launch request shares, after its own.
fn common_fields(room: bool) -> Vec<Field> {
    let mut fields = vec![
        Field::optional("home_name", Kind::Text),
        Field::optional("language", Kind::Text),
        Field::optional("timezone", Kind::Text),
        Field::optional("selected_gpu", Kind::Text),
    ];
    if room {
        fields.push(Field::with_default(
            "launch_in_room_mode",
            Kind::Bool,
            json!(false),
        ));
    }
    fields.push(Field::with_default("wayland_mode", Kind::Bool, json!(true)));
    fields.push(Field::optional("vpn", Kind::Text));
    fields.push(Field::optional("vpn_endpoint", Kind::Text));
    fields
}

/// The request's caller, then its body, which a stranger's is never read for.
async fn body_and_user(
    app: &Shared,
    request: Request,
) -> Result<(Map<String, Value>, SignedIn), HttpError> {
    let (mut parts, body) = request.into_parts();
    let user = SignedIn::from_request_parts(&mut parts, app).await?;
    let Document(document) = Document::from_request(Request::from_parts(parts, body), app).await?;
    Ok((document, user))
}

/// Seconds a launch waits for the user's launch lease another launch holds.
const LEASE_WAIT: std::time::Duration = std::time::Duration::from_secs(15);

/// `quota.limited`: a user with a session limit or an allowance, whose launches are counted.
fn limited(app: &Shared, user: &SignedIn) -> bool {
    let effective = &user.effective;
    let limit = effective.get("session_limit").and_then(Value::as_f64);
    !user.is_admin
        && (limit.is_some_and(|limit| limit >= 0.0)
            || !crate::quota::allowance(app, &user.username, user.is_admin, effective).is_null())
}

/// Refuse a launch that would take a user past the session limit or the allowance.
pub(in crate::api) fn check_launch(app: &Shared, user: &SignedIn) -> Result<(), HttpError> {
    if user.is_admin {
        return Ok(());
    }
    let effective = &user.effective;
    if let Some(limit) = effective
        .get("session_limit")
        .filter(|limit| limit.as_f64().is_some_and(|limit| limit >= 0.0))
    {
        let running = crate::cluster::sessions_of(app, &user.username).len();
        #[expect(
            clippy::cast_precision_loss,
            reason = "Python compares the count with the setting"
        )]
        if running as f64 >= limit.as_f64().unwrap_or_default() {
            return Err(HttpError::new(
                StatusCode::FORBIDDEN,
                &format!(
                    "Session limit reached: {running} of {} session(s) are running. Stop one to start another.",
                    spec::python_str(limit)
                ),
            ));
        }
    }
    let spent = crate::quota::allowance(app, &user.username, user.is_admin, effective);
    if let (Some(used), Some(hours)) = (spent["used"].as_f64(), spent["hours"].as_f64())
        && used >= hours
    {
        return Err(HttpError::new(
            StatusCode::FORBIDDEN,
            &format!(
                "The allowance of {} hour(s) per {} is spent.",
                spec::python_str(&spent["hours"]),
                spent["period"].as_str().unwrap_or_default()
            ),
        ));
    }
    Ok(())
}

/// The persistent home directory a launch mounts, as placement reads it.
async fn launch_home(app: &Shared, body: &Map<String, Value>, user: &SignedIn) -> Option<String> {
    let home = optional(body, "home_name");
    if !truthy(user.effective.get("persistent_storage"))
        || home
            .as_deref()
            .is_some_and(|home| home.to_lowercase() == "cleanroom")
    {
        return None;
    }
    let app_id = optional(body, "application_id")
        .or_else(|| optional(body, "app_id"))
        .unwrap_or_default();
    let catalog = app.catalog.read().await;
    let installed = catalog
        .apps()
        .find(|installed| installed.get("id").and_then(Value::as_str) == Some(app_id.as_str()));
    if let Some(installed) = installed.filter(|installed| truthy(installed.get("is_meta_app"))) {
        let name = installed
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or_default();
        return Some(auto_home(app, &user.username, name));
    }
    home.filter(|home| !home.is_empty())
}

/// `routing._gpu_kinds`: the kinds of GPU a launch can use, and the kind of the device it names.
/// No kinds where it asks for no GPU, the user may have none, or the application supports none
/// of those asked for: `auto` asks for any kind the application supports, `auto:<kind>` for that
/// one, a device for the kind the node it belongs to reports for it. The second value is none
/// unless the launch names a device, and empty where that device's kind is not known here.
pub(in crate::api) async fn gpu_kinds(
    app: &Shared,
    body: &Map<String, Value>,
    user: &SignedIn,
) -> (Vec<String>, Option<String>) {
    let selected = body
        .get("selected_gpu")
        .map_or_else(String::new, spec::python_str);
    if selected.is_empty()
        || !truthy(body.get("selected_gpu"))
        || !truthy(user.effective.get("gpu"))
    {
        return (Vec::new(), None);
    }
    let app_id = body.get("application_id").map_or_else(String::new, |id| {
        if truthy(Some(id)) {
            spec::python_str(id)
        } else {
            String::new()
        }
    });
    let installed = app
        .catalog
        .read()
        .await
        .apps()
        .find(|installed| installed.get("id").and_then(Value::as_str) == Some(app_id.as_str()))
        .cloned();
    let supported: Vec<String> = GPU_KINDS
        .iter()
        .filter(|(kind, _)| {
            installed
                .as_ref()
                .is_none_or(|installed| spec::supports_gpu(installed, kind))
        })
        .map(|(kind, _)| (*kind).to_owned())
        .collect();
    if selected == "auto" {
        return (supported, None);
    }
    if let Some(kind) = selected.strip_prefix("auto:") {
        return (
            supported
                .into_iter()
                .filter(|known| known == kind)
                .collect(),
            None,
        );
    }
    let holder = body
        .get("node")
        .filter(|node| truthy(Some(node)))
        .map_or_else(|| app.cluster.node_id.clone(), spec::python_str);
    let kind = crate::cluster::status_of(app, &holder)
        .and_then(|status| status.get("gpus").and_then(Value::as_array).cloned())
        .unwrap_or_default()
        .iter()
        .find(|gpu| gpu.get("device").map(spec::python_str).as_deref() == Some(selected.as_str()))
        .map_or_else(String::new, |gpu| {
            gpu.get("type")
                .filter(|kind| truthy(Some(kind)))
                .map_or_else(String::new, spec::python_str)
        });
    let kinds = if kind.is_empty() {
        supported
    } else {
        supported
            .into_iter()
            .filter(|known| *known == kind)
            .collect()
    };
    (kinds, Some(kind))
}

/// Whether a node lists GPUs and gives the kind of none, as a node that knows no `auto:<kind>`
/// does. A node without GPUs tells nothing either way, and keeps the kind asked for, so that it
/// refuses the launch rather than starting it with no GPU.
fn of_earlier_version(app: &Shared, node_id: &str) -> bool {
    let gpus = crate::cluster::status_of(app, node_id)
        .and_then(|status| status.get("gpus").and_then(Value::as_array).cloned())
        .unwrap_or_default();
    !gpus.is_empty() && !gpus.iter().any(|gpu| truthy(gpu.get("type")))
}

/// The node a launch is sent to with the body sent there, none for this one, and its count.
pub(in crate::api) type Placed = (
    Option<(String, Map<String, Value>)>,
    Option<crate::cluster::Launching>,
);

/// `routing._place`: a launch checked against the node's standing and the user's limits, and
/// placed: none where this node runs it, else the node it is sent to and the body sent there, its
/// GPU asked for as a kind (`auto:<kind>`) where the device it named is not that node's. In a
/// cluster the launch counts on that node until what comes with it is dropped.
pub(in crate::api) async fn place(
    app: &Shared,
    user: &SignedIn,
    body: &Map<String, Value>,
) -> Result<Placed, HttpError> {
    if !app.cluster.is_approved(None) {
        return Err(HttpError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "This node is waiting for an administrator's approval.",
        ));
    }
    let clustered = app.cluster.is_clustered();
    let limited = user
        .effective
        .get("session_limit")
        .and_then(Value::as_f64)
        .is_some_and(|limit| limit >= 0.0);
    if clustered && limited && !user.is_admin {
        crate::cluster::peer::refresh_peers(app, std::time::Duration::from_secs(3), false).await;
    }
    check_launch(app, user)?;
    if user.via == "key" || !clustered {
        if !crate::cluster::roles(&app.settings)
            .iter()
            .any(|role| role == "runtime")
        {
            return Err(HttpError::new(
                StatusCode::SERVICE_UNAVAILABLE,
                "This node runs no sessions.",
            ));
        }
        return Ok((None, clustered.then(|| launching_here(app, body, user))));
    }
    let given = |name: &str| {
        body.get(name)
            .filter(|value| truthy(Some(value)))
            .map(spec::python_str)
    };
    let (kinds, device_kind) = gpu_kinds(app, body, user).await;
    let home = launch_home(app, body, user).await;
    let held = home
        .as_deref()
        .and_then(|home| app.cluster.node_of_home(&user.username, home));
    if given("node").is_none() && held.is_none() {
        crate::cluster::peer::refresh_counts(app).await;
    }
    let (chosen, launching) = crate::cluster::place(
        app,
        (&user.username, user.is_admin, &user.effective),
        home.as_deref(),
        given("pool").as_deref(),
        given("node").as_deref(),
        (!kinds.is_empty()).then_some(kinds.as_slice()),
    )
    .map_err(|(status, detail)| {
        HttpError::new(
            StatusCode::from_u16(status).unwrap_or(StatusCode::SERVICE_UNAVAILABLE),
            &detail,
        )
    })?;
    if chosen == app.cluster.node_id {
        return Ok((None, Some(launching)));
    }
    let mut sent = body.clone();
    if let Some(kind) = device_kind
        && body.get("node") != Some(&json!(chosen))
    {
        let asked = if kind.is_empty() {
            "auto".to_owned()
        } else {
            format!("auto:{kind}")
        };
        sent.insert("selected_gpu".into(), json!(asked));
    }
    if sent
        .get("selected_gpu")
        .and_then(Value::as_str)
        .is_some_and(|gpu| gpu.starts_with("auto:"))
        && of_earlier_version(app, &chosen)
    {
        // A node of an earlier version refuses `auto:<kind>` for a device it does not have.
        sent.insert("selected_gpu".into(), json!("auto"));
    }
    Ok((Some((chosen, sent)), Some(launching)))
}

/// A launch this node runs without placing it, counted here until it ends.
fn launching_here(
    app: &Shared,
    body: &Map<String, Value>,
    user: &SignedIn,
) -> crate::cluster::Launching {
    let gpu = truthy(body.get("selected_gpu")) && truthy(user.effective.get("gpu"));
    let shares = user
        .effective
        .get("gpu_share")
        .is_none_or(|share| truthy(Some(share)));
    crate::cluster::Launching::on(app, &app.cluster.node_id, gpu, !shares)
}

/// How long a session whose client left during its launch waits for somebody to open it.
const RETURN_WAIT: std::time::Duration = if cfg!(test) {
    std::time::Duration::from_millis(300)
} else {
    std::time::Duration::from_secs(300)
};
/// What a client that comes back later is told of the launch.
const ABANDONED: &str =
    "The session was ended: nobody opened it within 5 minutes of the end of its launch.";

/// End a session whose client went away during the launch, once [`RETURN_WAIT`] passed with
/// neither the client asking how the launch ended, as one behind a proxy that gave up does, nor
/// anybody opening the session. `there` is the node another node's session runs on and the
/// user it is asked for.
fn end_unless_opened(
    app: &Shared,
    followed: Option<&str>,
    session_id: &str,
    there: Option<(String, SignedIn)>,
) {
    if !super::super::client_left() {
        return;
    }
    let app = app.clone();
    let (followed, session_id) = (followed.map(str::to_owned), session_id.to_owned());
    tokio::spawn(async move {
        tokio::time::sleep(RETURN_WAIT).await;
        if app.running.told(followed.as_deref()) {
            return;
        }
        let ended = match there {
            None => super::own::end_unopened(&app, &session_id).await,
            Some((node_id, user)) => {
                let path = format!("/api/sessions/{session_id}/end_unopened");
                let request = (&axum::http::Method::POST, path.as_str(), None);
                super::super::cluster::send(&app, request, &Value::Null, &node_id, &user)
                    .await
                    .is_ok_and(|answer| answer.status() == StatusCode::NO_CONTENT)
            }
        };
        if ended {
            app.running.abandoned(followed.as_deref(), ABANDONED);
        }
    });
}

/// A launch another node answered: its answer, the launch recorded as it ended there.
fn forwarded_answer(
    app: &Shared,
    followed: Option<&str>,
    response: &Response,
    body: &[u8],
    there: (String, SignedIn),
) {
    let result = serde_json::from_slice::<Value>(if body.is_empty() { b"{}" } else { body })
        .ok()
        .and_then(|document| document.as_object().cloned())
        .unwrap_or_default();
    let status = response.status().as_u16();
    if status < 300 {
        let session_id = text(&result, "session_id").to_owned();
        app.running.finish(followed, result, "");
        end_unless_opened(app, followed, &session_id, Some(there));
    } else {
        let reason = result
            .get("detail")
            .filter(|detail| truthy(Some(detail)))
            .map_or_else(|| format!("The node answered {status}."), spec::python_str);
        app.running.finish(followed, Map::new(), &reason);
    }
}

/// A launch route's run: `place_launch` around the handler, the launch followed for its
/// progress and however it ends, here or on the node it was sent to, recorded there. A user with
/// limits holds their launch lease throughout, so two launches of theirs, on any nodes, are
/// checked one after the other; a launch another node sent on is this node's without a check.
async fn placed<F, Fut>(app: Shared, request: Request, handler: F) -> Result<Response, HttpError>
where
    F: FnOnce(Shared, Map<String, Value>, SignedIn, Option<String>) -> Fut,
    Fut: std::future::Future<Output = Result<Value, HttpError>>,
{
    let method = request.method().clone();
    let target = request
        .extensions()
        .get::<super::super::RawTarget>()
        .map_or_else(|| request.uri().to_string(), |raw| raw.0.clone());
    let kind = super::super::header_text(request.headers(), "content-type").map(str::to_owned);
    let (body, user) = body_and_user(&app, request).await?;
    let followed = app.running.begin(body.get("launch_id"), &user.username);
    let fail = |refused: HttpError| {
        let detail = refused
            .detail
            .as_str()
            .map_or_else(|| refused.detail.to_string(), str::to_owned);
        app.running.finish(followed.as_deref(), Map::new(), &detail);
        refused
    };
    let lease = if user.forwarded || !limited(&app, &user) {
        None
    } else {
        let held = crate::cluster::lease::take(&app, "launch", &user.username, LEASE_WAIT).await;
        Some(held.map_err(|(status, detail)| {
            fail(HttpError::new(
                StatusCode::from_u16(status).unwrap_or(StatusCode::CONFLICT),
                &detail,
            ))
        })?)
    };
    let placement = if user.forwarded {
        Ok((None, Some(launching_here(&app, &body, &user))))
    } else {
        place(&app, &user, &body).await
    };
    // Counted where it goes until the launch ended, there too.
    let (placement, _launching) = match placement {
        Ok((placement, launching)) => (Ok(placement), launching),
        Err(refused) => (Err(refused), None),
    };
    let outcome = match placement {
        Ok(None) => handler(app.clone(), body, user, followed.clone())
            .await
            .map(|result| answer(StatusCode::OK, &result)),
        Ok(Some((node_id, sent))) => {
            let name = app
                .cluster
                .node(&node_id)
                .and_then(|node| node.get("name").map(spec::python_str))
                .unwrap_or_else(|| node_id.clone());
            app.running.forwarded(followed.as_deref(), &node_id, &name);
            let sent = Value::Object(sent);
            match super::super::cluster::send(
                &app,
                (&method, &target, kind.as_deref()),
                &sent,
                &node_id,
                &user,
            )
            .await
            {
                Ok(response) => {
                    let (parts, body) = response.into_parts();
                    let body = axum::body::to_bytes(body, usize::MAX)
                        .await
                        .unwrap_or_default();
                    let response =
                        Response::from_parts(parts, axum::body::Body::from(body.clone()));
                    let there = (node_id, user);
                    forwarded_answer(&app, followed.as_deref(), &response, &body, there);
                    Ok(response)
                }
                Err(refused) => Err(refused),
            }
        }
        Err(refused) => Err(refused),
    };
    if let Some(lease) = lease {
        lease.release().await;
    }
    outcome.map_err(fail)
}

/// What [`launch_application`] takes.
#[derive(Default)]
pub(in crate::api) struct LaunchRequest {
    pub application_id: String,
    pub home_name: Option<String>,
    pub env: spec::Env,
    pub language: Option<String>,
    pub selected_gpu: Option<String>,
    pub file: Option<(Vec<u8>, String, bool)>,
    pub forced_rw_mount: Option<PathBuf>,
    pub room: bool,
    pub wayland: bool,
    pub timezone: Option<String>,
    pub vpn: Option<String>,
    pub vpn_endpoint: Option<String>,
    /// An image the Bakery built on this node to run in place of the application's: a trial of a
    /// draft.
    pub baked_image: Option<String>,
}

fn optional(taken: &Map<String, Value>, name: &str) -> Option<String> {
    taken.get(name).and_then(Value::as_str).map(str::to_owned)
}

/// A launch request's shared fields.
fn request_of(taken: &Map<String, Value>) -> LaunchRequest {
    LaunchRequest {
        application_id: text(taken, "application_id").to_owned(),
        home_name: optional(taken, "home_name"),
        language: optional(taken, "language"),
        selected_gpu: optional(taken, "selected_gpu"),
        room: truthy(taken.get("launch_in_room_mode")),
        wayland: taken
            .get("wayland_mode")
            .is_none_or(|mode| truthy(Some(mode))),
        timezone: optional(taken, "timezone"),
        vpn: optional(taken, "vpn").filter(|vpn| !vpn.is_empty()),
        vpn_endpoint: optional(taken, "vpn_endpoint"),
        ..LaunchRequest::default()
    }
}

/// `POST /api/launch/simple`: an application with no context.
async fn launch_simple(State(app): State<Shared>, request: Request) -> Result<Response, HttpError> {
    placed(app, request, |app, body, user, followed| async move {
        let mut fields = vec![Field::required("application_id", Kind::Text)];
        fields.extend(common_fields(true));
        let taken = model("LaunchRequestSimple", &fields, &body)?;
        launch_application(&app, request_of(&taken), &user, followed.as_deref()).await
    })
    .await
}

/// `POST /api/launch/url`: an application that opens an address.
async fn launch_url(State(app): State<Shared>, request: Request) -> Result<Response, HttpError> {
    placed(app, request, |app, body, user, followed| async move {
        let mut fields = vec![
            Field::required("url", Kind::Text)
                .length(0, 8192)
                .matching(super::own::URL_PATTERN),
            Field::required("application_id", Kind::Text),
        ];
        fields.extend(common_fields(true));
        let taken = model("LaunchRequestURL", &fields, &body)?;
        let mut launch = request_of(&taken);
        launch
            .env
            .insert("SEALSKIN_URL".into(), json!(text(&taken, "url")));
        launch_application(&app, launch, &user, followed.as_deref()).await
    })
    .await
}

/// `POST /api/launch/file`: an application with an uploaded file.
async fn launch_file(State(app): State<Shared>, request: Request) -> Result<Response, HttpError> {
    placed(app, request, |app, body, user, followed| async move {
        let mut fields = vec![
            Field::required("application_id", Kind::Text),
            Field::required("filename", Kind::Text),
            Field::required("upload_id", Kind::Text),
            Field::required("total_chunks", Kind::Int),
            Field::with_default("open_file_on_launch", Kind::Bool, json!(true)),
        ];
        fields.extend(common_fields(true));
        let taken = model("LaunchRequestFile", &fields, &body)?;
        let total = taken["total_chunks"].as_i64().unwrap_or_default();
        let reassembled =
            super::uploads::reassemble(&app, &user.username, text(&taken, "upload_id"), total)
                .await?;
        let bytes = super::uploads::take_reassembled(reassembled, None)
            .await
            .map_err(|error| super::super::accounts::internal(&error.to_string()))?
            .unwrap_or_default();
        let mut launch = request_of(&taken);
        launch.file = Some((
            bytes,
            fsutil::basename(text(&taken, "filename")).to_owned(),
            truthy(taken.get("open_file_on_launch")),
        ));
        launch_application(&app, launch, &user, followed.as_deref()).await
    })
    .await
}

/// `POST /api/launch/file_path`: an application with a file of the user's shared files.
async fn launch_file_path(
    State(app): State<Shared>,
    request: Request,
) -> Result<Response, HttpError> {
    placed(app, request, |app, body, user, followed| async move {
        if !truthy(user.effective.get("persistent_storage")) {
            return Err(HttpError::new(
                StatusCode::FORBIDDEN,
                "Persistent storage is disabled for this account.",
            ));
        }
        let mut fields = vec![
            Field::required("application_id", Kind::Text),
            Field::optional("home_name", Kind::Text),
            Field::required("filename", Kind::Text),
        ];
        fields.extend(
            common_fields(false)
                .into_iter()
                .filter(|field| field.name != "home_name"),
        );
        let taken = model("LaunchRequestFilePath", &fields, &body)?;
        if optional(&taken, "home_name").is_some_and(|home| home.to_lowercase() == "cleanroom") {
            return Err(HttpError::new(
                StatusCode::BAD_REQUEST,
                "Cannot open a server-side file in 'Cleanroom' mode.",
            ));
        }
        let safe = fsutil::basename(text(&taken, "filename")).to_owned();
        let invalid = || HttpError::new(StatusCode::BAD_REQUEST, "Invalid file name.");
        let shared = fsutil::safe_join(
            Path::new(&app.settings.storage_path),
            &[&user.username, users::SHARED_FILES_DIR],
        )
        .ok_or_else(invalid)?;
        let file = fsutil::safe_join(&shared, &[&safe]).ok_or_else(invalid)?;
        if !file.exists() {
            app.running.step(followed.as_deref(), "files", &[]);
            crate::filesync::pull_file(&app, &user.username, &shared, &safe).await;
        }
        if !file.exists() {
            return Err(HttpError::new(
                StatusCode::NOT_FOUND,
                &format!("File '{safe}' not found."),
            ));
        }
        let mut launch = request_of(&taken);
        launch.env.insert(
            "SEALSKIN_FILE".into(),
            json!(format!(
                "{}/Desktop/files/{safe}",
                app.settings.container_config_path.trim_end_matches('/')
            )),
        );
        launch_application(&app, launch, &user, followed.as_deref()).await
    })
    .await
}

/// The rules a user's rooms run under, their profiles' at the most restrictive; 409 where a
/// profile they name is no longer kept.
fn rules_for(app: &Shared, effective: &Map<String, Value>) -> Result<Value, HttpError> {
    app.collaboration_profiles
        .rules_for(effective)
        .map(Value::Object)
        .map_err(|why| HttpError::new(StatusCode::CONFLICT, &why))
}

/// Python's `sanitize_for_filename`: lower-case letters, digits, and dashes, at most 50.
fn sanitize_for_filename(name: &str) -> String {
    let lowered = name.to_lowercase();
    let mut slug = String::new();
    let mut in_run = false;
    for ch in lowered.trim().chars() {
        if ch.is_whitespace() || ch == '_' {
            if !in_run {
                slug.push('-');
            }
            in_run = true;
        } else {
            in_run = false;
            if ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == '-' {
                slug.push(ch);
            }
        }
    }
    let slug: String = slug.chars().take(50).collect();
    if slug.is_empty() {
        "unnamed".into()
    } else {
        slug
    }
}

/// The user's home directory of an application, by the application's name. Names that are not
/// ASCII would share one, as a directory's name takes no other letters: theirs ends in a hash,
/// unless the user has the directory without it, whose files the application goes on with.
fn auto_home(app: &Shared, username: &str, name: &str) -> String {
    let plain = format!("auto-{}", sanitize_for_filename(name));
    let name = name.trim().to_lowercase();
    if name.is_ascii() {
        return plain;
    }
    let hash = aws_lc_rs::digest::digest(&aws_lc_rs::digest::SHA256, name.as_bytes());
    let hash: String = hash.as_ref()[..4]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    let own = format!("{plain}-{hash}");
    let homes = homes::homes_of(
        Path::new(&app.settings.storage_path),
        Path::new(&app.settings.cluster_path),
        username,
    );
    if homes.contains(&plain) && !homes.contains(&own) {
        plain
    } else {
        own
    }
}

/// `shutil.copytree` with links kept as links: every entry's mode and times kept as `copy2` and
/// `copystat` keep them; what cannot be copied is left out, the rest copied, and the errors logged.
fn copytree(source: &Path, target: &Path) {
    let mut errors = Vec::new();
    copy_into(source, target, &mut errors);
    if !errors.is_empty() {
        crate::log_as!(
            "app.fsutil",
            warn,
            "Ignored errors during directory copy from {} to {}: {}",
            source.display(),
            target.display(),
            errors.join("; ")
        );
    }
}

fn copy_into(source: &Path, target: &Path, errors: &mut Vec<String>) {
    let entries = match std::fs::create_dir_all(target).and_then(|()| std::fs::read_dir(source)) {
        Ok(entries) => entries,
        Err(error) => {
            errors.push(format!("{}: {error}", source.display()));
            return;
        }
    };
    for entry in entries {
        let copied = entry.and_then(|entry| {
            let (from, to) = (entry.path(), target.join(entry.file_name()));
            let kind = entry.file_type()?;
            if kind.is_symlink() {
                std::os::unix::fs::symlink(std::fs::read_link(&from)?, &to)?;
                keep_times(&from, &to, false)
            } else if kind.is_dir() {
                copy_into(&from, &to, errors);
                Ok(())
            } else if !kind.is_file() {
                // Opening a named pipe waits for somebody to write to it.
                let why = format!("{} is no regular file", from.display());
                Err(std::io::Error::other(why))
            } else {
                std::fs::copy(&from, &to)?;
                keep_times(&from, &to, true)
            }
        });
        if let Err(error) = copied {
            errors.push(error.to_string());
        }
    }
    let kept = std::fs::metadata(source)
        .and_then(|stats| std::fs::set_permissions(target, stats.permissions()))
        .and_then(|()| keep_times(source, target, true));
    if let Err(error) = kept {
        errors.push(format!("{}: {error}", target.display()));
    }
}

/// `copystat`'s times: the access and modification times of `from` given to `to`, of the link
/// itself where `follow` is off.
fn keep_times(from: &Path, to: &Path, follow: bool) -> std::io::Result<()> {
    use nix::sys::stat::{UtimensatFlags, utimensat};
    use nix::sys::time::TimeSpec;
    use std::os::unix::fs::MetadataExt as _;
    let stats = if follow {
        std::fs::metadata(from)?
    } else {
        std::fs::symlink_metadata(from)?
    };
    let flag = if follow {
        UtimensatFlags::FollowSymlink
    } else {
        UtimensatFlags::NoFollowSymlink
    };
    utimensat(
        nix::fcntl::AT_FDCWD,
        to,
        &TimeSpec::new(stats.atime(), stats.atime_nsec()),
        &TimeSpec::new(stats.mtime(), stats.mtime_nsec()),
        flag,
    )
    .map_err(std::io::Error::from)
}

/// A new directory for a session that keeps nothing, removed with it.
///
/// # Errors
///
/// 500 where it cannot be made: the engine would make it in the server's place, as root.
fn new_ephemeral_dir(app: &Shared, suffix: &str) -> Result<PathBuf, HttpError> {
    let path = ephemeral_base(app).join(format!("{}{suffix}", crate::catalog::random_uuid()));
    let mut builder = std::fs::DirBuilder::new();
    std::os::unix::fs::DirBuilderExt::mode(builder.recursive(true), 0o700);
    builder
        .create(&path)
        .map_err(|error| unmade(&path, &error))?;
    Ok(path)
}

/// A session's directory that could not be made, and why in the log.
fn unmade(path: &Path, error: &std::io::Error) -> HttpError {
    log::error!("Could not make {}: {error}", path.display());
    HttpError::new(StatusCode::INTERNAL_SERVER_ERROR, "Internal Server Error")
}

/// The home and shared files of a new session, and what holds a home of the user's where it is
/// until the session is recorded.
async fn resolve_storage(
    app: &Shared,
    installed: &Map<String, Value>,
    session_id: &str,
    username: &str,
    effective: &Map<String, Value>,
    home_name: Option<&str>,
    forced: Option<&Path>,
) -> Result<(PathBuf, Option<PathBuf>, Option<InUse>), HttpError> {
    let persistent_allowed = truthy(effective.get("persistent_storage"));
    if let Some(forced) = forced {
        fsutil::make_dirs(forced.to_path_buf(), 0o700)
            .await
            .map_err(|error| unmade(forced, &error))?;
        return Ok((forced.to_path_buf(), None, None));
    }
    let storage = Path::new(&app.settings.storage_path);
    let name = installed["name"].as_str().unwrap_or_default();
    if truthy(installed.get("is_meta_app")) {
        let template_name = installed["home_template_name"].as_str().unwrap_or_default();
        let template = fsutil::safe_join(
            Path::new(&app.settings.home_templates_path),
            &[template_name],
        );
        if let Some(template) = template.as_ref().filter(|template| !template.is_dir()) {
            ensure_template(app, installed, template);
        }
        let Some(template) =
            template.filter(|template| !template_name.is_empty() && template.is_dir())
        else {
            return Err(HttpError::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                &format!("Home directory template for meta app '{name}' not found on server."),
            ));
        };
        let persistent =
            persistent_allowed && home_name.is_none_or(|home| home.to_lowercase() != "cleanroom");
        if persistent {
            let invalid = || HttpError::new(StatusCode::BAD_REQUEST, "Invalid user storage path.");
            let own = auto_home(app, username, name);
            let in_use = InUse::of(username, &own)?;
            let home = fsutil::safe_join(storage, &[username, &own]).ok_or_else(invalid)?;
            let shared = fsutil::safe_join(storage, &[username, users::SHARED_FILES_DIR])
                .ok_or_else(invalid)?;
            if !home.exists() {
                log::info!(
                    "[{session_id}] First launch for meta-app. Copying template '{template_name}' for user '{username}'."
                );
                let (from, to) = (template.clone(), home.clone());
                let _ = tokio::task::spawn_blocking(move || copytree(&from, &to)).await;
                app.storage_usage.changed(&home);
            }
            return Ok((home, Some(shared), Some(in_use)));
        }
        let home = ephemeral_base(app).join(crate::catalog::random_uuid());
        log::info!(
            "[{session_id}] Launching meta-app in cleanroom mode. Copying template '{template_name}' to ephemeral storage."
        );
        let to = home.clone();
        let _ = tokio::task::spawn_blocking(move || copytree(&template, &to)).await;
        return Ok((home, Some(new_ephemeral_dir(app, "_shared")?), None));
    }
    let persistent = persistent_allowed && truthy(installed.get("home_directories"));
    let home_name = if persistent {
        home_name
    } else {
        Some("cleanroom")
    };
    if let Some(home_name) =
        home_name.filter(|home| !home.is_empty() && home.to_lowercase() != "cleanroom")
    {
        let missing = || {
            HttpError::new(
                StatusCode::NOT_FOUND,
                &format!("Home directory '{home_name}' not found."),
            )
        };
        if !users::is_plain_name(home_name) || home_name == users::SHARED_FILES_DIR {
            return Err(missing());
        }
        let in_use = InUse::of(username, home_name)?;
        let own = fsutil::safe_join(storage, &[username]).ok_or_else(missing)?;
        let home = fsutil::safe_join(&own, &[home_name]).ok_or_else(missing)?;
        let shared = fsutil::safe_join(&own, &[users::SHARED_FILES_DIR]).ok_or_else(missing)?;
        if !home.is_dir() {
            return Err(missing());
        }
        return Ok((home, Some(shared), Some(in_use)));
    }
    Ok((
        new_ephemeral_dir(app, "")?,
        Some(new_ephemeral_dir(app, "_shared")?),
        None,
    ))
}

/// A baked application's home template made where it has none: the empty one it was made with.
fn ensure_template(app: &Shared, installed: &Map<String, Value>, template: &Path) {
    let baked = app
        .bakery
        .get(installed["id"].as_str().unwrap_or_default())
        .is_some();
    if baked {
        let _ = std::fs::create_dir_all(template.join("Desktop/files"));
        let _ = std::fs::set_permissions(
            template,
            std::os::unix::fs::PermissionsExt::from_mode(0o700),
        );
    }
}

/// The GPUs this node offers, typed as the Docker provider types them.
pub(crate) fn available_gpus(app: &crate::server::App) -> Vec<Value> {
    let mut nvidia = 0;
    app.gpus
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .iter()
        .map(|gpu| {
            if let Some(offered) = &gpu.offered {
                return Value::Object(offered.clone());
            }
            let mut found = json!({ "device": gpu.device, "driver": gpu.driver });
            if let Some(model) = &gpu.model {
                found["model"] = json!(model);
            }
            if gpu.driver == "nvidia" {
                found["type"] = json!("nvidia");
                found["index"] = json!(gpu.index.unwrap_or(nvidia));
                nvidia += 1;
            } else {
                found["type"] = json!("dri3");
            }
            found
        })
        .collect()
}

/// The GPU of a launch: a device of this node, `auto`, or `auto:<kind>`, the one of the kind the
/// node prefers with the fewest sessions on it.
fn validate_gpu(
    app: &Shared,
    selected: Option<&str>,
    effective: &Map<String, Value>,
    installed: &Map<String, Value>,
) -> Result<Option<Value>, HttpError> {
    let Some(selected) = selected.filter(|selected| !selected.is_empty()) else {
        return Ok(None);
    };
    if !truthy(effective.get("gpu")) {
        return Ok(None);
    }
    let mut using: std::collections::HashMap<String, i64> = std::collections::HashMap::new();
    let mut alone = std::collections::HashSet::new();
    for data in app
        .sessions
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .values()
    {
        if let Some(device) = data["gpu_config"]["device"]
            .as_str()
            .filter(|device| !device.is_empty())
        {
            *using.entry(device.to_owned()).or_default() += 1;
            if truthy(data.get("gpu_exclusive")) {
                alone.insert(device.to_owned());
            }
        }
    }
    let slots = app.settings.node_gpu_slots;
    if slots != 0 && using.values().sum::<i64>() >= slots {
        return Err(HttpError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "Every GPU slot of this node is taken.",
        ));
    }
    let exclusive = !effective
        .get("gpu_share")
        .is_none_or(|share| truthy(Some(share)));
    let free = |gpu: &Value| {
        let device = gpu["device"].as_str().unwrap_or_default();
        !alone.contains(device) && !(exclusive && using.get(device).is_some_and(|count| *count > 0))
    };
    let kind_name = |kind: &str| {
        GPU_KINDS
            .iter()
            .find(|(id, _)| *id == kind)
            .map_or(kind, |(_, name)| *name)
            .to_owned()
    };
    let app_name = installed["name"].as_str().unwrap_or_default();
    let gpus = available_gpus(app);
    if let Some(kind) = selected
        .strip_prefix("auto")
        .filter(|rest| rest.is_empty() || rest.starts_with(':'))
    {
        let kind = kind.trim_start_matches(':');
        if !kind.is_empty() && !GPU_KINDS.iter().any(|(id, _)| *id == kind) {
            return Err(HttpError::new(
                StatusCode::BAD_REQUEST,
                &format!("Unknown kind of GPU '{kind}'."),
            ));
        }
        if !kind.is_empty() && !spec::supports_gpu(installed, kind) {
            return Err(HttpError::new(
                StatusCode::BAD_REQUEST,
                &format!(
                    "App '{app_name}' does not support {} GPUs.",
                    kind_name(kind)
                ),
            ));
        }
        let supported: Vec<&Value> = gpus
            .iter()
            .filter(|gpu| {
                let gpu_kind = gpu["type"].as_str().unwrap_or_default();
                if kind.is_empty() {
                    spec::supports_gpu(installed, gpu_kind)
                } else {
                    gpu_kind == kind
                }
            })
            .collect();
        if supported.is_empty() {
            if !kind.is_empty() {
                return Err(HttpError::new(
                    StatusCode::BAD_REQUEST,
                    &format!("This node has no {} GPU.", kind_name(kind)),
                ));
            }
            return Ok(None);
        }
        let preferred = app.settings.node_gpu_prefer.trim().to_lowercase();
        let mut candidates: Vec<&Value> = supported.into_iter().filter(|gpu| free(gpu)).collect();
        candidates.sort_by_key(|gpu| {
            (
                gpu["type"].as_str() != Some(preferred.as_str())
                    || !GPU_KINDS.iter().any(|(id, _)| *id == preferred),
                using
                    .get(gpu["device"].as_str().unwrap_or_default())
                    .copied()
                    .unwrap_or_default(),
            )
        });
        return candidates
            .first()
            .map(|gpu| Some((*gpu).clone()))
            .ok_or_else(|| {
                HttpError::new(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "Every GPU of this node is taken.",
                )
            });
    }
    let gpu = gpus
        .iter()
        .find(|gpu| gpu["device"] == selected)
        .ok_or_else(|| {
            HttpError::new(
                StatusCode::BAD_REQUEST,
                &format!("Selected GPU '{selected}' is not available."),
            )
        })?;
    if !free(gpu) {
        return Err(HttpError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "That GPU is taken; pick another or try later.",
        ));
    }
    let kind = gpu["type"].as_str().unwrap_or_default();
    if !spec::supports_gpu(installed, kind) {
        return Err(HttpError::new(
            StatusCode::BAD_REQUEST,
            &format!(
                "App '{app_name}' does not support {} GPUs.",
                kind_name(kind)
            ),
        ));
    }
    Ok(Some(gpu.clone()))
}

/// The path a new session opens at: its room with a controller token, else itself.
fn session_url_for(session_id: &str, access_token: &str, controller: Option<&str>) -> String {
    match controller {
        Some(controller) => {
            format!("/room/{session_id}?access_token={access_token}&token={controller}")
        }
        None => format!("/{session_id}/?access_token={access_token}"),
    }
}

/// The cached autostart script of an application's store, for the session's flavour.
async fn autostart_cache(
    app: &Shared,
    installed: &Map<String, Value>,
    wayland: bool,
) -> Option<PathBuf> {
    let source = installed["source"].as_str().unwrap_or_default();
    let store = app.catalog.read().await.store(source)?;
    let store_name = store
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let source_app_id = installed["source_app_id"].as_str().unwrap_or_default();
    let suffix = if wayland { "-wayland" } else { "" };
    let cache = fsutil::safe_join(
        Path::new(&app.settings.autostart_cache_path),
        &[&store_name, &format!("{source_app_id}{suffix}")],
    );
    if cache.is_none() {
        crate::log_as!(
            "app.config_store",
            error,
            "Refusing autostart cache path for unsafe name {}/{}",
            crate::users::python_repr(&store_name),
            crate::users::python_repr(source_app_id)
        );
    }
    cache
}

/// What a container of an application in a session is started from.
struct Container<'a> {
    installed: &'a Map<String, Value>,
    session_id: &'a str,
    base_env: spec::Env,
    extra_env: spec::Env,
    language: Option<&'a str>,
    wayland: bool,
    gpu: Option<Value>,
    home: Option<&'a Path>,
    shared: Option<&'a Path>,
    effective: &'a Map<String, Value>,
    image: Option<&'a str>,
}

/// A container's spec: its template, autostart script, the user's PRoot Apps catalog and the
/// browser policy's files, the image the Bakery built where there is one, the resources capped to
/// the user's.
///
/// # Errors
///
/// 409 where the application names a browser policy this node lacks.
async fn container_spec(
    app: &Shared,
    container: Container<'_>,
) -> Result<spec::LaunchSpec, HttpError> {
    let Container {
        installed,
        session_id,
        base_env,
        extra_env,
        language,
        wayland,
        gpu,
        home,
        shared,
        effective,
        image,
    } = container;
    let proot_catalog = app.proot.mount_path_for(effective);
    let policy = installed.get("browser_policy").and_then(Value::as_str);
    let policy_volumes = app.browser_policies.mounts_for(policy).map_err(|error| {
        if error.kind() == std::io::ErrorKind::NotFound {
            // Launching without the policy would open the browser unrestricted.
            HttpError::new(
                StatusCode::CONFLICT,
                &format!(
                    "The browser policy of '{}' is not on this node; assign the application one that exists.",
                    installed["name"].as_str().unwrap_or_default()
                ),
            )
        } else {
            log::error!("[{session_id}] Could not write the browser policy's files: {error}");
            HttpError::new(StatusCode::INTERNAL_SERVER_ERROR, "Internal Server Error")
        }
    })?;
    let template_name = installed["app_template"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    let template = {
        let templates = app
            .templates
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        templates
            .names()
            .any(|name| *name == template_name)
            .then(|| templates.get(&template_name))
    };
    let cache = autostart_cache(app, installed, wayland).await;
    let mut built = spec::build_launch_spec(spec::SpecRequest {
        app: installed,
        template: template.as_ref(),
        session_id,
        base_env,
        extra_env,
        language,
        wayland,
        gpu_config: gpu,
        home,
        shared,
        forced_env: spec::hardening_env(effective),
        container_config_path: &app.settings.container_config_path,
        autostart_cache: cache.as_deref(),
        proot_catalog: proot_catalog.as_deref().map(|catalog| {
            (
                catalog,
                crate::prootapps::default_repo(&app.settings.proot_apps_remote),
            )
        }),
        policy_volumes,
    });
    if let Some(Value::Object(config)) = built.app_config.get_mut("provider_config") {
        if let Some(tag) = image {
            config.insert("image".into(), json!(tag));
        }
        if let Some(Value::Object(overrides)) = config.get_mut("docker_overrides") {
            spec::cap_resources(overrides, effective);
        }
    }
    Ok(built)
}

/// Start a container of `built` on the backend: a pod on Kubernetes, else a container of the
/// engine on the session's own network, or the gateway's where it leaves through one.
async fn start_instance(
    app: &Shared,
    session_id: &str,
    built: &spec::LaunchSpec,
    room: Option<provider::Room>,
    gateway: Option<&Value>,
    step: &provider::Step,
) -> Result<provider::Instance, provider::LaunchError> {
    if let Some(kube) = crate::backend::kube(app) {
        return crate::kubernetes::sessions::launch(
            app,
            kube.map_err(provider::LaunchError::Failed)?,
            crate::kubernetes::sessions::Launch {
                session_id,
                spec: built,
                room,
                step,
                vpn: gateway,
            },
        )
        .await;
    }
    let host = app
        .running
        .host
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    let router_image =
        crate::registries::mirror(&app.settings.vpn_image, &app.settings.image_mirrors);
    provider::launch(provider::Launch {
        session_id,
        spec: built,
        network: gateway
            .and_then(|info| info["network"].as_str().map(str::to_owned))
            .or_else(|| host.network.clone()),
        room,
        host,
        image_mirrors: &app.settings.image_mirrors,
        registry_auth_path: &app.settings.registry_auth_path,
        step,
        vpn: gateway.map(|info| provider::Gateway {
            resolv_conf: info["resolv_conf"].as_str().unwrap_or_default(),
            gateway_ip: info["gateway_ip"].as_str().unwrap_or_default(),
            image: router_image.clone(),
        }),
        router: provider::networks::Router {
            image: &router_image,
            registry_auth_path: &app.settings.registry_auth_path,
            pool: provider::networks::pool_of(&app.settings.session_subnets),
        },
    })
    .await
}

/// The session's VPN record with the spoke a gateway's acquire gave this container.
fn with_spoke(vpn: &Value, info: &Value) -> Value {
    let mut held = vpn.clone();
    for spoke in ["spoke_public_key", "spoke_address"] {
        if let (Some(value), Value::Object(held)) = (info.get(spoke), &mut held) {
            held.insert(spoke.into(), value.clone());
        }
    }
    held
}

fn launch_refusal(failure: provider::LaunchError) -> HttpError {
    match failure {
        provider::LaunchError::Refused(status, detail) => HttpError::new(status, &detail),
        provider::LaunchError::Failed(why) => {
            HttpError::new(StatusCode::INTERNAL_SERVER_ERROR, &why)
        }
    }
}

/// Start (or reuse) a container of another application inside a session, as a collaboration
/// room swaps between applications: its entry of the session's `container_registry`.
///
/// Its home follows the rule a first launch does: kept where the user keeps homes and the
/// application has them (a meta-app's copied from its template), else a new cleanroom home, which
/// lives until the session ends. Its GPU is the session's where the application takes that kind,
/// and it leaves through the session's VPN.
///
/// # Errors
///
/// 404 for a session or application that is unknown; 400 for a template's network mode in a
/// session that leaves through a VPN; 409 where the session's VPN profile is gone or the session
/// ended while the application started; what the Bakery or the backend refused.
pub(in crate::api) async fn ensure_container_for_session(
    app: &Shared,
    session_id: &str,
    target: &str,
    timezone: Option<&str>,
) -> Result<Value, HttpError> {
    let session = app
        .sessions
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(session_id)
        .and_then(Value::as_object)
        .cloned()
        .ok_or_else(|| HttpError::new(StatusCode::NOT_FOUND, "Session not found."))?;
    if let Some(entry) = session
        .get("container_registry")
        .and_then(|registry| registry.get(target))
    {
        return Ok(entry.clone());
    }
    let installed = app
        .catalog
        .read()
        .await
        .app(target)
        .cloned()
        .ok_or_else(|| {
            HttpError::new(StatusCode::NOT_FOUND, &format!("App {target} not found."))
        })?;
    let wayland = session
        .get("wayland_mode")
        .is_none_or(|on| truthy(Some(on)));
    let username = text(&session, "username").to_owned();
    let effective = (!username.is_empty()).then(|| {
        app.users
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .effective_settings(&username, None)
    });
    let ephemeral = ephemeral_base(app);
    let under_ephemeral = |path: &Path| path.starts_with(&ephemeral) && path != ephemeral;
    let current = PathBuf::from(text(&session, "host_mount_path"));
    let current_ephemeral = !current.as_os_str().is_empty() && under_ephemeral(&current);
    let meta = truthy(installed.get("is_meta_app"));
    let keeps = effective.as_ref().is_none_or(|effective| {
        truthy(effective.get("persistent_storage"))
            && (meta || truthy(installed.get("home_directories")))
    });
    let template = installed["home_template_name"]
        .as_str()
        .filter(|name| meta && !name.is_empty())
        .and_then(|name| fsutil::safe_join(Path::new(&app.settings.home_templates_path), &[name]))
        .filter(|template| template.is_dir());
    let mut cleanroom_homes: Vec<Value> = session
        .get("cleanroom_homes")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let home = if current_ephemeral || !keeps {
        let home = new_ephemeral_dir(app, "")?;
        // Each is deleted with the session, whichever app's home is the current one by then.
        cleanroom_homes.push(json!(home.to_string_lossy()));
        if let Some(template) = template {
            let to = home.clone();
            let _ = tokio::task::spawn_blocking(move || {
                let _ = std::fs::remove_dir(&to);
                copytree(&template, &to)
            })
            .await;
        }
        Some(home)
    } else if username.is_empty() {
        None
    } else {
        let name = installed["name"].as_str().unwrap_or_default();
        let home = fsutil::safe_join(
            Path::new(&app.settings.storage_path),
            &[&username, &auto_home(app, &username, name)],
        )
        .ok_or_else(|| HttpError::new(StatusCode::BAD_REQUEST, "Invalid user storage path."))?;
        let template = template.filter(|_| !home.exists());
        let to = home.clone();
        let _ = tokio::task::spawn_blocking(move || {
            if let Some(template) = template {
                copytree(&template, &to);
            }
            let mut builder = std::fs::DirBuilder::new();
            std::os::unix::fs::DirBuilderExt::mode(builder.recursive(true), 0o700);
            builder.create(&to)
        })
        .await;
        Some(home)
    };
    let current_text = json!(current.to_string_lossy());
    if current_ephemeral && !cleanroom_homes.contains(&current_text) {
        // The first app's, which no list holds yet.
        cleanroom_homes.push(current_text);
    }
    if let Some(Value::Object(live)) = app
        .sessions
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get_mut(session_id)
    {
        live.insert("cleanroom_homes".into(), Value::Array(cleanroom_homes));
        live.insert(
            "host_mount_path".into(),
            home.as_ref()
                .map_or(Value::Null, |home| json!(home.to_string_lossy())),
        );
    }
    let shared = Some(PathBuf::from(text(&session, "shared_files_path")))
        .filter(|shared| !shared.as_os_str().is_empty() && shared.exists());
    let collaboration = truthy(session.get("is_collaboration"));
    let master = collaboration.then(|| text(&session, "master_token").to_owned());
    let room = master.clone().map(|master_token| provider::Room {
        master_token,
        initial_tokens: crate::collaboration::initial_tokens(&session),
    });
    let gpu = session
        .get("gpu_config")
        .filter(|gpu| truthy(Some(gpu)))
        .filter(|gpu| spec::supports_gpu(&installed, gpu["type"].as_str().unwrap_or_default()))
        .cloned();
    let base = match installed.get("base_app_id").and_then(Value::as_str) {
        Some(base_id) => app.catalog.read().await.app(base_id).cloned(),
        None => None,
    };
    let recipe = app.bakery.recipe_for(&installed, base.as_ref());
    let quiet = |_: &str, _: &[(&str, &str)]| {};
    let baked = crate::bakery::builds::image_for(app, &installed, recipe, &quiet)
        .await
        .map_err(|(status, detail)| HttpError::new(status, &detail))?;
    let no_settings = Map::new();
    let effective = effective.as_ref().unwrap_or(&no_settings);
    let field = |name: &str, fallback: &'static str| {
        session
            .get(name)
            .map_or_else(|| fallback.to_owned(), crate::yaml::python_str)
    };
    let built = container_spec(
        app,
        Container {
            installed: &installed,
            session_id,
            base_env: spec::session_base_env(
                &app.settings,
                session_id,
                &field("custom_user", "abc"),
                &field("password", "abc"),
                master.as_deref(),
                &spec::resolve_timezone(&[
                    timezone,
                    session.get("timezone").and_then(Value::as_str),
                ]),
            ),
            extra_env: spec::Env::new(),
            language: None,
            wayland,
            gpu,
            home: home.as_deref(),
            shared: shared.as_deref(),
            effective,
            image: baked.as_deref(),
        },
    )
    .await?;
    let vpn = session.get("vpn").filter(|vpn| truthy(Some(vpn)));
    if vpn.is_some()
        && truthy(built.app_config["provider_config"]["docker_overrides"].get("network_mode"))
    {
        return Err(HttpError::new(
            StatusCode::BAD_REQUEST,
            "The application's template sets a network mode, which leaves no room for a VPN.",
        ));
    }
    let mut gateway = None;
    let mut holding = None;
    if let Some(vpn) = vpn {
        let record = app
            .vpn
            .read()
            .get(vpn["profile"].as_str().unwrap_or_default())
            .and_then(Value::as_object)
            .cloned();
        let endpoint = record.as_ref().and_then(|record| {
            crate::vpn::endpoint_of(record, vpn["endpoint"].as_str().unwrap_or_default())
        });
        let (Some(record), Some(endpoint)) = (record, endpoint) else {
            return Err(HttpError::new(
                StatusCode::CONFLICT,
                "The session's VPN profile is gone.",
            ));
        };
        let (info, hold) = crate::vpn::gateways::acquire(
            app,
            &record,
            &endpoint,
            &format!("{session_id}:{target}"),
            &quiet,
        )
        .await
        .map_err(launch_refusal)?;
        gateway = Some(info);
        holding = Some(hold);
    }
    let held_vpn = vpn
        .zip(gateway.as_ref())
        .map(|(vpn, info)| with_spoke(vpn, info));
    let instance =
        match start_instance(app, session_id, &built, room, gateway.as_ref(), &quiet).await {
            Ok(instance) => instance,
            Err(failure) => {
                drop(holding);
                if let Some(held) = &held_vpn {
                    crate::vpn::gateways::release(app, held).await;
                }
                return Err(launch_refusal(failure));
            }
        };
    let mut entry = json!({
        "instance_id": instance.instance_id,
        "ip": instance.ip,
        "port": instance.port,
        "app_id": target,
        "created_at": crate::running::now(),
        "template_limits": built.limits,
    });
    if let Some(held) = &held_vpn {
        entry["vpn"] = held.clone();
    }
    if let Some(low) = &instance.low_limits {
        entry["low_limits"] = low.clone();
    }
    let registered = {
        let mut sessions = app
            .sessions
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match sessions.get_mut(session_id).and_then(Value::as_object_mut) {
            Some(live) if live.get("access_token") == session.get("access_token") => {
                if let Some(registry) = live
                    .entry("container_registry")
                    .or_insert_with(|| json!({}))
                    .as_object_mut()
                {
                    registry.insert(target.to_owned(), entry.clone());
                }
                true
            }
            _ => false,
        }
    };
    drop(holding);
    if !registered {
        // The session was stopped while the app started: what started goes.
        if let Err(error) = crate::backend::stop(app, &instance.instance_id).await {
            log::error!(
                "[{session_id}] Could not remove an app started after its session ended: {error}"
            );
        }
        if let Some(held) = &held_vpn {
            crate::vpn::gateways::release(app, held).await;
        }
        return Err(HttpError::new(StatusCode::CONFLICT, "The session ended."));
    }
    save_sessions(app).await;
    Ok(entry)
}

/// Start a new session for a user on this node: `{"session_url", "session_id", "own_origin"}`,
/// the last whether only an origin apart from the web app's serves it, and `low_limits` where the
/// cluster gave it limits too low for a desktop ([`crate::kubernetes::pods::low_limits`]).
#[expect(
    clippy::too_many_lines,
    reason = "one launch, as the Python server runs it"
)]
pub(in crate::api) async fn launch_application(
    app: &Shared,
    request: LaunchRequest,
    user: &SignedIn,
    followed: Option<&str>,
) -> Result<Value, HttpError> {
    let LaunchRequest {
        application_id,
        home_name,
        env,
        language,
        selected_gpu,
        file,
        forced_rw_mount,
        room,
        wayland,
        timezone,
        vpn,
        vpn_endpoint,
        baked_image,
    } = request;
    let username = user.username.as_str();
    let effective = &user.effective;
    let installed = app
        .catalog
        .read()
        .await
        .app(&application_id)
        .cloned()
        .ok_or_else(|| {
            HttpError::new(
                StatusCode::NOT_FOUND,
                &format!("Application with ID '{application_id}' not found."),
            )
        })?;
    if !user.is_admin
        && !super::super::applications::user_can_access(&installed, username, &user.groups)
    {
        return Err(HttpError::new(
            StatusCode::FORBIDDEN,
            "This application is not open to this account.",
        ));
    }
    let vpn_choice = match vpn.as_deref().filter(|vpn| !vpn.is_empty()) {
        Some(vpn) => {
            let kept = app.vpn.read();
            let groups = crate::vpn::groups_of(&user.groups, effective);
            let user_of = (username, user.is_admin, groups.as_slice());
            let chosen = crate::vpn::choose(
                &kept,
                vpn,
                vpn_endpoint.as_deref(),
                Some(user_of),
                effective,
                &app.settings.store_key,
            )
            .map_err(|(status, why)| {
                HttpError::new(
                    StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_REQUEST),
                    why,
                )
            })?;
            Some(chosen)
        }
        None => None,
    };
    let native = user.via != "key";
    let session_id = crate::catalog::random_uuid();
    let access_token = crate::application_keys::token_urlsafe(32);
    let (rules, master, controller, viewer) = if room {
        let rules = rules_for(app, effective)?;
        (
            Some(rules),
            Some(crate::application_keys::token_urlsafe(32)),
            Some(crate::application_keys::token_urlsafe(16)),
            Some(crate::application_keys::token_urlsafe(16)),
        )
    } else {
        (None, None, None, None)
    };
    let custom_user = crate::catalog::random_uuid();
    let password = crate::catalog::random_uuid();
    let timezone = spec::resolve_timezone(&[timezone.as_deref()]);
    app.running.step(followed, "storage", &[]);
    // Held until the session is recorded, which is what a move looks at.
    let (home, shared, _in_use) = resolve_storage(
        app,
        &installed,
        &session_id,
        username,
        effective,
        home_name.as_deref(),
        forced_rw_mount.as_deref(),
    )
    .await?;
    if selected_gpu.as_deref().is_some_and(|gpu| !gpu.is_empty())
        && let Some(Ok(kube)) = crate::backend::kube(app)
        && let Err(error) = crate::kubernetes::gpus::refresh(app, kube).await
    {
        log::error!("[{session_id}] The GPU options were not read again: {error}");
    }
    let gpu = validate_gpu(app, selected_gpu.as_deref(), effective, &installed)?;
    let ephemeral = ephemeral_base(app);
    let under_ephemeral = |path: &Path| path.starts_with(&ephemeral) && path != ephemeral;
    let persistent = !under_ephemeral(&home) && forced_rw_mount.is_none();
    if persistent {
        check_storage(app, user).await?;
        // The session starts over the node's copy; the store's newer files arrive under it.
        if let Some(shared) = shared.as_deref().filter(|_| crate::filesync::enabled(app)) {
            crate::filesync::pull_later(app, username, shared);
        }
    }
    let base = match installed.get("base_app_id").and_then(Value::as_str) {
        Some(base_id) => app.catalog.read().await.app(base_id).cloned(),
        None => None,
    };
    let baked = match baked_image {
        Some(tag) => Some(tag),
        None => {
            let recipe = app.bakery.recipe_for(&installed, base.as_ref());
            let (running, at) = (app.clone(), followed.map(str::to_owned));
            let step = move |stage: &str, detail: &[(&str, &str)]| {
                running.running.step(at.as_deref(), stage, detail);
            };
            crate::bakery::builds::image_for(app, &installed, recipe, &step)
                .await
                .map_err(|(status, detail)| {
                    app.running.finish(followed, Map::new(), &detail);
                    HttpError::new(status, &detail)
                })?
        }
    };
    let mut built = container_spec(
        app,
        Container {
            installed: &installed,
            session_id: &session_id,
            base_env: spec::session_base_env(
                &app.settings,
                &session_id,
                &custom_user,
                &password,
                master.as_deref(),
                &timezone,
            ),
            extra_env: env,
            language: language.as_deref(),
            wayland,
            gpu: gpu.clone(),
            home: Some(&home),
            shared: shared.as_deref(),
            effective,
            image: baked.as_deref(),
        },
    )
    .await?;
    if vpn_choice.is_some()
        && truthy(built.app_config["provider_config"]["docker_overrides"].get("network_mode"))
    {
        let detail =
            "The application's template sets a network mode, which leaves no room for a VPN.";
        app.running.finish(followed, Map::new(), detail);
        return Err(HttpError::new(StatusCode::BAD_REQUEST, detail));
    }
    let mut launch_context = built.launch_context.clone();
    if let (Some((bytes, filename, open)), Some(shared)) = (&file, &shared)
        && !filename.is_empty()
    {
        // The user's sessions write this folder: the file is made in it by name, past any link.
        let placed = (|| -> Result<String, fsutil::Refusal> {
            let dir_fd = fsutil::open_directory_within(shared, shared)?;
            let (fd, actual) = fsutil::create_exclusive(&dir_fd, filename, 0o644)?;
            let mut out = std::fs::File::from(fd);
            std::io::Write::write_all(&mut out, bytes)?;
            nix::sys::stat::fchmod(&out, nix::sys::stat::Mode::from_bits_truncate(0o644))?;
            Ok(actual)
        })()
        .map_err(|error| {
            log::error!("[{session_id}] Could not place the launch's file: {error}");
            super::super::accounts::internal(&format!("{error:?}"))
        })?;
        app.storage_usage.stored(shared, bytes.len() as u64);
        if *open {
            built.env.insert(
                "SEALSKIN_FILE".into(),
                json!(format!(
                    "{}/Desktop/files/{placed}",
                    app.settings.container_config_path.trim_end_matches('/')
                )),
            );
            launch_context = json!({ "type": "file", "value": filename });
        }
    }
    let followed_owned = followed.map(str::to_owned);
    let running = app.clone();
    let step = move |stage: &str, detail: &[(&str, &str)]| {
        running
            .running
            .step(followed_owned.as_deref(), stage, detail)
    };
    let image = baked.as_deref().unwrap_or_else(|| {
        installed["provider_config"]["image"]
            .as_str()
            .unwrap_or_default()
    });
    let mut vpn_record = Value::Null;
    let mut gateway: Option<Value> = None;
    let mut holding = None;
    let outcome = async {
        if let Some((record, endpoint)) = &vpn_choice {
            let (info, hold) =
                crate::vpn::gateways::acquire(app, record, endpoint, &session_id, &step).await?;
            holding = Some(hold);
            vpn_record = json!({
                "profile": record.get("id"),
                "endpoint": endpoint.get("id"),
                "key": info["key"],
                "name": record.get("name"),
                "label": endpoint.get("label"),
            });
            for spoke in ["spoke_public_key", "spoke_address"] {
                if let Some(value) = info.get(spoke) {
                    vpn_record[spoke] = value.clone();
                }
            }
            gateway = Some(info);
        }
        let room = master.as_ref().map(|master| provider::Room {
            master_token: master.clone(),
            initial_tokens: json!({ controller.clone().unwrap_or_default(): { "role": "controller", "slot": null, "mk_control": true } }),
        });
        let instance =
            start_instance(app, &session_id, &built, room, gateway.as_ref(), &step).await?;
        app.running.step(followed, "client", &[]);
        let required = native
            && (!app.settings.session_isolation || app.settings.session_host().is_some());
        match crate::webclient::root_for_session(app, image, &built.env, required).await {
            Ok(root) => Ok((instance, root)),
            Err(detail) => {
                if let Err(error) = crate::backend::stop(app, &instance.instance_id).await {
                    log::error!(
                        "Could not remove the instance of a refused launch {}: {error}",
                        instance.instance_id
                    );
                }
                Err(provider::LaunchError::Refused(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    detail,
                ))
            }
        }
    }
    .await;
    let (instance, web_root) = match outcome {
        Ok(done) => done,
        Err(failure) => {
            let made: Vec<PathBuf> = [Some(home.as_path()), shared.as_deref()]
                .into_iter()
                .flatten()
                .filter(|path| under_ephemeral(path))
                .map(Path::to_path_buf)
                .collect();
            let _ = tokio::task::spawn_blocking(move || {
                for path in made {
                    let _ = fsutil::remove_dir_all(&path);
                }
            })
            .await;
            drop(holding);
            if let Some(info) = &gateway {
                let held = if vpn_record.is_null() {
                    info
                } else {
                    &vpn_record
                };
                crate::vpn::gateways::release(app, held).await;
            }
            let (status, detail, why) = match failure {
                provider::LaunchError::Refused(status, detail) => (status, detail.clone(), detail),
                provider::LaunchError::Failed(why) => {
                    (StatusCode::INTERNAL_SERVER_ERROR, INTERNAL.to_owned(), why)
                }
            };
            log::error!(
                "[{session_id}] Unhandled exception during launch for app '{application_id}': {why}"
            );
            app.running.finish(followed, Map::new(), &detail);
            return Err(HttpError::new(status, &detail));
        }
    };
    let now = crate::running::now();
    let home_text = home.to_string_lossy().into_owned();
    let mut session = json!({
        "instance_id": instance.instance_id,
        "ip": instance.ip,
        "port": instance.port,
        "created_at": now,
        "access_token": access_token,
        "provider_app_id": application_id,
        "username": username,
        "app_name": installed["name"],
        "app_logo": installed["logo"],
        "host_mount_path": home_text,
        "shared_files_path": shared.as_ref().map(|shared| shared.to_string_lossy().into_owned()),
        "launch_context": launch_context,
        "custom_user": custom_user,
        "password": password,
        "gpu_config": gpu,
        "gpu_exclusive": gpu.is_some() && !effective.get("gpu_share").is_none_or(|share| truthy(Some(share))),
        "native": native,
        "lab": forced_rw_mount.is_some() && native,
        "web_root": web_root,
        "home_name": home_name.clone().unwrap_or_default(),
        "language": language.clone().unwrap_or_default(),
        "selected_gpu": selected_gpu.clone().unwrap_or_default(),
        "provider_groups": user.provider_groups,
        "wayland_mode": wayland,
        "timezone": timezone,
        "vpn": vpn_record.clone(),
        "container_registry": {
            application_id.clone(): {
                "instance_id": instance.instance_id,
                "ip": instance.ip,
                "port": instance.port,
                "app_id": application_id,
                "created_at": now,
                "template_limits": built.limits,
            }
        },
    });
    if let Some(low) = &instance.low_limits {
        session["container_registry"][&application_id]["low_limits"] = low.clone();
    }
    let own_origin = native && app.settings.session_isolation;
    if own_origin {
        session["own_origin"] = json!(true);
    }
    if room {
        session["is_collaboration"] = json!(true);
        session["master_token"] = json!(master);
        session["controller_token"] = json!(controller);
        session["viewer_token"] = json!(viewer);
        session["viewers"] = json!([]);
        session["collaboration_rules"] = rules.unwrap_or(Value::Null);
    }
    app.sessions
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .insert(session_id.clone(), session);
    app.running.started(&session_id);
    // The registered session holds the gateway from here on.
    drop(holding);
    save_sessions(app).await;
    if persistent {
        let cluster = Path::new(&app.settings.cluster_path);
        let home_dir = home
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        if homes::node_of_home(cluster, username, &home_dir).is_none()
            && let Err(error) = homes::record_home(cluster, username, &home_dir, Some(&app.node_id))
        {
            log::error!("Could not record the home '{home_dir}' of '{username}': {error}");
        }
    }
    let url = session_url_for(&session_id, &access_token, controller.as_deref());
    let mut result = Map::new();
    result.insert("session_url".into(), json!(url));
    result.insert("session_id".into(), json!(session_id));
    result.insert("own_origin".into(), json!(own_origin));
    if let Some(low) = &instance.low_limits {
        result.insert("low_limits".into(), low.clone());
    }
    let mut answer = result.clone();
    app.running.finish(followed, result, "");
    end_unless_opened(app, followed, &session_id, None);
    crate::audit::record(
        &app.settings.node_state_path,
        "launch",
        username,
        &[
            ("session", json!(session_id)),
            ("app", installed["name"].clone()),
            (
                "gpu",
                if gpu.is_some() {
                    json!(true)
                } else {
                    Value::Null
                },
            ),
            ("room", if room { json!(true) } else { Value::Null }),
            ("vpn", vpn_record["name"].clone()),
        ],
    );
    log::info!(
        "[{session_id}] Session ready for {username}. Proxying to {}:{}",
        instance.ip,
        instance.port
    );
    let controller = if room { controller.as_deref() } else { None };
    answer["session_url"] = json!(session_url_for(&session_id, &access_token, controller));
    Ok(Value::Object(answer))
}

#[cfg(test)]
mod rooms;

#[cfg(test)]
mod tests {
    use super::*;

    const FIREFOX: &str = "lscr.io/linuxserver/firefox:latest";

    fn installed(policy: &str) -> Map<String, Value> {
        json!({
            "id": "firefox", "name": "Firefox", "source": "Test Store", "app_template": "Default", "browser_policy": policy,
            "provider_config": { "image": FIREFOX },
        })
        .as_object()
        .cloned()
        .unwrap_or_default()
    }

    /// The spec of a plain launch of `installed`, run from `image` where given.
    async fn spec_of(
        app: &Shared,
        installed: &Map<String, Value>,
        image: Option<&str>,
    ) -> Result<spec::LaunchSpec, HttpError> {
        let effective = Map::new();
        let container = Container {
            installed,
            session_id: "sess",
            base_env: Map::new(),
            extra_env: Map::new(),
            language: None,
            wayland: false,
            gpu: None,
            home: None,
            shared: None,
            effective: &effective,
            image,
        };
        container_spec(app, container).await
    }

    #[test]
    fn a_named_pipe_left_in_a_template_holds_up_no_copy() {
        let state = tempfile::tempdir().expect("a directory");
        let (from, to) = (state.path().join("template"), state.path().join("home"));
        std::fs::create_dir_all(from.join("sub")).expect("a directory");
        nix::unistd::mkfifo(
            &from.join("pipe"),
            nix::sys::stat::Mode::from_bits_truncate(0o600),
        )
        .expect("a pipe");
        std::fs::write(from.join("sub/kept"), "kept").expect("written");
        let (done, copied) = std::sync::mpsc::channel();
        let home = to.clone();
        std::thread::spawn(move || {
            copytree(&from, &home);
            let _ = done.send(());
        });
        copied
            .recv_timeout(std::time::Duration::from_secs(10))
            .expect("copied in time");
        assert_eq!(
            std::fs::read(to.join("sub/kept")).expect("the file"),
            b"kept"
        );
        assert!(!to.join("pipe").exists());
    }

    #[tokio::test]
    async fn a_baked_application_gets_its_empty_template_on_any_node() {
        let state = tempfile::tempdir().expect("a directory");
        let app = crate::api::tests::start_with(state.path(), &[]);
        let body =
            json!({ "app_id": "variant", "steps": [{ "kind": "packages", "packages": ["vim"] }] });
        let recipe = crate::bakery::recipe(body.as_object().expect("an object")).expect("a recipe");
        app.bakery
            .write()
            .bakes
            .insert("variant".into(), Value::Object(recipe));
        let templates = Path::new(&app.settings.home_templates_path);
        for (id, made) in [("variant", true), ("labbed", false)] {
            let meta = json!({ "id": id, "is_meta_app": true, "base_app_id": "firefox", "home_template_name": format!("meta_{id}") });
            let template = templates.join(format!("meta_{id}"));
            ensure_template(&app, meta.as_object().expect("an object"), &template);
            assert_eq!(template.join("Desktop/files").is_dir(), made, "{id}");
            assert_eq!(template.exists(), made, "{id}");
        }
    }

    #[tokio::test]
    async fn a_launch_is_refused_when_the_policy_is_missing() {
        let state = tempfile::tempdir().expect("a directory");
        let app = crate::api::tests::start_with(state.path(), &[]);
        let refused = spec_of(&app, &installed("gone"), None).await.err();
        assert_eq!(
            refused.map(|refused| refused.status),
            Some(StatusCode::CONFLICT)
        );
    }

    #[tokio::test]
    async fn a_policy_another_node_wrote_is_taken_up_and_applied_here() {
        let state = tempfile::tempdir().expect("a directory");
        let app = crate::api::tests::start_with(state.path(), &[]);
        let settings = &app.settings;
        let (records, files) = (
            Path::new(&settings.browser_policies_path),
            Path::new(&settings.browser_policy_files_path),
        );
        assert_eq!(
            crate::store::key_for(settings, records).as_deref(),
            Some("browser_policies.yml")
        );
        assert!(crate::store::WATCHED.contains(&"browser_policies.yml"));
        assert!(
            crate::api::watch_targets(settings)
                .iter()
                .any(|(path, _)| path == records)
        );
        assert_eq!(crate::store::key_for(settings, files), None);
        let firefox = installed("p1");
        assert!(spec_of(&app, &firefox, None).await.is_err());
        let policy =
            json!([{ "id": "p1", "name": "Kiosk", "firefox": { "DisableAppUpdate": true } }]);
        crate::persistence::write_yaml(records, &policy).expect("written");
        app.browser_policies.reload().expect("readable");
        let built = spec_of(&app, &firefox, None).await.expect("a spec");
        let mounted = built
            .volumes
            .iter()
            .find(|(_, bind)| bind["bind"] == "/etc/firefox/policies/policies.json")
            .map(|(path, bind)| (path.clone(), bind["mode"].clone()))
            .expect("Firefox's policy");
        assert_eq!(mounted.1, "ro");
        let written: Value =
            serde_json::from_slice(&std::fs::read(&mounted.0).expect("written")).expect("JSON");
        assert_eq!(written, json!({ "policies": { "DisableAppUpdate": true } }));
        crate::persistence::write_yaml(records, &json!([])).expect("written");
        app.browser_policies.reload().expect("readable");
        assert!(!files.join("p1").exists());
        assert!(spec_of(&app, &firefox, None).await.is_err());
    }

    #[tokio::test]
    async fn the_baked_image_is_the_one_a_launch_runs() {
        let state = tempfile::tempdir().expect("a directory");
        let app = crate::api::tests::start_with(state.path(), &[]);
        let firefox = installed("");
        let baked = format!("{}/firefox:abc", crate::bakery::builds::IMAGE_PREFIX);
        let built = spec_of(&app, &firefox, Some(&baked)).await.expect("a spec");
        assert_eq!(built.app_config["provider_config"]["image"], json!(baked));
        assert_eq!(firefox["provider_config"]["image"], FIREFOX);
    }

    #[tokio::test]
    async fn autostart_cache_never_leaves_its_directory() {
        let state = tempfile::tempdir().expect("a directory");
        let app = crate::api::tests::start_with(state.path(), &[]);
        let victim = state.path().join("victim");
        std::fs::write(&victim, "kept").expect("written");
        let escape = format!(
            "{}{}",
            "../".repeat(8),
            victim.to_string_lossy().trim_start_matches('/')
        );
        // A store that has no script for the id, which empties the cache file.
        let (port, _) = crate::fetch::tests::listener(Vec::new()).await;
        crate::catalog::fetch_script(
            &crate::fetch::pool(),
            PathBuf::from(&app.settings.autostart_cache_path),
            String::new(),
            "SealSkin Apps".into(),
            format!("http://127.0.0.1:{port}"),
            escape.clone(),
            "",
        )
        .await;
        assert_eq!(std::fs::read_to_string(&victim).expect("read"), "kept");
        let installed = |app_id: &str| {
            json!({ "source": "SealSkin Apps", "source_app_id": app_id })
                .as_object()
                .cloned()
                .unwrap_or_default()
        };
        assert_eq!(
            autostart_cache(&app, &installed(&escape), false).await,
            None
        );
        assert!(
            autostart_cache(&app, &installed("firefox"), false)
                .await
                .expect("a path")
                .ends_with("SealSkin Apps/firefox")
        );
    }

    #[test]
    fn a_launch_takes_web_ftp_and_magnet_addresses_alone() {
        let take = |url: &str| {
            let body = json!({ "url": url, "application_id": "firefox" })
                .as_object()
                .cloned()
                .unwrap_or_default();
            crate::form::validate(
                "LaunchRequestURL",
                &[Field::required("url", Kind::Text)
                    .length(0, 8192)
                    .matching(super::super::own::URL_PATTERN)],
                &body,
            )
            .is_ok()
        };
        for refused in [
            "--renderer-cmd-prefix=/bin/sh",
            "javascript:alert(1)",
            "file:///etc/passwd",
            "https://a b",
            "",
            "https://ok.example/\n--flag",
        ] {
            assert!(!take(refused), "{refused}");
        }
        for taken in [
            "https://example.org/a?b=c#d",
            "http://10.0.0.1:8080/",
            "ftp://example.org/file",
            "magnet:?xt=urn:btih:abc",
        ] {
            assert!(take(taken), "{taken}");
        }
    }

    #[test]
    fn names_become_directory_names_as_python_makes_them() {
        assert_eq!(
            sanitize_for_filename(" Firefox  Kiosk_2 "),
            "firefox-kiosk-2"
        );
        assert_eq!(sanitize_for_filename("Ünïcode!"), "ncode");
        assert_eq!(sanitize_for_filename("!!!"), "unnamed");
        assert_eq!(sanitize_for_filename(&"a".repeat(80)).len(), 50);
    }

    fn gpu(device: &str, driver: &str) -> crate::server::Gpu {
        crate::server::Gpu {
            device: device.into(),
            driver: driver.into(),
            model: None,
            index: None,
            offered: None,
        }
    }

    /// The application of `test_launch.py`'s `make_app`, with or without NVIDIA support.
    fn nvidia_app(nvidia: bool) -> Map<String, Value> {
        json!({
            "id": "app-1", "name": "Firefox",
            "provider_config": { "image": "img:latest", "port": 3000, "nvidia_support": nvidia, "dri3_support": true },
        })
        .as_object()
        .cloned()
        .unwrap_or_default()
    }

    fn effective(gpu: bool) -> Map<String, Value> {
        json!({ "gpu": gpu })
            .as_object()
            .cloned()
            .unwrap_or_default()
    }

    #[test]
    fn validate_gpu_rejects_unsupported() {
        let state = tempfile::tempdir().expect("a directory");
        let app = crate::api::tests::start_with(state.path(), &[]);
        *app.gpus.write().expect("not poisoned") = vec![gpu("/dev/dri/renderD128", "nvidia")];
        let app_1 = nvidia_app(false);
        assert_eq!(
            validate_gpu(&app, None, &effective(true), &app_1).ok(),
            Some(None)
        );
        assert_eq!(
            validate_gpu(&app, Some("/dev/dri/renderD128"), &effective(false), &app_1).ok(),
            Some(None)
        );
        assert!(validate_gpu(&app, Some("/dev/dri/renderD128"), &effective(true), &app_1).is_err());
        assert!(validate_gpu(&app, Some("/dev/dri/renderD999"), &effective(true), &app_1).is_err());
        assert!(!spec::supports_gpu(&app_1, "nvidia"));
    }

    #[test]
    fn auto_takes_a_gpu_of_the_kind_asked_for_and_the_kind_the_node_prefers() {
        let igpu = json!({ "device": "/dev/dri/renderD128", "driver": "i915", "type": "dri3" });
        let nvidia = json!({ "device": "/dev/dri/renderD129", "driver": "nvidia", "type": "nvidia", "index": 0 });
        let both = nvidia_app(true);
        let pick = |app: &Shared, selected: &str, installed: &Map<String, Value>| {
            validate_gpu(app, Some(selected), &effective(true), installed)
        };
        let state = tempfile::tempdir().expect("a directory");
        let plain = crate::api::tests::start_with(state.path(), &[]);
        let preferring =
            crate::api::tests::start_with(state.path(), &[("node_gpu_prefer", "nvidia")]);
        for app in [&plain, &preferring] {
            *app.gpus.write().expect("not poisoned") = vec![
                gpu("/dev/dri/renderD128", "i915"),
                gpu("/dev/dri/renderD129", "nvidia"),
            ];
        }
        assert_eq!(pick(&plain, "auto", &both).ok(), Some(Some(igpu.clone())));
        assert_eq!(
            pick(&plain, "auto:nvidia", &both).ok(),
            Some(Some(nvidia.clone()))
        );
        assert_eq!(
            pick(&plain, "auto:dri3", &both).ok(),
            Some(Some(igpu.clone()))
        );
        assert_eq!(
            pick(&preferring, "auto", &both).ok(),
            Some(Some(nvidia.clone()))
        );
        // The preferred kind gives way while a GPU of it is held alone.
        preferring.sessions.write().expect("not poisoned").insert(
            "held".into(),
            json!({ "gpu_config": nvidia, "gpu_exclusive": true }),
        );
        assert_eq!(pick(&preferring, "auto", &both).ok(), Some(Some(igpu)));
        let taken = pick(&preferring, "auto:nvidia", &both).expect_err("taken");
        assert_eq!(taken.status, StatusCode::SERVICE_UNAVAILABLE);
        let unsupported =
            pick(&preferring, "auto:nvidia", &nvidia_app(false)).expect_err("unsupported");
        assert_eq!(unsupported.status, StatusCode::BAD_REQUEST);
        assert!(pick(&preferring, "auto:quantum", &both).is_err());
        *preferring.gpus.write().expect("not poisoned") = vec![gpu("/dev/dri/renderD128", "i915")];
        let missing = pick(&preferring, "auto:nvidia", &both).expect_err("missing");
        assert_eq!(missing.status, StatusCode::BAD_REQUEST);
        assert!(
            missing
                .detail
                .as_str()
                .is_some_and(|detail| detail.contains("NVIDIA")),
            "{:?}",
            missing.detail
        );
    }

    #[test]
    fn a_preferred_kind_of_gpu_is_read_in_any_case_and_a_typo_is_reported() {
        let state = tempfile::tempdir().expect("a directory");
        let nvidia = json!({ "device": "/dev/dri/renderD129", "driver": "nvidia", "type": "nvidia", "index": 0 });
        for (written, preferred) in [
            ("NVIDIA", Some(&nvidia)),
            (" nvidia ", Some(&nvidia)),
            ("nvdia", None),
        ] {
            let app = crate::api::tests::start_with(state.path(), &[("node_gpu_prefer", written)]);
            *app.gpus.write().expect("not poisoned") = vec![
                gpu("/dev/dri/renderD128", "i915"),
                gpu("/dev/dri/renderD129", "nvidia"),
            ];
            let picked = validate_gpu(&app, Some("auto"), &effective(true), &nvidia_app(true))
                .expect("a GPU")
                .expect("a GPU");
            assert_eq!(picked == nvidia, preferred.is_some(), "{written}");
        }
    }

    #[tokio::test]
    async fn home_name_stays_in_the_callers_storage() {
        let state = tempfile::tempdir().expect("a directory");
        let app = crate::api::tests::start_with(state.path(), &[]);
        let storage = Path::new(&app.settings.storage_path);
        for (user, home) in [("attacker", "work"), ("victim", "private")] {
            std::fs::create_dir_all(storage.join(user).join(home)).expect("a home");
        }
        let mut app_1 = nvidia_app(false);
        app_1.insert("home_directories".into(), json!(true));
        let allowed = json!({ "persistent_storage": true })
            .as_object()
            .cloned()
            .unwrap_or_default();
        let resolve = |home: &'static str| {
            let (app, app_1, allowed) = (app.clone(), app_1.clone(), allowed.clone());
            async move {
                resolve_storage(&app, &app_1, "s1", "attacker", &allowed, Some(home), None).await
            }
        };
        let (own, ..) = resolve("work").await.expect("its home");
        assert_eq!(
            own,
            std::fs::canonicalize(storage.join("attacker/work")).expect("real")
        );
        for name in ["../victim/private", "../../etc", "/etc"] {
            let refused = resolve(name).await.expect_err(name);
            assert_eq!(refused.status, StatusCode::NOT_FOUND, "{name}");
        }
    }

    #[tokio::test]
    async fn a_session_starts_with_no_directory_that_could_not_be_made() {
        let state = tempfile::tempdir().expect("a directory");
        let app = crate::api::tests::start_with(state.path(), &[]);
        let base = ephemeral_base(&app);
        std::fs::create_dir_all(base.parent().expect("a parent")).expect("a directory");
        let _ = std::fs::remove_dir_all(&base);
        std::fs::write(&base, "in the way").expect("written");
        let mut plain = Map::new();
        plain.insert("name".into(), json!("Browser"));
        for forced in [None, Some(base.join("lab"))] {
            let made = resolve_storage(
                &app,
                &plain,
                "s1",
                "alice",
                &Map::new(),
                None,
                forced.as_deref(),
            )
            .await;
            let Err(refused) = made else {
                panic!("started without {forced:?}");
            };
            assert_eq!(refused.status, StatusCode::INTERNAL_SERVER_ERROR);
        }
    }

    /// Meta apps whose names share no letter a directory's name takes: each has its own template's
    /// files, and one whose files are in the directory they shared before goes on there.
    #[tokio::test]
    async fn meta_apps_of_any_alphabet_have_a_home_each() {
        let state = tempfile::tempdir().expect("a directory");
        let app = crate::api::tests::start_with(state.path(), &[]);
        let storage = Path::new(&app.settings.storage_path);
        let Value::Object(allowed) = json!({ "persistent_storage": true }) else {
            unreachable!("an object literal")
        };
        let launch = |username: &'static str, name: &'static str| {
            let (app, allowed) = (app.clone(), allowed.clone());
            async move {
                let template = Path::new(&app.settings.home_templates_path).join(name);
                std::fs::create_dir_all(&template).expect("a template");
                std::fs::write(template.join("made-for"), name).expect("written");
                let meta = json!({ "id": name, "name": name, "is_meta_app": true, "home_template_name": name });
                let meta = meta.as_object().expect("an object");
                let (home, ..) = resolve_storage(&app, meta, "s1", username, &allowed, None, None)
                    .await
                    .expect("a home");
                let kept = std::fs::read_to_string(home.join("made-for")).ok();
                (home.file_name().expect("a name").to_owned(), kept)
            }
        };
        let (paint, kept) = launch("alice", "그림판").await;
        assert_eq!(kept.as_deref(), Some("그림판"));
        let (memo, kept) = launch("alice", "메모장").await;
        assert_eq!(kept.as_deref(), Some("메모장"));
        assert_ne!(paint, memo);
        assert_eq!(launch("alice", "그림판").await.0, paint);
        assert!(users::is_plain_name(&paint.to_string_lossy()));
        assert_eq!(launch("alice", "Kiosk 2").await.0, "auto-kiosk-2");
        std::fs::create_dir_all(storage.join("bob/auto-unnamed")).expect("a home");
        assert_eq!(launch("bob", "그림판").await.0, "auto-unnamed");
        // On another node of the cluster, the directory is found by its record.
        homes::record_home(
            Path::new(&app.settings.cluster_path),
            "carol",
            "auto-unnamed",
            Some("east"),
        )
        .expect("recorded");
        assert_eq!(auto_home(&app, "carol", "그림판"), "auto-unnamed");
    }
}
