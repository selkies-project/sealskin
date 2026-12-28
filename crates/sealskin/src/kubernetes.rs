// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The Kubernetes provider: sessions as pods in the server's own namespace, as the Python server's
//! `providers/kubernetes_provider.py` starts them.
//!
//! The server runs as a pod and starts every session as a pod in its namespace, through its
//! service account and the REST API ([`Kube`]), so a namespaced Role is all it needs and no
//! namespace name is written anywhere. Storage reaches a session the way the server sees it: each
//! server path is mounted from the volume that backs it, with a `subPath`; a volume only one node
//! can mount (a `ReadWriteOnce` claim, a `hostPath`) pins sessions to the server's node. A session
//! pod starts from the PodTemplate `<owner>-session` when the namespace has one, with the
//! administrator's session overlay ([`crate::pod_overlays`]) laid over it; an application's
//! template may name another PodTemplate and hold an overlay of its own, laid over those for that
//! application's sessions, and a GPU option's template over all ([`pods`]). Session pods are
//! labelled with the server's owner (its Deployment or StatefulSet) and owned by it, so
//! uninstalling removes them too. Images are pulled by the kubelet, so a pull pins the registry's
//! current digest and sessions run that exact image ([`images`]).
//!
//! The client is the pod's service account as the Python server's `KubeClient.in_cluster` reads
//! it: the token (read again for every request, as the kubelet rotates it), the cluster's CA, and
//! the namespace under `/var/run/secrets/kubernetes.io/serviceaccount`, the API server at
//! `KUBERNETES_SERVICE_HOST`. Requests and their queries are written as httpx writes them, and a
//! command runs in a container over the API's WebSocket exec channel (`v4.channel.k8s.io`), its
//! input on the stream and never in the URL.

pub mod gpus;
pub mod images;
pub mod pods;
pub mod sessions;

use std::collections::{BTreeSet, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError, RwLock};
use std::time::Duration;

use axum::body::Bytes;
use http_body_util::{BodyExt as _, Full};
use hyper::{Method, Request};
use hyper_util::client::legacy::Client;
use hyper_util::client::legacy::connect::HttpConnector;
use serde_json::{Map, Value};

use crate::server::App;

/// Where the kubelet mounts the pod's service account.
pub const SERVICE_ACCOUNT_DIR: &str = "/var/run/secrets/kubernetes.io/serviceaccount";
/// Seconds a request gets, as httpx's client of the Python server gives it.
const REQUEST_SECONDS: u64 = 30;
/// The exec channel's subprotocol.
const EXEC_PROTOCOL: &str = "v4.channel.k8s.io";

/// Whether the settings run sessions as pods: `kubernetes`, or `auto` inside a pod, where the
/// service account is mounted, as `provider_class` picks the backend.
#[must_use]
pub fn selected(default_provider: &str) -> bool {
    match default_provider.to_lowercase().as_str() {
        "kubernetes" => true,
        "auto" => {
            std::env::var_os("KUBERNETES_SERVICE_HOST").is_some()
                && Path::new(SERVICE_ACCOUNT_DIR).join("token").exists()
        }
        _ => false,
    }
}

/// A request the API server answered with an error status, or one that reached no answer.
#[derive(Debug, Clone)]
pub struct KubeError {
    /// The status the API server answered, none where it could not be reached.
    pub status: Option<u16>,
    /// What it said, or why it could not be reached.
    pub message: String,
}

impl KubeError {
    fn unreachable(why: impl std::fmt::Display) -> Self {
        Self {
            status: None,
            message: why.to_string(),
        }
    }

    /// Whether the API server answered this status.
    #[must_use]
    pub fn is(&self, status: u16) -> bool {
        self.status == Some(status)
    }
}

impl std::fmt::Display for KubeError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.status {
            Some(status) => write!(formatter, "{status}: {}", self.message),
            None => formatter.write_str(&self.message),
        }
    }
}

/// A volume of the server's container: where it is mounted, the pod's volume, and the `subPath`.
pub type Mount = (String, Map<String, Value>, String);

/// What the server's own pod showed at the start (`inspect_self`).
#[derive(Debug, Default, Clone)]
pub struct Seen {
    /// The server container's mounts, longest path first.
    pub mounts: Vec<Mount>,
    /// The server pod's labels, which node-bound sessions follow.
    pub labels: Map<String, Value>,
    /// The owner reference given to session pods.
    pub owner: Option<Value>,
    /// Claims every node can mount (`ReadWriteMany`).
    pub shared_claims: BTreeSet<String>,
}

/// How long the provider waits for what it asked of the cluster, in seconds.
#[derive(Debug, Clone)]
pub struct Waits {
    /// A pod's scheduling and image pull.
    pub pending: f64,
    /// The scheduler finding no node.
    pub unschedulable: f64,
    /// A failing image pull, before the launch gives up.
    pub pull_failure: f64,
    /// A deleted pod's termination.
    pub stop: f64,
    /// An export pod.
    pub export: f64,
    /// A VPN hub's pod coming up.
    pub hub_ready: f64,
    /// A deleted hub pod going before its name is used again.
    pub hub_gone: f64,
    /// Between two looks at a pod that is starting.
    pub poll: Duration,
    /// Between two looks at a pod that is going.
    pub poll_stop: Duration,
    /// Between two looks at a hub pod that is going.
    pub poll_gone: Duration,
    /// Whether a session's web endpoint is taken as answering once its pod runs, for a stand-in
    /// API server whose pods serve nothing.
    #[cfg(test)]
    pub ready_at_once: bool,
}

impl Default for Waits {
    fn default() -> Self {
        Self {
            pending: 900.0,
            unschedulable: 300.0,
            pull_failure: 90.0,
            stop: 30.0,
            export: 900.0,
            hub_ready: 300.0,
            hub_gone: 60.0,
            poll: Duration::from_secs(2),
            poll_stop: Duration::from_millis(500),
            poll_gone: Duration::from_secs(1),
            #[cfg(test)]
            ready_at_once: false,
        }
    }
}

/// The registry credentials the session template's pull secrets hold, by registry host.
pub type Auths = crate::registries::Auths;

/// A minimal API client authenticated as the pod's service account, with what the provider keeps
/// between calls.
pub struct Kube {
    base: String,
    namespace: String,
    token_path: PathBuf,
    tls: Arc<rustls::ClientConfig>,
    http: Client<hyper_rustls::HttpsConnector<crate::fetch::EnvConnector>, Full<Bytes>>,
    /// What the server's own pod showed.
    pub seen: RwLock<Seen>,
    /// How long the provider waits.
    pub waits: Waits,
    /// The GPUs the cluster scan found, which stand while there are no GPU options.
    pub(crate) scanned: tokio::sync::Mutex<Option<Vec<Value>>>,
    /// The `kubernetes_gpu_options` last refused, so it is logged once.
    pub(crate) refused_gpu_options: Mutex<String>,
    /// The pull secrets' credentials and when they were read.
    pub(crate) pull_secrets: tokio::sync::Mutex<Option<(std::time::Instant, Auths)>>,
    /// The low limits logged ([`pods::low_limits`]), so the same ones are logged once.
    pub(crate) low_limits: Mutex<HashSet<String>>,
    /// The VPN hub pods, by uid, whose image takes preshared keys.
    pub(crate) takes_psk: Mutex<HashSet<String>>,
}

impl std::fmt::Debug for Kube {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Kube")
            .field("base", &self.base)
            .field("namespace", &self.namespace)
            .finish_non_exhaustive()
    }
}

fn tls_trusting(roots: rustls::RootCertStore) -> rustls::ClientConfig {
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .unwrap_or_else(|error| unreachable!("aws-lc-rs speaks TLS 1.2 and 1.3: {error}"))
        .with_root_certificates(roots)
        .with_no_client_auth()
}

impl Kube {
    /// A client of the API server at `base` (`https://` or, for a stand-in, `http://`) scoped to
    /// `namespace`, trusting `roots` and reading its token from `token_path`.
    #[must_use]
    pub fn new(
        base: &str,
        namespace: &str,
        roots: rustls::RootCertStore,
        token_path: &Path,
    ) -> Self {
        let tls = Arc::new(tls_trusting(roots));
        let mut http = HttpConnector::new();
        http.enforce_http(false);
        http.set_connect_timeout(Some(Duration::from_secs(REQUEST_SECONDS)));
        // As asyncio's transports under httpx.
        http.set_nodelay(true);
        let connector = hyper_rustls::HttpsConnectorBuilder::new()
            .with_tls_config((*tls).clone())
            .https_or_http()
            .enable_http1()
            .wrap_connector(crate::fetch::EnvConnector::new(http));
        Self {
            base: base.trim_end_matches('/').to_owned(),
            namespace: namespace.to_owned(),
            token_path: token_path.to_owned(),
            tls,
            http: Client::builder(hyper_util::rt::TokioExecutor::new()).build(connector),
            seen: RwLock::default(),
            waits: Waits::default(),
            scanned: tokio::sync::Mutex::default(),
            refused_gpu_options: Mutex::default(),
            pull_secrets: tokio::sync::Mutex::default(),
            low_limits: Mutex::default(),
            takes_psk: Mutex::default(),
        }
    }

    /// The client the kubelet's mount of the service account makes: the API server the
    /// environment names, its CA, and the pod's namespace.
    ///
    /// # Errors
    ///
    /// No `KUBERNETES_SERVICE_HOST`, or no namespace or CA to read.
    pub fn in_cluster() -> Result<Self, String> {
        // A test runs against a stand-in or a cluster it names, never the pod's own.
        if cfg!(test) {
            return Err("A test reaches no cluster of its own.".into());
        }
        let host = std::env::var("KUBERNETES_SERVICE_HOST")
            .map_err(|_| "KUBERNETES_SERVICE_HOST is not set.".to_owned())?;
        let port = std::env::var("KUBERNETES_SERVICE_PORT").unwrap_or_else(|_| "443".into());
        let dir = Path::new(SERVICE_ACCOUNT_DIR);
        let namespace = std::fs::read_to_string(dir.join("namespace"))
            .map_err(|error| format!("{}: {error}", dir.join("namespace").display()))?;
        let ca = std::fs::read(dir.join("ca.crt"))
            .map_err(|error| format!("{}: {error}", dir.join("ca.crt").display()))?;
        let mut roots = rustls::RootCertStore::empty();
        use rustls_pki_types::pem::PemObject as _;
        for certificate in rustls_pki_types::CertificateDer::pem_slice_iter(&ca).flatten() {
            let _ = roots.add(certificate);
        }
        let address = crate::provider::host_port(&host, &Value::String(port));
        Ok(Self::new(
            &format!("https://{address}"),
            namespace.trim(),
            roots,
            &dir.join("token"),
        ))
    }

    /// The namespace every object is made in.
    #[must_use]
    pub fn namespace(&self) -> &str {
        &self.namespace
    }

    /// What the server's pod showed.
    #[must_use]
    pub fn seen(&self) -> Seen {
        self.seen
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// The URL path of a namespaced resource of the core group (`group` empty) or another, its
    /// collection where `name` is empty.
    #[must_use]
    pub fn path(&self, resource: &str, name: &str, group: &str) -> String {
        let base = if group.is_empty() {
            "/api/v1".to_owned()
        } else {
            format!("/apis/{group}")
        };
        let name = if name.is_empty() {
            String::new()
        } else {
            format!("/{name}")
        };
        format!("{base}/namespaces/{}/{resource}{name}", self.namespace)
    }

    fn token(&self) -> Result<String, KubeError> {
        std::fs::read_to_string(&self.token_path)
            .map(|token| token.trim().to_owned())
            .map_err(|error| {
                KubeError::unreachable(format!("{}: {error}", self.token_path.display()))
            })
    }

    async fn send(
        &self,
        method: Method,
        path: &str,
        query: &[(&str, &str)],
        body: Option<(&Value, &str)>,
        timeout: Duration,
    ) -> Result<(u16, Vec<u8>), KubeError> {
        let token = self.token()?;
        let mut target = format!("{}{path}", self.base);
        if !query.is_empty() {
            target.push('?');
            target.push_str(&crate::docker::query(query));
        }
        let mut request = Request::builder()
            .method(method)
            .uri(&target)
            .header("Authorization", format!("Bearer {token}"));
        let content = match body {
            Some((body, content_type)) => {
                request = request.header("Content-Type", content_type);
                Bytes::from(serde_json::to_vec(body).unwrap_or_default())
            }
            None => Bytes::new(),
        };
        let request = request
            .body(Full::new(content))
            .map_err(KubeError::unreachable)?;
        let answered = tokio::time::timeout(timeout, async {
            let response = self
                .http
                .request(request)
                .await
                .map_err(|error| KubeError::unreachable(crate::fetch::describe(&error)))?;
            let status = response.status().as_u16();
            let data = response
                .into_body()
                .collect()
                .await
                .map_err(|error| KubeError::unreachable(crate::fetch::describe(&error)))?
                .to_bytes();
            Ok((status, data.to_vec()))
        })
        .await;
        answered.unwrap_or_else(|_| Err(KubeError::unreachable("ReadTimeout")))
    }

    /// Send one request and decode its answer, as `KubeClient.request` does; `body` is sent as
    /// JSON of its content type.
    ///
    /// # Errors
    ///
    /// The API server's error status with its `message`, or no answer.
    pub async fn request(
        &self,
        method: Method,
        path: &str,
        query: &[(&str, &str)],
        body: Option<(&Value, &str)>,
    ) -> Result<Value, KubeError> {
        self.request_within(method, path, query, body, REQUEST_SECONDS as f64)
            .await
    }

    /// [`Self::request`] within `seconds`.
    ///
    /// # Errors
    ///
    /// As [`Self::request`].
    pub async fn request_within(
        &self,
        method: Method,
        path: &str,
        query: &[(&str, &str)],
        body: Option<(&Value, &str)>,
        seconds: f64,
    ) -> Result<Value, KubeError> {
        let (status, data) = self
            .send(
                method,
                path,
                query,
                body,
                Duration::from_secs_f64(seconds.max(0.0)),
            )
            .await?;
        let decoded = serde_json::from_slice::<Value>(&data);
        if status >= 400 {
            let text = String::from_utf8_lossy(&data).into_owned();
            let message = decoded
                .ok()
                .and_then(|found| {
                    found
                        .get("message")
                        .and_then(Value::as_str)
                        .filter(|message| !message.is_empty())
                        .map(str::to_owned)
                })
                .unwrap_or(text);
            return Err(KubeError {
                status: Some(status),
                message,
            });
        }
        decoded.map_err(|error| KubeError::unreachable(format!("the answer is no JSON: {error}")))
    }

    /// A GET of an object, none where the API server has no such object.
    ///
    /// # Errors
    ///
    /// Any other error status, or no answer.
    pub async fn get(&self, resource: &str, name: &str) -> Result<Option<Value>, KubeError> {
        match self
            .request(Method::GET, &self.path(resource, name, ""), &[], None)
            .await
        {
            Ok(found) => Ok(Some(found)),
            Err(error) if error.is(404) => Ok(None),
            Err(error) => Err(error),
        }
    }

    /// Send one request and answer its body as text, for a pod's log.
    ///
    /// # Errors
    ///
    /// The API server's error status with its body, or no answer.
    pub async fn text(&self, path: &str, query: &[(&str, &str)]) -> Result<String, KubeError> {
        let (status, data) = self
            .send(
                Method::GET,
                path,
                query,
                None,
                Duration::from_secs(REQUEST_SECONDS),
            )
            .await?;
        let text = String::from_utf8_lossy(&data).into_owned();
        if status >= 400 {
            return Err(KubeError {
                status: Some(status),
                message: text,
            });
        }
        Ok(text)
    }

    /// Run a command in a container and answer its output, over the API's WebSocket exec
    /// channel. `stdin` is sent on the stream, so it is never part of the URL or a log; the
    /// stream is not closed, so the command reads the lines it expects and no more.
    ///
    /// # Errors
    ///
    /// The command failed, with what it wrote to stderr (500), or the channel could not be
    /// opened.
    pub async fn exec(
        &self,
        pod: &str,
        container: &str,
        command: &[&str],
        stdin: Option<&str>,
    ) -> Result<String, KubeError> {
        self.exec_within(pod, container, command, stdin, 30.0).await
    }

    async fn exec_within(
        &self,
        pod: &str,
        container: &str,
        command: &[&str],
        stdin: Option<&str>,
        seconds: f64,
    ) -> Result<String, KubeError> {
        use futures_util::{SinkExt as _, StreamExt as _};
        let failed = |why: String| KubeError {
            status: Some(500),
            message: format!("exec in {pod}/{container} failed: {why}"),
        };
        let token = self.token()?;
        let mut pairs = vec![
            ("container", container),
            ("stdout", "true"),
            ("stderr", "true"),
        ];
        if stdin.is_some() {
            pairs.push(("stdin", "true"));
        }
        pairs.extend(command.iter().map(|part| ("command", *part)));
        let target = format!(
            "{}{}/exec?{}",
            self.base,
            self.path("pods", pod, ""),
            crate::docker::query(&pairs)
        );
        let url = url::Url::parse(&target).map_err(|error| failed(error.to_string()))?;
        let secure = url.scheme() == "https";
        let host = url.host_str().unwrap_or_default().to_owned();
        let port = url.port_or_known_default().unwrap_or(443);
        let ws_target = target.replacen(
            if secure { "https://" } else { "http://" },
            if secure { "wss://" } else { "ws://" },
            1,
        );
        let deadline = Duration::from_secs_f64(seconds.max(0.0));
        let opened = tokio::time::timeout(deadline, async {
            let bare = host.trim_start_matches('[').trim_end_matches(']');
            let tcp = tokio::net::TcpStream::connect((bare, port))
                .await
                .map_err(|error| error.to_string())?;
            let builder = tokio_websockets::ClientBuilder::new()
                .uri(&ws_target)
                .map_err(|error| error.to_string())?
                .add_header(
                    hyper::header::AUTHORIZATION,
                    hyper::header::HeaderValue::from_str(&format!("Bearer {token}"))
                        .map_err(|error| error.to_string())?,
                )
                .map_err(|error| error.to_string())?
                .add_header(
                    hyper::header::SEC_WEBSOCKET_PROTOCOL,
                    hyper::header::HeaderValue::from_static(EXEC_PROTOCOL),
                )
                .map_err(|error| error.to_string())?;
            let stream: Box<dyn Duplex> = if secure {
                let name = rustls_pki_types::ServerName::try_from(bare.to_owned())
                    .map_err(|error| error.to_string())?;
                let connector = tokio_rustls::TlsConnector::from(Arc::clone(&self.tls));
                Box::new(
                    connector
                        .connect(name, tcp)
                        .await
                        .map_err(|error| error.to_string())?,
                )
            } else {
                Box::new(tcp)
            };
            builder
                .connect_on(stream)
                .await
                .map(|(socket, _)| socket)
                .map_err(|error| error.to_string())
        })
        .await;
        // The channel gets `seconds` to open and the command as long again to finish, as the
        // Python server's `open_timeout` and `asyncio.timeout` give them.
        let mut socket = match opened {
            Ok(Ok(socket)) => socket,
            Ok(Err(why)) => return Err(failed(why)),
            Err(_) => return Err(failed("timed out during opening handshake".into())),
        };
        if let Some(stdin) = stdin {
            let mut frame = vec![0u8];
            frame.extend_from_slice(stdin.as_bytes());
            socket
                .send(tokio_websockets::Message::binary(frame))
                .await
                .map_err(|error| failed(error.to_string()))?;
        }
        let mut out = Vec::new();
        let mut err = Vec::new();
        let mut status = Value::Null;
        let ran = tokio::time::timeout(deadline, async {
            while let Some(message) = socket.next().await {
                let message = message.map_err(|error| error.to_string())?;
                if !message.is_binary() {
                    continue;
                }
                let payload = message.into_payload();
                let Some((channel, data)) = payload.split_first() else {
                    continue;
                };
                match channel {
                    1 => out.extend_from_slice(data),
                    2 => err.extend_from_slice(data),
                    3 => {
                        status = serde_json::from_slice(if data.is_empty() { b"{}" } else { data })
                            .unwrap_or(Value::Null);
                    }
                    _ => {}
                }
            }
            Ok::<(), String>(())
        })
        .await;
        match ran {
            Ok(Ok(())) => {}
            Ok(Err(why)) => return Err(failed(why)),
            // asyncio's timeout says nothing.
            Err(_) => return Err(failed(String::new())),
        }
        if status.as_object().is_some_and(|found| !found.is_empty())
            && status["status"] != "Success"
        {
            let said = String::from_utf8_lossy(&err).trim().to_owned();
            let message = if said.is_empty() {
                status["message"]
                    .as_str()
                    .filter(|message| !message.is_empty())
                    .unwrap_or("exec failed")
                    .to_owned()
            } else {
                said
            };
            return Err(KubeError {
                status: Some(500),
                message,
            });
        }
        Ok(String::from_utf8_lossy(&out).into_owned())
    }
}

/// A byte stream the exec channel's WebSocket runs over: TLS to the API server, or plain TCP to a
/// stand-in.
trait Duplex: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send {}

impl<T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send> Duplex for T {}

/// The client of this server's namespace, made from the service account at first use.
///
/// # Errors
///
/// The pod's service account cannot be read.
pub fn kube(app: &App) -> Result<&Kube, String> {
    if let Some(found) = app.kube.get() {
        return Ok(found);
    }
    let made = Kube::in_cluster()?;
    let _ = app.kube.set(made);
    app.kube
        .get()
        .ok_or_else(|| "the Kubernetes client was not kept".to_owned())
}

/// The server's own instance name, the owner session pods carry.
#[must_use]
pub fn instance_name(app: &App) -> String {
    app.running
        .host
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .instance_name
        .clone()
}

#[cfg(test)]
pub(crate) mod tests;
