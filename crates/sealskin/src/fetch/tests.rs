// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Fetching: the cases of the Python server's `test_netguard.py` and `test_registries.py`'s netrc
//! case, `is_public` against Python's own over the edges of every range its tables name, and the
//! node's own fetch against a listener of the test's.

use super::*;
use std::sync::Mutex;

/// A server on the loopback address whose answers go on far past any limit: its port, and the most
/// a connection took of one. They end all the same, for a client that reads on.
pub(crate) async fn endless() -> (u16, Arc<std::sync::atomic::AtomicUsize>) {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    let socket = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("a port");
    let port = socket.local_addr().expect("an address").port();
    let most = Arc::new(AtomicUsize::new(0));
    let noted = most.clone();
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = socket.accept().await {
            let noted = noted.clone();
            tokio::spawn(async move {
                let _ = stream.read(&mut [0; 4096]).await;
                let _ = stream.write_all(b"HTTP/1.1 200 OK\r\n\r\n").await;
                let piece = vec![b' '; 1 << 18];
                let mut sent = 0;
                while sent < 512 << 20 && stream.write_all(&piece).await.is_ok() {
                    sent += piece.len();
                    noted.fetch_max(sent, Ordering::Relaxed);
                }
            });
        }
    });
    (port, most)
}

/// What the sockets between the two may hold of an answer nobody reads any more.
pub(crate) const UNREAD: usize = 32 << 20;

#[tokio::test]
async fn an_answer_no_caller_bounds_is_bounded_all_the_same() {
    let (port, most) = endless().await;
    let url = format!("http://127.0.0.1:{port}/");
    let long = Duration::from_secs(60);
    let refused = get(&url, true, long, "", &[], None)
        .await
        .map(drop)
        .expect_err("too long");
    assert!(too_long(&refused), "{refused}");
    let refused = post_form(&url, &[], String::new(), long)
        .await
        .map(drop)
        .expect_err("too long");
    assert!(too_long(&refused), "{refused}");
    use crate::registries::distribution;
    let refused = distribution::ask(
        &distribution::pool(long),
        &hyper::Method::GET,
        &url,
        &[],
        long,
    )
    .await
    .map(drop)
    .expect_err("too long");
    assert!(too_long(&refused), "{refused}");
    let taken = most.load(std::sync::atomic::Ordering::Relaxed);
    assert!(taken < MOST + UNREAD, "{taken} bytes were taken");
}

/// A listener on the loopback address answering each path from `routes` (status, type, body),
/// 404 otherwise, and noting every request's path and `Authorization`.
pub(crate) async fn listener(
    routes: Vec<(&'static str, u16, &'static str, Vec<u8>)>,
) -> (u16, Arc<Mutex<Vec<(String, Option<String>)>>>) {
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    let socket = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("a port");
    let port = socket.local_addr().expect("an address").port();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let noted = seen.clone();
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = socket.accept().await {
            let mut request = Vec::new();
            let mut chunk = [0u8; 4096];
            while !request.windows(4).any(|window| window == b"\r\n\r\n") {
                match stream.read(&mut chunk).await {
                    Ok(0) | Err(_) => break,
                    Ok(read) => request.extend_from_slice(&chunk[..read]),
                }
            }
            let text = String::from_utf8_lossy(&request).into_owned();
            let path = text
                .split_whitespace()
                .nth(1)
                .unwrap_or_default()
                .to_owned();
            let authorization = text
                .lines()
                .find_map(|line| {
                    line.strip_prefix("authorization: ")
                        .or_else(|| line.strip_prefix("Authorization: "))
                })
                .map(str::to_owned);
            noted
                .lock()
                .expect("the notes")
                .push((path.clone(), authorization));
            let (status, kind, body) = routes
                .iter()
                .find(|(route, _, _, _)| *route == path.split('?').next().unwrap_or_default())
                .map_or(
                    (404, "text/plain", b"no".to_vec()),
                    |(_, status, kind, body)| (*status, *kind, body.clone()),
                );
            let location = if matches!(status, 302 | 307 | 308) {
                String::from_utf8_lossy(&body).replace("{port}", &port.to_string())
            } else {
                String::new()
            };
            let head = format!(
                "HTTP/1.1 {status} X\r\ncontent-type: {kind}\r\ncontent-length: {}\r\nlocation: {location}\r\nconnection: close\r\n\r\n",
                body.len()
            );
            let _ = stream.write_all(head.as_bytes()).await;
            let _ = stream.write_all(&body).await;
        }
    });
    (port, seen)
}

/// Host names a test gives addresses.
static NAMES: Mutex<Vec<(&str, Vec<IpAddr>)>> = Mutex::new(Vec::new());
/// Checked addresses a test reaches elsewhere, and every address dialed.
struct Routes {
    to: Vec<(IpAddr, IpAddr)>,
    dialed: Vec<IpAddr>,
}

static ROUTES: Mutex<Routes> = Mutex::new(Routes {
    to: Vec::new(),
    dialed: Vec::new(),
});

pub(super) fn named(host: &str) -> Option<Vec<IpAddr>> {
    NAMES
        .lock()
        .expect("the names")
        .iter()
        .find(|(name, _)| *name == host)
        .map(|(_, addresses)| addresses.clone())
}

pub(super) fn routed(address: IpAddr) -> Option<IpAddr> {
    let mut routes = ROUTES.lock().expect("the routes");
    routes.dialed.push(address);
    routes
        .to
        .iter()
        .find(|(checked, _)| *checked == address)
        .map(|(_, to)| *to)
}

/// The stand-in table of `test_netguard.py`: a public host reached on the loopback address.
fn names() {
    let public: IpAddr = "93.184.216.34".parse().expect("an address");
    let mut names = NAMES.lock().expect("the names");
    if names.is_empty() {
        names.extend([
            ("public.netguard.test", vec![public]),
            (
                "inside.netguard.test",
                vec!["10.0.0.5".parse().expect("an address")],
            ),
            (
                "mixed.netguard.test",
                vec![public, "127.0.0.1".parse().expect("an address")],
            ),
            ("unknown.netguard.test", Vec::new()),
        ]);
        ROUTES
            .lock()
            .expect("the routes")
            .to
            .push((public, "127.0.0.1".parse().expect("an address")));
    }
}

#[tokio::test]
async fn a_public_host_is_fetched_at_the_address_that_was_checked() {
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    names();
    let socket = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("a port");
    let port = socket.local_addr().expect("an address").port();
    let served = tokio::spawn(async move {
        let (mut stream, _) = socket.accept().await.expect("a connection");
        let mut request = Vec::new();
        let mut chunk = [0u8; 4096];
        while !request.windows(4).any(|window| window == b"\r\n\r\n") {
            match stream.read(&mut chunk).await {
                Ok(0) | Err(_) => break,
                Ok(read) => request.extend_from_slice(&chunk[..read]),
            }
        }
        let _ = stream
            .write_all(b"HTTP/1.1 200 OK\r\ncontent-type: text/plain; charset=utf-8\r\ncontent-length: 5\r\nconnection: close\r\n\r\nhello")
            .await;
        String::from_utf8_lossy(&request).into_owned()
    });
    let fetched = public(
        &format!("http://public.netguard.test:{port}/feed"),
        1000,
        Duration::from_secs(5),
    )
    .await
    .expect("fetched");
    assert_eq!(
        (
            fetched.status,
            fetched.body.as_slice(),
            fetched.media_type().as_str()
        ),
        (200, b"hello".as_slice(), "text/plain")
    );
    let head = served.await.expect("a request").to_lowercase();
    assert!(
        head.contains(&format!("\r\nhost: public.netguard.test:{port}\r\n")),
        "{head}"
    );
    assert!(
        ROUTES
            .lock()
            .expect("the routes")
            .dialed
            .contains(&"93.184.216.34".parse().expect("an address")),
        "connected at the address checked"
    );
}

#[tokio::test]
async fn a_host_with_an_inside_address_is_refused_at_any_hop() {
    names();
    let (port, seen) = listener(vec![
        ("/", 200, "text/plain", b"hello".to_vec()),
        (
            "/hop",
            302,
            "text/plain",
            b"http://inside.netguard.test:{port}/secret".to_vec(),
        ),
        ("/secret", 200, "text/plain", b"secret".to_vec()),
    ])
    .await;
    for url in [
        "http://inside.netguard.test",
        "http://mixed.netguard.test",
        "http://unknown.netguard.test",
        "http://public.netguard.test",
    ] {
        let path = if url.contains("public") { "hop" } else { "" };
        let refused = public(
            &format!("{url}:{port}/{path}"),
            1000,
            Duration::from_secs(5),
        )
        .await
        .expect_err("refused");
        assert!(
            refused.0.contains("public internet"),
            "{url}: {}",
            refused.0
        );
    }
    assert!(
        !seen
            .lock()
            .expect("the notes")
            .iter()
            .any(|(path, _)| path == "/secret")
    );
}

#[test]
fn addresses_off_the_public_internet_are_not_public() {
    for address in [
        "127.0.0.1",
        "10.1.2.3",
        "192.168.1.1",
        "172.16.0.9",
        "169.254.169.254",
        "100.64.0.1",
        "0.0.0.0",
        "224.0.1.1",
        "::1",
        "fe80::1",
        "fd00::1",
        "::ffff:10.0.0.1",
    ] {
        assert!(
            !is_public(address.parse().expect("an address")),
            "{address}"
        );
    }
    for address in ["93.184.216.34", "1.1.1.1", "2606:4700:4700::1111"] {
        assert!(is_public(address.parse().expect("an address")), "{address}");
    }
}

/// The first and last address of every range Python's `ipaddress` tables and the Python server's
/// `netguard` named, and the ones beside them, judged as `netguard.is_public` judged them
/// (recorded in the docker-sealskin image, Python 3.14.10).
#[test]
fn addresses_are_judged_as_python_judged_them() {
    let judged: serde_json::Map<String, serde_json::Value> =
        serde_json::from_str(include_str!("../../tests/fixtures/fetch/is_public.json"))
            .expect("JSON");
    assert!(judged.len() > 200, "{}", judged.len());
    for (address, public) in judged {
        let parsed: IpAddr = address.parse().expect("an address");
        assert_eq!(
            is_public(parsed),
            public.as_bool().expect("a switch"),
            "{address}"
        );
    }
}

#[test]
fn netrc_signs_its_hosts_in_and_no_other() {
    let directory = tempfile::tempdir().expect("a directory");
    let path = directory.path().join("netrc");
    std::fs::write(&path, "machine git.example login bob password s3cret\n").expect("written");
    let path = path.to_str().expect("a path");
    let basic = format!(
        "Basic {}",
        base64::engine::general_purpose::STANDARD.encode("bob:s3cret")
    );
    assert_eq!(netrc_authorization(path, "git.example"), Some(basic));
    assert_eq!(netrc_authorization(path, "raw.githubusercontent.com"), None);
    std::fs::write(
        path,
        "machine a login x password y\ndefault login any password other\n",
    )
    .expect("written");
    let other = format!(
        "Basic {}",
        base64::engine::general_purpose::STANDARD.encode("any:other")
    );
    assert_eq!(netrc_authorization(path, "elsewhere"), Some(other));
    assert_eq!(netrc_authorization("/nonexistent", "git.example"), None);
}

#[tokio::test]
async fn only_plain_web_addresses_are_fetched() {
    for url in [
        "file:///etc/passwd",
        "ftp://public.example/",
        "http://user:pw@public.example/",
        "gopher://public.example/",
    ] {
        assert!(
            public(url, 1000, Duration::from_secs(5)).await.is_err(),
            "{url}"
        );
    }
    for url in ["file:///etc/passwd", "ftp://public.example/"] {
        assert!(
            get(url, true, Duration::from_secs(5), "/nonexistent", &[], None)
                .await
                .is_err(),
            "{url}"
        );
    }
}

#[tokio::test]
async fn a_host_with_an_inside_address_is_refused_before_it_is_asked() {
    let (port, seen) = listener(vec![("/", 200, "text/plain", b"hello".to_vec())]).await;
    for url in [
        format!("http://127.0.0.1:{port}/"),
        format!("http://localhost:{port}/"),
    ] {
        let refused = public(&url, 1000, Duration::from_secs(5))
            .await
            .expect_err("refused");
        assert!(refused.0.contains("public internet"), "{}", refused.0);
    }
    assert!(seen.lock().expect("the notes").is_empty());
}

#[tokio::test]
async fn the_nodes_own_address_may_be_inside_and_a_long_answer_is_refused() {
    let directory = tempfile::tempdir().expect("a directory");
    let netrc = directory.path().join("netrc");
    std::fs::write(&netrc, "machine 127.0.0.1 login bob password s3cret\n").expect("written");
    let netrc = netrc.to_str().expect("a path");
    let (port, seen) = listener(vec![
        (
            "/status",
            200,
            "text/plain; charset=utf-8",
            b"hello".to_vec(),
        ),
        ("/big", 200, "text/plain", vec![b'x'; 5000]),
        ("/hop", 302, "text/plain", b"/status".to_vec()),
    ])
    .await;
    let other = format!("http://localhost:{port}/status");
    let answer = get(
        &format!("http://127.0.0.1:{port}/hop"),
        true,
        Duration::from_secs(5),
        netrc,
        &[],
        None,
    )
    .await
    .expect("fetched");
    assert_eq!(
        (
            answer.status,
            answer.body.as_slice(),
            answer.media_type().as_str()
        ),
        (200, b"hello".as_slice(), "text/plain")
    );
    let big = get(
        &format!("http://127.0.0.1:{port}/big"),
        true,
        Duration::from_secs(5),
        netrc,
        &[],
        Some(1000),
    )
    .await;
    assert!(big.is_err());
    let unfollowed = get(
        &format!("http://127.0.0.1:{port}/hop"),
        false,
        Duration::from_secs(5),
        netrc,
        &[],
        None,
    )
    .await
    .expect("fetched");
    assert_eq!(unfollowed.status, 302);
    let missing = get(
        &format!("http://127.0.0.1:{port}/none"),
        true,
        Duration::from_secs(5),
        netrc,
        &[],
        None,
    )
    .await
    .expect("fetched");
    assert!(
        missing
            .error_for_status()
            .expect_err("a 404")
            .starts_with("Client error '404 Not Found' for url")
    );
    let notes = seen.lock().expect("the notes").clone();
    assert!(
        notes.iter().all(|(_, authorization)| authorization
            .as_deref()
            .is_some_and(|value| value.starts_with("Basic "))),
        "{notes:?}"
    );
    // A redirect to another host carries the credential no further.
    let (hop_port, hop_seen) =
        listener(vec![("/away", 302, "text/plain", other.into_bytes())]).await;
    let away = get(
        &format!("http://127.0.0.1:{hop_port}/away"),
        true,
        Duration::from_secs(5),
        netrc,
        &[],
        None,
    )
    .await
    .expect("fetched");
    assert_eq!(away.status, 200);
    assert!(hop_seen.lock().expect("the notes")[0].1.is_some());
    let last = seen
        .lock()
        .expect("the notes")
        .last()
        .cloned()
        .expect("a request");
    assert_eq!(last, ("/status".to_owned(), None));
}

#[tokio::test]
async fn a_typed_address_keeps_its_headers_on_its_host_and_drops_them_off_it() {
    let (port, seen) = listener(vec![
        ("/same", 302, "text/plain", b"/end".to_vec()),
        (
            "/away",
            302,
            "text/plain",
            b"http://localhost:{port}/end".to_vec(),
        ),
        ("/end", 200, "text/plain", b"done".to_vec()),
    ])
    .await;
    let options = Typed {
        method: "POST".into(),
        headers: vec![("Authorization".into(), "Bearer s3cret".into())],
        body: Some("{}".into()),
        ..Typed::get(false, 1000, Duration::from_secs(5))
    };
    for path in ["same", "away"] {
        let fetched = typed(&format!("http://127.0.0.1:{port}/{path}"), options.clone())
            .await
            .expect("fetched");
        assert_eq!(
            (fetched.status, fetched.body.as_slice()),
            (200, b"done".as_slice())
        );
        assert_eq!(fetched.media_type, "text/plain");
    }
    let bearer = Some("Bearer s3cret".to_owned());
    assert_eq!(
        *seen.lock().expect("the notes"),
        [
            ("/same".to_owned(), bearer.clone()),
            ("/end".to_owned(), bearer.clone()),
            ("/away".to_owned(), bearer),
            ("/end".to_owned(), None),
        ]
    );
    let refused = typed(
        &format!("http://127.0.0.1:{port}/away"),
        Typed::get(true, 1000, Duration::from_secs(5)),
    )
    .await
    .expect_err("an inside host");
    assert_eq!(
        refused.0,
        "127.0.0.1 does not resolve to an address of the public internet."
    );
    let missing = typed(
        "http://127.0.0.1:1/",
        Typed::get(false, 1000, Duration::from_secs(5)),
    )
    .await
    .expect_err("no listener");
    assert_eq!(missing.0, "The address could not be fetched: ConnectError.");
}

#[test]
fn the_hybrid_post_quantum_group_is_offered_first() {
    let provider = rustls::crypto::aws_lc_rs::default_provider();
    assert_eq!(
        provider.kx_groups.first().map(|group| group.name()),
        Some(rustls::NamedGroup::X25519MLKEM768)
    );
}

/// A store on the public internet over TLS, and a public host through the pinned resolver: the
/// system's roots, SNI, and a handshake. Run by hand: it reaches the internet.
#[tokio::test]
#[ignore = "reaches the internet"]
async fn https_is_fetched_from_the_internet() {
    let store = get(
        "https://raw.githubusercontent.com/linuxserver/sealskin-apps/refs/heads/master/apps.yml",
        true,
        Duration::from_secs(30),
        "/nonexistent",
        &[],
        None,
    )
    .await
    .expect("the store");
    assert_eq!(store.status, 200);
    assert!(
        store.text().contains("apps"),
        "{}",
        store.text().chars().take(200).collect::<String>()
    );
    let page = public(
        "https://www.example.com/",
        2_000_000,
        Duration::from_secs(30),
    )
    .await
    .expect("a public page");
    assert_eq!(page.status, 200);
}

#[tokio::test]
async fn an_address_that_does_not_parse_keeps_its_query_out_of_the_error() {
    let refused = get(
        "http://10.0.0.1:null/s/api/screenshot?token=held",
        false,
        Duration::from_secs(1),
        "",
        &[],
        None,
    )
    .await
    .expect_err("no port");
    assert!(!refused.contains("held"), "{refused}");
}

/// What an httpx 0.29 client sends each address through under each environment, recorded with
/// the Python server's dependencies (`get_environment_proxies`, its mounts and their order).
#[test]
fn the_environment_routes_a_fetch_as_httpx_does() {
    type Case<'a> = (&'a [(&'a str, &'a str)], &'a str, &'a str);
    let cases: &[Case] = &[
        (
            &[("HTTPS_PROXY", "http://proxy:3128")],
            "https://example.com/x",
            "http://proxy:3128",
        ),
        (
            &[("HTTPS_PROXY", "http://proxy:3128")],
            "http://example.com/x",
            "direct",
        ),
        (
            &[("HTTP_PROXY", "proxy:3128")],
            "http://example.com/x",
            "http://proxy:3128",
        ),
        (
            &[("ALL_PROXY", "http://u%40x:p%3Aw@proxy:3128")],
            "https://example.com/",
            "http://proxy:3128 Basic dUB4OnA6dw==",
        ),
        (
            &[
                ("https_proxy", "http://low:1"),
                ("HTTPS_PROXY", "http://up:2"),
            ],
            "https://example.com/",
            "http://low:1",
        ),
        (
            &[("https_proxy", ""), ("HTTPS_PROXY", "http://up:2")],
            "https://example.com/",
            "direct",
        ),
        (
            &[("HTTP_PROXY", "http://p:1"), ("REQUEST_METHOD", "GET")],
            "http://example.com/",
            "direct",
        ),
        (
            &[("ALL_PROXY", "http://p:1"), ("NO_PROXY", "example.com")],
            "https://example.com/",
            "direct",
        ),
        (
            &[("ALL_PROXY", "http://p:1"), ("NO_PROXY", "example.com")],
            "https://www.example.com/",
            "direct",
        ),
        (
            &[("ALL_PROXY", "http://p:1"), ("NO_PROXY", "example.com")],
            "https://wwwexample.com/",
            "http://p:1",
        ),
        (
            &[("ALL_PROXY", "http://p:1"), ("NO_PROXY", ".example.com")],
            "https://example.com/",
            "http://p:1",
        ),
        (
            &[("ALL_PROXY", "http://p:1"), ("NO_PROXY", ".example.com")],
            "https://a.example.com/",
            "direct",
        ),
        (
            &[
                ("ALL_PROXY", "http://p:1"),
                ("NO_PROXY", "10.0.0.5, localhost"),
            ],
            "http://10.0.0.5:8080/",
            "direct",
        ),
        (
            &[("ALL_PROXY", "http://p:1"), ("NO_PROXY", "10.0.0.0/8")],
            "http://10.1.2.3/",
            "http://p:1",
        ),
        (
            &[("ALL_PROXY", "http://p:1"), ("NO_PROXY", "::1")],
            "http://[::1]:9/",
            "direct",
        ),
        (
            &[("ALL_PROXY", "http://p:1"), ("NO_PROXY", "LOCALHOST")],
            "http://localhost/",
            "direct",
        ),
        (
            &[("ALL_PROXY", "http://p:1"), ("NO_PROXY", "*")],
            "https://example.com/",
            "direct",
        ),
        (
            &[
                ("ALL_PROXY", "http://p:1"),
                ("NO_PROXY", "example.com:8443"),
            ],
            "https://example.com:8443/",
            "direct",
        ),
        (
            &[
                ("ALL_PROXY", "http://p:1"),
                ("NO_PROXY", "example.com:8443"),
            ],
            "https://example.com/",
            "http://p:1",
        ),
        (
            &[
                ("ALL_PROXY", "http://p:1"),
                ("NO_PROXY", "https://example.com"),
            ],
            "http://example.com/",
            "http://p:1",
        ),
        (
            &[
                ("ALL_PROXY", "http://p:1"),
                ("NO_PROXY", "https://example.com"),
            ],
            "https://example.com/",
            "direct",
        ),
        (
            &[("ALL_PROXY", "http://a:1"), ("HTTPS_PROXY", "http://b:2")],
            "https://example.com/",
            "http://b:2",
        ),
        (
            &[("ALL_PROXY", "http://a:1"), ("HTTPS_PROXY", "http://b:2")],
            "http://example.com/",
            "http://a:1",
        ),
        (
            &[("HTTPS_PROXY", "https://secure:8443")],
            "https://example.com/",
            "https://secure:8443",
        ),
        (
            &[("ALL_PROXY", "socks5://s:1080")],
            "https://example.com/",
            "error: Using SOCKS proxy, but the 'socksio' package is not installed. Make sure to install httpx using `pip install httpx[socks]`.",
        ),
        (
            &[("ALL_PROXY", "ftp://f:21")],
            "https://example.com/",
            "error: Unknown scheme for proxy URL URL('ftp://f')",
        ),
        (&[], "https://example.com/", "direct"),
    ];
    for (environment, url, expected) in cases {
        let environment: Vec<(String, String)> = environment
            .iter()
            .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
            .collect();
        let found = match route_in(&environment, &url::Url::parse(url).expect("an address")) {
            Ok(Route::Direct) => "direct".to_owned(),
            Ok(Route::Proxy(proxy, credential)) => {
                let mut shown = format!(
                    "{}://{}:{}",
                    proxy.scheme_str().unwrap_or_default(),
                    proxy.host().unwrap_or_default(),
                    proxy.port_u16().unwrap_or_default()
                );
                if let Some(credential) = credential {
                    shown.push(' ');
                    shown.push_str(credential.to_str().expect("text"));
                }
                shown
            }
            Err(error) => format!("error: {error}"),
        };
        assert_eq!(&found, expected, "{environment:?} {url}");
    }
}

/// What a proxy on loopback is first sent for `url` through it, pinned to `pinned`.
async fn proxy_sees(url: &str, pinned: Option<IpAddr>) -> String {
    use tokio::io::AsyncReadExt as _;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("a port");
    let proxy: hyper::Uri = format!("http://{}", listener.local_addr().expect("an address"))
        .parse()
        .expect("a proxy");
    let seen = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.expect("a connection");
        let mut head = Vec::new();
        let mut byte = [0u8; 1];
        while !head.ends_with(b"\r\n\r\n") && stream.read(&mut byte).await.unwrap_or(0) == 1 {
            head.push(byte[0]);
        }
        String::from_utf8_lossy(&head).to_lowercase()
    });
    let request = hyper::Request::get(url)
        .body(Empty::<Bytes>::new())
        .expect("a request");
    let direct = connector(hyper_util::client::legacy::connect::dns::GaiResolver::new());
    let _ = tokio::time::timeout(
        Duration::from_secs(2),
        send_routed(direct, Route::Proxy(proxy, None), request, pinned),
    )
    .await;
    seen.await.expect("the head")
}

#[tokio::test]
async fn a_checked_address_is_what_the_proxy_is_asked_for() {
    let pinned = Some(IpAddr::V4(Ipv4Addr::new(93, 184, 215, 14)));
    let tunnel = proxy_sees("https://feed.example/x", pinned).await;
    assert!(
        tunnel.starts_with("connect 93.184.215.14:443 http/1.1"),
        "{tunnel}"
    );
    let forward = proxy_sees("http://feed.example:8080/x?a=1", pinned).await;
    assert!(
        forward.starts_with("get http://93.184.215.14:8080/x?a=1 http/1.1"),
        "{forward}"
    );
    assert!(forward.contains("host: feed.example:8080"), "{forward}");
    let named = proxy_sees("https://feed.example/x", None).await;
    assert!(
        named.starts_with("connect feed.example:443 http/1.1"),
        "{named}"
    );
}

/// What Python's `netrc.netrc` makes of each text (recorded with the server's venv): its hosts,
/// a later entry of a name over an earlier, or the `NetrcParseError`.
#[test]
fn a_netrc_file_is_read_as_python_reads_it() {
    let cases: &[(&str, &str)] = &[
        ("machine a.example login u password p\n", "a.example=u:p"),
        (
            "machine a.example\n  login u\n  password p\ndefault login d password q\n",
            "a.example=u:p; default=d:q",
        ),
        (
            "machine a.example login u password p\nmachine a.example login v password w\n",
            "a.example=v:w",
        ),
        (
            "machine \"quoted host\" login \"u v\" password p\\ q\n",
            "quoted host=u v:p q",
        ),
        (
            "# a comment\nmachine a.example login u password p\n",
            "a.example=u:p",
        ),
        (
            "#comment words\nmachine a.example login u password p\n",
            "error: bad toplevel token 'words'",
        ),
        (
            "machine a.example login u # trailing\n password p\n",
            "a.example=u:p",
        ),
        (
            "machine a.example login u password p\nmacdef init\ncd /\n\nmachine b.example login b password c\n",
            "a.example=u:p; b.example=b:c",
        ),
        (
            "macdef init\ncd /\n",
            "error: Macro definition missing null line terminator.",
        ),
        (
            "machine a.example login u password p\nport 21\n",
            "error: bad follower token 'port'",
        ),
        (
            "machine a.example login u account x password p\n",
            "a.example=u:p",
        ),
        ("machine\n", "error: missing 'machine' name"),
        ("login u password p\n", "error: bad toplevel token 'login'"),
        (
            "machine a.example login u passwd p\n",
            "error: bad follower token 'passwd'",
        ),
        ("machine default login m password n\n", "default=m:n"),
        ("", ""),
    ];
    for (text, expected) in cases {
        let found = match netrc_entries(text) {
            Ok(entries) => {
                let hosts: std::collections::BTreeMap<String, (String, String)> =
                    entries.into_iter().collect();
                hosts
                    .iter()
                    .map(|(name, (login, password))| format!("{name}={login}:{password}"))
                    .collect::<Vec<_>>()
                    .join("; ")
            }
            Err(error) => format!("error: {error}"),
        };
        assert_eq!(&found, expected, "{text:?}");
    }
}

/// What requests 2 (docker-py's client) sends each address through under each environment,
/// recorded with the Python server's dependencies (`get_environ_proxies`, then the scheme's proxy
/// or `all`'s).
#[test]
fn the_engine_s_address_is_routed_as_requests_routes_it() {
    type Case<'a> = (&'a [(&'a str, &'a str)], &'a str, &'a str);
    let cases: &[Case] = &[
        (
            &[("HTTP_PROXY", "http://p:1")],
            "http://docker.test:2375/v1/version",
            "http://p:1",
        ),
        (
            &[("HTTPS_PROXY", "http://u:s%40@p:1")],
            "https://docker.test:2376/",
            "http://u:s%40@p:1 auth",
        ),
        (
            &[("HTTP_PROXY", "http://p:1"), ("NO_PROXY", "docker.test")],
            "http://docker.test:2375/",
            "direct",
        ),
        (
            &[("HTTP_PROXY", "http://p:1"), ("NO_PROXY", ".test")],
            "http://docker.test:2375/",
            "direct",
        ),
        (
            &[("HTTP_PROXY", "http://p:1"), ("NO_PROXY", "test")],
            "http://docker.test:2375/",
            "direct",
        ),
        (
            &[("HTTP_PROXY", "http://p:1"), ("NO_PROXY", "ker.test")],
            "http://docker.test:2375/",
            "http://p:1",
        ),
        (
            &[
                ("HTTP_PROXY", "http://p:1"),
                ("NO_PROXY", "docker.test:2375"),
            ],
            "http://docker.test:2375/",
            "direct",
        ),
        (
            &[("HTTP_PROXY", "http://p:1"), ("NO_PROXY", "10.0.0.0/8")],
            "http://10.1.2.3:2375/",
            "direct",
        ),
        (
            &[("HTTP_PROXY", "http://p:1"), ("NO_PROXY", "10.1.2.3")],
            "http://10.1.2.3:2375/",
            "direct",
        ),
        (
            &[("HTTP_PROXY", "http://p:1"), ("NO_PROXY", "10.1.2.4")],
            "http://10.1.2.3:2375/",
            "http://p:1",
        ),
        (
            &[("HTTP_PROXY", "http://p:1"), ("NO_PROXY", "*")],
            "http://docker.test:2375/",
            "direct",
        ),
        (
            &[
                ("HTTP_PROXY", "http://p:1"),
                ("no_proxy", ""),
                ("NO_PROXY", "docker.test"),
            ],
            "http://docker.test:2375/",
            "direct",
        ),
        (
            &[
                ("http_proxy", "http://low:1"),
                ("HTTP_PROXY", "http://up:2"),
            ],
            "http://docker.test:2375/",
            "http://low:1",
        ),
        (
            &[("HTTP_PROXY", "http://p:1"), ("REQUEST_METHOD", "GET")],
            "http://docker.test:2375/",
            "direct",
        ),
        (&[], "http://docker.test:2375/", "direct"),
    ];
    for (environment, url, expected) in cases {
        let environment: Vec<(String, String)> = environment
            .iter()
            .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
            .collect();
        let found =
            match requests_proxy_in(&environment, &url::Url::parse(url).expect("an address")) {
                None => "direct".to_owned(),
                Some((proxy, None)) => proxy,
                Some((proxy, Some(_))) => format!("{proxy} auth"),
            };
        assert_eq!(&found, expected, "{environment:?} {url}");
    }
}

/// What a proxy on the loopback address is asked by the next connection, answered as a tunnel.
async fn proxy_asked(proxy: &tokio::net::TcpListener) -> String {
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    let (mut stream, _) = proxy.accept().await.expect("a connection");
    let mut head = Vec::new();
    let mut byte = [0u8; 1];
    while !head.ends_with(b"\r\n\r\n") {
        stream.read_exact(&mut byte).await.expect("read");
        head.push(byte[0]);
    }
    stream
        .write_all(b"HTTP/1.1 200 Connection established\r\n\r\n")
        .await
        .expect("answered");
    String::from_utf8(head).expect("text")
}

/// The clients of their own TLS (peers, the Kubernetes API, the reverse-proxy check) reach an
/// address as an httpx client of the environment does: tunnelled through `HTTPS_PROXY` with its
/// credential, forwarded through `HTTP_PROXY`, straight to an address `NO_PROXY` names.
#[tokio::test]
async fn a_client_of_its_own_tls_goes_through_the_environment_s_proxy() {
    use hyper_util::client::legacy::connect::Connection as _;
    let proxy = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("a port");
    let port = proxy.local_addr().expect("an address").port();
    let direct = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("a port");
    let direct_port = direct.local_addr().expect("an address").port();
    let environment: Arc<[(String, String)]> = vec![
        (
            "HTTPS_PROXY".to_owned(),
            format!("http://user:p%40ss@127.0.0.1:{port}"),
        ),
        ("HTTP_PROXY".to_owned(), format!("http://127.0.0.1:{port}")),
        ("NO_PROXY".to_owned(), "127.0.0.1".to_owned()),
    ]
    .into();
    let mut http = HttpConnector::new();
    http.enforce_http(false);
    let mut connector = EnvConnector {
        direct: http,
        environment: Some(environment),
    };
    let (tunnel, head) = tokio::join!(
        tower_service::Service::call(
            &mut connector,
            "https://peer.test:8443/".parse().expect("an address"),
        ),
        proxy_asked(&proxy)
    );
    let tunnel = tunnel.expect("a tunnel");
    assert!(
        !tunnel.connected().is_proxied(),
        "a tunnel carries the request itself"
    );
    let head = head.to_lowercase();
    assert!(
        head.starts_with("connect peer.test:8443 http/1.1\r\n"),
        "{head}"
    );
    let credential = base64::engine::general_purpose::STANDARD.encode("user:p@ss");
    assert!(
        head.contains(&format!(
            "proxy-authorization: basic {}",
            credential.to_lowercase()
        )),
        "{head}"
    );
    let forwarded = tower_service::Service::call(
        &mut connector,
        "http://plain.test:8080/".parse().expect("an address"),
    )
    .await
    .expect("a connection to the proxy");
    assert!(
        forwarded.connected().is_proxied(),
        "the request names the whole address"
    );
    let (_, to_proxy) = proxy.accept().await.expect("the proxy is reached");
    assert_eq!(to_proxy.ip(), IpAddr::V4(Ipv4Addr::LOCALHOST));
    let straight = tower_service::Service::call(
        &mut connector,
        format!("http://127.0.0.1:{direct_port}/")
            .parse()
            .expect("an address"),
    )
    .await
    .expect("a straight connection");
    assert!(!straight.connected().is_proxied());
    direct.accept().await.expect("reached straight");
}
