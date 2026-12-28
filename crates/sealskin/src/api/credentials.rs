// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A request's credential, found as `security.verify_token` finds it, in order: another node
//! acting for a user it signed in, then, on the companion apps' lane, an application key and
//! nothing else; elsewhere the web sign-in a cookie names, an application key, the user a trusted
//! proxy names, and a key-file client's token.
//!
//! Another node's call is taken on the peer listener alone, from a frontend acting for a user; a
//! proxy's header counts where the proxy is believed ([`super::proxy_auth::believed`]).

use std::time::Instant;

use axum::http::request::Parts;
use axum::http::{HeaderMap, Method, StatusCode};
use serde_json::Value;

use super::{
    HttpError, PeerBody, RawTarget, Shared, SignedIn, header_text, is_plain, key_user, signed_in,
};
use crate::server::App;
use crate::sso::{self, Current};
use crate::{application_keys, users};

/// The cookies of a request, as Starlette's `cookie_parser` reads them.
#[must_use]
pub fn cookie<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    let text = header_text(headers, "cookie")?;
    let mut found = None;
    for chunk in text.split(';') {
        let (key, value) = chunk.split_once('=').unwrap_or(("", chunk));
        if key.trim() == name {
            let value = value.trim();
            found = Some(
                value
                    .strip_prefix('"')
                    .and_then(|inner| inner.strip_suffix('"'))
                    .unwrap_or(value),
            );
        }
    }
    found
}

/// Whether the browser vouches that a request comes from the web app's own pages.
#[must_use]
pub fn same_origin(app: &App, method: &Method, headers: &HeaderMap) -> bool {
    if let Some(site) = header_text(headers, "sec-fetch-site").filter(|site| !site.is_empty()) {
        return site == "same-origin" || site == "none";
    }
    if let Some(origin) = header_text(headers, "origin").filter(|origin| !origin.is_empty()) {
        let host = origin.split_once("://").map_or(origin, |(_, host)| host);
        return host == header_text(headers, "host").unwrap_or_default()
            || origin == app.settings.public_url.trim_end_matches('/');
    }
    method == Method::GET || method == Method::HEAD
}

fn via_proxy(app: &App, headers: &HeaderMap) -> bool {
    app.via_proxy(header_text(headers, "x-sealskin-secret"))
}

/// Whether a request came in under `/companion/`, the companion apps' lane, as the proxy marks it.
#[must_use]
pub fn companion_lane(app: &App, headers: &HeaderMap) -> bool {
    header_text(headers, "x-sealskin-lane") == Some("companion") && via_proxy(app, headers)
}

/// Whether `address` is that of a session this node runs, or of an application a room keeps.
#[must_use]
pub fn session_address(app: &App, address: &str) -> bool {
    if address.is_empty() {
        return false;
    }
    let sessions = app
        .sessions
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let at = |value: &Value| value.get("ip").and_then(Value::as_str) == Some(address);
    sessions.values().any(|session| {
        at(session)
            || session
                .get("container_registry")
                .and_then(Value::as_object)
                .is_some_and(|entries| entries.values().any(at))
    })
}

/// The address a request came from, past this node's proxy and the reverse proxies it trusts.
#[must_use]
pub fn client_address(app: &App, headers: &HeaderMap) -> String {
    if !via_proxy(app, headers) {
        // The API port is loopback behind the proxy; its peer is not told apart here.
        return String::new();
    }
    let remote = header_text(headers, "x-sealskin-remote").unwrap_or_default();
    if session_address(app, remote) {
        remote.to_owned()
    } else {
        header_text(headers, "x-sealskin-client")
            .unwrap_or_default()
            .to_owned()
    }
}

/// The user of the web sign-in a request's cookie names, while it lasts.
fn web_user(
    app: &App,
    method: &Method,
    headers: &HeaderMap,
) -> Result<Option<SignedIn>, HttpError> {
    let Some(token) = cookie(headers, sso::SESSION_COOKIE).filter(|token| !token.is_empty()) else {
        return Ok(None);
    };
    if !is_plain(app, headers) {
        return Ok(None);
    }
    let kid = sso::session_id(token);
    let current = app
        .sign_ins
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .current(&kid, app.settings.root_sign_in);
    let record = match current {
        Current::Signed(record) => record,
        Current::Ended => {
            return Err(HttpError::new(
                StatusCode::UNAUTHORIZED,
                "This sign-in ended.",
            ));
        }
    };
    if !same_origin(app, method, headers) {
        return Err(HttpError::new(
            StatusCode::FORBIDDEN,
            "Requests from other origins are refused.",
        ));
    }
    let username = record
        .get("username")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let expires = record
        .get("expires")
        .filter(|expires| users::truthy(Some(expires)))
        .and_then(Value::as_f64);
    if let Some(until) = expires
        && let Err(error) = app
            .users
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .note_web_sign_in(username, until, false)
    {
        log::warn!("Could not note the web sign-in of '{username}': {error}");
    }
    let groups = record
        .get("groups")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let mut user = signed_in(
        app,
        username,
        record
            .get("via")
            .and_then(Value::as_str)
            .unwrap_or_default(),
        &groups,
        users::truthy(record.get("admin")),
    )?;
    user.sid = Some(kid);
    user.expires = expires;
    Ok(Some(user))
}

/// The user of the application key a companion app presents as a bearer, on the plain lane alone.
fn app_key_user(
    app: &App,
    headers: &HeaderMap,
    companion: bool,
) -> Result<Option<SignedIn>, HttpError> {
    let Some(key) =
        header_text(headers, "authorization").and_then(|header| header.strip_prefix("Bearer "))
    else {
        return Ok(None);
    };
    let key = key.trim();
    // A key-file client's token, three dot-separated parts, is the key-file check's.
    if !application_keys::is_key(key)
        && !companion
        && app.settings.legacy_auth
        && key.matches('.').count() == 2
    {
        return Ok(None);
    }
    if !is_plain(app, headers) {
        return Err(HttpError::new(
            StatusCode::UNAUTHORIZED,
            "Application keys are taken over HTTPS through the proxy alone.",
        ));
    }
    let client = header_text(headers, application_keys::CLIENT_HEADER).unwrap_or_default();
    let address = client_address(app, headers);
    let directory = app
        .users
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut keys = app
        .keys
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let (key_id, record) = keys
        .authenticate(&directory, key, client, &address)
        .map_err(|refused| {
            keys.refuse(key, client, &address, refused.code);
            let status = if refused.code == "locked" {
                StatusCode::TOO_MANY_REQUESTS
            } else {
                StatusCode::UNAUTHORIZED
            };
            HttpError::new(status, refused.code)
        })?;
    drop(keys);
    let username = record
        .get("user")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let provider_groups = directory
        .get(&username)
        .and_then(|user| user.settings)
        .and_then(|settings| {
            settings
                .get("provider_groups")
                .and_then(Value::as_array)
                .cloned()
        })
        .unwrap_or_default();
    let admin = username == users::ADMIN || directory.in_admin_group(&provider_groups);
    drop(directory);
    let mut user = signed_in(app, &username, "app_key", &provider_groups, admin)?;
    user.key_id = Some(key_id);
    Ok(Some(user))
}

/// The user of a request's application key, judged by what the identity provider says now where
/// its last answer is old and it gives another soon enough.
async fn checked_app_key_user(
    app: &Shared,
    headers: &HeaderMap,
    companion: bool,
) -> Result<Option<SignedIn>, HttpError> {
    let user = app_key_user(app, headers, companion)?;
    if let Some(user) = &user
        && super::providers::refresh_for_key(app, &user.username).await
    {
        return app_key_user(app, headers, companion);
    }
    Ok(user)
}

/// The `POST` routes that change nothing, their arguments being a body, and the one that takes the
/// parts of an upload: they lie apart, and what starts an upload and what makes a file of it both
/// count as changes. So does every other request of an administrator that is not a `GET`.
pub(super) const READS: &[&str] = &[
    super::STATUS_PATH,
    "/api/admin/data",
    "/api/applications",
    "/api/dashboard/data",
    "/api/dashboard/icons",
    "/api/dashboard/places",
    "/api/dashboard/site-icon",
    "/api/upload/chunk",
];

/// When a request's credential was first asked for.
#[derive(Clone, Copy)]
pub(super) struct Arrived(pub(super) Instant);

/// When a request arrived, as far as a check of the proxy goes.
pub(super) fn arrived(parts: &Parts) -> Instant {
    parts
        .extensions
        .get::<Arrived>()
        .map_or_else(Instant::now, |Arrived(at)| *at)
}

/// The user a reverse proxy signed in and names in its header, where the proxy is believed: made
/// or bound at the first sign-in through `proxy`, its groups (commas or bars between them, as
/// Authelia and Authentik separate them) kept on the record. An administrator's change, and a
/// header that would change the record, wait for the proxy to be confirmed.
async fn proxy_user(app: &Shared, parts: &Parts) -> Result<Option<SignedIn>, HttpError> {
    let (method, headers) = (&parts.method, &parts.headers);
    let header = app.settings.proxy_auth_user_header.trim();
    if header.is_empty() || !is_plain(app, headers) {
        return Ok(None);
    }
    let username = header_text(headers, header).unwrap_or_default().trim();
    let remote = header_text(headers, "x-sealskin-remote").unwrap_or_default();
    let cookies = header_text(headers, "cookie").unwrap_or_default();
    if username.is_empty() || !super::proxy_auth::believed(app, remote, cookies).await {
        return Ok(None);
    }
    if !same_origin(app, method, headers) {
        return Err(HttpError::new(
            StatusCode::FORBIDDEN,
            "Requests from other origins are refused.",
        ));
    }
    let groups_header = app.settings.proxy_auth_groups_header.trim();
    let listed = if groups_header.is_empty() {
        String::new()
    } else {
        header_text(headers, groups_header)
            .unwrap_or_default()
            .replace('|', ",")
    };
    let groups: Vec<String> = listed
        .split(',')
        .map(str::trim)
        .filter(|group| !group.is_empty())
        .map(str::to_owned)
        .collect();
    let arrived = arrived(parts);
    let writes = app
        .users
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .sign_in_writes(username, &groups);
    if writes {
        super::proxy_auth::confirm(app, cookies, arrived).await?;
    }
    let ensured = app
        .users
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .ensure_user(
            username,
            "proxy",
            "",
            &groups,
            app.settings.sso_create_users,
            app.settings.sso_hold_new_users,
        );
    match ensured {
        Ok(users::Ensured::NoAccount(why)) | Err(users::Refused::Invalid(why)) => {
            return Err(HttpError::new(StatusCode::FORBIDDEN, &why));
        }
        Ok(users::Ensured::Created { held: true, groups }) => crate::audit::record(
            &app.settings.node_state_path,
            "user_held",
            username,
            &[
                ("via", Value::from("proxy")),
                ("groups", serde_json::json!(groups)),
            ],
        ),
        Ok(_) => {}
        Err(users::Refused::Failed(error)) => {
            return Err(super::accounts::internal(&error.to_string()));
        }
    }
    // The proxy keeps no sign-in here: a user seen after the last stamp ran out is signing in anew.
    #[expect(clippy::cast_precision_loss, reason = "seconds as Python adds them")]
    let until = crate::running::now() + app.settings.web_session_seconds as f64;
    let provider_groups: Vec<Value> = groups.into_iter().map(Value::from).collect();
    let admin = {
        let mut directory = app
            .users
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Err(error) = directory.note_web_sign_in(username, until, false) {
            log::warn!("Could not note the web sign-in of '{username}': {error}");
        }
        directory.in_admin_group(&provider_groups)
    };
    let user = signed_in(app, username, "proxy", &provider_groups, admin)?;
    if user.is_admin && !method.is_safe() && !READS.contains(&parts.uri.path()) {
        super::proxy_auth::confirm(app, cookies, arrived).await?;
    }
    Ok(Some(user))
}

/// The user another node's request acts as, where a frontend signed it.
fn peer_user(app: &App, parts: &Parts) -> Result<SignedIn, HttpError> {
    let target = parts
        .extensions
        .get::<RawTarget>()
        .map_or_else(|| parts.uri.to_string(), |raw| raw.0.clone());
    let body = parts
        .extensions
        .get::<PeerBody>()
        .map(|body| body.0.as_ref());
    let verified = crate::cluster::peer::verify_request(
        app,
        parts.method.as_str(),
        &parts.headers,
        &target,
        Some(body.unwrap_or_default()),
        true,
    )?;
    let frontend = verified
        .node
        .get("roles")
        .and_then(Value::as_array)
        .is_some_and(|roles| roles.iter().any(|role| role.as_str() == Some("frontend")));
    let act = verified
        .claims
        .get("act")
        .filter(|act| users::truthy(Some(act)) && frontend)
        .ok_or_else(|| HttpError::new(StatusCode::FORBIDDEN, "This node may not act for users."))?;
    let text = |value: Option<&Value>| value.map(crate::yaml::python_str).unwrap_or_default();
    let via = Some(text(act.get("via"))).filter(|via| {
        !via.is_empty() && act.get("via").is_some_and(|via| users::truthy(Some(via)))
    });
    let groups: Vec<Value> = act
        .get("provider_groups")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let mut user = signed_in(
        app,
        &text(act.get("username")),
        via.as_deref().unwrap_or("peer"),
        &groups,
        users::truthy(act.get("is_admin")),
    )?;
    user.forwarded = true;
    Ok(user)
}

/// Authenticate a request (see the module's account); a held user is refused by the caller.
///
/// # Errors
///
/// 401 for an invalid credential, 403 for an inactive account or a request another origin made,
/// 429 for an address that sent too many wrong keys.
pub async fn verify_token(app: &Shared, parts: &Parts) -> Result<SignedIn, HttpError> {
    let (method, headers) = (&parts.method, &parts.headers);
    let authorization = header_text(headers, "authorization").unwrap_or_default();
    if authorization.starts_with("SealSkin-Node ") {
        return peer_user(app, parts);
    }
    if crate::cluster::peer::on_peer_listener(app, headers) {
        return Err(HttpError::new(
            StatusCode::UNAUTHORIZED,
            "The peer listener takes other nodes' requests alone.",
        ));
    }
    if companion_lane(app, headers) {
        // A reverse proxy lets the lane through unguarded: a cookie or a proxy's header counts for nothing.
        return checked_app_key_user(app, headers, true)
            .await?
            .ok_or_else(|| {
                HttpError::new(
                    StatusCode::UNAUTHORIZED,
                    "The companion lane takes application keys alone.",
                )
            });
    }
    if let Some(user) = web_user(app, method, headers)? {
        return Ok(user);
    }
    if let Some(user) = checked_app_key_user(app, headers, false).await? {
        return Ok(user);
    }
    if let Some(user) = proxy_user(app, parts).await? {
        return Ok(user);
    }
    key_user(app, headers)
}
