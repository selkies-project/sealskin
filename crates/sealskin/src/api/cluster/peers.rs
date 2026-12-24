// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The routes other nodes call on the peer listener, each but `join`, which proves a join code
//! instead, taking only a request an approved node signed; and a user's request sent on to the
//! node it concerns.

use std::time::Duration;

use axum::body::{Body, Bytes, to_bytes};
use axum::extract::{Path as Param, Request, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use futures_util::StreamExt as _;
use serde_json::{Map, Value, json};

use super::super::{HttpError, PeerBody, RawTarget, Shared, SignedIn, answer, header_text};
use crate::cluster::{self, JoinRefused, peer};
use crate::form::{Field, Kind};
use crate::store::{self, Failed};
use crate::{fsutil, users};

/// The approved node that signed a request, its body bound where its token says so.
fn signer(app: &Shared, request: &Request) -> Result<Map<String, Value>, HttpError> {
    let target = request
        .extensions()
        .get::<RawTarget>()
        .map_or_else(|| request.uri().to_string(), |raw| raw.0.clone());
    let body = request
        .extensions()
        .get::<PeerBody>()
        .map(|body| body.0.as_ref());
    peer::verify_request(
        app,
        request.method().as_str(),
        request.headers(),
        &target,
        Some(body.unwrap_or_default()),
        true,
    )
    .map(|verified| verified.node)
}

/// The signer of a request whose body is streamed, which its token leaves unbound.
fn streaming_signer(app: &Shared, request: &Request) -> Result<Map<String, Value>, HttpError> {
    let target = request
        .extensions()
        .get::<RawTarget>()
        .map_or_else(|| request.uri().to_string(), |raw| raw.0.clone());
    peer::verify_request(
        app,
        request.method().as_str(),
        request.headers(),
        &target,
        Some(b""),
        true,
    )
    .map(|verified| verified.node)
}

fn holds(node: &Map<String, Value>, role: &str) -> bool {
    node.get("roles")
        .and_then(Value::as_array)
        .is_some_and(|roles| roles.iter().any(|held| held.as_str() == Some(role)))
}

fn plain_names(names: &[&str]) -> Result<(), HttpError> {
    if names.iter().all(|name| users::is_plain_name(name)) {
        Ok(())
    } else {
        Err(HttpError::new(StatusCode::BAD_REQUEST, "Invalid name."))
    }
}

/// `GET /peer/status`: this node's load and sessions.
pub(super) async fn status(
    State(app): State<Shared>,
    request: Request,
) -> Result<Response, HttpError> {
    signer(&app, &request)?;
    Ok(answer(StatusCode::OK, &cluster::local_status(&app)))
}

/// `POST /peer/notify`: another node changed the shared records; read them now.
pub(super) async fn notify(
    State(app): State<Shared>,
    request: Request,
) -> Result<Response, HttpError> {
    signer(&app, &request)?;
    cluster::apply_registry(&app);
    app.cluster.store_wake.notify_one();
    Ok(StatusCode::NO_CONTENT.into_response())
}

/// `POST /peer/join`: admit a node that proves a join code an administrator issued.
pub(super) async fn join(
    State(app): State<Shared>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, HttpError> {
    let request = super::super::auth::model_body(
        &headers,
        &body,
        "JoinRequest",
        &[
            Field::required("code_id", Kind::Text),
            Field::required("record", Kind::Dict),
            Field::required("proof", Kind::Text),
        ],
    )?;
    if !peer::on_peer_listener(&app, &headers) {
        return Err(HttpError::new(StatusCode::NOT_FOUND, "Not Found"));
    }
    let record = request["record"].as_object().cloned().unwrap_or_default();
    let admitted = cluster::accept_join(
        &app,
        request["code_id"].as_str().unwrap_or_default(),
        &record,
        request["proof"].as_str().unwrap_or_default(),
    )
    .map_err(|refused| match refused {
        JoinRefused::Invalid => {
            HttpError::new(StatusCode::FORBIDDEN, "The join code is not valid.")
        }
        JoinRefused::Failed(error) => super::failed(&error),
    })?;
    cluster::apply_registry(&app);
    app.cluster.store_wake.notify_one();
    // The new node asks the others at once; those that have not heard of it refuse it.
    let _ = tokio::time::timeout(Duration::from_secs(2), peer::announce(&app)).await;
    Ok(answer(StatusCode::OK, &admitted))
}

/// Refuse a store request where this node does not keep the shared records itself.
fn keeper() -> Result<(), HttpError> {
    if crate::store::remote().is_some() {
        return Err(HttpError::new(
            StatusCode::CONFLICT,
            "This node does not keep the shared records.",
        ));
    }
    Ok(())
}

fn shared(app: &Shared, key: &str) -> Result<(), HttpError> {
    store::path_for(&app.settings, key)
        .map(drop)
        .ok_or_else(|| HttpError::new(StatusCode::BAD_REQUEST, "Not a shared object."))
}

/// `GET /peer/store/{key}`: a shared object, or the entity tags under a prefix that
/// `X-SealSkin-List` names.
pub(super) async fn store_get(
    State(app): State<Shared>,
    Param(params): Param<std::collections::HashMap<String, String>>,
    request: Request,
) -> Result<Response, HttpError> {
    let key = params.get("key").cloned().unwrap_or_default();
    signer(&app, &request)?;
    keeper()?;
    if let Some(listing) = header_text(request.headers(), "x-sealskin-list") {
        let prefix = if listing == "*" { "" } else { listing };
        return Ok(answer(
            StatusCode::OK,
            &app.files.list(&app.settings, prefix),
        ));
    }
    shared(&app, &key)?;
    let (data, tag) = app
        .files
        .get(&app.settings, &key)
        .ok_or_else(|| HttpError::new(StatusCode::NOT_FOUND, "Not Found"))?;
    let mut response = (
        [(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/octet-stream"),
        )],
        data,
    )
        .into_response();
    if let Ok(tag) = HeaderValue::from_str(&tag) {
        response.headers_mut().insert(header::ETAG, tag);
    }
    Ok(response)
}

/// What these nodes' records say of their standing, which a node itself never changes.
const STANDING: [&str; 4] = ["roles", "approved", "pool", "joined_at"];

/// A node's rewrite of its own record, with its standing as the record held it.
fn own_record(
    app: &Shared,
    key: &str,
    content: &[u8],
    node: &Map<String, Value>,
) -> Result<Vec<u8>, HttpError> {
    let held = app.files.get(&app.settings, key);
    let not_a_record = || HttpError::new(StatusCode::BAD_REQUEST, "Not a node record.");
    let written =
        crate::yaml::parse(&String::from_utf8_lossy(content)).map_err(|_| not_a_record())?;
    let kept = match held {
        Some((data, _)) => {
            crate::yaml::parse(&String::from_utf8_lossy(&data)).map_err(|_| not_a_record())?
        }
        None => Value::Null,
    };
    let (Value::Object(mut written), Value::Object(kept)) = (written, kept) else {
        return Err(HttpError::new(
            StatusCode::FORBIDDEN,
            "This node may not write that object.",
        ));
    };
    let sorted = |value: Option<&Value>| {
        let mut roles: Vec<String> = value
            .and_then(Value::as_array)
            .map(|roles| roles.iter().map(crate::yaml::python_str).collect())
            .unwrap_or_default();
        roles.sort();
        roles
    };
    if sorted(written.get("roles")) != sorted(kept.get("roles")) {
        crate::log_as!(
            "app.routers.peer",
            warn,
            "Node '{}' asked for the roles {} and keeps {}: a node joins again to change its roles.",
            node.get("id").and_then(Value::as_str).unwrap_or_default(),
            crate::config_store::python_repr(written.get("roles").unwrap_or(&Value::Null)),
            crate::config_store::python_repr(kept.get("roles").unwrap_or(&Value::Null))
        );
    }
    for field in STANDING {
        match kept.get(field) {
            Some(value) => {
                written.insert(field.into(), value.clone());
            }
            None => {
                written.shift_remove(field);
            }
        }
    }
    Ok(crate::yaml::dump(&Value::Object(written), false).into_bytes())
}

fn store_failed(failed: Failed) -> HttpError {
    match failed {
        Failed::Conflict => HttpError::new(StatusCode::PRECONDITION_FAILED, "Precondition Failed"),
        Failed::Unavailable(reason) => HttpError::new(StatusCode::SERVICE_UNAVAILABLE, &reason),
        Failed::Io(error) => super::failed(&error),
    }
}

/// After shared records changed, by another node or an administrator, read each again where this
/// server keeps it read, as the Python server's watcher callbacks do, logging a record that could
/// not be read as they log a callback that raised; what was read before is kept.
pub(crate) async fn reload(app: &Shared, keys: &std::collections::HashSet<String>) {
    for (target, error) in read_again(app, keys).await {
        crate::log_as!(
            "app.persistence",
            error,
            "Reload callback for '{target}' failed: {error}"
        );
    }
}

/// Read again each record of `keys`, the objects' keys, once whatever number of its objects
/// changed: the records that could not be read, by path, with why.
pub(crate) async fn read_again(
    app: &Shared,
    keys: &std::collections::HashSet<String>,
) -> Vec<(String, String)> {
    let mut failed = Vec::new();
    let hit = |target: &str| {
        keys.iter().any(|key| {
            key == target || key.starts_with(&format!("{}/", target.trim_end_matches('/')))
        })
    };
    let settings = &app.settings;
    let homes = keys.iter().filter_map(|key| {
        key.strip_prefix("cluster/homes/")
            .and_then(|name| name.strip_suffix(".yml"))
    });
    for username in homes {
        crate::homes::settle(
            std::path::Path::new(&settings.storage_path),
            std::path::Path::new(&settings.cluster_path),
            username,
            &app.node_id,
        );
    }
    if hit("installed_apps.yml") {
        log::info!("installed_apps.yml changed on disk; reloading.");
        app.catalog.write().await.load_installed();
    }
    if hit("app_stores.yml") {
        log::info!("app_stores.yml changed on disk; reloading.");
        app.catalog
            .write()
            .await
            .reload_stores(&settings.app_resource_path);
    }
    if hit("app_templates/") {
        log::info!("App templates changed on disk; reloading.");
        *app.templates
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) =
            crate::config_store::Templates::load(
                std::path::Path::new(&settings.app_templates_path),
                std::path::Path::new(&settings.default_app_templates_path),
            );
    }
    if hit("proot_catalogs.yml") {
        log::info!("PRoot Apps catalogs changed; reloading.");
        match app.proot.reload(settings) {
            Ok(()) => crate::prootapps::sync::reconcile(app),
            Err(error) => failed.push((settings.proot_catalogs_path.clone(), error.to_string())),
        }
    }
    if hit("browser_policies.yml") {
        log::info!("Browser policies changed; reloading.");
        if let Err(error) = app.browser_policies.reload() {
            failed.push((settings.browser_policies_path.clone(), error.to_string()));
        }
    }
    if hit("collaboration_profiles.yml") {
        log::info!("Collaboration profiles changed; reloading.");
        if let Err(error) = app.collaboration_profiles.reload() {
            failed.push((
                settings.collaboration_profiles_path.clone(),
                error.to_string(),
            ));
        }
    }
    if hit("vpn_profiles.yml") {
        log::info!("VPN profiles changed; reloading.");
        if let Err(error) = app.vpn.reload() {
            failed.push((settings.vpn_profiles_path.clone(), error.to_string()));
        }
    }
    if hit("bakery/") {
        log::info!("The Bakery's recipes changed; reloading.");
        let reloaded = app.bakery.reload(&*app.catalog.read().await);
        match reloaded {
            Ok(()) => crate::bakery::builds::reconcile(app).await,
            Err(error) => failed.push((settings.bakery_path.clone(), error.to_string())),
        }
    }
    if hit("keys/users") || hit("keys/admins") || hit("groups/") {
        log::info!("Users or groups changed on disk; reloading.");
        let reloaded = app
            .users
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .reload();
        if let Err(error) = reloaded {
            failed.push((settings.keys_base_path.clone(), error.to_string()));
        }
    }
    if hit("cluster/") {
        log::info!("Cluster records changed; reloading.");
        crate::filecrypt::reset();
        cluster::apply_registry(app);
        app.usage
            .load(std::path::Path::new(&settings.cluster_path), &app.node_id);
        let reloaded = app
            .keys
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .load();
        if let Err(error) = reloaded {
            failed.push((settings.cluster_path.clone(), error.to_string()));
        }
    }
    if hit("branding/") {
        log::info!("The brand changed; reloading.");
        *app.brand
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) =
            crate::branding::Brand::load(std::path::Path::new(&settings.branding_path));
    }
    if hit("dashboards/") {
        log::info!("The dashboards changed; reloading.");
        app.dashboards.load();
    }
    failed
}

/// After another node wrote a shared object here, read its record again.
async fn written(app: &Shared, key: &str) {
    reload(app, &std::iter::once(key.to_owned()).collect()).await;
}

/// `PUT /peer/store/{key}`: write a shared object, on the condition the request names.
pub(super) async fn store_put(
    State(app): State<Shared>,
    Param(params): Param<std::collections::HashMap<String, String>>,
    request: Request,
) -> Result<Response, HttpError> {
    let key = params.get("key").cloned().unwrap_or_default();
    let node = signer(&app, &request)?;
    keeper()?;
    shared(&app, &key)?;
    if !cluster::may_write(&node, &key) {
        return Err(HttpError::new(
            StatusCode::FORBIDDEN,
            "This node may not write that object.",
        ));
    }
    let if_match = header_text(request.headers(), "if-match").map(str::to_owned);
    let if_absent = header_text(request.headers(), "if-none-match") == Some("*");
    let content = to_bytes(request.into_body(), usize::MAX)
        .await
        .map_err(|_| {
            HttpError::new(
                StatusCode::BAD_REQUEST,
                "The request body could not be read.",
            )
        })?;
    let node_id = node.get("id").and_then(Value::as_str).unwrap_or_default();
    let content = if key == format!("cluster/nodes/{node_id}.yml") && !holds(&node, "frontend") {
        own_record(&app, &key, &content, &node)?
    } else {
        content.to_vec()
    };
    let tag = app
        .files
        .put(
            &app.settings,
            &key,
            &content,
            if_match.as_deref(),
            if_absent,
        )
        .map_err(store_failed)?;
    written(&app, &key).await;
    let mut response = StatusCode::OK.into_response();
    if let Ok(tag) = HeaderValue::from_str(&tag) {
        response.headers_mut().insert(header::ETAG, tag);
    }
    Ok(response)
}

/// `DELETE /peer/store/{key}`: delete a shared object.
pub(super) async fn store_delete(
    State(app): State<Shared>,
    Param(params): Param<std::collections::HashMap<String, String>>,
    request: Request,
) -> Result<Response, HttpError> {
    let key = params.get("key").cloned().unwrap_or_default();
    let node = signer(&app, &request)?;
    keeper()?;
    shared(&app, &key)?;
    if !cluster::may_write(&node, &key) {
        return Err(HttpError::new(
            StatusCode::FORBIDDEN,
            "This node may not write that object.",
        ));
    }
    app.files
        .delete(
            &app.settings,
            &key,
            header_text(request.headers(), "if-match"),
        )
        .map_err(store_failed)?;
    written(&app, &key).await;
    Ok(StatusCode::NO_CONTENT.into_response())
}

/// How long this node's copy of the records may take to name the sender of a home directory made
/// a moment ago.
const RECORDED: Duration = Duration::from_secs(5);

/// Whether the records place a home directory on `node`, looked at again `within` that long.
pub(super) async fn recorded_on(
    app: &Shared,
    node: Option<&str>,
    (username, home): (&str, &str),
    within: Duration,
) -> bool {
    let began = std::time::Instant::now();
    while app.cluster.node_of_home(username, home).as_deref() != node {
        if began.elapsed() >= within {
            return false;
        }
        app.cluster.store_wake.notify_one();
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    true
}

/// Refuse a home directory move from any node but the one the records name as holding it, once
/// a copy of them was read again.
async fn home_sender(
    app: &Shared,
    node: &Map<String, Value>,
    username: &str,
    home: &str,
) -> Result<(), HttpError> {
    let sender = node.get("id").and_then(Value::as_str);
    let within = crate::store::remote().map_or(Duration::ZERO, |_| RECORDED);
    if !recorded_on(app, sender, (username, home), within).await {
        return Err(HttpError::new(
            StatusCode::FORBIDDEN,
            "The cluster's records do not name the sending node as the one that holds that home directory.",
        ));
    }
    Ok(())
}

/// `PUT /peer/upload/{username}/{upload_id}/{name}`: one file of an upload a frontend received
/// for a request it forwards here.
pub(super) async fn take_upload_chunk(
    State(app): State<Shared>,
    Param((username, upload_id, name)): Param<(String, String, String)>,
    request: Request,
) -> Result<Response, HttpError> {
    let node = signer(&app, &request)?;
    plain_names(&[&username])?;
    if !holds(&node, "frontend") {
        return Err(HttpError::new(
            StatusCode::FORBIDDEN,
            "This node may not hand uploads over.",
        ));
    }
    let chunk = name
        .strip_prefix("chunk_")
        .is_some_and(|index| !index.is_empty() && index.bytes().all(|byte| byte.is_ascii_digit()));
    if !chunk && name != "metadata.json" {
        return Err(HttpError::new(
            StatusCode::BAD_REQUEST,
            "Not a file of an upload.",
        ));
    }
    let directory = super::super::sessions::upload_path(&app, &username, &upload_id)?;
    let content = to_bytes(request.into_body(), usize::MAX)
        .await
        .map_err(|_| {
            HttpError::new(
                StatusCode::BAD_REQUEST,
                "The request body could not be read.",
            )
        })?;
    fsutil::joined(tokio::task::spawn_blocking(move || {
        let mut builder = std::fs::DirBuilder::new();
        std::os::unix::fs::DirBuilderExt::mode(builder.recursive(true), 0o700);
        builder.create(&directory)?;
        std::fs::write(directory.join(&name), &content)
    }))
    .await
    .map_err(|error| super::failed(&error))?;
    Ok(StatusCode::NO_CONTENT.into_response())
}

/// `PUT /peer/homes/{username}/{home_name}`: unpack a home directory the node that holds it
/// moves here.
pub(super) async fn take_home(
    State(app): State<Shared>,
    Param((username, home)): Param<(String, String)>,
    request: Request,
) -> Result<Response, HttpError> {
    let node = streaming_signer(&app, &request)?;
    plain_names(&[&username, &home])?;
    home_sender(&app, &node, &username, &home).await?;
    let chunks = request
        .into_body()
        .into_data_stream()
        .map(|chunk| chunk.map_err(std::io::Error::other));
    super::moves::receive(&app, &username, &home, chunks).await?;
    Ok(answer(StatusCode::OK, &json!({ "status": "success" })))
}

/// `DELETE /peer/users/{username}`: what this node holds of a user a frontend deleted.
pub(super) async fn drop_user(
    State(app): State<Shared>,
    Param(username): Param<String>,
    request: Request,
) -> Result<Response, HttpError> {
    let node = signer(&app, &request)?;
    plain_names(&[&username])?;
    if !holds(&node, "frontend") {
        return Err(HttpError::new(
            StatusCode::FORBIDDEN,
            "This node may not delete users.",
        ));
    }
    let storage = std::path::Path::new(&app.settings.storage_path);
    users::delete_storage(storage, &username).map_err(|error| super::failed(&error))?;
    app.storage_usage.changed(&storage.join(&username));
    Ok(StatusCode::NO_CONTENT.into_response())
}

/// `DELETE /peer/homes/{username}/{home_name}`: a home directory received in a move that failed
/// afterwards, at the word of the node that sent it.
pub(super) async fn drop_home(
    State(app): State<Shared>,
    Param((username, home)): Param<(String, String)>,
    request: Request,
) -> Result<Response, HttpError> {
    let node = signer(&app, &request)?;
    plain_names(&[&username, &home])?;
    home_sender(&app, &node, &username, &home).await?;
    if app.cluster.node_of_home(&username, &home).as_deref() == Some(app.cluster.node_id.as_str()) {
        return Err(HttpError::new(
            StatusCode::CONFLICT,
            "That home directory lives here.",
        ));
    }
    super::moves::discard(&app, &username, &home);
    Ok(StatusCode::NO_CONTENT.into_response())
}

/// Move the chunks of an upload this node received to the node that will use them; nothing where
/// there is no such upload here.
///
/// # Errors
///
/// 400 for an upload id that is none, 503 where the node does not take them.
pub(in crate::api) async fn push_upload(
    app: &Shared,
    node_id: &str,
    username: &str,
    upload_id: &str,
) -> Result<(), HttpError> {
    let directory = super::super::sessions::upload_path(app, username, upload_id)?;
    let listed = directory.clone();
    let Ok(mut names) = fsutil::joined(tokio::task::spawn_blocking(move || {
        Ok(std::fs::read_dir(listed)?
            .filter_map(Result::ok)
            .filter_map(|entry| entry.file_name().into_string().ok())
            .collect::<Vec<String>>())
    }))
    .await
    else {
        return Ok(());
    };
    names.sort();
    for name in names {
        let file = directory.join(&name);
        let content = fsutil::joined(tokio::task::spawn_blocking(move || std::fs::read(file)))
            .await
            .map_err(|error| super::failed(&error))?;
        let call = peer::Call {
            content: Some(content),
            ..peer::Call::default()
        };
        let path = format!("/peer/upload/{username}/{upload_id}/{name}");
        let answer = peer::call(app, node_id, "PUT", &path, call, Duration::from_secs(300))
            .await
            .map_err(|error| {
                HttpError::new(
                    StatusCode::SERVICE_UNAVAILABLE,
                    &format!("The node the upload is for did not take it: {error}"),
                )
            })?;
        if answer.status.as_u16() >= 300 {
            let text: String = String::from_utf8_lossy(&answer.body)
                .chars()
                .take(200)
                .collect();
            return Err(HttpError::new(
                StatusCode::SERVICE_UNAVAILABLE,
                &format!(
                    "The node the upload is for refused it: {} {text}",
                    answer.status.as_u16()
                ),
            ));
        }
    }
    let _ = fsutil::joined(tokio::task::spawn_blocking(move || {
        std::fs::remove_dir_all(directory)
    }))
    .await;
    Ok(())
}

/// Send a user's request to the node it concerns, with the upload its body names, and answer with
/// that node's answer.
///
/// # Errors
///
/// As [`push_upload`] and [`forward`].
pub(in crate::api) async fn send(
    app: &Shared,
    request: (&Method, &str, Option<&str>),
    document: &Value,
    node_id: &str,
    user: &SignedIn,
) -> Result<Response, HttpError> {
    let (method, target, content_type) = request;
    if let Some(upload) = document
        .get("upload_id")
        .filter(|upload| users::truthy(Some(upload)))
    {
        let upload = crate::yaml::python_str(upload);
        push_upload(app, node_id, &user.username, &upload).await?;
    }
    let sent = if document.is_object() {
        crate::audit::python_dumps(document, false).into_bytes()
    } else {
        Vec::new()
    };
    forward(app, method, target, content_type, sent, node_id, user).await
}

/// Send a user's request to the node it concerns and answer with that node's answer.
///
/// # Errors
///
/// 503 where the node does not answer.
pub(in crate::api) async fn forward(
    app: &Shared,
    method: &Method,
    target: &str,
    content_type: Option<&str>,
    body: Vec<u8>,
    node_id: &str,
    user: &SignedIn,
) -> Result<Response, HttpError> {
    let headers = match content_type {
        Some(kind) if !body.is_empty() => vec![("content-type".to_owned(), kind.to_owned())],
        _ => Vec::new(),
    };
    let call = peer::Call {
        content: Some(body),
        act: Some(peer::acting(
            &user.username,
            &user.provider_groups,
            user.is_admin,
            &user.via,
        )),
        headers,
        ..peer::Call::default()
    };
    let answered = peer::call(
        app,
        node_id,
        method.as_str(),
        target,
        call,
        Duration::from_secs(900),
    )
    .await
    .map_err(|_| {
        let name = app
            .cluster
            .node(node_id)
            .and_then(|node| node.get("name").and_then(Value::as_str).map(str::to_owned))
            .unwrap_or_else(|| node_id.to_owned());
        HttpError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            &format!("Node '{name}' did not answer."),
        )
    })?;
    let mut response = Response::new(Body::from(answered.body));
    *response.status_mut() = answered.status;
    for name in [header::CONTENT_TYPE, header::CONTENT_DISPOSITION] {
        if let Some(value) = answered.headers.get(&name) {
            response.headers_mut().insert(name, value.clone());
        }
    }
    Ok(response)
}

/// The JSON answers of every other answering node to the caller's request, all asked at once; a
/// node that fails to answer is left out.
pub(in crate::api) async fn gather(
    app: &Shared,
    method: &Method,
    target: &str,
    user: &SignedIn,
) -> Vec<Value> {
    gather_within(app, method, target, user, None).await
}

/// [`gather`], leaving out a node that takes longer than `limit`.
pub(in crate::api) async fn gather_within(
    app: &Shared,
    method: &Method,
    target: &str,
    user: &SignedIn,
    limit: Option<Duration>,
) -> Vec<Value> {
    if user.forwarded || user.via == "key" || !app.cluster.is_clustered() {
        return Vec::new();
    }
    let ask = |node_id: String| async move {
        let asked = async {
            let answer = forward(app, method, target, None, Vec::new(), &node_id, user)
                .await
                .ok()
                .filter(|answer| answer.status() == StatusCode::OK)?;
            let body = to_bytes(answer.into_body(), usize::MAX).await.ok()?;
            serde_json::from_slice::<Value>(&body).ok()
        };
        match limit {
            Some(limit) => tokio::time::timeout(limit, asked).await.ok().flatten(),
            None => asked.await,
        }
    };
    let others = cluster::members(app, None, true)
        .into_iter()
        .filter(|id| *id != app.cluster.node_id);
    futures_util::future::join_all(others.map(ask))
        .await
        .into_iter()
        .flatten()
        .collect()
}
