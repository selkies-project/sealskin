// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The web sign-in and the application keys, as the Python server's `routers/sso.py`,
//! `routers/application_keys.py`, and the user's `GET /api/cluster` answer them.
//!
//! The sign-in routes and the user's own key routes are of the plain lane, outside the sealed
//! routes, whose answers carry no cookies: a key is made from a web sign-in alone, so what leaks
//! cannot spread. A body is taken as FastAPI takes a model, a refusal of it answered 422 with the
//! list of what was wrong.

use axum::body::{Bytes, to_bytes};
use axum::extract::{FromRequestParts, Path as Param, Request, State};
use axum::http::request::Parts;
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde_json::{Map, Value, json};

use super::credentials::{arrived, client_address, cookie, same_origin};
use super::{Admin, HttpError, Shared, SignedIn, answer, header_text};
use crate::form::{self, Field, Kind};
use crate::quota::civil;
use crate::server::{App, public_url};
use crate::sso::{self, SESSION_COOKIE};
use crate::{application_keys, users};

/// The sign-ins a user may manage application keys from.
const WEB_SIGN_INS: [&str; 4] = ["root", "oidc", "saml", "proxy"];

/// A body's JSON as FastAPI reads it before anything else runs: none for an empty body, text for
/// a body of another type or of none, 400 for bytes that are no text, and 422 with where and why
/// Python's `json` stopped for JSON that does not parse.
pub(super) fn json_first(headers: &HeaderMap, body: &Bytes) -> Result<Option<Value>, HttpError> {
    if body.is_empty() {
        return Ok(None);
    }
    let media = header_text(headers, "content-type")
        .unwrap_or_default()
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_lowercase();
    let json = media
        .strip_prefix("application/")
        .is_some_and(|subtype| subtype == "json" || subtype.ends_with("+json"));
    if !json {
        return Ok(Some(Value::String(
            String::from_utf8_lossy(body).into_owned(),
        )));
    }
    let Ok(text) = std::str::from_utf8(body.strip_prefix(b"\xef\xbb\xbf").unwrap_or(body)) else {
        return Err(HttpError::new(
            StatusCode::BAD_REQUEST,
            "There was an error parsing the body",
        ));
    };
    serde_json::from_str(text).map(Some).map_err(|_| {
        // What Python reads but JSON does not hold (`NaN`, a lone surrogate) is refused at its start.
        let (at, why) = form::json_error(text).unwrap_or((0, "Expecting value"));
        HttpError {
            status: StatusCode::UNPROCESSABLE_ENTITY,
            detail: json!([{
                "type": "json_invalid",
                "loc": ["body", at],
                "msg": "JSON decode error",
                "input": {},
                "ctx": { "error": why },
            }]),
        }
    })
}

/// A body FastAPI read as a model takes it: 422 with the list of what was wrong.
pub(super) fn model_of(
    document: Option<Value>,
    model: &str,
    fields: &[Field],
) -> Result<Map<String, Value>, HttpError> {
    let refused = |kind: &str, msg: &str, input: Value| HttpError {
        status: StatusCode::UNPROCESSABLE_ENTITY,
        detail: json!([{ "type": kind, "loc": ["body"], "msg": msg, "input": input }]),
    };
    match document {
        None => Err(refused("missing", "Field required", Value::Null)),
        Some(Value::Object(document)) => {
            form::check(model, fields, &document).map_err(|invalid| HttpError {
                status: StatusCode::UNPROCESSABLE_ENTITY,
                detail: invalid.detail("body"),
            })
        }
        Some(other) => Err(refused(
            "model_attributes_type",
            "Input should be a valid dictionary or object to extract fields from",
            other,
        )),
    }
}

/// A body as FastAPI takes a model on a route with no dependencies.
pub(super) fn model_body(
    headers: &HeaderMap,
    body: &Bytes,
    model: &str,
    fields: &[Field],
) -> Result<Map<String, Value>, HttpError> {
    model_of(json_first(headers, body)?, model, fields)
}

/// A date as an HTTP header writes it.
pub(super) fn http_date(seconds: i64) -> String {
    const DAYS: [&str; 7] = ["Thu", "Fri", "Sat", "Sun", "Mon", "Tue", "Wed"];
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let days = seconds.div_euclid(86_400);
    let of_day = seconds.rem_euclid(86_400);
    let (year, month, day) = civil(days);
    let weekday = DAYS[usize::try_from(days.rem_euclid(7)).unwrap_or(0)];
    let month = MONTHS[usize::try_from(month - 1).unwrap_or(0)];
    format!(
        "{weekday}, {day:02} {month} {year} {:02}:{:02}:{:02} GMT",
        of_day / 3600,
        of_day % 3600 / 60,
        of_day % 60
    )
}

pub(super) fn now_seconds() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| {
            i64::try_from(elapsed.as_secs()).unwrap_or(i64::MAX)
        })
}

/// A response with a header Starlette's `set_cookie` writes added.
pub(super) fn with_cookie(mut response: Response, cookie: &str) -> Response {
    if let Ok(value) = HeaderValue::from_str(cookie) {
        response.headers_mut().append(header::SET_COOKIE, value);
    }
    response
}

/// The cookie of a sign-in: a root sign-in's outlives the browser, the others' end with it.
pub(super) fn session_cookie(token: &str, via: &str) -> String {
    let max_age = if via == "root" {
        #[expect(clippy::cast_possible_truncation, reason = "a whole number of seconds")]
        let seconds = sso::ROOT_COOKIE_SECONDS as i64;
        format!("; Max-Age={seconds}")
    } else {
        String::new()
    };
    format!("{SESSION_COOKIE}={token}; HttpOnly{max_age}; Path=/; SameSite=lax; Secure")
}

/// The cookie that takes a sign-in's back, as Starlette's `delete_cookie` writes it.
fn deleted_cookie() -> String {
    format!(
        "{SESSION_COOKIE}=\"\"; expires={}; HttpOnly; Max-Age=0; Path=/; SameSite=lax; Secure",
        http_date(now_seconds())
    )
}

fn via_proxy(app: &App, headers: &HeaderMap) -> bool {
    app.via_proxy(header_text(headers, "x-sealskin-secret"))
}

/// `GET /api/auth/config`: the sign-ins this server offers.
pub(super) async fn sign_in_config(State(app): State<Shared>) -> Response {
    answer(StatusCode::OK, &sso::enabled(&app.settings))
}

/// Whether an address is one of the reverse proxies `trusted_proxies` names.
pub(super) fn trusted_proxy(app: &App, address: &str) -> bool {
    let Ok(candidate) = address
        .trim_matches(|ch| ch == '[' || ch == ']')
        .parse::<std::net::IpAddr>()
    else {
        return false;
    };
    app.settings
        .trusted_proxies
        .split(',')
        .map(str::trim)
        .filter(|entry| !entry.is_empty())
        .any(|entry| in_network(candidate, entry))
}

/// Whether an address is in a network written as an address or `address/prefix`, host bits
/// allowed, as Python's `ip_network(entry, strict=False)` takes it.
fn in_network(candidate: std::net::IpAddr, entry: &str) -> bool {
    let (base, prefix) = entry.split_once('/').unwrap_or((entry, ""));
    let Ok(base) = base.parse::<std::net::IpAddr>() else {
        return false;
    };
    let bits = |address: std::net::IpAddr| -> (u128, u32) {
        match address {
            std::net::IpAddr::V4(v4) => (u128::from(u32::from(v4)), 32),
            std::net::IpAddr::V6(v6) => (u128::from(v6), 128),
        }
    };
    let ((network, width), (given, given_width)) = (bits(base), bits(candidate));
    if width != given_width {
        return false;
    }
    let prefix = if prefix.is_empty() {
        Some(width)
    } else {
        prefix.parse::<u32>().ok().filter(|prefix| *prefix <= width)
    };
    let Some(prefix) = prefix else {
        return false;
    };
    let shift = width - prefix;
    shift >= 128 || (network >> shift) == (given >> shift)
}

/// `GET /api/auth/proxy`: what a request carried when it arrived, for the check of the reverse
/// proxy in front ([`super::proxy_auth::answer`]).
pub(super) async fn proxy_check(State(app): State<Shared>, headers: HeaderMap) -> Response {
    let mut response = answer(StatusCode::OK, &super::proxy_auth::answer(&app, &headers));
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

/// `POST /api/auth/key`: sign the built-in administrator in with one of their application keys,
/// the root key, from the web app's own page over this node's proxy.
pub(super) async fn key_sign_in(
    State(app): State<Shared>,
    method: Method,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, HttpError> {
    let request = model_body(
        &headers,
        &body,
        "KeySignInRequest",
        &[Field::required("key", Kind::Text).length(0, 512)],
    )?;
    if !via_proxy(&app, &headers) || !same_origin(&app, &method, &headers) {
        return Err(HttpError::new(
            StatusCode::FORBIDDEN,
            "Sign in from the web app, over HTTPS.",
        ));
    }
    if !app.settings.root_sign_in {
        return Err(HttpError::new(StatusCode::FORBIDDEN, "disabled"));
    }
    let address = client_address(&app, &headers);
    let key = request["key"].as_str().unwrap_or_default();
    let signed = app
        .keys
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .web_sign_in(key, &address)
        .map_err(|error| super::accounts::internal(&error.to_string()))?;
    let identity = signed.map_err(|refused| {
        log::warn!(
            "Refused a key at the web sign-in from {}: {}",
            if address.is_empty() {
                "an unknown address"
            } else {
                &address
            },
            crate::users::python_repr(&refused.detail)
        );
        let status = if refused.code == "locked" {
            StatusCode::TOO_MANY_REQUESTS
        } else {
            StatusCode::FORBIDDEN
        };
        HttpError::new(status, refused.code)
    })?;
    let token = app
        .sign_ins
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .open_session(&identity)
        .map_err(|error| super::accounts::internal(&error.to_string()))?;
    let via = identity["via"].as_str().unwrap_or_default();
    let response = answer(
        StatusCode::OK,
        &json!({ "username": identity["username"], "via": via, "expires": identity["expires"] }),
    );
    Ok(with_cookie(response, &session_cookie(&token, via)))
}

/// `POST /api/auth/signout`: end the web sign-in the caller's cookie names and take the cookie
/// back; a caller with none is answered the same.
pub(super) async fn sign_out(
    State(app): State<Shared>,
    method: Method,
    headers: HeaderMap,
) -> Result<Response, HttpError> {
    let response = StatusCode::NO_CONTENT.into_response();
    let Some(token) = cookie(&headers, SESSION_COOKIE).filter(|token| !token.is_empty()) else {
        return Ok(response);
    };
    if !via_proxy(&app, &headers) {
        return Ok(response);
    }
    if !same_origin(&app, &method, &headers) {
        return Err(HttpError::new(
            StatusCode::FORBIDDEN,
            "Requests from other origins are refused.",
        ));
    }
    app.sign_ins
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .end_sign_in(&sso::session_id(token));
    Ok(with_cookie(response, &deleted_cookie()))
}

/// The caller, signed in on the web: keys are managed from the web app alone.
pub(super) struct WebUser(SignedIn);

impl FromRequestParts<Shared> for WebUser {
    type Rejection = HttpError;

    async fn from_request_parts(parts: &mut Parts, app: &Shared) -> Result<Self, Self::Rejection> {
        let user = SignedIn::from_request_parts(parts, app).await?;
        if !WEB_SIGN_INS.contains(&user.via.as_str()) {
            return Err(HttpError::new(
                StatusCode::FORBIDDEN,
                "Application keys are managed from the web app.",
            ));
        }
        // A key outlives the sign-in that made it. Another node's request was confirmed there.
        if user.via == "proxy" && !user.forwarded && !parts.method.is_safe() {
            let cookies = header_text(&parts.headers, "cookie").unwrap_or_default();
            super::proxy_auth::confirm(app, cookies, arrived(parts)).await?;
        }
        Ok(Self(user))
    }
}

/// A user's keys with the policy over them.
fn listing(app: &App, username: &str) -> Value {
    let directory = app
        .users
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let keys = app
        .keys
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    json!({
        "keys": keys.list_for(&directory, username),
        "policy": application_keys::policy(&directory, username),
    })
}

/// `GET /api/keys`: the caller's keys and what the settings let them do with keys.
pub(super) async fn list_keys(State(app): State<Shared>, WebUser(user): WebUser) -> Response {
    answer(StatusCode::OK, &listing(&app, &user.username))
}

/// The most a request for a key may be: whether it is JSON is told before the caller is known.
const KEY_BODY_MAX: usize = 64 * 1024;

/// `POST /api/keys`: a key for the caller, returned with the server's address this once.
pub(super) async fn make_key(
    State(app): State<Shared>,
    request: Request,
) -> Result<Response, HttpError> {
    let (mut parts, body) = request.into_parts();
    let body = to_bytes(body, KEY_BODY_MAX)
        .await
        .map_err(|_| HttpError::new(StatusCode::PAYLOAD_TOO_LARGE, "The request is too large."))?;
    let document = json_first(&parts.headers, &body)?;
    let WebUser(user) = WebUser::from_request_parts(&mut parts, &app).await?;
    let request = model_of(
        document,
        "ApplicationKeyCreateRequest",
        &[
            Field::required("name", Kind::Text).length(1, 60),
            Field::optional("days", Kind::Float).above(0.0, 36_500.0),
        ],
    )?;
    let directory = app
        .users
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let made = app
        .keys
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .create(
            &directory,
            &user.username,
            request["name"].as_str().unwrap_or_default(),
            request["days"].as_f64(),
            "",
        )
        .map_err(|error| super::accounts::internal(&error.to_string()))?;
    let (key, record) = made.map_err(|refused| {
        let status = if refused.code == "disabled" {
            StatusCode::FORBIDDEN
        } else {
            StatusCode::BAD_REQUEST
        };
        HttpError::new(status, refused.code)
    })?;
    // The address browsers reach this node on, so the key alone sets an app up.
    let address = public_url(&app.settings);
    let host = address
        .split_once("://")
        .map_or(address.as_str(), |(_, host)| host)
        .trim_end_matches('/');
    let key = if host.is_empty() {
        key
    } else {
        format!("{key}@{host}")
    };
    Ok(answer(
        StatusCode::CREATED,
        &json!({ "key": key, "record": record }),
    ))
}

/// Take a key back and end the web sign-ins made with it.
fn revoke(app: &App, key_id: &str, username: &str, by: &str) -> Result<Response, HttpError> {
    let revoked = app
        .keys
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .revoke(key_id, Some(username), by)
        .map_err(|error| super::accounts::internal(&error.to_string()))?;
    if !revoked {
        return Err(HttpError::new(StatusCode::NOT_FOUND, "No such key."));
    }
    app.sign_ins
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .end_sign_ins_with_key(key_id);
    Ok(StatusCode::NO_CONTENT.into_response())
}

/// `DELETE /api/keys/{key_id}`: take one of the caller's keys back.
pub(super) async fn revoke_key(
    State(app): State<Shared>,
    WebUser(user): WebUser,
    Param(key_id): Param<String>,
) -> Result<Response, HttpError> {
    revoke(&app, &key_id, &user.username, "")
}

/// `DELETE /api/keys/wake`, which the route of that name shadows: a key of that id.
pub(super) async fn revoke_wake(
    State(app): State<Shared>,
    WebUser(user): WebUser,
) -> Result<Response, HttpError> {
    revoke(&app, "wake", &user.username, "")
}

/// `POST /api/keys/wake`: count the caller's web sign-in as happening now, which wakes keys the
/// dormancy rules put to sleep.
pub(super) async fn wake_keys(
    State(app): State<Shared>,
    WebUser(user): WebUser,
) -> Result<Response, HttpError> {
    let until = user.expires.unwrap_or_else(|| {
        #[expect(clippy::cast_precision_loss, reason = "seconds since the epoch")]
        let now = now_seconds() as f64;
        now + app.settings.web_session_seconds as f64
    });
    app.users
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .note_web_sign_in(&user.username, until, true)
        .map_err(|error| super::accounts::internal(&error.to_string()))?;
    Ok(answer(StatusCode::OK, &listing(&app, &user.username)))
}

fn require_user(app: &App, username: &str) -> Result<(), HttpError> {
    let known = app
        .users
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(username)
        .is_some();
    if known {
        Ok(())
    } else {
        Err(HttpError::new(
            StatusCode::NOT_FOUND,
            &format!("User '{username}' not found."),
        ))
    }
}

/// `GET /api/admin/users/{username}/keys`: a user's keys.
pub(super) async fn list_user_keys(
    State(app): State<Shared>,
    Admin(_): Admin,
    Param(username): Param<String>,
) -> Result<Response, HttpError> {
    require_user(&app, &username)?;
    let directory = app
        .users
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let keys = app
        .keys
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    Ok(answer(
        StatusCode::OK,
        &keys.list_for(&directory, &username),
    ))
}

/// `DELETE /api/admin/users/{username}/keys/{key_id}`: one of a user's keys.
pub(super) async fn revoke_user_key(
    State(app): State<Shared>,
    Admin(admin): Admin,
    Param((username, key_id)): Param<(String, String)>,
) -> Result<Response, HttpError> {
    revoke(&app, &key_id, &username, &admin.username)
}

/// `DELETE /api/admin/users/{username}/keys`: every key of a user; the built-in administrator's
/// web sign-ins, made with their keys alone, end with them.
pub(super) async fn revoke_user_keys(
    State(app): State<Shared>,
    Admin(_): Admin,
    Param(username): Param<String>,
) -> Result<Response, HttpError> {
    require_user(&app, &username)?;
    super::accounts::revoke_all(&app, &username);
    if username == users::ADMIN {
        app.sign_ins
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .end_sign_ins_of(&username);
    }
    Ok(StatusCode::NO_CONTENT.into_response())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_body_is_read_and_refused_as_fastapi_reads_and_refuses_it() {
        let cases: Vec<Value> =
            serde_json::from_str(include_str!("../../tests/fixtures/validation/fastapi.json"))
                .unwrap();
        let fields = [Field::required("key", Kind::Text).length(0, 5)];
        let mut differ = Vec::new();
        for case in cases.iter().filter(|case| case["path"] == "/k") {
            let mut headers = HeaderMap::new();
            if let Some(media) = case["content_type"].as_str() {
                headers.insert(header::CONTENT_TYPE, HeaderValue::from_str(media).unwrap());
            }
            let body = Bytes::from(case["body"].as_str().unwrap().as_bytes().to_vec());
            let (status, answer) = match model_body(&headers, &body, "K", &fields) {
                Ok(taken) => (200, Value::Object(taken)),
                Err(error) => (error.status.as_u16(), json!({ "detail": error.detail })),
            };
            let python: Value =
                serde_json::from_str(case["answer"].as_str().unwrap()).unwrap_or(Value::Null);
            // Python answers a lone surrogate with a 500 its own answer cannot encode; JSON here refuses it.
            let known = case["status"] == 500 && status == 422;
            if !known && (case["status"] != status || python != answer) {
                differ.push(format!("{case}\n  rust: {status} {answer}"));
            }
        }
        assert!(differ.is_empty(), "{}", differ.join("\n"));
    }

    #[test]
    fn a_date_is_written_as_an_http_header_writes_it() {
        assert_eq!(http_date(0), "Thu, 01 Jan 1970 00:00:00 GMT");
        assert_eq!(http_date(1_797_330_858), "Tue, 15 Dec 2026 10:34:18 GMT");
    }

    #[test]
    fn a_network_holds_the_addresses_its_prefix_names() {
        let at = |text: &str| text.parse::<std::net::IpAddr>().expect("an address");
        assert!(in_network(at("10.1.2.3"), "10.0.0.0/8"));
        assert!(
            in_network(at("10.1.2.3"), "10.1.2.9/24"),
            "host bits allowed"
        );
        assert!(!in_network(at("11.1.2.3"), "10.0.0.0/8"));
        assert!(in_network(at("::1"), "::1"));
        assert!(!in_network(at("::1"), "127.0.0.1"));
        assert!(in_network(at("192.0.2.1"), "0.0.0.0/0"));
        assert!(!in_network(at("192.0.2.1"), "192.0.2.0/33"));
    }
}
