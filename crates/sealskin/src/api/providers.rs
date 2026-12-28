// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The identity providers' routes of the Python server's `routers/sso.py`: OpenID Connect and
//! SAML 2.0 flows, their logouts, this server's SAML metadata, and the registration of a finished
//! flow's grant.
//!
//! A flow is started here and finished here: an OpenID Connect callback exchanges its code and
//! hands the web app a grant, which the browser that went through the provider registers for a
//! sign-in. A SAML assertion arrives cross-site, where the flow's SameSite=Lax cookie is
//! withheld, so it is checked at the consumer ([`crate::sso::saml`]) and redeemed one redirect
//! later in the browser's own request, which carries the cookie.

use axum::body::Bytes;
use axum::extract::{Request, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde::Deserialize;

use super::auth::{http_date, model_body, now_seconds, with_cookie};
use super::credentials::same_origin;
use super::{HttpError, Shared, header_text};
use crate::form::{Field, Kind};
use crate::server::App;
use crate::sso::{oidc, saml};

const FLOW_COOKIE: &str = COOKIE;
const SAMLP: &str = "urn:oasis:names:tc:SAML:2.0:protocol";
const MD: &str = "urn:oasis:names:tc:SAML:2.0:metadata";
const REDIRECT: &str = "urn:oasis:names:tc:SAML:2.0:bindings:HTTP-Redirect";
const POST: &str = "urn:oasis:names:tc:SAML:2.0:bindings:HTTP-POST";

use crate::sso::provider::{self, COOKIE, Failure};

/// The flow cookie taken back, as Starlette's `delete_cookie` writes it.
fn flow_cookie_deleted() -> String {
    format!(
        "{FLOW_COOKIE}=\"\"; expires={}; Max-Age=0; Path=/api/auth/; SameSite=lax",
        http_date(now_seconds())
    )
}

/// Send the browser to the web app with `fragment`.
fn to_app(fragment: &str) -> Response {
    (
        StatusCode::SEE_OTHER,
        [(
            header::LOCATION,
            HeaderValue::from_str(&format!("/#{fragment}"))
                .unwrap_or_else(|_| HeaderValue::from_static("/")),
        )],
    )
        .into_response()
}

/// Log a refused sign-in and send the browser to the web app with its code, ending the flow's
/// cookie.
fn failed(why: &str, code: &str) -> Response {
    log::warn!(
        "Refused an identity provider sign-in: {}",
        crate::users::python_repr(why)
    );
    with_cookie(to_app(&format!("sso-error={code}")), &flow_cookie_deleted())
}

/// What a failed exchange answers on a route the browser follows: the code it is sent back
/// with, or the 500 that is no refusal.
fn refused_flow(failure: &Failure) -> Response {
    match failure {
        Failure::Unhandled(why) => super::apps::unhandled(why),
        refused => failed(&refused.to_string(), refused.code()),
    }
}

/// The base address the browser reached this server on; `public_url` where it is set.
pub(super) fn base_url(app: &Shared, request: &Request) -> String {
    let public = app.settings.public_url.trim_end_matches('/');
    if public.is_empty() {
        format!(
            "{}://{}",
            super::scheme_of(request),
            header_text(request.headers(), "host").unwrap_or_default()
        )
    } else {
        public.to_owned()
    }
}

/// Start a provider flow bound to this browser by a cookie and send the browser to the provider.
async fn begin(app: &Shared, base: String, secure: bool, saml: bool) -> Response {
    let binding = crate::application_keys::token_urlsafe(32);
    let started = if saml {
        provider::saml_start(&app.settings, &app.sso_flows, &base, &binding).await
    } else {
        provider::oidc_start(&app.settings, &app.sso_flows, &base, &binding).await
    };
    let url = match started {
        Ok(url) => url,
        Err(failure) => return refused_flow(&failure),
    };
    let Ok(location) = HeaderValue::from_str(&url) else {
        return super::apps::unhandled("the provider's address is no header value");
    };
    let secure = if secure { "; Secure" } else { "" };
    #[expect(clippy::cast_possible_truncation, reason = "a whole number of seconds")]
    let seconds = provider::FLOW_SECONDS as i64;
    with_cookie(
        (StatusCode::SEE_OTHER, [(header::LOCATION, location)]).into_response(),
        &format!(
            "{COOKIE}={binding}; HttpOnly; Max-Age={seconds}; Path=/api/auth/; SameSite=lax{secure}"
        ),
    )
}

/// `GET /api/auth/oidc/login`.
pub(super) async fn oidc_login(State(app): State<Shared>, request: Request) -> Response {
    let (base, secure) = (
        base_url(&app, &request),
        super::scheme_of(&request) == "https",
    );
    begin(&app, base, secure, false).await
}

/// `GET /api/auth/saml/login`.
pub(super) async fn saml_login(State(app): State<Shared>, request: Request) -> Response {
    let (base, secure) = (
        base_url(&app, &request),
        super::scheme_of(&request) == "https",
    );
    begin(&app, base, secure, true).await
}

#[derive(Deserialize)]
pub(super) struct Callback {
    #[serde(default)]
    state: String,
    #[serde(default)]
    code: String,
    #[serde(default)]
    error: String,
}

/// `GET /api/auth/oidc/callback`: finish an OpenID Connect flow in the browser that started it
/// and hand the web app its grant.
pub(super) async fn oidc_callback(
    State(app): State<Shared>,
    headers: HeaderMap,
    super::LastQuery(callback): super::LastQuery<Callback>,
) -> Response {
    if !callback.error.is_empty() {
        return failed(
            &format!(
                "the provider answered {}",
                crate::users::python_repr(&callback.error)
            ),
            "refused",
        );
    }
    let binding = super::credentials::cookie(&headers, COOKIE).unwrap_or_default();
    let finished = async {
        let flow = app.sso_flows.take(&callback.state, "oidc")?;
        provider::check_binding(flow["binding"].as_str().unwrap_or_default(), binding)?;
        let asserted = oidc::finish(&app.settings, &app.sso_flows, &flow, &callback.code).await?;
        let directory = app
            .users
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        oidc::identity(&directory, &app.settings, asserted)
    };
    match finished.await {
        Ok(identity) => to_app(&format!(
            "sso={}",
            app.sso_flows.issue_grant(identity, binding)
        )),
        Err(failure) => refused_flow(&failure),
    }
}

/// Refresh the OpenID Connect sign-in a request's cookie names where one is due, as the Python
/// server's `sso.current` does before it answers: one request at a time asks the provider. The
/// groups it names now, or the end it gives, go on the user's record too, by which the
/// application keys are judged.
pub(super) async fn refresh(app: &App, headers: &HeaderMap) {
    let Some(token) = super::credentials::cookie(headers, crate::sso::SESSION_COOKIE)
        .filter(|token| !token.is_empty())
    else {
        return;
    };
    let kid = crate::sso::session_id(token);
    if refresh_due(app, &kid).is_some() {
        check(app, &kid, false).await;
    }
}

/// How long a request with an application key waits for a refresh, from the refresh's start.
const KEY_WAIT: std::time::Duration = std::time::Duration::from_secs(3);

/// Refresh the OpenID Connect sign-in of an application key's user where the provider last
/// answered for it too long ago ([`crate::sso::KEY_CHECK_SECONDS`]), so that a key does not keep a
/// group its user left while no browser of theirs asks. Whether it was done within [`KEY_WAIT`],
/// and the key is to be judged again; the refresh goes on by itself otherwise, since a provider
/// that rotates refresh tokens may have spent the old one.
pub(super) async fn refresh_for_key(app: &Shared, username: &str) -> bool {
    let due = |app: &App, username: &str| {
        app.sign_ins
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .key_check_due(username)
    };
    let running = app.sso_flows.key_check(username, || {
        due(app, username)?;
        let (running, done) = tokio::sync::watch::channel(());
        let (app, username) = (app.clone(), username.to_owned());
        tokio::spawn(async move {
            // A sign-in the provider ended leaves the user's next one to ask with.
            while let Some(kid) = due(&app, &username) {
                check(&app, &kid, true).await;
            }
            drop(running);
        });
        Some(done)
    });
    let Some((began, mut done)) = running else {
        return false;
    };
    tokio::time::timeout_at((began + KEY_WAIT).into(), done.changed())
        .await
        .is_ok()
}

fn refresh_due(app: &App, kid: &str) -> Option<serde_json::Map<String, serde_json::Value>> {
    app.sign_ins
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .refresh_due(kid)
}

/// Refresh the sign-in kept under `kid` where it is still due once no other request does.
async fn check(app: &App, kid: &str, for_key: bool) {
    let lock = app.sso_flows.refreshing(kid);
    {
        let _held = lock.lock().await;
        if let Some(record) = refresh_due(app, kid) {
            let outcome = oidc::refresh(&app.settings, &app.sso_flows, &record).await;
            let admin = outcome.groups.as_ref().is_some_and(|groups| {
                let groups: Vec<serde_json::Value> = groups
                    .iter()
                    .map(|group| serde_json::json!(group))
                    .collect();
                app.users
                    .read()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .in_admin_group(&groups)
            });
            #[expect(clippy::cast_precision_loss, reason = "seconds")]
            let max_age = app.settings.sso_max_age_seconds as f64;
            let username = record
                .get("username")
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default();
            let (ended, groups) = (outcome.ended.is_some(), outcome.groups.clone());
            // Where a key asked, another browser's sign-in that lasts still counts for the keys.
            let signed_in = {
                let mut sign_ins = app
                    .sign_ins
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                sign_ins.refreshed(kid, outcome, admin, max_age, for_key);
                for_key && sign_ins.lasts_for(username)
            };
            let mut directory = app
                .users
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let noted = if ended && signed_in {
                Ok(())
            } else if ended {
                directory.end_web_sign_in(username)
            } else if let Some(groups) = groups {
                directory.note_provider_groups(username, &groups)
            } else {
                Ok(())
            };
            if let Err(error) = noted {
                log::warn!("Could not note what the provider said of '{username}': {error}");
            }
        }
    }
    drop(lock);
    app.sso_flows.refreshed(kid);
}

/// A form's fields; 400 for a multipart body that is none, as Starlette answers it.
fn form(
    headers: &HeaderMap,
    body: &[u8],
) -> Result<std::collections::HashMap<String, String>, Response> {
    super::forms::fields(headers, body)
        .map_err(|why| HttpError::new(StatusCode::BAD_REQUEST, &why).into_response())
}

/// `POST /api/auth/saml/acs`: check the provider's Response for a flow this server started and
/// send the browser on to redeem its ticket.
pub(super) async fn saml_acs(
    State(app): State<Shared>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let fields = match form(&headers, &body) {
        Ok(fields) => fields,
        Err(refused) => return refused,
    };
    let text = |name: &str| fields.get(name).map_or("", String::as_str);
    let checked = async {
        let flow = app.sso_flows.take(text("RelayState"), "saml")?;
        let document = base64::Engine::decode(
            &base64::engine::general_purpose::STANDARD,
            text("SAMLResponse"),
        )
        .map_err(|_| Failure::Refused("failed", "the response is not base64".into()))?;
        let binding = flow
            .get("binding")
            .and_then(|value| value.as_str())
            .unwrap_or_default()
            .to_owned();
        let reading = app.clone();
        let (asserted, _) = provider::verified(&app, move |idp| {
            let expected = saml::Expected::of(&flow);
            saml::read_assertion(
                &document,
                &expected,
                idp,
                &reading.settings,
                &reading.sso_flows,
                crate::running::now(),
            )
        })
        .await?;
        let identity = {
            let directory = app
                .users
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            oidc::identity(&directory, &app.settings, asserted)?
        };
        Ok::<String, Failure>(app.sso_flows.issue_ticket(identity, &binding))
    };
    match checked.await {
        Ok(ticket) => {
            match HeaderValue::from_str(&format!("/api/auth/saml/done?ticket={ticket}")) {
                Ok(location) => {
                    (StatusCode::SEE_OTHER, [(header::LOCATION, location)]).into_response()
                }
                Err(_) => super::apps::unhandled("the ticket is no header value"),
            }
        }
        Err(failure) => refused_flow(&failure),
    }
}

#[derive(Deserialize)]
pub(super) struct Done {
    #[serde(default)]
    ticket: String,
}

/// `GET /api/auth/saml/done`: redeem the consumer's ticket in the browser that started the flow
/// and hand the web app its grant.
pub(super) async fn saml_done(
    State(app): State<Shared>,
    headers: HeaderMap,
    super::LastQuery(done): super::LastQuery<Done>,
) -> Response {
    let binding = super::credentials::cookie(&headers, COOKIE).unwrap_or_default();
    match app.sso_flows.take_ticket(&done.ticket, binding) {
        Ok(identity) => to_app(&format!(
            "sso={}",
            app.sso_flows.issue_grant(identity, binding)
        )),
        Err(failure) => refused_flow(&failure),
    }
}

fn no_store(status: StatusCode) -> Response {
    let mut response = status.into_response();
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

/// End the sign-ins a provider's logout names, and their users' web sign-in stamps.
/// End the sign-ins `ends` picks; `name_id` is the SAML subject a logout request named.
fn end_sign_ins(
    app: &Shared,
    ends: impl Fn(&serde_json::Value) -> bool,
    name_id: Option<Option<&str>>,
) {
    let ended = app
        .sign_ins
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .end_where(ends);
    if ended.is_empty() {
        return;
    }
    match name_id {
        Some(name_id) => crate::log_as!(
            "app.sso",
            info,
            "The identity provider ended {} sign-in(s) of {}.",
            ended.len(),
            name_id.map_or_else(|| "None".to_owned(), crate::users::python_repr)
        ),
        None => crate::log_as!(
            "app.sso",
            info,
            "The identity provider ended {} sign-in(s).",
            ended.len()
        ),
    }
    let mut directory = app
        .users
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    for username in ended {
        if let Err(error) = directory.end_web_sign_in(&username) {
            log::warn!("Could not record the end of the web sign-in of '{username}': {error}");
        }
    }
}

/// `POST /api/auth/oidc/backchannel-logout`.
pub(super) async fn oidc_backchannel_logout(
    State(app): State<Shared>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let fields = match form(&headers, &body) {
        Ok(fields) => fields,
        Err(refused) => return refused,
    };
    let token = fields.get("logout_token").map_or("", String::as_str);
    match provider::backchannel_logout(&app.settings, &app.sso_flows, token).await {
        Ok(ends) => {
            end_sign_ins(&app, ends, None);
            no_store(StatusCode::OK)
        }
        Err(Failure::Unhandled(why)) => super::apps::unhandled(&why),
        Err(failure) => {
            log::warn!(
                "Refused a logout token: {}",
                crate::users::python_repr(&failure.to_string())
            );
            no_store(StatusCode::BAD_REQUEST)
        }
    }
}

#[derive(Deserialize)]
pub(super) struct FrontChannel {
    #[serde(default)]
    iss: String,
    #[serde(default)]
    sid: String,
}

/// `GET /api/auth/oidc/frontchannel-logout`: an empty page whatever it names.
pub(super) async fn oidc_frontchannel_logout(
    State(app): State<Shared>,
    super::LastQuery(logout): super::LastQuery<FrontChannel>,
) -> Response {
    match provider::frontchannel_logout(&app.settings, &app.sso_flows, &logout.iss, &logout.sid)
        .await
    {
        Ok(Some(ends)) => end_sign_ins(&app, ends, None),
        Ok(None) => {}
        Err(Failure::Unhandled(why)) => return super::apps::unhandled(&why),
        Err(failure) => log::warn!(
            "Could not act on a front-channel logout: {}",
            crate::users::python_repr(&failure.to_string())
        ),
    }
    let mut response = no_store(StatusCode::OK);
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/html; charset=utf-8"),
    );
    response
}

/// `GET` and `POST /api/auth/saml/slo`: a logout request of the provider, answered by sending
/// the browser back to it.
pub(super) async fn saml_logout(State(app): State<Shared>, request: Request) -> Response {
    let base = base_url(&app, &request);
    let query = request.uri().query().unwrap_or_default().to_owned();
    let fields = if request.method() == Method::POST {
        let headers = request.headers().clone();
        let body = axum::body::to_bytes(request.into_body(), 1 << 20)
            .await
            .unwrap_or_default();
        match form(&headers, &body) {
            Ok(fields) => fields,
            Err(refused) => return refused,
        }
    } else {
        std::collections::HashMap::new()
    };
    match provider::saml_logout(&app, &base, &query, &fields).await {
        Ok((ends, url, name_id)) => {
            end_sign_ins(&app, ends, Some(name_id.as_deref()));
            match HeaderValue::from_str(&url) {
                Ok(location) => {
                    (StatusCode::SEE_OTHER, [(header::LOCATION, location)]).into_response()
                }
                Err(_) => super::apps::unhandled("the provider's address is no header value"),
            }
        }
        Err(Failure::Unhandled(why)) => super::apps::unhandled(&why),
        Err(failure) => {
            log::warn!(
                "Refused a logout request: {}",
                crate::users::python_repr(&failure.to_string())
            );
            HttpError::new(StatusCode::BAD_REQUEST, failure.code()).into_response()
        }
    }
}

/// Text in an XML attribute as Python's `quoteattr` writes it, quotes included.
pub(crate) fn quoteattr(text: &str) -> String {
    let escaped = text
        .replace('&', "&amp;")
        .replace('>', "&gt;")
        .replace('<', "&lt;")
        .replace('\n', "&#10;")
        .replace('\r', "&#13;")
        .replace('\t', "&#9;");
    if !escaped.contains('"') {
        format!("\"{escaped}\"")
    } else if !escaped.contains('\'') {
        format!("'{escaped}'")
    } else {
        format!("\"{}\"", escaped.replace('"', "&quot;"))
    }
}

/// `GET /api/auth/saml/metadata`: what an administrator registers this server with at the
/// provider, at `public_url` or the address the browser used.
pub(super) async fn saml_metadata(State(app): State<Shared>, request: Request) -> Response {
    let base = base_url(&app, &request);
    let entity = quoteattr(&format!("{base}/api/auth/saml/metadata"));
    let slo = quoteattr(&format!("{base}/api/auth/saml/slo"));
    let acs = quoteattr(&format!("{base}/api/auth/saml/acs"));
    let text = format!(
        "<md:EntityDescriptor xmlns:md=\"{MD}\" entityID={entity}>\
         <md:SPSSODescriptor AuthnRequestsSigned=\"false\" WantAssertionsSigned=\"true\" \
         protocolSupportEnumeration=\"{SAMLP}\">\
         <md:SingleLogoutService Binding=\"{REDIRECT}\" Location={slo}/>\
         <md:SingleLogoutService Binding=\"{POST}\" Location={slo}/>\
         <md:NameIDFormat>urn:oasis:names:tc:SAML:1.1:nameid-format:unspecified</md:NameIDFormat>\
         <md:AssertionConsumerService Binding=\"{POST}\" Location={acs} index=\"0\" isDefault=\"true\"/>\
         </md:SPSSODescriptor></md:EntityDescriptor>"
    );
    (
        [(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/samlmetadata+xml"),
        )],
        text,
    )
        .into_response()
}

/// `POST /api/auth/register`: start the sign-in a finished flow granted, in the browser that went
/// through the provider, the user made or bound as the sign-in vouches.
pub(super) async fn register(
    State(app): State<Shared>,
    method: Method,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, HttpError> {
    let request = model_body(
        &headers,
        &body,
        "SignInRegistrationRequest",
        &[Field::required("grant", Kind::Text).length(0, 128)],
    )?;
    if !app.via_proxy(header_text(&headers, "x-sealskin-secret"))
        || !same_origin(&app, &method, &headers)
    {
        return Err(HttpError::new(
            StatusCode::FORBIDDEN,
            "Sign in from the web app, over HTTPS.",
        ));
    }
    let refused = |failure: Failure| {
        log::warn!(
            "Refused a sign-in: {}",
            crate::users::python_repr(&failure.to_string())
        );
        HttpError::new(StatusCode::BAD_REQUEST, failure.code())
    };
    let binding = super::credentials::cookie(&headers, COOKIE).unwrap_or_default();
    let identity = app
        .sso_flows
        .take_grant(request["grant"].as_str().unwrap_or_default(), binding)
        .map_err(refused)?;
    let text = |name: &str| {
        identity
            .get(name)
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default()
            .to_owned()
    };
    let (username, via, subject) = (text("username"), text("via"), text("subject"));
    let groups = oidc::groups(identity.get("groups"));
    let ensured = {
        let mut directory = app
            .users
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        oidc::admit(&directory, identity.get("username"), &subject).map_err(refused)?;
        directory.ensure_user(
            &username,
            &via,
            &subject,
            &groups,
            app.settings.sso_create_users,
            app.settings.sso_hold_new_users,
        )
    };
    match ensured {
        Ok(crate::users::Ensured::NoAccount(why)) => {
            return Err(refused(Failure::Refused("noAccount", why)));
        }
        Ok(crate::users::Ensured::Created { held: true, groups }) => crate::audit::record(
            &app.settings.node_state_path,
            "user_held",
            &username,
            &[
                ("via", serde_json::json!(via)),
                ("groups", serde_json::json!(groups)),
            ],
        ),
        Ok(_) => {}
        Err(crate::users::Refused::Invalid(why)) => {
            return Err(refused(Failure::Refused("refused", why)));
        }
        Err(crate::users::Refused::Failed(error)) => {
            return Err(super::accounts::internal(&error.to_string()));
        }
    }
    let token = app
        .sign_ins
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .open_session(&identity)
        .map_err(|error| super::accounts::internal(&error.to_string()))?;
    let expires = identity.get("expires").cloned().unwrap_or_default();
    if let Err(error) = app
        .users
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .note_web_sign_in(&username, expires.as_f64().unwrap_or(0.0), true)
    {
        log::warn!("Could not note the web sign-in of '{username}': {error}");
    }
    let response = super::answer(
        StatusCode::OK,
        &serde_json::json!({ "username": username, "via": via, "expires": expires }),
    );
    let response = with_cookie(response, &flow_cookie_deleted());
    Ok(with_cookie(
        response,
        &super::auth::session_cookie(&token, &via),
    ))
}

#[cfg(test)]
pub(crate) mod tests;
