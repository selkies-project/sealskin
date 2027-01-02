// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A session's own pages and what the proxy asks before passing its requests on.
//!
//! The first page of a session exchanges its one-time access token for the session's cookie and
//! settles the origin the session is served from: its own (`<session id>.<domain>`) where the
//! browser reaches one, the web app's otherwise, where a web sign-in's session is served by this
//! node's copy of its web client and never by its container. `/internal/*` answers Caddy's
//! `forward_auth`, whose sub-requests alone carry the proxy's secret.

use axum::Router;
use axum::extract::{Path as Param, Query, Request, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{any, get};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use serde_json::{Map, Value};

use super::super::credentials::cookie;
use super::super::{HttpError, Shared, header_text};
use super::save_sessions;
use crate::provider::host_port;
use crate::running::is_uuid;

/// What a web sign-in's session answers, with session isolation, anywhere but its own origin.
const OWN_ORIGIN_NEEDED: &str = "A session of a web sign-in opens on an origin apart from the web app: <session id>.<domain>, which needs wildcard DNS and a certificate for it, or the one name of SEALSKIN_SESSION_HOST, which does not. The browser reached this server on neither (see SEALSKIN_SESSION_DOMAIN and SEALSKIN_SESSION_ISOLATION).";
/// What a session answers on the web app's origin, or the one sessions share, with no copy of its
/// web client.
const WEB_CLIENT_NEEDED: &str = "A session of a web sign-in on the web app's origin, or on the name sessions share, is served by the server's copy of the application's web client, which this server could not export from the image (see SEALSKIN_WEB_CLIENT_PATH).";
/// What a session its container serves on the web app's origin answers a signed-in browser.
const SIGNED_IN_VISITOR: &str = "This session's page is served by its own container, so it does not open in a browser signed in to this server on the web: open it in a private window or another browser profile.";
/// The page a stopped session's tab loads next, which closes the tab.
const STOPPED_PAGE: [&str; 2] = [
    "<!doctype html><meta charset=\"utf-8\"><title>SealSkin</title><p>",
    "</p><script>close()</script>",
];

pub(super) fn routes() -> Router<Shared> {
    Router::new()
        .route("/internal/route/{session_id}", get(route))
        .route(
            "/internal/resolve_session/{session_id}",
            get(resolve_session),
        )
        .route("/{session_id}/manifest.json", any(manifest))
        .route("/{session_id}/icon.png", any(icon))
        .route("/{session_id}/icon-512.png", any(icon))
        .route("/{session_id}/favicon.ico", any(icon))
        .route("/{session_id}/", any(first_page))
}

/// A session path a UUID names, lowered, and a `GET`: other paths are no route's, as Starlette's
/// `uuid` convertor matches none of them, and other methods are refused with the route's.
async fn session_route(session_id: &str, request: Request) -> Result<String, Response> {
    if !is_uuid(session_id) {
        return Err(super::super::not_found(request).await);
    }
    if request.method() != Method::GET {
        let mut refused =
            HttpError::new(StatusCode::METHOD_NOT_ALLOWED, "Method Not Allowed").into_response();
        refused
            .headers_mut()
            .insert(header::ALLOW, HeaderValue::from_static("GET"));
        return Err(refused);
    }
    Ok(session_id.to_lowercase())
}

/// The parts of a request [`super::super::not_found`] reads.
fn clone_head(request: &Request) -> Request {
    let mut copy = Request::new(axum::body::Body::empty());
    *copy.method_mut() = request.method().clone();
    *copy.uri_mut() = request.uri().clone();
    *copy.headers_mut() = request.headers().clone();
    *copy.extensions_mut() = request.extensions().clone();
    copy
}

/// Whether two tokens are both given and equal, compared in constant time.
pub(in crate::api) fn token_matches(given: Option<&str>, expected: Option<&str>) -> bool {
    match (given, expected) {
        (Some(given), Some(expected)) if !given.is_empty() && !expected.is_empty() => {
            aws_lc_rs::constant_time::verify_slices_are_equal(given.as_bytes(), expected.as_bytes())
                .is_ok()
        }
        _ => false,
    }
}

/// Whether a request came on the one name sessions share, of `session_host`.
fn on_session_host(app: &Shared, headers: &HeaderMap) -> bool {
    let host = header_text(headers, "host").unwrap_or_default();
    let name = host.split(':').next().unwrap_or_default();
    app.settings
        .session_host()
        .is_some_and(|shared| name.eq_ignore_ascii_case(&shared))
}

/// Whether a request reached a session on an origin apart from the web app's: the session's own,
/// whose name starts with its id, or the one sessions share.
pub(in crate::api) fn on_session_origin(
    app: &Shared,
    headers: &HeaderMap,
    session_id: &str,
) -> bool {
    header_text(headers, "host")
        .unwrap_or_default()
        .split('.')
        .next()
        .unwrap_or_default()
        .eq_ignore_ascii_case(session_id)
        || on_session_host(app, headers)
}

fn session(app: &Shared, session_id: &str) -> Option<Map<String, Value>> {
    app.sessions
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(session_id)
        .and_then(Value::as_object)
        .cloned()
}

fn text<'a>(data: &'a Map<String, Value>, name: &str) -> Option<&'a str> {
    data.get(name).and_then(Value::as_str)
}

/// The stored copy of a collaboration token a client gave: the controller's or a viewer's.
fn known_collab_token(data: &Map<String, Value>, token: Option<&str>) -> Option<String> {
    token.filter(|token| !token.is_empty())?;
    let viewers = data
        .get("viewers")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|viewer| viewer.get("token").and_then(Value::as_str));
    std::iter::once(text(data, "controller_token"))
        .chain(viewers)
        .find(|candidate| token_matches(token, *candidate))
        .flatten()
        .map(str::to_owned)
}

/// Refuse whoever holds a session's token, its owner's or a guest's, while the owner may not use
/// what runs in their name. The session itself runs on.
pub(in crate::api) fn owner_may_use(
    app: &Shared,
    data: &Map<String, Value>,
) -> Result<(), HttpError> {
    let shut_out = text(data, "username").is_some_and(|owner| {
        app.users
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .shut_out(owner)
    });
    if shut_out {
        return Err(HttpError::new(
            StatusCode::FORBIDDEN,
            "The user this session belongs to is inactive.",
        ));
    }
    Ok(())
}

/// A running session the request's cookie lets its page in to.
fn session_of_request(
    app: &Shared,
    session_id: &str,
    headers: &HeaderMap,
) -> Result<Map<String, Value>, HttpError> {
    let data = session(app, session_id)
        .ok_or_else(|| HttpError::new(StatusCode::NOT_FOUND, "Session not found."))?;
    let token = cookie(
        headers,
        &format!("{}_{session_id}", app.settings.session_cookie_name),
    );
    let collab = cookie(headers, &format!("collab_token_{session_id}"));
    if !token_matches(token, text(&data, "access_token"))
        && known_collab_token(&data, collab).is_none()
    {
        return Err(HttpError::new(
            StatusCode::FORBIDDEN,
            "Forbidden: Invalid session or token.",
        ));
    }
    owner_may_use(app, &data)?;
    Ok(data)
}

async fn installed_of(
    app: &Shared,
    data: &Map<String, Value>,
) -> Result<Map<String, Value>, HttpError> {
    let app_id = text(data, "provider_app_id").unwrap_or_default();
    app.catalog
        .read()
        .await
        .app(app_id)
        .cloned()
        .ok_or_else(|| HttpError::new(StatusCode::NOT_FOUND, "Application not found."))
}

/// `GET /{session_id}/manifest.json`: the session's application with the options it runs with.
async fn manifest(
    State(app): State<Shared>,
    Param(session_id): Param<String>,
    request: Request,
) -> Response {
    let session_id = match session_route(&session_id, clone_head(&request)).await {
        Ok(session_id) => session_id,
        Err(refused) => return refused,
    };
    let headers = request.headers().clone();
    let answered = async {
        let data = session_of_request(&app, &session_id, &headers)?;
        let installed = installed_of(&app, &data).await?;
        let wayland = data
            .get("wayland_mode")
            .is_none_or(|mode| crate::users::truthy(Some(mode)));
        let field = |name: &str| text(&data, name).unwrap_or_default().to_owned();
        let options = vec![
            ("home".to_owned(), field("home_name")),
            ("gpu".to_owned(), field("selected_gpu")),
            (
                "room".to_owned(),
                if crate::users::truthy(data.get("is_collaboration")) {
                    "1"
                } else {
                    ""
                }
                .to_owned(),
            ),
            ("lang".to_owned(), field("language")),
            (
                "wayland".to_owned(),
                if wayland { "" } else { "0" }.to_owned(),
            ),
        ];
        Ok::<_, HttpError>(super::super::entry::manifest_for(
            &installed,
            &options,
            &format!("/{session_id}/icon.png"),
        ))
    }
    .await;
    answered.unwrap_or_else(IntoResponse::into_response)
}

/// `GET /{session_id}/icon.png` and its other names: the session's application's icon.
async fn icon(
    State(app): State<Shared>,
    Param(session_id): Param<String>,
    request: Request,
) -> Response {
    let session_id = match session_route(&session_id, clone_head(&request)).await {
        Ok(session_id) => session_id,
        Err(refused) => return refused,
    };
    let headers = request.headers().clone();
    let answered = async {
        let data = session_of_request(&app, &session_id, &headers)?;
        let installed = installed_of(&app, &data).await?;
        super::super::entry::icon_response(&app, &installed, &headers)
    }
    .await;
    answered.unwrap_or_else(IntoResponse::into_response)
}

/// Python's `urlencode` of a query's pairs.
fn urlencode(pairs: &[(String, String)]) -> String {
    url::form_urlencoded::Serializer::new(String::new())
        .extend_pairs(pairs)
        .finish()
}

/// `GET /{session_id}/`: the one-time access token exchanged for the session's cookie, and a
/// redirect to the session's own page.
async fn first_page(
    State(app): State<Shared>,
    Param(session_id): Param<String>,
    Query(pairs): Query<Vec<(String, String)>>,
    request: Request,
) -> Response {
    let session_id = match session_route(&session_id, clone_head(&request)).await {
        Ok(session_id) => session_id,
        Err(refused) => return refused,
    };
    let headers = request.headers().clone();
    exchange(&app, &session_id, &pairs, &headers)
        .await
        .unwrap_or_else(IntoResponse::into_response)
}

async fn exchange(
    app: &Shared,
    session_id: &str,
    pairs: &[(String, String)],
    headers: &HeaderMap,
) -> Result<Response, HttpError> {
    let query = |name: &str| {
        pairs
            .iter()
            .rev()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
    };
    let invalid = || {
        HttpError::new(
            StatusCode::FORBIDDEN,
            "Forbidden: Invalid session or token.",
        )
    };
    let data = session(app, session_id).ok_or_else(invalid)?;
    if !token_matches(query("access_token"), text(&data, "access_token")) {
        return Err(invalid());
    }
    owner_may_use(app, &data)?;
    let token = text(&data, "access_token").unwrap_or_default().to_owned();
    let own_origin = on_session_origin(app, headers, session_id);
    let truthy = |name: &str| crate::users::truthy(data.get(name));
    // A page its container serves would run beside the other sessions' on the name they share.
    if on_session_host(app, headers) && !truthy("web_root") {
        return Err(HttpError::new(StatusCode::FORBIDDEN, WEB_CLIENT_NEEDED));
    }
    if truthy("native") && !own_origin {
        if app.settings.session_isolation {
            return Err(HttpError::new(StatusCode::FORBIDDEN, OWN_ORIGIN_NEEDED));
        }
        if !truthy("web_root") {
            return Err(HttpError::new(StatusCode::FORBIDDEN, WEB_CLIENT_NEEDED));
        }
    }
    let mut kept_origin = data
        .get("own_origin")
        .map(|origin| crate::users::truthy(Some(origin)));
    if kept_origin.is_none() && !(own_origin && truthy("is_collaboration")) {
        if let Some(record) = app
            .sessions
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get_mut(session_id)
            .and_then(Value::as_object_mut)
        {
            record.insert("own_origin".into(), Value::Bool(own_origin));
        }
        save_sessions(app).await;
        kept_origin = Some(own_origin);
    }
    if kept_origin.unwrap_or(false) != own_origin {
        return Err(HttpError::new(
            StatusCode::FORBIDDEN,
            "Forbidden: the session is served from another origin.",
        ));
    }
    let kept: Vec<(String, String)> = pairs
        .iter()
        .filter(|(key, _)| key != "access_token")
        .cloned()
        .collect();
    let kept = urlencode(&kept);
    let location = format!(
        "/{session_id}/{}",
        if kept.is_empty() {
            String::new()
        } else {
            format!("?{kept}")
        }
    );
    let embedded = query("embedded") == Some("true");
    let same_site = if embedded { "none" } else { "lax" };
    log::info!(
        "[{session_id}] Initial auth successful on the {} origin. Setting session cookie (SameSite={same_site}) and redirecting.",
        if own_origin {
            "session's own"
        } else {
            "shared"
        }
    );
    let mut response = StatusCode::SEE_OTHER.into_response();
    let headers = response.headers_mut();
    if let Ok(value) = HeaderValue::from_str(&location) {
        headers.insert(header::LOCATION, value);
    }
    let cookie = format!(
        "{}_{session_id}={token}; HttpOnly; Path=/{session_id}; SameSite={same_site}; Secure",
        app.settings.session_cookie_name
    );
    if let Ok(value) = HeaderValue::from_str(&cookie) {
        headers.append(header::SET_COOKIE, value);
    }
    if truthy("is_collaboration")
        && let Some(collab) = known_collab_token(&data, query("token"))
    {
        let cookie = format!(
            "collab_token_{session_id}={collab}; HttpOnly; Path=/{session_id}; SameSite=none; Secure"
        );
        if let Ok(value) = HeaderValue::from_str(&cookie) {
            headers.append(header::SET_COOKIE, value);
        }
    }
    Ok(response)
}

/// Refuse a request that did not come through this node's proxy.
fn through_proxy(app: &Shared, headers: &HeaderMap) -> Result<(), HttpError> {
    if app.via_proxy(header_text(headers, "x-sealskin-secret")) {
        Ok(())
    } else {
        Err(HttpError::new(StatusCode::FORBIDDEN, "Forbidden."))
    }
}

/// The peer listener of the node that runs a session this one does not. Only a frontend proxies
/// to another node, and never a request that came over the peer listener itself, so none is
/// passed on twice.
///
/// # Errors
///
/// 503 while the node that runs the session is away: the session is not over, and its tab waits
/// rather than close itself.
async fn peer_upstream(
    app: &Shared,
    headers: &HeaderMap,
    session_id: &str,
) -> Result<Option<String>, HttpError> {
    let cluster = &app.cluster;
    if session(app, session_id).is_some()
        || crate::cluster::peer::on_peer_listener(app, headers)
        || !cluster.is_clustered()
        || !crate::cluster::roles(&app.settings).contains(&"frontend".to_owned())
    {
        return Ok(None);
    }
    let found = super::super::cluster::find_session(app, session_id).await;
    let Some(node_id) = found.filter(|node_id| *node_id != cluster.node_id) else {
        return Ok(None);
    };
    let node = cluster.node(&node_id).unwrap_or_default();
    if !cluster.is_approved(Some(&node_id)) || !cluster.is_alive(&node_id) {
        let name = text(&node, "name").unwrap_or(&node_id);
        return Err(HttpError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            &format!("Node '{name}', which runs this session, is not answering."),
        ));
    }
    Ok(text(&node, "address").map(str::to_owned))
}

/// An answer that has the proxy pass the request on to the node at `upstream`.
fn to_peer(upstream: &str) -> Response {
    let mut response = StatusCode::OK.into_response();
    if let Ok(value) = HeaderValue::from_str(upstream) {
        response.headers_mut().insert("x-upstream-peer", value);
    }
    response
}

/// `GET /internal/route/{session_id}`: whether another node runs a session, and where.
async fn route(
    State(app): State<Shared>,
    Param(session_id): Param<String>,
    headers: HeaderMap,
) -> Result<Response, HttpError> {
    through_proxy(&app, &headers)?;
    let upstream = peer_upstream(&app, &headers, &session_id.to_lowercase()).await?;
    Ok(upstream.map_or_else(|| StatusCode::OK.into_response(), |peer| to_peer(&peer)))
}

/// The UI's line for a stopped session, in the first language the browser accepts that the UI
/// carries, from the UI's language modules.
fn stopped_page(app: &Shared, accept_language: &str) -> Response {
    let directory = std::path::Path::new(&app.settings.ui_path).join("i18n");
    let catalogs: std::collections::HashMap<String, std::path::PathBuf> =
        std::fs::read_dir(&directory)
            .into_iter()
            .flatten()
            .filter_map(Result::ok)
            .filter_map(|entry| {
                let name = entry.file_name().into_string().ok()?;
                name.ends_with(".js").then(|| {
                    (
                        name.split('.').next().unwrap_or_default().to_owned(),
                        entry.path(),
                    )
                })
            })
            .collect();
    let wanted = accept_language.split(',').map(|tag| {
        tag.split(';')
            .next()
            .unwrap_or_default()
            .trim()
            .split('-')
            .next()
            .unwrap_or_default()
            .to_lowercase()
    });
    let mut line = String::new();
    for language in wanted.chain(std::iter::once("en".to_owned())) {
        let Some(path) = catalogs.get(&language) else {
            continue;
        };
        let Ok(module) = std::fs::read_to_string(path) else {
            continue;
        };
        let module = module.trim();
        let Some(document) = module
            .strip_prefix("export default ")
            .and_then(|rest| rest.strip_suffix(';'))
        else {
            continue;
        };
        if let Some(found) = serde_json::from_str::<Value>(document)
            .ok()
            .and_then(|catalog| {
                catalog["options"]["status"]["sessionStopped"]
                    .as_str()
                    .map(str::to_owned)
            })
        {
            line = found;
            break;
        }
    }
    let page = format!(
        "{}{}{}",
        STOPPED_PAGE[0],
        super::html_escape(&line),
        STOPPED_PAGE[1]
    );
    let mut response = (StatusCode::NOT_FOUND, page).into_response();
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/html; charset=utf-8"),
    );
    response
}

/// Whether a request carries a web sign-in: its cookie, or the header a reverse proxy signs users
/// in with.
fn web_signed_in(app: &Shared, headers: &HeaderMap) -> bool {
    let proxy_header = app.settings.proxy_auth_user_header.trim();
    cookie(headers, crate::sso::SESSION_COOKIE).is_some_and(|value| !value.is_empty())
        || (!proxy_header.is_empty()
            && header_text(headers, proxy_header).is_some_and(|value| !value.trim().is_empty()))
}

/// `GET /internal/resolve_session/{session_id}`: a proxied request authorized, with where the
/// proxy sends it.
async fn resolve_session(
    State(app): State<Shared>,
    Param(session_id): Param<String>,
    Query(pairs): Query<Vec<(String, String)>>,
    headers: HeaderMap,
) -> Result<Response, HttpError> {
    through_proxy(&app, &headers)?;
    let query = |name: &str| {
        pairs
            .iter()
            .rev()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
            .filter(|value| !value.is_empty())
    };
    let token = query("access_token").or_else(|| {
        cookie(
            &headers,
            &format!("{}_{session_id}", app.settings.session_cookie_name),
        )
    });
    let collab = query("token").or_else(|| cookie(&headers, &format!("collab_token_{session_id}")));
    let Some(data) = session(&app, &session_id) else {
        // The node that runs it authorizes the request itself.
        if let Some(peer) = peer_upstream(&app, &headers, &session_id).await? {
            return Ok(to_peer(&peer));
        }
        if header_text(&headers, "sec-fetch-dest") == Some("document") {
            return Ok(stopped_page(
                &app,
                header_text(&headers, "accept-language").unwrap_or_default(),
            ));
        }
        return Err(HttpError::new(StatusCode::NOT_FOUND, "Session not found."));
    };
    let truthy = |name: &str| crate::users::truthy(data.get(name));
    let standard = token_matches(token, text(&data, "access_token"));
    let collaborator = truthy("is_collaboration") && known_collab_token(&data, collab).is_some();
    if !(standard || collaborator) {
        return Err(HttpError::new(
            StatusCode::FORBIDDEN,
            "Forbidden: Invalid session or token.",
        ));
    }
    owner_may_use(&app, &data)?;
    let web_root = text(&data, "web_root")
        .filter(|root| !root.is_empty() && std::path::Path::new(root).join("index.html").is_file());
    // Without the server's copy of the web client, every request goes to the container. A page tries
    // what answers 503 again; a socket its container refuses it gives up.
    let guest = collab.filter(|_| !standard);
    if let Some(guest) = guest
        && (web_root.is_none() || headers.contains_key("sec-websocket-version"))
        && !super::super::cluster::streams(&app, &session_id, guest).await
    {
        return Err(HttpError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "The stream opens once the room was joined.",
        ));
    }
    app.running.opened(&session_id);
    let own_origin = on_session_origin(&app, &headers, &session_id);
    if truthy("own_origin") != own_origin {
        return Err(HttpError::new(
            StatusCode::FORBIDDEN,
            "Forbidden: the session is served from another origin.",
        ));
    }
    let mut response = StatusCode::OK.into_response();
    let upstream = host_port(
        text(&data, "ip").unwrap_or_default(),
        data.get("port").unwrap_or(&Value::Null),
    );
    if let Some(web_root) = web_root {
        if let Ok(value) = HeaderValue::from_str(web_root) {
            response.headers_mut().insert("x-web-root", value);
        }
    } else if on_session_host(&app, &headers) {
        return Err(HttpError::new(StatusCode::FORBIDDEN, WEB_CLIENT_NEEDED));
    } else if !own_origin {
        // The container would serve its own pages on the web app's origin, where a web sign-in is ambient.
        if truthy("native") {
            return Err(HttpError::new(StatusCode::FORBIDDEN, WEB_CLIENT_NEEDED));
        }
        if web_signed_in(&app, &headers) {
            return Err(HttpError::new(StatusCode::FORBIDDEN, SIGNED_IN_VISITOR));
        }
    }
    // Who is not in the room is told neither where the container is nor its login: the proxy then
    // serves the web client's own files, and nothing of the container's.
    if guest.is_some_and(|guest| !super::super::cluster::has_stream(&app, &session_id, guest)) {
        return Ok(response);
    }
    if let Ok(value) = HeaderValue::from_str(&upstream) {
        response.headers_mut().insert("x-upstream-host", value);
    }
    if data.contains_key("custom_user") && data.contains_key("password") {
        let credential = |name: &str| {
            data.get(name)
                .map(|value| {
                    value
                        .as_str()
                        .map_or_else(|| value.to_string(), str::to_owned)
                })
                .unwrap_or_default()
        };
        let auth = STANDARD.encode(format!(
            "{}:{}",
            credential("custom_user"),
            credential("password")
        ));
        if let Ok(value) = HeaderValue::from_str(&format!("Basic {auth}")) {
            response.headers_mut().insert("x-upstream-auth", value);
        }
    }
    Ok(response)
}
