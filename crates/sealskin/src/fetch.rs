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
//!
//! Every fetch goes through the proxy the environment names for its address, as httpx's clients
//! take `HTTP_PROXY`, `HTTPS_PROXY`, `ALL_PROXY`, and `NO_PROXY` ([`route`]); `SSL_CERT_FILE`, else
//! `SSL_CERT_DIR`, replaces the system's roots.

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
    let named = |name: &str| {
        std::env::var_os(name)
            .filter(|value| !value.is_empty())
            .map(std::path::PathBuf::from)
    };
    // httpx's order: the file alone, else the directory alone.
    let found = match (named("SSL_CERT_FILE"), named("SSL_CERT_DIR")) {
        (Some(file), _) => rustls_native_certs::load_certs_from_paths(Some(&file), None),
        (None, Some(folder)) => rustls_native_certs::load_certs_from_paths(None, Some(&folder)),
        (None, None) => rustls_native_certs::load_native_certs(),
    };
    for certificate in found.certs {
        let _ = roots.add(certificate);
    }
    rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .unwrap_or_else(|error| unreachable!("aws-lc-rs speaks TLS 1.2 and 1.3: {error}"))
        .with_root_certificates(roots)
        .with_no_client_auth()
}

/// The connections that the fetches of one client share, as those of one httpx client do.
pub type Pool = Client<hyper_rustls::HttpsConnector<HttpConnector>, Empty<Bytes>>;

/// A client for several fetches from one host ([`get_with`]).
#[must_use]
pub fn pool() -> Pool {
    Client::builder(hyper_util::rt::TokioExecutor::new()).build(connector(
        hyper_util::client::legacy::connect::dns::GaiResolver::new(),
    ))
}

/// Send `request` straight with `direct`, or through the proxy `route` names; through a proxy,
/// to `pinned` where its host was resolved and checked here, as `netguard` sends the address it
/// checked with the name in `Host` and the TLS server name.
async fn send_routed<C, B>(
    direct: C,
    route: Route,
    request: hyper::Request<B>,
    pinned: Option<IpAddr>,
) -> Result<hyper::Response<hyper::body::Incoming>, hyper_util::client::legacy::Error>
where
    C: hyper_util::client::legacy::connect::Connect + Clone + Send + Sync + 'static,
    B: hyper::body::Body + Send + Unpin + 'static,
    B::Data: Send,
    B::Error: Into<Box<dyn std::error::Error + Send + Sync>>,
{
    let asked = format!("{} {}", request.method(), request.uri());
    let answered = send_through(direct, route, request, pinned).await;
    if let Ok(response) = &answered {
        httpx_line(&asked, response);
    }
    answered
}

/// httpx's line of an exchange, which the Python server lets through at `DEBUG` alone.
fn httpx_line(asked: &str, response: &hyper::Response<hyper::body::Incoming>) {
    if log::max_level() >= log::LevelFilter::Debug {
        let status = response.status();
        crate::log_as!(
            "httpx",
            info,
            "HTTP Request: {asked} \"HTTP/1.1 {} {}\"",
            status.as_u16(),
            status.canonical_reason().unwrap_or_default()
        );
    }
}

async fn send_through<C, B>(
    direct: C,
    route: Route,
    mut request: hyper::Request<B>,
    pinned: Option<IpAddr>,
) -> Result<hyper::Response<hyper::body::Incoming>, hyper_util::client::legacy::Error>
where
    C: hyper_util::client::legacy::connect::Connect + Clone + Send + Sync + 'static,
    B: hyper::body::Body + Send + Unpin + 'static,
    B::Data: Send,
    B::Error: Into<Box<dyn std::error::Error + Send + Sync>>,
{
    fn client<C, B>(connector: C) -> Client<C, B>
    where
        C: hyper_util::client::legacy::connect::Connect + Clone,
        B: hyper::body::Body + Send,
        B::Data: Send,
    {
        Client::builder(hyper_util::rt::TokioExecutor::new()).build(connector)
    }
    let Route::Proxy(proxy, credential) = route else {
        return client(direct).request(request).await;
    };
    let to_proxy = connector(hyper_util::client::legacy::connect::dns::GaiResolver::new());
    if request.uri().scheme() == Some(&hyper::http::uri::Scheme::HTTPS) {
        let mut tunnel = hyper_util::client::legacy::connect::proxy::Tunnel::new(proxy, to_proxy);
        if let Some(credential) = credential {
            tunnel = tunnel.with_auth(credential);
        }
        let through = hyper_rustls::HttpsConnectorBuilder::new()
            .with_tls_config(tls())
            .https_or_http()
            .enable_http1()
            .wrap_connector(PinTo {
                inner: tunnel,
                pinned,
            });
        return client(through).request(request).await;
    }
    if let Some(credential) = credential {
        request
            .headers_mut()
            .insert(hyper::header::PROXY_AUTHORIZATION, credential);
    }
    if let (Some(address), Some(authority)) = (pinned, request.uri().authority().cloned()) {
        if !request.headers().contains_key(hyper::header::HOST)
            && let Ok(host) = HeaderValue::from_str(authority.as_str())
        {
            request.headers_mut().insert(hyper::header::HOST, host);
        }
        let mut parts = request.uri().clone().into_parts();
        parts.authority = pinned_authority(address, authority.port_u16()).parse().ok();
        if let Ok(uri) = hyper::Uri::from_parts(parts) {
            *request.uri_mut() = uri;
        }
    }
    client(ToProxy {
        inner: to_proxy,
        proxy,
    })
    .request(request)
    .await
}

/// Where a request goes: straight to its address, or through a proxy with its credential.
#[derive(Debug, PartialEq)]
enum Route {
    Direct,
    Proxy(hyper::Uri, Option<HeaderValue>),
}

/// A key of httpx's mounts (`URLPattern`): a scheme, empty for any; a host, empty for any, `*x`
/// for `x` and its subdomains, `*.x` for its subdomains alone; and a port.
#[derive(Debug)]
struct Pattern {
    scheme: String,
    host: String,
    port: Option<u16>,
}

impl Pattern {
    fn parse(key: &str) -> Self {
        let (scheme, rest) = key.split_once("://").unwrap_or((key, ""));
        let scheme = scheme.to_ascii_lowercase();
        let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
        let (host, port) = match authority.strip_prefix('[') {
            Some(bracketed) => match bracketed.split_once(']') {
                Some((host, after)) => (host, after.strip_prefix(':')),
                None => (bracketed, None),
            },
            None => match authority.rsplit_once(':') {
                Some((host, port)) if !host.contains(':') => (host, Some(port)),
                _ => (authority, None),
            },
        };
        let port = port
            .and_then(|port| port.parse().ok())
            .filter(|port| !matches!((scheme.as_str(), port), ("http", 80) | ("https", 443)));
        let host = host.to_ascii_lowercase();
        Self {
            scheme: if scheme == "all" {
                String::new()
            } else {
                scheme
            },
            host: if host == "*" { String::new() } else { host },
            port,
        }
    }

    fn matches(&self, url: &url::Url) -> bool {
        let host = url.host_str().unwrap_or_default();
        let host = host
            .strip_prefix('[')
            .and_then(|host| host.strip_suffix(']'))
            .unwrap_or(host);
        let below = |domain: &str| {
            host.len() > domain.len() + 1
                && host.ends_with(domain)
                && host[..host.len() - domain.len()].ends_with('.')
        };
        let host_matches = if self.host.is_empty() {
            true
        } else if let Some(domain) = self.host.strip_prefix("*.") {
            below(domain)
        } else if let Some(domain) = self.host.strip_prefix('*') {
            host == domain || below(domain)
        } else {
            host == self.host
        };
        (self.scheme.is_empty() || self.scheme == url.scheme())
            && host_matches
            && self.port.is_none_or(|port| Some(port) == url.port())
    }

    /// httpx's order: a port first, then the longer host, then the longer scheme.
    fn priority(&self) -> (bool, std::cmp::Reverse<usize>, std::cmp::Reverse<usize>) {
        (
            self.port.is_none(),
            std::cmp::Reverse(self.host.len()),
            std::cmp::Reverse(self.scheme.len()),
        )
    }
}

/// The proxies `environment` names, as `urllib.request.getproxies_environment` reads them: any
/// `<scheme>_proxy` in any case, the lower-case one winning (one set empty removes it), and
/// `http` dropped under CGI's `REQUEST_METHOD`.
fn environment_proxies(environment: &[(String, String)]) -> Vec<(String, String)> {
    let mut proxies: Vec<(String, String)> = Vec::new();
    let mut set = |scheme: &str, value: Option<&str>| {
        proxies.retain(|(held, _)| held != scheme);
        if let Some(value) = value {
            proxies.push((scheme.to_owned(), value.to_owned()));
        }
    };
    for (name, value) in environment {
        let lower = name.to_lowercase();
        if let Some(scheme) = lower.strip_suffix("_proxy")
            && !value.is_empty()
        {
            set(scheme, Some(value));
        }
    }
    if environment.iter().any(|(name, _)| name == "REQUEST_METHOD") {
        set("http", None);
    }
    for (name, value) in environment {
        if let Some(scheme) = name.strip_suffix("_proxy") {
            set(&scheme.to_lowercase(), (!value.is_empty()).then_some(value));
        }
    }
    proxies
}

/// httpx's mounts for `environment` (`get_environment_proxies`), most specific first: each
/// pattern with the proxy it goes through, none for one `NO_PROXY` sends straight.
///
/// # Errors
///
/// A proxy httpx cannot go through, which fails every request of its client.
fn mounts(environment: &[(String, String)]) -> Result<Vec<(Pattern, Option<url::Url>)>, String> {
    let proxies = environment_proxies(environment);
    let named = |scheme: &str| {
        proxies
            .iter()
            .find(|(held, _)| held == scheme)
            .map(|(_, value)| value.as_str())
    };
    let mut keys: Vec<(String, Option<String>)> = Vec::new();
    let mut mount =
        |key: String, proxy: Option<String>| match keys.iter_mut().find(|(held, _)| *held == key) {
            Some(held) => held.1 = proxy,
            None => keys.push((key, proxy)),
        };
    for scheme in ["http", "https", "all"] {
        if let Some(proxy) = named(scheme).filter(|proxy| !proxy.is_empty()) {
            let proxy = if proxy.contains("://") {
                proxy.to_owned()
            } else {
                format!("http://{proxy}")
            };
            mount(format!("{scheme}://"), Some(proxy));
        }
    }
    for host in named("no").unwrap_or_default().split(',').map(str::trim) {
        let address = host.split('/').next().unwrap_or_default();
        if host == "*" {
            return Ok(Vec::new());
        } else if host.is_empty() {
            continue;
        } else if host.contains("://") {
            mount(host.to_owned(), None);
        } else if address.parse::<Ipv4Addr>().is_ok() {
            mount(format!("all://{host}"), None);
        } else if address.parse::<Ipv6Addr>().is_ok() {
            mount(format!("all://[{host}]"), None);
        } else if host.eq_ignore_ascii_case("localhost") {
            mount(format!("all://{host}"), None);
        } else {
            mount(format!("all://*{host}"), None);
        }
    }
    let mut mounts = Vec::new();
    for (key, proxy) in keys {
        let proxy = match proxy {
            None => None,
            Some(proxy) => {
                let parsed =
                    url::Url::parse(&proxy).map_err(|error| format!("Invalid URL: {error}"))?;
                match parsed.scheme() {
                    "http" | "https" => Some(parsed),
                    "socks5" | "socks5h" => {
                        return Err("Using SOCKS proxy, but the 'socksio' package is not installed. Make sure to install httpx using `pip install httpx[socks]`.".into());
                    }
                    _ => {
                        return Err(format!(
                            "Unknown scheme for proxy URL URL({})",
                            crate::users::python_repr(parsed.as_str().trim_end_matches('/'))
                        ));
                    }
                }
            }
        };
        mounts.push((Pattern::parse(&key), proxy));
    }
    mounts.sort_by_key(|(pattern, _)| pattern.priority());
    Ok(mounts)
}

/// The proxy and its credential the environment gives `url` as requests gives them, which the
/// Docker engine's client (docker-py) sends through: none where `NO_PROXY` bypasses the host
/// (`should_bypass_proxies`: an IPv4 address by address or network, a name by itself or as a
/// domain, `*` for all), else the scheme's proxy, else `ALL_PROXY`'s.
#[must_use]
pub fn requests_proxy(url: &url::Url) -> Option<(String, Option<String>)> {
    let environment: Vec<(String, String)> = std::env::vars_os()
        .filter_map(|(name, value)| {
            Some((
                name.into_string().ok()?,
                value.to_string_lossy().into_owned(),
            ))
        })
        .collect();
    requests_proxy_in(&environment, url)
}

fn requests_proxy_in(
    environment: &[(String, String)],
    url: &url::Url,
) -> Option<(String, Option<String>)> {
    let named = |name: &str| {
        environment
            .iter()
            .rfind(|(held, value)| held == name && !value.is_empty())
            .map(|(_, value)| value.as_str())
    };
    let host = url.host_str()?.to_lowercase();
    let host = host
        .strip_prefix('[')
        .and_then(|host| host.strip_suffix(']'))
        .map_or_else(|| host.clone(), str::to_owned);
    let below = |host: &str, name: &str| {
        let name = name.trim_start_matches('.');
        host == name || host.ends_with(&format!(".{name}"))
    };
    if let Some(no_proxy) = named("no_proxy").or_else(|| named("NO_PROXY")) {
        let listed = no_proxy.replace(' ', "");
        let listed: Vec<&str> = listed
            .split(',')
            .filter(|entry| !entry.is_empty())
            .collect();
        if let Ok(address) = host.parse::<Ipv4Addr>() {
            for entry in &listed {
                let bypassed = match entry.split_once('/') {
                    Some((network, bits)) => {
                        match (network.parse::<Ipv4Addr>(), bits.parse::<u32>()) {
                            (Ok(network), Ok(bits)) if (1..=32).contains(&bits) => {
                                let mask = u32::MAX << (32 - bits);
                                u32::from(address) & mask == u32::from(network) & mask
                            }
                            _ => host == *entry,
                        }
                    }
                    None => host == *entry,
                };
                if bypassed {
                    return None;
                }
            }
        } else {
            let with_port = url
                .port()
                .map_or_else(|| host.clone(), |port| format!("{host}:{port}"));
            if listed
                .iter()
                .any(|entry| below(&host, entry) || below(&with_port, entry))
            {
                return None;
            }
        }
    }
    let proxies = environment_proxies(environment);
    let proxied = |scheme: &str| {
        proxies
            .iter()
            .find(|(held, _)| held == scheme)
            .map(|(_, value)| value.clone())
    };
    // urllib's `proxy_bypass_environment`, which requests asks next.
    if let Some(no) = proxied("no")
        && (no == "*"
            || no
                .split(',')
                .map(|name| name.trim().to_lowercase())
                .any(|name| !name.is_empty() && below(&host, &name)))
    {
        return None;
    }
    let proxy = proxied(url.scheme()).or_else(|| proxied("all"))?;
    let proxy = if proxy.contains("://") {
        proxy
    } else {
        format!("http://{proxy}")
    };
    let credential = url::Url::parse(&proxy).ok().and_then(|parsed| {
        let decode = |text: &str| {
            percent_encoding::percent_decode_str(text)
                .decode_utf8_lossy()
                .into_owned()
        };
        (!parsed.username().is_empty() || parsed.password().is_some()).then(|| {
            format!(
                "Basic {}",
                base64::engine::general_purpose::STANDARD.encode(format!(
                    "{}:{}",
                    decode(parsed.username()),
                    decode(parsed.password().unwrap_or_default())
                ))
            )
        })
    });
    Some((proxy, credential))
}

/// How a request to `url` goes, as an httpx client made now sends it.
///
/// # Errors
///
/// A proxy of the environment httpx cannot go through.
fn route(url: &url::Url) -> Result<Route, String> {
    let environment: Vec<(String, String)> = std::env::vars_os()
        .filter_map(|(name, value)| {
            Some((
                name.into_string().ok()?,
                value.to_string_lossy().into_owned(),
            ))
        })
        .collect();
    route_in(&environment, url)
}

fn route_in(environment: &[(String, String)], url: &url::Url) -> Result<Route, String> {
    let mounts = mounts(environment)?;
    let Some((_, Some(proxy))) = mounts.into_iter().find(|(pattern, _)| pattern.matches(url))
    else {
        return Ok(Route::Direct);
    };
    let decode = |text: &str| {
        percent_encoding::percent_decode_str(text)
            .decode_utf8_lossy()
            .into_owned()
    };
    let credential = (!proxy.username().is_empty() || proxy.password().is_some()).then(|| {
        let pair = format!(
            "{}:{}",
            decode(proxy.username()),
            decode(proxy.password().unwrap_or_default())
        );
        HeaderValue::from_str(&format!(
            "Basic {}",
            base64::engine::general_purpose::STANDARD.encode(pair)
        ))
    });
    let host = proxy.host_str().unwrap_or_default();
    let port = proxy.port_or_known_default().unwrap_or(80);
    let address: hyper::Uri = format!("{}://{host}:{port}", proxy.scheme())
        .parse()
        .map_err(|error: hyper::http::uri::InvalidUri| error.to_string())?;
    Ok(Route::Proxy(
        address,
        credential.transpose().map_err(|error| error.to_string())?,
    ))
}

/// `address` with `port`, bracketed where it is IPv6.
fn pinned_authority(address: IpAddr, port: Option<u16>) -> String {
    let literal = match address {
        IpAddr::V4(v4) => v4.to_string(),
        IpAddr::V6(v6) => format!("[{v6}]"),
    };
    port.map_or_else(|| literal.clone(), |port| format!("{literal}:{port}"))
}

/// A connector asked for an address and given it with its host replaced by `pinned`, so that a
/// tunnel is opened to the address checked while TLS still names the host.
#[derive(Clone)]
struct PinTo<C> {
    inner: C,
    pinned: Option<IpAddr>,
}

impl<C: tower_service::Service<hyper::Uri>> tower_service::Service<hyper::Uri> for PinTo<C> {
    type Response = C::Response;
    type Error = C::Error;
    type Future = C::Future;

    fn poll_ready(
        &mut self,
        context: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Result<(), Self::Error>> {
        self.inner.poll_ready(context)
    }

    fn call(&mut self, address: hyper::Uri) -> Self::Future {
        let address = match (self.pinned, address.authority()) {
            (Some(pinned), Some(authority)) => {
                let mut parts = address.clone().into_parts();
                parts.authority = pinned_authority(pinned, authority.port_u16()).parse().ok();
                hyper::Uri::from_parts(parts).unwrap_or(address)
            }
            _ => address,
        };
        self.inner.call(address)
    }
}

/// Send `request` with `pooled`, or where the environment names a proxy for its address,
/// through that proxy.
///
/// # Errors
///
/// What the exchange fails with, a proxy of the environment httpx cannot go through among it.
pub(crate) async fn send_pooled<B>(
    pooled: &Client<hyper_rustls::HttpsConnector<HttpConnector>, B>,
    request: hyper::Request<B>,
) -> Result<hyper::Response<hyper::body::Incoming>, String>
where
    B: hyper::body::Body + Send + Unpin + 'static,
    B::Data: Send,
    B::Error: Into<Box<dyn std::error::Error + Send + Sync>>,
{
    let address = url::Url::parse(&request.uri().to_string()).map_err(|error| error.to_string())?;
    let answered = match route(&address)? {
        Route::Direct => {
            let asked = format!("{} {}", request.method(), request.uri());
            let answered = pooled.request(request).await;
            if let Ok(response) = &answered {
                httpx_line(&asked, response);
            }
            answered
        }
        route => {
            let direct = connector(hyper_util::client::legacy::connect::dns::GaiResolver::new());
            send_routed(direct, route, request, None).await
        }
    };
    answered.map_err(|error| describe(&error))
}

/// Send `request` as an httpx client made now sends it: straight, or through the environment's
/// proxy for its address.
///
/// # Errors
///
/// What the exchange fails with, a proxy of the environment httpx cannot go through among it.
pub(crate) async fn send_env<B>(
    request: hyper::Request<B>,
) -> Result<hyper::Response<hyper::body::Incoming>, String>
where
    B: hyper::body::Body + Send + Unpin + 'static,
    B::Data: Send,
    B::Error: Into<Box<dyn std::error::Error + Send + Sync>>,
{
    let address = url::Url::parse(&request.uri().to_string()).map_err(|error| error.to_string())?;
    let direct = connector(hyper_util::client::legacy::connect::dns::GaiResolver::new());
    send_routed(direct, route(&address)?, request, None)
        .await
        .map_err(|error| describe(&error))
}

/// A connector that reaches the proxy whatever address it is asked for, the connection marked
/// as a proxy's so that requests name their whole address.
#[derive(Clone)]
struct ToProxy {
    inner: hyper_rustls::HttpsConnector<HttpConnector>,
    proxy: hyper::Uri,
}

impl tower_service::Service<hyper::Uri> for ToProxy {
    type Response = Forwarded;
    type Error = Box<dyn std::error::Error + Send + Sync>;
    type Future =
        std::pin::Pin<Box<dyn std::future::Future<Output = Result<Forwarded, Self::Error>> + Send>>;

    fn poll_ready(
        &mut self,
        context: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Result<(), Self::Error>> {
        self.inner.poll_ready(context)
    }

    fn call(&mut self, _address: hyper::Uri) -> Self::Future {
        let connecting = self.inner.call(self.proxy.clone());
        Box::pin(async move {
            connecting
                .await
                .map(|stream| Forwarded(Box::new(stream), true))
        })
    }
}

/// A connection of any kind.
pub(crate) trait Io:
    hyper::rt::Read + hyper::rt::Write + hyper_util::client::legacy::connect::Connection + Send + Unpin
{
}

impl<T> Io for T where
    T: hyper::rt::Read
        + hyper::rt::Write
        + hyper_util::client::legacy::connect::Connection
        + Send
        + Unpin
{
}

/// A connection, marked as a proxy's where requests are forwarded through it.
pub(crate) struct Forwarded(Box<dyn Io>, bool);

impl hyper_util::client::legacy::connect::Connection for Forwarded {
    fn connected(&self) -> hyper_util::client::legacy::connect::Connected {
        self.0.connected().proxy(self.1)
    }
}

/// The connector under a client's own TLS that reaches each address as an httpx client of the
/// environment does: straight with the client's connector, or through the proxy [`route`] picks
/// for it, tunnelled for `https` and forwarded to for `http`.
#[derive(Clone)]
pub(crate) struct EnvConnector {
    direct: HttpConnector,
    environment: Option<std::sync::Arc<[(String, String)]>>,
}

impl EnvConnector {
    /// The connector of the process's environment as each connection finds it.
    pub(crate) fn new(direct: HttpConnector) -> Self {
        Self {
            direct,
            environment: None,
        }
    }
}

impl tower_service::Service<hyper::Uri> for EnvConnector {
    type Response = Forwarded;
    type Error = Box<dyn std::error::Error + Send + Sync>;
    type Future =
        std::pin::Pin<Box<dyn std::future::Future<Output = Result<Forwarded, Self::Error>> + Send>>;

    fn poll_ready(
        &mut self,
        context: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Result<(), Self::Error>> {
        self.direct.poll_ready(context).map_err(Into::into)
    }

    fn call(&mut self, address: hyper::Uri) -> Self::Future {
        let mut direct = self.direct.clone();
        let environment = self.environment.clone();
        Box::pin(async move {
            let parsed = url::Url::parse(&address.to_string())?;
            let to_proxy = connector(hyper_util::client::legacy::connect::dns::GaiResolver::new());
            let route = match environment {
                Some(environment) => route_in(&environment, &parsed)?,
                None => route(&parsed)?,
            };
            match route {
                Route::Direct => Ok(Forwarded(Box::new(direct.call(address).await?), false)),
                Route::Proxy(proxy, credential) if parsed.scheme() == "https" => {
                    let mut tunnel =
                        hyper_util::client::legacy::connect::proxy::Tunnel::new(proxy, to_proxy);
                    if let Some(credential) = credential {
                        tunnel = tunnel.with_auth(credential);
                    }
                    Ok(Forwarded(Box::new(tunnel.call(address).await?), false))
                }
                Route::Proxy(proxy, _) => {
                    let mut to_proxy = to_proxy;
                    Ok(Forwarded(Box::new(to_proxy.call(proxy).await?), true))
                }
            }
        })
    }
}

impl hyper::rt::Read for Forwarded {
    fn poll_read(
        self: std::pin::Pin<&mut Self>,
        context: &mut std::task::Context<'_>,
        buffer: hyper::rt::ReadBufCursor<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::pin::Pin::new(&mut self.get_mut().0).poll_read(context, buffer)
    }
}

impl hyper::rt::Write for Forwarded {
    fn poll_write(
        self: std::pin::Pin<&mut Self>,
        context: &mut std::task::Context<'_>,
        data: &[u8],
    ) -> std::task::Poll<std::io::Result<usize>> {
        std::pin::Pin::new(&mut self.get_mut().0).poll_write(context, data)
    }

    fn poll_flush(
        self: std::pin::Pin<&mut Self>,
        context: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::pin::Pin::new(&mut self.get_mut().0).poll_flush(context)
    }

    fn poll_shutdown(
        self: std::pin::Pin<&mut Self>,
        context: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::pin::Pin::new(&mut self.get_mut().0).poll_shutdown(context)
    }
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
    // As asyncio's transports under httpx: a write is not held back for the last one's ACK.
    http.set_nodelay(true);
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

/// The most read of an answer no caller holds to less, such as what a place an administrator named
/// publishes: above the longest there is, a federation's SAML metadata.
const MOST: usize = 128 * 1024 * 1024;

/// An answer's body, read as far as `most`, or [`MOST`].
///
/// # Errors
///
/// One cut short, or longer.
pub(crate) async fn body(
    mut body: hyper::body::Incoming,
    most: Option<usize>,
) -> Result<Vec<u8>, String> {
    let most = most.unwrap_or(MOST);
    let mut data = Vec::new();
    while let Some(frame) = body.frame().await {
        let frame = frame.map_err(|error| describe(&error))?;
        if let Some(chunk) = frame.data_ref() {
            data.extend_from_slice(chunk);
            if data.len() > most {
                return Err(format!("{TOO_LONG} {most} bytes."));
            }
        }
    }
    Ok(data)
}

async fn read(
    response: hyper::Response<hyper::body::Incoming>,
    url: &url::Url,
    most: Option<usize>,
) -> Result<Answer, String> {
    let status = response.status().as_u16();
    let headers = response.headers().clone();
    Ok(Answer {
        status,
        headers,
        body: body(response.into_body(), most).await?,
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
    let entries = match netrc_entries(&text) {
        Ok(entries) => entries,
        Err(_) => {
            crate::log_as!(
                "app.registries",
                warn,
                "HTTP credentials not read from {path}: NetrcParseError"
            );
            return None;
        }
    };
    let host = host
        .strip_prefix('[')
        .and_then(|host| host.strip_suffix(']'))
        .unwrap_or(host);
    let found = entries
        .iter()
        .rfind(|(machine, _)| machine == host)
        .or_else(|| entries.iter().rfind(|(machine, _)| machine == "default"))
        .map(|(_, found)| found)?;
    if found.1.is_empty() {
        return None;
    }
    let pair = format!("{}:{}", found.0, found.1);
    Some(format!(
        "Basic {}",
        base64::engine::general_purpose::STANDARD.encode(pair)
    ))
}

/// The tokens of a netrc file, as Python's `netrc._netrclex` reads them: whitespace apart, `"`
/// quoting, `\\` escaping the next character; the line count rises with each newline the lexer
/// reads, and not with those `readline` skips.
struct NetrcLexer<'a> {
    chars: std::str::Chars<'a>,
    line: usize,
    pushed: Vec<String>,
}

impl NetrcLexer<'_> {
    fn next_char(&mut self) -> Option<char> {
        let ch = self.chars.next()?;
        if ch == '\n' {
            self.line += 1;
        }
        Some(ch)
    }

    fn token(&mut self) -> String {
        if !self.pushed.is_empty() {
            return self.pushed.remove(0);
        }
        let mut token = String::new();
        while let Some(ch) = self.next_char() {
            if matches!(ch, '\n' | '\t' | '\r' | ' ') {
                continue;
            }
            if ch == '"' {
                while let Some(ch) = self.next_char() {
                    match ch {
                        '"' => return token,
                        '\\' => token.extend(self.next_char()),
                        ch => token.push(ch),
                    }
                }
                return token;
            }
            let mut ch = Some(ch);
            loop {
                match ch {
                    None => return token,
                    Some('\n' | '\t' | '\r' | ' ') => return token,
                    Some('\\') => token.extend(self.next_char()),
                    Some(other) => token.push(other),
                }
                ch = self.next_char();
            }
        }
        token
    }

    /// The rest of the line, its newline included, as `readline` gives it.
    fn rest_of_line(&mut self) -> String {
        let mut line = String::new();
        for ch in self.chars.by_ref() {
            line.push(ch);
            if ch == '\n' {
                break;
            }
        }
        line
    }
}

/// A netrc entry's name with its login and password.
type NetrcEntry = (String, (String, String));

/// The entries of a netrc file, as Python's `netrc.netrc` parses one it is given: each `machine`
/// (or `default`) with its login and password, a later entry of a name over an earlier.
///
/// # Errors
///
/// What makes Python raise `NetrcParseError`: a top-level token that is no keyword, a `machine`
/// or `macdef` without its name, a token of an entry that is no keyword, a macro not ended by an
/// empty line.
fn netrc_entries(text: &str) -> Result<Vec<NetrcEntry>, String> {
    let mut lexer = NetrcLexer {
        chars: text.chars(),
        line: 1,
        pushed: Vec::new(),
    };
    let mut entries: Vec<NetrcEntry> = Vec::new();
    loop {
        let line = lexer.line;
        let top = lexer.token();
        let name = match top.as_str() {
            "" => return Ok(entries),
            comment if comment.starts_with('#') => {
                if lexer.line == line && comment.len() == 1 {
                    lexer.rest_of_line();
                }
                continue;
            }
            "machine" => lexer.token(),
            "default" => "default".to_owned(),
            "macdef" => {
                lexer.token();
                loop {
                    match lexer.rest_of_line().as_str() {
                        "" => return Err("Macro definition missing null line terminator.".into()),
                        "\n" => break,
                        _ => {}
                    }
                }
                continue;
            }
            other => {
                return Err(format!(
                    "bad toplevel token {}",
                    crate::users::python_repr(other)
                ));
            }
        };
        if name.is_empty() {
            return Err(format!("missing {} name", crate::users::python_repr(&top)));
        }
        let (mut login, mut password) = (String::new(), String::new());
        loop {
            let line = lexer.line;
            let token = lexer.token();
            if token.starts_with('#') {
                if lexer.line == line {
                    lexer.rest_of_line();
                }
                continue;
            }
            match token.as_str() {
                "" | "machine" | "default" | "macdef" => {
                    lexer.pushed.push(token);
                    break;
                }
                "login" | "user" => login = lexer.token(),
                "account" => {
                    lexer.token();
                }
                "password" => password = lexer.token(),
                other => {
                    return Err(format!(
                        "bad follower token {}",
                        crate::users::python_repr(other)
                    ));
                }
            }
        }
        entries.push((name, (login, password)));
    }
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
/// too many redirects, or a body cut short or longer than `most` (128 MiB for none).
pub async fn get(
    url: &str,
    follow: bool,
    timeout: Duration,
    netrc: &str,
    extra: &[(&str, String)],
    most: Option<usize>,
) -> Result<Answer, String> {
    get_with(&pool(), url, follow, timeout, netrc, extra, most).await
}

/// [`get`] over the connections of `client`; one through a proxy opens its own.
///
/// # Errors
///
/// As [`get`].
pub async fn get_with(
    client: &Pool,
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
            let mut request = hyper::Request::get(url.as_str())
                .body(Empty::new())
                .map_err(|error| error.to_string())?;
            *request.headers_mut() = headers.clone();
            let response = send_pooled(client, request).await?;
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
        let direct = connector(hyper_util::client::legacy::connect::dns::GaiResolver::new());
        let response = send_routed(direct, route(&url)?, request, None)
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
    pinned: Option<IpAddr>,
) -> Result<hyper::Response<hyper::body::Incoming>, Refused>
where
    R: tower_service::Service<Name> + Clone + Send + Sync + 'static,
    R::Response: Iterator<Item = SocketAddr>,
    R::Future: Send,
    R::Error: Into<Box<dyn std::error::Error + Send + Sync>>,
{
    // The proxy is picked for the address checked, as httpx picks it for netguard's pinned URL.
    let mut routed = url.clone();
    if let Some(address) = pinned {
        let _ = routed.set_ip_host(address);
    }
    let route = route(&routed)
        .map_err(|error| Refused(format!("The address could not be fetched: {error}.")))?;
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
    send_routed(connector, route, request, pinned)
        .await
        .map_err(|error| {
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
                    addresses.first().copied(),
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
                    None,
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
