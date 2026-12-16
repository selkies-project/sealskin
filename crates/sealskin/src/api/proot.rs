// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The PRoot Apps catalogs an administrator keeps and the remotes their apps come from, as the
//! Python server's `routers/admin.py` answers under `/api/admin/proot`.

use std::collections::{HashMap, HashSet};

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde_json::{Map, Value, json};

use super::apps::query_refusal;
use super::{Admin, Document, HttpError, Shared, answer};
use crate::prootapps::{self, Fetch, Remote};

/// The paths of these routes, with the methods of the first registered on each.
pub(super) const ROUTES: &[(&str, &str)] = &[
    ("/api/admin/proot/catalogs", "GET"),
    ("/api/admin/proot/remote", "GET"),
    ("/api/admin/proot/catalogs/{}", "PUT"),
    ("/api/admin/proot/catalogs/{}/update", "POST"),
];

fn not_found() -> HttpError {
    HttpError::new(StatusCode::NOT_FOUND, "Catalog not found.")
}

fn shown(app: &Shared, catalog: &Map<String, Value>) -> Result<Value, HttpError> {
    app.proot
        .with_status(catalog)
        .map_err(|why| super::accounts::internal(&why))
}

/// The catalog the admin UI sent, without repeats among its apps; 422 for one the model or a
/// remote refuses, 409 for a name another catalog has.
fn catalog_from(
    app: &Shared,
    body: &Map<String, Value>,
    catalog_id: &str,
    revision: i64,
) -> Result<Map<String, Value>, HttpError> {
    let mut content: Map<String, Value> = ["name", "apps", "auto_update"]
        .into_iter()
        .filter_map(|key| Some((key.to_owned(), body.get(key)?.clone())))
        .collect();
    content.insert("id".into(), json!(catalog_id));
    content.insert("revision".into(), json!(revision));
    let mut catalog = prootapps::model(&content)
        .map_err(|why| HttpError::new(StatusCode::UNPROCESSABLE_ENTITY, &why))?;
    let mut seen = HashSet::new();
    let mut apps = Vec::new();
    for picked in catalog["apps"].as_array().cloned().unwrap_or_default() {
        let remote = picked["remote"].as_str().unwrap_or_default();
        let key = Remote::parse(remote)
            .map_err(|why| HttpError::new(StatusCode::UNPROCESSABLE_ENTITY, &why))?
            .key;
        if seen.insert((key, picked["name"].clone().to_string())) {
            apps.push(picked);
        }
    }
    catalog.insert("apps".into(), Value::Array(apps));
    let name = catalog["name"].as_str().unwrap_or_default().to_owned();
    let taken = app.proot.all().iter().any(|other| {
        other["id"] != catalog_id
            && other["name"].as_str().unwrap_or_default().to_lowercase() == name.to_lowercase()
    });
    if taken {
        return Err(HttpError::new(
            StatusCode::CONFLICT,
            &format!("A catalog named '{name}' already exists."),
        ));
    }
    Ok(catalog)
}

fn kept(
    app: &Shared,
    catalog: Map<String, Value>,
    status: StatusCode,
) -> Result<Response, HttpError> {
    // The answer is the state before the sync the change starts.
    let answered = shown(app, &catalog)?;
    app.proot
        .put(catalog.clone())
        .map_err(|error| super::accounts::internal(&error.to_string()))?;
    prootapps::sync::start(app, &catalog);
    Ok(answer(status, &answered))
}

/// `GET /api/admin/proot/catalogs`: the catalogs by name, with the state of this node's copy.
pub(super) async fn list_catalogs(
    State(app): State<Shared>,
    Admin(_): Admin,
) -> Result<Response, HttpError> {
    let mut catalogs = app.proot.all();
    catalogs.sort_by_key(|catalog| catalog["name"].as_str().unwrap_or_default().to_lowercase());
    let listed = catalogs
        .iter()
        .map(|catalog| shown(&app, catalog))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(answer(StatusCode::OK, &listed))
}

/// `GET /api/admin/proot/remote`: the apps a remote publishes, from memory unless `refresh`.
pub(super) async fn list_remote(
    State(app): State<Shared>,
    Admin(_): Admin,
    Query(query): Query<HashMap<String, String>>,
) -> Result<Response, HttpError> {
    let remote = query
        .get("remote")
        .cloned()
        .ok_or_else(|| query_refusal("missing", "remote", "Field required"))?;
    let refresh = match query.get("refresh").map(|flag| flag.to_lowercase()) {
        None => false,
        Some(flag) if ["1", "on", "t", "true", "y", "yes"].contains(&flag.as_str()) => true,
        Some(flag) if ["0", "off", "f", "false", "n", "no"].contains(&flag.as_str()) => false,
        Some(_) => {
            return Err(query_refusal(
                "bool_parsing",
                "refresh",
                "Input should be a valid boolean, unable to interpret input",
            ));
        }
    };
    match app.proot.fetch_remote(&remote, refresh).await {
        Ok((parsed, apps)) => Ok(answer(
            StatusCode::OK,
            &prootapps::remote_apps(&parsed, &apps),
        )),
        Err(Fetch::Invalid(why)) => Err(HttpError::new(StatusCode::BAD_REQUEST, &why)),
        Err(Fetch::Failed(why)) => Err(HttpError::new(
            StatusCode::BAD_REQUEST,
            &format!("Could not fetch the apps of '{remote}': {why}"),
        )),
        Err(Fetch::Unreadable(why)) => Ok(super::apps::unhandled(&format!(
            "The metadata of {remote} is not YAML: {why}"
        ))),
    }
}

/// `POST /api/admin/proot/catalogs`: a new catalog, which every node starts fetching.
pub(super) async fn create_catalog(
    State(app): State<Shared>,
    Admin(_): Admin,
    Document(body): Document,
) -> Result<Response, HttpError> {
    let catalog = catalog_from(&app, &body, &crate::catalog::random_uuid(), 1)?;
    kept(&app, catalog, StatusCode::CREATED)
}

/// `PUT /api/admin/proot/catalogs/{catalog_id}`: a catalog's name and apps replaced.
pub(super) async fn update_catalog(
    State(app): State<Shared>,
    Path(catalog_id): Path<String>,
    Admin(_): Admin,
    Document(body): Document,
) -> Result<Response, HttpError> {
    let existing = app.proot.get(&catalog_id).ok_or_else(not_found)?;
    let revision = existing["revision"].as_i64().unwrap_or(1) + 1;
    let catalog = catalog_from(&app, &body, &catalog_id, revision)?;
    kept(&app, catalog, StatusCode::OK)
}

/// `POST /api/admin/proot/catalogs/{catalog_id}/update`: the apps fetched again where their
/// packages changed, on every node.
pub(super) async fn refresh_catalog(
    State(app): State<Shared>,
    Path(catalog_id): Path<String>,
    Admin(_): Admin,
) -> Result<Response, HttpError> {
    let mut catalog = app.proot.get(&catalog_id).ok_or_else(not_found)?;
    let revision = catalog["revision"].as_i64().unwrap_or(1) + 1;
    catalog.insert("revision".into(), json!(revision));
    kept(&app, catalog, StatusCode::OK)
}

/// `DELETE /api/admin/proot/catalogs/{catalog_id}`: a catalog and every node's copy of it.
pub(super) async fn delete_catalog(
    State(app): State<Shared>,
    Path(catalog_id): Path<String>,
    Admin(_): Admin,
) -> Result<Response, HttpError> {
    if !app.proot.contains(&catalog_id) {
        return Err(not_found());
    }
    app.proot
        .delete(&catalog_id)
        .map_err(|error| super::accounts::internal(&error.to_string()))?;
    Ok(StatusCode::NO_CONTENT.into_response())
}
