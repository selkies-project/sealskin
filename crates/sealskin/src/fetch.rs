// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! What the server fetches from the web: an app store, its autostart scripts, and the pictures of
//! applications and links, as the Python server fetches them with httpx.
//!
//! A fetch is `http` or `https` (rustls on aws-lc-rs, the system's roots), HTTP/1.1, and gives up
//! after its timeout. One of the node's own (a store, an administrator's picture) carries the
//! credential `netrc_path` holds for its host and follows redirects, the credential dropped once a
//! redirect leaves the host; one somebody else chose ([`public`], the Python server's
//! `netguard.fetch` with `public_only`) is resolved here, refused unless every address of its host
//! is of the public internet, connected to the address checked, and carries no credential.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use base64::Engine as _;
use http_body_util::{BodyExt as _, Empty};
use hyper::body::Bytes;
use hyper::header::{HeaderMap, HeaderName, HeaderValue};
use hyper_util::client::legacy::Client;
use hyper_util::client::legacy::connect::HttpConnector;
use hyper_util::client::legacy::connect::dns::Name;

/// Redirects httpx follows before giving up.
const MAX_REDIRECTS: usize = 20;
/// Redirects a fetch of somebody else's address follows.
const PUBLIC_REDIRECTS: usize = 4;
/// What a fetch of somebody else's address names itself.
const USER_AGENT: &str =
    "Mozilla/5.0 (compatible; SealSkin-Dashboard; +https://github.com/selkies-project/sealskin)";

/// What an address answered.
#[derive(Debug)]
pub struct Answer {
    /// The status.
    pub status: u16,
    /// The headers.
    pub headers: HeaderMap,
    /// The body.
    pub body: Vec<u8>,
    /// The address that answered, after redirects.
    pub url: String,
}

impl Answer {
    /// The `Content-Type` without its parameters, lower case.
    #[must_use]
    pub fn media_type(&self) -> String {
        self.headers
            .get("content-type")
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default()
            .split(';')
            .next()
            .unwrap_or_default()
            .trim()
            .to_lowercase()
    }

    /// The body as text, as httpx decodes it.
    #[must_use]
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }

    /// httpx's `raise_for_status`: the account of a 4xx or 5xx answer.
    ///
    /// # Errors
    ///
    /// An answer of 400 or more.
    pub fn error_for_status(&self) -> Result<(), String> {
        error_for_status(self.status, &self.url)
    }
}

/// httpx's `raise_for_status`: the account of a 4xx or 5xx answer from `url`.
///
/// # Errors
///
/// A status of 400 or more.
pub fn error_for_status(status: u16, url: &str) -> Result<(), String> {
    let kind = match status {
        400..=499 => "Client error",
        500..=599 => "Server error",
        _ => return Ok(()),
    };
    let reason = hyper::StatusCode::from_u16(status)
        .ok()
        .and_then(|status| status.canonical_reason())
        .unwrap_or_default();
    Err(format!(
        "{kind} '{status} {reason}' for url '{url}'\nFor more information check: https://developer.mozilla.org/en-US/docs/Web/HTTP/Status/{status}"
    ))
}

/// Resolves every name to the addresses already checked for it.
#[derive(Clone)]
struct Pinned(Vec<SocketAddr>);

impl tower_service::Service<Name> for Pinned {
    type Response = std::vec::IntoIter<SocketAddr>;
    type Error = std::io::Error;
    type Future = std::future::Ready<Result<Self::Response, Self::Error>>;

    fn poll_ready(
        &mut self,
        _: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Result<(), Self::Error>> {
        std::task::Poll::Ready(Ok(()))
    }

    fn call(&mut self, _: Name) -> Self::Future {
        std::future::ready(Ok(self.0.clone().into_iter()))
    }
}

/// A certificate taken as it comes, for an address the administrator named; the handshake's
/// signatures are still checked against it.
#[derive(Debug)]
pub(crate) struct Unchecked(pub(crate) rustls::crypto::WebPkiSupportedAlgorithms);

impl rustls::client::danger::ServerCertVerifier for Unchecked {
    fn verify_server_cert(
        &self,
        _end_entity: &rustls_pki_types::CertificateDer<'_>,
        _intermediates: &[rustls_pki_types::CertificateDer<'_>],
        _server_name: &rustls_pki_types::ServerName<'_>,
        _ocsp_response: &[u8],
        _now: rustls_pki_types::UnixTime,
    ) -> Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
        Ok(rustls::client::danger::ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &rustls_pki_types::CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(message, cert, dss, &self.0)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &rustls_pki_types::CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(message, cert, dss, &self.0)
    }

    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        self.0.supported_schemes()
    }
}

fn tls() -> rustls::ClientConfig {
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let mut roots = rustls::RootCertStore::empty();
    for certificate in rustls_native_certs::load_native_certs().certs {
        let _ = roots.add(certificate);
    }
    rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .unwrap_or_else(|error| unreachable!("aws-lc-rs speaks TLS 1.2 and 1.3: {error}"))
        .with_root_certificates(roots)
        .with_no_client_auth()
}

async fn send_with<R>(
    connector: hyper_rustls::HttpsConnector<HttpConnector<R>>,
    url: &url::Url,
    headers: &HeaderMap,
) -> Result<hyper::Response<hyper::body::Incoming>, String>
where
    R: tower_service::Service<Name> + Clone + Send + Sync + 'static,
    R::Response: Iterator<Item = SocketAddr>,
    R::Future: Send,
    R::Error: Into<Box<dyn std::error::Error + Send + Sync>>,
{
    let client: Client<_, Empty<Bytes>> =
        Client::builder(hyper_util::rt::TokioExecutor::new()).build(connector);
    let mut request = hyper::Request::get(url.as_str())
        .body(Empty::new())
        .map_err(|error| error.to_string())?;
    *request.headers_mut() = headers.clone();
    client
        .request(request)
        .await
        .map_err(|error| describe(&error))
}

/// The error and its causes, as one line.
pub(crate) fn describe(error: &dyn std::error::Error) -> String {
    let mut text = error.to_string();
    let mut source = error.source();
    while let Some(cause) = source {
        text.push_str(&format!(": {cause}"));
        source = cause.source();
    }
    text
}

pub(crate) fn connector<R>(resolver: R) -> hyper_rustls::HttpsConnector<HttpConnector<R>> {
    connector_within(resolver, Duration::from_secs(15))
}

/// [`connector`], a connection given `connect` to open.
pub(crate) fn connector_within<R>(
    resolver: R,
    connect: Duration,
) -> hyper_rustls::HttpsConnector<HttpConnector<R>> {
    let mut http = HttpConnector::new_with_resolver(resolver);
    http.enforce_http(false);
    http.set_connect_timeout(Some(connect));
    hyper_rustls::HttpsConnectorBuilder::new()
        .with_tls_config(tls())
        .https_or_http()
        .enable_http1()
        .wrap_connector(http)
}

/// How the error of an answer longer than it may be begins.
const TOO_LONG: &str = "The answer is longer than";

/// Whether `error` refused an answer for being longer than it may be.
#[must_use]
pub fn too_long(error: &str) -> bool {
    error.starts_with(TOO_LONG)
}

async fn read(
    response: hyper::Response<hyper::body::Incoming>,
    url: &url::Url,
    most: Option<usize>,
) -> Result<Answer, String> {
    let status = response.status().as_u16();
    let headers = response.headers().clone();
    let mut body = response.into_body();
    let mut data = Vec::new();
    while let Some(frame) = body.frame().await {
        let frame = frame.map_err(|error| describe(&error))?;
        if let Some(chunk) = frame.data_ref() {
            data.extend_from_slice(chunk);
            if most.is_some_and(|most| data.len() > most) {
                return Err(format!("{TOO_LONG} {} bytes.", most.unwrap_or(0)));
            }
        }
    }
    Ok(Answer {
        status,
        headers,
        body: data,
        url: url.to_string(),
    })
}

fn redirect(status: u16, headers: &HeaderMap, from: &url::Url) -> Option<url::Url> {
    if !matches!(status, 301 | 302 | 303 | 307 | 308) {
        return None;
    }
    let location = headers.get("location")?.to_str().ok()?;
    from.join(location).ok()
}

/// The `Authorization` the netrc file at `path` gives a host, as httpx's `NetRCAuth` gives it:
/// the host's `machine` entry, else `default`, when it has a password.
#[must_use]
pub fn netrc_authorization(path: &str, host: &str) -> Option<String> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return None,
        Err(error) => {
            // The kind alone, as Python names it: the message may quote the file.
            let kind = match error.kind() {
                std::io::ErrorKind::PermissionDenied => "PermissionError",
                std::io::ErrorKind::IsADirectory => "IsADirectoryError",
                std::io::ErrorKind::InvalidData => "UnicodeDecodeError",
                _ => "OSError",
            };
            crate::log_as!(
                "app.registries",
                warn,
                "HTTP credentials not read from {path}: {kind}"
            );
            return None;
        }
    };
    let mut tokens = text.split_whitespace();
    let mut entries: Vec<(Option<String>, String, String)> = Vec::new();
    let mut current: Option<(Option<String>, String, String)> = None;
    while let Some(token) = tokens.next() {
        match token {
            "machine" | "default" => {
                entries.extend(current.take());
                let machine = if token == "machine" {
                    Some(tokens.next()?.to_owned())
                } else {
                    None
                };
                current = Some((machine, String::new(), String::new()));
            }
            "login" | "user" => {
                if let Some(entry) = current.as_mut() {
                    tokens.next()?.clone_into(&mut entry.1);
                }
            }
            "password" => {
                if let Some(entry) = current.as_mut() {
                    tokens.next()?.clone_into(&mut entry.2);
                }
            }
            "account" => {
                tokens.next();
            }
            "macdef" => return None,
            _ => {}
        }
    }
    entries.extend(current);
    let found = entries
        .iter()
        .find(|(machine, _, _)| machine.as_deref() == Some(host))
        .or_else(|| entries.iter().find(|(machine, _, _)| machine.is_none()))?;
    if found.2.is_empty() {
        return None;
    }
    let pair = format!("{}:{}", found.1, found.2);
    Some(format!(
        "Basic {}",
        base64::engine::general_purpose::STANDARD.encode(pair)
    ))
}

fn parse(url: &str) -> Result<url::Url, String> {
    // Not the address itself: its query may carry a session's token.
    let parsed = url::Url::parse(url).map_err(|error| format!("Invalid URL: {error}"))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(format!(
            "Request URL has an unsupported protocol '{}://'.",
            parsed.scheme()
        ));
    }
    Ok(parsed)
}

/// `GET` an address of the node's own, as httpx does with `NetRCAuth` over the netrc file at
/// `netrc`: redirects followed where `follow`, the whole exchange bounded by `timeout`.
///
/// # Errors
///
/// What httpx raises as a `RequestError`: an address that is not one, no connection, a timeout,
/// too many redirects, or a body cut short or longer than `most`.
pub async fn get(
    url: &str,
    follow: bool,
    timeout: Duration,
    netrc: &str,
    extra: &[(&str, String)],
    most: Option<usize>,
) -> Result<Answer, String> {
    let exchange = async {
        let mut url = parse(url)?;
        let first = url.clone();
        let mut headers = HeaderMap::new();
        headers.insert(
            hyper::header::USER_AGENT,
            HeaderValue::from_static("python-httpx/0.29.0"),
        );
        headers.insert(hyper::header::ACCEPT, HeaderValue::from_static("*/*"));
        for (name, value) in extra {
            if let (Ok(name), Ok(value)) = (
                HeaderName::from_bytes(name.as_bytes()),
                HeaderValue::from_str(value),
            ) {
                headers.insert(name, value);
            }
        }
        if let Some(authorization) = url
            .host_str()
            .and_then(|host| netrc_authorization(netrc, host))
            .and_then(|value| HeaderValue::from_str(&value).ok())
        {
            headers.insert(hyper::header::AUTHORIZATION, authorization);
        }
        for _ in 0..=MAX_REDIRECTS {
            let response = send_with(
                connector(hyper_util::client::legacy::connect::dns::GaiResolver::new()),
                &url,
                &headers,
            )
            .await?;
            if follow
                && let Some(next) = redirect(response.status().as_u16(), response.headers(), &url)
            {
                if next.origin() != first.origin() {
                    headers.remove(hyper::header::AUTHORIZATION);
                }
                url = parse(next.as_str())?;
                continue;
            }
            return read(response, &url, most).await;
        }
        Err("Exceeded maximum allowed redirects.".to_owned())
    };
    tokio::time::timeout(timeout, exchange)
        .await
        .map_err(|_| "timed out".to_owned())?
}

/// `POST` an urlencoded form to an address of the node's own as httpx posts `data=`: one exchange,
/// no redirect followed, `headers` beside the client's own, within `timeout`.
///
/// # Errors
///
/// What httpx raises as a `RequestError` (see [`get`]).
pub async fn post_form(
    url: &str,
    headers: &[(&str, String)],
    body: String,
    timeout: Duration,
) -> Result<Answer, String> {
    let exchange = async {
        let url = parse(url)?;
        let mut request = hyper::Request::post(url.as_str())
            .header(hyper::header::USER_AGENT, "python-httpx/0.29.0")
            .header(hyper::header::ACCEPT, "*/*")
            .header(hyper::header::CONTENT_LENGTH, body.len())
            .header(
                hyper::header::CONTENT_TYPE,
                "application/x-www-form-urlencoded",
            )
            .body(http_body_util::Full::new(Bytes::from(body)))
            .map_err(|error| error.to_string())?;
        for (name, value) in headers {
            if let (Ok(name), Ok(value)) = (
                HeaderName::from_bytes(name.as_bytes()),
                HeaderValue::from_str(value),
            ) {
                request.headers_mut().insert(name, value);
            }
        }
        let client: Client<_, http_body_util::Full<Bytes>> =
            Client::builder(hyper_util::rt::TokioExecutor::new()).build(connector(
                hyper_util::client::legacy::connect::dns::GaiResolver::new(),
            ));
        let response = client
            .request(request)
            .await
            .map_err(|error| describe(&error))?;
        read(response, &url, None).await
    };
    tokio::time::timeout(timeout, exchange)
        .await
        .map_err(|_| "timed out".to_owned())?
}

/// A fetch of somebody else's address refused, or what failed.
#[derive(Debug)]
pub struct Refused(pub String);

/// Whether an address is of the public internet, as `netguard.is_public` judges it with Python's
/// `ipaddress`.
#[must_use]
pub fn is_public(address: IpAddr) -> bool {
    let address = match address {
        IpAddr::V6(v6) => {
            let bits = u128::from(v6);
            if bits >> 118 == 0xfec0 >> 6 {
                // Site-local, `fec0::/10`.
                return false;
            }
            let embedded = v6
                .to_ipv4_mapped()
                .or_else(|| (bits >> 112 == 0x2002).then(|| v4_of(bits >> 80)))
                .or_else(|| (bits >> 96 == 0x2001_0000).then(|| v4_of(!bits)))
                .or_else(|| {
                    (bits >> 32 == 0x0064_ff9b_0000_0000_0000_0000 || bits >> 32 == 0)
                        .then(|| v4_of(bits))
                });
            embedded.map_or(IpAddr::V6(v6), IpAddr::V4)
        }
        v4 => v4,
    };
    match address {
        IpAddr::V4(v4) => global_v4(v4) && !v4.is_multicast(),
        IpAddr::V6(v6) => !private_v6(v6) && !v6.is_multicast(),
    }
}

fn v4_of(bits: u128) -> Ipv4Addr {
    #[expect(clippy::cast_possible_truncation, reason = "the low 32 bits")]
    Ipv4Addr::from(bits as u32)
}

fn within_v4(address: Ipv4Addr, network: [u8; 4], prefix: u32) -> bool {
    let mask = if prefix == 0 {
        0
    } else {
        u32::MAX << (32 - prefix)
    };
    u32::from(address) & mask == u32::from(Ipv4Addr::from(network)) & mask
}

fn within_v6(address: Ipv6Addr, network: u128, prefix: u32) -> bool {
    let mask = if prefix == 0 {
        0
    } else {
        u128::MAX << (128 - prefix)
    };
    u128::from(address) & mask == network & mask
}

/// `IPv4Address.is_global`: outside `100.64.0.0/10` and not private.
fn global_v4(address: Ipv4Addr) -> bool {
    const PRIVATE: [([u8; 4], u32); 14] = [
        ([0, 0, 0, 0], 8),
        ([10, 0, 0, 0], 8),
        ([127, 0, 0, 0], 8),
        ([169, 254, 0, 0], 16),
        ([172, 16, 0, 0], 12),
        ([192, 0, 0, 0], 24),
        ([192, 0, 0, 170], 31),
        ([192, 0, 2, 0], 24),
        ([192, 168, 0, 0], 16),
        ([198, 18, 0, 0], 15),
        ([198, 51, 100, 0], 24),
        ([203, 0, 113, 0], 24),
        ([240, 0, 0, 0], 4),
        ([255, 255, 255, 255], 32),
    ];
    const EXCEPTIONS: [([u8; 4], u32); 2] = [([192, 0, 0, 9], 32), ([192, 0, 0, 10], 32)];
    let private = PRIVATE
        .iter()
        .any(|(network, prefix)| within_v4(address, *network, *prefix))
        && !EXCEPTIONS
            .iter()
            .any(|(network, prefix)| within_v4(address, *network, *prefix));
    !within_v4(address, [100, 64, 0, 0], 10) && !private
}

/// `IPv6Address.is_private`.
fn private_v6(address: Ipv6Addr) -> bool {
    const PRIVATE: [(u128, u32); 11] = [
        (1, 128),
        (0, 128),
        (0xffff_0000_0000, 96),
        (0x0064_ff9b_0001 << 80, 48),
        (0x0100 << 112, 64),
        (0x2001 << 112, 23),
        (0x2001_0db8 << 96, 32),
        (0x2002 << 112, 16),
        (0x3fff << 112, 20),
        (0xfc00 << 112, 7),
        (0xfe80 << 112, 10),
    ];
    const EXCEPTIONS: [(u128, u32); 6] = [
        ((0x2001_0001 << 96) | 1, 128),
        ((0x2001_0001 << 96) | 2, 128),
        (0x2001_0003 << 96, 32),
        (0x2001_0004_0112 << 80, 48),
        (0x2001_0020 << 96, 28),
        (0x2001_0030 << 96, 28),
    ];
    PRIVATE
        .iter()
        .any(|(network, prefix)| within_v6(address, *network, *prefix))
        && !EXCEPTIONS
            .iter()
            .any(|(network, prefix)| within_v6(address, *network, *prefix))
}

/// The scheme's host and port of an `http` or `https` address with no user name or password.
fn split(url: &url::Url) -> Result<(String, u16), Refused> {
    if !matches!(url.scheme(), "http" | "https") || url.host_str().is_none_or(str::is_empty) {
        return Err(Refused(
            "The address is not an http or https address.".into(),
        ));
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(Refused(
            "The address carries a user name or a password.".into(),
        ));
    }
    let host = url.host_str().unwrap_or_default();
    let host = host
        .strip_prefix('[')
        .and_then(|inner| inner.strip_suffix(']'))
        .unwrap_or(host)
        .to_owned();
    Ok((host, url.port_or_known_default().unwrap_or(80)))
}

/// How [`typed`] fetches an address somebody typed.
#[derive(Clone, Debug)]
pub struct Typed {
    /// Refuse any host that is not of the public internet, at every hop.
    pub public_only: bool,
    /// The HTTP method.
    pub method: String,
    /// Headers sent besides the client's own, which they replace.
    pub headers: Vec<(String, String)>,
    /// A body to send.
    pub body: Option<String>,
    /// Bytes of the answer read at most; a longer one is refused.
    pub most: usize,
    /// How long the whole exchange may take.
    pub timeout: Duration,
}

impl Typed {
    /// A `GET` with no headers of the caller's.
    #[must_use]
    pub fn get(public_only: bool, most: usize, timeout: Duration) -> Self {
        Self {
            public_only,
            method: "GET".into(),
            headers: Vec::new(),
            body: None,
            most,
            timeout,
        }
    }
}

/// What an address somebody typed answered.
#[derive(Debug)]
pub struct Fetched {
    /// The status.
    pub status: u16,
    /// The body.
    pub body: Vec<u8>,
    /// The `Content-Type` without its parameters, lower case.
    pub media_type: String,
    /// How long the answer took.
    pub seconds: f64,
}

/// httpx's name of what failed: the exception class `netguard.fetch` reports.
fn failure(error: &hyper_util::client::legacy::Error) -> &'static str {
    if error.is_connect() {
        "ConnectError"
    } else {
        "RemoteProtocolError"
    }
}

async fn send_typed<R>(
    connector: hyper_rustls::HttpsConnector<HttpConnector<R>>,
    method: &str,
    url: &url::Url,
    headers: &HeaderMap,
    body: Option<&str>,
) -> Result<hyper::Response<hyper::body::Incoming>, Refused>
where
    R: tower_service::Service<Name> + Clone + Send + Sync + 'static,
    R::Response: Iterator<Item = SocketAddr>,
    R::Future: Send,
    R::Error: Into<Box<dyn std::error::Error + Send + Sync>>,
{
    let client: Client<_, http_body_util::Full<Bytes>> =
        Client::builder(hyper_util::rt::TokioExecutor::new()).build(connector);
    let content = Bytes::from(body.unwrap_or_default().to_owned());
    let mut request = hyper::Request::builder()
        .method(method)
        .uri(url.as_str())
        .body(http_body_util::Full::new(content))
        .map_err(|_| Refused("The address could not be fetched: UnsupportedProtocol.".into()))?;
    *request.headers_mut() = headers.clone();
    if let Some(body) = body {
        request
            .headers_mut()
            .insert(hyper::header::CONTENT_LENGTH, HeaderValue::from(body.len()));
    }
    client.request(request).await.map_err(|error| {
        Refused(format!(
            "The address could not be fetched: {}.",
            failure(&error)
        ))
    })
}

/// The scheme's host and port of an address, as `netguard.split` reads it.
fn typed_split(url: &str) -> Result<(url::Url, String, u16), Refused> {
    let parsed =
        url::Url::parse(url).map_err(|_| Refused("The address is not a web address.".into()))?;
    let (host, port) = split(&parsed)?;
    Ok((parsed, host, port))
}

/// Fetch an address somebody typed, as the Python server's `netguard.fetch`: `http` or `https`,
/// no credential of the node, redirects followed by hand (a caller's headers and body dropped
/// once one leaves the first host), at most `most` bytes, within `timeout`; with `public_only`,
/// every hop's host resolved here, refused unless all its addresses are public, and connected to
/// the addresses checked.
///
/// # Errors
///
/// An address that may not be fetched, a longer or compressed answer, too many redirects, or a
/// failed exchange.
pub async fn typed(url: &str, options: Typed) -> Result<Fetched, Refused> {
    let started = std::time::Instant::now();
    let answer = guarded(url, options).await?;
    let media_type = answer.media_type();
    Ok(Fetched {
        status: answer.status,
        body: answer.body,
        media_type,
        seconds: started.elapsed().as_secs_f64(),
    })
}

/// `GET` an address somebody other than the node chose, from a public host alone at every hop,
/// as `netguard.fetch(..., public_only=True)`.
///
/// # Errors
///
/// An address that may not be fetched, a longer answer, too many redirects, or a failed exchange.
pub async fn public(url: &str, most: usize, timeout: Duration) -> Result<Answer, Refused> {
    guarded(url, Typed::get(true, most, timeout)).await
}

/// A host's addresses, as the system resolves it.
async fn lookup(host: &str, port: u16) -> std::io::Result<Vec<IpAddr>> {
    #[cfg(test)]
    if let Some(addresses) = tests::named(host) {
        return Ok(addresses);
    }
    Ok(tokio::net::lookup_host((host, port))
        .await?
        .map(|address| address.ip())
        .collect())
}

/// The address a connection to a checked `address` is made at.
fn dialed(address: IpAddr) -> IpAddr {
    #[cfg(test)]
    if let Some(routed) = tests::routed(address) {
        return routed;
    }
    address
}

/// The one guard of [`typed`] and [`public`].
async fn guarded(url: &str, options: Typed) -> Result<Answer, Refused> {
    let defaults = || {
        let mut headers = HeaderMap::new();
        headers.insert(
            hyper::header::USER_AGENT,
            HeaderValue::from_static(USER_AGENT),
        );
        headers.insert(hyper::header::ACCEPT, HeaderValue::from_static("*/*"));
        headers.insert(
            hyper::header::ACCEPT_ENCODING,
            HeaderValue::from_static("identity"),
        );
        headers
    };
    let mut headers = defaults();
    for (name, value) in &options.headers {
        if let (Ok(name), Ok(value)) = (
            HeaderName::from_bytes(name.as_bytes()),
            HeaderValue::from_str(value),
        ) {
            headers.insert(name, value);
        }
    }
    let first_host = typed_split(url)?.1;
    let mut url = url.to_owned();
    let mut method = options.method.clone();
    let mut body = options.body.clone();
    let exchange = async {
        for _ in 0..=PUBLIC_REDIRECTS {
            let (parsed, host, port) = typed_split(&url)?;
            let response = if options.public_only {
                let refused = || {
                    Refused(format!(
                        "{host} does not resolve to an address of the public internet."
                    ))
                };
                let addresses: Vec<IpAddr> = match host.parse::<IpAddr>() {
                    Ok(address) => vec![address],
                    Err(_) => lookup(&host, port).await.map_err(|_| refused())?,
                };
                if addresses.is_empty() || !addresses.iter().all(|address| is_public(*address)) {
                    return Err(refused());
                }
                let pinned = Pinned(
                    addresses
                        .iter()
                        .map(|address| SocketAddr::new(dialed(*address), 0))
                        .collect(),
                );
                send_typed(
                    connector(pinned),
                    &method,
                    &parsed,
                    &headers,
                    body.as_deref(),
                )
                .await?
            } else {
                let resolver = hyper_util::client::legacy::connect::dns::GaiResolver::new();
                send_typed(
                    connector(resolver),
                    &method,
                    &parsed,
                    &headers,
                    body.as_deref(),
                )
                .await?
            };
            if let Some(next) = redirect(response.status().as_u16(), response.headers(), &parsed) {
                if response.status().as_u16() == 303 {
                    method = "GET".into();
                    body = None;
                }
                url = next.to_string();
                if typed_split(&url)?.1 != first_host {
                    // What the caller sent, a secret among it, was for the first host alone.
                    headers = defaults();
                    method = "GET".into();
                    body = None;
                }
                continue;
            }
            let encoding = response
                .headers()
                .get("content-encoding")
                .and_then(|value| value.to_str().ok())
                .unwrap_or("identity")
                .trim()
                .to_lowercase();
            if !encoding.is_empty() && encoding != "identity" {
                return Err(Refused(
                    "The answer is compressed, which was not asked for.".into(),
                ));
            }
            return read(response, &parsed, Some(options.most))
                .await
                .map_err(|why| {
                    if why.starts_with("The answer is longer") {
                        Refused(why)
                    } else {
                        Refused("The address could not be fetched: ReadError.".into())
                    }
                });
        }
        Err(Refused("The address redirects too many times.".into()))
    };
    tokio::time::timeout(options.timeout, exchange)
        .await
        .map_err(|_| {
            Refused(format!(
                "No answer within {} seconds.",
                crate::yaml::python_repr(options.timeout.as_secs_f64()).trim_end_matches(".0")
            ))
        })?
}

#[cfg(test)]
pub(crate) mod tests;
