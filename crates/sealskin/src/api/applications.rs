// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The applications a user may launch and their icons, and the pictures every page may load, as
//! the Python server's `routers/applications.py` answers them.

use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use base64::Engine as _;
use serde_json::{Map, Value, json};

use super::{HttpError, Shared, SignedIn, answer, header_text};

fn texts(value: &Value) -> Vec<String> {
    value
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|item| item.as_str().map(str::to_owned))
        .collect()
}

/// Whether a user may see an application: open to `all`, to them, or to one of their groups.
#[must_use]
pub(super) fn user_can_access(app: &Map<String, Value>, username: &str, groups: &[String]) -> bool {
    let (users, app_groups) = (texts(&app["users"]), texts(&app["groups"]));
    users.iter().any(|user| user == "all" || user == username)
        || app_groups
            .iter()
            .any(|group| group == "all" || groups.contains(group))
}

/// `POST /api/applications`: the applications the caller may launch, by name.
pub(super) async fn list_applications(State(app): State<Shared>, user: SignedIn) -> Response {
    let catalog = app.catalog.read().await;
    let mut listed: Vec<Value> = catalog
        .apps()
        .filter(|installed| user_can_access(installed, &user.username, &user.groups))
        .map(|installed| {
            let config = &installed["provider_config"];
            let kind = config["type"]
                .as_str()
                .filter(|kind| !kind.is_empty())
                .unwrap_or_default();
            json!({
                "id": installed["id"],
                "name": installed["name"],
                "logo": installed["logo"],
                "home_directories": installed["home_directories"],
                "nvidia_support": config["nvidia_support"],
                "dri3_support": config["dri3_support"],
                "url_support": config["url_support"],
                "extensions": config["extensions"],
                "is_meta_app": installed["is_meta_app"],
                "type": kind,
            })
        })
        .collect();
    listed.sort_by_key(|shown| shown["name"].as_str().unwrap_or_default().to_lowercase());
    answer(StatusCode::OK, &listed)
}

/// `GET /api/app_icon/{app_id}`: an application's uploaded icon as base64, to whom it is listed
/// for; 404 as for no icon otherwise, so it names no app.
pub(super) async fn app_icon(
    State(app): State<Shared>,
    Path(app_id): Path<String>,
    user: SignedIn,
) -> Result<Response, HttpError> {
    let id_like = !app_id.is_empty()
        && app_id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-');
    if !id_like {
        return Err(HttpError::new(
            StatusCode::BAD_REQUEST,
            "Invalid application ID.",
        ));
    }
    let not_found = || HttpError::new(StatusCode::NOT_FOUND, "Icon not found.");
    let open = app
        .catalog
        .read()
        .await
        .app(&app_id)
        .is_some_and(|installed| {
            user.is_admin || user_can_access(installed, &user.username, &user.groups)
        });
    if !open {
        return Err(not_found());
    }
    let picture =
        crate::app_icons::read(std::path::Path::new(&app.settings.app_icons_path), &app_id)
            .ok()
            .flatten()
            .filter(|picture| !picture.is_empty())
            .ok_or_else(not_found)?;
    Ok(answer(
        StatusCode::OK,
        &json!({ "icon_data_b64": base64::engine::general_purpose::STANDARD.encode(picture) }),
    ))
}

/// `GET /api/logos/{name}`: a picture a store, a remote, or a home link named, from this node's
/// copy.
pub(super) async fn logo(
    State(app): State<Shared>,
    Path(name): Path<String>,
    headers: HeaderMap,
) -> Response {
    let directory = std::path::Path::new(&app.settings.app_store_cache_path).join("logos");
    crate::logos::serve(
        &directory,
        &app.settings.netrc_path,
        &name,
        header_text(&headers, "if-none-match"),
    )
    .await
}
