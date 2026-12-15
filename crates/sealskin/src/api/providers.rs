// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The identity providers' routes of the Python server's `routers/sso.py`: OpenID Connect and
//! SAML 2.0 flows, their logouts, this server's SAML metadata, and the registration of a finished
//! flow's grant.
//!
//! A flow is started here and finished here, so a callback, an assertion, a ticket, or a grant
//! that names none this server started is refused as the Python server refuses one it never
//! issued, and the metadata is this server's own. What needs the provider itself, starting a flow
//! or checking a logout, is refused as the Python server refuses it where no provider is
//! configured, and answered 501 where one is: the exchanges with a provider are not ported yet.

use axum::body::Bytes;
use axum::extract::{Query, Request, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde::Deserialize;

use super::auth::{http_date, model_body, now_seconds, with_cookie};
use super::credentials::same_origin;
use super::{HttpError, Shared, header_text};
use crate::form::{Field, Kind};

/// The cookie that binds a provider flow to the browser that started it.
const FLOW_COOKIE: &str = "sealskin_sso";
const SAMLP: &str = "urn:oasis:names:tc:SAML:2.0:protocol";
const MD: &str = "urn:oasis:names:tc:SAML:2.0:metadata";
const REDIRECT: &str = "urn:oasis:names:tc:SAML:2.0:bindings:HTTP-Redirect";
const POST: &str = "urn:oasis:names:tc:SAML:2.0:bindings:HTTP-POST";

fn unported() -> HttpError {
    HttpError::new(
        StatusCode::NOT_IMPLEMENTED,
        "This server does not exchange messages with an identity provider yet.",
    )
}

fn oidc_configured(app: &Shared) -> bool {
    !app.settings.oidc_issuer.is_empty() && !app.settings.oidc_client_id.is_empty()
}

fn saml_configured(app: &Shared) -> bool {
    !app.settings.saml_metadata_url.is_empty()
}

/// Send the browser to the web app with the code of what went wrong, ending the flow's cookie.
fn failed(code: &str) -> Response {
    log::warn!("Refused an identity provider sign-in: {code:?}");
    let response = (
        StatusCode::SEE_OTHER,
        [(
            header::LOCATION,
            HeaderValue::from_str(&format!("/#sso-error={code}"))
                .unwrap_or_else(|_| HeaderValue::from_static("/")),
        )],
    )
        .into_response();
    with_cookie(
        response,
        &format!(
            "{FLOW_COOKIE}=\"\"; expires={}; Max-Age=0; Path=/api/auth/; SameSite=lax",
            http_date(now_seconds())
        ),
    )
}

/// `GET /api/auth/oidc/login`.
pub(super) async fn oidc_login(State(app): State<Shared>) -> Result<Response, HttpError> {
    if oidc_configured(&app) {
        return Err(unported());
    }
    Ok(failed("notConfigured"))
}

/// `GET /api/auth/saml/login`.
pub(super) async fn saml_login(State(app): State<Shared>) -> Result<Response, HttpError> {
    if saml_configured(&app) {
        return Err(unported());
    }
    Ok(failed("notConfigured"))
}

#[derive(Deserialize)]
pub(super) struct Callback {
    #[serde(default)]
    error: String,
}

/// `GET /api/auth/oidc/callback`: a provider's error is refused; any other names no flow this
/// server started.
pub(super) async fn oidc_callback(Query(callback): Query<Callback>) -> Response {
    if callback.error.is_empty() {
        failed("expired")
    } else {
        failed("refused")
    }
}

/// `POST /api/auth/saml/acs` and `GET /api/auth/saml/done`: an assertion or ticket of no flow
/// this server started.
pub(super) async fn saml_expired() -> Response {
    failed("expired")
}

fn no_store(status: StatusCode) -> Response {
    let mut response = status.into_response();
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

/// `POST /api/auth/oidc/backchannel-logout`.
pub(super) async fn oidc_backchannel_logout(
    State(app): State<Shared>,
) -> Result<Response, HttpError> {
    if oidc_configured(&app) {
        return Err(unported());
    }
    log::warn!("Refused a logout token: 'notConfigured'");
    Ok(no_store(StatusCode::BAD_REQUEST))
}

/// `GET /api/auth/oidc/frontchannel-logout`: an empty page whatever it names.
pub(super) async fn oidc_frontchannel_logout(
    State(app): State<Shared>,
) -> Result<Response, HttpError> {
    if oidc_configured(&app) {
        return Err(unported());
    }
    let mut response = no_store(StatusCode::OK);
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/html; charset=utf-8"),
    );
    Ok(response)
}

/// `GET` and `POST /api/auth/saml/slo`.
pub(super) async fn saml_logout(State(app): State<Shared>) -> HttpError {
    if saml_configured(&app) {
        return unported();
    }
    log::warn!("Refused a logout request: 'notConfigured'");
    HttpError::new(StatusCode::BAD_REQUEST, "notConfigured")
}

/// Text in an XML attribute as Python's `quoteattr` writes it, quotes included.
pub(super) fn quoteattr(text: &str) -> String {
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
    let public = app.settings.public_url.trim_end_matches('/');
    let base = if public.is_empty() {
        format!(
            "{}://{}",
            super::scheme_of(&request),
            header_text(request.headers(), "host").unwrap_or_default()
        )
    } else {
        public.to_owned()
    };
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

/// `POST /api/auth/register`: the grant of a finished flow, in the browser that went through it;
/// this server issues none yet, so every grant is one never issued.
pub(super) async fn register(
    State(app): State<Shared>,
    method: Method,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, HttpError> {
    model_body(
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
    log::warn!("Refused a sign-in: 'the grant was spent or never issued'");
    Err(HttpError::new(StatusCode::BAD_REQUEST, "expired"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_attribute_is_quoted_as_python_quotes_it() {
        assert_eq!(
            quoteattr("https://a/b?x=1&y=2"),
            "\"https://a/b?x=1&amp;y=2\""
        );
        assert_eq!(quoteattr("say \"hi\""), "'say \"hi\"'");
        assert_eq!(quoteattr("both \" and '"), "\"both &quot; and '\"");
    }
}
