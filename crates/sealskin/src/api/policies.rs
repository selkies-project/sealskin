// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The browser policies an administrator keeps and the catalogs their editor is drawn from, as
//! the Python server's `routers/browser_policies.py` answers.

use std::collections::HashMap;

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde_json::{Map, Value, json};

use super::{Admin, Document, HttpError, Shared, answer};
use crate::browser_policies::{self, Refused};

/// The paths of these routes, with the methods of the first registered on each.
pub(super) const ROUTES: &[(&str, &str)] = &[
    ("/api/admin/browser-policies", "GET"),
    ("/api/admin/browser-policies/catalog/{}", "GET"),
    ("/api/admin/browser-policies/{}", "PUT"),
];

/// A policy read from a request: the model's fields of the body, the id the route gives.
fn policy_from(
    policy_id: &str,
    body: &Map<String, Value>,
) -> Result<Map<String, Value>, HttpError> {
    let fields = browser_policies::fields();
    let mut content: Map<String, Value> = body
        .iter()
        .filter(|(key, _)| *key != "id" && fields.iter().any(|field| field.name == key.as_str()))
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect();
    content.insert("id".into(), json!(policy_id));
    browser_policies::model(&content)
        .map_err(|why| HttpError::new(StatusCode::UNPROCESSABLE_ENTITY, &why))
}

async fn holders(app: &Shared, policy_id: &str) -> Vec<String> {
    let catalog = app.catalog.read().await;
    browser_policies::used_by(catalog.apps(), policy_id)
}

async fn listed(app: &Shared, policy: Map<String, Value>) -> Value {
    let id = policy["id"].as_str().unwrap_or_default().to_owned();
    let mut listed = policy;
    listed.insert("used_by".into(), json!(holders(app, &id).await));
    Value::Object(listed)
}

fn refused(refused: Refused) -> HttpError {
    match refused {
        Refused::Invalid(why) => HttpError::new(StatusCode::BAD_REQUEST, &why),
        Refused::Missing => HttpError::new(StatusCode::NOT_FOUND, "Browser policy not found."),
        Refused::Failed(error) => super::accounts::internal(&error.to_string()),
    }
}

/// `GET /api/admin/browser-policies`: the policies by name, each with the applications that
/// name it, and where their files are mounted.
pub(super) async fn list_policies(State(app): State<Shared>, Admin(_): Admin) -> Response {
    let mut policies = app.browser_policies.all();
    policies.sort_by_key(|policy| policy["name"].as_str().unwrap_or_default().to_lowercase());
    let mut shown = Vec::new();
    for policy in policies {
        shown.push(listed(&app, policy).await);
    }
    answer(
        StatusCode::OK,
        &json!({ "policies": shown, "paths": browser_policies::paths() }),
    )
}

/// `GET /api/admin/browser-policies/catalog/{engine}`: an engine's catalog, in the language
/// `lang` names where a translation is packaged.
pub(super) async fn get_catalog(
    Path(engine): Path<String>,
    Query(query): Query<HashMap<String, String>>,
    Admin(_): Admin,
) -> Result<Response, HttpError> {
    let language: String = query
        .get("lang")
        .map(|lang| lang.chars().take(16).collect())
        .unwrap_or_default();
    let catalog = browser_policies::localized(&engine, &language)
        .ok_or_else(|| HttpError::new(StatusCode::NOT_FOUND, "No such browser engine."))?;
    Ok(answer(StatusCode::OK, &catalog))
}

/// `POST /api/admin/browser-policies`: a new policy.
pub(super) async fn create_policy(
    State(app): State<Shared>,
    Admin(_): Admin,
    Document(body): Document,
) -> Result<Response, HttpError> {
    let id = crate::catalog::random_uuid().replace('-', "");
    let policy = policy_from(&id, &body)?;
    let kept = app.browser_policies.put(policy).map_err(refused)?;
    Ok(answer(StatusCode::CREATED, &listed(&app, kept).await))
}

/// `PUT /api/admin/browser-policies/{policy_id}`: a policy replaced whole.
pub(super) async fn update_policy(
    State(app): State<Shared>,
    Path(policy_id): Path<String>,
    Admin(_): Admin,
    Document(body): Document,
) -> Result<Response, HttpError> {
    if !app.browser_policies.contains(&policy_id) {
        return Err(refused(Refused::Missing));
    }
    let policy = policy_from(&policy_id, &body)?;
    let kept = app.browser_policies.put(policy).map_err(refused)?;
    Ok(answer(StatusCode::OK, &listed(&app, kept).await))
}

/// `DELETE /api/admin/browser-policies/{policy_id}`: a policy no application names.
pub(super) async fn delete_policy(
    State(app): State<Shared>,
    Path(policy_id): Path<String>,
    Admin(_): Admin,
) -> Result<Response, HttpError> {
    let holders = holders(&app, &policy_id).await;
    app.browser_policies
        .delete(&policy_id, &holders)
        .map_err(|why| match why {
            Refused::Invalid(why) => HttpError::new(StatusCode::CONFLICT, &why),
            other => refused(other),
        })?;
    Ok(StatusCode::NO_CONTENT.into_response())
}
