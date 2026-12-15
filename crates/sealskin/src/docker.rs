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

/// Why the backend the settings name is not one this server drives yet: a Kubernetes provider,
/// an engine over TLS, or a `DOCKER_HOST` that is no unix socket or plain TCP address.
#[must_use]
pub fn unported(default_provider: &str) -> Option<&'static str> {
    if !is_docker_provider(default_provider) {
        return Some("a Kubernetes provider");
    }
    if std::env::var("DOCKER_TLS_VERIFY").is_ok_and(|verify| !verify.is_empty()) {
        return Some("a container engine over TLS");
    }
    let host = std::env::var("DOCKER_HOST").unwrap_or_default();
    let spoken = host.is_empty()
        || ["unix://", "tcp://", "http://"]
            .iter()
            .any(|scheme| host.starts_with(scheme));
    (!spoken).then_some("a container engine at this DOCKER_HOST")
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
        let target = format!("/v{}{path}", self.version);
        let mut request = Request::builder()
            .method(method)
            .uri(target)
            .header("host", "localhost");
        for (name, value) in headers {
            request = request.header(*name, value);
        }
        let request = request
            .body(Full::new(body))
            .map_err(Failure::unreachable)?;
        let response = match &self.place {
            Place::Unix(path) => {
                let stream = tokio::net::UnixStream::connect(path)
                    .await
                    .map_err(Failure::unreachable)?;
                opened(TokioIo::new(stream), request).await?
            }
            Place::Tcp(address) => {
                let stream = tokio::net::TcpStream::connect(address)
                    .await
                    .map_err(Failure::unreachable)?;
                opened(TokioIo::new(stream), request).await?
            }
        };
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
mod tests {
    use super::*;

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
