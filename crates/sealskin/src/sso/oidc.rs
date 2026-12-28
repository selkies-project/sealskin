// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! An OpenID Connect sign-in's end with the provider, as the Python server's `sso` has it: the code
//! exchanged at the token endpoint with this client's credentials, the ID token checked (its
//! signature by aws-lc with the provider's key, its claims as PyJWT checks them, the flow's
//! nonce), the user name and groups the ID token leaves out read from UserInfo for the same
//! account, and the identity a grant carries; and a sign-in's refresh with its refresh token.
//!
//! The token request carries the refresh token and may carry the client secret: it follows a
//! redirect only to the same origin with the request as it was (307 or 308), at most four times.

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use serde_json::{Map, Value, json};

use super::provider::{self, Failure, Flows, refused};
use crate::config_store::python_str;
use crate::settings::Settings;
use crate::users::{self, Directory};

/// Seconds an OpenID Connect sign-in this short for want of a refresh token is said to be.
const SHORT_SIGN_IN_SECONDS: f64 = 3600.0;
const TIMEOUT: Duration = Duration::from_secs(10);
const HOPS: usize = 4;

/// The record's field that says whether the provider names the sign-in's groups at UserInfo: its ID
/// token left them out, or UserInfo has named them since. An answer without the claim is then no
/// group, as some providers leave an empty claim out.
pub(super) const USERINFO_GROUPS: &str = "oidc_userinfo_groups";

static SHORT_SIGN_IN_LOGGED: Mutex<Option<Instant>> = Mutex::new(None);
/// Whether the provider last took credentials encoded where it refused them as written.
static ENCODED: AtomicBool = AtomicBool::new(false);

/// What a token request failed with.
#[derive(Debug)]
pub enum TokenFailure {
    /// The provider refused the grant (400 or 401): the sign-in is over.
    Ended(String),
    /// It refused this client's ID or secret, which ends the sign-in as well.
    Client(String),
    /// It could not be reached, failed otherwise, or answered what is no JSON.
    Failed(String),
}

impl std::fmt::Display for TokenFailure {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Ended(why) | Self::Client(why) | Self::Failed(why) => formatter.write_str(why),
        }
    }
}

fn text(doc: &Map<String, Value>, name: &str) -> Option<String> {
    doc.get(name).map(python_str)
}

/// A key of the provider's configuration Python indexes: its plain 500 where it is missing.
fn needed(doc: &Map<String, Value>, name: &str) -> Result<String, Failure> {
    text(doc, name).ok_or_else(|| Failure::Unhandled(format!("KeyError: '{name}'")))
}

/// The scheme, host, and port of an address, the default port spelled out.
fn origin(url: &url::Url) -> (String, String, Option<u16>) {
    (
        url.scheme().to_owned(),
        url.host_str().unwrap_or_default().to_lowercase(),
        url.port_or_known_default(),
    )
}

/// The client as HTTP Basic carries it, as written and form-encoded (RFC 6749, 2.3.1), one of
/// them where they are the same. Keycloak, Dex, Pocket ID, and Authelia decode the pair, so a `+`
/// or `%` written as it is reaches them changed; Tinyauth and Authentik before 2026.2 do not. The
/// one the provider took last comes first. `%20` for a space reads the same to a decoder that
/// knows no `+`.
fn basic_pairs(id: &str, secret: &str) -> Vec<(bool, String)> {
    let encoded = |text: &str| provider::quote_plus(text).replace('+', "%20");
    let mut pairs = vec![(false, format!("{id}:{secret}"))];
    let other = format!("{}:{}", encoded(id), encoded(secret));
    if other != pairs[0].1 {
        pairs.push((true, other));
        if ENCODED.load(Ordering::Relaxed) {
            pairs.reverse();
        }
    }
    pairs
}

/// Whether the token endpoint refused the client rather than the grant.
fn client_refused(answer: &crate::fetch::Answer) -> bool {
    matches!(answer.status, 400 | 401)
        && serde_json::from_slice::<Value>(&answer.body)
            .ok()
            .as_ref()
            .and_then(|body| body.get("error"))
            .and_then(Value::as_str)
            .map_or(answer.status == 401, |error| {
                matches!(error, "invalid_client" | "unauthorized_client")
            })
}

/// Post a token request, following a redirect to the same origin alone.
async fn post_token(
    mut url: String,
    headers: &[(&str, String)],
    body: &str,
) -> Result<crate::fetch::Answer, String> {
    let mut answer = None;
    for _ in 0..HOPS {
        let response = crate::fetch::post_form(&url, headers, body.to_owned(), TIMEOUT).await?;
        let location = response
            .headers
            .get("location")
            .and_then(|value| value.to_str().ok())
            .filter(|location| !location.is_empty())
            .map(str::to_owned);
        let following = location
            .filter(|_| matches!(response.status, 307 | 308))
            .and_then(|location| url::Url::parse(&url).ok()?.join(&location).ok());
        let same = following.as_ref().is_some_and(|following| {
            url::Url::parse(&url).is_ok_and(|from| origin(&from) == origin(following))
        });
        answer = Some(response);
        match following {
            Some(following) if same => url = following.to_string(),
            _ => break,
        }
    }
    answer.ok_or_else(|| "no answer".into())
}

/// Post to the token endpoint with this client's credentials: HTTP Basic where the provider
/// takes `client_secret_basic` and a secret is set, else the client in the form. A provider that
/// refuses the client is asked once more with the pair written the other way ([`basic_pairs`]).
///
/// # Errors
///
/// [`TokenFailure::Ended`] when the provider refuses the grant, [`TokenFailure::Client`] when it
/// refuses the client, by the standard's status 401 or its name, [`TokenFailure::Failed`] when it
/// cannot be reached or fails otherwise; a configuration without a token endpoint is Python's
/// plain 500.
pub async fn token_request(
    settings: &Settings,
    doc: &Map<String, Value>,
    form: &[(&str, &str)],
) -> Result<Result<Map<String, Value>, TokenFailure>, Failure> {
    let url = needed(doc, "token_endpoint")?;
    let mut form: Vec<(&str, &str)> = form.to_vec();
    let basic = match doc
        .get("token_endpoint_auth_methods_supported")
        .filter(|methods| users::truthy(Some(methods)))
    {
        Some(Value::Array(methods)) => methods.iter().any(|method| method == "client_secret_basic"),
        Some(Value::String(methods)) => methods.contains("client_secret_basic"),
        Some(_) => false,
        None => true,
    };
    let (id, secret) = (
        settings.oidc_client_id.as_str(),
        settings.oidc_client_secret.as_str(),
    );
    let accept = ("accept", "application/json".to_owned());
    let mut attempts = vec![(false, vec![accept.clone()])];
    if !secret.is_empty() && basic {
        attempts = basic_pairs(id, secret)
            .into_iter()
            .map(|(encoded, pair)| {
                let authorization = format!("Basic {}", STANDARD.encode(pair));
                (
                    encoded,
                    vec![accept.clone(), ("authorization", authorization)],
                )
            })
            .collect();
    } else {
        form.push(("client_id", id));
        if !secret.is_empty() {
            form.push(("client_secret", secret));
        }
    }
    let body = provider::urlencode(&form);
    let mut answer = None;
    for (encoded, headers) in &attempts {
        let response = match post_token(url.clone(), headers, &body).await {
            Ok(response) => response,
            Err(why) => return Ok(Err(TokenFailure::Failed(why))),
        };
        let taken = !client_refused(&response);
        answer = Some(response);
        if taken {
            if attempts.len() > 1 {
                ENCODED.store(*encoded, Ordering::Relaxed);
            }
            break;
        }
    }
    let Some(answer) = answer else {
        return Ok(Err(TokenFailure::Failed("no answer".into())));
    };
    if matches!(answer.status, 400 | 401) {
        let why: String = answer.text().chars().take(200).collect();
        // With 400, `unauthorized_client` is one the provider knows that may not ask this.
        let client =
            client_refused(&answer) && (answer.status == 401 || why.contains("invalid_client"));
        return Ok(Err(if client {
            TokenFailure::Client(why)
        } else {
            TokenFailure::Ended(why)
        }));
    }
    if let Err(why) = answer.error_for_status() {
        return Ok(Err(TokenFailure::Failed(why)));
    }
    match serde_json::from_slice::<Value>(&answer.body) {
        Ok(Value::Object(tokens)) => Ok(Ok(tokens)),
        Ok(_) => Err(Failure::Unhandled(
            "AttributeError: the token endpoint answered no object".into(),
        )),
        Err(error) => Ok(Err(TokenFailure::Failed(error.to_string()))),
    }
}

/// Whether the provider takes this client's credentials, asked as a sign-in on `base_url` asks but
/// with a code it never gave: it refuses a client before it looks at the code. True where it
/// answers anything else.
pub async fn takes_client(settings: &Settings, doc: &Map<String, Value>, base_url: &str) -> bool {
    let redirect_uri = provider::oidc_redirect_uri(base_url);
    // Not a refresh token: Authentik refuses that to a client that may not refresh, whatever its
    // secret is.
    let form = [
        ("grant_type", "authorization_code"),
        ("code", "sealskin-sign-in-test"),
        ("redirect_uri", redirect_uri.as_str()),
        (
            "code_verifier",
            "sealskin-sign-in-test-sealskin-sign-in-test",
        ),
    ];
    !matches!(
        token_request(settings, doc, &form).await,
        Ok(Err(TokenFailure::Client(_)))
    )
}

/// An ID token's claims once its signature, issuer, audience, times, and nonce check out.
///
/// # Errors
///
/// `failed`, or what reading the provider's keys fails with.
pub async fn verify_id_token(
    settings: &Settings,
    flows: &Flows,
    token: Option<&Value>,
    doc: &Map<String, Value>,
    nonce: Option<&str>,
) -> Result<Map<String, Value>, Failure> {
    let Some(Value::String(token)) = token else {
        return Err(refused("failed", "the provider returned no ID token"));
    };
    let claims = provider::signed_claims(token, doc, flows).await?;
    let issuer = needed(doc, "issuer")?;
    provider::check_claims(
        &claims,
        &settings.oidc_client_id,
        &issuer,
        &["exp", "iat", "iss", "aud", "sub"],
    )?;
    if let Some(nonce) = nonce {
        let given = claims.get("nonce").map(python_str).unwrap_or_default();
        if aws_lc_rs::constant_time::verify_slices_are_equal(given.as_bytes(), nonce.as_bytes())
            .is_err()
        {
            return Err(refused("failed", "the ID token answers another sign-in"));
        }
    }
    if let Some(Value::Array(audiences)) = claims.get("aud")
        && audiences.len() > 1
        && claims.get("azp").and_then(Value::as_str) != Some(settings.oidc_client_id.as_str())
    {
        return Err(refused(
            "failed",
            "the ID token was issued to another client",
        ));
    }
    Ok(claims)
}

/// What the UserInfo endpoint answers an access token, none where the provider has no such
/// endpoint or gave no token.
///
/// # Errors
///
/// The endpoint cannot be reached, refuses, or answers no object.
async fn userinfo(
    tokens: &Map<String, Value>,
    doc: &Map<String, Value>,
) -> Result<Option<Map<String, Value>>, String> {
    let endpoint = doc
        .get("userinfo_endpoint")
        .filter(|endpoint| users::truthy(Some(endpoint)));
    let access_token = tokens
        .get("access_token")
        .filter(|token| users::truthy(Some(token)));
    let (Some(endpoint), Some(access_token)) = (endpoint, access_token) else {
        return Ok(None);
    };
    let headers = [
        (
            "authorization",
            format!("Bearer {}", python_str(access_token)),
        ),
        ("accept", "application/json".to_owned()),
    ];
    let answer =
        crate::fetch::get(&python_str(endpoint), true, TIMEOUT, "", &headers, None).await?;
    answer.error_for_status()?;
    match serde_json::from_slice(&answer.body) {
        Ok(Value::Object(info)) => Ok(Some(info)),
        Ok(_) => Err("the UserInfo answer names no account".into()),
        Err(error) => Err(error.to_string()),
    }
}

/// `claims` with the user name and groups the ID token left to the UserInfo endpoint, believed
/// only for the account the ID token names.
///
/// # Errors
///
/// The endpoint cannot be reached or refuses, or answers for another account.
pub async fn with_userinfo(
    settings: &Settings,
    mut claims: Map<String, Value>,
    tokens: &Map<String, Value>,
    doc: &Map<String, Value>,
) -> Result<Map<String, Value>, String> {
    let name_claim = username_claim(settings);
    let missing: Vec<&str> = [name_claim, settings.sso_groups_claim.as_str()]
        .into_iter()
        .filter(|name| !name.is_empty() && !claims.contains_key(*name))
        .collect();
    if missing.is_empty() {
        return Ok(claims);
    }
    let Some(info) = userinfo(tokens, doc).await? else {
        return Ok(claims);
    };
    if info.get("sub") != claims.get("sub") {
        return Err("the UserInfo answer names another account than the ID token".into());
    }
    for name in missing {
        if let Some(value) = info.get(name) {
            claims.insert(name.to_owned(), value.clone());
        }
    }
    Ok(claims)
}

fn username_claim(settings: &Settings) -> &str {
    if settings.sso_username_claim.is_empty() {
        "preferred_username"
    } else {
        &settings.sso_username_claim
    }
}

/// A number as Python's `float()` takes a claim or a token answer's field.
fn float(value: &Value) -> Option<f64> {
    match value {
        Value::Number(number) => number.as_f64(),
        Value::Bool(flag) => Some(f64::from(u8::from(*flag))),
        Value::String(text) => text.trim().parse().ok(),
        _ => None,
    }
}

/// Whether a sign-in since the server's start ended with a short-lived ID token, since no refresh
/// token came.
#[must_use]
pub fn signed_in_short() -> bool {
    SHORT_SIGN_IN_LOGGED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .is_some()
}

/// Forget when the short sign-in was last logged.
#[cfg(test)]
pub(crate) fn forget_short_sign_in() {
    *SHORT_SIGN_IN_LOGGED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
}

/// Log, at most once an hour, that a sign-in ends with a short-lived ID token, since no refresh
/// token came.
fn note_short_sign_in(seconds: f64) {
    let mut logged = SHORT_SIGN_IN_LOGGED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if seconds >= SHORT_SIGN_IN_SECONDS
        || logged.is_some_and(|at| at.elapsed() < Duration::from_secs(3600))
    {
        return;
    }
    *logged = Some(Instant::now());
    #[expect(clippy::cast_possible_truncation, reason = "a whole number of seconds")]
    let seconds = seconds.max(0.0) as i64;
    log::warn!(
        "OpenID Connect sign-ins end with their ID token, {seconds} seconds from now, since the provider gave no refresh token: give the provider the offline_access scope and add it to oidc_scopes (Sign In shows whether it is offered), and set oidc_consent where the provider gives none without consent."
    );
}

/// The groups of a claim or attribute, a leading `/` of a group path dropped, sorted once each.
#[must_use]
pub fn groups(value: Option<&Value>) -> Vec<String> {
    let items: Vec<String> = match value {
        Some(Value::String(one)) => vec![one.clone()],
        Some(Value::Array(many)) => many.iter().map(python_str).collect(),
        Some(Value::Object(keys)) => keys.keys().cloned().collect(),
        _ => Vec::new(),
    };
    let mut names: Vec<String> = items
        .iter()
        .filter(|name| !name.trim().is_empty())
        .map(|name| name.trim().trim_start_matches('/').to_owned())
        .collect();
    names.sort();
    names.dedup();
    names
}

/// What a provider asserted, before it is mapped onto a SealSkin user.
#[derive(Debug, Clone)]
pub struct Asserted {
    /// The user name claim's value.
    pub username: Option<Value>,
    /// The groups claim's value.
    pub groups: Option<Value>,
    /// The provider's stable name for the account.
    pub subject: String,
    /// `oidc` or `saml`.
    pub via: &'static str,
    /// When the sign-in ends at the latest.
    pub expires: f64,
    /// Provider state the record keeps.
    pub extra: Vec<(&'static str, Value)>,
}

/// Refuse a name SealSkin cannot use, a key-file administrator's, or one another account holds.
///
/// # Errors
///
/// `invalidUsername`, `adminName`, `otherIdentity`.
pub fn admit(
    directory: &Directory,
    username: Option<&Value>,
    subject: &str,
) -> Result<String, Failure> {
    let Some(Value::String(username)) = username.filter(|name| users::truthy(Some(name))) else {
        return Err(refused("invalidUsername", "the provider named no user"));
    };
    if users::validate_name(username).is_err() {
        return Err(refused(
            "invalidUsername",
            format!("{username:?} is not a SealSkin user name"),
        ));
    }
    let user = directory.get(username);
    if user.as_ref().is_some_and(|user| user.is_admin) {
        return Err(refused(
            "adminName",
            format!("{username:?} is a key-file administrator or root"),
        ));
    }
    let via = subject.split(' ').next().unwrap_or_default();
    let bound = user
        .and_then(|user| user.settings)
        .and_then(|settings| settings.get("auth").cloned())
        .and_then(|auth| auth.get(via).cloned());
    if bound.is_some_and(|bound| bound != subject) {
        return Err(refused(
            "otherIdentity",
            format!("{username:?} is bound to another account of the provider"),
        ));
    }
    Ok(username.clone())
}

/// The identity a grant carries: what the provider asserted mapped onto a SealSkin user.
///
/// # Errors
///
/// See [`admit`].
pub fn identity(
    directory: &Directory,
    settings: &Settings,
    asserted: Asserted,
) -> Result<Map<String, Value>, Failure> {
    let username = admit(directory, asserted.username.as_ref(), &asserted.subject)?;
    let groups = groups(asserted.groups.as_ref());
    let listed: Vec<Value> = groups.iter().map(|group| json!(group)).collect();
    #[expect(clippy::cast_precision_loss, reason = "seconds")]
    let cap = provider::now() + settings.sso_max_age_seconds as f64;
    let mut identity = Map::new();
    identity.insert("username".into(), json!(username));
    identity.insert("admin".into(), json!(directory.in_admin_group(&listed)));
    identity.insert("groups".into(), json!(groups));
    identity.insert("subject".into(), json!(asserted.subject));
    identity.insert("via".into(), json!(asserted.via));
    identity.insert("expires".into(), json!(asserted.expires.min(cap)));
    for (name, value) in asserted.extra {
        identity.insert(name.into(), value);
    }
    Ok(identity)
}

/// Exchange the code the provider returned for its tokens and check its ID token: what the
/// provider asserted.
///
/// # Errors
///
/// `failed` where the exchange, the ID token, or UserInfo fails, or what reading the provider's
/// configuration fails with.
pub async fn finish(
    settings: &Settings,
    flows: &Flows,
    flow: &Map<String, Value>,
    code: &str,
) -> Result<Asserted, Failure> {
    let doc = provider::discovery(settings, flows, false).await?;
    let field = |name: &str| flow.get(name).and_then(Value::as_str).unwrap_or_default();
    let tokens = token_request(
        settings,
        &doc,
        &[
            ("grant_type", "authorization_code"),
            ("code", code),
            ("redirect_uri", field("redirect_uri")),
            ("code_verifier", field("verifier")),
        ],
    )
    .await?
    .map_err(|failure| refused("failed", format!("the code exchange failed: {failure}")))?;
    let claims = verify_id_token(
        settings,
        flows,
        tokens.get("id_token"),
        &doc,
        Some(field("nonce")),
    )
    .await?;
    let groups_in_token = claims.contains_key(&settings.sso_groups_claim);
    let claims = with_userinfo(settings, claims, &tokens, &doc)
        .await
        .map_err(|why| refused("failed", format!("the UserInfo request failed: {why}")))?;
    let exp = claims.get("exp").and_then(float).unwrap_or(0.0);
    let refresh_token = tokens.get("refresh_token").cloned().unwrap_or(Value::Null);
    if !users::truthy(Some(&refresh_token)) {
        note_short_sign_in(exp - provider::now());
    }
    #[expect(clippy::cast_precision_loss, reason = "seconds")]
    let expires = if let Some(seconds) = tokens
        .get("refresh_expires_in")
        .filter(|seconds| users::truthy(Some(seconds)))
    {
        provider::now() + float(seconds).unwrap_or(0.0)
    } else if users::truthy(Some(&refresh_token)) {
        provider::now() + settings.sso_max_age_seconds as f64
    } else {
        exp
    };
    let issuer = needed(&doc, "issuer")?;
    let sub = claims.get("sub").cloned().unwrap_or(Value::Null);
    let groups = if settings.sso_groups_claim.is_empty() {
        None
    } else {
        claims.get(&settings.sso_groups_claim).cloned()
    };
    Ok(Asserted {
        username: claims.get(username_claim(settings)).cloned(),
        groups,
        subject: format!("oidc {issuer} {}", python_str(&sub)),
        via: "oidc",
        expires,
        extra: vec![
            ("refresh_token", refresh_token),
            ("oidc_sub", sub),
            (
                "oidc_sid",
                claims.get("sid").cloned().unwrap_or(Value::Null),
            ),
            (USERINFO_GROUPS, json!(!groups_in_token)),
        ],
    })
}

/// What refreshing a sign-in came to.
#[derive(Debug, Default, PartialEq)]
pub struct Refreshed {
    /// Why the provider ended the sign-in, where it did.
    pub ended: Option<String>,
    /// Why the sign-in could not be checked, where it could not: it goes on.
    pub failed: Option<String>,
    /// Why the groups could not be read where the refresh gave no ID token: they stay.
    pub unread: Option<String>,
    /// Whether UserInfo named the groups.
    pub userinfo_groups: bool,
    /// The refresh token the provider gave in place of the last.
    pub refresh_token: Option<Value>,
    /// The groups the provider names now, where it named them.
    pub groups: Option<Vec<String>>,
    /// Seconds the refresh token lasts, where the provider said.
    pub expires_in: Option<f64>,
}

/// Take the groups of a sign-in refreshed without an ID token from UserInfo, where the account is
/// the record's: another one ends the sign-in, and an answer that does not come or says nothing of
/// the groups leaves them as they are.
async fn groups_from_userinfo(
    settings: &Settings,
    doc: &Map<String, Value>,
    tokens: &Map<String, Value>,
    record: &Map<String, Value>,
    outcome: &mut Refreshed,
) {
    let unread = |why: &str| {
        Some(format!(
            "the refresh gave no ID token, and the groups stay as they were: {why}"
        ))
    };
    let info = match userinfo(tokens, doc).await {
        Ok(Some(info)) => info,
        Ok(None) => {
            outcome.unread = unread("the provider offers no UserInfo or gave no access token");
            return;
        }
        Err(why) => {
            outcome.unread = unread(&format!("the UserInfo request failed: {why}"));
            return;
        }
    };
    let Some(sub) = info.get("sub").filter(|sub| users::truthy(Some(sub))) else {
        outcome.unread = unread("the UserInfo answer names no account");
        return;
    };
    if Some(sub) != record.get("oidc_sub") {
        outcome.ended = Some("the UserInfo answer names another account".into());
        return;
    }
    let claim = info.get(&settings.sso_groups_claim);
    if claim.is_none() && record.get(USERINFO_GROUPS) != Some(&Value::Bool(true)) {
        outcome.unread = unread("the UserInfo answer has no groups claim");
        return;
    }
    outcome.userinfo_groups = claim.is_some();
    outcome.groups = Some(groups(claim));
}

/// Refresh an OpenID Connect sign-in with its refresh token, taking the groups the provider names
/// now, in the new ID token or, where it gives none, at UserInfo.
pub async fn refresh(settings: &Settings, flows: &Flows, record: &Map<String, Value>) -> Refreshed {
    let mut outcome = Refreshed::default();
    let doc = match provider::discovery(settings, flows, false).await {
        Ok(doc) => doc,
        Err(failure) => {
            outcome.failed = Some(failure.to_string());
            return outcome;
        }
    };
    let refresh_token = record
        .get("refresh_token")
        .map(python_str)
        .unwrap_or_default();
    let tokens = match token_request(
        settings,
        &doc,
        &[
            ("grant_type", "refresh_token"),
            ("refresh_token", &refresh_token),
        ],
    )
    .await
    {
        Ok(Ok(tokens)) => tokens,
        Ok(Err(TokenFailure::Ended(why) | TokenFailure::Client(why))) => {
            outcome.ended = Some(why);
            return outcome;
        }
        Ok(Err(TokenFailure::Failed(why))) => {
            outcome.failed = Some(why);
            return outcome;
        }
        Err(failure) => {
            outcome.failed = Some(failure.to_string());
            return outcome;
        }
    };
    outcome.refresh_token = tokens
        .get("refresh_token")
        .filter(|token| users::truthy(Some(token)))
        .cloned();
    if tokens
        .get("id_token")
        .is_some_and(|token| users::truthy(Some(token)))
    {
        let claims =
            match verify_id_token(settings, flows, tokens.get("id_token"), &doc, None).await {
                Ok(claims) => claims,
                Err(failure) => {
                    outcome.failed = Some(failure.to_string());
                    return outcome;
                }
            };
        if claims.get("sub") != record.get("oidc_sub") {
            outcome.ended = Some("the refreshed ID token names another account".into());
            return outcome;
        }
        if !settings.sso_groups_claim.is_empty() {
            match with_userinfo(settings, claims, &tokens, &doc).await {
                Ok(claims) => outcome.groups = Some(groups(claims.get(&settings.sso_groups_claim))),
                Err(why) => {
                    outcome.failed = Some(why);
                    return outcome;
                }
            }
        }
    } else if !settings.sso_groups_claim.is_empty() {
        groups_from_userinfo(settings, &doc, &tokens, record, &mut outcome).await;
        if outcome.ended.is_some() {
            return outcome;
        }
    }
    outcome.expires_in = tokens
        .get("refresh_expires_in")
        .filter(|seconds| users::truthy(Some(seconds)))
        .and_then(float);
    outcome
}
