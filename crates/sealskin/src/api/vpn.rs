// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The VPN profiles an administrator imports and sets, as the Python server's `routers/vpn.py`
//! answers: each listed with its gateways on this node.

use std::path::Path as FsPath;

use axum::Router;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{post, put};
use serde_json::{Map, Value, json};

use super::{Admin, Document, HttpError, Shared, answer};
use crate::form::{self, Field, Kind};
use crate::server::App;
use crate::vpn::{self, EditRefused, Refused};

/// The paths of these routes, with the methods of the first registered on each.
pub(super) const ROUTES: &[(&str, &str)] = &[
    ("/api/admin/vpn", "GET"),
    ("/api/admin/vpn/import", "POST"),
    ("/api/admin/vpn/mesh", "POST"),
    ("/api/admin/vpn/{}", "PUT"),
    ("/api/admin/vpn/{}/endpoints", "POST"),
];

/// The administrators' routes of the VPN profiles.
pub(super) fn admin_routes() -> Router<Shared> {
    // A profile's routes take `import` and `mesh` as ids too, as Starlette tries them in order.
    Router::new()
        .route("/api/admin/vpn", axum::routing::get(list_profiles))
        .route(
            "/api/admin/vpn/import",
            post(import_profiles)
                .put(|app: State<Shared>, admin: Admin, body: Document| {
                    update_profile(app, Path("import".into()), admin, body)
                })
                .delete(|app: State<Shared>, admin: Admin| {
                    delete_profile(app, Path("import".into()), admin)
                }),
        )
        .route(
            "/api/admin/vpn/mesh",
            post(import_mesh)
                .put(|app: State<Shared>, admin: Admin, body: Document| {
                    update_profile(app, Path("mesh".into()), admin, body)
                })
                .delete(|app: State<Shared>, admin: Admin| {
                    delete_profile(app, Path("mesh".into()), admin)
                }),
        )
        .route(
            "/api/admin/vpn/{profile_id}",
            put(update_profile).delete(delete_profile),
        )
        .route("/api/admin/vpn/{profile_id}/endpoints", post(add_endpoints))
}

fn not_found() -> HttpError {
    HttpError::new(StatusCode::NOT_FOUND, "VPN profile not found.")
}

fn bad(why: &str) -> HttpError {
    HttpError::new(StatusCode::BAD_REQUEST, why)
}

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

fn texts_default_all(name: &'static str) -> Field {
    Field::with_default(name, Kind::Texts, json!(["all"]))
}

fn labels(value: Value) -> Result<Value, String> {
    if value
        .as_object()
        .is_some_and(|labels| labels.values().all(Value::is_string))
    {
        Ok(value)
    } else {
        Err("Input should be a valid string".into())
    }
}

fn endpoint_edit() -> Vec<Field> {
    vec![
        Field::optional("id", Kind::Text).matching(r"^[A-Za-z0-9_-]{1,64}$"),
        Field::with_default("label", Kind::Text, json!("")).length(0, 120),
        Field::required("host", Kind::Text).length(1, 253),
        Field::required("port", Kind::Int).above(0.0, 65_535.0),
        Field::with_default("proto", Kind::Text, json!("udp")).matching("^(udp|tcp)$"),
        Field::with_default("public_key", Kind::Text, json!("")).length(0, 120),
        Field::optional("preshared_key", Kind::Text).length(0, 120),
        Field::with_default("allowed_ips", Kind::Text, json!("0.0.0.0/0")).length(0, 512),
    ]
}

/// What `model_dump(exclude_unset=True)` keeps of a taken body: the fields the body gave.
fn given_only(taken: Map<String, Value>, body: &Map<String, Value>) -> Map<String, Value> {
    taken
        .into_iter()
        .filter(|(name, _)| body.contains_key(name))
        .map(|(name, value)| {
            let value = match (name.as_str(), value, body.get(&name)) {
                ("endpoints", Value::Array(items), Some(Value::Array(sent))) => Value::Array(
                    items
                        .into_iter()
                        .zip(sent)
                        .map(|(item, sent)| match (item, sent.as_object()) {
                            (Value::Object(item), Some(sent)) => {
                                Value::Object(given_only(item, sent))
                            }
                            (item, _) => item,
                        })
                        .collect(),
                ),
                (_, value, _) => value,
            };
            (name, value)
        })
        .collect()
}

fn store_key(app: &App) -> &str {
    &app.settings.store_key
}

async fn view(app: &App, record: &Map<String, Value>) -> Value {
    let instance = app
        .running
        .host
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .instance_name
        .clone();
    let sessions = app
        .sessions
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    let tunnels = vpn::gateways::tunnels(record, &instance, &app.node_name, &sessions).await;
    vpn::view(record, tunnels, store_key(app))
}

/// The refusal where a profile's gateways are on a backend this server does not list yet: the
/// Kubernetes hubs, or an engine it does not drive.
fn gateways_unported(app: &App) -> Result<(), HttpError> {
    crate::docker::unported(&app.settings.default_provider).map_or(Ok(()), |backend| {
        Err(HttpError::new(
            StatusCode::NOT_IMPLEMENTED,
            &format!("This server does not list the VPN gateways of {backend} yet."),
        ))
    })
}

fn saved(app: &App, kept: &Map<String, Value>) -> Result<(), HttpError> {
    app.vpn
        .save(kept)
        .map_err(|error| super::accounts::internal(&error.to_string()))
}

/// The bytes of an upload, which is gone after.
async fn upload_bytes(
    app: &Shared,
    username: &str,
    taken: &Map<String, Value>,
) -> Result<Vec<u8>, HttpError> {
    let upload_id = taken["upload_id"].as_str().unwrap_or_default();
    let total = taken["total_chunks"].as_i64().unwrap_or_default();
    let path = super::sessions::reassemble(app, username, upload_id, total).await?;
    let read = (|| {
        if std::fs::metadata(&path).map_or(0, |metadata| metadata.len()) > vpn::MAX_BUNDLE_BYTES {
            return Err(HttpError::new(
                StatusCode::PAYLOAD_TOO_LARGE,
                "The upload is larger than 64 MiB.",
            ));
        }
        std::fs::read(&path).map_err(|error| super::accounts::internal(&error.to_string()))
    })();
    let _ = std::fs::remove_file(FsPath::new(&path));
    read
}

/// `GET /api/admin/vpn`: the profiles by name, each with its gateways on this node.
pub(super) async fn list_profiles(
    State(app): State<Shared>,
    Admin(_): Admin,
) -> Result<Response, HttpError> {
    gateways_unported(&app)?;
    let records: Vec<Map<String, Value>> = app
        .vpn
        .read()
        .values()
        .filter_map(|record| record.as_object().cloned())
        .collect();
    let mut views = Vec::new();
    for record in &records {
        views.push(view(&app, record).await);
    }
    views.sort_by_key(|view| view["name"].as_str().unwrap_or_default().to_lowercase());
    Ok(answer(StatusCode::OK, &views))
}

/// `POST /api/admin/vpn/import`: profiles made of an uploaded config file or archive.
pub(super) async fn import_profiles(
    State(app): State<Shared>,
    Admin(user): Admin,
    Document(body): Document,
) -> Result<Response, Response> {
    gateways_unported(&app)?;
    let taken = model(
        "VpnImportRequest",
        &[
            Field::required("name", Kind::Text).length(1, 80),
            Field::required("filename", Kind::Text).length(1, 255),
            Field::required("upload_id", Kind::Text),
            Field::required("total_chunks", Kind::Int).above(0.0, f64::MAX),
            Field::optional("kind", Kind::Text).matching("^(wireguard|openvpn)$"),
            Field::with_default("username", Kind::Text, json!("")),
            Field::with_default("password", Kind::Text, json!("")),
            texts_default_all("users"),
            texts_default_all("groups"),
        ],
        &body,
    )?;
    let data = upload_bytes(&app, &user.username, &taken).await?;
    let text = |name: &str| taken[name].as_str().unwrap_or_default().to_owned();
    let list = |name: &str| {
        taken[name]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|item| item.as_str().map(str::to_owned))
            .collect()
    };
    let import = vpn::Import {
        name: text("name"),
        username: text("username"),
        password: text("password"),
        users: list("users"),
        groups: list("groups"),
        kind: taken["kind"].as_str().map(str::to_owned),
    };
    let filename = text("filename");
    let records = {
        let mut kept = app.vpn.write();
        let records = vpn::import_profiles(&mut kept, &import, &filename, &data, store_key(&app))
            .map_err(edit_refused)?;
        saved(&app, &kept)?;
        records
    };
    let mut views = Vec::new();
    for record in &records {
        views.push(view(&app, record).await);
    }
    Ok(answer(StatusCode::CREATED, &views))
}

/// `POST /api/admin/vpn/mesh`: a profile that joins a coordination plane.
pub(super) async fn import_mesh(
    State(app): State<Shared>,
    Admin(_): Admin,
    Document(body): Document,
) -> Result<Response, HttpError> {
    gateways_unported(&app)?;
    let taken = model(
        "VpnMeshImport",
        &[
            Field::required("name", Kind::Text).length(1, 80),
            Field::with_default("kind", Kind::Text, json!("tailscale")).matching("^tailscale$"),
            Field::required("control_url", Kind::Text).length(1, 512),
            Field::required("join_key", Kind::Text).length(1, 2048),
            Field::with_default("hostname", Kind::Text, json!("")).length(0, 40),
            Field::with_default("tags", Kind::Text, json!("")).length(0, 256),
            Field::with_default("direct", Kind::Bool, json!(true)),
            Field::with_default("egress", Kind::Text, json!("direct"))
                .matching("^(direct|mesh|exit)$"),
            Field::with_default("exit_node", Kind::Text, json!("")).length(0, 120),
            texts_default_all("users"),
            texts_default_all("groups"),
        ],
        &body,
    )?;
    let text = |name: &str| taken[name].as_str().unwrap_or_default().to_owned();
    let list = |name: &str| {
        taken[name]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|item| item.as_str().map(str::to_owned))
            .collect()
    };
    let mesh = vpn::Mesh {
        name: text("name"),
        control_url: text("control_url"),
        join_key: text("join_key"),
        hostname: text("hostname"),
        tags: text("tags"),
        direct: taken["direct"] == json!(true),
        egress: text("egress"),
        exit_node: text("exit_node"),
        users: list("users"),
        groups: list("groups"),
        kind: text("kind"),
    };
    let record = {
        let mut kept = app.vpn.write();
        let record = vpn::import_mesh(&mut kept, &mesh, store_key(&app))
            .map_err(|Refused(why)| bad(&why))?;
        saved(&app, &kept)?;
        record
    };
    Ok(answer(StatusCode::CREATED, &view(&app, &record).await))
}

fn record_of(app: &App, profile_id: &str) -> Result<Map<String, Value>, HttpError> {
    app.vpn
        .read()
        .get(profile_id)
        .and_then(Value::as_object)
        .cloned()
        .ok_or_else(not_found)
}

impl From<HttpError> for Response {
    fn from(refused: HttpError) -> Self {
        refused.into_response()
    }
}

fn edit_refused(refused: EditRefused) -> Response {
    match refused {
        EditRefused::Refused(Refused(why)) => bad(&why).into(),
        EditRefused::Unusable(vpn::Unusable(why)) => bad(&why).into(),
        EditRefused::Invalid(why) => HttpError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            &format!("Invalid request body: {why}"),
        )
        .into(),
        EditRefused::Broken(why) => super::apps::unhandled(&why),
    }
}

/// Change a kept record through `change`, which may leave it changed in memory where it
/// refuses, as the Python server's in-place edits do; saved where it succeeds.
fn change(
    app: &App,
    profile_id: &str,
    change: impl FnOnce(&mut Map<String, Value>) -> Result<(), EditRefused>,
) -> Result<Map<String, Value>, Response> {
    let mut kept = app.vpn.write();
    let Some(Value::Object(record)) = kept.get_mut(profile_id) else {
        return Err(not_found().into());
    };
    change(record).map_err(edit_refused)?;
    let record = record.clone();
    saved(app, &kept)?;
    Ok(record)
}

/// `PUT /api/admin/vpn/{profile_id}`: a profile's name, published endpoints, cap, access,
/// labels, endpoints, credentials, or way out changed.
pub(super) async fn update_profile(
    State(app): State<Shared>,
    Path(profile_id): Path<String>,
    Admin(_): Admin,
    Document(body): Document,
) -> Result<Response, Response> {
    record_of(&app, &profile_id)?;
    gateways_unported(&app)?;
    let taken = model(
        "VpnProfileUpdate",
        &[
            Field::optional("name", Kind::Text).length(1, 80),
            Field::optional("published", Kind::Texts),
            Field::optional("max_tunnels", Kind::Int).above(-1.0, f64::MAX),
            Field::optional("users", Kind::Texts),
            Field::optional("groups", Kind::Texts),
            Field::optional("labels", Kind::Dict).checked(labels),
            Field::optional("endpoints", Kind::Models(endpoint_edit)),
            Field::optional("username", Kind::Text),
            Field::optional("password", Kind::Text),
            Field::optional("join_key", Kind::Text).length(1, 2048),
            Field::optional("egress", Kind::Text).matching("^(direct|mesh|exit)$"),
            Field::optional("exit_node", Kind::Text).length(0, 120),
        ],
        &body,
    )?;
    let changes = given_only(taken, &body);
    let key = store_key(&app).to_owned();
    let record = change(&app, &profile_id, |record| {
        vpn::update_profile(record, &changes, &key)
    })?;
    Ok(answer(StatusCode::OK, &view(&app, &record).await))
}

/// `POST /api/admin/vpn/{profile_id}/endpoints`: the endpoints of an uploaded config file or
/// archive added to a profile.
pub(super) async fn add_endpoints(
    State(app): State<Shared>,
    Path(profile_id): Path<String>,
    Admin(user): Admin,
    Document(body): Document,
) -> Result<Response, Response> {
    record_of(&app, &profile_id)?;
    gateways_unported(&app)?;
    let taken = model(
        "VpnEndpointsImport",
        &[
            Field::required("filename", Kind::Text).length(1, 255),
            Field::required("upload_id", Kind::Text),
            Field::required("total_chunks", Kind::Int).above(0.0, f64::MAX),
        ],
        &body,
    )?;
    let data = upload_bytes(&app, &user.username, &taken).await?;
    let filename = taken["filename"].as_str().unwrap_or_default().to_owned();
    let key = store_key(&app).to_owned();
    let record = change(&app, &profile_id, |record| {
        vpn::add_endpoints(record, &filename, &data, &key).map(|_| ())
    })?;
    Ok(answer(StatusCode::OK, &view(&app, &record).await))
}

/// `DELETE /api/admin/vpn/{profile_id}`: a profile deleted; its gateways stay up until the
/// sessions using them end.
pub(super) async fn delete_profile(
    State(app): State<Shared>,
    Path(profile_id): Path<String>,
    Admin(_): Admin,
) -> Result<Response, HttpError> {
    let mut kept = app.vpn.write();
    if kept.shift_remove(&profile_id).is_none() {
        return Err(not_found());
    }
    saved(&app, &kept)?;
    Ok(StatusCode::NO_CONTENT.into_response())
}
