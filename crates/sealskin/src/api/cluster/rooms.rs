// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The room page and the room socket, as the Python server's `collaboration` serves them.
//!
//! The page lets a visitor in as the controller (the session's access token or the controller's
//! room token), as a viewer by its own token, or as a new participant or read-only viewer by an
//! invite, who is given a token of its own and sent on. The socket relays chat and control
//! messages between participants and hands out gamepads, the mouse and keyboard, and the
//! speaker's floor; each change of the token table is pushed to the session's containers. A
//! socket's messages are handled in order; one that is no JSON object ends it, closed with no
//! close frame, as the Python server's handler ending on the exception leaves it.

use std::sync::atomic::{AtomicU8, Ordering};
use std::time::Duration;

use axum::body::Bytes;
use axum::extract::{Path as Param, Query, Request, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use futures_util::{SinkExt as _, StreamExt as _};
use hyper_util::rt::TokioIo;
use serde_json::{Map, Value, json};
use tokio_websockets::{CloseCode, Limits, Message, ServerBuilder};

use super::super::{HttpError, Shared};
use crate::collaboration::{
    self, Connection, Out, action_allowed, gamepads_text, held_slots, rules_of, slot_value,
    valid_slot,
};
use crate::running::is_uuid;
use crate::users::truthy;

/// What a web sign-in's room answers away from its own origin.
const OWN_ORIGIN_NEEDED: &str = "A session of a web sign-in opens on an origin apart from the web app: <session id>.<domain>, which needs wildcard DNS and a certificate for it, or the one name of SEALSKIN_SESSION_HOST, which does not. The browser reached this server on neither (see SEALSKIN_SESSION_DOMAIN and SEALSKIN_SESSION_ISOLATION).";

fn now_ms() -> i64 {
    (crate::cluster::now() * 1000.0) as i64
}

fn session(app: &Shared, session_id: &str) -> Option<Map<String, Value>> {
    app.sessions
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(session_id)
        .and_then(Value::as_object)
        .cloned()
}

/// Change a session's record where it is kept; false where it is gone.
fn change(app: &Shared, session_id: &str, edit: impl FnOnce(&mut Map<String, Value>)) -> bool {
    let mut sessions = app
        .sessions
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    match sessions.get_mut(session_id).and_then(Value::as_object_mut) {
        Some(record) => {
            edit(record);
            true
        }
        None => false,
    }
}

fn text<'a>(data: &'a Map<String, Value>, name: &str) -> Option<&'a str> {
    data.get(name).and_then(Value::as_str)
}

/// After how long each a table that a container did not take is pushed again, until one is taken.
const PUSH_AGAIN: [u64; 6] = [1, 2, 5, 10, 20, 40];

/// Push the current token table to every container of a session, and whether each took it. One
/// that was not taken is pushed again for a while, since the table before it may give the stream
/// to somebody who has it no more.
pub(super) async fn broadcast_token_state(app: &Shared, session_id: &str) -> bool {
    let taken = push_in_turn(app, session_id).await;
    if !taken {
        let pushes = app.rooms.pushes(session_id);
        if !pushes.again.swap(true, Ordering::SeqCst) {
            let (app, session_id) = (app.clone(), session_id.to_owned());
            tokio::spawn(async move {
                for seconds in PUSH_AGAIN {
                    tokio::time::sleep(Duration::from_secs(seconds)).await;
                    // Let go of before the push, so that one that fails meanwhile is not left out.
                    pushes.again.store(false, Ordering::SeqCst);
                    if push_in_turn(&app, &session_id).await
                        || pushes.again.swap(true, Ordering::SeqCst)
                    {
                        return;
                    }
                }
                pushes.again.store(false, Ordering::SeqCst);
                log::warn!("[{session_id}] A container of the room does not take its tokens.");
            });
        }
    }
    taken
}

/// One push follows the other, so that none puts an older table back over a newer one; those
/// asked for meanwhile are answered by one.
async fn push_in_turn(app: &Shared, session_id: &str) -> bool {
    if session(app, session_id).is_none() {
        return true;
    }
    let pushes = app.rooms.pushes(session_id);
    let asked = pushes.asked.fetch_add(1, Ordering::SeqCst) + 1;
    let mut done = pushes.done.lock().await;
    if done.answered < asked {
        let answered = pushes.asked.load(Ordering::SeqCst);
        let (taken, shown) = push_tokens(app, session_id).await;
        *done = collaboration::Pushed {
            answered,
            taken,
            shown,
        };
    }
    done.taken
}

/// One push of the token table: to each container's own control plane first, then the one on port
/// 8083, the one that took the last push before both. All are asked at once, so that none that is silent
/// holds up the others. Whether every one took it, and whether the one shown did.
async fn push_tokens(app: &Shared, session_id: &str) -> (bool, bool) {
    let Some(data) = session(app, session_id) else {
        return (true, true);
    };
    let tokens = collaboration::initial_tokens(&data);
    let mut targets: Vec<(String, Value)> = Vec::new();
    let mut add = |entry: &Map<String, Value>| {
        if let Some(ip) = text(entry, "ip").filter(|ip| !ip.is_empty()) {
            let port = entry.get("port").cloned().unwrap_or(Value::Null);
            match targets.iter_mut().find(|(held, _)| held == ip) {
                Some(target) => target.1 = port,
                None => targets.push((ip.to_owned(), port)),
            }
        }
    };
    add(&data);
    for entry in data
        .get("container_registry")
        .and_then(Value::as_object)
        .into_iter()
        .flat_map(|registry| registry.values())
        .filter_map(Value::as_object)
    {
        add(entry);
    }
    let master = text(&data, "master_token").unwrap_or_default();
    let bearer = vec![("Authorization", format!("Bearer {master}"))];
    let mut stacked = vec![("Selkies-Authorization", format!("Bearer {master}"))];
    if let (Some(user), Some(password)) = (
        text(&data, "custom_user").filter(|user| !user.is_empty()),
        text(&data, "password").filter(|password| !password.is_empty()),
    ) {
        use base64::Engine as _;
        let encoded =
            base64::engine::general_purpose::STANDARD.encode(format!("{user}:{password}"));
        stacked.push(("Authorization", format!("Basic {encoded}")));
    }
    let asked = targets.into_iter().map(async |(ip, port)| {
        let mut urls = Vec::new();
        if truthy(Some(&port)) {
            urls.push(format!(
                "http://{}/{session_id}/api/tokens",
                crate::provider::host_port(&ip, &port)
            ));
        }
        urls.push(format!(
            "http://{}/tokens",
            crate::provider::host_port(&ip, &json!(8083))
        ));
        let cached = app
            .rooms
            .endpoints
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&ip)
            .cloned();
        if let Some(cached) = cached
            && let Some(at) = urls.iter().position(|url| *url == cached)
        {
            let url = urls.remove(at);
            urls.insert(0, url);
        }
        for url in urls {
            let headers = if url.ends_with("/api/tokens") {
                &stacked
            } else {
                &bearer
            };
            let pushed =
                crate::provider::post_json(&url, headers, &tokens, Duration::from_secs(1)).await;
            if pushed.is_ok_and(|status| (200..300).contains(&status)) {
                app.rooms
                    .endpoints
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .insert(ip.clone(), url);
                return (ip, true);
            }
        }
        (ip, false)
    });
    let taken = futures_util::future::join_all(asked).await;
    let active = text(&data, "ip").unwrap_or_default();
    (
        taken.iter().all(|(_, taken)| *taken),
        taken.iter().all(|(ip, taken)| *taken || ip != active),
    )
}

/// Tell every participant that the session ended, and drop the room.
pub(in crate::api) fn notify_session_ended(app: &Shared, session_id: &str) {
    app.rooms.drop_session(session_id);
    if app.rooms.held().contains_key(session_id) {
        log::info!("[{session_id}] Broadcasting session termination to room.");
        app.rooms
            .broadcast(session_id, &json!({ "type": "session_ended" }));
        app.rooms.drop_room(session_id);
    }
}

/// Relative asset references of the room template, made absolute: under `/ui/room/` on a session's
/// origin, which serves the UI's files and no lane of the apps, and under `/companion/ui/room/` on
/// the web app's, where a reverse proxy in front may guard the rest.
fn absolutize_room_assets(page: &str, on_session_origin: bool) -> String {
    static ASSET: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r#"(?P<attr>\b(?:src|href))="(?P<url>[^"]+)""#).expect("a pattern")
    });
    let lane = if on_session_origin { "" } else { "/companion" };
    ASSET
        .replace_all(page, |found: &regex::Captures<'_>| {
            let url = &found["url"];
            let kept = [
                "/", "http://", "https://", "data:", "about:", "#", "{{", "ws",
            ];
            if kept.iter().any(|prefix| url.starts_with(prefix)) {
                return found[0].to_owned();
            }
            let joined = crate::fsutil::normpath(&format!("{lane}/ui/room/{url}"));
            format!("{}=\"{joined}\"", &found["attr"])
        })
        .into_owned()
}

fn urlencode(pairs: &[(&str, &str)]) -> String {
    url::form_urlencoded::Serializer::new(String::new())
        .extend_pairs(pairs)
        .finish()
}

/// A cookie as Starlette's `set_cookie` writes it for a room: HTTP only, secure, on the session's
/// path.
fn cookie(name: &str, value: &str, session_id: &str, same_site: &str) -> HeaderValue {
    HeaderValue::from_str(&format!(
        "{name}={value}; HttpOnly; Path=/{session_id}; SameSite={same_site}; Secure"
    ))
    .unwrap_or_else(|_| HeaderValue::from_static(""))
}

fn html(status: StatusCode, content: String) -> Response {
    (
        status,
        [(
            header::CONTENT_TYPE,
            HeaderValue::from_static("text/html; charset=utf-8"),
        )],
        content,
    )
        .into_response()
}

/// A room path a UUID names, and a `GET`: other paths are no route's, other methods refused.
async fn room_route(session_id: &str, request: Request) -> Result<String, Response> {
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

/// `GET /room/{session_id}`: the room page, or the redirect of a viewer an invite just made.
pub(super) async fn room_page(
    State(app): State<Shared>,
    Param(session_id): Param<String>,
    Query(pairs): Query<Vec<(String, String)>>,
    request: Request,
) -> Response {
    let headers = request.headers().clone();
    let session_id = match room_route(&session_id, request).await {
        Ok(session_id) => session_id,
        Err(refused) => return refused,
    };
    page(&app, &session_id, &pairs, &headers)
        .await
        .unwrap_or_else(IntoResponse::into_response)
}

async fn page(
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
    let collab_token = query("token");
    let mut data = session(app, session_id)
        .filter(|data| truthy(data.get("is_collaboration")))
        .ok_or_else(|| HttpError::new(StatusCode::NOT_FOUND, "Collaboration room not found."))?;
    let on_own_origin = super::super::sessions::on_session_origin(app, headers, session_id);
    if app.settings.session_isolation && truthy(data.get("native")) && !on_own_origin {
        return Err(HttpError::new(StatusCode::FORBIDDEN, OWN_ORIGIN_NEEDED));
    }
    // An older server's invite is a participant's; a room kept without a read-only invite gets one.
    change(app, session_id, |record| {
        if record.contains_key("viewer_token")
            && !record.contains_key("participant_invite_token")
            && let Some(invite) = record.shift_remove("viewer_token")
        {
            record.insert("participant_invite_token".into(), invite);
        }
        if !record.contains_key("readonly_invite_token") {
            record.insert(
                "readonly_invite_token".into(),
                json!(crate::application_keys::token_urlsafe(16)),
            );
        }
        data.clone_from(record);
    });
    let matches = super::super::sessions::token_matches;
    let main_access_token = query("access_token")
        .or_else(|| super::super::credentials::cookie(headers, &app.settings.session_cookie_name));
    let by_session = matches(main_access_token, text(&data, "access_token"));
    let by_collab = matches(collab_token, text(&data, "controller_token"));
    let viewers: Vec<Map<String, Value>> = data
        .get("viewers")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|viewer| viewer.as_object().cloned())
        .collect();
    let viewer = viewers
        .iter()
        .find(|viewer| matches(collab_token, text(viewer, "token")));
    let rules = rules_of(&data);
    let new_participant = truthy(rules.get("participant_invites"))
        && matches(collab_token, text(&data, "participant_invite_token"));
    let new_readonly = truthy(rules.get("readonly_invites"))
        && matches(collab_token, text(&data, "readonly_invite_token"));
    if !(by_session || by_collab || viewer.is_some() || new_participant || new_readonly) {
        return Err(HttpError::new(
            StatusCode::UNAUTHORIZED,
            "Invalid or missing authentication token.",
        ));
    }
    super::super::sessions::owner_may_use(app, &data)?;
    let template = std::path::Path::new(&app.settings.ui_path).join("room/room.html");
    let read = template.clone();
    let Ok(mut content) = crate::fsutil::joined(tokio::task::spawn_blocking(move || {
        std::fs::read_to_string(read)
    }))
    .await
    else {
        log::error!(
            "Collaboration room template not found at {}",
            template.display()
        );
        return Err(HttpError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Room UI template is missing.",
        ));
    };
    let controller_token = text(&data, "controller_token")
        .unwrap_or_default()
        .to_owned();
    let (role, user_token, permission) = if by_session || by_collab {
        (
            "controller",
            controller_token.clone(),
            "participant".to_owned(),
        )
    } else if let Some(viewer) = viewer {
        let permission = text(viewer, "permission")
            .unwrap_or("participant")
            .to_owned();
        (
            "viewer",
            text(viewer, "token").unwrap_or_default().to_owned(),
            permission,
        )
    } else {
        if app.rooms.is_full(session_id, &rules, None) {
            return Ok(html(
                StatusCode::FORBIDDEN,
                "<h1>This collaboration room is full.</h1>".into(),
            ));
        }
        let permission = if new_participant {
            "participant"
        } else {
            "readonly"
        };
        let new_token = crate::application_keys::token_urlsafe(16);
        let number: [u8; 2] = aws_lc_rs::rand::generate(&aws_lc_rs::rand::SystemRandom::new())
            .expect("the system's random source")
            .expose();
        let username = format!("User-{}", 100 + u16::from_le_bytes(number) % 900);
        let mut streamed = false;
        let joined = change(app, session_id, |record| {
            let viewers = record.entry("viewers").or_insert_with(|| json!([]));
            if let Some(viewers) = viewers.as_array_mut() {
                // Looked up in the hold of the record, as `settle` does: nobody comes in between.
                let rooms = app.rooms.held();
                let here = |token: &str| {
                    rooms
                        .get(session_id)
                        .is_some_and(|room| room.viewers.contains_key(token))
                };
                streamed = forget_away(viewers, here, |token| app.rooms.kept(token));
                app.rooms.is_away(&new_token, false);
                viewers.push(json!({
                    "token": new_token, "slot": null, "mk_control": false,
                    "username": username, "permission": permission, "admitted": false,
                }));
            }
        });
        if !joined {
            return Err(HttpError::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Failed to register new viewer.",
            ));
        }
        if streamed {
            broadcast_token_state(app, session_id).await;
        }
        super::super::sessions::save_sessions(app).await;
        log::info!("[{session_id}] New viewer ({permission}) has a token of their own.");
        let location = format!("/room/{session_id}?{}", urlencode(&[("token", &new_token)]));
        let mut response = StatusCode::TEMPORARY_REDIRECT.into_response();
        if let Ok(location) = HeaderValue::from_str(&location) {
            response.headers_mut().insert(header::LOCATION, location);
        }
        return Ok(response);
    };
    let carried = urlencode(&[("token", &user_token)]);
    let iframe_src = format!("/{session_id}/?{carried}#{carried}");
    let mut client_data = json!({
        "sessionId": session_id,
        "userRole": role,
        "userToken": user_token,
        "userPermission": permission,
        "rules": rules,
    });
    let participant = role == "viewer" && permission == "participant";
    let join_url = |invite: &str| {
        format!(
            "/room/{session_id}?token={}",
            text(&data, invite).unwrap_or_default()
        )
    };
    if role == "controller" && truthy(rules.get("participant_invites")) {
        client_data["participantJoinUrl"] = json!(join_url("participant_invite_token"));
    }
    if truthy(rules.get("readonly_invites"))
        && (role == "controller" || (participant && truthy(rules.get("participants_share"))))
    {
        client_data["readonlyJoinUrl"] = json!(join_url("readonly_invite_token"));
    }
    content = absolutize_room_assets(&content, on_own_origin);
    content = content.replace("{{IFRAME_SRC}}", &crate::branding::html_escape(&iframe_src));
    content = content.replace(
        "<!-- CLIENT_DATA -->",
        &format!(
            "<script data-collab=\"{}\">window.COLLAB_DATA = JSON.parse(document.currentScript.dataset.collab);</script>",
            crate::branding::html_escape(&crate::audit::python_dumps(&client_data, false))
        ),
    );
    let mut response = html(StatusCode::OK, content);
    if query("access_token").is_some_and(|token| !token.is_empty()) && by_session {
        log::info!("[{session_id}] Collab Room: setting unique session cookie.");
        let name = format!("{}_{session_id}", app.settings.session_cookie_name);
        let value = text(&data, "access_token").unwrap_or_default();
        response
            .headers_mut()
            .append(header::SET_COOKIE, cookie(&name, value, session_id, "lax"));
    }
    if !user_token.is_empty() {
        log::info!("[{session_id}] Collab Room: setting collab token cookie for iframe.");
        response.headers_mut().append(
            header::SET_COOKIE,
            cookie(
                &format!("collab_token_{session_id}"),
                &user_token,
                session_id,
                "none",
            ),
        );
    }
    Ok(response)
}

/// The guests a room keeps who are not in it. An invite makes one at each visit, and every state
/// of the room lists them.
const MOST_AWAY: usize = 100;
/// Those it keeps where more than [`MOST_AWAY`] came or left within minutes, who may yet come in.
const MOST_EXPECTED: usize = 1000;

/// Forget guests who are not in the room, past the most kept: first who is away for long, then who
/// never came in, and last who left it just now, of each the oldest; they may come in by an invite
/// again. Whether one of them still had the stream, which a push of the token table takes back.
fn forget_away(
    viewers: &mut Vec<Value>,
    here: impl Fn(&str) -> bool,
    kept: impl Fn(&str) -> collaboration::Kept,
) -> bool {
    use collaboration::Kept;
    let away = |viewer: &Value| match viewer.get("token").and_then(Value::as_str) {
        Some(token) if here(token) => None,
        Some(token) => Some(kept(token)),
        None => Some(Kept::Long),
    };
    let count = viewers
        .iter()
        .filter(|viewer| away(viewer).is_some())
        .count();
    let mut forgotten = 0;
    let mut streamed = false;
    for (kind, most) in [
        (Kept::Long, MOST_AWAY),
        (Kept::Expected, MOST_EXPECTED),
        (Kept::Left, MOST_EXPECTED),
    ] {
        viewers.retain(|viewer| {
            let goes = count - forgotten > most && away(viewer) == Some(kind);
            forgotten += usize::from(goes);
            streamed |= goes && may_stream(viewer);
            !goes
        });
    }
    streamed
}

/// Whether a viewer's record gives them the session's stream.
fn may_stream(viewer: &Value) -> bool {
    viewer
        .get("admitted")
        .is_none_or(|admitted| truthy(Some(admitted)))
}

/// RFC 6455's GUID, hashed after the client's key into `Sec-WebSocket-Accept`.
const ACCEPT_GUID: &[u8] = b"258EAFA5-E914-47DA-95CA-C5AB0DC85B11";

fn lists(headers: &HeaderMap, name: header::HeaderName, token: &str) -> bool {
    headers
        .get_all(name)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .any(|value| value.trim().eq_ignore_ascii_case(token))
}

/// A refusal of a socket before it is accepted: HTTP 403, as uvicorn answers a close then.
fn refused_socket() -> Response {
    (StatusCode::FORBIDDEN, "").into_response()
}

/// `/ws/room/{session_id}`: a participant's socket for the lifetime of the connection; an HTTP
/// request that asks for no socket is no route's.
pub(super) async fn room_socket(
    State(app): State<Shared>,
    Param(session_id): Param<String>,
    Query(pairs): Query<Vec<(String, String)>>,
    mut request: Request,
) -> Response {
    let headers = request.headers();
    if !lists(headers, header::UPGRADE, "websocket") {
        return super::super::not_found(request).await;
    }
    let key = headers.get(header::SEC_WEBSOCKET_KEY).cloned();
    let (true, true, Some(key)) = (
        lists(headers, header::CONNECTION, "upgrade"),
        headers
            .get(header::SEC_WEBSOCKET_VERSION)
            .is_some_and(|version| version == "13"),
        key,
    ) else {
        return (StatusCode::BAD_REQUEST, "").into_response();
    };
    if !is_uuid(&session_id) {
        return refused_socket();
    }
    let session_id = session_id.to_lowercase();
    let token = pairs
        .iter()
        .rev()
        .find(|(name, _)| name == "token")
        .map(|(_, value)| value.clone());
    let Some(data) = session(&app, &session_id).filter(|data| truthy(data.get("is_collaboration")))
    else {
        return refused_socket();
    };
    let matches = super::super::sessions::token_matches;
    let is_controller = matches(token.as_deref(), text(&data, "controller_token"));
    let is_viewer = data
        .get("viewers")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .any(|viewer| {
            matches(
                token.as_deref(),
                viewer.get("token").and_then(Value::as_str),
            )
        });
    let (Some(token), true) = (token, is_controller || is_viewer) else {
        return refused_socket();
    };
    if super::super::sessions::owner_may_use(&app, &data).is_err() {
        return refused_socket();
    }
    // Before the socket is accepted: the page then tries again, each time later.
    let allowances = app.rooms.allowances(&session_id, &token);
    if !allowed(&allowances).joins.take(1.0) {
        return (StatusCode::SERVICE_UNAVAILABLE, "").into_response();
    }
    let Some(on_upgrade) = request
        .extensions_mut()
        .remove::<hyper::upgrade::OnUpgrade>()
    else {
        return (StatusCode::UPGRADE_REQUIRED, "").into_response();
    };
    let accept = {
        use base64::Engine as _;
        let hashed = aws_lc_rs::digest::digest(
            &aws_lc_rs::digest::SHA1_FOR_LEGACY_USE_ONLY,
            &[key.as_bytes(), ACCEPT_GUID].concat(),
        );
        base64::engine::general_purpose::STANDARD.encode(hashed.as_ref())
    };
    tokio::spawn(async move {
        let Ok(upgraded) = on_upgrade.await else {
            return;
        };
        let socket = ServerBuilder::new()
            .limits(Limits::default().max_payload_len(Some(MESSAGE_MAX)))
            .serve(TokioIo::new(upgraded));
        serve(app, session_id, token, is_controller, socket, KEEPALIVE).await;
        // The websockets server's line, on uvicorn's logger, which the Python server lets
        // through at `DEBUG` alone.
        if log::max_level() >= log::LevelFilter::Debug {
            crate::log_as!("uvicorn.error", info, "connection closed");
        }
    });
    let mut response = StatusCode::SWITCHING_PROTOCOLS.into_response();
    let answer = response.headers_mut();
    answer.insert(header::CONNECTION, HeaderValue::from_static("upgrade"));
    answer.insert(header::UPGRADE, HeaderValue::from_static("websocket"));
    if let Ok(accept) = HeaderValue::from_str(&accept) {
        answer.insert(header::SEC_WEBSOCKET_ACCEPT, accept);
    }
    response
}

/// A participant's allowances, held.
fn allowed(
    allowances: &std::sync::Mutex<collaboration::Allowances>,
) -> std::sync::MutexGuard<'_, collaboration::Allowances> {
    allowances
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// How long a viewer who left a room without a limit keeps the stream, for a connection that was
/// lost for a moment to come back to.
const STREAM_GRACE: Duration = Duration::from_secs(60);

/// Take the stream back from a viewer who just left, and is not in the room again `after` so long.
fn lapse(app: &Shared, session_id: &str, token: &str, after: Duration) {
    let (app, session_id, token) = (app.clone(), session_id.to_owned(), token.to_owned());
    let id = app.rooms.leaves(&token);
    tokio::spawn(async move {
        tokio::time::sleep(after).await;
        if app.rooms.left_last(&token, id) {
            settle(&app, &session_id, &token).await;
        }
    });
}

/// Have the viewers of the rooms kept from before this start come back within [`STREAM_GRACE`], or
/// lose the stream.
pub(in crate::api) fn lapse_absent(app: &Shared) {
    lapse_all(app, STREAM_GRACE);
}

fn lapse_all(app: &Shared, after: Duration) {
    let sessions = app
        .sessions
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    for (session_id, data) in sessions.iter() {
        for viewer in data
            .get("viewers")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter(|viewer| may_stream(viewer))
        {
            if let Some(token) = viewer.get("token").and_then(Value::as_str) {
                lapse(app, session_id, token, after);
            }
        }
    }
}

/// How long the stream's socket of a viewer who is not in the room yet is held, as where a page
/// opens both again at once.
const JOINS_WITHIN: Duration = Duration::from_secs(3);

/// Whether a token has the session's stream: the controller's, and a viewer's while they are in the
/// room.
pub(in crate::api) fn has_stream(app: &Shared, session_id: &str, token: &str) -> bool {
    let matches = super::super::sessions::token_matches;
    session(app, session_id).is_some_and(|mut data| {
        matches(Some(token), text(&data, "controller_token"))
            || viewer_mut(&mut data, token).is_some_and(|viewer| may_stream(viewer))
    })
}

/// [`has_stream`], for a viewer once they joined within [`JOINS_WITHIN`] and the container was
/// told. The controller is in every table.
pub(in crate::api) async fn streams(app: &Shared, session_id: &str, token: &str) -> bool {
    let until = tokio::time::Instant::now() + JOINS_WITHIN;
    while !has_stream(app, session_id, token) {
        if tokio::time::Instant::now() >= until {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    if session(app, session_id).is_some_and(|data| text(&data, "controller_token") == Some(token)) {
        return true;
    }
    let pushes = app.rooms.pushes(session_id);
    let shown = pushes.done.lock().await.shown;
    // A container that has an older table would refuse the token for good.
    shown || {
        push_in_turn(app, session_id).await;
        pushes.done.lock().await.shown
    }
}

/// Give a viewer the session's stream where they are in the room, and take it back where they are
/// not. Looked up in the hold of the record, so that a leaving and a joining at once end as the
/// later one left it.
async fn settle(app: &Shared, session_id: &str, token: &str) {
    let mut changed = false;
    change(app, session_id, |record| {
        if let Some(viewer) = viewer_mut(record, token) {
            let here = app
                .rooms
                .held()
                .get(session_id)
                .is_some_and(|room| room.viewers.contains_key(token));
            if may_stream(viewer) != here {
                viewer["admitted"] = json!(here);
                changed = true;
            }
        }
    });
    if changed {
        broadcast_token_state(app, session_id).await;
        super::super::sessions::save_sessions(app).await;
    }
}

/// Tell the room the list of its people: at once, or in a moment where it was told often just now,
/// with all that changed until then.
fn broadcast_state(app: &Shared, session_id: &str) {
    let Some(data) = session(app, session_id) else {
        return;
    };
    let people = data
        .get("viewers")
        .and_then(Value::as_array)
        .map_or(0, Vec::len);
    let people = u32::try_from(people).unwrap_or(u32::MAX);
    match app.rooms.state_due(session_id, people) {
        None => {}
        Some(wait) if wait.is_zero() => app.rooms.broadcast_state(session_id, &data),
        Some(wait) => {
            let (app, session_id) = (app.clone(), session_id.to_owned());
            tokio::spawn(async move {
                tokio::time::sleep(wait).await;
                app.rooms.state_sent(&session_id);
                if let Some(data) = session(&app, &session_id) {
                    app.rooms.broadcast_state(&session_id, &data);
                }
            });
        }
    }
}

fn notice(app: &Shared, session_id: &str, kind: &str, message: &str) {
    app.rooms.broadcast(
        session_id,
        &json!({ "type": kind, "message": message, "timestamp": now_ms() }),
    );
}

/// The largest message a socket takes, read whole before anything of it is looked at: what a second
/// of a camera comes to many times over. A larger one ends the socket.
const MESSAGE_MAX: usize = 1024 * 1024;
/// The largest text acted on: a chat message repeats what it replies to, to everyone in the room.
const TEXT_MAX: usize = 64 * 1024;

/// How long a socket whose close the server sent waits for the client's.
const CLOSE_GRACE: std::time::Duration = std::time::Duration::from_secs(5);

/// Between two pings of a socket. They keep one that is quiet through a proxy that ends those
/// (nginx after 60 seconds), and find one whose client went without a word.
const KEEPALIVE: std::time::Duration = std::time::Duration::from_secs(20);

/// Nothing came of a socket's client since its last ping.
const SILENT: u8 = 0;
/// Something did.
const HEARD: u8 = 1;
/// A message of its is being handled, and nothing is read until that is done.
const BUSY: u8 = 2;

/// The writer of one socket: what [`Out`] sends, and a ping `every` so long, until the sender is
/// gone or a close is sent; whether the client is gone instead, which `client` tells by the next
/// ping, or a message that does not leave within two.
async fn write<S>(
    mut sink: S,
    mut outgoing: collaboration::Inbox,
    client: std::sync::Arc<AtomicU8>,
    every: std::time::Duration,
) -> bool
where
    S: futures_util::Sink<Message> + Unpin,
{
    let mut due = tokio::time::interval_at(tokio::time::Instant::now() + every, every);
    due.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        let message = tokio::select! {
            out = outgoing.next() => match out {
                Some(Out::Text(text)) => Message::text(text),
                Some(Out::Binary(bytes)) => Message::binary(bytes),
                Some(Out::Close(code)) => {
                    let code = CloseCode::try_from(code).unwrap_or(CloseCode::NORMAL_CLOSURE);
                    // Closing waits for the client's close, which may never come.
                    let _ = tokio::time::timeout(every.min(CLOSE_GRACE), async {
                        let _ = sink.send(Message::close(Some(code), "")).await;
                        let _ = sink.close().await;
                    })
                    .await;
                    return false;
                }
                None => return false,
            },
            _ = due.tick() => {
                let heard =
                    client.compare_exchange(HEARD, SILENT, Ordering::Relaxed, Ordering::Relaxed);
                if heard == Err(SILENT) {
                    return true;
                }
                Message::ping("")
            }
        };
        if !matches!(
            tokio::time::timeout(every * 2, sink.send(message)).await,
            Ok(Ok(()))
        ) {
            return true;
        }
    }
}

/// One participant's socket, from its join to its cleanup, pinged `every` so long.
async fn serve<S>(
    app: Shared,
    session_id: String,
    token: String,
    is_controller: bool,
    socket: tokio_websockets::WebSocketStream<S>,
    every: Duration,
) where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    let (sink, mut stream) = socket.split();
    let (sender, outgoing) = collaboration::outbox();
    let client = std::sync::Arc::new(AtomicU8::new(HEARD));
    let writer = tokio::spawn(write(sink, outgoing, client.clone(), every));
    let is_viewer = !is_controller;
    let viewer_of = |app: &Shared| {
        session(app, &session_id).and_then(|data| {
            data.get("viewers")
                .and_then(Value::as_array)
                .and_then(|viewers| {
                    viewers
                        .iter()
                        .find(|viewer| {
                            viewer.get("token").and_then(Value::as_str) == Some(token.as_str())
                        })
                        .and_then(Value::as_object)
                        .cloned()
                })
        })
    };
    let rules = session(&app, &session_id)
        .map(|data| rules_of(&data))
        .unwrap_or_default();
    let limited = is_viewer
        && rules
            .get("max_viewers")
            .and_then(Value::as_i64)
            .unwrap_or(-1)
            >= 0;
    let mut alias = if is_viewer {
        viewer_of(&app)
            .and_then(|viewer| {
                viewer
                    .get("username")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
            })
            .unwrap_or_else(|| format!("User-{}", token.chars().take(6).collect::<String>()))
    } else {
        "Controller".to_owned()
    };
    let id = app.rooms.next_id();
    let public_id = crate::application_keys::random_hex(4);
    let connection = Connection {
        id,
        sender: sender.clone(),
        username: alias.clone(),
        public_id: public_id.clone(),
        has_joined: false,
        camera: false,
        mic: false,
        last_username_change: 0.0,
        closed: false,
    };
    // Counted and joined in one hold, so that viewers who arrive together do not each find the
    // last place free, and in that of the record, so that nobody is in the room whom it forgot.
    let joined = {
        let sessions = app
            .sessions
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let known = is_controller
            || sessions
                .get(&session_id)
                .and_then(|data| data.get("viewers"))
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .any(|viewer| viewer.get("token").and_then(Value::as_str) == Some(token.as_str()));
        let mut rooms = app.rooms.held();
        if !known {
            Err(None)
        } else if is_viewer && collaboration::full(rooms.get(&session_id), &rules, Some(&token)) {
            Err(Some(json!({ "type": "room_full" })))
        } else {
            let room = rooms.entry(session_id.clone()).or_default();
            Ok(if is_controller {
                room.controller.replace(connection)
            } else {
                room.viewers.insert(token.clone(), connection)
            })
        }
    };
    if is_viewer {
        settle(&app, &session_id, &token).await;
    }
    let previous = match joined {
        Ok(previous) => previous,
        Err(why) => {
            if let Some(why) = why {
                sender.push(Out::Text(why.to_string()));
            }
            sender.push(Out::Close(1008));
            drop(sender);
            let _ = writer.await;
            return;
        }
    };
    if let Some(previous) = previous {
        previous.sender.push(Out::Close(1000));
    }
    // A name of a record from before, or one somebody took while its holder was away.
    if is_viewer {
        let shown = collaboration::shown_name(&alias)
            .unwrap_or_else(|| format!("User-{}", &public_id[..6]));
        if let Some(name) = take_name(&app, &session_id, &token, id, &shown)
            && name != alias
        {
            rename(&app, &session_id, &token, &name);
            alias = name;
        }
    }
    app.rooms.broadcast(
        &session_id,
        &json!({ "type": "user_joined", "username": alias, "timestamp": now_ms() }),
    );
    with_connection(&app, &session_id, &token, is_controller, id, |connection| {
        connection.has_joined = true;
    });
    broadcast_state(&app, &session_id);
    let mut last_username_change = 0.0;
    let short: String = token.chars().take(6).collect();
    let mut unhandled = None;
    // Once the writer ends, having sent a close (the token joined again elsewhere, or the socket
    // fell behind), the client has `CLOSE_GRACE` to answer it before the connection is dropped;
    // it is at once where the client is gone.
    let mut writer = writer;
    let mut closing = false;
    let mut parted = None;
    let allowances = app.rooms.allowances(&session_id, &token);
    let in_place = || {
        app.rooms
            .holds(&session_id, is_viewer.then_some(token.as_str()), id)
    };
    loop {
        client.store(HEARD, Ordering::Relaxed);
        let message = if closing {
            match tokio::time::timeout(CLOSE_GRACE, stream.next()).await {
                Ok(Some(Ok(message))) => message,
                _ => break,
            }
        } else {
            tokio::select! {
                next = stream.next() => match next {
                    Some(Ok(message)) => message,
                    _ => break,
                },
                gone = &mut writer => {
                    if gone.unwrap_or(true) {
                        log::info!("[{session_id}] {alias} ({short}) no longer answers.");
                        break;
                    }
                    closing = true;
                    continue;
                }
            }
        };
        client.store(BUSY, Ordering::Relaxed);
        if message.is_close() {
            break;
        }
        // Closed by the server, or its place taken: nothing it sends reaches the room any more.
        if closing || !in_place() {
            let parted = parted.get_or_insert_with(|| tokio::time::Instant::now() + CLOSE_GRACE);
            if tokio::time::Instant::now() >= *parted {
                break;
            }
            continue;
        }
        if let Some(text) = message.as_text() {
            if text.len() > TEXT_MAX {
                log::warn!(
                    "[{session_id}] Received oversized message ({} bytes) from {short}, discarding.",
                    text.len()
                );
                continue;
            }
            let data = match serde_json::from_str::<Value>(text) {
                Ok(Value::Object(data)) => data,
                Ok(_) => {
                    unhandled = Some("the message is not a JSON object".to_owned());
                    break;
                }
                Err(error) => {
                    unhandled = Some(error.to_string());
                    break;
                }
            };
            let Some(action) = data
                .get("action")
                .map(|action| action.as_str().map(str::to_owned))
            else {
                continue;
            };
            if action.is_none()
                && data
                    .get("action")
                    .is_some_and(|action| action.is_array() || action.is_object())
            {
                unhandled = Some("the action is not text".to_owned());
                break;
            }
            let action = action.as_deref();
            let wait = {
                let mut allowances = allowed(&allowances);
                let wait = allowances.messages.owe(1.0);
                if action == Some("send_chat_message") {
                    wait.max(allowances.chats.owe(1.0))
                } else {
                    wait
                }
            };
            if !wait.is_zero() {
                tokio::time::sleep(wait).await;
                if !in_place() {
                    continue;
                }
            }
            let readonly = is_viewer
                && viewer_of(&app)
                    .and_then(|viewer| {
                        viewer
                            .get("permission")
                            .and_then(Value::as_str)
                            .map(str::to_owned)
                    })
                    .as_deref()
                    == Some("readonly");
            if !action_allowed(&rules, action)
                || (readonly
                    && matches!(
                        action,
                        Some("video_state" | "audio_state" | "force_cursor_render")
                    ))
            {
                continue;
            }
            let step = Step {
                app: &app,
                session_id: &session_id,
                token: &token,
                id,
                is_controller,
                sender: &sender,
            };
            match step
                .act(action, &data, &mut alias, &mut last_username_change)
                .await
            {
                Ok(()) => {}
                Err(why) => {
                    unhandled = Some(why);
                    break;
                }
            }
        } else if message.is_binary() {
            let readonly = is_viewer
                && viewer_of(&app)
                    .and_then(|viewer| {
                        viewer
                            .get("permission")
                            .and_then(Value::as_str)
                            .map(str::to_owned)
                    })
                    .as_deref()
                    == Some("readonly");
            let payload = message.into_payload();
            let bytes = Bytes::from(payload);
            if readonly {
                log::warn!(
                    "[{session_id}] Received binary packet from read-only user {short}, discarding."
                );
                continue;
            }
            let within = {
                let mut allowances = allowed(&allowances);
                allowances.packets.take(1.0) && allowances.media_bytes.take(bytes.len() as f64)
            };
            if !within {
                continue;
            }
            if bytes.get(..8) != Some(public_id.as_bytes()) || !collaboration::is_media(&bytes) {
                continue;
            }
            let kind = bytes.get(8).copied();
            let video = matches!(kind, Some(0x01 | 0x03));
            let audio = matches!(kind, Some(0x02 | 0x04));
            if (video && !truthy(rules.get("webcams")))
                || (audio && !truthy(rules.get("microphones")))
            {
                continue;
            }
            let speaker = session(&app, &session_id)
                .and_then(|data| data.get("designated_speaker").cloned())
                .filter(|speaker| truthy(Some(speaker)));
            if audio && speaker.is_some_and(|speaker| speaker.as_str() != Some(token.as_str())) {
                continue;
            }
            app.rooms.broadcast_binary(&session_id, &bytes, id);
        }
    }
    // The socket is done with: its connection closes now, as uvicorn's does when the client
    // goes, rather than once the room's bookkeeping (a write of the sessions, the tokens pushed to
    // the session) has finished.
    drop(stream);
    writer.abort();
    match unhandled {
        None => log::info!("[{session_id}] WebSocket disconnected for {alias} ({short})."),
        Some(why) => log::error!(
            "[{session_id}] Unhandled exception in websocket handler for {alias} ({short}): {why}"
        ),
    }
    leave(
        &app,
        &session_id,
        &token,
        is_controller,
        id,
        limited,
        &alias,
    )
    .await;
}

/// Change this socket's entry in its room, where it is still the live one.
fn with_connection(
    app: &Shared,
    session_id: &str,
    token: &str,
    is_controller: bool,
    id: u64,
    edit: impl FnOnce(&mut Connection),
) {
    let mut rooms = app.rooms.held();
    let Some(room) = rooms.get_mut(session_id) else {
        return;
    };
    let connection = if is_controller {
        room.controller.as_mut()
    } else {
        room.viewers.get_mut(token)
    };
    if let Some(connection) = connection.filter(|connection| connection.id == id) {
        edit(connection);
    }
}

/// What one socket's message does.
struct Step<'a> {
    app: &'a Shared,
    session_id: &'a str,
    token: &'a str,
    id: u64,
    is_controller: bool,
    sender: &'a collaboration::Outbox,
}

impl Step<'_> {
    fn reply(&self, payload: &Value) {
        self.sender.push(Out::Text(payload.to_string()));
    }

    /// Handle one message; an error where the Python server's handler would raise.
    async fn act(
        &self,
        action: Option<&str>,
        data: &Map<String, Value>,
        alias: &mut String,
        last_username_change: &mut f64,
    ) -> Result<(), String> {
        let (app, session_id, token) = (self.app, self.session_id, self.token);
        let controller = self.is_controller;
        match action {
            Some("assign_slot") if controller => {
                let target = data.get("viewer_token").and_then(Value::as_str);
                assign_slot(
                    app,
                    session_id,
                    target,
                    data.get("slot").unwrap_or(&Value::Null),
                )
                .await;
            }
            Some("release_slot") if controller => {
                release_slot(app, session_id, data.get("slot").unwrap_or(&Value::Null)).await;
            }
            Some("assign_mk") if controller => {
                assign_mk(app, session_id, data.get("token").unwrap_or(&Value::Null)).await;
            }
            Some("set_designated_speaker") if controller => {
                let speaker = data.get("token").cloned().unwrap_or(Value::Null);
                change(app, session_id, |record| {
                    record.insert("designated_speaker".into(), speaker);
                });
                super::super::sessions::save_sessions(app).await;
                log::info!("[{session_id}] Designated speaker changed.");
                broadcast_state(app, session_id);
            }
            Some("set_username") if !controller => {
                let now = crate::cluster::now();
                // Where the name stays as it was, the page is told so: it shows what was asked for.
                if now - *last_username_change < 2.0 {
                    broadcast_state(app, session_id);
                    return Ok(());
                }
                let asked = match data.get("username") {
                    None => "",
                    Some(Value::String(name)) => name.trim(),
                    Some(_) => return Err("the name is not text".to_owned()),
                };
                let shown = collaboration::shown_name(asked);
                let Some(new_username) = shown.filter(|name| name.chars().count() <= 25) else {
                    broadcast_state(app, session_id);
                    return Ok(());
                };
                let Some(new_username) = take_name(app, session_id, token, self.id, &new_username)
                else {
                    return Ok(());
                };
                let Some(old) = rename(app, session_id, token, &new_username) else {
                    return Ok(());
                };
                if old.as_str() == Some(new_username.as_str()) {
                    broadcast_state(app, session_id);
                    return Ok(());
                }
                *last_username_change = now;
                alias.clone_from(&new_username);
                super::super::sessions::save_sessions(app).await;
                log::info!(
                    "[{session_id}] Viewer {} changed name from '{}' to '{new_username}'.",
                    token.chars().take(6).collect::<String>(),
                    crate::yaml::python_str(&old)
                );
                app.rooms.broadcast(
                    session_id,
                    &json!({
                        "type": "username_changed",
                        "old_username": old,
                        "new_username": new_username,
                        "timestamp": now_ms(),
                    }),
                );
                broadcast_state(app, session_id);
            }
            Some("send_chat_message") => {
                let message = match data.get("message") {
                    None => String::new(),
                    Some(Value::String(message)) => message.trim().to_owned(),
                    Some(_) => return Err("the message is not text".to_owned()),
                };
                if !message.is_empty() && message.chars().count() <= 500 {
                    let at = now_ms();
                    app.rooms.broadcast(
                        session_id,
                        &json!({
                            "type": "chat_message",
                            "sender": alias,
                            "message": message,
                            "timestamp": at,
                            "messageId": format!("{at}-{}", crate::application_keys::random_hex(4)),
                            "replyTo": data.get("replyTo").and_then(Value::as_str).filter(|id| id.len() <= 64),
                        }),
                    );
                }
            }
            Some(kind @ ("video_state" | "audio_state" | "force_cursor_render")) => {
                let on = truthy(data.get("state"));
                let cursor = kind == "force_cursor_render";
                if !cursor {
                    with_connection(app, session_id, token, controller, self.id, |connection| {
                        if kind == "video_state" {
                            connection.camera = on;
                        } else {
                            connection.mic = on;
                        }
                    });
                }
                let state = if cursor {
                    json!(i32::from(on))
                } else {
                    json!(on)
                };
                app.rooms.broadcast(
                    session_id,
                    &json!({ "type": "control", "payload": { "action": kind, "state": state, "sender_token": token } }),
                );
                if !cursor {
                    broadcast_state(app, session_id);
                }
            }
            Some("get_apps") if controller => self.reply(&app_list(app, session_id).await),
            Some("stop_app") if controller => {
                let target = data.get("app_id").filter(|target| truthy(Some(target)));
                let active =
                    session(app, session_id).and_then(|data| data.get("provider_app_id").cloned());
                if let Some(target) = target
                    && active.as_ref() != Some(target)
                {
                    if let Some(target) = target.as_str()
                        && let Err(error) = stop_container_in_session(app, session_id, target).await
                    {
                        return Err(error);
                    }
                    self.reply(&app_list(app, session_id).await);
                }
            }
            Some(kind @ ("restart_app" | "swap_app")) if controller => {
                let target = data.get("app_id").filter(|target| truthy(Some(target)));
                if let Some(target) = target {
                    let target = crate::yaml::python_str(target);
                    if owner_may_run(app, session_id, &target).await {
                        let (app, session_id) = (app.clone(), session_id.to_owned());
                        let timezone = data
                            .get("timezone")
                            .and_then(Value::as_str)
                            .map(str::to_owned);
                        let sender = self.sender.clone();
                        let swap = kind == "swap_app";
                        tokio::spawn(async move {
                            let done = if swap {
                                swap_app(&app, &session_id, &target, timezone.as_deref()).await
                            } else {
                                restart_app(&app, &session_id, &target, timezone.as_deref()).await
                            };
                            if let Err(error) = done {
                                let (what, failed) = if swap {
                                    ("Swap", "Failed to swap application.")
                                } else {
                                    ("Restart", "Failed to restart application.")
                                };
                                log::error!("{what} failed: {error}");
                                let reply = json!({ "type": "error", "message": failed });
                                sender.push(Out::Text(reply.to_string()));
                            }
                        });
                    } else {
                        self.reply(&json!({ "type": "error", "message": "This application is not open to the session's owner." }));
                    }
                }
            }
            Some("request_resolutions") if controller => {
                app.rooms
                    .broadcast(session_id, &json!({ "type": "request_resolutions" }));
            }
            Some("client_resolution") => {
                let side = |name: &str| {
                    data.get(name).filter(|side| {
                        side.as_f64()
                            .is_some_and(|side| (1.0..=32768.0).contains(&side))
                    })
                };
                if let (Some(width), Some(height)) = (side("width"), side("height")) {
                    let mut update = json!({ "type": "resolution_update", "token": token, "width": width, "height": height });
                    if let Some(scale) = data.get("scale").filter(|scale| scale.is_number())
                        && scale
                            .as_f64()
                            .is_some_and(|scale| scale > 0.0 && scale <= 8.0)
                    {
                        update["scale"] = scale.clone();
                    }
                    app.rooms.broadcast(session_id, &update);
                }
            }
            _ => {}
        }
        Ok(())
    }
}

/// Have a viewer in the room go by `name`, with a number where somebody there has it, since the
/// chat tells people by their names alone; looked up and taken in one hold. None where the socket
/// of `id` is not theirs any more.
fn take_name(app: &Shared, session_id: &str, token: &str, id: u64, name: &str) -> Option<String> {
    let mut rooms = app.rooms.held();
    let room = rooms.get_mut(session_id)?;
    let taken: std::collections::HashSet<String> = room
        .viewers
        .iter()
        .filter(|(other, _)| *other != token)
        .map(|(_, viewer)| collaboration::looks(&viewer.username))
        .collect();
    let name = std::iter::once(name.to_owned())
        .chain((2..).map(|number| format!("{name} ({number})")))
        .find(|name| !taken.contains(&collaboration::looks(name)))?;
    let own = room.viewers.get_mut(token)?;
    (own.id == id).then(|| {
        own.username.clone_from(&name);
        name
    })
}

/// Keep a viewer's new name, and the one it had; none where the viewer is gone.
fn rename(app: &Shared, session_id: &str, token: &str, name: &str) -> Option<Value> {
    let mut old = None;
    change(app, session_id, |record| {
        if let Some(viewer) = viewer_mut(record, token) {
            old = Some(viewer.get("username").cloned().unwrap_or(Value::Null));
            viewer["username"] = json!(name);
        }
    });
    old
}

/// The groups of a session's owner.
fn owner_groups(app: &Shared, owner: &str) -> Vec<String> {
    app.users
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .effective_settings(owner, None)
        .get("groups")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|group| group.as_str().map(str::to_owned))
        .collect()
}

/// Whether the session's owner may run an installed application, the rule the app list offers by.
async fn owner_may_run(app: &Shared, session_id: &str, app_id: &str) -> bool {
    let owner = session(app, session_id)
        .and_then(|data| text(&data, "username").map(str::to_owned))
        .unwrap_or_default();
    let groups = owner_groups(app, &owner);
    let catalog = app.catalog.read().await;
    catalog
        .apps()
        .find(|installed| installed.get("id").and_then(Value::as_str) == Some(app_id))
        .is_some_and(|installed| {
            super::super::applications::user_can_access(installed, &owner, &groups)
        })
}

/// The apps the session's owner may swap to, by name.
async fn app_list(app: &Shared, session_id: &str) -> Value {
    let data = session(app, session_id).unwrap_or_default();
    let owner = text(&data, "username").unwrap_or_default().to_owned();
    let groups = owner_groups(app, &owner);
    let registry = data
        .get("container_registry")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let active = data.get("provider_app_id").cloned().unwrap_or(Value::Null);
    let catalog = app.catalog.read().await;
    let mut apps: Vec<Value> = catalog
        .apps()
        .filter(|installed| super::super::applications::user_can_access(installed, &owner, &groups))
        .map(|installed| {
            let id = installed
                .get("id")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let mut logo = installed.get("logo").cloned().unwrap_or(Value::Null);
            if logo
                .as_str()
                .is_some_and(|logo| logo.starts_with(crate::app_icons::ROUTE))
            {
                use base64::Engine as _;
                let icons = std::path::Path::new(&app.settings.app_icons_path);
                let picture = crate::app_icons::read(icons, id).unwrap_or_else(|error| {
                    log::warn!("Failed to load icon for app {id}: {error}");
                    None
                });
                if let Some(picture) = picture.filter(|picture| !picture.is_empty()) {
                    logo = json!(format!(
                        "data:image/png;base64,{}",
                        base64::engine::general_purpose::STANDARD.encode(picture)
                    ));
                }
            }
            json!({
                "id": id,
                "name": installed.get("name"),
                "running": registry.contains_key(id),
                "active": active.as_str() == Some(id),
                "logo": logo,
            })
        })
        .collect();
    apps.sort_by_key(|entry| crate::yaml::python_str(&entry["name"]));
    json!({ "type": "app_list", "apps": apps })
}

/// Stop one app's container inside a session without ending the session; one that does not stop
/// stays in the session.
pub(in crate::api) async fn stop_container_in_session(
    app: &Shared,
    session_id: &str,
    app_id: &str,
) -> Result<(), String> {
    let Some(entry) = session(app, session_id).and_then(|data| {
        data.get("container_registry")
            .and_then(|registry| registry.get(app_id))
            .cloned()
    }) else {
        return Ok(());
    };
    let instance = entry
        .get("instance_id")
        .and_then(Value::as_str)
        .unwrap_or_default();
    crate::backend::stop(app, instance).await?;
    change(app, session_id, |record| {
        if let Some(registry) = record
            .get_mut("container_registry")
            .and_then(Value::as_object_mut)
        {
            registry.shift_remove(app_id);
        }
    });
    super::super::sessions::save_sessions(app).await;
    if let Some(vpn) = entry.get("vpn").filter(|vpn| truthy(Some(vpn))) {
        crate::vpn::gateways::release(app, vpn).await;
    }
    Ok(())
}

/// The session's record, where it is still the one `access_token` names.
fn same_session(app: &Shared, session_id: &str, access_token: &Value) -> bool {
    session(app, session_id).is_some_and(|data| data.get("access_token") == Some(access_token))
}

/// Restart one app's container inside the session; the room is told where it was the active one.
pub(in crate::api) async fn restart_app(
    app: &Shared,
    session_id: &str,
    target: &str,
    timezone: Option<&str>,
) -> Result<(), String> {
    let access_token = session(app, session_id)
        .and_then(|data| data.get("access_token").cloned())
        .unwrap_or(Value::Null);
    stop_container_in_session(app, session_id, target).await?;
    let info = super::super::sessions::launch::ensure_container_for_session(
        app, session_id, target, timezone,
    )
    .await
    .map_err(|refused| crate::yaml::python_str(&refused.detail))?;
    if !same_session(app, session_id, &access_token) {
        return Ok(()); // Stopped meanwhile: the room is not brought back.
    }
    let mut active_name = None;
    change(app, session_id, |record| {
        if record.get("provider_app_id").and_then(Value::as_str) == Some(target) {
            for field in ["instance_id", "ip", "port"] {
                record.insert(field.into(), info[field].clone());
            }
            active_name = Some(record.get("app_name").cloned().unwrap_or(Value::Null));
        }
    });
    // It started with the table of then, and who came or went meanwhile is not in that.
    broadcast_token_state(app, session_id).await;
    if let Some(app_name) = active_name {
        super::super::sessions::save_sessions(app).await;
        app.rooms.broadcast(
            session_id,
            &json!({ "type": "app_swapped", "app_name": app_name, "timestamp": now_ms() }),
        );
    }
    Ok(())
}

/// Make another app the active one, starting its container where it has none.
async fn swap_app(
    app: &Shared,
    session_id: &str,
    target: &str,
    timezone: Option<&str>,
) -> Result<(), String> {
    let access_token = session(app, session_id)
        .and_then(|data| data.get("access_token").cloned())
        .unwrap_or(Value::Null);
    let info = super::super::sessions::launch::ensure_container_for_session(
        app, session_id, target, timezone,
    )
    .await
    .map_err(|refused| crate::yaml::python_str(&refused.detail))?;
    let installed = app
        .catalog
        .read()
        .await
        .app(target)
        .cloned()
        .ok_or_else(|| "'NoneType' object has no attribute 'name'".to_owned())?;
    if !same_session(app, session_id, &access_token) {
        return Ok(()); // Stopped meanwhile: the room is not brought back.
    }
    change(app, session_id, |record| {
        for field in ["instance_id", "ip", "port"] {
            record.insert(field.into(), info[field].clone());
        }
        record.insert("provider_app_id".into(), json!(target));
        record.insert("app_name".into(), installed["name"].clone());
        record.insert(
            "app_logo".into(),
            installed.get("logo").cloned().unwrap_or(Value::Null),
        );
    });
    broadcast_token_state(app, session_id).await;
    if !same_session(app, session_id, &access_token) {
        return Ok(());
    }
    super::super::sessions::save_sessions(app).await;
    app.rooms.broadcast(
        session_id,
        &json!({ "type": "app_swapped", "app_name": installed["name"], "timestamp": now_ms() }),
    );
    Ok(())
}

/// Every participant that can hold gamepad slots: the controller's slots under the record's
/// `controller_slot`, a viewer's under its own `slot`; each with its name and token.
fn take_slot(record: &mut Map<String, Value>, slot: i64, keep: Option<&str>) -> Vec<String> {
    let mut notices = Vec::new();
    let controller_token = text(record, "controller_token").map(str::to_owned);
    let mut held = held_slots(record.get("controller_slot"));
    if held.contains(&slot) && controller_token.as_deref() != keep {
        held.retain(|&other| other != slot);
        record.insert("controller_slot".into(), slot_value(&held));
        notices.push(format!("Controller was unassigned from Gamepad {slot}."));
    }
    for viewer in record
        .get_mut("viewers")
        .and_then(Value::as_array_mut)
        .into_iter()
        .flatten()
    {
        let mut held = held_slots(viewer.get("slot"));
        let token = viewer
            .get("token")
            .and_then(Value::as_str)
            .map(str::to_owned);
        if held.contains(&slot) && token.as_deref() != keep {
            held.retain(|&other| other != slot);
            viewer["slot"] = slot_value(&held);
            let name = viewer
                .get("username")
                .map_or_else(|| "Unnamed".to_owned(), crate::yaml::python_str);
            notices.push(format!("{name} was unassigned from Gamepad {slot}."));
        }
    }
    notices
}

/// Push a slot change to the session's containers, keep it, and tell the room.
async fn push_slots(app: &Shared, session_id: &str, notices: &[String]) {
    broadcast_token_state(app, session_id).await;
    super::super::sessions::save_sessions(app).await;
    log::info!("[{session_id}] Gamepad slots changed and pushed.");
    for message in notices {
        notice(app, session_id, "gamepad_change", message);
    }
    broadcast_state(app, session_id);
}

/// Give a participant a gamepad slot beside those it holds; `None` clears every slot it holds.
async fn assign_slot(app: &Shared, session_id: &str, target: Option<&str>, slot: &Value) {
    if session(app, session_id).is_none() {
        return;
    }
    if !slot.is_null() && !valid_slot(slot) {
        log::warn!(
            "[{session_id}] Ignored assignment of invalid gamepad slot {}.",
            crate::config_store::python_repr(slot)
        );
        return;
    }
    let Some(target) = target.filter(|target| !target.is_empty()) else {
        log::warn!("[{session_id}] Attempted to assign slot to non-existent user token.");
        return;
    };
    let mut notices = None;
    change(app, session_id, |record| {
        let is_controller = text(record, "controller_token") == Some(target);
        let (held, name, readonly) = if is_controller {
            (
                held_slots(record.get("controller_slot")),
                "Controller".to_owned(),
                false,
            )
        } else {
            let Some(viewer) =
                record
                    .get("viewers")
                    .and_then(Value::as_array)
                    .and_then(|viewers| {
                        viewers.iter().find(|viewer| {
                            viewer.get("token").and_then(Value::as_str) == Some(target)
                        })
                    })
            else {
                return;
            };
            (
                held_slots(viewer.get("slot")),
                viewer
                    .get("username")
                    .map_or_else(|| "Unnamed".to_owned(), crate::yaml::python_str),
                viewer.get("permission").and_then(Value::as_str) == Some("readonly"),
            )
        };
        if readonly {
            notices = Some(None);
            return;
        }
        let mut said = Vec::new();
        let value = match slot.as_i64() {
            None => {
                if !held.is_empty() {
                    said.push(format!(
                        "{name} was unassigned from {}.",
                        gamepads_text(&held)
                    ));
                }
                Some(Value::Null)
            }
            Some(slot) if !held.contains(&slot) => {
                said = take_slot(record, slot, Some(target));
                let mut held = held;
                held.push(slot);
                held.sort_unstable();
                said.push(format!("Gamepad {slot} was assigned to {name}."));
                Some(slot_value(&held))
            }
            Some(_) => None,
        };
        if let Some(value) = value {
            if is_controller {
                record.insert("controller_slot".into(), value);
            } else if let Some(viewer) = record
                .get_mut("viewers")
                .and_then(Value::as_array_mut)
                .and_then(|viewers| {
                    viewers
                        .iter_mut()
                        .find(|viewer| viewer.get("token").and_then(Value::as_str) == Some(target))
                })
            {
                viewer["slot"] = value;
            }
        }
        notices = Some(Some(said));
    });
    match notices {
        None => log::warn!("[{session_id}] Attempted to assign slot to non-existent user token."),
        Some(None) => log::warn!("[{session_id}] Ignored a gamepad slot for a read-only viewer."),
        Some(Some(said)) => push_slots(app, session_id, &said).await,
    }
}

/// Return a gamepad slot to the pool from whoever holds it.
async fn release_slot(app: &Shared, session_id: &str, slot: &Value) {
    if !valid_slot(slot) {
        return;
    }
    let slot = slot.as_i64().unwrap_or_default();
    let mut notices = Vec::new();
    if !change(app, session_id, |record| {
        notices = take_slot(record, slot, None)
    }) {
        return;
    }
    if !notices.is_empty() {
        push_slots(app, session_id, &notices).await;
    }
}

/// Give mouse and keyboard control to a participant, the controller for none.
async fn assign_mk(app: &Shared, session_id: &str, target: &Value) {
    let Some(data) = session(app, session_id) else {
        return;
    };
    let target = if data.get("controller_token") == Some(target) {
        &Value::Null
    } else {
        target
    };
    let current = data.get("mk_owner_token").cloned().unwrap_or(Value::Null);
    if current == *target {
        return;
    }
    let viewers: Vec<&Value> = data
        .get("viewers")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .collect();
    let participant = viewers.iter().find(|viewer| {
        viewer.get("token") == Some(target)
            && viewer
                .get("permission")
                .and_then(Value::as_str)
                .unwrap_or("participant")
                == "participant"
    });
    if truthy(Some(target)) && participant.is_none() {
        log::warn!("[{session_id}] Ignored mouse and keyboard for a token that is no participant.");
        return;
    }
    let holder = if truthy(Some(target)) {
        viewers
            .iter()
            .find(|viewer| viewer.get("token") == Some(target))
            .map_or_else(
                || "User".to_owned(),
                |viewer| {
                    viewer
                        .get("username")
                        .map_or_else(|| "User".to_owned(), crate::yaml::python_str)
                },
            )
    } else {
        "Controller".to_owned()
    };
    let owner = target.clone();
    change(app, session_id, |record| {
        record.insert("mk_owner_token".into(), owner);
    });
    broadcast_token_state(app, session_id).await;
    super::super::sessions::save_sessions(app).await;
    notice(
        app,
        session_id,
        "mk_change",
        &format!("Mouse & Keyboard control assigned to {holder}."),
    );
    broadcast_state(app, session_id);
}

/// A socket's end: its place in the room given up where it still held it, what a viewer held
/// released, and the room told.
async fn leave(
    app: &Shared,
    session_id: &str,
    token: &str,
    is_controller: bool,
    id: u64,
    limited: bool,
    alias: &str,
) {
    let (was_live, has_joined) = {
        let mut rooms = app.rooms.held();
        let room = rooms.get_mut(session_id);
        let live = room.and_then(|room| {
            if is_controller {
                room.controller
                    .as_ref()
                    .filter(|connection| connection.id == id)
                    .map(|connection| connection.has_joined)
                    .inspect(|_| room.controller = None)
            } else if room
                .viewers
                .get(token)
                .is_some_and(|connection| connection.id == id)
            {
                room.viewers
                    .shift_remove(token)
                    .map(|connection| connection.has_joined)
            } else {
                None
            }
        });
        (live.is_some(), live.unwrap_or(true))
    };
    if is_controller {
        log::info!("[{session_id}] Controller disconnected from collab room.");
    } else {
        log::info!(
            "[{session_id}] Viewer {} disconnected from collab room.",
            token.chars().take(6).collect::<String>()
        );
        if was_live && let Some(data) = session(app, session_id) {
            let mut state_changed = false;
            let mut input_released = false;
            if data.get("designated_speaker").and_then(Value::as_str) == Some(token) {
                change(app, session_id, |record| {
                    record.insert("designated_speaker".into(), Value::Null);
                });
                state_changed = true;
            }
            let viewer = data
                .get("viewers")
                .and_then(Value::as_array)
                .and_then(|viewers| {
                    viewers
                        .iter()
                        .find(|viewer| viewer.get("token").and_then(Value::as_str) == Some(token))
                })
                .cloned();
            if let Some(viewer) = &viewer {
                let name = |fallback: &str| {
                    viewer
                        .get("username")
                        .map_or_else(|| fallback.to_owned(), crate::yaml::python_str)
                };
                let held = held_slots(viewer.get("slot"));
                if !held.is_empty() {
                    set_viewer(app, session_id, token, "slot", Value::Null);
                    state_changed = true;
                    input_released = true;
                    notice(
                        app,
                        session_id,
                        "gamepad_change",
                        &format!(
                            "{} disconnected and was unassigned from {}.",
                            name("A user"),
                            gamepads_text(&held)
                        ),
                    );
                }
                if data.get("mk_owner_token").and_then(Value::as_str) == Some(token) {
                    change(app, session_id, |record| {
                        record.insert("mk_owner_token".into(), Value::Null);
                    });
                    state_changed = true;
                    input_released = true;
                    notice(
                        app,
                        session_id,
                        "mk_change",
                        &format!(
                            "{} disconnected. MK control reverted to Controller.",
                            name("User")
                        ),
                    );
                }
            }
            if limited {
                settle(app, session_id, token).await;
            } else {
                lapse(app, session_id, token, STREAM_GRACE);
            }
            if state_changed {
                super::super::sessions::save_sessions(app).await;
            }
            if input_released {
                broadcast_token_state(app, session_id).await;
                log::info!(
                    "[{session_id}] Pushed token update to downstream after viewer disconnect."
                );
            }
        }
    }
    if was_live && has_joined {
        app.rooms.broadcast(
            session_id,
            &json!({ "type": "user_left", "username": alias, "timestamp": now_ms() }),
        );
    }
    broadcast_state(app, session_id);
    if app.rooms.drop_room_if_empty(session_id) {
        log::info!("[{session_id}] Collab room is now empty and has been cleaned up.");
    }
}

fn set_viewer(app: &Shared, session_id: &str, token: &str, field: &str, value: Value) {
    change(app, session_id, |record| {
        if let Some(viewer) = viewer_mut(record, token) {
            viewer[field] = value;
        }
    });
}

/// A viewer's entry in its session's record.
fn viewer_mut<'a>(record: &'a mut Map<String, Value>, token: &str) -> Option<&'a mut Value> {
    record
        .get_mut("viewers")
        .and_then(Value::as_array_mut)?
        .iter_mut()
        .find(|viewer| viewer.get("token").and_then(Value::as_str) == Some(token))
}

#[cfg(test)]
mod tests {
    use super::*;

    const SESSION: &str = "123e4567-e89b-12d3-a456-426614174000";

    /// A server with the room page of the Python server's test and one room.
    fn room(state: &std::path::Path) -> Shared {
        room_with(state, &[])
    }

    /// [`room`] on a server with the settings `own` too.
    fn room_with(state: &std::path::Path, own: &[(&str, &str)]) -> Shared {
        std::fs::create_dir_all(state.join("ui/room")).expect("a directory");
        std::fs::write(
            state.join("ui/room/room.html"),
            r#"<iframe data-src="{{IFRAME_SRC}}"></iframe><!-- CLIENT_DATA -->"#,
        )
        .expect("the template");
        let ui = state.join("ui").to_string_lossy().into_owned();
        let mut own = own.to_vec();
        own.push(("ui_path", ui.as_str()));
        let app = super::super::super::tests::start_with(state, &own);
        app.sessions
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(
                SESSION.into(),
                json!({
                    "is_collaboration": true, "access_token": "access", "controller_token": "c",
                    "participant_invite_token": "participant-invite", "readonly_invite_token": "readonly-invite",
                    "controller_slot": null,
                    "viewers": [
                        { "token": "v1", "username": "Ann", "slot": null, "permission": "participant" },
                        { "token": "v2", "username": "Bo", "slot": 2, "permission": "participant" },
                    ],
                }),
            );
        app
    }

    #[tokio::test]
    async fn a_room_controller_swaps_only_to_apps_open_to_the_sessions_owner() {
        let state = tempfile::tempdir().expect("a directory");
        let app = room(state.path());
        app.sessions.write().expect("not poisoned")[SESSION]["username"] = json!("alice");
        for (app_id, users) in [("open", json!(["all"])), ("bobs", json!(["bob"]))] {
            let Value::Object(record) = json!({
                "id": app_id, "source": "Nowhere", "source_app_id": app_id, "app_template": "Default",
                "users": users, "groups": [], "auto_update": true, "home_directories": true, "is_meta_app": false,
                "overrides": { "name": app_id, "logo": "", "url": "", "provider": "docker", "provider_config": {
                    "image": "x", "port": 1, "nvidia_support": false, "dri3_support": true, "type": "app",
                    "url_support": false, "open_support": false, "extensions": [],
                } },
            }) else {
                unreachable!("an object literal")
            };
            assert!(app.catalog.write().await.set_record(record).is_some());
        }
        let (sender, mut receiver) = collaboration::outbox();
        let step = Step {
            app: &app,
            session_id: SESSION,
            token: "c",
            id: 1,
            is_controller: true,
            sender: &sender,
        };
        let swap = |app_id: &str| {
            json!({ "action": "swap_app", "app_id": app_id })
                .as_object()
                .cloned()
                .unwrap_or_default()
        };
        let (mut alias, mut changed) = ("Controller".to_owned(), 0.0);
        let refused = json!({ "type": "error", "message": "This application is not open to the session's owner." });
        step.act(Some("swap_app"), &swap("bobs"), &mut alias, &mut changed)
            .await
            .expect("handled");
        let Some(Out::Text(first)) = receiver.try_next() else {
            panic!("a reply")
        };
        assert_eq!(
            serde_json::from_str::<Value>(&first).expect("JSON"),
            refused
        );
        // An application open to the owner is started (here without a backend, so it fails there).
        step.act(Some("swap_app"), &swap("open"), &mut alias, &mut changed)
            .await
            .expect("handled");
        let Some(Out::Text(second)) =
            tokio::time::timeout(std::time::Duration::from_secs(10), receiver.next())
                .await
                .expect("an answer")
        else {
            panic!("a reply")
        };
        let second: Value = serde_json::from_str(&second).expect("JSON");
        assert_ne!(second, refused);
        assert_eq!(second["message"], "Failed to swap application.");
    }

    /// The notices a room's controller is sent.
    fn listening(app: &Shared) -> collaboration::Inbox {
        let (sender, receiver) = collaboration::outbox();
        let connection = Connection {
            id: app.rooms.next_id(),
            sender,
            username: "Controller".into(),
            public_id: "aa".into(),
            has_joined: true,
            camera: false,
            mic: false,
            last_username_change: 0.0,
            closed: false,
        };
        app.rooms
            .held()
            .entry(SESSION.into())
            .or_default()
            .controller = Some(connection);
        receiver
    }

    fn notices(receiver: &mut collaboration::Inbox) -> Vec<String> {
        let mut said = Vec::new();
        while let Some(Out::Text(text)) = receiver.try_next() {
            let message: Value = serde_json::from_str(&text).expect("JSON");
            if message["type"] == "gamepad_change" {
                said.push(message["message"].as_str().unwrap_or_default().to_owned());
            }
        }
        said
    }

    fn slot_of(app: &Shared, index: usize) -> Value {
        session(app, SESSION).expect("the room")["viewers"][index]["slot"].clone()
    }

    #[tokio::test]
    async fn slots_are_assigned_beside_those_held_taken_from_their_holder_and_released() {
        let state = tempfile::tempdir().expect("a directory");
        let app = room(state.path());
        let mut said = listening(&app);
        assign_slot(&app, SESSION, Some("v1"), &json!(4)).await;
        assign_slot(&app, SESSION, Some("v1"), &json!(3)).await;
        assert_eq!(slot_of(&app, 0), json!([3, 4]));
        assert_eq!(
            notices(&mut said).last().map(String::as_str),
            Some("Gamepad 3 was assigned to Ann.")
        );
        assign_slot(&app, SESSION, Some("v1"), &json!(2)).await;
        assert_eq!(
            (slot_of(&app, 0), slot_of(&app, 1)),
            (json!([2, 3, 4]), Value::Null)
        );
        assert_eq!(
            notices(&mut said),
            [
                "Bo was unassigned from Gamepad 2.",
                "Gamepad 2 was assigned to Ann."
            ]
        );
        assign_slot(&app, SESSION, Some("c"), &json!(1)).await;
        release_slot(&app, SESSION, &json!(3)).await;
        assert_eq!(slot_of(&app, 0), json!([2, 4]));
        assert_eq!(
            session(&app, SESSION).expect("the room")["controller_slot"],
            json!(1)
        );
        assign_slot(&app, SESSION, Some("v1"), &Value::Null).await;
        assert_eq!(
            notices(&mut said).last().map(String::as_str),
            Some("Ann was unassigned from Gamepads 2 and 4.")
        );
        for refused in [json!(0), json!(5), json!("3"), json!(true), json!([1, 2])] {
            assign_slot(&app, SESSION, Some("v1"), &refused).await;
            release_slot(&app, SESSION, &refused).await;
        }
        assert_eq!(slot_of(&app, 0), Value::Null);
        assert!(
            notices(&mut said).is_empty(),
            "slots outside the container are ignored"
        );
    }

    #[tokio::test]
    async fn the_room_opens_selkies_with_the_token_in_the_query_and_the_fragment() {
        let state = tempfile::tempdir().expect("a directory");
        let app = room(state.path());
        for token in ["c", "v1"] {
            let pairs = vec![("token".to_owned(), token.to_owned())];
            let answer = page(&app, SESSION, &pairs, &HeaderMap::new())
                .await
                .expect("the page");
            assert_eq!(answer.status(), StatusCode::OK, "{token}");
            let cookie = answer.headers()[header::SET_COOKIE]
                .to_str()
                .expect("text")
                .to_owned();
            assert!(
                cookie.starts_with(&format!("collab_token_{SESSION}={token};"))
                    && cookie.contains(&format!("Path=/{SESSION}"))
            );
            let body = axum::body::to_bytes(answer.into_body(), usize::MAX)
                .await
                .expect("a body");
            let text = String::from_utf8_lossy(&body);
            assert!(
                text.contains(&format!(
                    r#"data-src="/{SESSION}/?token={token}#token={token}""#
                )),
                "{text}"
            );
            assert!(text.contains(
                "window.COLLAB_DATA = JSON.parse(document.currentScript.dataset.collab);"
            ));
            assert_eq!(text.contains("participantJoinUrl"), token == "c");
        }
        let pairs = vec![("token".to_owned(), "nobody".to_owned())];
        let refused = page(&app, SESSION, &pairs, &HeaderMap::new())
            .await
            .expect_err("refused");
        assert_eq!(refused.into_response().status(), StatusCode::UNAUTHORIZED);
    }

    #[test]
    fn relative_assets_of_the_room_page_are_addressed_through_the_companion_lane() {
        let page = r#"<link href="../css/a.css"><script src="./app.js"></script><img src="/abs.png"><a href="https://x/y">"#;
        assert_eq!(
            absolutize_room_assets(page, false),
            r#"<link href="/companion/ui/css/a.css"><script src="/companion/ui/room/app.js"></script><img src="/abs.png"><a href="https://x/y">"#
        );
    }

    /// A stand-in for the room's Selkies: the session's container answers at it, and it keeps
    /// each token table pushed to it.
    async fn selkies(app: &Shared) -> crate::kubernetes::tests::Stand {
        let stand = crate::kubernetes::tests::Stand::start(std::sync::Arc::new(|_: &_| {
            crate::kubernetes::tests::Answer::Json(200, json!({}))
        }))
        .await;
        at_stand(app, &stand);
        stand
    }

    /// Have the session's container answer at `stand`.
    fn at_stand(app: &Shared, stand: &crate::kubernetes::tests::Stand) {
        let port: u16 = stand
            .base
            .rsplit(':')
            .next()
            .and_then(|port| port.parse().ok())
            .expect("a port");
        change(app, SESSION, |record| {
            record.insert("ip".into(), json!("127.0.0.1"));
            record.insert("port".into(), json!(port));
        });
    }

    /// The token tables pushed to `stand`, oldest first.
    fn pushed(stand: &crate::kubernetes::tests::Stand) -> Vec<Value> {
        stand
            .calls()
            .into_iter()
            .filter(|(call, _)| call.method == "POST" && call.target.ends_with("/api/tokens"))
            .filter_map(|(call, _)| call.body)
            .collect()
    }

    /// Write the session owner's record; `None` deletes the user.
    fn owner(app: &Shared, settings: Option<Value>) {
        let mut users = app.users.write().expect("the users");
        if users.get("bob").is_some() {
            users
                .delete_user("bob", std::path::Path::new("/nonexistent"))
                .expect("deleted");
        }
        if let Some(settings) = settings {
            let mut all = crate::users::default_user_settings();
            all.extend(settings.as_object().cloned().unwrap_or_default());
            users.create_user("bob", None, &all).expect("a user");
        }
    }

    #[tokio::test]
    async fn nobody_uses_the_session_of_a_user_who_is_inactive_or_gone() {
        let state = tempfile::tempdir().expect("a directory");
        let app = room(state.path());
        change(&app, SESSION, |record| {
            record.insert("username".into(), json!("bob"));
        });
        let _stand = selkies(&app).await;
        let entrances = async || {
            let secret = ("x-sealskin-secret", app.proxy_secret.clone());
            let cookie = format!("{}_{SESSION}=access", app.settings.session_cookie_name);
            let own = vec![secret.clone(), ("cookie", cookie)];
            let guest = vec![
                secret.clone(),
                ("cookie", format!("collab_token_{SESSION}=v1")),
            ];
            let socket = vec![
                secret.clone(),
                ("upgrade", "websocket".to_owned()),
                ("connection", "upgrade".to_owned()),
                ("sec-websocket-version", "13".to_owned()),
                ("sec-websocket-key", "dGhlIHNhbXBsZSBub25jZQ==".to_owned()),
            ];
            let resolve = format!("/internal/resolve_session/{SESSION}");
            let mut refused = Vec::new();
            for (path, headers) in [
                (resolve.clone(), own.clone()),
                (resolve, guest),
                (format!("/{SESSION}/?access_token=access"), vec![secret]),
                (format!("/{SESSION}/manifest.json"), own),
                (format!("/ws/room/{SESSION}?token=c"), socket.clone()),
                (format!("/ws/room/{SESSION}?token=v1"), socket),
            ] {
                let (status, _, _) =
                    super::super::super::tests::call_full(&app, "GET", &path, &headers, "").await;
                refused.push(status == StatusCode::FORBIDDEN);
            }
            for pair in [("access_token", "access"), ("token", "v1")] {
                refused.push(answered(&app, &[pair]).await.0 == StatusCode::FORBIDDEN);
            }
            refused
        };
        for (what, settings, out) in [
            ("active", Some(json!({})), false),
            ("inactive", Some(json!({ "active": false })), true),
            ("active again", Some(json!({})), false),
            ("deleted", None, true),
            (
                "an administrator",
                Some(json!({ "active": false, "admin": true })),
                false,
            ),
        ] {
            owner(&app, settings);
            assert_eq!(entrances().await, [out; 8], "{what}");
        }
        assert!(session(&app, SESSION).is_some(), "the session runs on");
    }

    #[tokio::test]
    async fn the_open_streams_of_an_inactive_user_end_from_the_second_pass() {
        use super::super::super::sessions::end_shut_out_streams;
        let state = tempfile::tempdir().expect("a directory");
        let app = room(state.path());
        let stand = crate::kubernetes::tests::Stand::start(std::sync::Arc::new(|_: &_| {
            crate::kubernetes::tests::Answer::Json(
                200,
                json!({ "sessions": [{ "id": "ab12cd34" }, { "id": "../tokens" }, { "id": "ef56ab78" }] }),
            )
        }))
        .await;
        let port: u16 = stand
            .base
            .rsplit(':')
            .next()
            .and_then(|port| port.parse().ok())
            .expect("a port");
        change(&app, SESSION, |record| {
            record.insert("username".into(), json!("bob"));
            record.insert("ip".into(), json!("127.0.0.1"));
            record.insert("port".into(), json!(port));
            record.insert("master_token".into(), json!("master"));
        });
        let closed = || -> Vec<String> {
            stand
                .calls()
                .into_iter()
                .filter(|(call, _)| call.method == "DELETE")
                .map(|(call, _)| call.target)
                .collect()
        };
        let mut room = listening(&app);
        let mut before = std::collections::HashMap::new();
        owner(&app, Some(json!({})));
        end_shut_out_streams(&app, &mut before).await;
        end_shut_out_streams(&app, &mut before).await;
        owner(&app, Some(json!({ "active": false })));
        end_shut_out_streams(&app, &mut before).await;
        assert!(closed().is_empty());
        end_shut_out_streams(&app, &mut before).await;
        assert_eq!(
            closed(),
            [
                format!("/{SESSION}/api/sessions/ab12cd34"),
                format!("/{SESSION}/api/sessions/ef56ab78")
            ]
        );
        let told = room.next().await;
        assert!(
            matches!(&told, Some(collaboration::Out::Text(text)) if text.contains("session_ended")),
            "{told:?}"
        );
        assert!(matches!(
            room.next().await,
            Some(collaboration::Out::Close(1008))
        ));
        // Back in use, nothing of theirs is closed.
        owner(&app, Some(json!({})));
        end_shut_out_streams(&app, &mut before).await;
        end_shut_out_streams(&app, &mut before).await;
        assert_eq!(closed().len(), 2);
    }

    #[tokio::test]
    async fn assigning_adds_a_slot_beside_those_held() {
        let state = tempfile::tempdir().expect("a directory");
        let app = room(state.path());
        let stand = selkies(&app).await;
        let mut said = listening(&app);
        assign_slot(&app, SESSION, Some("v1"), &json!(4)).await;
        assign_slot(&app, SESSION, Some("v1"), &json!(3)).await;
        assert_eq!(slot_of(&app, 0), json!([3, 4]));
        assert_eq!(
            pushed(&stand)
                .last()
                .map(|table| table["v1"]["slot"].clone()),
            Some(json!([3, 4]))
        );
        assert_eq!(
            notices(&mut said).last().map(String::as_str),
            Some("Gamepad 3 was assigned to Ann.")
        );
    }

    #[tokio::test]
    async fn releasing_a_slot_keeps_the_holders_others() {
        let state = tempfile::tempdir().expect("a directory");
        let app = room(state.path());
        let stand = selkies(&app).await;
        let mut said = listening(&app);
        assign_slot(&app, SESSION, Some("c"), &json!(1)).await;
        assign_slot(&app, SESSION, Some("c"), &json!(3)).await;
        release_slot(&app, SESSION, &json!(1)).await;
        assert_eq!(
            session(&app, SESSION).expect("the room")["controller_slot"],
            json!(3)
        );
        assert_eq!(
            pushed(&stand)
                .last()
                .map(|table| table["c"]["slot"].clone()),
            Some(json!(3))
        );
        assert_eq!(
            notices(&mut said).last().map(String::as_str),
            Some("Controller was unassigned from Gamepad 1.")
        );
    }

    #[tokio::test]
    async fn slots_outside_the_container_are_ignored() {
        let state = tempfile::tempdir().expect("a directory");
        let app = room(state.path());
        let stand = selkies(&app).await;
        let mut said = listening(&app);
        for refused in [json!(0), json!(5), json!("3"), json!(true), json!([1, 2])] {
            assign_slot(&app, SESSION, Some("v1"), &refused).await;
            release_slot(&app, SESSION, &refused).await;
        }
        assert_eq!(
            (slot_of(&app, 0), slot_of(&app, 1)),
            (Value::Null, json!(2))
        );
        assert!(pushed(&stand).is_empty());
        assert!(notices(&mut said).is_empty());
    }

    #[test]
    fn the_room_pages_assets_come_from_a_path_its_origin_serves() {
        for (on_session_origin, ui) in [(false, "/companion/ui"), (true, "/ui")] {
            let page = absolutize_room_assets(
                r#"<link href="room.css"><script src="room.js"></script><a href="/room/x">x</a><img src="../icons/i.png">"#,
                on_session_origin,
            );
            for part in [
                format!(r#"href="{ui}/room/room.css""#),
                format!(r#"src="{ui}/room/room.js""#),
                format!(r#"src="{ui}/icons/i.png""#),
                r#"href="/room/x""#.to_owned(),
            ] {
                assert!(page.contains(&part), "{page}");
            }
        }
    }

    #[tokio::test]
    async fn a_room_on_its_sessions_origin_names_no_path_of_the_apps_lane() {
        let state = tempfile::tempdir().expect("a directory");
        let app = room(state.path());
        std::fs::write(
            state.path().join("ui/room/room.html"),
            r#"<script src="room.js"></script>"#,
        )
        .expect("written");
        let pairs = vec![("token".to_owned(), "c".to_owned())];
        for (host, asset) in [
            (format!("{SESSION}.example.com"), "/ui/room/room.js"),
            ("example.com".to_owned(), "/companion/ui/room/room.js"),
        ] {
            let mut headers = HeaderMap::new();
            headers.insert(header::HOST, HeaderValue::from_str(&host).expect("a name"));
            let answer = page(&app, SESSION, &pairs, &headers)
                .await
                .unwrap_or_else(IntoResponse::into_response);
            let body = axum::body::to_bytes(answer.into_body(), usize::MAX)
                .await
                .expect("a body");
            let text = String::from_utf8_lossy(&body);
            assert!(
                text.contains(&format!(r#"src="{asset}""#)),
                "{host}: {text}"
            );
        }
    }

    async fn answered(app: &Shared, pairs: &[(&str, &str)]) -> (StatusCode, String) {
        let pairs: Vec<(String, String)> = pairs
            .iter()
            .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
            .collect();
        let answer = page(app, SESSION, &pairs, &HeaderMap::new())
            .await
            .unwrap_or_else(IntoResponse::into_response);
        let status = answer.status();
        let body = axum::body::to_bytes(answer.into_body(), usize::MAX)
            .await
            .expect("a body");
        (status, String::from_utf8_lossy(&body).into_owned())
    }

    #[tokio::test]
    async fn an_invite_the_rules_turn_off_admits_no_one() {
        let state = tempfile::tempdir().expect("a directory");
        let app = room(state.path());
        let mut rules = crate::collaboration_profiles::default_rules();
        rules.insert("participant_invites".into(), json!(false));
        change(&app, SESSION, |record| {
            record.insert("collaboration_rules".into(), Value::Object(rules));
        });
        assert_eq!(
            answered(&app, &[("token", "participant-invite")]).await.0,
            StatusCode::UNAUTHORIZED
        );
        let (status, text) = answered(&app, &[("token", "c")]).await;
        assert_eq!(status, StatusCode::OK);
        assert!(!text.contains("participantJoinUrl") && text.contains("readonlyJoinUrl"));
        let joined = answered(&app, &[("token", "readonly-invite")]).await.0;
        assert!(
            [
                StatusCode::FOUND,
                StatusCode::SEE_OTHER,
                StatusCode::TEMPORARY_REDIRECT
            ]
            .contains(&joined),
            "{joined}"
        );
    }

    #[tokio::test]
    async fn the_room_and_its_socket_turn_away_a_visitor_without_a_token_of_theirs() {
        let state = tempfile::tempdir().expect("a directory");
        let app = room(state.path());
        for pairs in [
            &[][..],
            &[("token", "wrong")],
            &[("access_token", "wrong")],
            &[("token", "access")],
        ] {
            assert_eq!(
                answered(&app, pairs).await.0,
                StatusCode::UNAUTHORIZED,
                "{pairs:?}"
            );
        }
        assert_eq!(
            answered(&app, &[("access_token", "access")]).await.0,
            StatusCode::OK
        );
        // The socket takes the controller's and a viewer's own token; an invite is spent on the page first.
        let socket = |query: &str| {
            let app = app.clone();
            let path = format!("/ws/room/{SESSION}{query}");
            async move {
                let headers = vec![
                    ("x-sealskin-secret", app.proxy_secret.clone()),
                    ("upgrade", "websocket".to_owned()),
                    ("connection", "upgrade".to_owned()),
                    ("sec-websocket-version", "13".to_owned()),
                    ("sec-websocket-key", "dGhlIHNhbXBsZSBub25jZQ==".to_owned()),
                ];
                super::super::super::tests::call_full(&app, "GET", &path, &headers, "")
                    .await
                    .0
            }
        };
        for query in [
            "",
            "?token=wrong",
            "?token=access",
            "?token=participant-invite",
            "?access_token=access",
        ] {
            assert_eq!(socket(query).await, StatusCode::FORBIDDEN, "{query}");
        }
        // Taken: past the checks, a request the test cannot upgrade.
        assert_eq!(socket("?token=c").await, StatusCode::UPGRADE_REQUIRED);
    }

    /// A participant's socket served over an in-memory stream: the client's end of it.
    fn join(
        app: &Shared,
        token: &str,
    ) -> (
        tokio_websockets::WebSocketStream<tokio::io::DuplexStream>,
        tokio::task::JoinHandle<()>,
    ) {
        join_pinged(app, token, KEEPALIVE)
    }

    /// [`join`], pinged `every` so long.
    fn join_pinged(
        app: &Shared,
        token: &str,
        every: Duration,
    ) -> (
        tokio_websockets::WebSocketStream<tokio::io::DuplexStream>,
        tokio::task::JoinHandle<()>,
    ) {
        let (ours, theirs) = tokio::io::duplex(1 << 16);
        let served = tokio::spawn(serve(
            app.clone(),
            SESSION.to_owned(),
            token.to_owned(),
            false,
            ServerBuilder::new().serve(theirs),
            every,
        ));
        (
            tokio_websockets::ClientBuilder::new().take_over(ours),
            served,
        )
    }

    async fn next_json(
        client: &mut tokio_websockets::WebSocketStream<tokio::io::DuplexStream>,
    ) -> Value {
        let message = tokio::time::timeout(Duration::from_secs(10), client.next())
            .await
            .expect("in time")
            .expect("a message")
            .expect("a frame");
        serde_json::from_str(message.as_text().expect("text")).expect("JSON")
    }

    #[tokio::test]
    async fn a_quiet_participant_is_pinged_and_one_that_is_gone_gives_up_their_place() {
        let state = tempfile::tempdir().expect("a directory");
        let app = room(state.path());
        let _stand = selkies(&app).await;
        let every = Duration::from_millis(500);
        let there = |token: &str| app.rooms.held()[SESSION].viewers.contains_key(token);
        // Bo's end is never read, as a client's whose network went away.
        let (_bo, bo_served) = join_pinged(&app, "v2", every);
        let (mut ann, _ann_served) = join_pinged(&app, "v1", every);
        let mut pings = 0;
        let began = std::time::Instant::now();
        while pings < 6 {
            let message = tokio::time::timeout(Duration::from_secs(10), ann.next())
                .await
                .expect("in time")
                .expect("a message")
                .expect("a frame");
            pings += usize::from(message.is_ping());
        }
        assert!(began.elapsed() >= every * 5, "{:?}", began.elapsed());
        tokio::time::timeout(Duration::from_secs(10), bo_served)
            .await
            .expect("ended in time")
            .expect("served");
        assert!(there("v1"), "one that answers stays");
        assert!(!there("v2"), "one that does not is gone");
        assert_eq!(slot_of(&app, 1), Value::Null, "and holds no gamepad");
    }

    #[tokio::test]
    async fn a_participant_whose_message_takes_long_is_not_taken_for_gone() {
        let every = Duration::from_millis(100);
        let client = std::sync::Arc::new(AtomicU8::new(BUSY));
        let (sender, outgoing) = collaboration::outbox();
        let mut writer = tokio::spawn(write(
            futures_util::sink::drain(),
            outgoing,
            client.clone(),
            every,
        ));
        let waited = tokio::time::timeout(every * 6, &mut writer).await;
        assert!(waited.is_err(), "it goes on while a message is handled");
        client.store(HEARD, Ordering::Relaxed);
        let gone = tokio::time::timeout(Duration::from_secs(10), writer)
            .await
            .expect("in time")
            .expect("written");
        assert!(gone, "and ends once nothing is heard");
        drop(sender);
    }

    #[tokio::test]
    async fn a_full_room_turns_another_viewer_away_and_holds_back_their_stream() {
        let state = tempfile::tempdir().expect("a directory");
        let app = room(state.path());
        let mut rules = crate::collaboration_profiles::default_rules();
        rules.insert("max_viewers".into(), json!(1));
        change(&app, SESSION, |record| {
            record.insert(
                "viewers".into(),
                json!([
                    { "token": "first", "permission": "participant", "username": "A" },
                    { "token": "second", "permission": "readonly", "username": "B" },
                ]),
            );
            record.insert("collaboration_rules".into(), Value::Object(rules));
        });
        let stand = selkies(&app).await;
        let (mut first, _first_served) = join(&app, "first");
        next_json(&mut first).await;
        let (mut second, second_served) = join(&app, "second");
        assert_eq!(next_json(&mut second).await, json!({ "type": "room_full" }));
        // The socket is closed: the close frame answered, its serving ends.
        let closed = async {
            while second.next().await.is_some() {}
            second_served.await
        };
        tokio::time::timeout(Duration::from_secs(10), closed)
            .await
            .expect("closed in time")
            .expect("served");
        let tables = pushed(&stand);
        let held = tables.first().and_then(Value::as_object).expect("a push");
        assert!(held.contains_key("first") && !held.contains_key("second"));
    }

    #[tokio::test]
    async fn viewers_who_arrive_together_do_not_share_the_last_place() {
        let state = tempfile::tempdir().expect("a directory");
        let app = room(state.path());
        let mut rules = crate::collaboration_profiles::default_rules();
        rules.insert("max_viewers".into(), json!(1));
        let viewers: Vec<Value> = (0..4)
            .map(|index| {
                json!({
                    "token": format!("viewer-{index}"), "permission": "participant",
                    "username": "A", "admitted": false,
                })
            })
            .collect();
        change(&app, SESSION, |record| {
            record.insert("viewers".into(), Value::Array(viewers));
            record.insert("collaboration_rules".into(), Value::Object(rules));
        });
        let _stand = selkies(&app).await;
        let mut sockets: Vec<_> = (0..4)
            .map(|index| join(&app, &format!("viewer-{index}")))
            .collect();
        let mut turned_away = 0;
        for (socket, _) in &mut sockets {
            turned_away += usize::from(next_json(socket).await["type"] == "room_full");
        }
        assert_eq!(turned_away, 3);
        let admitted = session(&app, SESSION).expect("the room")["viewers"]
            .as_array()
            .expect("viewers")
            .iter()
            .filter(|viewer| viewer["admitted"] == true)
            .count();
        assert_eq!(admitted, 1);
    }

    #[tokio::test]
    async fn an_oversized_message_is_repeated_to_nobody() {
        let state = tempfile::tempdir().expect("a directory");
        let app = room(state.path());
        change(&app, SESSION, |record| {
            record.insert(
                "viewers".into(),
                json!([{ "token": "first", "permission": "participant", "username": "A" }]),
            );
        });
        let _stand = selkies(&app).await;
        let (mut first, _served) = join(&app, "first");
        for (message, reply) in [("large", "x".repeat(TEXT_MAX)), ("small", "x".to_owned())] {
            let sent =
                json!({ "action": "send_chat_message", "message": message, "replyTo": reply });
            first
                .send(Message::text(sent.to_string()))
                .await
                .expect("sent");
        }
        loop {
            let told = next_json(&mut first).await;
            if told["type"] == "chat_message" {
                assert_eq!(told["message"], "small");
                break;
            }
        }
    }

    #[tokio::test]
    async fn a_container_that_does_not_stop_is_removed_by_force_or_its_session_keeps_it() {
        use crate::docker::stand_in::{self, Reply};
        let state = tempfile::tempdir().expect("a directory");
        let app = room_with(state.path(), &[("default_provider", "docker")]);
        change(&app, SESSION, |record| {
            record.insert(
                "container_registry".into(),
                json!({ "app": { "instance_id": "c1" } }),
            );
        });
        // An engine where the container neither stops nor goes by force.
        let _engine = stand_in::start(stand_in::Engine {
            on_call: Some(Box::new(|call| match call.method.as_str() {
                _ if call.path == "/version" => None,
                "GET" => Some(Reply::Json(
                    200,
                    json!({ "Id": "c10000000000", "State": { "Status": "running" } }),
                )),
                _ => Some(Reply::Json(
                    500,
                    json!({ "message": "cannot stop container" }),
                )),
            })),
            ..stand_in::Engine::default()
        })
        .await;
        let stopped = stop_container_in_session(&app, SESSION, "app").await;
        assert!(stopped.is_err());
        assert_eq!(
            session(&app, SESSION).expect("the room")["container_registry"],
            json!({ "app": { "instance_id": "c1" } }),
            "kept while it runs"
        );
    }

    #[tokio::test]
    async fn a_closed_socket_is_not_acted_on_and_ends() {
        let state = tempfile::tempdir().expect("a directory");
        let app = room(state.path());
        let _stand = selkies(&app).await;
        let (mut first, served) = join_pinged(&app, "v1", Duration::from_millis(500));
        next_json(&mut first).await;
        app.rooms
            .close(SESSION, &json!({ "type": "session_ended" }));
        let named = json!({ "action": "set_username", "username": "Late" }).to_string();
        let goes_on = async {
            while first.send(Message::text(named.clone())).await.is_ok() {
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
        };
        let ended = tokio::time::timeout(CLOSE_GRACE * 3, goes_on).await;
        assert_eq!(viewer(&app, "v1")["username"], "Ann");
        ended.expect("its connection ends");
        served.await.expect("served");
    }

    #[tokio::test]
    async fn a_socket_that_fell_behind_is_not_acted_on_and_ends() {
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
        let state = tempfile::tempdir().expect("a directory");
        let app = room(state.path());
        let (ours, theirs) = tokio::io::duplex(1 << 16);
        let served = tokio::spawn(serve(
            app.clone(),
            SESSION.to_owned(),
            "v1".to_owned(),
            false,
            ServerBuilder::new().serve(theirs),
            KEEPALIVE,
        ));
        while !app
            .rooms
            .held()
            .get(SESSION)
            .is_some_and(|room| room.viewers.contains_key("v1"))
        {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        // More at once than its queue takes.
        for _ in 0..collaboration::QUEUE * 2 {
            app.rooms.broadcast(SESSION, &json!({ "type": "filler" }));
        }
        // A client that reads on, and answers the close with more of its own.
        let (mut reads, mut writes) = tokio::io::split(ours);
        let reading = tokio::spawn(async move {
            let mut buffer = [0; 4096];
            while reads.read(&mut buffer).await.is_ok_and(|read| read > 0) {}
        });
        tokio::time::sleep(Duration::from_millis(500)).await;
        let named = json!({ "action": "set_username", "username": "Late" }).to_string();
        let length = u8::try_from(named.len()).expect("a short message");
        let frame = [&[0x81, 0x80 | length, 0, 0, 0, 0], named.as_bytes()].concat();
        let goes_on = async {
            while writes.write_all(&frame).await.is_ok() {
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
        };
        let ended = tokio::time::timeout(CLOSE_GRACE * 3, goes_on).await;
        assert_eq!(viewer(&app, "v1")["username"], "Ann");
        ended.expect("its connection ends");
        served.await.expect("served");
        reading.await.expect("read");
    }

    /// A viewer's record.
    fn viewer(app: &Shared, token: &str) -> Value {
        session(app, SESSION)
            .and_then(|mut data| viewer_mut(&mut data, token).cloned())
            .unwrap_or(Value::Null)
    }

    #[tokio::test]
    async fn a_room_keeps_a_hundred_guests_who_are_not_in_it() {
        let state = tempfile::tempdir().expect("a directory");
        let app = room(state.path());
        let (mut first, _served) = join(&app, "v1");
        next_json(&mut first).await;
        let (left, served) = join(&app, "v2");
        drop(left);
        served.await.expect("served");
        let kept = || {
            session(&app, SESSION).expect("the room")["viewers"]
                .as_array()
                .map_or(0, Vec::len)
        };
        let visit = async || {
            answered(&app, &[("token", "readonly-invite")]).await;
            let data = session(&app, SESSION).expect("the room");
            let last = data["viewers"].as_array().expect("viewers").last().cloned();
            last.expect("a viewer")["token"]
                .as_str()
                .expect("a token")
                .to_owned()
        };
        // Who may come in at any moment is kept, however many they are.
        let early = visit().await;
        for _ in 0..MOST_AWAY + 20 {
            visit().await;
        }
        assert_eq!(kept(), MOST_AWAY + 23);
        for token in ["v1", "v2", &early] {
            assert_ne!(viewer(&app, token), Value::Null, "{token}");
        }
        // And who did not for long is not.
        app.rooms.all_away_for_long();
        let late = visit().await;
        assert_eq!(kept(), MOST_AWAY + 2);
        assert_eq!(viewer(&app, &early), Value::Null);
        for token in ["v1", &late] {
            assert_ne!(viewer(&app, token), Value::Null, "{token}");
        }
    }

    #[test]
    fn who_was_in_the_room_just_now_is_forgotten_last() {
        use collaboration::Kept;
        let kept = |token: &str| match token.as_bytes()[0] {
            b'a' => Kept::Left,
            b'b' => Kept::Expected,
            _ => Kept::Long,
        };
        let guests = |counts: [(&str, usize); 3]| -> Vec<Value> {
            counts
                .iter()
                .flat_map(|(kind, count)| {
                    (0..*count).map(move |index| json!({ "token": format!("{kind}{index}"), "admitted": *kind == "a" }))
                })
                .collect()
        };
        let forget = |mut viewers: Vec<Value>| {
            let streamed = forget_away(&mut viewers, |token| token == "a0", kept);
            let of = |kind: &str| {
                viewers
                    .iter()
                    .filter(|viewer| {
                        viewer["token"]
                            .as_str()
                            .is_some_and(|token| token.starts_with(kind))
                    })
                    .count()
            };
            (of("a"), of("b"), of("c"), streamed)
        };
        assert_eq!(
            forget(guests([("a", 3), ("b", 50), ("c", 60)])),
            (3, 50, 48, false)
        );
        assert_eq!(
            forget(guests([("a", 3), ("b", 200), ("c", 60)])),
            (3, 200, 0, false)
        );
        assert_eq!(
            forget(guests([("a", 3), ("b", 1500), ("c", 60)])),
            (3, 998, 0, false)
        );
        assert_eq!(
            forget(guests([("a", 1201), ("b", 50), ("c", 0)])),
            (1001, 0, 0, true)
        );
    }

    #[tokio::test]
    async fn a_guest_forgotten_while_the_stream_was_theirs_loses_it() {
        let state = tempfile::tempdir().expect("a directory");
        let app = room(state.path());
        let stand = selkies(&app).await;
        change(&app, SESSION, |record| {
            record["viewers"] = (0..MOST_AWAY + 1)
                .map(|index| json!({ "token": format!("g{index}"), "username": "G", "admitted": true }))
                .collect();
        });
        assert!(broadcast_token_state(&app, SESSION).await);
        answered(&app, &[("token", "readonly-invite")]).await;
        assert_eq!(viewer(&app, "g0"), Value::Null);
        let last = pushed(&stand).pop().expect("a table");
        assert!(last.get("g0").is_none() && last.get("g1").is_some());
        // And a socket whose guest was forgotten as it opened is not let in unnamed.
        let (mut late, served) = join(&app, "g0");
        let told = tokio::time::timeout(Duration::from_secs(5), late.next()).await;
        assert!(matches!(told, Ok(Some(Ok(message))) if message.is_close()));
        served.await.expect("served");
        assert!(app.rooms.held().get(SESSION).is_none());
    }

    #[tokio::test]
    async fn a_guest_who_is_back_as_their_leaving_is_settled_keeps_the_stream() {
        let state = tempfile::tempdir().expect("a directory");
        let app = room(state.path());
        let _stand = selkies(&app).await;
        let (mut guest, _served) = join(&app, "v1");
        until_state(&mut guest).await;
        for _ in 0..2 {
            settle(&app, SESSION, "v1").await;
            assert!(may_stream(&viewer(&app, "v1")));
        }
        settle(&app, SESSION, "v2").await;
        assert!(!may_stream(&viewer(&app, "v2")));
    }

    async fn until_state(client: &mut tokio_websockets::WebSocketStream<tokio::io::DuplexStream>) {
        while next_json(client).await["type"] != "state_update" {}
    }

    #[tokio::test]
    async fn a_guest_has_the_stream_from_their_join_to_a_while_after_they_left() {
        let state = tempfile::tempdir().expect("a directory");
        let app = room(state.path());
        let stand = selkies(&app).await;
        answered(&app, &[("token", "readonly-invite")]).await;
        let token = session(&app, SESSION).expect("the room")["viewers"][2]["token"]
            .as_str()
            .expect("a token")
            .to_owned();
        let holds = || {
            pushed(&stand)
                .pop()
                .is_some_and(|table| table.get(&token).is_some())
        };
        let (mut guest, served) = join(&app, &token);
        until_state(&mut guest).await;
        assert!(holds(), "before they are told of the room");
        drop(guest);
        served.await.expect("served");
        assert!(holds(), "a connection lost for a moment costs nothing");

        // Back in time, and gone once more: the time counts from the last leaving.
        let after = Duration::from_millis(300);
        lapse(&app, SESSION, &token, after);
        let (mut guest, served) = join(&app, &token);
        until_state(&mut guest).await;
        tokio::time::sleep(after * 2).await;
        assert!(holds(), "they are in the room");
        lapse(&app, SESSION, &token, after * 20);
        drop(guest);
        served.await.expect("served");
        lapse(&app, SESSION, &token, after);
        tokio::time::sleep(after * 3).await;
        assert!(!holds());
        assert!(!streams(&app, SESSION, &token).await);
        let (opened, _joined) = tokio::join!(streams(&app, SESSION, &token), async {
            tokio::time::sleep(after).await;
            join(&app, &token)
        });
        assert!(opened && holds(), "the two opened at once");
    }

    #[tokio::test]
    async fn the_guests_of_before_a_start_join_again_to_keep_the_stream() {
        let state = tempfile::tempdir().expect("a directory");
        let app = room(state.path());
        let _stand = selkies(&app).await;
        lapse_all(&app, Duration::from_millis(500));
        let (mut first, _served) = join(&app, "v1");
        until_state(&mut first).await;
        tokio::time::sleep(Duration::from_millis(1500)).await;
        assert!(may_stream(&viewer(&app, "v1")));
        assert!(!may_stream(&viewer(&app, "v2")));
    }

    #[tokio::test]
    async fn a_table_a_container_did_not_take_is_pushed_again() {
        let state = tempfile::tempdir().expect("a directory");
        let app = room(state.path());
        let tried = std::sync::Arc::new(AtomicU8::new(0));
        let tries = tried.clone();
        // It fails the two pushes that come first.
        let stand = crate::kubernetes::tests::Stand::start(std::sync::Arc::new(move |_: &_| {
            let status = if tries.fetch_add(1, Ordering::SeqCst) < 2 {
                500
            } else {
                200
            };
            crate::kubernetes::tests::Answer::Json(status, json!({}))
        }))
        .await;
        at_stand(&app, &stand);
        assert!(!broadcast_token_state(&app, SESSION).await);
        // Its page tries again, where the container would refuse the token for good.
        assert!(!streams(&app, SESSION, "v1").await);
        assert!(streams(&app, SESSION, "c").await);
        set_viewer(&app, SESSION, "v2", "admitted", json!(false));
        let last = async {
            while pushed(&stand)
                .last()
                .is_none_or(|table| table.get("v2").is_some())
            {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        };
        tokio::time::timeout(Duration::from_secs(10), last)
            .await
            .expect("pushed again");
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(!app.rooms.pushes(SESSION).again.load(Ordering::SeqCst));
    }

    #[tokio::test]
    async fn the_last_table_pushed_is_the_one_there_is() {
        let state = tempfile::tempdir().expect("a directory");
        let app = room(state.path());
        let stand = selkies(&app).await;
        let pushes: Vec<_> = (0..40)
            .map(|index| {
                let app = app.clone();
                tokio::spawn(async move {
                    set_viewer(&app, SESSION, "v1", "slot", json!(index % 4 + 1));
                    broadcast_token_state(&app, SESSION).await
                })
            })
            .collect();
        for push in pushes {
            assert!(push.await.expect("pushed"));
        }
        let now = collaboration::initial_tokens(&session(&app, SESSION).expect("the room"));
        assert_eq!(pushed(&stand).last(), Some(&now));
    }

    #[tokio::test]
    async fn messages_past_the_allowance_wait() {
        let state = tempfile::tempdir().expect("a directory");
        let app = room(state.path());
        let (mut one, _one_served) = join(&app, "v1");
        let (mut other, _other_served) = join(&app, "v2");
        next_json(&mut other).await;
        let sending = async {
            for index in 0..40 {
                let chat = json!({ "action": "send_chat_message", "message": format!("{index}"), "replyTo": { "no": "id" } });
                one.send(Message::text(chat.to_string()))
                    .await
                    .expect("sent");
            }
        };
        let started = std::time::Instant::now();
        let hearing = async {
            let mut heard = 0.0;
            while heard < 14.0 {
                let told = next_json(&mut other).await;
                if told["type"] == "chat_message" {
                    assert_eq!(told["replyTo"], Value::Null);
                    heard += 1.0;
                }
            }
        };
        tokio::join!(sending, hearing);
        // Ten at once, and two a second from then on.
        let least = Duration::from_secs_f64(4.0 / 2.0).mul_f64(0.9);
        assert!(started.elapsed() >= least, "{:?}", started.elapsed());
    }

    #[tokio::test]
    async fn a_room_is_told_its_people_so_often_and_of_the_last_change_always() {
        let state = tempfile::tempdir().expect("a directory");
        let app = room(state.path());
        let (mut one, _served) = join(&app, "v1");
        until_state(&mut one).await;
        let id = app.rooms.held()[SESSION].viewers["v1"].id;
        let started = std::time::Instant::now();
        for index in 0..201 {
            with_connection(&app, SESSION, "v1", false, id, |connection| {
                connection.camera = index % 2 == 0
            });
            broadcast_state(&app, SESSION);
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let mut lists = Vec::new();
        while let Ok(told) =
            tokio::time::timeout(Duration::from_millis(600), next_json(&mut one)).await
        {
            lists.push(told);
        }
        let most = 30.0 + 5.0 * started.elapsed().as_secs_f64();
        assert!(
            lists.len() > 30 && lists.len() as f64 <= most,
            "{}",
            lists.len()
        );
        assert_eq!(lists.last().expect("a list")["viewers"][1]["camera"], true);
    }

    #[tokio::test]
    async fn a_message_that_waited_past_its_sockets_end_is_not_told() {
        let state = tempfile::tempdir().expect("a directory");
        let app = room(state.path());
        let (mut other, _other_served) = join(&app, "v2");
        let (mut one, _served) = join(&app, "v1");
        until_state(&mut one).await;
        let mut heard = 0;
        for _ in 0..11 {
            let chat = json!({ "action": "send_chat_message", "message": "on" }).to_string();
            one.send(Message::text(chat)).await.expect("sent");
        }
        while heard < 10 {
            heard += usize::from(next_json(&mut other).await["type"] == "chat_message");
        }
        // The eleventh waits half a second, and the place goes to another socket meanwhile.
        let (_later, _later_served) = join(&app, "v1");
        while let Ok(told) =
            tokio::time::timeout(Duration::from_secs(2), next_json(&mut other)).await
        {
            heard += usize::from(told["type"] == "chat_message");
        }
        assert_eq!(heard, 10);
    }

    #[tokio::test]
    async fn another_connection_brings_no_allowance_of_its_own() {
        let state = tempfile::tempdir().expect("a directory");
        let app = room(state.path());
        let (mut other, _other_served) = join(&app, "v2");
        let started = std::time::Instant::now();
        let sending = async {
            for _ in 0..3 {
                let (mut one, _served) = join(&app, "v1");
                until_state(&mut one).await;
                for _ in 0..5 {
                    let chat = json!({ "action": "send_chat_message", "message": "again" });
                    one.send(Message::text(chat.to_string()))
                        .await
                        .expect("sent");
                }
                let mut own = 0;
                while own < 5 {
                    own += usize::from(next_json(&mut one).await["type"] == "chat_message");
                }
            }
        };
        let hearing = async { while next_json(&mut other).await["type"] != "never" {} };
        tokio::select! { () = sending => {}, () = hearing => {} }
        let least = Duration::from_secs_f64(5.0 / 2.0).mul_f64(0.9);
        assert!(started.elapsed() >= least, "{:?}", started.elapsed());

        let socket = vec![
            ("x-sealskin-secret", app.proxy_secret.clone()),
            ("upgrade", "websocket".to_owned()),
            ("connection", "upgrade".to_owned()),
            ("sec-websocket-version", "13".to_owned()),
            ("sec-websocket-key", "dGhlIHNhbXBsZSBub25jZQ==".to_owned()),
        ];
        let connect = async |token: &str| {
            let path = format!("/ws/room/{SESSION}?token={token}");
            super::super::super::tests::call_full(&app, "GET", &path, &socket, "")
                .await
                .0
        };
        let mut answers = Vec::new();
        for _ in 0..30 {
            answers.push(connect("v1").await);
        }
        assert_ne!(answers[0], StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(answers[29], StatusCode::SERVICE_UNAVAILABLE);
        assert_ne!(connect("v2").await, StatusCode::SERVICE_UNAVAILABLE);
    }

    #[tokio::test]
    async fn media_past_the_allowance_is_dropped() {
        let state = tempfile::tempdir().expect("a directory");
        let app = room(state.path());
        let (mut one, _one_served) = join(&app, "v1");
        let (mut other, _other_served) = join(&app, "v2");
        next_json(&mut other).await;
        let own = app.rooms.held()[SESSION].viewers["v1"].public_id.clone();
        let started = std::time::Instant::now();
        let sending = async {
            for index in 0..3000 {
                // Every tenth is of no kind the room has.
                let kind = if index % 10 == 0 { 9 } else { 2 };
                let packet = [own.as_bytes(), &[kind, 0, 1]].concat();
                one.send(Message::binary(packet)).await.expect("sent");
            }
        };
        let mut relayed = 0;
        let hearing = async {
            while let Ok(Some(Ok(message))) =
                tokio::time::timeout(Duration::from_millis(700), other.next()).await
            {
                if message.is_binary() {
                    assert_eq!(message.as_payload()[8], 2);
                    relayed += 1;
                }
            }
        };
        tokio::join!(sending, hearing);
        let most = 1000.0 + 300.0 * started.elapsed().as_secs_f64();
        assert!(relayed >= 500, "{relayed}");
        assert!(f64::from(relayed) <= most, "{relayed} past {most}");
    }

    #[tokio::test]
    async fn everyone_in_a_room_goes_by_a_name_of_their_own() {
        let state = tempfile::tempdir().expect("a directory");
        let app = room(state.path());
        let (_two, _two_served) = join(&app, "v2");
        let rename = async |name: &str| {
            let (mut one, _served) = join(&app, "v1");
            for message in [
                json!({ "action": "set_username", "username": name }),
                json!({ "action": "send_chat_message", "message": "done" }),
            ] {
                one.send(Message::text(message.to_string()))
                    .await
                    .expect("sent");
            }
            while next_json(&mut one).await["type"] != "chat_message" {}
            viewer(&app, "v1")["username"].clone()
        };
        for kept in ["Controller", "con\u{200b}troller", "\u{200d}"] {
            assert_eq!(rename(kept).await, "Ann", "{kept}");
        }
        // The page, which shows what was asked for, is told what the name is.
        let (mut one, _served) = join(&app, "v1");
        until_state(&mut one).await;
        for asked in ["Controller", "Ann"] {
            let asked = json!({ "action": "set_username", "username": asked }).to_string();
            one.send(Message::text(asked)).await.expect("sent");
            until_state(&mut one).await;
        }
        assert_eq!(rename("b\u{202e}O").await, "bO (2)");
        // A name the record had before they came in is held to the same.
        for (kept, shown) in [("Bo", "Bo (2)"), ("Controller", "User-")] {
            set_viewer(&app, SESSION, "v1", "username", json!(kept));
            let (mut one, _served) = join(&app, "v1");
            until_state(&mut one).await;
            let name = viewer(&app, "v1")["username"].clone();
            assert!(
                name.as_str().is_some_and(|name| name.starts_with(shown)),
                "{name}"
            );
        }
    }
}
