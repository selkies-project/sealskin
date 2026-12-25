// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The container engine where the Python server's `docker.from_env()` looks for one: whether it
//! answers, as its `ping` finds it, and a [`Client`] of its Engine API, as docker-py's client asks
//! it: the API version the engine names first, then every call under `/v<version>/`. Where nothing
//! answers, every operation fails with [`UNREACHABLE`], as docker-py's client does.
//!
//! The engine is where docker-py's `kwargs_from_env` and `parse_host` find it ([`Place::from_env`]):
//! `DOCKER_HOST` a unix socket (the system's by default) or a TCP address, over TLS where it is
//! `https://` or `DOCKER_TLS_VERIFY` or `DOCKER_CERT_PATH` asks for it, with the client
//! certificate of `DOCKER_CERT_PATH` (`~/.docker` by default) and, under `DOCKER_TLS_VERIFY`, the
//! engine's certificate checked against its `ca.pem` alone. `ssh://` fails as it does for the
//! Python server, whose image has no paramiko.

use std::time::Duration;

use axum::body::Bytes;
use http_body_util::{BodyExt as _, Full};
use hyper::{Method, Request, StatusCode};
use hyper_util::rt::TokioIo;
use serde_json::Value;

/// What the Python server's Docker client raises where no engine answers.
pub const UNREACHABLE: &str = "Failed to connect to Docker daemon.";

/// Whether the Docker provider is the one the server runs sessions with: any backend but
/// Kubernetes ([`crate::kubernetes::selected`]).
#[must_use]
pub fn is_docker_provider(default_provider: &str) -> bool {
    !crate::kubernetes::selected(default_provider)
}

/// Where the engine listens.
#[derive(Clone, Debug)]
pub enum Place {
    /// A unix socket's path.
    Unix(String),
    /// A TCP address, `host:port`, and the TLS spoken over it where it is.
    Tcp(String, Option<Tls>),
}

/// A connection to the proxy at `proxy`, as urllib3 opens one: TLS spoken to an `https` proxy;
/// a SOCKS proxy refused as requests refuses one without PySocks, which the server's image does
/// not install.
async fn to_proxy(proxy: &str) -> Result<Box<dyn Stream>, Failure> {
    let scheme = proxy.split_once("://").map_or("", |(scheme, _)| scheme);
    match scheme.to_ascii_lowercase().as_str() {
        "http" | "https" => {}
        socks if socks.starts_with("socks") => {
            return Err(Failure::unreachable(
                "Missing dependencies for SOCKS support.",
            ));
        }
        other => {
            return Err(Failure::unreachable(format!(
                "Proxy URL had unsupported scheme {other}, should use http:// or https://"
            )));
        }
    }
    let address: hyper::Uri = proxy.parse().map_err(Failure::unreachable)?;
    let mut connector =
        crate::fetch::connector(hyper_util::client::legacy::connect::dns::GaiResolver::new());
    let stream = tower_service::Service::call(&mut connector, address)
        .await
        .map_err(Failure::unreachable)?;
    Ok(Box::new(TokioIo::new(stream)))
}

/// Ask a proxy on `stream` for a tunnel to `address`, as urllib3 asks one for requests.
async fn tunnel(
    stream: &mut Box<dyn Stream>,
    address: &str,
    credential: Option<&str>,
) -> Result<(), Failure> {
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    let mut head = format!("CONNECT {address} HTTP/1.1\r\nHost: {address}\r\n");
    if let Some(credential) = credential {
        head.push_str(&format!("Proxy-Authorization: {credential}\r\n"));
    }
    head.push_str("\r\n");
    stream
        .write_all(head.as_bytes())
        .await
        .map_err(Failure::unreachable)?;
    let mut answer = Vec::new();
    let mut byte = [0u8; 1];
    while !answer.ends_with(b"\r\n\r\n") {
        if stream.read(&mut byte).await.map_err(Failure::unreachable)? == 0 || answer.len() > 65536
        {
            return Err(Failure::unreachable("the proxy ended the tunnel"));
        }
        answer.push(byte[0]);
    }
    let status = String::from_utf8_lossy(&answer);
    match status.split_whitespace().nth(1) {
        Some("200") => Ok(()),
        _ => Err(Failure::unreachable(format!(
            "Tunnel connection failed: {}",
            status.lines().next().unwrap_or_default()
        ))),
    }
}

/// TLS to the engine: the client's configuration and the name the engine's certificate is
/// checked against.
#[derive(Clone, Debug)]
pub struct Tls {
    config: std::sync::Arc<rustls::ClientConfig>,
    name: rustls_pki_types::ServerName<'static>,
}

/// A stream to the engine, whichever way it is reached.
trait Stream: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send {}
impl<T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send> Stream for T {}

/// What `urlsplit` takes as a scheme: a letter, then letters, digits, `+`, `-` or `.` before a
/// colon.
fn scheme_of(address: &str) -> Option<(&str, &str)> {
    let (scheme, rest) = address.split_once(':')?;
    let mut chars = scheme.chars();
    let first = chars.next()?;
    (first.is_ascii_alphabetic()
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.')))
    .then_some((scheme, rest))
}

impl Place {
    /// Where docker-py's `from_env` connects: `DOCKER_HOST` as `parse_host` reads it, TLS as
    /// `kwargs_from_env` and `TLSConfig` set it up; `environment` names each variable's value.
    ///
    /// # Errors
    ///
    /// What docker-py raises for the address or the TLS files.
    pub fn from_env(environment: impl Fn(&str) -> Option<String>) -> Result<Self, String> {
        let cert_path = environment("DOCKER_CERT_PATH").filter(|path| !path.is_empty());
        let verify = environment("DOCKER_TLS_VERIFY").is_some_and(|verify| !verify.is_empty());
        let files = (cert_path.is_some() || verify).then(|| {
            let folder = cert_path.map_or_else(
                || std::path::Path::new(&environment("HOME").unwrap_or_default()).join(".docker"),
                std::path::PathBuf::from,
            );
            (folder, verify)
        });
        let address = environment("DOCKER_HOST").unwrap_or_default();
        if files.is_some() {
            Tls::new("localhost", files.clone())?;
            if address.is_empty() {
                return Err(tls_refusal(
                    "If using TLS, the base_url argument must be provided.",
                ));
            }
        }
        let address = address.trim();
        if address.is_empty() || address == "unix://" {
            return Ok(Self::Unix("/var/run/docker.sock".into()));
        }
        let invalid = || format!("Invalid bind address format: {address}");
        let (mut proto, rest) = match scheme_of(address) {
            Some((scheme, rest)) if scheme.chars().all(|c| c.is_ascii_alphabetic() || c == '+') => {
                (scheme.to_lowercase(), rest.to_owned())
            }
            _ => ("tcp".to_owned(), format!("//{address}")),
        };
        let (netloc, path) = match rest.strip_prefix("//") {
            Some(rest) => {
                let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
                (rest[..end].to_owned(), rest[end..].to_owned())
            }
            None => (String::new(), rest),
        };
        if proto == "fd" {
            return Err("fd protocol is not implemented".into());
        }
        // An `http://` or `https://` address says itself whether TLS is spoken.
        let mut tls = files.is_some();
        match proto.as_str() {
            "http" | "https" => {
                tls = proto == "https";
                proto = "tcp".into();
            }
            "http+unix" => proto = "unix".into(),
            _ => {}
        }
        if !["tcp", "unix", "npipe", "ssh"].contains(&proto.as_str()) {
            return Err(format!("Invalid bind address protocol: {address}"));
        }
        if proto == "tcp" && netloc.is_empty() {
            return Err(invalid());
        }
        let (userinfo, hostport) = netloc.rsplit_once('@').unwrap_or(("", &netloc));
        if path.contains(['?', '#', ';']) || userinfo.contains(':') {
            return Err(invalid());
        }
        let (host, port) = match hostport.rsplit_once(':') {
            Some((host, port)) if !port.contains(']') => (host, Some(port)),
            _ => (hostport, None),
        };
        let host = host.trim_start_matches('[').trim_end_matches(']');
        match proto.as_str() {
            "ssh" if !path.is_empty() => Err(format!(
                "Invalid bind address format: no path allowed for this protocol: {address}"
            )),
            "ssh" => Err("Install paramiko package to enable ssh:// support".into()),
            "npipe" => Err("The npipe:// protocol is only supported on Windows".into()),
            "unix" => {
                let path = if host.is_empty() && netloc.is_empty() {
                    path
                } else {
                    format!("{}/{path}", host.to_lowercase())
                };
                let path = path.trim_end_matches('/');
                Ok(Self::Unix(if path.starts_with('/') {
                    path.to_owned()
                } else {
                    format!("/{path}")
                }))
            }
            _ => {
                let port = port
                    .filter(|port| !port.is_empty())
                    .map(|port| {
                        port.parse::<u16>()
                            .map_err(|_| "Port could not be cast to integer value".to_owned())
                    })
                    .transpose()?
                    .filter(|port| *port > 0)
                    .ok_or_else(|| {
                        format!("Invalid bind address format: port is required: {address}")
                    })?;
                let host = if host.is_empty() { "127.0.0.1" } else { host };
                let place = if host.contains(':') {
                    format!("[{host}]:{port}")
                } else {
                    format!("{host}:{port}")
                };
                let tls = if tls {
                    Some(Tls::new(host, files)?)
                } else {
                    None
                };
                Ok(Self::Tcp(place, tls))
            }
        }
    }

    /// A stream to the engine, TLS spoken over it where it is.
    async fn open(&self) -> Result<TokioIo<Box<dyn Stream>>, Failure> {
        let stream: Box<dyn Stream> = match self {
            Self::Unix(path) => Box::new(
                tokio::net::UnixStream::connect(path)
                    .await
                    .map_err(Failure::unreachable)?,
            ),
            Self::Tcp(address, tls) => {
                let stream: Box<dyn Stream> = match self.proxy() {
                    None => Box::new(
                        tokio::net::TcpStream::connect(address)
                            .await
                            .map_err(Failure::unreachable)?,
                    ),
                    Some((proxy, credential)) => {
                        let mut stream = to_proxy(&proxy).await?;
                        if tls.is_some() {
                            tunnel(&mut stream, address, credential.as_deref()).await?;
                        }
                        stream
                    }
                };
                match tls {
                    None => stream,
                    Some(tls) => Box::new(
                        tokio_rustls::TlsConnector::from(tls.config.clone())
                            .connect(tls.name.clone(), stream)
                            .await
                            .map_err(Failure::unreachable)?,
                    ),
                }
            }
        };
        Ok(TokioIo::new(stream))
    }

    /// The proxy requests sends the engine's requests through, with its credential.
    fn proxy(&self) -> Option<(String, Option<String>)> {
        let Self::Tcp(address, tls) = self else {
            return None;
        };
        let scheme = if tls.is_some() { "https" } else { "http" };
        let url = url::Url::parse(&format!("{scheme}://{address}")).ok()?;
        crate::fetch::requests_proxy(&url)
    }

    /// A request's target and the headers it adds: the whole address with the proxy's
    /// credential where a plain engine is reached through a proxy, as requests forwards one.
    fn target(&self, path: &str) -> (String, Option<String>) {
        match (self, self.proxy()) {
            (Self::Tcp(address, None), Some((_, credential))) => {
                (format!("http://{address}{path}"), credential)
            }
            _ => (path.to_owned(), None),
        }
    }

    /// The `Host` a request names, as requests names it.
    fn host(&self) -> &str {
        match self {
            Self::Unix(_) => "localhost",
            Self::Tcp(address, _) => address,
        }
    }
}

/// The client certificate, presented whatever the engine asks: its chain and key as the files
/// hold them, a version 1 certificate as OpenSSL takes it (rustls' own check of the pair parses
/// version 3 alone).
#[derive(Debug)]
struct ClientCert(std::sync::Arc<rustls::sign::CertifiedKey>);

impl rustls::client::ResolvesClientCert for ClientCert {
    fn resolve(
        &self,
        _: &[&[u8]],
        _: &[rustls::SignatureScheme],
    ) -> Option<std::sync::Arc<rustls::sign::CertifiedKey>> {
        Some(self.0.clone())
    }

    fn has_certs(&self) -> bool {
        true
    }
}

/// docker-py's `TLSParameterError`.
fn tls_refusal(why: &str) -> String {
    format!(
        "{why}. TLS configurations should map the Docker CLI client configurations. See https://docs.docker.com/engine/articles/https/ for API details."
    )
}

impl Tls {
    /// TLS to `host`: with `files` (the certificates' folder and whether to check the engine
    /// against its `ca.pem`), as `TLSConfig` takes them; without, checked against the system's
    /// roots, as an `https://` address alone is.
    fn new(host: &str, files: Option<(std::path::PathBuf, bool)>) -> Result<Self, String> {
        use rustls_pki_types::pem::PemObject as _;
        let provider = std::sync::Arc::new(rustls::crypto::aws_lc_rs::default_provider());
        let algorithms = provider.signature_verification_algorithms;
        let keys = provider.key_provider;
        let builder = rustls::ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .map_err(|error| error.to_string())?;
        let config = match files {
            None => {
                let mut roots = rustls::RootCertStore::empty();
                for certificate in rustls_native_certs::load_native_certs().certs {
                    let _ = roots.add(certificate);
                }
                builder.with_root_certificates(roots).with_no_client_auth()
            }
            Some((folder, verify)) => {
                let (cert, key, ca) = (
                    folder.join("cert.pem"),
                    folder.join("key.pem"),
                    folder.join("ca.pem"),
                );
                if !cert.is_file() || !key.is_file() {
                    return Err(tls_refusal(
                        "Path to a certificate and key files must be provided through the client_cert param",
                    ));
                }
                if verify && !ca.is_file() {
                    return Err(tls_refusal(
                        "Invalid CA certificate provided for `ca_cert`.",
                    ));
                }
                let chain: Vec<_> = rustls_pki_types::CertificateDer::pem_file_iter(&cert)
                    .map_err(|error| error.to_string())?
                    .collect::<Result<_, _>>()
                    .map_err(|error| error.to_string())?;
                let private = rustls_pki_types::PrivateKeyDer::from_pem_file(&key)
                    .map_err(|error| error.to_string())?;
                let checked = if verify {
                    let mut roots = rustls::RootCertStore::empty();
                    for certificate in rustls_pki_types::CertificateDer::pem_file_iter(&ca)
                        .map_err(|error| error.to_string())?
                    {
                        roots
                            .add(certificate.map_err(|error| error.to_string())?)
                            .map_err(|error| error.to_string())?;
                    }
                    builder.with_root_certificates(roots)
                } else {
                    builder
                        .dangerous()
                        .with_custom_certificate_verifier(std::sync::Arc::new(
                            crate::fetch::Unchecked(algorithms),
                        ))
                };
                let signing = keys
                    .load_private_key(private)
                    .map_err(|error| error.to_string())?;
                checked.with_client_cert_resolver(std::sync::Arc::new(ClientCert(
                    std::sync::Arc::new(rustls::sign::CertifiedKey::new(chain, signing)),
                )))
            }
        };
        let name = rustls_pki_types::ServerName::try_from(host.to_owned())
            .map_err(|error| error.to_string())?;
        Ok(Self {
            config: std::sync::Arc::new(config),
            name,
        })
    }
}

/// A refusal or failure of the engine: its status and message, none for no answer at all.
#[derive(Debug)]
pub struct Failure {
    /// The status the engine answered, none where it could not be reached.
    pub status: Option<StatusCode>,
    /// What it said, or why it could not be reached.
    pub message: String,
}

impl std::fmt::Display for Failure {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.status {
            Some(status) => write!(formatter, "{} {}", status.as_u16(), self.message),
            None => formatter.write_str(&self.message),
        }
    }
}

impl Failure {
    fn unreachable(why: impl std::fmt::Display) -> Self {
        Self {
            status: None,
            message: why.to_string(),
        }
    }

    /// Whether the engine answered 404.
    #[must_use]
    pub fn not_found(&self) -> bool {
        self.status == Some(StatusCode::NOT_FOUND)
    }
}

/// A client of the engine's API, made once it answered.
#[derive(Clone, Debug)]
pub struct Client {
    place: Place,
    version: String,
    /// The engine's own version (`25.0.5`), empty where it names none.
    release: String,
    idle: std::sync::Arc<std::sync::Mutex<Vec<Sender>>>,
    /// Whether the engine is Podman, once its version answered.
    podman: std::sync::Arc<tokio::sync::OnceCell<bool>>,
}

/// A connection to the engine an answer left open.
type Sender = hyper::client::conn::http1::SendRequest<Full<Bytes>>;

/// Connections kept open between calls, as docker-py's session keeps them; past this many, one
/// that comes free is closed.
const IDLE: usize = 8;

static CLIENT: tokio::sync::OnceCell<Client> = tokio::sync::OnceCell::const_new();

#[cfg(test)]
thread_local! {
    /// The address of a [`stand_in`] running on this thread, reached in place of the node's
    /// engine by the case that started it and the tasks it spawns.
    static STAND_IN: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
}

/// The shared client, made on first use as `get_docker_client` makes it: the engine's API version
/// asked, then a ping.
///
/// # Errors
///
/// [`UNREACHABLE`] where the engine does not answer.
pub async fn client() -> Result<Client, String> {
    #[cfg(test)]
    if let Some(address) = STAND_IN.with_borrow(Clone::clone) {
        return Client::connect_to(Place::Tcp(address, None))
            .await
            .map_err(|error| error.to_string());
    }
    // A test reaches a stand-in, never the engine of the host it runs on.
    if cfg!(test) {
        return Err(UNREACHABLE.to_owned());
    }
    CLIENT
        .get_or_try_init(|| async {
            Client::connect().await.map_err(|error| {
                log::error!("Could not connect to Docker daemon: {error}");
                UNREACHABLE.to_owned()
            })
        })
        .await
        .cloned()
}

/// Whether an engine answers, for a node that may do without one: its absence is logged nowhere.
pub async fn answers() -> bool {
    if cfg!(test) {
        return client().await.is_ok();
    }
    CLIENT.initialized() || Client::connect().await.is_ok()
}

/// How an engine gives a container an NVIDIA GPU.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NvidiaBy {
    /// By the `nvidia` runtime and the GPU's index.
    Runtime,
    /// As a CDI device.
    Cdi,
}

/// Seconds a call may take, as docker-py's default timeout.
const TIMEOUT: Duration = Duration::from_secs(60);

impl Client {
    async fn connect() -> Result<Self, Failure> {
        let place =
            Place::from_env(|name| std::env::var(name).ok()).map_err(Failure::unreachable)?;
        Self::connect_to(place).await
    }

    async fn connect_to(place: Place) -> Result<Self, Failure> {
        let mut client = Self {
            place,
            version: String::new(),
            release: String::new(),
            idle: std::sync::Arc::default(),
            podman: std::sync::Arc::default(),
        };
        let version = client.call(Method::GET, "/version", None).await?;
        client.release = version["Version"].as_str().unwrap_or_default().to_owned();
        client.version = version
            .get("ApiVersion")
            .and_then(Value::as_str)
            .ok_or_else(|| Failure::unreachable("Error while fetching server API version"))?
            .to_owned();
        client.raw(Method::GET, "/_ping", None, TIMEOUT).await?;
        Ok(client)
    }

    /// The API version the engine named.
    #[must_use]
    pub fn version(&self) -> &str {
        &self.version
    }

    /// Whether the engine sets a container's sysctls on one network as it joins it, which Docker
    /// does from the API 1.46 (27.0) on; an earlier one ignores them without a word.
    #[must_use]
    pub fn sets_endpoint_sysctls(&self) -> bool {
        self.serves((1, 46))
    }

    /// Whether the engine checks a container that starts at the shorter interval its image names for
    /// that (`--start-interval`), which Docker does from the API 1.44 (25.0) on; an earlier one
    /// ignores it and looks for the first time after a whole interval.
    #[must_use]
    pub fn checks_starts(&self) -> bool {
        self.serves((1, 44))
    }

    /// Whether the engine's API is `api` or a later one.
    fn serves(&self, api: (u32, u32)) -> bool {
        let mut parts = self.version.split('.').map(str::parse::<u32>);
        match (parts.next(), parts.next()) {
            (Some(Ok(major)), Some(Ok(minor))) => (major, minor) >= api,
            _ => false,
        }
    }

    /// Whether the engine's resolver asks the servers a container names (`--dns`) for one that is
    /// on internal networks alone. Docker 26.0 stopped it from asking any server there, so that no
    /// name leaves such a network by the host, and 26.1.3 let the ones a container names through
    /// again; its branches 23.0, from 23.0.11, and 25.0, from 25.0.5, have the first change alone.
    #[must_use]
    pub fn asks_named_servers(&self) -> bool {
        let mut parts = self
            .release
            .split(|c: char| !c.is_ascii_digit())
            .map(str::parse::<u32>);
        match (parts.next(), parts.next(), parts.next()) {
            (Some(Ok(major)), Some(Ok(minor)), Some(Ok(patch))) => {
                let release = (major, minor, patch);
                !((23, 0, 11)..(24, 0, 0)).contains(&release)
                    && !((25, 0, 5)..(26, 1, 3)).contains(&release)
            }
            _ => true,
        }
    }

    /// Whether the engine is Podman, which serves Docker's API with GPUs of its own: a version
    /// that names a Podman component. An engine that does not answer is taken for Docker and
    /// asked again next time.
    pub async fn is_podman(&self) -> bool {
        if let Some(podman) = self.podman.get() {
            return *podman;
        }
        let Ok(version) = self.call(Method::GET, "/version", None).await else {
            return false;
        };
        let podman = version["Components"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|component| {
                component["Name"]
                    .as_str()
                    .is_some_and(|name| name.to_lowercase().contains("podman"))
            });
        *self.podman.get_or_init(|| async { podman }).await
    }

    /// How the engine gives a container an NVIDIA GPU; none where it cannot.
    ///
    /// # Errors
    ///
    /// The engine's refusals.
    pub async fn nvidia_by(&self) -> Result<Option<NvidiaBy>, Failure> {
        if self.is_podman().await {
            // Podman takes CDI devices alone, and lists none.
            return Ok(Some(NvidiaBy::Cdi));
        }
        let info = self.call(Method::GET, "/info", None).await?;
        let cdi = info["DiscoveredDevices"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|device| device["ID"].as_str())
            .any(|id| id.starts_with("nvidia.com/gpu="));
        Ok(if info["Runtimes"].get("nvidia").is_some() {
            Some(NvidiaBy::Runtime)
        } else {
            cdi.then_some(NvidiaBy::Cdi)
        })
    }

    /// A call under the API version; its answer's bytes.
    ///
    /// # Errors
    ///
    /// The engine's refusal, or no answer.
    pub async fn raw(
        &self,
        method: Method,
        path: &str,
        body: Option<&Value>,
        timeout: Duration,
    ) -> Result<Bytes, Failure> {
        self.raw_with(method, path, body, &[], timeout).await
    }

    /// A call under the API version with headers of the caller's; its answer's bytes.
    ///
    /// # Errors
    ///
    /// The engine's refusal, or no answer.
    pub async fn raw_with(
        &self,
        method: Method,
        path: &str,
        body: Option<&Value>,
        headers: &[(&str, String)],
        timeout: Duration,
    ) -> Result<Bytes, Failure> {
        let target = if self.version.is_empty() {
            path.to_owned()
        } else {
            format!("/v{}{path}", self.version)
        };
        tokio::time::timeout(timeout, self.send(method, &target, body, headers))
            .await
            .map_err(|_| Failure::unreachable("the engine took too long to answer"))?
    }

    /// A call under the API version; its answer as JSON, `null` for an empty one.
    ///
    /// # Errors
    ///
    /// The engine's refusal, or no answer.
    pub async fn call(
        &self,
        method: Method,
        path: &str,
        body: Option<&Value>,
    ) -> Result<Value, Failure> {
        let bytes = self.raw(method, path, body, TIMEOUT).await?;
        // Podman answers a network's connect and disconnect with a plain `OK`.
        if bytes.is_empty() || bytes.trim_ascii() == b"OK" {
            return Ok(Value::Null);
        }
        serde_json::from_slice(&bytes).map_err(Failure::unreachable)
    }

    /// A call under the API version with a body of the caller's kind, its answer's body read as
    /// it arrives: each piece within `idle` of the one before.
    ///
    /// # Errors
    ///
    /// The engine's refusal, or no answer.
    pub async fn stream(
        &self,
        method: Method,
        path: &str,
        body: Bytes,
        headers: &[(&str, String)],
        idle: Duration,
    ) -> Result<Streamed, Failure> {
        let (target, credential) = self.place.target(&format!("/v{}{path}", self.version));
        let mut request = Request::builder()
            .method(method)
            .uri(target)
            .header("host", self.place.host());
        if let Some(credential) = credential {
            request = request.header("proxy-authorization", credential);
        }
        for (name, value) in headers {
            request = request.header(*name, value);
        }
        let request = request
            .body(Full::new(body))
            .map_err(Failure::unreachable)?;
        let response = opened(self.place.open().await?, request).await?;
        let status = response.status();
        let mut body = response.into_body();
        if !status.is_success() {
            let bytes = body
                .collect()
                .await
                .map_err(Failure::unreachable)?
                .to_bytes();
            let message = serde_json::from_slice::<Value>(&bytes)
                .ok()
                .and_then(|document| document["message"].as_str().map(str::to_owned))
                .unwrap_or_else(|| String::from_utf8_lossy(&bytes).into_owned());
            return Err(Failure {
                status: Some(status),
                message,
            });
        }
        let (sender, receiver) = tokio::sync::mpsc::channel(16);
        tokio::spawn(async move {
            loop {
                let piece = match tokio::time::timeout(idle, body.frame()).await {
                    Err(_) => Err(Failure::unreachable("the engine went quiet")),
                    Ok(None) => break,
                    Ok(Some(Err(error))) => Err(Failure::unreachable(error)),
                    Ok(Some(Ok(frame))) => match frame.into_data() {
                        Ok(data) => Ok(data),
                        Err(_) => continue,
                    },
                };
                let failed = piece.is_err();
                if sender.send(piece).await.is_err() || failed {
                    break;
                }
            }
        });
        Ok(Streamed(receiver))
    }

    async fn send(
        &self,
        method: Method,
        target: &str,
        body: Option<&Value>,
        headers: &[(&str, String)],
    ) -> Result<Bytes, Failure> {
        let payload = body.map(|body| body.to_string()).unwrap_or_default();
        let (target, credential) = self.place.target(target);
        let mut request = Request::builder()
            .method(method)
            .uri(target)
            .header("host", self.place.host());
        if let Some(credential) = credential {
            request = request.header("proxy-authorization", credential);
        }
        if body.is_some() {
            request = request.header("content-type", "application/json");
        }
        for (name, value) in headers {
            request = request.header(*name, value);
        }
        let request = request
            .body(Full::new(Bytes::from(payload)))
            .map_err(Failure::unreachable)?;
        let (status, bytes) = self.exchange(request).await?;
        // A container started that runs already, or stopped that does not: as asked.
        if status.is_success() || status == StatusCode::NOT_MODIFIED {
            return Ok(bytes);
        }
        let message = serde_json::from_slice::<Value>(&bytes)
            .ok()
            .and_then(|document| {
                document
                    .get("message")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
            })
            .unwrap_or_else(|| String::from_utf8_lossy(&bytes).into_owned());
        Err(Failure {
            status: Some(status),
            message,
        })
    }
}

impl Client {
    /// One request on a connection left open by an earlier one, else on a new one; the
    /// connection kept for the next call where the engine leaves it open.
    async fn exchange(
        &self,
        request: Request<Full<Bytes>>,
    ) -> Result<(StatusCode, Bytes), Failure> {
        let mut unsent = Some(request);
        let mut sent = None;
        while let Some(request) = unsent.take() {
            let kept = self
                .idle
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .pop();
            let Some(mut kept) = kept else {
                unsent = Some(request);
                break;
            };
            if kept.ready().await.is_err() {
                unsent = Some(request);
                continue;
            }
            // A connection the engine closes while the request leaves hands the request back.
            match kept.try_send_request(request).await {
                Ok(response) => sent = Some((kept, response)),
                Err(mut failed) => match failed.take_message() {
                    Some(request) => unsent = Some(request),
                    None => return Err(Failure::unreachable(failed.into_error())),
                },
            }
        }
        let (mut sender, response) = match (sent, unsent) {
            (Some(sent), _) => sent,
            (None, Some(request)) => {
                let (mut fresh, connection) =
                    hyper::client::conn::http1::handshake(self.place.open().await?)
                        .await
                        .map_err(Failure::unreachable)?;
                tokio::spawn(connection);
                let response = fresh
                    .send_request(request)
                    .await
                    .map_err(Failure::unreachable)?;
                (fresh, response)
            }
            (None, None) => return Err(Failure::unreachable("no request to send")),
        };
        let status = response.status();
        let bytes = response
            .into_body()
            .collect()
            .await
            .map_err(Failure::unreachable)?
            .to_bytes();
        if sender.ready().await.is_ok() {
            let mut idle = self
                .idle
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if idle.len() < IDLE {
                idle.push(sender);
            }
        }
        Ok((status, bytes))
    }
}

/// The bytes of a container's log stream of the streams asked for: a container without a TTY
/// sends each chunk behind an 8-byte header (the stream, then the length, big-endian), which
/// docker-py's `frames_iter` takes apart; an answer that is no such stream is taken as it is.
#[must_use]
pub fn demux(bytes: &[u8], stdout: bool, stderr: bool) -> Vec<u8> {
    let mut out = Vec::new();
    let mut rest = bytes;
    while rest.len() >= 8 {
        let stream = rest[0];
        if stream > 2 || rest[1..4] != [0, 0, 0] {
            return bytes.to_vec();
        }
        let length = u32::from_be_bytes([rest[4], rest[5], rest[6], rest[7]]) as usize;
        let Some(chunk) = rest.get(8..8 + length) else {
            return bytes.to_vec();
        };
        if (stream == 1 && stdout) || (stream == 2 && stderr) {
            out.extend_from_slice(chunk);
        }
        rest = &rest[8 + length..];
    }
    if rest.is_empty() { out } else { bytes.to_vec() }
}

/// The body of an answer as it arrives, piece by piece.
pub struct Streamed(tokio::sync::mpsc::Receiver<Result<Bytes, Failure>>);

impl Streamed {
    /// The next piece, none once the answer ended.
    ///
    /// # Errors
    ///
    /// The connection failed, or the engine sent nothing for the idle time.
    pub async fn next(&mut self) -> Option<Result<Bytes, Failure>> {
        self.0.recv().await
    }
}

async fn opened<T>(
    io: TokioIo<T>,
    request: Request<Full<Bytes>>,
) -> Result<hyper::Response<hyper::body::Incoming>, Failure>
where
    T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    let (mut sender, connection) = hyper::client::conn::http1::handshake(io)
        .await
        .map_err(Failure::unreachable)?;
    tokio::spawn(connection);
    sender
        .send_request(request)
        .await
        .map_err(Failure::unreachable)
}

/// A value placed in a path of the Engine API as docker-py places it (`quote` keeping `/` and
/// `:`).
#[must_use]
pub fn escaped(text: &str) -> String {
    percent_encoding::utf8_percent_encode(text, PATH_KEPT).to_string()
}

/// A query as docker-py's requests writes its parameters (`urlencode`: `+` for a space).
#[must_use]
pub fn query(pairs: &[(&str, &str)]) -> String {
    pairs
        .iter()
        .map(|(name, value)| {
            let quoted = |text: &str| {
                percent_encoding::utf8_percent_encode(text, QUERY_KEPT)
                    .to_string()
                    .replace("%20", "+")
            };
            format!("{}={}", quoted(name), quoted(value))
        })
        .collect::<Vec<_>>()
        .join("&")
}

const QUERY_KEPT: &percent_encoding::AsciiSet = &percent_encoding::NON_ALPHANUMERIC
    .remove(b'_')
    .remove(b'.')
    .remove(b'-')
    .remove(b'~');
const PATH_KEPT: &percent_encoding::AsciiSet = &QUERY_KEPT.remove(b'/').remove(b':');

#[cfg(test)]
pub(crate) mod stand_in;

#[cfg(test)]
mod tests {
    use super::*;

    /// Where `from_env` connects, as the table below writes docker-py's `APIClient`'s.
    fn place_of(environment: &[(&str, &str)]) -> String {
        let found = Place::from_env(|name| {
            environment
                .iter()
                .find(|(named, _)| *named == name)
                .map(|(_, value)| (*value).to_owned())
        });
        match found {
            Ok(Place::Unix(path)) => format!("unix {path}"),
            Ok(Place::Tcp(address, None)) => format!("http://{address}"),
            Ok(Place::Tcp(address, Some(_))) => format!("https://{address}"),
            Err(why) => format!("error {why}"),
        }
    }

    #[test]
    fn an_older_engine_sets_no_sysctls_on_an_endpoint_and_looks_late_at_a_start() {
        for (version, sets, checks) in [
            ("1.41", false, false),
            ("1.43", false, false),
            ("1.44", false, true),
            ("1.45", false, true),
            ("1.46", true, true),
            ("1.52", true, true),
            ("2.0", true, true),
            ("", false, false),
        ] {
            let client = Client {
                place: Place::Unix(String::new()),
                version: version.to_owned(),
                release: String::new(),
                idle: std::sync::Arc::default(),
                podman: std::sync::Arc::default(),
            };
            assert_eq!(client.sets_endpoint_sysctls(), sets, "{version}");
            assert_eq!(client.checks_starts(), checks, "{version}");
        }
    }

    #[test]
    fn some_releases_ask_no_server_for_a_container_on_internal_networks() {
        for (release, asks) in [
            ("20.10.24+dfsg1", true),
            ("23.0.10", true),
            ("23.0.11", false),
            ("23.0.18", false),
            ("24.0.9", true),
            ("25.0.4", true),
            ("25.0.5", false),
            ("25.0.16", false),
            ("26.0.0", false),
            ("26.1.2", false),
            ("26.1.3", true),
            ("26.1.5+dfsg1", true),
            ("29.10.2", true),
            ("", true),
        ] {
            let client = Client {
                place: Place::Unix(String::new()),
                version: String::new(),
                release: release.to_owned(),
                idle: std::sync::Arc::default(),
                podman: std::sync::Arc::default(),
            };
            assert_eq!(client.asks_named_servers(), asks, "{release}");
        }
    }

    #[tokio::test]
    async fn a_container_that_runs_already_is_started_as_asked() {
        let _engine = stand_in::start(stand_in::Engine {
            on_call: Some(Box::new(|call| {
                call.path
                    .ends_with("/start")
                    .then(|| stand_in::Reply::Text(304, String::new()))
            })),
            ..stand_in::Engine::default()
        })
        .await;
        let client = client().await.expect("the engine");
        let started = client
            .call(Method::POST, "/containers/router/start", None)
            .await;
        assert_eq!(started.expect("no refusal"), Value::Null);
    }

    #[test]
    fn a_version_1_client_certificate_is_presented_as_openssl_takes_it() {
        let dir = tempfile::tempdir().expect("a directory");
        let fixtures = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/e2ee");
        for (from, to) in [
            ("docker-client-v1-cert.pem", "cert.pem"),
            ("docker-client-v1-key.pem", "key.pem"),
            ("docker-client-v1-cert.pem", "ca.pem"),
        ] {
            std::fs::copy(fixtures.join(from), dir.path().join(to)).expect("copied");
        }
        let certs = dir.path().to_string_lossy().into_owned();
        let environment = [
            ("DOCKER_HOST", "tcp://localhost:2376"),
            ("DOCKER_TLS_VERIFY", "1"),
            ("DOCKER_CERT_PATH", certs.as_str()),
        ];
        assert_eq!(place_of(&environment), "https://localhost:2376");
    }

    #[test]
    fn the_engine_is_found_where_docker_py_finds_it() {
        let dir = tempfile::tempdir().expect("a directory");
        let certs = dir.path().join("certs");
        std::fs::create_dir_all(&certs).expect("a folder");
        let key = rcgen::KeyPair::generate().expect("a key");
        let made = rcgen::CertificateParams::new(vec!["client".into()])
            .expect("parameters")
            .self_signed(&key)
            .expect("a certificate");
        for name in ["cert.pem", "ca.pem"] {
            std::fs::write(certs.join(name), made.pem()).expect("written");
        }
        std::fs::write(certs.join("key.pem"), key.serialize_pem()).expect("written");
        let (certs, none) = (
            certs.to_string_lossy().into_owned(),
            dir.path().to_string_lossy().into_owned(),
        );
        let tls_error = |why: &str| format!("error {}", tls_refusal(why));
        // docker-py 7.2.0's APIClient from kwargs_from_env, for each DOCKER_HOST and environment.
        let hosts = [
            ("", "unix /var/run/docker.sock", "tls"),
            ("unix:///run/x.sock", "unix /run/x.sock", "unix /run/x.sock"),
            (
                "unix://var/run/docker.sock",
                "unix /var//run/docker.sock",
                "unix /var//run/docker.sock",
            ),
            ("http+unix:///x/y.sock", "unix /x/y.sock", "unix /x/y.sock"),
            (
                "tcp://10.0.0.1:2375",
                "http://10.0.0.1:2375",
                "https://10.0.0.1:2375",
            ),
            (
                "tcp://h.example:2376/",
                "http://h.example:2376",
                "https://h.example:2376",
            ),
            (
                "http://10.0.0.1:2375",
                "http://10.0.0.1:2375",
                "http://10.0.0.1:2375",
            ),
            (
                "https://h.example:2376",
                "https://h.example:2376",
                "https://h.example:2376",
            ),
            (
                "10.0.0.1:2375",
                "http://10.0.0.1:2375",
                "https://10.0.0.1:2375",
            ),
            ("  tcp://h:5  ", "http://h:5", "https://h:5"),
            (
                "TCP://H.example:7",
                "http://H.example:7",
                "https://H.example:7",
            ),
            (
                "tcp://:2375",
                "http://127.0.0.1:2375",
                "https://127.0.0.1:2375",
            ),
            (":2375", "http://127.0.0.1:2375", "https://127.0.0.1:2375"),
            (
                "tcp://[::1]:2376",
                "http://[::1]:2376",
                "https://[::1]:2376",
            ),
            (
                "localhost:2375",
                "error Invalid bind address protocol: localhost:2375",
                "",
            ),
            (
                "ftp://h:1",
                "error Invalid bind address protocol: ftp://h:1",
                "",
            ),
            (
                "ssh://user@host",
                "error Install paramiko package to enable ssh:// support",
                "",
            ),
            (
                "ssh://host/x",
                "error Invalid bind address format: no path allowed for this protocol: ssh://host/x",
                "",
            ),
            (
                "npipe:////./pipe/x",
                "error The npipe:// protocol is only supported on Windows",
                "",
            ),
            ("fd://", "error fd protocol is not implemented", ""),
            (
                "tcp://h",
                "error Invalid bind address format: port is required: tcp://h",
                "",
            ),
            ("tcp://", "error Invalid bind address format: tcp://", ""),
            (
                "tcp://u:p@h:1",
                "error Invalid bind address format: tcp://u:p@h:1",
                "",
            ),
            (
                "tcp://h:1?x=1",
                "error Invalid bind address format: tcp://h:1?x=1",
                "",
            ),
        ];
        for (host, plain, tls) in hosts {
            let tls = match tls {
                "" => plain.to_owned(),
                "tls" => tls_error("If using TLS, the base_url argument must be provided."),
                tls => tls.to_owned(),
            };
            for (environment, expected) in [
                (vec![], plain.to_owned()),
                (
                    vec![
                        ("DOCKER_TLS_VERIFY", "1"),
                        ("DOCKER_CERT_PATH", certs.as_str()),
                    ],
                    tls.clone(),
                ),
                (
                    vec![
                        ("DOCKER_TLS_VERIFY", ""),
                        ("DOCKER_CERT_PATH", certs.as_str()),
                    ],
                    tls.clone(),
                ),
                (vec![("DOCKER_CERT_PATH", certs.as_str())], tls),
                (
                    vec![
                        ("DOCKER_TLS_VERIFY", "0"),
                        ("DOCKER_CERT_PATH", none.as_str()),
                    ],
                    tls_error(
                        "Path to a certificate and key files must be provided through the client_cert param",
                    ),
                ),
                (
                    vec![("DOCKER_TLS_VERIFY", "1"), ("HOME", none.as_str())],
                    tls_error(
                        "Path to a certificate and key files must be provided through the client_cert param",
                    ),
                ),
            ] {
                let mut environment = environment;
                if !host.is_empty() {
                    environment.push(("DOCKER_HOST", host));
                }
                assert_eq!(place_of(&environment), expected, "{environment:?}");
            }
        }
    }

    #[test]
    fn paths_and_queries_are_written_as_docker_py_writes_them() {
        assert_eq!(
            escaped("linuxserver/chromium:latest"),
            "linuxserver/chromium:latest"
        );
        assert_eq!(escaped("ssc4-py"), "ssc4-py");
        assert_eq!(escaped("a b#c"), "a%20b%23c");
        let filters = crate::audit::python_json(&serde_json::json!({
            "label": ["app.kubernetes.io/managed-by=sealskin", "app.kubernetes.io/instance=nvidia"]
        }));
        assert_eq!(
            query(&[
                ("limit", "-1"),
                ("all", "1"),
                ("size", "0"),
                ("trunc_cmd", "0"),
                ("filters", &filters)
            ]),
            "limit=-1&all=1&size=0&trunc_cmd=0&filters=%7B%22label%22%3A+%5B%22app.kubernetes.io%2Fmanaged-by%3Dsealskin%22%2C+%22app.kubernetes.io%2Finstance%3Dnvidia%22%5D%7D"
        );
        assert_eq!(
            query(&[("name", "sealskin-e6df2bf6-f67788")]),
            "name=sealskin-e6df2bf6-f67788"
        );
    }

    #[test]
    fn a_log_stream_is_taken_apart_by_its_headers() {
        let mut framed = vec![1, 0, 0, 0, 0, 0, 0, 3];
        framed.extend_from_slice(b"one");
        framed.extend_from_slice(&[2, 0, 0, 0, 0, 0, 0, 3]);
        framed.extend_from_slice(b"two");
        framed.extend_from_slice(&[1, 0, 0, 0, 0, 0, 0, 1]);
        framed.extend_from_slice(b"\n");
        assert_eq!(demux(&framed, true, false), b"one\n");
        assert_eq!(demux(&framed, false, true), b"two");
        assert_eq!(demux(&framed, true, true), b"onetwo\n");
        assert_eq!(demux(b"10.0.0.1\n", true, false), b"10.0.0.1\n");
    }
}
