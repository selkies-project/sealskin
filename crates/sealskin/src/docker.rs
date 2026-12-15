// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Whether a container engine answers where the Python server's `docker.from_env()` looks for
//! one (`DOCKER_HOST`, the system's socket by default), as its `ping` finds it. With none, every
//! image operation of the Python server's Docker provider fails with
//! [`UNREACHABLE`]; with one, the image operations are not ported yet.

use std::time::Duration;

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
