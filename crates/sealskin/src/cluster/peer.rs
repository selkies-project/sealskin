// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The calls between nodes.
//!
//! A node calls another on its peer listener over TLS pinned to the certificates of the approved
//! records ([`Client`]: rustls on aws-lc-rs, its hybrid post-quantum groups first, the name
//! [`PEER_NAME`] whatever the address), and signs each request with its server key over the
//! method, the path and query as they go on the wire, and the body's hash ([`sign_request`]). A
//! frontend may make a call act as a user. The node called checks the signature against the
//! caller's record, refusing a token it saw before ([`verify_request`]).

use std::sync::{Arc, PoisonError};
use std::time::Duration;

use axum::body::Bytes;
use axum::http::{HeaderMap, StatusCode};
use http_body_util::BodyExt as _;
use http_body_util::combinators::BoxBody;
use hyper_util::client::legacy::Client as Pool;
use hyper_util::client::legacy::connect::HttpConnector;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::WebPkiSupportedAlgorithms;
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{DigitallySignedStruct, SignatureScheme};
use rustls_pki_types::pem::PemObject as _;
use serde_json::{Map, Value, json};

use super::{Cluster, MISSED_POLLS, PEER_NAME, Peer, SCHEME, hex, now};
use crate::api::HttpError;
use crate::server::App;
use crate::{jwt, users};

/// Seconds a peer token is good for.
const TOKEN_SECONDS: i64 = 60;
/// Seconds a peer token's times may be off this node's clock.
const LEEWAY_SECONDS: f64 = 30.0;

/// A request body sent to a peer.
pub type Body = BoxBody<Bytes, std::io::Error>;

/// A whole body.
#[must_use]
pub fn body(bytes: impl Into<Bytes>) -> Body {
    http_body_util::Full::new(bytes.into())
        .map_err(|never| match never {})
        .boxed()
}

/// Bytes a path or query keeps as they are on the wire, as httpx quotes them: the unreserved
/// ones, the delimiters, and `%`, so an escape stays one.
fn kept(byte: u8, query: bool) -> bool {
    byte.is_ascii_alphanumeric()
        || b"-._~!$%&'()*+,/:;=@[\\]^|".contains(&byte)
        || (query && b"?`{}".contains(&byte))
}

/// A path and query as the peer client sends them, percent-encoded, which a signature binds.
#[must_use]
pub fn wire_path(path: &str) -> String {
    let (path, query) = match path.split_once('?') {
        Some((path, query)) => (path, Some(query)),
        None => (path, None),
    };
    let quote = |text: &str, query: bool| {
        let mut out = String::new();
        for byte in text.bytes() {
            if kept(byte, query) {
                out.push(char::from(byte));
            } else {
                out.push_str(&format!("%{byte:02X}"));
            }
        }
        out
    };
    let mut wire = quote(path, false);
    if wire.is_empty() {
        wire.push('/');
    }
    if let Some(query) = query {
        wire.push('?');
        wire.push_str(&quote(query, true));
    }
    wire
}

fn sha256_hex(data: &[u8]) -> String {
    hex(aws_lc_rs::digest::digest(&aws_lc_rs::digest::SHA256, data).as_ref())
}

/// The `Authorization` value of a peer request: a token of `method`, `path` as sent, and the
/// body's hash (`-` for a streamed body, which is not bound), acting as a user where `act` names
/// one.
///
/// # Errors
///
/// The server key failing to sign.
pub fn sign_request(
    app: &App,
    target: &str,
    method: &str,
    path: &str,
    body: Option<&[u8]>,
    act: Option<&Value>,
) -> Result<String, crate::keys::KeyError> {
    let signer = (&app.key, app.cluster.node_id.as_str());
    signed(signer, target, method, path, body, act)
}

/// [`sign_request`] with a key and the id of the node it is.
fn signed(
    (key, issuer): (&crate::keys::ServerKey, &str),
    target: &str,
    method: &str,
    path: &str,
    body: Option<&[u8]>,
    act: Option<&Value>,
) -> Result<String, crate::keys::KeyError> {
    let issued = now().floor() as i64;
    let mut claims = Map::new();
    claims.insert("iss".into(), json!(issuer));
    claims.insert("aud".into(), json!(target));
    claims.insert("iat".into(), json!(issued));
    claims.insert("exp".into(), json!(issued + TOKEN_SECONDS));
    claims.insert(
        "jti".into(),
        json!(crate::application_keys::token_urlsafe(12)),
    );
    claims.insert("m".into(), json!(method.to_uppercase()));
    claims.insert("p".into(), json!(wire_path(path)));
    claims.insert(
        "b".into(),
        json!(body.map_or_else(|| "-".to_owned(), sha256_hex)),
    );
    if let Some(act) = act {
        claims.insert("act".into(), act.clone());
    }
    let token = jwt::encode(&claims, |data| key.sign_pkcs1(data))?;
    Ok(format!("{SCHEME} {token}"))
}

/// Whether a request arrived on the peer listener, as the proxy marks it.
#[must_use]
pub fn on_peer_listener(app: &App, headers: &HeaderMap) -> bool {
    headers
        .get("x-sealskin-listener")
        .is_some_and(|value| value == "peer")
        && app.via_proxy(
            headers
                .get("x-sealskin-secret")
                .and_then(|value| value.to_str().ok()),
        )
}

/// The approved node that signed a peer request, and the token's claims.
pub struct Verified {
    /// The node's record.
    pub node: Map<String, Value>,
    /// The token's claims.
    pub claims: Map<String, Value>,
}

fn refused(status: StatusCode, detail: &str) -> HttpError {
    HttpError::new(status, detail)
}

/// A claim's integer as PyJWT reads it with `int()`.
fn integer(value: &Value) -> Option<f64> {
    match value {
        Value::Number(number) => number.as_f64().map(f64::trunc),
        Value::Bool(flag) => Some(f64::from(u8::from(*flag))),
        Value::String(text) => crate::settings::parse_int(text).map(|whole| whole as f64),
        _ => None,
    }
}

/// The token's claims checked as PyJWT checks them with `exp`, `iat`, `iss`, `aud`, and `jti`
/// required, this node the audience, and [`LEEWAY_SECONDS`] of leeway.
fn checked_claims(
    cluster: &Cluster,
    node_name: &str,
    token: &str,
    public_key: &str,
) -> Result<Map<String, Value>, HttpError> {
    let not_verified = |why: &str| {
        refused(
            StatusCode::UNAUTHORIZED,
            &format!("The peer signature does not verify: {why}"),
        )
    };
    let key = crate::keys::public_key_der(public_key)
        .map_err(|_| not_verified("Could not deserialize key data."))?;
    let claims = jwt::signed_claims(token, &key).map_err(|why| not_verified(&why.to_string()))?;
    for name in ["exp", "iat", "iss", "aud", "jti"] {
        if !claims.contains_key(name) {
            return Err(not_verified(&format!(
                "Token is missing the \"{name}\" claim"
            )));
        }
    }
    let now = now();
    let issued = integer(&claims["iat"])
        .ok_or_else(|| not_verified("Issued At claim (iat) must be an integer."))?;
    if issued > now + LEEWAY_SECONDS {
        return Err(not_verified("The token is not yet valid (iat)"));
    }
    if let Some(start) = claims.get("nbf") {
        let start = integer(start)
            .ok_or_else(|| not_verified("Not Before claim (nbf) must be an integer."))?;
        if start > now + LEEWAY_SECONDS {
            return Err(not_verified("The token is not yet valid (nbf)"));
        }
    }
    let expires = integer(&claims["exp"])
        .ok_or_else(|| not_verified("Expiration Time claim (exp) must be an integer."))?;
    if expires <= now - LEEWAY_SECONDS {
        return Err(not_verified("Signature has expired"));
    }
    let audience = match &claims["aud"] {
        Value::String(one) => Some(vec![one.as_str()]),
        Value::Array(many) => many
            .iter()
            .map(Value::as_str)
            .collect::<Option<Vec<&str>>>(),
        _ => None,
    }
    .ok_or_else(|| not_verified("Invalid claim format in token"))?;
    if !audience.contains(&cluster.node_id.as_str()) {
        return Err(refused(
            StatusCode::MISDIRECTED_REQUEST,
            &format!(
                "This request was signed for another node; this is node {} ('{node_name}').",
                cluster.node_id
            ),
        ));
    }
    if claims.get("sub").is_some_and(|sub| !sub.is_string()) {
        return Err(not_verified("Subject must be a string"));
    }
    if !claims["jti"].is_string() {
        return Err(not_verified("JWT ID must be a string"));
    }
    Ok(claims)
}

/// Whether an approved node signed a request's token for this node, before the body the token
/// may name is read; [`verify_request`] still checks the request against it.
pub fn is_signed(app: &App, headers: &HeaderMap) -> bool {
    let Some(token) = headers
        .get("authorization")
        .and_then(|value| value.to_str().ok())
        .and_then(|header| header.strip_prefix(SCHEME))
        .and_then(|rest| rest.strip_prefix(' '))
    else {
        return false;
    };
    let Ok(unverified) = jwt::unverified_claims(token) else {
        return false;
    };
    let issuer = crate::yaml::python_str(unverified.get("iss").unwrap_or(&Value::Null));
    app.cluster
        .node(&issuer)
        .filter(|node| users::truthy(node.get("approved")))
        .is_some_and(|node| {
            let public_key = node
                .get("public_key")
                .and_then(Value::as_str)
                .unwrap_or_default();
            checked_claims(&app.cluster, &app.node_name, token, public_key).is_ok()
        })
}

/// Authenticate a peer request: the node that signed it and the token's claims.
///
/// `target` is the path and query as they came in, before the server decoded them; `body` the
/// request's body, `None` for one streamed, which a token must leave unbound.
///
/// # Errors
///
/// 401 off the peer listener or for a signature that does not verify or is for another request,
/// 403 for a node that is unknown or, where `approved`, not approved, 421 for a token signed for
/// another node.
pub fn verify_request(
    app: &App,
    method: &str,
    headers: &HeaderMap,
    target: &str,
    body: Option<&[u8]>,
    approved: bool,
) -> Result<Verified, HttpError> {
    let header = headers
        .get("authorization")
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default();
    let token = header
        .strip_prefix(SCHEME)
        .and_then(|rest| rest.strip_prefix(' '));
    let (true, Some(token)) = (on_peer_listener(app, headers), token) else {
        return Err(refused(StatusCode::UNAUTHORIZED, "Not a peer request."));
    };
    let unverified = jwt::unverified_claims(token)
        .map_err(|_| refused(StatusCode::UNAUTHORIZED, "Malformed peer token."))?;
    let issuer = crate::yaml::python_str(unverified.get("iss").unwrap_or(&Value::Null));
    let cluster = &app.cluster;
    let node = cluster
        .node(&issuer)
        .filter(|node| !approved || users::truthy(node.get("approved")))
        .ok_or_else(|| {
            refused(
                StatusCode::FORBIDDEN,
                "This node is not an approved member of the cluster.",
            )
        })?;
    let public_key = node
        .get("public_key")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let claims = checked_claims(cluster, &app.node_name, token, public_key)?;
    if claims.get("m").and_then(Value::as_str) != Some(method.to_uppercase().as_str())
        || claims.get("p").and_then(Value::as_str) != Some(target)
    {
        return Err(refused(
            StatusCode::UNAUTHORIZED,
            "The peer signature is for another request.",
        ));
    }
    let bound = claims.get("b").and_then(Value::as_str);
    if bound != Some("-") && (body.is_none() || bound != body.map(sha256_hex).as_deref()) {
        return Err(refused(
            StatusCode::UNAUTHORIZED,
            "The peer signature is for another body.",
        ));
    }
    let jti = claims["jti"].as_str().unwrap_or_default();
    if !cluster.first_sight(jti, now() + (TOKEN_SECONDS as f64) + 60.0) {
        return Err(refused(
            StatusCode::UNAUTHORIZED,
            "The peer request was sent before.",
        ));
    }
    Ok(Verified { node, claims })
}

/// Trusts exactly the certificates of the trust bundle, each its own anchor, as a context of
/// them with partial chains allowed trusts them.
#[derive(Debug)]
struct Pinned {
    /// None for any certificate, as the first contact of a join takes, which its proof answers.
    trusted: Option<Vec<CertificateDer<'static>>>,
    algorithms: WebPkiSupportedAlgorithms,
}

impl ServerCertVerifier for Pinned {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        if self
            .trusted
            .as_ref()
            .is_some_and(|trusted| !trusted.iter().any(|trusted| trusted == end_entity))
        {
            return Err(rustls::Error::InvalidCertificate(
                rustls::CertificateError::UnknownIssuer,
            ));
        }
        let (_, certificate) = x509_parser::parse_x509_certificate(end_entity).map_err(|_| {
            rustls::Error::InvalidCertificate(rustls::CertificateError::BadEncoding)
        })?;
        let at = i64::try_from(now.as_secs()).unwrap_or(i64::MAX);
        let validity = certificate.validity();
        if at < validity.not_before.timestamp() {
            return Err(rustls::Error::InvalidCertificate(
                rustls::CertificateError::NotValidYet,
            ));
        }
        if at > validity.not_after.timestamp() {
            return Err(rustls::Error::InvalidCertificate(
                rustls::CertificateError::Expired,
            ));
        }
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(message, cert, dss, &self.algorithms)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(message, cert, dss, &self.algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.algorithms.supported_schemes()
    }
}

/// The connections to other nodes' peer listeners, trusting the bundle it was built on.
#[derive(Clone)]
pub struct Client {
    pool: Pool<hyper_rustls::HttpsConnector<crate::fetch::EnvConnector>, Body>,
}

impl Client {
    /// A client trusting the certificates of `bundle`, PEM.
    #[must_use]
    pub fn new(bundle: &str) -> Self {
        Self::trusting(Some(
            CertificateDer::pem_slice_iter(bundle.as_bytes())
                .filter_map(Result::ok)
                .collect(),
        ))
    }

    /// A client taking any certificate, for the first contact of a join, whose answer the join
    /// code's proof authenticates.
    #[must_use]
    pub fn any() -> Self {
        Self::trusting(None)
    }

    fn trusting(trusted: Option<Vec<CertificateDer<'static>>>) -> Self {
        let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
        let algorithms = provider.signature_verification_algorithms;
        let tls = rustls::ClientConfig::builder_with_provider(Arc::clone(&provider))
            .with_safe_default_protocol_versions()
            .unwrap_or_else(|error| unreachable!("aws-lc-rs speaks TLS 1.2 and 1.3: {error}"))
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(Pinned {
                trusted,
                algorithms,
            }))
            .with_no_client_auth();
        let mut http = HttpConnector::new();
        http.enforce_http(false);
        http.set_connect_timeout(Some(Duration::from_secs(4)));
        // As asyncio's transports under httpx.
        http.set_nodelay(true);
        let name = ServerName::try_from(PEER_NAME)
            .unwrap_or_else(|error| unreachable!("a DNS name: {error}"));
        let connector = hyper_rustls::HttpsConnectorBuilder::new()
            .with_tls_config(tls)
            .https_only()
            .with_server_name_resolver(hyper_rustls::FixedServerNameResolver::new(name))
            .enable_http1()
            .wrap_connector(crate::fetch::EnvConnector::new(http));
        Self {
            pool: Pool::builder(hyper_util::rt::TokioExecutor::new()).build(connector),
        }
    }
}

/// The client of this node's current trust bundle.
fn client(app: &App) -> Client {
    let mut held = app
        .cluster
        .client
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    held.get_or_insert_with(|| Client::new(&app.cluster.certificates.trusted()))
        .clone()
}

/// Another node's answer.
pub struct Answer {
    /// Its status.
    pub status: StatusCode,
    /// Its headers.
    pub headers: HeaderMap,
    /// Its body.
    pub body: Bytes,
}

/// What a call to another node sends besides its path.
#[derive(Default)]
pub struct Call {
    /// The body, bound by the signature.
    pub content: Option<Vec<u8>>,
    /// A body streamed, which the signature leaves unbound.
    pub stream: Option<Body>,
    /// The user the call acts as.
    pub act: Option<Value>,
    /// Headers besides the signature.
    pub headers: Vec<(String, String)>,
}

/// Call another node on its peer listener.
///
/// # Errors
///
/// The node is not known or did not answer in `timeout`, in words like httpx's.
pub async fn call(
    app: &App,
    node_id: &str,
    method: &str,
    path: &str,
    call: Call,
    timeout: Duration,
) -> Result<Answer, String> {
    #[cfg(test)]
    if let Some(answered) = tests::answered(node_id, &format!("{method} {path}")).await {
        return answered;
    }
    let address = app
        .cluster
        .node(node_id)
        .and_then(|node| {
            node.get("address")
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
        .ok_or_else(|| format!("Node {node_id} is not known."))?;
    let to = Target {
        client: client(app),
        signer: (&app.key, &app.cluster.node_id),
        node_id,
        address: &address,
    };
    call_to(&to, method, path, call, timeout).await
}

/// A node called, and how: the connections, this node's key and id, the node's id and address.
pub struct Target<'a> {
    /// The connections.
    pub client: Client,
    /// This node's key and id.
    pub signer: (&'a crate::keys::ServerKey, &'a str),
    /// The node's id.
    pub node_id: &'a str,
    /// Its peer address.
    pub address: &'a str,
}

/// [`call`] a node a [`Target`] names.
///
/// # Errors
///
/// As [`call`].
pub async fn call_to(
    to: &Target<'_>,
    method: &str,
    path: &str,
    call: Call,
    timeout: Duration,
) -> Result<Answer, String> {
    let (node_id, address) = (to.node_id, to.address);
    let (bound, sent): (Option<Vec<u8>>, Body) = match (call.stream, call.content) {
        (Some(stream), _) => (None, stream),
        (None, content) => {
            let content = content.unwrap_or_default();
            (Some(content.clone()), body(content))
        }
    };
    let authorization = signed(
        to.signer,
        node_id,
        method,
        path,
        bound.as_deref(),
        call.act.as_ref(),
    )
    .map_err(|error| error.to_string())?;
    let mut request = hyper::Request::builder()
        .method(method)
        .uri(format!("https://{address}{}", wire_path(path)))
        .header("authorization", authorization);
    for (name, value) in &call.headers {
        request = request.header(name.as_str(), value.as_str());
    }
    let request = request.body(sent).map_err(|error| error.to_string())?;
    let pool = to.client.pool.clone();
    let exchange = async move {
        let response = pool
            .request(request)
            .await
            .map_err(|error| describe(&error))?;
        let (parts, incoming) = response.into_parts();
        let body = incoming
            .collect()
            .await
            .map_err(|error| describe(&error))?
            .to_bytes();
        Ok(Answer {
            status: parts.status,
            headers: parts.headers,
            body,
        })
    };
    tokio::time::timeout(timeout, exchange)
        .await
        .unwrap_or_else(|_| Err("timed out".to_owned()))
}

/// POST a body to another node's peer listener unsigned, taking any certificate it serves: the
/// first contact of a join, whose answer the join code's proof authenticates.
///
/// # Errors
///
/// The node did not answer in `timeout`, in words like httpx's.
pub async fn post_unverified(
    address: &str,
    path: &str,
    content: Vec<u8>,
    timeout: Duration,
) -> Result<Answer, String> {
    let request = hyper::Request::builder()
        .method("POST")
        .uri(format!("https://{address}{}", wire_path(path)))
        .header("content-type", "application/json")
        .body(body(content))
        .map_err(|error| error.to_string())?;
    let pool = Client::any().pool;
    let exchange = async move {
        let response = pool
            .request(request)
            .await
            .map_err(|error| describe(&error))?;
        let (parts, incoming) = response.into_parts();
        let body = incoming
            .collect()
            .await
            .map_err(|error| describe(&error))?
            .to_bytes();
        Ok(Answer {
            status: parts.status,
            headers: parts.headers,
            body,
        })
    };
    tokio::time::timeout(timeout, exchange)
        .await
        .unwrap_or_else(|_| Err("timed out".to_owned()))
}

fn describe(error: &dyn std::error::Error) -> String {
    let mut text = error.to_string();
    let mut source = error.source();
    while let Some(cause) = source {
        text.push_str(&format!(": {cause}"));
        source = cause.source();
    }
    text
}

/// Ask one node for its status and note whether it answered.
async fn poll_one(app: &App, node_id: &str, timeout: Duration) {
    let cluster = &app.cluster;
    let name = cluster
        .node(node_id)
        .and_then(|node| node.get("name").and_then(Value::as_str).map(str::to_owned))
        .unwrap_or_else(|| node_id.to_owned());
    #[cfg(test)]
    let answered = tests::polled(node_id);
    #[cfg(not(test))]
    let answered = None;
    let asked = match answered {
        Some(answered) => answered,
        None => {
            call(
                app,
                node_id,
                "GET",
                "/peer/status",
                Call::default(),
                timeout,
            )
            .await
        }
    };
    let outcome = asked.and_then(|answer| {
        if answer.status != StatusCode::OK {
            let reason = serde_json::from_slice::<Value>(&answer.body)
                .ok()
                .and_then(|document| document.get("detail").map(crate::yaml::python_str))
                .unwrap_or_else(|| {
                    String::from_utf8_lossy(&answer.body)
                        .chars()
                        .take(200)
                        .collect()
                });
            let address = cluster
                .node(node_id)
                .and_then(|node| {
                    node.get("address")
                        .and_then(Value::as_str)
                        .map(str::to_owned)
                })
                .unwrap_or_default();
            return Err(format!(
                "{address} answered {}: {reason}",
                answer.status.as_u16()
            ));
        }
        serde_json::from_slice::<Value>(&answer.body).map_err(|error| error.to_string())
    });
    let mut peers = cluster.peers();
    let entry = peers.entry(node_id.to_owned()).or_insert_with(|| Peer {
        missed: MISSED_POLLS,
        ..Peer::default()
    });
    match outcome {
        Ok(status) => {
            if !entry.error.is_empty() {
                log::info!("Node '{name}' is answering again.");
            }
            *entry = Peer {
                seen: now(),
                missed: 0,
                status: Some(status),
                error: String::new(),
            };
        }
        Err(reason) => {
            // Said once per reason, so a node that is away does not fill the log.
            if reason != entry.error {
                log::warn!("Node '{name}' is not answering: {reason}");
            }
            entry.error = reason;
            entry.missed = (entry.missed + 1).min(MISSED_POLLS);
        }
    }
}

/// Ask every other approved node, or only those answering, for its status at once.
pub async fn refresh_peers(app: &App, timeout: Duration, alive: bool) {
    let cluster = &app.cluster;
    if !cluster.is_approved(None) {
        return;
    }
    let others: Vec<String> = cluster
        .registry()
        .nodes
        .iter()
        .filter(|(id, node)| **id != cluster.node_id && users::truthy(node.get("approved")))
        .map(|(id, _)| id.clone())
        .filter(|id| !alive || cluster.is_alive(id))
        .collect();
    futures_util::future::join_all(others.iter().map(|id| poll_one(app, id, timeout))).await;
}

/// How old another node's status may be to place a launch by.
const COUNTED: f64 = 1.0;

/// Ask the answering nodes that run sessions for theirs before a launch is placed among them, but
/// for those that told a moment ago.
pub async fn refresh_counts(app: &App) {
    let others: Vec<String> = super::members(app, Some("runtime"), true)
        .into_iter()
        .filter(|id| *id != app.cluster.node_id)
        .filter(|id| {
            app.cluster
                .peers()
                .get(id)
                .is_none_or(|peer| now() - peer.seen > COUNTED)
        })
        .collect();
    let timeout = Duration::from_secs(2);
    futures_util::future::join_all(others.iter().map(|id| poll_one(app, id, timeout))).await;
}

/// Tell the other nodes the shared records changed, so they look now instead of at their next
/// poll.
pub async fn announce(app: &App) {
    let others: Vec<String> = super::members(app, None, true)
        .into_iter()
        .filter(|id| *id != app.cluster.node_id)
        .collect();
    let tell = |node_id: String| async move {
        let notice = Call {
            content: Some(br#"{"keys": []}"#.to_vec()),
            headers: vec![("content-type".into(), "application/json".into())],
            ..Call::default()
        };
        let _ = call(
            app,
            &node_id,
            "POST",
            "/peer/notify",
            notice,
            Duration::from_secs(5),
        )
        .await;
    };
    futures_util::future::join_all(others.into_iter().map(tell)).await;
}

/// The other nodes that hold home directories of `username`.
#[must_use]
pub fn holders_elsewhere(app: &App, username: &str) -> Vec<String> {
    let records = std::path::Path::new(&app.settings.cluster_path);
    let mut holders: Vec<String> = crate::homes::record(records, username)
        .values()
        .map(crate::yaml::python_str)
        .filter(|node| *node != app.cluster.node_id)
        .collect();
    holders.sort();
    holders.dedup();
    holders
}

/// Have the nodes that hold a deleted user's home directories drop the storage they hold for the
/// name, which the next user of the name would otherwise get.
pub async fn drop_elsewhere(app: &App, username: &str) {
    for node_id in holders_elsewhere(app, username) {
        let name = app
            .cluster
            .node(&node_id)
            .and_then(|node| node.get("name").and_then(Value::as_str).map(str::to_owned))
            .unwrap_or_else(|| node_id.clone());
        let path = format!("/peer/users/{username}");
        match call(
            app,
            &node_id,
            "DELETE",
            &path,
            Call::default(),
            Duration::from_secs(120),
        )
        .await
        {
            Ok(answer) if answer.status.as_u16() >= 300 => log::warn!(
                "Node '{name}' kept the storage of deleted user '{username}': {}",
                answer.status.as_u16()
            ),
            Ok(_) => {}
            Err(why) => log::warn!(
                "Node '{name}' did not answer to delete the storage of '{username}': {why}"
            ),
        }
    }
}

/// The `act` claim of a signed-in user.
#[must_use]
pub fn acting(username: &str, provider_groups: &[String], is_admin: bool, via: &str) -> Value {
    json!({
        "username": username,
        "provider_groups": provider_groups,
        "is_admin": is_admin,
        "via": via,
    })
}

#[cfg(test)]
mod tls_tests;

#[cfg(test)]
pub(crate) mod tests {
    use std::collections::HashMap;

    use super::*;
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

    /// The status each other node answers a poll with, by node id, and the nodes polled.
    struct Polls {
        statuses: HashMap<String, Value>,
        asked: Vec<String>,
    }

    thread_local! {
        /// The polls of this thread's case, answered in place of asking the nodes.
        static POLLS: std::cell::RefCell<Option<Polls>> = const { std::cell::RefCell::new(None) };
    }

    /// Have the other nodes answer the polls of this thread's case from `statuses`, by node id;
    /// one not there does not answer.
    pub(crate) fn answer_polls(statuses: HashMap<String, Value>) {
        POLLS.set(Some(Polls {
            statuses,
            asked: Vec::new(),
        }));
    }

    /// The nodes this thread's case polled.
    pub(crate) fn polls() -> Vec<String> {
        POLLS.with_borrow(|polls| {
            polls
                .as_ref()
                .map(|polls| polls.asked.clone())
                .unwrap_or_default()
        })
    }

    /// What a call to a node answers, after how long, by the node and `METHOD path`.
    type Calls = HashMap<(String, String), (Duration, StatusCode, Value)>;

    /// The answers to this thread's case's calls, and the calls made.
    struct Answered {
        answers: Calls,
        made: Vec<(String, String)>,
    }

    thread_local! {
        static CALLS: std::cell::RefCell<Option<Answered>> = const { std::cell::RefCell::new(None) };
    }

    /// Have the other nodes answer the calls of this thread's case from `calls`; one not there is
    /// answered 404.
    pub(crate) fn answer_calls(
        calls: impl IntoIterator<Item = ((String, String), (Duration, StatusCode, Value))>,
    ) {
        CALLS.set(Some(Answered {
            answers: calls.into_iter().collect(),
            made: Vec::new(),
        }));
    }

    /// The calls made to a node, as `METHOD path`.
    pub(crate) fn called(node_id: &str) -> Vec<String> {
        CALLS.with_borrow(|calls| {
            let made = calls.as_ref().map(|calls| calls.made.as_slice());
            let made = made.unwrap_or_default().iter();
            made.filter(|(node, _)| node == node_id)
                .map(|(_, call)| call.clone())
                .collect()
        })
    }

    pub(super) async fn answered(node_id: &str, call: &str) -> Option<Result<Answer, String>> {
        let (wait, status, body) = CALLS.with_borrow_mut(|calls| {
            let Answered { answers, made } = calls.as_mut()?;
            let key = (node_id.to_owned(), call.to_owned());
            made.push(key.clone());
            Some(answers.get(&key).cloned().unwrap_or((
                Duration::ZERO,
                StatusCode::NOT_FOUND,
                json!({ "detail": "Not Found" }),
            )))
        })?;
        tokio::time::sleep(wait).await;
        Some(Ok(Answer {
            status,
            headers: HeaderMap::new(),
            body: Bytes::from(body.to_string()),
        }))
    }

    pub(super) fn polled(node_id: &str) -> Option<Result<Answer, String>> {
        POLLS.with_borrow_mut(|polls| {
            let polls = polls.as_mut()?;
            polls.asked.push(node_id.to_owned());
            Some(
                polls
                    .statuses
                    .get(node_id)
                    .map(|status| Answer {
                        status: StatusCode::OK,
                        headers: HeaderMap::new(),
                        body: Bytes::from(status.to_string()),
                    })
                    .ok_or_else(|| "connection refused".to_owned()),
            )
        })
    }

    /// A peer listener serving the certificate of `state`: the key exchange group it agreed on.
    async fn listener(state: &std::path::Path) -> (u16, tokio::task::JoinHandle<Option<String>>) {
        let (cert, key, _) = super::super::certificates::paths(state);
        let chain = vec![CertificateDer::from_pem_file(cert).expect("the certificate")];
        let key = rustls::pki_types::PrivateKeyDer::from_pem_file(key).expect("the key");
        let config = rustls::ServerConfig::builder_with_provider(Arc::new(
            rustls::crypto::aws_lc_rs::default_provider(),
        ))
        .with_safe_default_protocol_versions()
        .expect("versions")
        .with_no_client_auth()
        .with_single_cert(chain, key)
        .expect("a server");
        let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(config));
        let socket = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("a port");
        let port = socket.local_addr().expect("an address").port();
        let served = tokio::spawn(async move {
            let (stream, _) = socket.accept().await.ok()?;
            let mut tls = acceptor.accept(stream).await.ok()?;
            let group = tls
                .get_ref()
                .1
                .negotiated_key_exchange_group()
                .map(|group| format!("{:?}", group.name()));
            let mut request = vec![0; 4096];
            let _ = tls.read(&mut request).await;
            let _ = tls
                .write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 2\r\nconnection: close\r\n\r\nok")
                .await;
            let _ = tls.shutdown().await;
            group
        });
        (port, served)
    }

    async fn get(client: &Client, port: u16) -> Result<StatusCode, String> {
        let request = hyper::Request::get(format!("https://127.0.0.1:{port}/peer/status"))
            .body(body(Vec::new()))
            .map_err(|error| error.to_string())?;
        client
            .pool
            .request(request)
            .await
            .map(|answer| answer.status())
            .map_err(|error| describe(&error))
    }

    #[tokio::test]
    async fn a_peer_is_reached_by_the_name_of_the_certificate_pinned_and_post_quantum_first() {
        let state = tempfile::tempdir().expect("a directory");
        let own =
            super::super::certificates::Certificates::init_with(state.path(), |_, _, _| false);
        let (port, served) = listener(state.path()).await;
        assert_eq!(
            get(&Client::new(&own.own()), port).await,
            Ok(StatusCode::OK)
        );
        assert_eq!(
            served.await.expect("served").as_deref(),
            Some("X25519MLKEM768")
        );
        let stranger = tempfile::tempdir().expect("a directory");
        let other =
            super::super::certificates::Certificates::init_with(stranger.path(), |_, _, _| false);
        let (port, _served) = listener(state.path()).await;
        let refused = get(&Client::new(&other.own()), port).await;
        assert!(refused.is_err_and(|why| why.contains("UnknownIssuer")));
    }

    #[test]
    fn a_path_is_signed_as_it_goes_on_the_wire() {
        assert_eq!(
            wire_path("/peer/store/files/alice/My Doc.txt"),
            "/peer/store/files/alice/My%20Doc.txt"
        );
        assert_eq!(
            wire_path("/peer/store/files/a/%C3%9C+b"),
            "/peer/store/files/a/%C3%9C+b"
        );
        assert_eq!(
            wire_path("/peer/store/files/a/Über"),
            "/peer/store/files/a/%C3%9Cber"
        );
        assert_eq!(wire_path("/x?q=a b&c=?/"), "/x?q=a%20b&c=?/");
        assert_eq!(wire_path("/50%"), "/50%");
        assert_eq!(wire_path("/a^b|c\"{d}`"), "/a^b|c%22%7Bd%7D%60");
        assert_eq!(wire_path("/a?b c&d=%zz^|\"{}"), "/a?b%20c&d=%zz^|%22{}");
    }
}
