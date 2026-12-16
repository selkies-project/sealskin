// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The address of an application, `/app/<app id>/`, as the Python server's `routers/entry.py`
//! answers it: the page that opens the user's session of it, its manifest with the address's
//! options (`home`, `gpu`, `room`, `lang`, `wayland`, `where`), and its icon.

use axum::extract::{Path, Query, Request, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde_json::{Map, Value, json};

use super::applications::user_can_access;
use super::{HttpError, Shared, SignedIn, answer};
use crate::app_icons;

/// The options an address carries, in the order its query keeps them.
const OPTIONS: [&str; 6] = ["home", "gpu", "room", "lang", "wayland", "where"];

fn application_id(app_id: &str) -> bool {
    (1..=64).contains(&app_id.len())
        && app_id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
}

async fn installed(app: &Shared, app_id: &str) -> Result<Map<String, Value>, HttpError> {
    let found = if application_id(app_id) {
        app.catalog.read().await.app(app_id).cloned()
    } else {
        None
    };
    found.ok_or_else(|| HttpError::new(StatusCode::NOT_FOUND, "Application not found."))
}

/// The options an address may carry, the flags as `1` or `0`, the rest trimmed to 120
/// characters.
fn clean_options(params: &[(String, String)]) -> Vec<(&'static str, String)> {
    let mut options = Vec::new();
    for key in OPTIONS {
        let given = params
            .iter()
            .rev()
            .find(|(name, _)| name == key)
            .map(|(_, value)| value.trim().chars().take(120).collect::<String>())
            .unwrap_or_default();
        let value = if matches!(key, "room" | "wayland") {
            match given.to_lowercase().as_str() {
                "1" | "true" => "1".to_owned(),
                "0" | "false" => "0".to_owned(),
                _ => String::new(),
            }
        } else {
            given
        };
        if !value.is_empty() {
            options.push((key, value));
        }
    }
    options
}

/// Python's `urllib.parse.quote_plus`.
fn quote_plus(text: &str) -> String {
    let mut quoted = String::new();
    for byte in text.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'_' | b'.' | b'-' | b'~' => {
                quoted.push(char::from(byte))
            }
            b' ' => quoted.push('+'),
            _ => quoted.push_str(&format!("%{byte:02X}")),
        }
    }
    quoted
}

/// The address of an application with its options, as the manifest and a bookmark keep it.
fn address(app_id: &str, options: &[(&str, String)]) -> String {
    let query: Vec<String> = options
        .iter()
        .map(|(key, value)| format!("{key}={}", quote_plus(value)))
        .collect();
    if query.is_empty() {
        format!("/app/{app_id}/")
    } else {
        format!("/app/{app_id}/?{}", query.join("&"))
    }
}

/// `GET /app/{app_id}`: the address without its slash sent on to the one with it, options kept.
pub(super) async fn address_slash(
    State(app): State<Shared>,
    Path(app_id): Path<String>,
    request: Request,
) -> Result<Response, HttpError> {
    let installed = installed(&app, &app_id).await?;
    let query = request
        .uri()
        .query()
        .map(|query| format!("?{query}"))
        .unwrap_or_default();
    let location = format!(
        "/app/{}/{query}",
        installed["id"].as_str().unwrap_or_default()
    );
    let mut response = StatusCode::PERMANENT_REDIRECT.into_response();
    if let Ok(value) = HeaderValue::from_str(&location) {
        response.headers_mut().insert(header::LOCATION, value);
    }
    Ok(response)
}

/// `GET /app/{app_id}/`: the page that opens the application, to anyone.
pub(super) async fn address_page(
    State(app): State<Shared>,
    Path(app_id): Path<String>,
    headers: HeaderMap,
) -> Result<Response, HttpError> {
    installed(&app, &app_id).await?;
    super::ui::open_page(&app, &headers).await
}

/// `GET /app/{app_id}/manifest.json`: the application with the address's options, for
/// installing it.
pub(super) async fn manifest(
    State(app): State<Shared>,
    Path(app_id): Path<String>,
    Query(params): Query<Vec<(String, String)>>,
    user: SignedIn,
) -> Result<Response, HttpError> {
    let installed = installed(&app, &app_id).await?;
    if !user.is_admin && !user_can_access(&installed, &user.username, &user.groups) {
        return Err(HttpError::new(
            StatusCode::NOT_FOUND,
            "Application not found.",
        ));
    }
    Ok(manifest_for(
        &installed,
        &params,
        &format!("/app/{app_id}/icon.png"),
    ))
}

/// An application with an address's options, described for installing it as a web app of its
/// own, its icon served at `icon`.
pub(super) fn manifest_for(
    installed: &Map<String, Value>,
    params: &[(String, String)],
    icon: &str,
) -> Response {
    let id = installed["id"].as_str().unwrap_or_default();
    let name = installed["name"].as_str().unwrap_or_default();
    let start = address(id, &clean_options(params));
    let mut response = answer(
        StatusCode::OK,
        &json!({
            "name": name,
            "short_name": name.chars().take(30).collect::<String>(),
            "id": start,
            "start_url": start,
            "scope": "/",
            "display": "standalone",
            "background_color": "#0d1117",
            "theme_color": "#0d1117",
            "icons": [{"src": icon, "sizes": "512x512", "type": "image/png", "purpose": "any"}],
        }),
    );
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/manifest+json"),
    );
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    response
}

/// `GET /app/{app_id}/icon.png`: the application's uploaded icon, a redirect to the one its
/// store names, or the brand's logo, else the UI's own icon.
pub(super) async fn icon(
    State(app): State<Shared>,
    Path(app_id): Path<String>,
    headers: HeaderMap,
) -> Result<Response, HttpError> {
    let installed = installed(&app, &app_id).await?;
    icon_response(&app, &installed, &headers)
}

/// An application's icon: its uploaded one, a redirect to the one its store names, or the
/// brand's logo, else the UI's own icon.
pub(super) fn icon_response(
    app: &Shared,
    installed: &Map<String, Value>,
    headers: &HeaderMap,
) -> Result<Response, HttpError> {
    let app_id = installed["id"].as_str().unwrap_or_default();
    let logo = installed["logo"].as_str().unwrap_or_default();
    if logo.starts_with("http://")
        || logo.starts_with("https://")
        || logo.starts_with(crate::logos::ROUTE)
    {
        let mut response = StatusCode::FOUND.into_response();
        if let Ok(value) = HeaderValue::from_str(logo) {
            response.headers_mut().insert(header::LOCATION, value);
        }
        return Ok(response);
    }
    let picture = logo
        .starts_with(app_icons::ROUTE)
        .then(|| app_icons::read(std::path::Path::new(&app.settings.app_icons_path), app_id))
        .and_then(Result::ok)
        .flatten()
        .filter(|picture| !picture.is_empty());
    if let Some(picture) = picture {
        return Ok((
            [
                (header::CONTENT_TYPE, HeaderValue::from_static("image/png")),
                (
                    header::CACHE_CONTROL,
                    HeaderValue::from_static("public, max-age=86400"),
                ),
            ],
            picture,
        )
            .into_response());
    }
    if let Some(response) = super::branding::brand_logo(app) {
        return Ok(response);
    }
    super::ui::fallback_icon(app, headers)
        .ok_or_else(|| HttpError::new(StatusCode::NOT_FOUND, "Icon not found."))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_address_keeps_its_options_in_their_order() {
        let given = |pairs: &[(&str, &str)]| -> Vec<(String, String)> {
            pairs
                .iter()
                .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
                .collect()
        };
        let options = clean_options(&given(&[
            ("wayland", "false"),
            ("lang", "de_DE.UTF-8"),
            ("room", "TRUE"),
            ("home", " work "),
            ("gpu", ""),
            ("where", "east"),
            ("junk", "x"),
        ]));
        assert_eq!(
            address("firefox", &options),
            "/app/firefox/?home=work&room=1&lang=de_DE.UTF-8&wayland=0&where=east"
        );
        assert_eq!(
            address(
                "a",
                &clean_options(&given(&[("room", "yes"), ("wayland", "2")]))
            ),
            "/app/a/"
        );
        assert_eq!(
            address(
                "a",
                &clean_options(&given(&[("home", "a b/c"), ("home", "last")]))
            ),
            "/app/a/?home=last"
        );
        assert_eq!(quote_plus("a b/c~é"), "a+b%2Fc~%C3%A9");
    }
}
