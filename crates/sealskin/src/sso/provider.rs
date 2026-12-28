// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The exchanges with an identity provider, as the Python server's `sso` has them: an OpenID
//! Connect provider's configuration and keys, a SAML provider's metadata, the flows this server
//! starts with each (bound to the browser by a cookie), and the logouts a provider announces.
//!
//! What the provider publishes is fetched at most once per [`CACHE_SECONDS`] unless asked again;
//! a SAML message its certificates do not verify asks again, once per [`SECOND_LOOK`] at most.
//! A flow lasts [`FLOW_SECONDS`], each table keeping its newest [`MAX_PENDING`] entries. A logout
//! token is checked against the provider's keys by aws-lc (RSA PKCS#1 and PSS, ECDSA, Ed25519),
//! its claims as PyJWT checks them; a SAML logout by redirect is checked over the query as the
//! provider encoded it, one by form by its XML signature ([`super::xmldsig`]), whose signed
//! element is the request read.

use std::collections::HashMap;
use std::io::{Read as _, Write as _};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use indexmap::IndexMap;
use serde_json::{Map, Value, json};

use crate::server::App;
use crate::settings::Settings;

/// Seconds what a provider publishes is kept.
pub const CACHE_SECONDS: f64 = 3600.0;
/// The least time between two readings of a SAML provider's metadata for messages it does not
/// verify, which anybody can send.
pub const SECOND_LOOK: Duration = Duration::from_secs(60);
/// Seconds a flow may take.
pub const FLOW_SECONDS: f64 = 600.0;
/// Seconds a grant of a finished flow may wait for its registration.
pub const GRANT_SECONDS: f64 = 120.0;
/// Seconds a SAML time may be off this server's clock.
pub const CLOCK_SKEW_SECONDS: f64 = 120.0;
/// Entries each table keeps at most.
pub const MAX_PENDING: usize = 10_000;
/// The cookie that binds a flow to the browser that started it.
pub const COOKIE: &str = "sealskin_sso";
const BACKCHANNEL_LOGOUT_EVENT: &str = "http://schemas.openid.net/event/backchannel-logout";
const LEEWAY: f64 = 60.0;

const SAMLP: &str = "urn:oasis:names:tc:SAML:2.0:protocol";
const SAML: &str = "urn:oasis:names:tc:SAML:2.0:assertion";
const MD: &str = "urn:oasis:names:tc:SAML:2.0:metadata";
const DS: &str = "http://www.w3.org/2000/09/xmldsig#";
const REDIRECT: &str = "urn:oasis:names:tc:SAML:2.0:bindings:HTTP-Redirect";
const POST: &str = "urn:oasis:names:tc:SAML:2.0:bindings:HTTP-POST";
const SUCCESS: &str = "urn:oasis:names:tc:SAML:2.0:status:Success";

/// Why a provider exchange failed: the class of what the Python server catches, which a sign-in
/// test words, and the code a refused flow sends the browser back with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Failure {
    /// No provider of the kind is configured.
    NotConfigured,
    /// The provider did not answer in time.
    Timeout(String),
    /// The provider could not be reached.
    Connect(String),
    /// The provider answered with an error status.
    Status(String),
    /// The exchange failed otherwise.
    Http(String),
    /// The metadata is not well-formed XML.
    Xml(String),
    /// An answer could not be read.
    Value(String),
    /// A sign-in refused with its code (`failed`, `expired`, `browser`, `refused`).
    Refused(&'static str, String),
    /// A message whose signature no certificate of the SAML provider's verifies.
    Unverified(String),
    /// What no handler of the Python server takes: its plain 500.
    Unhandled(String),
}

impl Failure {
    /// The code the web app shows a message for.
    #[must_use]
    pub fn code(&self) -> &'static str {
        match self {
            Self::NotConfigured => "notConfigured",
            Self::Refused(code, _) => code,
            _ => "failed",
        }
    }

    /// What a sign-in test says of it, as `_test_failure` words it.
    #[must_use]
    pub fn test_words(&self) -> &'static str {
        match self {
            Self::Timeout(_) => "The provider did not answer in time.",
            Self::Connect(_) => "The provider could not be reached.",
            Self::Status(_) => "The provider answered with an error status.",
            Self::Http(_) => "The request to the provider failed.",
            Self::Xml(_) => "The provider's metadata is not well-formed XML.",
            Self::Value(_) => "The provider's answer could not be read.",
            Self::NotConfigured => "The sign-in is not configured.",
            Self::Refused("client", _) => {
                "The provider answered, but refuses this client: check the client ID, the client secret, and the redirect URI."
            }
            _ => "The provider's configuration is not usable; the server's log says why.",
        }
    }
}

impl std::fmt::Display for Failure {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotConfigured => formatter.write_str("notConfigured"),
            Self::Timeout(why)
            | Self::Connect(why)
            | Self::Status(why)
            | Self::Http(why)
            | Self::Xml(why)
            | Self::Value(why)
            | Self::Refused(_, why)
            | Self::Unverified(why)
            | Self::Unhandled(why) => formatter.write_str(why),
        }
    }
}

pub(super) fn refused(code: &'static str, why: impl Into<String>) -> Failure {
    Failure::Refused(code, why.into())
}

pub(super) fn now() -> f64 {
    crate::running::now()
}

/// The flows, tickets, and grants waiting, the replays refused, and what providers published.
#[derive(Debug, Default)]
pub struct Flows {
    tables: Mutex<Tables>,
    refreshing: Mutex<HashMap<String, std::sync::Arc<tokio::sync::Mutex<()>>>>,
    key_checks: Mutex<HashMap<String, KeyCheck>>,
    /// When the SAML metadata was last read again for a message it did not verify; held while it is.
    second_look: tokio::sync::Mutex<Option<Instant>>,
}

/// A user's sign-in being refreshed for their application keys: since when, and a channel that
/// closes as it is done.
pub type KeyCheck = (Instant, tokio::sync::watch::Receiver<()>);

#[derive(Debug, Default)]
struct Tables {
    flows: IndexMap<String, Map<String, Value>>,
    /// Grants by token: when issued, the identity, and the binding of the browser it is for.
    grants: IndexMap<String, (f64, Map<String, Value>, String)>,
    /// SAML tickets by token, as grants: a checked assertion waiting for its browser's request.
    tickets: IndexMap<String, (f64, Map<String, Value>, String)>,
    replays: HashMap<String, f64>,
    cache: HashMap<String, (f64, Value)>,
}

impl Flows {
    fn held(&self) -> MutexGuard<'_, Tables> {
        self.tables.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Drop what is stale, and the oldest flows past `most`.
    fn prune(tables: &mut Tables, most: usize) {
        let now = now();
        tables
            .flows
            .retain(|_, flow| now - flow["created"].as_f64().unwrap_or(0.0) <= FLOW_SECONDS);
        let over = tables.flows.len().saturating_sub(most);
        tables.flows.drain(..over);
        tables
            .grants
            .retain(|_, (created, _, _)| now - *created <= GRANT_SECONDS);
        let over = tables.grants.len().saturating_sub(MAX_PENDING);
        tables.grants.drain(..over);
        tables
            .tickets
            .retain(|_, (created, _, _)| now - *created <= FLOW_SECONDS);
        let over = tables.tickets.len().saturating_sub(MAX_PENDING);
        tables.tickets.drain(..over);
        tables.replays.retain(|_, until| *until >= now);
    }

    fn keep(&self, state_token: String, flow: Map<String, Value>) {
        self.keep_within(state_token, flow, MAX_PENDING);
    }

    fn keep_within(&self, state_token: String, flow: Map<String, Value>, most: usize) {
        let mut tables = self.held();
        tables.flows.insert(state_token, flow);
        Self::prune(&mut tables, most);
    }

    /// Take the flow `state_token` names, refusing an unknown or stale one, or one of another
    /// protocol.
    ///
    /// # Errors
    ///
    /// `expired`.
    pub fn take(&self, state_token: &str, via: &str) -> Result<Map<String, Value>, Failure> {
        let mut tables = self.held();
        Self::prune(&mut tables, MAX_PENDING);
        match tables.flows.shift_remove(state_token) {
            Some(flow) if flow["via"] == via => Ok(flow),
            _ => Err(refused(
                "expired",
                "no sign-in is waiting for this response",
            )),
        }
    }

    /// A one-time grant the web app of the browser holding `binding` exchanges for a sign-in.
    pub fn issue_grant(&self, identity: Map<String, Value>, binding: &str) -> String {
        let grant = crate::application_keys::token_urlsafe(32);
        let mut tables = self.held();
        tables
            .grants
            .insert(grant.clone(), (now(), identity, binding.to_owned()));
        Self::prune(&mut tables, MAX_PENDING);
        grant
    }

    /// Take a grant's identity, in the browser it was issued to; a grant another browser shows
    /// is spent all the same.
    ///
    /// # Errors
    ///
    /// `expired` for one spent or never issued, `browser`.
    pub fn take_grant(&self, grant: &str, binding: &str) -> Result<Map<String, Value>, Failure> {
        let entry = {
            let mut tables = self.held();
            Self::prune(&mut tables, MAX_PENDING);
            tables.grants.shift_remove(grant)
        };
        let Some((_, identity, expected)) = entry else {
            return Err(refused("expired", "the grant was spent or never issued"));
        };
        check_binding(&expected, binding)?;
        Ok(identity)
    }

    /// A ticket for an assertion checked at the consumer, which the browser holding `binding`
    /// redeems in its own request, the one that carries the flow's cookie.
    pub fn issue_ticket(&self, identity: Map<String, Value>, binding: &str) -> String {
        let ticket = crate::application_keys::token_urlsafe(32);
        let mut tables = self.held();
        tables
            .tickets
            .insert(ticket.clone(), (now(), identity, binding.to_owned()));
        Self::prune(&mut tables, MAX_PENDING);
        ticket
    }

    /// Redeem a ticket in the browser that started the flow; one another browser shows is spent
    /// all the same.
    ///
    /// # Errors
    ///
    /// `expired` for one spent or never issued, `browser`.
    pub fn take_ticket(&self, ticket: &str, binding: &str) -> Result<Map<String, Value>, Failure> {
        let entry = {
            let mut tables = self.held();
            Self::prune(&mut tables, MAX_PENDING);
            tables.tickets.shift_remove(ticket)
        };
        let Some((_, identity, expected)) = entry else {
            return Err(refused("expired", "the ticket was spent or never issued"));
        };
        check_binding(&expected, binding)?;
        Ok(identity)
    }

    /// The lock a sign-in's refresh holds, so one request at a time asks the provider.
    pub fn refreshing(&self, kid: &str) -> std::sync::Arc<tokio::sync::Mutex<()>> {
        self.refreshing
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .entry(kid.to_owned())
            .or_default()
            .clone()
    }

    /// The refresh running for `username`'s application keys, or the one `begin` starts where one
    /// is due.
    pub fn key_check(
        &self,
        username: &str,
        begin: impl FnOnce() -> Option<tokio::sync::watch::Receiver<()>>,
    ) -> Option<KeyCheck> {
        let mut checks = self
            .key_checks
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        checks.retain(|_, (_, done)| done.has_changed().is_ok());
        if let Some(check) = checks.get(username) {
            return Some(check.clone());
        }
        let check = (Instant::now(), begin()?);
        checks.insert(username.to_owned(), check.clone());
        Some(check)
    }

    /// Forget a sign-in's refresh lock once nobody waits on it.
    pub fn refreshed(&self, kid: &str) {
        let mut locks = self
            .refreshing
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if locks
            .get(kid)
            .is_some_and(|lock| std::sync::Arc::strong_count(lock) == 1)
        {
            locks.remove(kid);
        }
    }

    fn cached(&self, key: &str, fresh: bool) -> Option<Value> {
        let tables = self.held();
        let (at, value) = tables.cache.get(key)?;
        (!fresh && now() - at < CACHE_SECONDS).then(|| value.clone())
    }

    fn cache(&self, key: &str, value: &Value) {
        self.held()
            .cache
            .insert(key.to_owned(), (now(), value.clone()));
    }

    pub(super) fn replayed(&self, key: String, until: f64) -> bool {
        let mut tables = self.held();
        Self::prune(&mut tables, MAX_PENDING);
        if tables.replays.contains_key(&key) {
            return true;
        }
        tables.replays.insert(key, until);
        false
    }
}

/// Refuse a flow finishing in a browser other than the one that started it.
///
/// # Errors
///
/// `browser`.
pub fn check_binding(expected: &str, cookie: &str) -> Result<(), Failure> {
    let same = !cookie.is_empty()
        && aws_lc_rs::constant_time::verify_slices_are_equal(
            expected.as_bytes(),
            cookie.as_bytes(),
        )
        .is_ok();
    if same {
        Ok(())
    } else {
        Err(refused(
            "browser",
            "the sign-in finished in another browser",
        ))
    }
}

/// `GET` what a provider publishes, as httpx follows redirects, refusing an error status.
async fn fetch(url: &str) -> Result<Vec<u8>, Failure> {
    let answer = crate::fetch::get(url, true, Duration::from_secs(10), "", &[], None)
        .await
        .map_err(|why| {
            if why == "timed out" {
                Failure::Timeout(why)
            } else if why.contains("onnect") || why.contains("dns") || why.contains("resolve") {
                Failure::Connect(why)
            } else {
                Failure::Http(why)
            }
        })?;
    answer.error_for_status().map_err(Failure::Status)?;
    Ok(answer.body)
}

async fn fetch_json(url: &str) -> Result<Value, Failure> {
    let body = fetch(url).await?;
    serde_json::from_slice(&body).map_err(|error| Failure::Value(error.to_string()))
}

fn trimmed(text: &str) -> &str {
    text.trim_end_matches('/')
}

/// Whether OpenID Connect is configured.
#[must_use]
pub fn oidc_configured(settings: &Settings) -> bool {
    !settings.oidc_issuer.is_empty() && !settings.oidc_client_id.is_empty()
}

/// The OpenID Connect provider's configuration, whose issuer must be the one configured; `fresh`
/// asks it again.
///
/// # Errors
///
/// No provider configured, or one whose configuration could not be read or names another issuer.
pub async fn discovery(
    settings: &Settings,
    flows: &Flows,
    fresh: bool,
) -> Result<Map<String, Value>, Failure> {
    if !oidc_configured(settings) {
        return Err(Failure::NotConfigured);
    }
    let key = format!("oidc {}", settings.oidc_issuer);
    if let Some(Value::Object(doc)) = flows.cached(&key, fresh) {
        return Ok(doc);
    }
    let url = format!(
        "{}/.well-known/openid-configuration",
        trimmed(&settings.oidc_issuer)
    );
    let Value::Object(doc) = fetch_json(&url).await? else {
        return Err(Failure::Unhandled(
            "the provider's configuration is no object".into(),
        ));
    };
    let issuer = crate::config_store::python_str(doc.get("issuer").unwrap_or(&json!("")));
    if trimmed(&issuer) != trimmed(&settings.oidc_issuer) {
        return Err(refused(
            "failed",
            format!("the provider names itself {issuer:?}"),
        ));
    }
    flows.cache(&key, &Value::Object(doc.clone()));
    Ok(doc)
}

/// What a SAML provider's metadata says of it.
#[derive(Debug, Clone)]
pub struct Idp {
    /// Its entity ID.
    pub entity_id: Option<String>,
    /// Its HTTP-Redirect sign-on address.
    pub sso_url: String,
    /// Its logout addresses by binding.
    pub slo: Vec<(String, String)>,
    /// Its signing certificates, DER.
    pub certs: Vec<Vec<u8>>,
}

fn idp_value(idp: &Idp) -> Value {
    json!({ "entity_id": idp.entity_id, "sso_url": idp.sso_url, "slo": idp.slo, "certs": idp.certs.iter().map(|der| STANDARD.encode(der)).collect::<Vec<_>>() })
}

fn idp_of(value: &Value) -> Option<Idp> {
    Some(Idp {
        entity_id: value["entity_id"].as_str().map(str::to_owned),
        sso_url: value["sso_url"].as_str()?.to_owned(),
        slo: serde_json::from_value(value["slo"].clone()).ok()?,
        certs: value["certs"]
            .as_array()?
            .iter()
            .filter_map(|der| STANDARD.decode(der.as_str()?).ok())
            .collect(),
    })
}

fn named(node: &roxmltree::Node<'_, '_>, ns: &str, name: &str) -> bool {
    node.is_element() && node.tag_name().namespace() == Some(ns) && node.tag_name().name() == name
}

fn child<'a, 'input>(
    node: roxmltree::Node<'a, 'input>,
    ns: &'static str,
    name: &'static str,
) -> impl Iterator<Item = roxmltree::Node<'a, 'input>> {
    node.children().filter(move |found| named(found, ns, name))
}

/// Read a SAML provider's metadata.
///
/// # Errors
///
/// What is no XML, no identity provider, or carries no redirect sign-on address or no signing
/// certificate.
pub fn parse_metadata(document: &[u8]) -> Result<Idp, Failure> {
    let text = std::str::from_utf8(document).map_err(|error| Failure::Xml(error.to_string()))?;
    let tree = roxmltree::Document::parse_with_options(text, crate::xml::options(true))
        .map_err(|error| Failure::Xml(error.to_string()))?;
    let entity = tree
        .descendants()
        .find(|node| {
            named(node, MD, "EntityDescriptor")
                && child(*node, MD, "IDPSSODescriptor").next().is_some()
        })
        .ok_or_else(|| refused("failed", "the metadata describes no identity provider"))?;
    let descriptor = child(entity, MD, "IDPSSODescriptor")
        .next()
        .ok_or_else(|| refused("failed", "no descriptor"))?;
    let mut sso: Vec<(String, String)> = Vec::new();
    for service in child(descriptor, MD, "SingleSignOnService") {
        let binding = service.attribute("Binding").unwrap_or_default().to_owned();
        let location = service.attribute("Location").unwrap_or_default().to_owned();
        match sso.iter_mut().find(|(known, _)| *known == binding) {
            Some(entry) => entry.1 = location,
            None => sso.push((binding, location)),
        }
    }
    let mut slo: Vec<(String, String)> = Vec::new();
    for service in child(descriptor, MD, "SingleLogoutService") {
        let binding = service.attribute("Binding").unwrap_or_default().to_owned();
        let location = service
            .attribute("ResponseLocation")
            .filter(|location| !location.is_empty())
            .or_else(|| service.attribute("Location"))
            .unwrap_or_default()
            .to_owned();
        match slo.iter_mut().find(|(known, _)| *known == binding) {
            Some(entry) => entry.1 = location,
            None => slo.push((binding, location)),
        }
    }
    let mut certs = Vec::new();
    for key in child(descriptor, MD, "KeyDescriptor") {
        if key.attribute("use").unwrap_or("signing") != "signing" {
            continue;
        }
        for cert in key
            .descendants()
            .filter(|node| named(node, DS, "X509Certificate"))
        {
            let text: String = cert.text().unwrap_or_default().split_whitespace().collect();
            let kept: String = text
                .chars()
                .filter(|ch| ch.is_ascii_alphanumeric() || *ch == '+' || *ch == '/' || *ch == '=')
                .collect();
            let der = STANDARD
                .decode(kept)
                .map_err(|error| Failure::Value(error.to_string()))?;
            x509_parser::parse_x509_certificate(&der)
                .map_err(|error| Failure::Value(error.to_string()))?;
            certs.push(der);
        }
    }
    let Some((_, sso_url)) = sso.into_iter().find(|(binding, _)| binding == REDIRECT) else {
        return Err(refused(
            "failed",
            "the provider offers no HTTP-Redirect sign-on endpoint",
        ));
    };
    if certs.is_empty() {
        return Err(refused(
            "failed",
            "the metadata carries no signing certificate",
        ));
    }
    Ok(Idp {
        entity_id: entity.attribute("entityID").map(str::to_owned),
        sso_url,
        slo,
        certs,
    })
}

/// The SAML provider's metadata; `fresh` reads it again.
///
/// # Errors
///
/// No provider configured, or metadata that could not be fetched or read.
pub async fn idp(settings: &Settings, flows: &Flows, fresh: bool) -> Result<Idp, Failure> {
    if settings.saml_metadata_url.is_empty() {
        return Err(Failure::NotConfigured);
    }
    let key = format!("saml {}", settings.saml_metadata_url);
    if let Some(found) = flows.cached(&key, fresh).as_ref().and_then(idp_of) {
        return Ok(found);
    }
    let found = parse_metadata(&fetch(&settings.saml_metadata_url).await?)?;
    flows.cache(&key, &idp_value(&found));
    Ok(found)
}

/// What `check` reads of a message with the SAML provider's metadata, and that metadata. Where
/// it does not verify the message, the provider may have exchanged its signing key since it was
/// read, and [`second_look`] has the message checked once more.
///
/// # Errors
///
/// No provider configured, metadata that could not be read, or what `check` refuses.
pub async fn verified<T: Send + 'static>(
    app: &Arc<App>,
    check: impl Fn(&Idp) -> Result<T, Failure> + Send + Sync + 'static,
) -> Result<(T, Idp), Failure> {
    let check = Arc::new(check);
    // Parsing and canonicalizing a posted document is CPU work of its size: off the runtime.
    let checked = async |found: &Idp| {
        let (check, found) = (check.clone(), found.clone());
        tokio::task::spawn_blocking(move || check(&found))
            .await
            .map_err(|error| Failure::Unhandled(error.to_string()))?
    };
    let found = idp(&app.settings, &app.sso_flows, false).await?;
    let unverified = match checked(&found).await {
        Err(failure @ Failure::Unverified(_)) => failure,
        answer => return Ok((answer?, found)),
    };
    // A task of its own: a sender who hangs up would otherwise spend the look and learn nothing.
    let looking = app.clone();
    let looked = tokio::spawn(async move { second_look(&looking, &found.certs).await });
    let Some(found) = looked.await.ok().flatten() else {
        return Err(unverified);
    };
    Ok((checked(&found).await?, found))
}

/// The SAML provider's metadata where it names other certificates than `tried`, read again once
/// per [`SECOND_LOOK`]; messages that arrive meanwhile wait for what that reading finds.
async fn second_look(app: &App, tried: &[Vec<u8>]) -> Option<Idp> {
    let mut last = app.sso_flows.second_look.lock().await;
    let kept = idp(&app.settings, &app.sso_flows, false).await.ok()?;
    if kept.certs != tried {
        return Some(kept);
    }
    if last.is_some_and(|at| at.elapsed() < SECOND_LOOK) {
        return None;
    }
    *last = Some(Instant::now());
    match idp(&app.settings, &app.sso_flows, true).await {
        Ok(found) => (found.certs != tried).then_some(found),
        Err(failure) => {
            log::warn!("Could not read the SAML provider's metadata again: {failure}");
            None
        }
    }
}

/// What `POST /api/admin/cluster/signin/test` answers for `oidc` or `saml`: what the provider
/// published, or why it could not be read, or that an OpenID Connect one refuses this client, whose
/// sign-ins return to `base_url`.
pub async fn test(settings: &Settings, flows: &Flows, kind: &str, base_url: &str) -> Value {
    let answer = match kind {
        "oidc" if !oidc_configured(settings) => return json!({ "ok": false, "error": "Set the issuer and the client ID first." }),
        "saml" if settings.saml_metadata_url.is_empty() => return json!({ "ok": false, "error": "No metadata URL is set." }),
        "oidc" => match discovery(settings, flows, true).await {
            Ok(doc) if !super::oidc::takes_client(settings, &doc, base_url).await => Err(Failure::Refused("client", "the token endpoint refused the client".into())),
            found => found,
        }.map(|doc| {
            let offered = doc.get("scopes_supported").and_then(Value::as_array).cloned().unwrap_or_default();
            let offline = if settings.oidc_scopes.split_whitespace().any(|scope| scope == "offline_access") {
                "asked"
            } else if offered.iter().any(|scope| scope == "offline_access") {
                "offered"
            } else {
                "absent"
            };
            let or_list = |name: &str| doc.get(name).filter(|value| crate::users::truthy(Some(value))).cloned().unwrap_or(json!([]));
            json!({
                "ok": true,
                "offline_access": offline,
                "short_sign_in": super::oidc::signed_in_short(),
                "issuer": doc.get("issuer").cloned().unwrap_or(Value::Null),
                "authorization_endpoint": doc.get("authorization_endpoint").cloned().unwrap_or(Value::Null),
                "backchannel_logout": crate::users::truthy(doc.get("backchannel_logout_supported")),
                "scopes": or_list("scopes_supported"),
                "claims": or_list("claims_supported"),
            })
        }),
        _ => idp(settings, flows, true).await.map(|found| {
            json!({
                "ok": true,
                "entity_id": found.entity_id,
                "sso_url": found.sso_url,
                "single_logout": !found.slo.is_empty(),
                "certificates": found.certs.len(),
            })
        }),
    };
    answer.unwrap_or_else(|failure| {
        crate::log_as!(
            "app.routers.cluster_admin",
            warn,
            "Sign-in test ({kind}) failed: {failure}"
        );
        json!({ "ok": false, "error": failure.test_words() })
    })
}

/// Python's `urlencode` of pairs.
pub(super) fn urlencode(pairs: &[(&str, &str)]) -> String {
    pairs
        .iter()
        .map(|(name, value)| format!("{}={}", quote_plus(name), quote_plus(value)))
        .collect::<Vec<_>>()
        .join("&")
}

/// Python's `quote_plus`.
pub(super) fn quote_plus(text: &str) -> String {
    text.bytes()
        .map(|byte| match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'_' | b'.' | b'-' | b'~' => {
                (byte as char).to_string()
            }
            b' ' => "+".into(),
            other => format!("%{other:02X}"),
        })
        .collect()
}

/// Python's `unquote_plus`.
fn unquote_plus(text: &str) -> String {
    let spaced = text.replace('+', " ");
    percent_encoding::percent_decode_str(&spaced)
        .decode_utf8_lossy()
        .into_owned()
}

fn joined(endpoint: &str, query: &str) -> String {
    let separator = if endpoint.contains('?') { '&' } else { '?' };
    format!("{endpoint}{separator}{query}")
}

/// Where the provider sends a browser back that signs in on `base_url`.
pub(super) fn oidc_redirect_uri(base_url: &str) -> String {
    format!("{base_url}/api/auth/oidc/callback")
}

/// What the provider is told to ask the user for at a sign-in, whatever session it has.
const fn oidc_prompt(settings: &Settings) -> Option<&'static str> {
    match (settings.sso_force_login, settings.oidc_consent) {
        (true, true) => Some("login consent"),
        (true, false) => Some("login"),
        (false, true) => Some("consent"),
        (false, false) => None,
    }
}

/// Begin an authorization code flow with PKCE: the provider's address to send the browser to.
///
/// # Errors
///
/// What reading the provider's configuration fails with.
pub async fn oidc_start(
    settings: &Settings,
    flows: &Flows,
    base_url: &str,
    binding: &str,
) -> Result<String, Failure> {
    let doc = discovery(settings, flows, false).await?;
    let token = crate::application_keys::token_urlsafe;
    let (state_token, nonce, verifier) = (token(32), token(32), token(64));
    let redirect_uri = oidc_redirect_uri(base_url);
    let Value::Object(flow) = json!({
        "via": "oidc", "binding": binding, "created": now(), "nonce": nonce,
        "verifier": verifier, "redirect_uri": redirect_uri,
    }) else {
        unreachable!("an object literal")
    };
    flows.keep(state_token.clone(), flow);
    let challenge = URL_SAFE_NO_PAD.encode(aws_lc_rs::digest::digest(
        &aws_lc_rs::digest::SHA256,
        verifier.as_bytes(),
    ));
    let mut pairs: Vec<(&str, &str)> = Vec::new();
    if let Some(prompt) = oidc_prompt(settings) {
        pairs.push(("prompt", prompt));
    }
    pairs.extend([
        ("response_type", "code"),
        ("client_id", settings.oidc_client_id.as_str()),
        ("redirect_uri", redirect_uri.as_str()),
        ("scope", settings.oidc_scopes.as_str()),
        ("state", state_token.as_str()),
        ("nonce", nonce.as_str()),
        ("code_challenge", challenge.as_str()),
        ("code_challenge_method", "S256"),
    ]);
    let endpoint = doc
        .get("authorization_endpoint")
        .map(crate::config_store::python_str)
        .unwrap_or_default();
    Ok(joined(&endpoint, &urlencode(&pairs)))
}

/// Python's `secrets.token_hex(bytes)`.
///
/// # Panics
///
/// Where the system's random source fails, as `secrets` raises there.
fn token_hex(bytes: usize) -> String {
    let mut data = vec![0u8; bytes];
    aws_lc_rs::rand::fill(&mut data).expect("the system's random source");
    data.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn instant() -> String {
    jiff::Timestamp::now()
        .strftime("%Y-%m-%dT%H:%M:%SZ")
        .to_string()
}

fn deflated(xml: &str) -> String {
    let mut encoder =
        flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::default());
    let _ = encoder.write_all(xml.as_bytes());
    STANDARD.encode(encoder.finish().unwrap_or_default())
}

fn inflated(value: &str) -> Result<Vec<u8>, Failure> {
    let malformed = || refused("failed", "the message is not deflated base64");
    let data = STANDARD.decode(value).map_err(|_| malformed())?;
    let mut out = Vec::new();
    flate2::read::DeflateDecoder::new(data.as_slice())
        .read_to_end(&mut out)
        .map_err(|_| malformed())?;
    Ok(out)
}

fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// This server's SAML entity ID, assertion consumer, and logout addresses at `base_url`.
fn sp_urls(base_url: &str) -> (String, String, String) {
    (
        format!("{base_url}/api/auth/saml/metadata"),
        format!("{base_url}/api/auth/saml/acs"),
        format!("{base_url}/api/auth/saml/slo"),
    )
}

/// Build an AuthnRequest: the provider's address carrying it.
///
/// # Errors
///
/// What reading the provider's metadata fails with.
pub async fn saml_start(
    settings: &Settings,
    flows: &Flows,
    base_url: &str,
    binding: &str,
) -> Result<String, Failure> {
    let found = idp(settings, flows, false).await?;
    let (entity_id, acs, slo) = sp_urls(base_url);
    let request_id = format!("_{}", token_hex(20));
    let force = if settings.sso_force_login {
        "ForceAuthn=\"true\" "
    } else {
        ""
    };
    let quote = crate::api::quoteattr;
    let xml = format!(
        "<samlp:AuthnRequest xmlns:samlp=\"{SAMLP}\" xmlns:saml=\"{SAML}\" ID=\"{request_id}\" Version=\"2.0\" \
         IssueInstant=\"{}\" Destination={} {force}ProtocolBinding=\"{POST}\" AssertionConsumerServiceURL={}>\
         <saml:Issuer>{}</saml:Issuer>\
         <samlp:NameIDPolicy Format=\"urn:oasis:names:tc:SAML:1.1:nameid-format:unspecified\" AllowCreate=\"true\"/>\
         </samlp:AuthnRequest>",
        instant(),
        quote(&found.sso_url),
        quote(&acs),
        escape(&entity_id)
    );
    let state_token = crate::application_keys::token_urlsafe(32);
    let Value::Object(flow) = json!({
        "via": "saml", "binding": binding, "created": now(), "request_id": request_id,
        "entity_id": entity_id, "acs": acs, "slo": slo,
    }) else {
        unreachable!("an object literal")
    };
    flows.keep(state_token.clone(), flow);
    Ok(joined(
        &found.sso_url,
        &urlencode(&[
            ("SAMLRequest", &deflated(&xml)),
            ("RelayState", &state_token),
        ]),
    ))
}

// --- Signatures ----------------------------------------------------------------

/// A JWT's header and claims once its signature checks with one of a provider's keys (a JWK), as
/// `PyJWK` reads it for the algorithm the header names.
fn jwk_verifies(jwk: &Map<String, Value>, alg: &str, signed: &[u8], signature: &[u8]) -> bool {
    use aws_lc_rs::signature as sig;
    let part = |name: &str| {
        jwk.get(name)
            .and_then(Value::as_str)
            .and_then(|text| URL_SAFE_NO_PAD.decode(text.trim_end_matches('=')).ok())
    };
    let kty = jwk.get("kty").and_then(Value::as_str).unwrap_or_default();
    match (kty, alg) {
        ("RSA", "RS256" | "RS384" | "RS512" | "PS256" | "PS384" | "PS512") => {
            let (Some(n), Some(e)) = (part("n"), part("e")) else {
                return false;
            };
            let parameters: &sig::RsaParameters = match alg {
                "RS256" => &sig::RSA_PKCS1_2048_8192_SHA256,
                "RS384" => &sig::RSA_PKCS1_2048_8192_SHA384,
                "RS512" => &sig::RSA_PKCS1_2048_8192_SHA512,
                "PS256" => &sig::RSA_PSS_2048_8192_SHA256,
                "PS384" => &sig::RSA_PSS_2048_8192_SHA384,
                _ => &sig::RSA_PSS_2048_8192_SHA512,
            };
            sig::RsaPublicKeyComponents {
                n: n.as_slice(),
                e: e.as_slice(),
            }
            .verify(parameters, signed, signature)
            .is_ok()
        }
        ("EC", "ES256" | "ES384" | "ES512") => {
            let (Some(x), Some(y)) = (part("x"), part("y")) else {
                return false;
            };
            let algorithm: &sig::EcdsaVerificationAlgorithm =
                match (jwk.get("crv").and_then(Value::as_str), alg) {
                    (Some("P-256"), "ES256") => &sig::ECDSA_P256_SHA256_FIXED,
                    (Some("P-384"), "ES384") => &sig::ECDSA_P384_SHA384_FIXED,
                    (Some("P-521"), "ES512") => &sig::ECDSA_P521_SHA512_FIXED,
                    _ => return false,
                };
            let mut point = vec![4u8];
            point.extend(x);
            point.extend(y);
            sig::UnparsedPublicKey::new(algorithm, point)
                .verify(signed, signature)
                .is_ok()
        }
        ("OKP", "EdDSA") if jwk.get("crv").and_then(Value::as_str) == Some("Ed25519") => part("x")
            .is_some_and(|x| {
                sig::UnparsedPublicKey::new(&sig::ED25519, x)
                    .verify(signed, signature)
                    .is_ok()
            }),
        _ => false,
    }
}

/// Whether `PyJWK` makes a key of a JWK for an algorithm: its type is the algorithm's, with its
/// parameters.
fn jwk_fits(jwk: &Map<String, Value>, alg: &str) -> bool {
    let has = |names: &[&str]| {
        names
            .iter()
            .all(|name| jwk.get(*name).is_some_and(Value::is_string))
    };
    match jwk.get("kty").and_then(Value::as_str) {
        Some("RSA") => alg.starts_with("RS") || alg.starts_with("PS"),
        Some("EC") => alg.starts_with("ES") && has(&["crv", "x", "y"]),
        Some("OKP") => alg == "EdDSA" && has(&["crv", "x"]),
        _ => false,
    }
}

const ASYMMETRIC: [&str; 10] = [
    "RS256", "RS384", "RS512", "PS256", "PS384", "PS512", "ES256", "ES384", "ES512", "EdDSA",
];

/// A token's claims once its signature checks with the provider key its header names, fetching
/// the key set again once where none is known.
pub(super) async fn signed_claims(
    token: &str,
    doc: &Map<String, Value>,
    flows: &Flows,
) -> Result<Map<String, Value>, Failure> {
    let Ok((header, claims, signed, signature)) = crate::jwt::split(token) else {
        return Err(refused("failed", "the token is malformed"));
    };
    let alg = header
        .get("alg")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if !ASYMMETRIC.contains(&alg) {
        return Err(refused(
            "failed",
            format!("the token is signed with {alg:?}"),
        ));
    }
    let jwks_uri = doc
        .get("jwks_uri")
        .map(crate::config_store::python_str)
        .unwrap_or_default();
    let kid = header.get("kid");
    let mut matched = false;
    for fresh in [false, true] {
        let key = format!("jwks {jwks_uri}");
        let set = match flows.cached(&key, fresh) {
            Some(set) => set,
            None => {
                let set = fetch_json(&jwks_uri).await.map_err(|failure| {
                    refused(
                        "failed",
                        format!("the provider's keys could not be read: {failure}"),
                    )
                })?;
                flows.cache(&key, &set);
                set
            }
        };
        for jwk in set
            .get("keys")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_object)
        {
            let usable = jwk.get("use").and_then(Value::as_str).unwrap_or("sig") == "sig"
                && kid.is_none_or(|kid| jwk.get("kid") == Some(kid));
            if usable && jwk_fits(jwk, alg) {
                matched = true;
                if jwk_verifies(jwk, alg, signed.as_bytes(), &signature) {
                    return Ok(claims);
                }
                break;
            }
        }
        if matched {
            break;
        }
    }
    if matched {
        return Err(refused(
            "failed",
            "the token does not verify: Signature verification failed",
        ));
    }
    Err(refused(
        "failed",
        format!("no key of the provider matches the token's kid {kid:?}"),
    ))
}

/// Claims as PyJWT's `decode` checks them for an audience and an issuer, with `required` present.
pub(super) fn check_claims(
    claims: &Map<String, Value>,
    audience: &str,
    issuer: &str,
    required: &[&str],
) -> Result<(), Failure> {
    let bad = |why: &str| {
        Err(refused(
            "failed",
            format!("the token does not verify: {why}"),
        ))
    };
    if let Some(missing) = required.iter().find(|name| !claims.contains_key(**name)) {
        return bad(&format!("Token is missing the \"{missing}\" claim"));
    }
    let time = |name: &str| claims.get(name).map(crate::jwt::integer);
    let now = now();
    match time("iat") {
        Some(None) => return bad("Issued At claim (iat) must be an integer."),
        Some(Some(iat)) if iat > now + LEEWAY => return bad("The token is not yet valid (iat)"),
        _ => {}
    }
    match time("nbf") {
        Some(None) => return bad("Not Before claim (nbf) must be an integer."),
        Some(Some(nbf)) if nbf > now + LEEWAY => return bad("The token is not yet valid (nbf)"),
        _ => {}
    }
    match time("exp") {
        Some(None) => return bad("Expiration Time claim (exp) must be an integer."),
        Some(Some(exp)) if exp <= now - LEEWAY => return bad("Signature has expired"),
        _ => {}
    }
    let audiences: Vec<&str> = match claims.get("aud") {
        Some(Value::String(one)) => vec![one.as_str()],
        Some(Value::Array(many)) if many.iter().all(Value::is_string) => {
            many.iter().filter_map(Value::as_str).collect()
        }
        None => return bad("Token is missing the \"aud\" claim"),
        _ => return bad("Invalid claim format in token"),
    };
    if !audiences.contains(&audience) {
        return bad("Audience doesn't match");
    }
    match claims.get("iss") {
        Some(Value::String(iss)) if iss == issuer => {}
        None => return bad("Token is missing the \"iss\" claim"),
        _ => return bad("Invalid issuer"),
    }
    if claims.get("sub").is_some_and(|sub| !sub.is_string()) {
        return bad("Subject must be a string");
    }
    if claims.get("jti").is_some_and(|jti| !jti.is_string()) {
        return bad("JWT ID must be a string");
    }
    Ok(())
}

/// The sign-ins of this provider a logout ends: session `sid`, or every session of `sub`; one
/// whose ID token named no session is matched by `sub` alone.
fn ends_oidc(record: &Value, issuer: &str, sid: Option<&str>, sub: Option<&str>) -> bool {
    let text = |name: &str| record.get(name).and_then(Value::as_str);
    text("via") == Some("oidc")
        && text("subject").is_some_and(|subject| subject.starts_with(&format!("oidc {issuer} ")))
        && sub.is_none_or(|sub| text("oidc_sub") == Some(sub))
        && match (sid, text("oidc_sid").filter(|own| !own.is_empty())) {
            (Some(sid), Some(own)) if !sid.is_empty() => own == sid,
            _ => sub.is_some(),
        }
}

/// What a logout ends: the usernames of the sign-ins it ended.
pub type Ended = Vec<String>;

/// Check a back-channel logout token as the provider's: the predicate of the sign-ins it ends.
///
/// # Errors
///
/// A token that does not verify, is stale or replayed, or is not a logout token.
pub async fn backchannel_logout(
    settings: &Settings,
    flows: &Flows,
    token: &str,
) -> Result<impl Fn(&Value) -> bool + use<>, Failure> {
    let doc = discovery(settings, flows, false).await?;
    let claims = signed_claims(token, &doc, flows).await?;
    let issuer = doc
        .get("issuer")
        .map(crate::config_store::python_str)
        .unwrap_or_default();
    check_claims(
        &claims,
        &settings.oidc_client_id,
        &issuer,
        &["iat", "iss", "aud", "jti"],
    )?;
    let events = claims.get("events").and_then(Value::as_object);
    if claims.contains_key("nonce")
        || !events.is_some_and(|events| events.contains_key(BACKCHANNEL_LOGOUT_EVENT))
    {
        return Err(refused("failed", "not a logout token"));
    }
    let text = |name: &str| {
        claims
            .get(name)
            .filter(|value| crate::users::truthy(Some(value)))
            .map(crate::config_store::python_str)
    };
    let (sid, sub) = (text("sid"), text("sub"));
    if sid.is_none() && sub.is_none() {
        return Err(refused(
            "failed",
            "the logout token names no session or subject",
        ));
    }
    if claims["iat"].as_f64().unwrap_or(0.0) < now() - FLOW_SECONDS {
        return Err(refused("expired", "the logout token is stale"));
    }
    if flows.replayed(
        format!("jti {}", crate::config_store::python_str(&claims["jti"])),
        now() + FLOW_SECONDS,
    ) {
        return Err(refused("failed", "the logout token was already used"));
    }
    Ok(move |record: &Value| ends_oidc(record, &issuer, sid.as_deref(), sub.as_deref()))
}

/// The sign-ins a front-channel logout of this provider ends, none where it names another.
///
/// # Errors
///
/// What reading the provider's configuration fails with.
pub async fn frontchannel_logout(
    settings: &Settings,
    flows: &Flows,
    issuer: &str,
    sid: &str,
) -> Result<Option<impl Fn(&Value) -> bool + use<>>, Failure> {
    let doc = discovery(settings, flows, false).await?;
    let own = doc
        .get("issuer")
        .map(crate::config_store::python_str)
        .unwrap_or_default();
    if sid.is_empty() || trimmed(issuer) != trimmed(&own) {
        return Ok(None);
    }
    let sid = sid.to_owned();
    Ok(Some(move |record: &Value| {
        ends_oidc(record, &own, Some(&sid), None)
    }))
}

fn redirect_signature_valid(raw_query: &str, certs: &[Vec<u8>]) -> bool {
    use aws_lc_rs::signature as sig;
    /// What a `SigAlg` names: the SHA-2 an RSA or ECDSA key signs with, whichever of the two the
    /// certificate's key is, as the Python server takes it; or an ML-DSA level by its algorithm
    /// and its key's OID.
    #[derive(Clone, Copy)]
    enum Method {
        Sha(&'static aws_lc_rs::digest::Algorithm),
        MlDsa(&'static sig::PqdsaVerificationAlgorithm, &'static str),
    }
    let mut parts: HashMap<&str, &str> = HashMap::new();
    for pair in raw_query.split('&') {
        if let Some((name, value)) = pair.split_once('=') {
            parts.insert(name, value);
        }
    }
    let algorithm = unquote_plus(parts.get("SigAlg").copied().unwrap_or_default());
    let method = match algorithm
        .strip_prefix("http://www.w3.org/2001/04/xmldsig-more#")
        .or_else(|| algorithm.strip_prefix(super::xmldsig::MORE26))
    {
        Some("rsa-sha256" | "ecdsa-sha256") => Method::Sha(&aws_lc_rs::digest::SHA256),
        Some("rsa-sha384" | "ecdsa-sha384") => Method::Sha(&aws_lc_rs::digest::SHA384),
        Some("rsa-sha512" | "ecdsa-sha512") => Method::Sha(&aws_lc_rs::digest::SHA512),
        Some("ml-dsa-44") => Method::MlDsa(&sig::ML_DSA_44, "2.16.840.1.101.3.4.3.17"),
        Some("ml-dsa-65") => Method::MlDsa(&sig::ML_DSA_65, "2.16.840.1.101.3.4.3.18"),
        Some("ml-dsa-87") => Method::MlDsa(&sig::ML_DSA_87, "2.16.840.1.101.3.4.3.19"),
        _ => return false,
    };
    let (Some(signature), true) = (parts.get("Signature"), parts.contains_key("SAMLRequest"))
    else {
        return false;
    };
    let signed = ["SAMLRequest", "RelayState", "SigAlg"]
        .iter()
        .filter_map(|name| parts.get(name).map(|value| format!("{name}={value}")))
        .collect::<Vec<_>>()
        .join("&");
    let Ok(signature) = STANDARD.decode(unquote_plus(signature)) else {
        return false;
    };
    certs.iter().any(|der| {
        let Ok((_, cert)) = x509_parser::parse_x509_certificate(der) else {
            return false;
        };
        let key = cert.public_key();
        let spki = key.raw;
        let point = key.subject_public_key.data.as_ref();
        match (method, key.parsed()) {
            (Method::MlDsa(algorithm, oid), _) => {
                key.algorithm.algorithm.to_id_string() == oid
                    && sig::UnparsedPublicKey::new(algorithm, spki)
                        .verify(signed.as_bytes(), &signature)
                        .is_ok()
            }
            (Method::Sha(hash), Ok(x509_parser::public_key::PublicKey::RSA(rsa))) => {
                let modulus = rsa.modulus;
                let start = modulus
                    .iter()
                    .position(|byte| *byte != 0)
                    .unwrap_or(modulus.len());
                let bits = modulus[start..].first().map_or(0, |top| {
                    (modulus.len() - start) * 8 - top.leading_zeros() as usize
                });
                super::xmldsig::rsa_parameters(sig::RsaSignaturePadding::PKCS1, hash, bits)
                    .is_some_and(|parameters| {
                        sig::UnparsedPublicKey::new(parameters, spki)
                            .verify(signed.as_bytes(), &signature)
                            .is_ok()
                    })
            }
            (Method::Sha(hash), Ok(x509_parser::public_key::PublicKey::EC(_))) => key
                .algorithm
                .parameters
                .as_ref()
                .and_then(|parameters| parameters.as_oid().ok())
                .and_then(|oid| super::xmldsig::curve_of(&oid.to_id_string()))
                .and_then(|(curve, _)| {
                    sig::EcdsaVerificationAlgorithm::get(
                        curve,
                        hash,
                        sig::EcdsaSignatureFormat::ASN1,
                    )
                })
                .is_some_and(|algorithm| {
                    sig::UnparsedPublicKey::new(algorithm, point)
                        .verify(signed.as_bytes(), &signature)
                        .is_ok()
                }),
            (Method::Sha(_), _) => false,
        }
    })
}

pub(super) fn parse_time(value: Option<&str>) -> Result<Option<f64>, Failure> {
    match value.filter(|value| !value.is_empty()) {
        None => Ok(None),
        Some(value) => crate::widgets::documents::local_instant(&value.replace('Z', "+00:00"))
            .map(|instant| Some(instant.as_millisecond() as f64 / 1000.0))
            .ok_or_else(|| refused("failed", format!("the time {value:?} is malformed"))),
    }
}

/// A logout request of the SAML provider checked: the predicate of the sign-ins it ends, and
/// the provider's address carrying the LogoutResponse.
///
/// # Errors
///
/// An unsigned, forged, misaddressed, or expired request.
pub async fn saml_logout(
    app: &Arc<App>,
    base_url: &str,
    raw_query: &str,
    form: &HashMap<String, String>,
) -> Result<(impl Fn(&Value) -> bool + use<>, String, Option<String>), Failure> {
    let malformed =
        |why: String| refused("failed", format!("the logout request is malformed: {why}"));
    let (document, relay, found) = if let Some(request) = form
        .get("SAMLRequest")
        .filter(|request| !request.is_empty())
    {
        let request = request.clone();
        let (signed, found) = verified(app, move |idp| {
            let document = STANDARD
                .decode(&request)
                .map_err(|error| malformed(error.to_string()))?;
            let text =
                super::xmldsig::text_of(&document).map_err(|refusal| malformed(refusal.0))?;
            let tree = super::xmldsig::parse(&text).map_err(|refusal| malformed(refusal.0))?;
            super::xmldsig::verify(&tree, super::xmldsig::Location::Root, &idp.certs, now())
                .map_err(|refusal| {
                    Failure::Unverified(format!("the signature does not verify: {refusal}"))
                })
        })
        .await?;
        (signed.into_bytes(), form.get("RelayState").cloned(), found)
    } else {
        let mut query: HashMap<&str, &str> = HashMap::new();
        for pair in raw_query.split('&') {
            if let Some((name, value)) = pair.split_once('=') {
                query.insert(name, value);
            }
        }
        let signed = raw_query.to_owned();
        let ((), found) = verified(app, move |idp| {
            if redirect_signature_valid(&signed, &idp.certs) {
                Ok(())
            } else {
                Err(Failure::Unverified(
                    "the logout request is not signed by the provider".into(),
                ))
            }
        })
        .await?;
        let document = inflated(&unquote_plus(
            query.get("SAMLRequest").copied().unwrap_or_default(),
        ))?;
        (
            document,
            query.get("RelayState").map(|relay| unquote_plus(relay)),
            found,
        )
    };
    let text = String::from_utf8(document).map_err(|error| malformed(error.to_string()))?;
    let tree = roxmltree::Document::parse_with_options(&text, crate::xml::options(false))
        .map_err(|error| malformed(error.to_string()))?;
    let root = tree.root_element();
    let child_text = |ns: &str, name: &str| {
        root.children()
            .find(|node| {
                node.is_element()
                    && node.tag_name().namespace() == Some(ns)
                    && node.tag_name().name() == name
            })
            .map(|node| node.text().unwrap_or_default().to_owned())
    };
    let from_provider = root.tag_name().namespace() == Some(SAMLP)
        && root.tag_name().name() == "LogoutRequest"
        && child_text(SAML, "Issuer").as_deref() == found.entity_id.as_deref()
        && found.entity_id.is_some();
    if !from_provider {
        return Err(refused("failed", "not a logout request from the provider"));
    }
    let (entity_id, _, slo) = sp_urls(base_url);
    if root
        .attribute("Destination")
        .is_some_and(|destination| destination != slo)
    {
        return Err(refused(
            "failed",
            format!(
                "the logout request is addressed to {:?}",
                root.attribute("Destination")
            ),
        ));
    }
    if parse_time(root.attribute("NotOnOrAfter"))?
        .is_some_and(|until| until <= now() - CLOCK_SKEW_SECONDS)
    {
        return Err(refused("expired", "the logout request expired"));
    }
    let name_id = child_text(SAML, "NameID");
    let sessions: Vec<String> = root
        .children()
        .filter(|node| {
            node.is_element()
                && node.tag_name().namespace() == Some(SAMLP)
                && node.tag_name().name() == "SessionIndex"
        })
        .map(|node| node.text().unwrap_or_default().to_owned())
        .collect();
    let Some((_, target)) = found
        .slo
        .iter()
        .find(|(binding, _)| binding == REDIRECT)
        .filter(|(_, target)| !target.is_empty())
    else {
        return Err(refused(
            "failed",
            "the provider offers no HTTP-Redirect logout endpoint",
        ));
    };
    let quote = crate::api::quoteattr;
    let reply = format!(
        "<samlp:LogoutResponse xmlns:samlp=\"{SAMLP}\" xmlns:saml=\"{SAML}\" ID=\"_{}\" Version=\"2.0\" IssueInstant=\"{}\" Destination={} InResponseTo={}>\
         <saml:Issuer>{}</saml:Issuer><samlp:Status><samlp:StatusCode Value=\"{SUCCESS}\"/></samlp:Status></samlp:LogoutResponse>",
        token_hex(20),
        instant(),
        quote(target),
        quote(root.attribute("ID").unwrap_or_default()),
        escape(&entity_id)
    );
    let deflated_reply = deflated(&reply);
    let mut pairs = vec![("SAMLResponse", deflated_reply.as_str())];
    if let Some(relay) = relay.as_deref().filter(|relay| !relay.is_empty()) {
        pairs.push(("RelayState", relay));
    }
    let url = joined(target, &urlencode(&pairs));
    let prefix = format!("saml {} ", found.entity_id.unwrap_or_default());
    let named = name_id.clone();
    let ends = move |record: &Value| {
        let text = |name: &str| record.get(name).and_then(Value::as_str);
        text("via") == Some("saml")
            && text("name_id") == name_id.as_deref()
            && text("subject").is_some_and(|subject| subject.starts_with(&prefix))
            && (sessions.is_empty()
                || text("session_index")
                    .is_some_and(|index| sessions.iter().any(|session| session == index)))
    };
    Ok((ends, url, named))
}

#[cfg(test)]
mod tests;
