// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The collaboration profiles an administrator keeps, as the Python server's
//! `routers/collaboration_profiles.py` answers.

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde_json::{Map, Value, json};

use super::{Admin, Document, HttpError, Shared, answer};
use crate::collaboration_profiles::{self, Refused};

/// The paths of these routes, with the methods of the first registered on each.
pub(super) const ROUTES: &[(&str, &str)] = &[
    ("/api/admin/collaboration-profiles", "GET"),
    ("/api/admin/collaboration-profiles/{}", "PUT"),
];

/// A profile read from a request: the model's fields of the body, the id the route gives.
fn profile_from(
    profile_id: &str,
    body: &Map<String, Value>,
) -> Result<Map<String, Value>, HttpError> {
    let fields = collaboration_profiles::fields();
    let mut content: Map<String, Value> = body
        .iter()
        .filter(|(key, _)| *key != "id" && fields.iter().any(|field| field.name == key.as_str()))
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect();
    content.insert("id".into(), json!(profile_id));
    collaboration_profiles::validate(&content)
        .map_err(|why| HttpError::new(StatusCode::UNPROCESSABLE_ENTITY, &why))
}

fn listed(app: &Shared, profile: Map<String, Value>) -> Value {
    let id = profile["id"].as_str().unwrap_or_default().to_owned();
    let (users, groups) = {
        let directory = app
            .users
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        collaboration_profiles::used_by(&directory, &id)
    };
    let mut listed = profile;
    listed.insert(
        "used_by".into(),
        json!({ "users": users, "groups": groups }),
    );
    Value::Object(listed)
}

fn refused(refused: Refused) -> HttpError {
    match refused {
        Refused::Invalid(why) => HttpError::new(StatusCode::BAD_REQUEST, &why),
        Refused::Missing => {
            HttpError::new(StatusCode::NOT_FOUND, "Collaboration profile not found.")
        }
        Refused::Failed(error) => super::accounts::internal(&error.to_string()),
    }
}

/// `GET /api/admin/collaboration-profiles`: the profiles by name, each with who names it.
pub(super) async fn list_profiles(State(app): State<Shared>, Admin(_): Admin) -> Response {
    let mut profiles = app.collaboration_profiles.all();
    profiles.sort_by_key(|profile| profile["name"].as_str().unwrap_or_default().to_lowercase());
    let listed: Vec<Value> = profiles
        .into_iter()
        .map(|profile| listed(&app, profile))
        .collect();
    answer(StatusCode::OK, &json!({ "profiles": listed }))
}

/// `POST /api/admin/collaboration-profiles`: a new profile.
pub(super) async fn create_profile(
    State(app): State<Shared>,
    Admin(_): Admin,
    Document(body): Document,
) -> Result<Response, HttpError> {
    let id = crate::catalog::random_uuid().replace('-', "");
    let profile = profile_from(&id, &body)?;
    let kept = app.collaboration_profiles.put(profile).map_err(refused)?;
    Ok(answer(StatusCode::CREATED, &listed(&app, kept)))
}

/// `PUT /api/admin/collaboration-profiles/{profile_id}`: a profile replaced whole.
pub(super) async fn update_profile(
    State(app): State<Shared>,
    Path(profile_id): Path<String>,
    Admin(_): Admin,
    Document(body): Document,
) -> Result<Response, HttpError> {
    if !app.collaboration_profiles.contains(&profile_id) {
        return Err(refused(Refused::Missing));
    }
    let profile = profile_from(&profile_id, &body)?;
    let kept = app.collaboration_profiles.put(profile).map_err(refused)?;
    Ok(answer(StatusCode::OK, &listed(&app, kept)))
}

/// `DELETE /api/admin/collaboration-profiles/{profile_id}`: a profile no user or group names.
pub(super) async fn delete_profile(
    State(app): State<Shared>,
    Path(profile_id): Path<String>,
    Admin(_): Admin,
) -> Result<Response, HttpError> {
    let directory = app
        .users
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    app.collaboration_profiles
        .delete(&directory, &profile_id)
        .map_err(|why| match why {
            Refused::Invalid(why) => HttpError::new(StatusCode::CONFLICT, &why),
            other => refused(other),
        })?;
    Ok(StatusCode::NO_CONTENT.into_response())
}
