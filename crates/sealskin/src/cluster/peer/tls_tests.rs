// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The key exchange of the node's TLS, against the `openssl` command line tool on loopback: the
//! hybrid X25519MLKEM768 first, classical clients still served, and the peer listener's ML-DSA
//! certificate before its ECDSA one where Caddy loads that key. The tests need OpenSSL 3.5 or
//! later on PATH, and Caddy for the proxy's, and skip without them; `SEALSKIN_TLS_TESTS=required`
//! makes a missing tool a failure. `SEALSKIN_EXPECT_PQ_CERT` (1 or 0) names whether that Caddy
//! loads an ML-DSA key.

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use super::super::certificates::{self, Certificates};
use super::*;

const HYBRID: &str = "X25519MLKEM768";
const SID: &str = "3487533d-0e2d-47e1-a1a9-9620aee90512";

/// Whether a test has what it needs; a skip says why, or fails where the run says it must not.
fn require(found: bool, why: &str) -> bool {
    if !found {
        assert!(
            std::env::var("SEALSKIN_TLS_TESTS").as_deref() != Ok("required"),
            "{why}"
        );
        eprintln!("skipped: {why}");
    }
    found
}

fn on_path(name: &str) -> Option<PathBuf> {
    std::env::split_paths(&std::env::var_os("PATH")?)
        .map(|directory| directory.join(name))
        .find(|path| path.is_file())
}

/// The `openssl` on PATH when it is 3.5 or later, the first with the hybrid group.
fn openssl() -> Option<PathBuf> {
    let tool = on_path("openssl")?;
    let version = Command::new(&tool).arg("version").output().ok()?;
    let text = String::from_utf8_lossy(&version.stdout).into_owned();
    let number = text
        .strip_prefix("OpenSSL ")?
        .split_whitespace()
        .next()?
        .to_owned();
    let mut parts = number.split('.').map(|part| part.parse::<u32>().ok());
    let (major, minor) = (parts.next()??, parts.next()??);
    ((major, minor) >= (3, 5)).then_some(tool)
}

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .and_then(|probe| probe.local_addr())
        .expect("a port")
        .port()
}

/// A process the test started, killed when the test is done with it.
struct Started(Child);

impl Drop for Started {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn started(command: &mut Command, ports: &[u16]) -> Started {
    // stdin stays open: `s_server` ends a connection at the end of its own input.
    let mut process = Started(
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("started"),
    );
    for port in ports {
        let deadline = Instant::now() + Duration::from_secs(10);
        while std::net::TcpStream::connect(("127.0.0.1", *port)).is_err() {
            assert!(
                process.0.try_wait().expect("a status").is_none(),
                "the listener of port {port} exited"
            );
            assert!(Instant::now() < deadline, "nothing listens on port {port}");
            std::thread::sleep(Duration::from_millis(50));
        }
    }
    process
}

/// An `openssl s_server` that takes TLS 1.3 over `groups` alone and answers any GET with its
/// status page.
fn s_server(openssl: &Path, cert: &Path, key: &Path, groups: &str) -> (Started, u16) {
    let port = free_port();
    let process = started(
        Command::new(openssl)
            .args([
                "s_server",
                "-accept",
                &format!("127.0.0.1:{port}"),
                "-tls1_3",
                "-groups",
                groups,
            ])
            .arg("-cert")
            .arg(cert)
            .arg("-key")
            .arg(key)
            .arg("-www"),
        &[port],
    );
    (process, port)
}

fn s_client_output(openssl: &Path, port: u16, options: &[&str]) -> String {
    let done = Command::new(openssl)
        .args([
            "s_client",
            "-connect",
            &format!("127.0.0.1:{port}"),
            "-servername",
            PEER_NAME,
        ])
        .args(options)
        .stdin(Stdio::null())
        .output()
        .expect("s_client ran");
    String::from_utf8_lossy(&done.stdout).into_owned()
}

fn line_after<'a>(text: &'a str, prefix: &str) -> Option<&'a str> {
    text.lines().find_map(|line| line.strip_prefix(prefix))
}

/// The version and group a handshake of `openssl s_client` with `options` settled on.
fn s_client(openssl: &Path, port: u16, options: &[&str]) -> Option<(String, String)> {
    let out = s_client_output(openssl, port, options);
    let version = line_after(&out, "Protocol: ")
        .filter(|version| matches!(*version, "TLSv1.2" | "TLSv1.3"))?
        .to_owned();
    if out.contains("Cipher is (NONE)") {
        return None;
    }
    let group = line_after(&out, "Negotiated TLS1.3 group: ")
        .filter(|group| *group != "<NULL>")
        .map(str::to_owned)
        .or_else(|| {
            let temp = line_after(&out, "Peer Temp Key: ")
                .or_else(|| line_after(&out, "Server Temp Key: "))?;
            let temp = temp.strip_prefix("ECDH, ").unwrap_or(temp);
            Some(temp.split(',').next()?.trim().to_owned())
        })?;
    Some((version, group))
}

/// The signature type the server's certificate verified with in a TLS 1.3 handshake.
fn signature(openssl: &Path, port: u16, trust: &Path, options: &[&str]) -> Option<String> {
    let mut all = vec!["-tls1_3", "-CAfile", trust.to_str().expect("a path")];
    all.extend_from_slice(options);
    line_after(
        &s_client_output(openssl, port, &all),
        "Peer signature type: ",
    )
    .map(str::to_owned)
}

/// A GET by the peer client, with the status and the body.
async fn fetch(client: &Client, port: u16, path: &str) -> (StatusCode, String) {
    let request = hyper::Request::get(format!("https://127.0.0.1:{port}{path}"))
        .body(body(Vec::new()))
        .expect("a request");
    let answer = client.pool.request(request).await.expect("an answer");
    let status = answer.status();
    let bytes = answer
        .into_body()
        .collect()
        .await
        .expect("a body")
        .to_bytes();
    (status, String::from_utf8_lossy(&bytes).into_owned())
}

/// The API's answer to the proxy's sub-request: the session runs on the node at `peer`.
async fn route_api(peer: Arc<Mutex<String>>) -> u16 {
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    let socket = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("a port");
    let port = socket.local_addr().expect("an address").port();
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = socket.accept().await {
            let peer = peer.clone();
            tokio::spawn(async move {
                let mut request = Vec::new();
                let mut chunk = [0u8; 4096];
                while !request.windows(4).any(|window| window == b"\r\n\r\n") {
                    match stream.read(&mut chunk).await {
                        Ok(0) | Err(_) => return,
                        Ok(read) => request.extend_from_slice(&chunk[..read]),
                    }
                }
                let text = String::from_utf8_lossy(&request).into_owned();
                let path = text
                    .split_whitespace()
                    .nth(1)
                    .unwrap_or_default()
                    .to_owned();
                let status = if path == format!("/internal/route/{SID}") {
                    "200 OK"
                } else {
                    "404 Not Found"
                };
                let upstream = peer.lock().expect("the peer").clone();
                let head = format!(
                    "HTTP/1.1 {status}\r\nX-Upstream-Peer: {upstream}\r\nContent-Length: 0\r\n\r\n"
                );
                let _ = stream.write_all(head.as_bytes()).await;
            });
        }
    });
    port
}

/// Caddy on the node's own Caddyfile, bound to loopback, with a stand-in API answering its
/// sub-requests: its session and peer ports, and the peer pair.
struct Proxy {
    _caddy: Started,
    session: u16,
    peer: u16,
    certificates: Certificates,
    state: tempfile::TempDir,
    route: Arc<Mutex<String>>,
}

impl Proxy {
    fn trust(&self) -> PathBuf {
        certificates::paths(self.state.path()).2
    }
}

/// The session site's own certificate and key, as a deployment's are not the peer ones, the
/// certificate added to the `trust` bundle.
fn session_certificate(state: &Path, trust: &Path) -> (PathBuf, PathBuf) {
    let pair = rcgen::KeyPair::generate_for(&rcgen::PKCS_ECDSA_P384_SHA384).expect("a key");
    let pem = rcgen::CertificateParams::new(vec![PEER_NAME.to_owned()])
        .expect("parameters")
        .self_signed(&pair)
        .expect("a certificate")
        .pem();
    let (cert, key) = (
        state.join("session_cert.pem"),
        state.join("session_key.pem"),
    );
    std::fs::write(&cert, &pem).expect("written");
    std::fs::write(&key, pair.serialize_pem()).expect("written");
    let mut bundle = std::fs::read_to_string(trust).expect("the trust bundle");
    bundle.push_str(&pem);
    std::fs::write(trust, bundle).expect("written");
    (cert, key)
}

async fn proxy(caddy: &Path) -> Proxy {
    let state = tempfile::tempdir().expect("a directory");
    let certificates = Certificates::init(state.path());
    let (cert, key, trust) = certificates::paths(state.path());
    let (served_cert, served_key) = session_certificate(state.path(), &trust);
    let route = Arc::new(Mutex::new(String::new()));
    let api = route_api(route.clone()).await;
    let (session, peer) = (free_port(), free_port());
    let mut config = crate::server::CADDYFILE_TEMPLATE.to_owned();
    let path = |path: &Path| path.to_string_lossy().into_owned();
    for (placeholder, value) in [
        ("{{API_PORT}}", api.to_string()),
        ("{{SESSION_PORT}}", session.to_string()),
        ("{{PEER_PORT}}", peer.to_string()),
        ("{{PEER_PQ_TLS}}", certificates.pq_tls_line()),
        ("{{PROXY_CERT_PATH}}", path(&served_cert)),
        ("{{PROXY_KEY_PATH}}", path(&served_key)),
        ("{{PEER_CERT_PATH}}", path(&cert)),
        ("{{PEER_KEY_PATH}}", path(&key)),
        ("{{PEER_TRUST_PATH}}", path(&trust)),
        ("{{PROXY_SECRET}}", "proxy-secret".to_owned()),
        // Loopback alone, and no admin endpoint to share with another Caddy on the host.
        (
            "{{TRUSTED_PROXIES}}",
            "        admin off\n        default_bind 127.0.0.1\n        servers {\n                protocols h1 h2\n        }".to_owned(),
        ),
        ("{{HTTP_SITE}}", String::new()),
        (
            "{{SESSION_HOST_ROUTES}}",
            crate::server::session_host_routes(Some("sessions.example.com")),
        ),
    ] {
        config = config.replace(placeholder, &value);
    }
    assert!(!config.contains("{{"), "every placeholder is filled");
    let file = state.path().join("Caddyfile");
    tokio::task::spawn_blocking({
        let file = file.clone();
        move || std::fs::write(file, config)
    })
    .await
    .expect("ran")
    .expect("written");
    let home = state.path().join("caddy-home");
    let caddy = started(
        Command::new(caddy)
            .arg("run")
            .arg("--config")
            .arg(&file)
            .args(["--adapter", "caddyfile"])
            .env("HOME", &home)
            .env("XDG_CONFIG_HOME", &home)
            .env("XDG_DATA_HOME", &home),
        &[session, peer],
    );
    Proxy {
        _caddy: caddy,
        session,
        peer,
        certificates,
        state,
        route,
    }
}

/// `openssl`, and Caddy too where `caddy` is set, or why not.
fn tools(caddy: bool) -> Option<(PathBuf, Option<PathBuf>)> {
    let openssl = openssl();
    if !require(openssl.is_some(), "no openssl 3.5 or later on PATH") {
        return None;
    }
    let found = on_path("caddy");
    if caddy && !require(found.is_some(), "no caddy on PATH") {
        return None;
    }
    Some((openssl?, found))
}

#[tokio::test]
async fn the_peer_client_settles_on_the_hybrid_group_and_takes_a_classical_one() {
    let Some((openssl, _)) = tools(false) else {
        return;
    };
    let state = tempfile::tempdir().expect("a directory");
    let own = Certificates::init(state.path());
    let (cert, key, _) = certificates::paths(state.path());
    for (groups, shared) in [(HYBRID, HYBRID), ("X25519", "x25519")] {
        let (_server, port) = s_server(&openssl, &cert, &key, groups);
        let (status, page) = fetch(&Client::new(&own.own()), port, "/").await;
        assert_eq!(status, StatusCode::OK, "{groups}");
        assert!(
            page.contains(&format!("Shared groups: {shared}\n")),
            "{page}"
        );
        assert!(page.contains("Protocol  : TLSv1.3"), "{page}");
    }
}

#[tokio::test]
async fn the_listeners_settle_on_the_hybrid_group_and_still_take_classical_clients() {
    let Some((openssl, Some(caddy))) = tools(true) else {
        return;
    };
    let proxy = proxy(&caddy).await;
    for port in [proxy.session, proxy.peer] {
        let settled = |options: &[&str]| s_client(&openssl, port, options);
        let tls13 = |group: &str| Some(("TLSv1.3".to_owned(), group.to_owned()));
        assert_eq!(settled(&["-groups", HYBRID]), tls13(HYBRID));
        // A client that offers every group it has, as browsers do, gets the hybrid too.
        assert_eq!(settled(&[]), tls13(HYBRID));
        assert_eq!(settled(&["-groups", "X25519"]), tls13("X25519"));
        assert_eq!(settled(&["-groups", "P-256"]), tls13("prime256v1"));
        assert_eq!(
            settled(&["-tls1_2"]),
            Some(("TLSv1.2".to_owned(), "X25519".to_owned()))
        );
    }
}

#[tokio::test]
async fn the_proxy_reaches_the_node_of_a_session_over_the_hybrid_group() {
    let Some((openssl, Some(caddy))) = tools(true) else {
        return;
    };
    let proxy = proxy(&caddy).await;
    let (cert, key, _) = certificates::paths(proxy.state.path());
    // The other node, as its peer listener would be were it to offer the hybrid group alone.
    let (_peer, port) = s_server(&openssl, &cert, &key, HYBRID);
    *proxy.route.lock().expect("the route") = format!("127.0.0.1:{port}");
    let trusted = std::fs::read_to_string(proxy.trust()).expect("the trust bundle");
    let (status, page) = fetch(
        &Client::new(&trusted),
        proxy.session,
        &format!("/room/{SID}/"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{page}");
    assert!(
        page.contains(&format!("Shared groups: {HYBRID}\n")),
        "{page}"
    );
}

#[tokio::test]
async fn a_sessions_origin_passes_the_ui_files_on_and_nothing_else_of_the_api() {
    let found = on_path("caddy");
    if !require(found.is_some(), "no caddy on PATH") {
        return;
    }
    let proxy = proxy(&found.expect("just seen")).await;
    // The stand-in API answers every request with this header, and the proxy none.
    "1.2.3.4:5".clone_into(&mut proxy.route.lock().expect("the route"));
    let trusted = std::fs::read_to_string(proxy.trust()).expect("the trust bundle");
    let client = Client::new(&trusted);
    for host in [format!("{SID}.example.com"), "sessions.example.com".into()] {
        for (path, reached) in [
            ("/ui/room/room.js", true),
            ("/api/ui/version", false),
            ("/api/auth/login", false),
            ("/internal/route/x", false),
            ("/peer/x", false),
            ("/companion/api/ui/version", false),
            ("/companion/ui/room/room.js", false),
            ("/companion/ui/../api/ui/version", false),
            ("/ui/../api/ui/version", false),
            ("/ui/%2e%2e/api/ui/version", false),
            ("/ui/..%2fapi/ui/version", false),
            ("/ui//../../api/ui/version", false),
            ("//api/ui/version", false),
            ("//ui/../internal/route/x", false),
        ] {
            let request = hyper::Request::get(format!("https://127.0.0.1:{}{path}", proxy.session))
                .header("host", &host)
                .body(body(Vec::new()))
                .expect("a request");
            let answer = client.pool.request(request).await.expect("an answer");
            assert_eq!(
                (
                    answer.status(),
                    answer.headers().contains_key("x-upstream-peer")
                ),
                (StatusCode::NOT_FOUND, reached),
                "{host}{path}"
            );
        }
    }
}

#[test]
fn caddy_loads_an_ml_dsa_key_where_it_is_built_with_go_1_27() {
    let expected = std::env::var("SEALSKIN_EXPECT_PQ_CERT").unwrap_or_default();
    if !require(
        matches!(expected.as_str(), "0" | "1"),
        "SEALSKIN_EXPECT_PQ_CERT names no expectation",
    ) || !require(on_path("caddy").is_some(), "no caddy on PATH")
    {
        return;
    }
    let state = tempfile::tempdir().expect("a directory");
    let certificates = Certificates::init(state.path());
    assert_eq!(!certificates.pq_tls_line().is_empty(), expected == "1");
}

#[tokio::test]
async fn the_peer_listener_serves_ml_dsa_to_clients_that_offer_it_and_ecdsa_to_the_rest() {
    let Some((openssl, Some(caddy))) = tools(true) else {
        return;
    };
    let proxy = proxy(&caddy).await;
    let ecdsa = "ecdsa_secp384r1_sha384";
    let trust = proxy.trust();
    assert_eq!(
        signature(&openssl, proxy.peer, &trust, &["-sigalgs", ecdsa]).as_deref(),
        Some(ecdsa)
    );
    let served = if proxy.certificates.pq_tls_line().is_empty() {
        ecdsa
    } else {
        "mldsa65"
    };
    assert_eq!(
        signature(&openssl, proxy.peer, &trust, &[]).as_deref(),
        Some(served)
    );
}

#[tokio::test]
async fn the_peer_client_trusts_the_certificate_the_listener_serves() {
    let Some((_, Some(caddy))) = tools(true) else {
        return;
    };
    let proxy = proxy(&caddy).await;
    let (status, _) = fetch(
        &Client::new(&proxy.certificates.trusted()),
        proxy.peer,
        "/internal/x",
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}
