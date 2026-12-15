// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The container engine where the Python server's `docker.from_env()` looks for one
//! (`DOCKER_HOST`, the system's socket by default): whether it answers, as its `ping` finds it,
//! and a [`Client`] of its Engine API over the socket, as docker-py's client asks it: the API
//! version the engine names first, then every call under `/v<version>/`. Where nothing answers,
//! every operation fails with [`UNREACHABLE`], as docker-py's client does.

use std::time::Duration;

use axum::body::Bytes;
use http_body_util::{BodyExt as _, Full};
use hyper::{Method, Request, StatusCode};
use hyper_util::rt::TokioIo;
use serde_json::Value;

/// What the Python server's Docker client raises where no engine answers.
pub const UNREACHABLE: &str = "Failed to connect to Docker daemon.";

/// The engine the server would use.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Engine {
    /// Nothing answers.
    Unreachable,
    /// An engine answers, or one is named in a way this server does not ping.
    Answering,
}

/// Whether the Docker provider is the one the server runs sessions with: `docker`, or `auto`
/// outside a Kubernetes pod.
#[must_use]
pub fn is_docker_provider(default_provider: &str) -> bool {
    match default_provider {
        "docker" => true,
        "auto" => std::env::var_os("KUBERNETES_SERVICE_HOST").is_none(),
        _ => false,
    }
}

fn ping(mut stream: impl std::io::Read + std::io::Write) -> bool {
    if stream
        .write_all(b"GET /_ping HTTP/1.1\r\nHost: docker\r\nConnection: close\r\n\r\n")
        .is_err()
    {
        return false;
    }
    let mut answer = [0u8; 12];
    stream.read_exact(&mut answer).is_ok()
        && answer.starts_with(b"HTTP/1.")
        && &answer[9..12] == b"200"
}

/// Ping the engine `DOCKER_HOST` names.
#[must_use]
pub fn engine() -> Engine {
    let host =
        std::env::var("DOCKER_HOST").unwrap_or_else(|_| "unix:///var/run/docker.sock".into());
    let timeout = Some(Duration::from_secs(5));
    let tls = std::env::var("DOCKER_TLS_VERIFY").is_ok_and(|verify| !verify.is_empty());
    let answered = if tls {
        // An engine over TLS is not pinged here.
        true
    } else if let Some(path) = host.strip_prefix("unix://") {
        std::os::unix::net::UnixStream::connect(path).is_ok_and(|stream| {
            let _ = stream.set_read_timeout(timeout);
            ping(stream)
        })
    } else if let Some(address) = host
        .strip_prefix("tcp://")
        .or_else(|| host.strip_prefix("http://"))
    {
        std::net::TcpStream::connect(address).is_ok_and(|stream| {
            let _ = stream.set_read_timeout(timeout);
            ping(stream)
        })
    } else {
        true
    };
    if answered {
        Engine::Answering
    } else {
        Engine::Unreachable
    }
}

/// Where the engine listens.
#[derive(Clone, Debug)]
enum Place {
    Unix(String),
    Tcp(String),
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
}

static CLIENT: tokio::sync::OnceCell<Client> = tokio::sync::OnceCell::const_new();

/// The shared client, made on first use as `get_docker_client` makes it: the engine's API version
/// asked, then a ping.
///
/// # Errors
///
/// [`UNREACHABLE`] where the engine does not answer.
pub async fn client() -> Result<Client, String> {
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

/// Seconds a call may take, as docker-py's default timeout.
const TIMEOUT: Duration = Duration::from_secs(60);

impl Client {
    async fn connect() -> Result<Self, Failure> {
        let host =
            std::env::var("DOCKER_HOST").unwrap_or_else(|_| "unix:///var/run/docker.sock".into());
        let place = if let Some(path) = host.strip_prefix("unix://") {
            Place::Unix(path.to_owned())
        } else if let Some(address) = host
            .strip_prefix("tcp://")
            .or_else(|| host.strip_prefix("http://"))
        {
            Place::Tcp(address.trim_end_matches('/').to_owned())
        } else {
            return Err(Failure::unreachable(format!(
                "DOCKER_HOST {host} is not ported"
            )));
        };
        if std::env::var("DOCKER_TLS_VERIFY").is_ok_and(|verify| !verify.is_empty()) {
            return Err(Failure::unreachable("an engine over TLS is not ported"));
        }
        let mut client = Self {
            place,
            version: String::new(),
        };
        let version = client.call(Method::GET, "/version", None).await?;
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
        if bytes.is_empty() {
            return Ok(Value::Null);
        }
        serde_json::from_slice(&bytes).map_err(Failure::unreachable)
    }

    async fn send(
        &self,
        method: Method,
        target: &str,
        body: Option<&Value>,
        headers: &[(&str, String)],
    ) -> Result<Bytes, Failure> {
        let payload = body.map(|body| body.to_string()).unwrap_or_default();
        let mut request = Request::builder()
            .method(method)
            .uri(target)
            .header("host", "localhost");
        if body.is_some() {
            request = request.header("content-type", "application/json");
        }
        for (name, value) in headers {
            request = request.header(*name, value);
        }
        let request = request
            .body(Full::new(Bytes::from(payload)))
            .map_err(Failure::unreachable)?;
        let answer = match &self.place {
            Place::Unix(path) => {
                let stream = tokio::net::UnixStream::connect(path)
                    .await
                    .map_err(Failure::unreachable)?;
                exchange(TokioIo::new(stream), request).await?
            }
            Place::Tcp(address) => {
                let stream = tokio::net::TcpStream::connect(address)
                    .await
                    .map_err(Failure::unreachable)?;
                exchange(TokioIo::new(stream), request).await?
            }
        };
        let (status, bytes) = answer;
        if status.is_success() {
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

async fn exchange<T>(
    io: TokioIo<T>,
    request: Request<Full<Bytes>>,
) -> Result<(StatusCode, Bytes), Failure>
where
    T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    let (mut sender, connection) = hyper::client::conn::http1::handshake(io)
        .await
        .map_err(Failure::unreachable)?;
    tokio::spawn(connection);
    let response = sender
        .send_request(request)
        .await
        .map_err(Failure::unreachable)?;
    let status = response.status();
    let bytes = response
        .into_body()
        .collect()
        .await
        .map_err(Failure::unreachable)?
        .to_bytes();
    Ok((status, bytes))
}

/// A path segment or query value escaped for the Engine API's URLs.
#[must_use]
pub fn escaped(text: &str) -> String {
    percent_encoding::utf8_percent_encode(text, percent_encoding::NON_ALPHANUMERIC).to_string()
}
