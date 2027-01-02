// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The cluster's administration, a user's view of it, the peer listener's routes, and the
//! collaboration rooms, as the Python server's `routers/cluster_admin.py`, `routers/peer.py`, and
//! `collaboration.py` answer them; and where they are registered.
//!
//! A sign-in test asks the configured provider, or checks the reverse proxy whose header signs
//! users in ([`super::proxy_auth::check`]).

use std::time::Duration;

use axum::Router;
use axum::extract::{FromRequest as _, FromRequestParts, Path as Param, Request, State};
use axum::http::request::Parts;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{any, delete, get, post, put};
use serde_json::{Map, Value, json};

use super::{Admin, Document, HttpError, Shared, SignedIn, answer, header_text};
use crate::cluster::{self, DEFAULT_POOL, peer};
use crate::form::{self, Fault, Field, Kind};
use crate::settings::{CLUSTER_SETTINGS, SECRET_SETTINGS};
use crate::{audit, persistence, quota, users};

mod moves;
mod peers;
mod rooms;

pub(super) use moves::{Asked as Sent, InUse, find_session, home_elsewhere, send_on, stays_here};
pub(super) use peers::{gather, gather_within, read_again, reload, send};
pub(super) use rooms::{has_stream, lapse_absent, notify_session_ended, streams};
#[cfg(test)]
pub(super) use rooms::{restart_app, stop_container_in_session};
#[cfg(test)]
mod tests;

/// The paths of these routes, with the methods of the first registered on each.
pub(super) const ROUTES: &[(&str, &str)] = &[
    ("/api/admin/cluster", "GET"),
    ("/api/admin/cluster/join_codes", "POST"),
    ("/api/admin/cluster/nodes/{}", "PUT"),
    ("/api/admin/cluster/pools/{}", "PUT"),
    ("/api/admin/cluster/settings", "PUT"),
    ("/api/admin/cluster/usage", "GET"),
    ("/api/admin/cluster/audit", "GET"),
    ("/api/admin/cluster/signin/test", "POST"),
    ("/api/admin/cluster/users/{}/homes", "GET"),
    ("/api/admin/cluster/users/{}/homedirs/{}/move", "POST"),
    ("/api/cluster", "GET"),
    ("/api/cluster/homedirs/{}/move", "POST"),
    ("/peer/status", "GET"),
    ("/peer/notify", "POST"),
    ("/peer/join", "POST"),
    ("/peer/store/{*}", "GET"),
    ("/peer/upload/{}/{}/{}", "PUT"),
    ("/peer/homes/{}/{}", "PUT"),
    ("/peer/users/{}", "DELETE"),
    ("/room/{uuid}", "GET"),
];

/// The administrators' routes, under `announce_changes`.
pub(super) fn admin_routes() -> Router<Shared> {
    Router::new()
        .route("/api/admin/cluster", get(overview))
        .route("/api/admin/cluster/join_codes", post(issue_join_code))
        .route(
            "/api/admin/cluster/nodes/{node_id}",
            put(update_node).delete(remove_node),
        )
        .route(
            "/api/admin/cluster/pools/{name}",
            put(write_pool).delete(delete_pool),
        )
        .route("/api/admin/cluster/settings", put(write_settings))
        .route("/api/admin/cluster/usage", get(usage))
        .route("/api/admin/cluster/audit", get(audit_log))
        .route("/api/admin/cluster/signin/test", post(test_sign_in))
        .route("/api/admin/cluster/users/{username}/homes", get(user_homes))
        .route(
            "/api/admin/cluster/users/{username}/homedirs/{home_name}/move",
            post(moves::move_user_home),
        )
}

/// The routes a signed-in user calls, sealed.
pub(super) fn user_routes() -> Router<Shared> {
    Router::new().route("/api/cluster", get(my_cluster)).route(
        "/api/cluster/homedirs/{home_name}/move",
        post(moves::move_my_home),
    )
}

/// The peer listener's routes and the rooms, which take no sealed session.
pub(super) fn open_routes() -> Router<Shared> {
    Router::new()
        .route("/peer/status", get(peers::status))
        .route("/peer/notify", post(peers::notify))
        .route("/peer/join", post(peers::join))
        .route(
            "/peer/store/",
            get(peers::store_get)
                .put(peers::store_put)
                .delete(peers::store_delete),
        )
        .route(
            "/peer/store/{*key}",
            get(peers::store_get)
                .put(peers::store_put)
                .delete(peers::store_delete),
        )
        .route(
            "/peer/upload/{username}/{upload_id}/{name}",
            put(peers::take_upload_chunk),
        )
        .route(
            "/peer/homes/{username}/{home_name}",
            put(peers::take_home).delete(peers::drop_home),
        )
        .route("/peer/users/{username}", delete(peers::drop_user))
        .route("/room/{session_id}", any(rooms::room_page))
        .route("/ws/room/{session_id}", any(rooms::room_socket))
}

/// Where a request came from: the connection's address off the proxy.
pub(super) struct Origin(Option<std::net::IpAddr>);

impl FromRequestParts<Shared> for Origin {
    type Rejection = std::convert::Infallible;

    async fn from_request_parts(parts: &mut Parts, _: &Shared) -> Result<Self, Self::Rejection> {
        let address = parts
            .extensions
            .get::<axum::extract::ConnectInfo<std::net::SocketAddr>>()
            .map(|info| match info.0.ip() {
                std::net::IpAddr::V6(v6) => v6
                    .to_ipv4_mapped()
                    .map_or(std::net::IpAddr::V6(v6), std::net::IpAddr::V4),
                v4 => v4,
            });
        Ok(Self(address))
    }
}

/// A body taken as a model, or 422 with pydantic's account, as `_parse` refuses it.
fn parse(
    model: &str,
    fields: &[Field],
    body: &Map<String, Value>,
) -> Result<Map<String, Value>, HttpError> {
    form::validate(model, fields, body).map_err(|why| {
        HttpError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            &format!("Invalid request body: {why}"),
        )
    })
}

/// A plain name of a pool or node, as the routes' `_NAME` takes one.
const NAME: &str = "^[a-zA-Z0-9_-]+$";

fn failed(error: &std::io::Error) -> HttpError {
    super::accounts::internal(&error.to_string())
}

/// Read the registry again after a change of this node's.
fn changed(app: &Shared) {
    cluster::apply_registry(app);
}

/// `GET /api/admin/cluster`: the nodes, pools, store, and shared settings of the cluster.
async fn overview(
    State(app): State<Shared>,
    Admin(_): Admin,
    Origin(origin): Origin,
    headers: HeaderMap,
) -> Result<Response, HttpError> {
    peer::refresh_peers(&app, Duration::from_secs(3), false).await;
    let written = cluster::written_settings(std::path::Path::new(&app.settings.cluster_path))
        .map_err(|error| failed(&error))?;
    let mut names: Vec<String> = app.cluster.registry().pools.keys().cloned().collect();
    names.retain(|name| name != DEFAULT_POOL);
    names.sort();
    names.insert(0, DEFAULT_POOL.to_owned());
    let pools: Map<String, Value> = names
        .into_iter()
        .map(|name| {
            let record = app.cluster.pool_record(&name);
            (name, Value::Object(record))
        })
        .collect();
    let mut records: Vec<(String, Map<String, Value>)> = app
        .cluster
        .registry()
        .nodes
        .iter()
        .filter_map(|(id, node)| node.as_object().map(|node| (id.clone(), node.clone())))
        .collect();
    records
        .sort_by_key(|(_, node)| crate::yaml::python_str(node.get("name").unwrap_or(&Value::Null)));
    let nodes: Vec<Value> = records
        .iter()
        .map(|(id, node)| cluster::node_view(&app, id, node))
        .collect();
    let settings: Map<String, Value> = CLUSTER_SETTINGS
        .iter()
        .map(|name| {
            let value = if SECRET_SETTINGS.contains(name) {
                json!("")
            } else {
                app.settings.value(name).unwrap_or(Value::Null)
            };
            ((*name).to_owned(), value)
        })
        .collect();
    let mut written_names: Vec<&String> = written.keys().collect();
    written_names.sort();
    let secret_set: Map<String, Value> = SECRET_SETTINGS
        .iter()
        .map(|name| {
            let set = app
                .settings
                .value(name)
                .is_some_and(|value| users::truthy(Some(&value)));
            ((*name).to_owned(), json!(set))
        })
        .collect();
    let base = crate::server::public_url(&app.settings);
    let mut proxy_check = super::proxy_auth::check(&app, false, "").await;
    proxy_check["unchecked"] = json!(app.settings.proxy_auth_unchecked);
    let remote = header_text(&headers, "x-sealskin-remote").unwrap_or_default();
    let client = if app.via_proxy(header_text(&headers, "x-sealskin-secret")) {
        super::credentials::client_address(&app, &headers)
    } else {
        origin
            .map(|address| address.to_string())
            .unwrap_or_default()
    };
    let trusted_proxies = app.settings.trusted_proxies.clone();
    Ok(answer(
        StatusCode::OK,
        &json!({
            "node_id": app.cluster.node_id,
            "nodes": nodes,
            "pools": pools,
            "store": crate::store::describe(),
            "settings": settings,
            "written_settings": written_names,
            "secret_set": secret_set,
            "public_url": base,
            "kubernetes": !crate::docker::is_docker_provider(&app.settings.default_provider),
            "session_domain": app.settings.session_domain,
            "session_host": app.settings.session_host().unwrap_or_default(),
            "session_isolation": app.settings.session_isolation,
            "signin": {
                "enabled": crate::sso::enabled(&app.settings),
                "trusted_proxies": trusted_proxies,
                "http_port": if trusted_proxies.trim().is_empty() { 0 } else { app.settings.http_port },
                "arrival": {
                    "remote": remote,
                    "trusted": super::auth::trusted_proxy(&app, remote),
                    "client": client,
                    "host": header_text(&headers, "host").unwrap_or_default(),
                },
                "proxy_check": proxy_check,
                "urls": {
                    "oidc_redirect": format!("{base}/api/auth/oidc/callback"),
                    "oidc_backchannel_logout": format!("{base}/api/auth/oidc/backchannel-logout"),
                    "oidc_frontchannel_logout": format!("{base}/api/auth/oidc/frontchannel-logout"),
                    "saml_entity_id": format!("{base}/api/auth/saml/metadata"),
                    "saml_acs": format!("{base}/api/auth/saml/acs"),
                    "saml_slo": format!("{base}/api/auth/saml/slo"),
                },
            },
        }),
    ))
}

/// `POST /api/admin/cluster/join_codes`: a code one node can join with in the next hour.
async fn issue_join_code(
    State(app): State<Shared>,
    Admin(_): Admin,
    Document(body): Document,
) -> Result<Response, HttpError> {
    let request = parse(
        "JoinCodeRequest",
        &[Field::with_default("pool", Kind::Text, json!(DEFAULT_POOL)).matching(NAME)],
        &body,
    )?;
    if let Some(store) = crate::store::remote() {
        let detail = if matches!(store.remote, crate::store::Remote::S3(_)) {
            "With a bucket, a node joins by starting with the same SEALSKIN_STORE_URL and keys; it is a member as soon as it does."
        } else {
            "Issue join codes on the node that keeps the shared records."
        };
        return Err(HttpError::new(StatusCode::BAD_REQUEST, detail));
    }
    let code = cluster::create_join_code(&app, request["pool"].as_str().unwrap_or_default())
        .map_err(|error| failed(&error))?;
    Ok(answer(StatusCode::OK, &code))
}

/// `PUT /api/admin/cluster/nodes/{node_id}`: approve or suspend a node, or move it to a pool.
async fn update_node(
    State(app): State<Shared>,
    Admin(_): Admin,
    Param(node_id): Param<String>,
    Document(body): Document,
) -> Result<Response, HttpError> {
    let request = parse(
        "NodeUpdate",
        &[
            Field::optional("approved", Kind::Bool),
            Field::optional("pool", Kind::Text).matching(NAME),
        ],
        &body,
    )?;
    let mut record = app
        .cluster
        .node(&node_id)
        .ok_or_else(|| HttpError::new(StatusCode::NOT_FOUND, "No such node."))?;
    if let Some(approved) = request.get("approved").and_then(Value::as_bool) {
        if node_id == app.cluster.node_id && !approved {
            return Err(HttpError::new(
                StatusCode::BAD_REQUEST,
                "Suspend this node from another node.",
            ));
        }
        record.insert("approved".into(), json!(approved));
    }
    if let Some(pool) = request
        .get("pool")
        .and_then(Value::as_str)
        .filter(|pool| !pool.is_empty())
    {
        record.insert("pool".into(), json!(pool));
    }
    app.cluster
        .node_file(&node_id)
        .and_then(|path| persistence::write_yaml(&path, &Value::Object(record)))
        .map_err(|error| failed(&error))?;
    changed(&app);
    let record = app.cluster.node(&node_id).unwrap_or_default();
    Ok(answer(
        StatusCode::OK,
        &cluster::node_view(&app, &node_id, &record),
    ))
}

/// `DELETE /api/admin/cluster/nodes/{node_id}`: a node's record; a node still running registers
/// again.
async fn remove_node(
    State(app): State<Shared>,
    Admin(_): Admin,
    Param(node_id): Param<String>,
) -> Result<Response, HttpError> {
    if node_id == app.cluster.node_id {
        return Err(HttpError::new(
            StatusCode::BAD_REQUEST,
            "Remove this node from another node.",
        ));
    }
    if app.cluster.node(&node_id).is_none() {
        return Err(HttpError::new(StatusCode::NOT_FOUND, "No such node."));
    }
    app.cluster
        .node_file(&node_id)
        .and_then(|path| persistence::remove(&path))
        .map_err(|error| failed(&error))?;
    changed(&app);
    Ok(StatusCode::NO_CONTENT.into_response())
}

fn not_below_zero(value: Value) -> Result<Value, Fault> {
    if value.as_f64().is_some_and(|number| number < 0.0) {
        return Err(Fault::new(
            "greater_than_equal",
            "Input should be greater than or equal to 0",
            Some(json!({ "ge": 0.0 })),
        ));
    }
    Ok(value)
}

fn pool_fields() -> Vec<Field> {
    vec![
        Field::with_default("description", Kind::Text, json!("")),
        Field::with_default("domain", Kind::Text, json!("")),
        Field::with_default("restricted", Kind::Bool, json!(false)),
        Field::with_default("users", Kind::Texts, json!([])),
        Field::with_default("groups", Kind::Texts, json!([])),
        Field::with_default("cost", Kind::Float, json!(1.0)).checked(not_below_zero),
        Field::optional("gpu_cost", Kind::Float).checked(not_below_zero),
        Field::with_default("stop_when_spent", Kind::Bool, json!(false)),
    ]
}

fn plain_name(name: &str, what: &str) -> Result<(), HttpError> {
    // The record is `<name>.yml`: a name past 251 bytes is no file name the system takes.
    if users::is_plain_name(name) && name.len() <= 251 {
        Ok(())
    } else {
        Err(HttpError::new(
            StatusCode::BAD_REQUEST,
            &format!("Invalid {what} name."),
        ))
    }
}

/// `PUT /api/admin/cluster/pools/{name}`: make or replace a pool.
async fn write_pool(
    State(app): State<Shared>,
    Admin(_): Admin,
    Param(name): Param<String>,
    Document(body): Document,
) -> Result<Response, HttpError> {
    plain_name(&name, "pool")?;
    let mut record = parse("PoolRecord", &pool_fields(), &body)?;
    record.retain(|_, value| !value.is_null());
    app.cluster
        .pool_file(&name)
        .and_then(|path| persistence::write_yaml(&path, &Value::Object(record)))
        .map_err(|error| failed(&error))?;
    changed(&app);
    Ok(answer(StatusCode::OK, &app.cluster.pool_record(&name)))
}

/// `DELETE /api/admin/cluster/pools/{name}`: a pool no node is in.
async fn delete_pool(
    State(app): State<Shared>,
    Admin(_): Admin,
    Param(name): Param<String>,
) -> Result<Response, HttpError> {
    if !users::is_plain_name(&name) {
        return Err(HttpError::new(
            StatusCode::BAD_REQUEST,
            "Invalid pool name.",
        ));
    }
    let ids: Vec<String> = app.cluster.registry().nodes.keys().cloned().collect();
    if ids.iter().any(|id| app.cluster.pool_of(id) == name) {
        return Err(HttpError::new(
            StatusCode::CONFLICT,
            "Move the pool's nodes to another pool first.",
        ));
    }
    // A name no file can have keeps no record to remove.
    if plain_name(&name, "pool").is_ok() {
        app.cluster
            .pool_file(&name)
            .and_then(|path| persistence::remove(&path))
            .map_err(|error| failed(&error))?;
    }
    changed(&app);
    Ok(StatusCode::NO_CONTENT.into_response())
}

/// `PUT /api/admin/cluster/settings`: the cluster's shared settings; an empty value hands a
/// setting back to each node's environment.
async fn write_settings(
    State(app): State<Shared>,
    Admin(_): Admin,
    Document(body): Document,
) -> Result<Response, HttpError> {
    let path = app.cluster.settings_file();
    let mut current = cluster::written_settings(std::path::Path::new(&app.settings.cluster_path))
        .map_err(|error| failed(&error))?;
    for (name, value) in &body {
        if !CLUSTER_SETTINGS.contains(&name.as_str()) {
            return Err(HttpError::new(
                StatusCode::BAD_REQUEST,
                &format!("'{name}' is not a cluster setting."),
            ));
        }
        if value.is_null() || value.as_str() == Some("") {
            current.remove(name);
            continue;
        }
        if name == "kubernetes_session_overlay" || name == "kubernetes_gpu_options" {
            let text = crate::yaml::python_str(value);
            let checked = if name == "kubernetes_session_overlay" {
                crate::pod_overlays::parse_overlay(&text, "overlay").map(drop)
            } else {
                crate::pod_overlays::parse_gpu_options(&text).map(drop)
            };
            checked.map_err(|why| {
                HttpError::new(StatusCode::BAD_REQUEST, &format!("{name}: {why}"))
            })?;
        }
        if SECRET_SETTINGS.contains(&name.as_str()) {
            let text = crate::yaml::python_str(value);
            let store_key = &app.settings.store_key;
            let sealed = if crate::filecrypt::enabled(store_key) {
                Value::Object(crate::filecrypt::wrap(store_key, text.as_bytes()))
            } else {
                json!(text)
            };
            current.insert(name.clone(), sealed);
        } else {
            current.insert(name.clone(), value.clone());
        }
    }
    persistence::write_yaml(&path, &Value::Object(current.clone()))
        .map_err(|error| failed(&error))?;
    changed(&app);
    let mut names: Vec<&String> = current.keys().collect();
    names.sort();
    Ok(answer(
        StatusCode::OK,
        &json!({ "written_settings": names }),
    ))
}

#[derive(serde::Deserialize)]
struct Period {
    period: Option<String>,
}

/// `GET /api/admin/cluster/usage`: the weighted hours every user spent in the running period.
async fn usage(
    State(app): State<Shared>,
    Admin(_): Admin,
    super::LastQuery(query): super::LastQuery<Period>,
) -> Result<Response, HttpError> {
    let period = query.period.unwrap_or_else(|| "month".into());
    if !matches!(period.as_str(), "day" | "week" | "month") {
        return Err(HttpError::new(
            StatusCode::BAD_REQUEST,
            "The period is day, week, or month.",
        ));
    }
    let hours = app.usage.hours_by_user(&app.node_id, &period);
    Ok(answer(
        StatusCode::OK,
        &json!({ "period": period, "hours": hours }),
    ))
}

/// `GET /api/admin/cluster/audit`: audit events from every answering node, newest first, a page
/// at a time.
async fn audit_log(
    State(app): State<Shared>,
    Admin(user): Admin,
    method: axum::http::Method,
    uri: axum::http::Uri,
    axum::Extension(raw): axum::Extension<super::RawTarget>,
) -> Result<Response, HttpError> {
    let query: Vec<(String, String)> = uri
        .query()
        .map(|query| {
            url::form_urlencoded::parse(query.as_bytes())
                .into_owned()
                .collect()
        })
        .unwrap_or_default();
    let last = |name: &str| {
        query
            .iter()
            .rev()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.clone())
    };
    let number = |name: &str, default: i64| -> Result<i64, HttpError> {
        super::apps::query_number(last(name).as_deref(), name, default)
    };
    let (offset, limit) = super::apps::both(number("offset", 0), number("limit", 50))?;
    let (day, since, words) = (
        last("day").unwrap_or_default(),
        last("since").unwrap_or_default(),
        last("q").unwrap_or_default(),
    );
    let state = &app.settings.node_state_path;
    let name = app.node_name.clone();
    let mut events: Vec<Value> = audit::read(state, &day, &words, &since)
        .into_iter()
        .map(|mut event| {
            event["node"] = json!(name);
            event
        })
        .collect();
    if user.forwarded {
        return Ok(answer(
            StatusCode::OK,
            &json!({ "events": events, "days": audit::days(state) }),
        ));
    }
    let mut known: std::collections::BTreeSet<String> = audit::days(state).into_iter().collect();
    for other in peers::gather(&app, &method, &raw.0, &user).await {
        events.extend(
            other
                .get("events")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default(),
        );
        known.extend(
            other
                .get("days")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|day| day.as_str().map(str::to_owned)),
        );
    }
    // Reversed first, so events of one instant stay newest first through the stable sort.
    events.reverse();
    let time = |event: &Value| crate::yaml::python_str(event.get("time").unwrap_or(&json!("")));
    events.sort_by_key(|event| std::cmp::Reverse(time(event)));
    let offset = usize::try_from(offset.max(0)).unwrap_or(usize::MAX);
    let limit = usize::try_from(limit.clamp(1, 5000)).unwrap_or(1);
    let total = events.len();
    let page: Vec<Value> = events.into_iter().skip(offset).take(limit).collect();
    let days: Vec<String> = known.into_iter().rev().collect();
    Ok(answer(
        StatusCode::OK,
        &json!({ "total": total, "offset": offset, "events": page, "days": days }),
    ))
}

/// `POST /api/admin/cluster/signin/test`: what the configured provider published; one that is
/// configured is asked (`sso::provider::test`); for `proxy` the check of the reverse proxy runs
/// again, with the caller's cookies, and answers its `state` and `detail`.
async fn test_sign_in(
    State(app): State<Shared>,
    Admin(_): Admin,
    request: Request,
) -> Result<Response, HttpError> {
    let headers = request.headers().clone();
    // A key-file client asks at the API's own port, where no browser signs in.
    let base = if super::is_plain(&app, &headers) {
        super::providers::base_url(&app, &request)
    } else {
        crate::server::public_url(&app.settings)
    };
    let Document(body) = Document::from_request(request, &app).await?;
    let settings = &app.settings;
    match body.get("kind").and_then(Value::as_str) {
        Some("oidc") if settings.oidc_issuer.is_empty() || settings.oidc_client_id.is_empty() => {
            Ok(answer(
                StatusCode::OK,
                &json!({ "ok": false, "error": "Set the issuer and the client ID first." }),
            ))
        }
        Some("saml") if settings.saml_metadata_url.is_empty() => Ok(answer(
            StatusCode::OK,
            &json!({ "ok": false, "error": "No metadata URL is set." }),
        )),
        Some("proxy") if settings.proxy_auth_user_header.trim().is_empty() => Ok(answer(
            StatusCode::OK,
            &json!({ "ok": false, "error": "No user header is set." }),
        )),
        Some(kind @ ("oidc" | "saml")) => Ok(answer(
            StatusCode::OK,
            &crate::sso::provider::test(&app.settings, &app.sso_flows, kind, &base).await,
        )),
        Some("proxy") => {
            let cookies = header_text(&headers, "cookie").unwrap_or_default();
            let mut found = super::proxy_auth::check(&app, true, cookies).await;
            found["ok"] = json!(found["state"] == "guarded");
            found["error"] = found["detail"].clone();
            Ok(answer(StatusCode::OK, &found))
        }
        _ => Err(HttpError::new(
            StatusCode::BAD_REQUEST,
            "The kind is oidc, saml, or proxy.",
        )),
    }
}

/// `GET /api/admin/cluster/users/{username}/homes`: the node that holds each of a user's homes.
async fn user_homes(
    State(app): State<Shared>,
    Admin(_): Admin,
    Param(username): Param<String>,
) -> Response {
    let homes = crate::homes::record(std::path::Path::new(&app.settings.cluster_path), &username);
    answer(StatusCode::OK, &json!({ "homes": homes }))
}

/// `GET /api/cluster`: what a user may know of the cluster, the pools and nodes open to them, and
/// their own limits.
async fn my_cluster(State(app): State<Shared>, user: SignedIn) -> Response {
    let mut nodes = Vec::new();
    for node_id in cluster::members(&app, Some("runtime"), false) {
        let pool = app.cluster.pool_of(&node_id);
        if !cluster::may_use_pool(
            &app.cluster,
            &user.username,
            user.is_admin,
            &user.effective,
            &pool,
        ) {
            continue;
        }
        let status = cluster::status_of(&app, &node_id).unwrap_or(Value::Null);
        let name = app
            .cluster
            .node(&node_id)
            .and_then(|node| node.get("name").cloned())
            .unwrap_or(Value::Null);
        nodes.push(json!({
            "id": node_id,
            "name": name,
            "pool": pool,
            "alive": app.cluster.is_alive(&node_id),
            "gpus": status.get("gpus").filter(|gpus| users::truthy(Some(gpus))).cloned().unwrap_or(json!([])),
        }));
    }
    let mut pools: Vec<String> = nodes
        .iter()
        .filter_map(|node| node["pool"].as_str().map(str::to_owned))
        .collect();
    pools.sort();
    pools.dedup();
    let cluster_path = std::path::Path::new(&app.settings.cluster_path);
    answer(
        StatusCode::OK,
        &json!({
            "clustered": app.cluster.is_clustered(),
            "node_id": app.cluster.node_id,
            "nodes": nodes,
            "pools": pools,
            "homes": crate::homes::record(cluster_path, &user.username),
            "can_move_homes": user.is_admin || users::truthy(user.effective.get("home_migration")),
            "allowance": quota::allowance(&app, &user.username, user.is_admin, &user.effective),
            "session_limit": user.effective.get("session_limit").cloned().unwrap_or(json!(-1)),
            "sessions": cluster::sessions_of(&app, &user.username).len(),
        }),
    )
}
