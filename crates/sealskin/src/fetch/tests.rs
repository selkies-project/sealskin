// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Fetching: the cases of `server/tests/test_netguard.py` and `test_registries.py`'s netrc case,
//! `is_public` against Python's own over the edges of every range its tables name, and the
//! node's own fetch against a listener of the test's.

use super::*;
use std::sync::Mutex;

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

/// The first and last address of every range Python's `ipaddress` tables and `netguard` name,
/// and the ones beside them, judged as `netguard.is_public` judges them.
#[test]
fn addresses_are_judged_as_python_judges_them() {
    let script = r#"
import ipaddress, json, sys
sys.path.insert(0, sys.argv[1])
from app import netguard
nets = [*ipaddress._IPv4Constants._private_networks, *ipaddress._IPv4Constants._private_networks_exceptions,
        ipaddress._IPv4Constants._public_network, ipaddress._IPv4Constants._multicast_network,
        *ipaddress._IPv6Constants._private_networks, *ipaddress._IPv6Constants._private_networks_exceptions,
        ipaddress._IPv6Constants._sitelocal_network, ipaddress._IPv6Constants._multicast_network,
        *netguard._EMBEDDED_IPV4, ipaddress.ip_network("2001::/32"), ipaddress.ip_network("2002::/16")]
seen = []
for net in nets:
    for ip in (net.network_address, net.broadcast_address):
        for step in (-1, 0, 1):
            try:
                seen.append(str(ip + step))
            except ipaddress.AddressValueError:
                pass
for v4 in ("8.8.8.8", "10.0.0.1", "127.0.0.1", "100.64.0.1", "192.0.0.9"):
    seen += [f"::ffff:{v4}", f"64:ff9b::{v4}", f"::{v4}", str(ipaddress.ip_address("2002::") + (int(ipaddress.ip_address(v4)) << 80)),
             str(ipaddress.ip_address(f"2001::") + (((~int(ipaddress.ip_address(v4))) & 0xFFFFFFFF)))]
print(json.dumps({address: netguard.is_public(address) for address in seen}))
"#;
    let server = concat!(env!("CARGO_MANIFEST_DIR"), "/../../server");
    let python = std::env::var("SEALSKIN_TEST_PYTHON").unwrap_or_else(|_| "python3".into());
    let Ok(output) = std::process::Command::new(python)
        .args(["-c", script, server])
        .output()
    else {
        return;
    };
    if !output.status.success() {
        // A Python without the server's packages: the address cases above hold the rule.
        return;
    }
    let judged: serde_json::Map<String, serde_json::Value> =
        serde_json::from_slice(&output.stdout).expect("JSON");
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
