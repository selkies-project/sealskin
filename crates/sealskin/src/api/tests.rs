// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The server's first start and a key-file client's calls, through the router as a request
//! reaches it, as the Python server's `test_application_keys.py` and `test_api_smoke.py` hold
//! them; and the routes themselves: each listed in `tests/parity/routes.json`, and each taking a
//! credential but those `PUBLIC` names.

use super::*;
use crate::application_keys;
use crate::server::App;
use crate::settings::Settings;
use aws_lc_rs::rsa::{OAEP_SHA256_MGF1SHA256, OaepPublicEncryptingKey, PublicEncryptingKey};
use aws_lc_rs::signature::{RSA_PKCS1_SHA256, RsaKeyPair};
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use rustls_pki_types::PrivateKeyDer;
use rustls_pki_types::pem::PemObject as _;
use std::path::Path;
use tower::ServiceExt as _;

/// A server on a state directory of its own, laid out as the container lays it out.
fn start(state: &Path) -> Shared {
    start_with(state, &[])
}

/// A server as [`start`] makes one, with settings of the test's own.
pub(crate) fn start_with(state: &Path, own: &[(&str, &str)]) -> Shared {
    let config = state.join("config/.config/sealskin");
    std::fs::create_dir_all(state.join("config/ssl")).expect("a directory");
    std::fs::copy(
        concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/e2ee/server_key.pem"
        ),
        state.join("config/ssl/server_key.pem"),
    )
    .expect("the server key");
    let settings = Settings::read(|name| {
        if let Some((_, value)) = own.iter().find(|(setting, _)| *setting == name) {
            return Some((*value).to_owned());
        }
        let place = match name {
            "server_private_key_path" => state.join("config/ssl/server_key.pem"),
            "keys_base_path" => config.join("keys"),
            "groups_base_path" => config.join("groups"),
            "cluster_path" => config.join("cluster"),
            "node_state_path" => config.join("node"),
            "sessions_db_path" => config.join("sessions.yml"),
            "root_key_path" => state.join("config/root_key"),
            "node_name" => return Some("east".into()),
            // `auto` inside a pod picks Kubernetes, whose API a test would reach for real.
            "default_provider" => return Some("docker".into()),
            "node_gpus" => return Some("/dev/dri/none".into()),
            other if other.ends_with("_path") || other == "upload_dir" => {
                state.join("storage").join(other)
            }
            _ => return None,
        };
        Some(place.to_string_lossy().into_owned())
    });
    App::start(settings).expect("the server starts")
}

async fn call(
    app: &Shared,
    method: &str,
    path: &str,
    headers: &[(&str, String)],
    body: &str,
) -> (StatusCode, Value) {
    let mut request = Request::builder().method(method).uri(path);
    for (name, value) in headers {
        request = request.header(*name, value);
    }
    let response = router(app.clone())
        .oneshot(
            request
                .body(Body::from(body.to_owned()))
                .expect("a request"),
        )
        .await
        .expect("an answer");
    let status = response.status();
    let body = to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("a body");
    (status, serde_json::from_slice(&body).unwrap_or(Value::Null))
}

/// A first-version handshake, as the client before version 2 makes one: the session's id and key.
pub(super) async fn handshake(app: &Shared) -> (String, Vec<u8>) {
    let key = vec![7; 32];
    let public = OaepPublicEncryptingKey::new(
        PublicEncryptingKey::from_der(app.key.public_der()).expect("SPKI"),
    )
    .expect("OAEP");
    let mut wrapped = vec![0; public.ciphertext_size()];
    let wrapped = public
        .encrypt(&OAEP_SHA256_MGF1SHA256, &key, &mut wrapped, None)
        .expect("wrapped")
        .to_vec();
    let body = json!({ "encrypted_session_key": STANDARD.encode(wrapped) }).to_string();
    let (status, answer) = call(
        app,
        "POST",
        "/api/handshake/exchange",
        &[("content-type", "application/json".into())],
        &body,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    (
        answer["session_id"].as_str().expect("a session").to_owned(),
        key,
    )
}

/// A token of the key file's, as the extension signs it, naming `sid` where given.
fn token(key_file: &Value, sid: Option<&str>) -> String {
    token_for(key_file, "admin", sid)
}

/// A token of the key file's for `username`, naming `sid` where given.
pub(super) fn token_for(key_file: &Value, username: &str, sid: Option<&str>) -> String {
    let pem = key_file["private_key"].as_str().expect("a key");
    let PrivateKeyDer::Pkcs8(der) = PrivateKeyDer::from_pem_slice(pem.as_bytes()).expect("PEM")
    else {
        panic!("PKCS#8")
    };
    let pair = RsaKeyPair::from_pkcs8(der.secret_pkcs8_der()).expect("an RSA key");
    let now = now() as i64;
    let mut claims = json!({ "sub": username, "iat": now, "exp": now + 300 });
    if let Some(sid) = sid {
        claims["sid"] = json!(sid);
    }
    let signed = format!(
        "{}.{}",
        URL_SAFE_NO_PAD.encode(br#"{"alg":"RS256","typ":"JWT"}"#),
        URL_SAFE_NO_PAD.encode(claims.to_string())
    );
    let mut signature = vec![0; pair.public_modulus_len()];
    pair.sign(
        &RSA_PKCS1_SHA256,
        &aws_lc_rs::rand::SystemRandom::new(),
        signed.as_bytes(),
        &mut signature,
    )
    .expect("signed");
    format!("{signed}.{}", URL_SAFE_NO_PAD.encode(signature))
}

#[tokio::test]
async fn the_first_start_gives_the_one_administrator_a_key_file_and_the_root_key() {
    let state = tempfile::tempdir().expect("a directory");
    let app = start(state.path());
    let key_file: Value = serde_json::from_slice(
        &std::fs::read(state.path().join("config/admin.json")).expect("admin.json"),
    )
    .expect("JSON");
    assert_eq!(key_file["username"], "admin");
    assert_eq!(
        key_file["e2ee"], 2,
        "a client that imports it takes no version 1 answer"
    );
    assert_eq!(key_file["server_public_key"], app.key.public_pem());
    let admin = app
        .users
        .read()
        .expect("the users")
        .get("admin")
        .expect("the administrator");
    assert!(admin.is_admin && !admin.public_key.is_empty());
    let root_key =
        std::fs::read_to_string(state.path().join("config/root_key")).expect("the root key");
    let (id, secret) = application_keys::parse(&root_key).expect("a key");
    let keys = app.keys.lock().expect("the keys");
    let record = keys.get(id).expect("its record");
    assert_eq!(
        (record["name"].as_str(), record["user"].as_str()),
        (Some("first start"), Some("admin"))
    );
    assert_eq!(
        record["hash"],
        application_keys::hash(secret),
        "the store keeps it hashed"
    );
    drop(keys);
    let again = start(state.path());
    assert_eq!(
        again
            .users
            .read()
            .expect("the users")
            .get("admin")
            .expect("the administrator")
            .public_key,
        admin.public_key,
        "one key file"
    );
}

#[tokio::test]
async fn a_key_token_is_taken_only_with_the_session_it_names() {
    let state = tempfile::tempdir().expect("a directory");
    let app = start(state.path());
    let key_file: Value = serde_json::from_slice(
        &std::fs::read(state.path().join("config/admin.json")).expect("admin.json"),
    )
    .expect("JSON");
    let status = |sid: Option<String>, named: Option<String>, through_proxy: bool| {
        let app = app.clone();
        let key_file = key_file.clone();
        async move {
            let mut headers = vec![(
                "authorization",
                format!("Bearer {}", token(&key_file, named.as_deref())),
            )];
            if let Some(sid) = sid {
                headers.push(("x-session-id", sid));
            }
            if through_proxy {
                headers.push(("x-sealskin-secret", app.proxy_secret.clone()));
            }
            call(&app, "POST", STATUS_PATH, &headers, "").await
        }
    };
    let (victim, key) = handshake(&app).await;
    let (code, sealed) = status(Some(victim.clone()), Some(victim.clone()), false).await;
    assert_eq!(code, StatusCode::OK);
    let opened = e2ee::open(&key, &serde_json::from_value(sealed).expect("an envelope"))
        .expect("sealed for the session");
    let answer: Value = serde_json::from_slice(&opened).expect("JSON");
    assert_eq!(
        (
            answer["username"].as_str(),
            answer["is_admin"].as_bool(),
            answer["node_id"].as_str()
        ),
        (Some("admin"), Some(true), Some("east"))
    );
    let (other, _) = handshake(&app).await;
    let (code, body) = status(Some(other.clone()), Some(victim.clone()), false).await;
    assert_eq!(
        (code, body["detail"].as_str()),
        (
            StatusCode::UNAUTHORIZED,
            Some("Token names another session.")
        )
    );
    let (code, body) = status(Some(other), None, false).await;
    assert_eq!(
        (code, body["detail"].as_str()),
        (StatusCode::UNAUTHORIZED, Some("Token names no session."))
    );
    let (code, body) = status(None, None, true).await;
    assert_eq!(
        (code, body["username"].as_str()),
        (StatusCode::OK, Some("admin")),
        "over the proxy, so over TLS, plain"
    );
}

/// What the proxy marks a request of the web app's own page with.
pub(super) fn web(app: &Shared) -> Vec<(&'static str, String)> {
    vec![
        ("x-sealskin-secret", app.proxy_secret.clone()),
        ("sec-fetch-site", "same-origin".into()),
        ("content-type", "application/json".into()),
    ]
}

/// A companion app's request through the proxy, presenting a key.
fn app_lane(app: &Shared, key: &str, client: &str, address: &str) -> Vec<(&'static str, String)> {
    vec![
        ("x-sealskin-secret", app.proxy_secret.clone()),
        ("authorization", format!("Bearer {key}")),
        ("x-sealskin-app", client.into()),
        ("x-sealskin-client", address.into()),
    ]
}

pub(super) async fn call_full(
    app: &Shared,
    method: &str,
    path: &str,
    headers: &[(&str, String)],
    body: &str,
) -> (StatusCode, HeaderMap, Value) {
    let mut request = Request::builder().method(method).uri(path);
    for (name, value) in headers {
        request = request.header(*name, value);
    }
    let response = router(app.clone())
        .oneshot(
            request
                .body(Body::from(body.to_owned()))
                .expect("a request"),
        )
        .await
        .expect("an answer");
    let (status, headers) = (response.status(), response.headers().clone());
    let body = to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("a body");
    (
        status,
        headers,
        serde_json::from_slice(&body).unwrap_or(Value::Null),
    )
}

/// The bytes of a piece of [`call_counted`]'s body.
const PIECE: usize = 16 * 1024;

/// A request whose body is sent in pieces as it is read, 4 MiB in all: the answer, and the pieces
/// that were read.
pub(super) async fn call_counted(
    app: &Shared,
    method: &str,
    path: &str,
    headers: &[(&str, String)],
) -> (StatusCode, usize) {
    let read = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counted = read.clone();
    let pieces = futures_util::stream::iter((0..256).map(move |_| {
        counted.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        Ok::<_, std::io::Error>(vec![b' '; PIECE])
    }));
    let mut request = Request::builder().method(method).uri(path);
    for (name, value) in headers {
        request = request.header(*name, value);
    }
    let answer = router(app.clone())
        .oneshot(request.body(Body::from_stream(pieces)).expect("a request"))
        .await
        .expect("an answer");
    (
        answer.status(),
        read.load(std::sync::atomic::Ordering::Relaxed),
    )
}

/// Sign in on the web with a key: the cookie header the browser sends after.
pub(super) async fn sign_in(app: &Shared, key: &str) -> (String, String) {
    let body = json!({ "key": key }).to_string();
    let (status, headers, answer) = call_full(app, "POST", "/api/auth/key", &web(app), &body).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(
        (answer["via"].as_str(), &answer["expires"]),
        (Some("root"), &Value::Null)
    );
    let cookie = header_text(&headers, "set-cookie")
        .expect("a cookie")
        .to_owned();
    assert!(cookie.contains("; Max-Age=34560000; "), "{cookie}");
    let pair = cookie.split(';').next().expect("a pair").to_owned();
    let token = pair.split_once('=').expect("a value").1.to_owned();
    (pair, crate::sso::session_id(&token))
}

pub(super) fn root_key(state: &Path) -> String {
    std::fs::read_to_string(state.join("config/root_key"))
        .expect("the root key")
        .trim()
        .to_owned()
}

#[tokio::test]
async fn a_root_sign_in_lasts_until_its_key_goes_or_the_node_turns_root_sign_in_off() {
    let state = tempfile::tempdir().expect("a directory");
    let app = start(state.path());
    let key = root_key(state.path());
    let status = |cookie: String| {
        let app = app.clone();
        async move {
            let mut headers = web(&app);
            headers.push(("cookie", cookie));
            call(&app, "POST", STATUS_PATH, &headers, "{}").await.0
        }
    };
    let (cookie, kid) = sign_in(&app, &key).await;
    if let Some(Value::Object(record)) = app
        .sign_ins
        .lock()
        .expect("sign-ins")
        .keys_mut()
        .get_mut(&kid)
    {
        // Long unused, the sign-in still stands once the record says its key does.
        record.insert("checked".into(), json!(now() - 30.0 * 86_400.0));
        record.insert("created".into(), json!(now() - 30.0 * 86_400.0));
    }
    assert_eq!(status(cookie.clone()).await, StatusCode::OK);
    write_page(state.path());
    let handed = page(&app, &cookie, "same-origin").await;
    assert!(handed.contains("; Max-Age=34560000; "), "{handed}");
    let renewed = handed.split(';').next().expect("a pair").to_owned();
    assert_ne!(renewed, cookie);
    assert_eq!(status(renewed).await, StatusCode::OK);
    let off = start_with(state.path(), &[("root_sign_in", "false")]);
    let mut headers = web(&off);
    headers.push(("cookie", cookie.clone()));
    assert_eq!(
        call(&off, "POST", STATUS_PATH, &headers, "{}").await.0,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(page(&app, &cookie, "cross-site").await, "");
    let (other, _) = sign_in(&app, &key).await;
    let (id, _) = application_keys::parse(&key).expect("a key");
    let mut headers = web(&app);
    headers.push(("cookie", other));
    let (code, _) = call(&app, "DELETE", &format!("/api/keys/{id}"), &headers, "").await;
    assert_eq!(code, StatusCode::NO_CONTENT);
    assert_eq!(
        status(cookie).await,
        StatusCode::UNAUTHORIZED,
        "the key's sign-ins end with it"
    );
    let stale = json!({ "via": "root", "expires": null, "checked": now() - crate::sso::ROOT_COOKIE_SECONDS - 1.0 });
    {
        let mut sign_ins = app.sign_ins.lock().expect("sign-ins");
        sign_ins.keys_mut().insert("stale".into(), stale);
        assert!(matches!(
            sign_ins.current("stale", true),
            crate::sso::Current::Ended
        ));
    }
    let body = json!({ "key": key }).to_string();
    let (code, refused) = call(&off, "POST", "/api/auth/key", &web(&off), &body).await;
    assert_eq!(
        (code, refused["detail"].as_str()),
        (StatusCode::FORBIDDEN, Some("disabled"))
    );
    let (_, config) = call(&off, "GET", "/api/auth/config", &[], "").await;
    assert_eq!(config["root"], json!(false));
}

#[tokio::test]
async fn initiate_bodies_are_bounded_and_checked() {
    let state = tempfile::tempdir().expect("a directory");
    let app = start(state.path());
    let typed = [("content-type", "application/json".to_owned())];
    let initiate = |body: String| {
        let app = app.clone();
        let typed = typed.clone();
        async move { call(&app, "POST", "/api/handshake/initiate", &typed, &body).await }
    };
    assert_eq!(
        initiate(" ".repeat(20_000)).await.0,
        StatusCode::PAYLOAD_TOO_LARGE
    );
    let random = STANDARD.encode([5; 31]);
    assert_eq!(random.chars().count(), 44);
    for body in [
        json!({ "client_random": "A".repeat(44), "kem": vec!["ML-KEM-768"; 9] }),
        json!({ "client_random": "!".repeat(44) }),
        json!({ "client_random": random }),
    ] {
        assert_eq!(
            initiate(body.to_string()).await.0,
            StatusCode::UNPROCESSABLE_ENTITY,
            "{body}"
        );
    }
    let (status, opening) = initiate("{}".into()).await;
    assert_eq!(status, StatusCode::OK);
    let mut keys: Vec<&String> = opening.as_object().expect("an object").keys().collect();
    keys.sort();
    assert_eq!(keys, ["nonce", "signature"]);
}

/// A built web app page under the state directory's `ui_path`.
fn write_page(state: &Path) {
    let ui = state.join("storage/ui_path");
    std::fs::create_dir_all(&ui).expect("a directory");
    std::fs::write(ui.join("index.html"), "<html></html>").expect("written");
}

/// The cookie `GET /` hands a browser of `site` presenting `cookie`, empty for none.
async fn page(app: &Shared, cookie: &str, site: &str) -> String {
    let headers = [
        ("x-sealskin-secret", app.proxy_secret.clone()),
        ("sec-fetch-site", site.to_owned()),
        ("cookie", cookie.to_owned()),
    ];
    let (status, handed, _) = call_full(app, "GET", "/", &headers, "").await;
    assert_eq!(status, StatusCode::OK);
    header_text(&handed, "set-cookie")
        .unwrap_or_default()
        .to_owned()
}

#[tokio::test]
async fn a_root_sign_in_s_cookie_comes_back_with_a_new_token_once_a_day_and_both_end_together() {
    let state = tempfile::tempdir().expect("a directory");
    let app = start(state.path());
    let key = root_key(state.path());
    write_page(state.path());
    let renewal = |cookie: String| {
        let app = app.clone();
        async move {
            let handed = page(&app, &cookie, "same-origin").await;
            (!handed.is_empty()).then(|| handed.split(';').next().expect("a pair").to_owned())
        }
    };
    let status = |cookie: String| {
        let app = app.clone();
        async move {
            let mut headers = web(&app);
            headers.push(("cookie", cookie));
            call(&app, "POST", STATUS_PATH, &headers, "{}").await.0
        }
    };
    let signout = |cookie: String| {
        let app = app.clone();
        async move {
            let mut headers = web(&app);
            headers.push(("cookie", cookie));
            call(&app, "POST", "/api/auth/signout", &headers, "{}")
                .await
                .0
        }
    };
    let set = |kid: &str, name: &str, value: Value| {
        let mut sign_ins = app.sign_ins.lock().expect("sign-ins");
        if let Some(Value::Object(record)) = sign_ins.keys_mut().get_mut(kid) {
            record.insert(name.into(), value);
        }
    };
    let due = |kid: &str| {
        let long_ago = json!(now() - crate::sso::ROOT_RENEW_SECONDS - 1.0);
        set(kid, "created", long_ago.clone());
        set(kid, "renewed", long_ago);
    };
    let (cookie, kid) = sign_in(&app, &key).await;
    // A fresh sign-in's cookie is not handed out again until a new token is due.
    assert_eq!(renewal(cookie.clone()).await, None);
    due(&kid);
    let first = renewal(cookie.clone()).await.expect("a new cookie");
    assert_ne!(first, cookie);
    assert_eq!(renewal(cookie.clone()).await, None);
    // A cookie the browser never kept loses nothing: the old token answers, and the next one due
    // replaces the unused.
    assert_eq!(status(cookie.clone()).await, StatusCode::OK);
    due(&kid);
    let second = renewal(cookie.clone()).await.expect("a new cookie");
    assert_ne!(second, first);
    assert_eq!(status(first).await, StatusCode::UNAUTHORIZED);
    // The new token's first use leaves the old one a grace, then ends it.
    assert_eq!(status(second.clone()).await, StatusCode::OK);
    assert_eq!(status(cookie.clone()).await, StatusCode::OK);
    assert_eq!(renewal(cookie.clone()).await, None);
    set(&kid, "retires", json!(now() - 1.0));
    assert_eq!(status(cookie).await, StatusCode::UNAUTHORIZED);
    assert_eq!(status(second).await, StatusCode::OK);
    // Signing out with either token ends both.
    for with_renewed in [false, true] {
        let (cookie, kid) = sign_in(&app, &key).await;
        due(&kid);
        let renewed = renewal(cookie.clone()).await.expect("a new cookie");
        let used = if with_renewed {
            assert_eq!(status(renewed.clone()).await, StatusCode::OK);
            renewed.clone()
        } else {
            cookie.clone()
        };
        assert_eq!(signout(used).await, StatusCode::NO_CONTENT);
        assert_eq!(status(cookie).await, StatusCode::UNAUTHORIZED);
        assert_eq!(status(renewed).await, StatusCode::UNAUTHORIZED);
    }
    // Revoking the key ends the old token and the new one alike.
    let (cookie, kid) = sign_in(&app, &key).await;
    due(&kid);
    let renewed = renewal(cookie.clone()).await.expect("a new cookie");
    let (other, _) = sign_in(&app, &key).await;
    let (id, _) = application_keys::parse(&key).expect("a key");
    let mut headers = web(&app);
    headers.push(("cookie", other));
    let (code, _) = call(&app, "DELETE", &format!("/api/keys/{id}"), &headers, "").await;
    assert_eq!(code, StatusCode::NO_CONTENT);
    assert_eq!(status(cookie).await, StatusCode::UNAUTHORIZED);
    assert_eq!(status(renewed).await, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn wrong_keys_are_counted_per_address_and_the_environment_key_is_matched_whole() {
    let state = tempfile::tempdir().expect("a directory");
    let app = start_with(state.path(), &[("root_key", "from-a-secret-manager")]);
    let mut guesser = web(&app);
    guesser.push(("x-sealskin-client", "10.0.0.9".into()));
    for _ in 0..5 {
        let (code, refused) = call(
            &app,
            "POST",
            "/api/auth/key",
            &guesser,
            r#"{"key": "ssk_nope_nothing"}"#,
        )
        .await;
        assert_eq!(
            (code, refused["detail"].as_str()),
            (StatusCode::FORBIDDEN, Some("refused"))
        );
    }
    let (code, locked) = call(
        &app,
        "POST",
        "/api/auth/key",
        &guesser,
        r#"{"key": "whatever"}"#,
    )
    .await;
    assert_eq!(
        (code, locked["detail"].as_str()),
        (StatusCode::TOO_MANY_REQUESTS, Some("locked"))
    );
    let names: Vec<String> = {
        let directory = app.users.read().expect("the users");
        let keys = app.keys.lock().expect("the keys");
        keys.list_for(&directory, "admin")
            .iter()
            .map(|key| key["name"].as_str().unwrap_or_default().to_owned())
            .collect()
    };
    assert_eq!(
        names,
        ["environment"],
        "no first-start key beside the setting's"
    );
    sign_in(&app, "from-a-secret-manager").await;
    let mut lane = app_lane(&app, "from-a-secret-manager", "other", "203.0.113.5");
    lane.push(("x-sealskin-lane", "companion".into()));
    let (code, answer) = call(&app, "POST", STATUS_PATH, &lane, "{}").await;
    assert_eq!(
        (code, answer["username"].as_str(), answer["via"].as_str()),
        (StatusCode::OK, Some("admin"), Some("app_key"))
    );
    for _ in 0..5 {
        let (code, refused) = call(
            &app,
            "POST",
            STATUS_PATH,
            &app_lane(&app, "not-it", "other", "203.0.113.5"),
            "{}",
        )
        .await;
        assert_eq!(
            (code, refused["detail"].as_str()),
            (StatusCode::UNAUTHORIZED, Some("unknown"))
        );
    }
    let (code, locked) = call(
        &app,
        "POST",
        STATUS_PATH,
        &app_lane(&app, "from-a-secret-manager", "other", "203.0.113.5"),
        "{}",
    )
    .await;
    assert_eq!(
        (code, locked["detail"].as_str()),
        (StatusCode::TOO_MANY_REQUESTS, Some("locked"))
    );
    let (code, _) = call(
        &app,
        "POST",
        STATUS_PATH,
        &app_lane(&app, "from-a-secret-manager", "other", "203.0.113.6"),
        "{}",
    )
    .await;
    assert_eq!(code, StatusCode::OK, "another address is not locked out");
    let (code, refused) = call(
        &app,
        "POST",
        STATUS_PATH,
        &app_lane(&app, "ssk_nobody_nothing", "other", "203.0.113.5"),
        "{}",
    )
    .await;
    assert_eq!(
        (code, refused["detail"].as_str()),
        (StatusCode::UNAUTHORIZED, Some("unknown")),
        "a key by its id is not locked out"
    );
}

#[tokio::test]
async fn without_key_files_the_dashboard_makes_sign_in_only_users_and_no_administrators() {
    let state = tempfile::tempdir().expect("a directory");
    start(state.path());
    let app = start_with(state.path(), &[("legacy_auth", "false")]);
    let root = app_lane(&app, &root_key(state.path()), "other", "203.0.113.1");
    let (_, status) = call(&app, "POST", STATUS_PATH, &root, "{}").await;
    assert_eq!(status["key_files"], json!(false));
    let mut typed = root.clone();
    typed.push(("content-type", "application/json".into()));
    let body = json!({"username": "carol", "public_key": null, "settings": {}}).to_string();
    let (code, made) = call(&app, "POST", "/api/admin/users", &typed, &body).await;
    assert_eq!(code, StatusCode::CREATED, "{made}");
    assert_eq!(
        (&made["private_key"], made["user"]["public_key"].as_str()),
        (&Value::Null, Some(""))
    );
    let body = json!({"username": "boss", "public_key": null}).to_string();
    let (code, refused) = call(&app, "POST", "/api/admin/admins", &typed, &body).await;
    assert_eq!(code, StatusCode::BAD_REQUEST);
    assert!(
        refused["detail"]
            .as_str()
            .is_some_and(|detail| detail.contains("Key-file clients are off"))
    );
}

#[tokio::test]
async fn the_settings_bind_keys_lifetime_clients_and_dormancy() {
    let state = tempfile::tempdir().expect("a directory");
    let app = start(state.path());
    let group = json!({"application_key_days": 7, "application_key_clients": ["ios", "android"]});
    {
        let mut directory = app.users.write().expect("the users");
        directory
            .write_group("users", group.as_object().expect("an object"))
            .expect("written");
        let settings = json!({"groups": ["users"]});
        directory
            .create_user("alice", Some(""), settings.as_object().expect("an object"))
            .expect("made");
    }
    let make = |name: &str, days: Option<f64>| {
        let directory = app.users.read().expect("the users");
        let made = app
            .keys
            .lock()
            .expect("the keys")
            .create(&directory, "alice", name, days, "");
        made.expect("written")
    };
    assert_eq!(
        make("Too long", Some(30.0))
            .map(|_| ())
            .map_err(|refused| refused.code),
        Err("days")
    );
    let policy = application_keys::policy(&app.users.read().expect("the users"), "alice");
    assert_eq!(
        (&policy["max_days"], &policy["clients"]),
        (&json!(7), &json!(["android", "ios"]))
    );
    let (key, record) = make("  Tablet  ", None).expect("made");
    assert_eq!(record["name"], "Tablet");
    let lifetime = record["expires"].as_f64().expect("an end") - now();
    assert!(6.9 * 86_400.0 < lifetime && lifetime <= 7.0 * 86_400.0);
    let status = |client: &'static str| {
        let (app, key) = (app.clone(), key.clone());
        async move {
            let (code, body) = call(
                &app,
                "POST",
                STATUS_PATH,
                &app_lane(&app, &key, client, "203.0.113.1"),
                "{}",
            )
            .await;
            (code, body["detail"].as_str().map(str::to_owned))
        }
    };
    assert_eq!(status("ios").await.0, StatusCode::OK);
    assert_eq!(
        status("chrome").await,
        (StatusCode::UNAUTHORIZED, Some("client".into()))
    );
    assert_eq!(status("curl/8").await.1.as_deref(), Some("client"));
    let id = record["id"].as_str().expect("an id").to_owned();
    let expire = |at: Value| {
        let file = Path::new(&app.settings.cluster_path).join(application_keys::YAML_NAME);
        let mut kept = crate::persistence::read_yaml(&file).expect("read");
        kept["keys"][&id]["expires"] = at;
        crate::persistence::write_yaml(&file, &kept).expect("written");
        app.keys.lock().expect("the keys").load().expect("read");
    };
    expire(json!(now() - 1.0));
    assert_eq!(status("ios").await.1.as_deref(), Some("expired"));
    expire(Value::Null);
    let dormant = json!({"application_key_dormant_hours": 24});
    app.users
        .write()
        .expect("the users")
        .write_group("users", dormant.as_object().expect("an object"))
        .expect("written");
    assert_eq!(
        status("ios").await.1.as_deref(),
        Some("dormant"),
        "no web sign-in yet"
    );
    app.users
        .write()
        .expect("the users")
        .note_web_sign_in("alice", now() + 3600.0, true)
        .expect("noted");
    assert_eq!(
        status("ios").await.0,
        StatusCode::OK,
        "a web sign-in wakes the keys"
    );
    let denied = json!({"application_keys": false});
    app.users
        .write()
        .expect("the users")
        .write_group("users", denied.as_object().expect("an object"))
        .expect("written");
    assert_eq!(status("ios").await.1.as_deref(), Some("disabled"));
    assert_eq!(
        make("Another", None)
            .map(|_| ())
            .map_err(|refused| refused.code),
        Err("disabled")
    );
}

/// A server signing in through a stand-in identity provider, with a `users` group, so nothing
/// holds a user the provider places there.
async fn with_provider(state: &Path) -> (Shared, super::providers::tests::Shared) {
    let idp = super::providers::tests::provider().await;
    let app = super::providers::tests::server(state, &idp, &[]);
    app.users
        .write()
        .expect("the users")
        .write_group("users", &serde_json::Map::new())
        .expect("written");
    (app, idp)
}

/// The web app's headers of a user the provider signs in with `groups`.
async fn signed_in_as(
    app: &Shared,
    idp: &super::providers::tests::Shared,
    username: &str,
    groups: &[&str],
) -> Vec<(&'static str, String)> {
    let claims =
        json!({ "sub": format!("{username}-1"), "preferred_username": username, "groups": groups });
    let signed = super::providers::tests::sign_in(app, idp, claims, json!({})).await;
    let mut headers = web(app);
    headers.push(("cookie", signed.cookie));
    headers
}

async fn as_app(app: &Shared, key: &str, client: &str) -> (StatusCode, Value) {
    call(
        app,
        "POST",
        STATUS_PATH,
        &app_lane(app, key, client, "203.0.113.1"),
        "{}",
    )
    .await
}

fn write_group(app: &Shared, name: &str, settings: &Value) {
    app.users
        .write()
        .expect("the users")
        .write_group(name, settings.as_object().expect("an object"))
        .expect("written");
}

#[tokio::test]
async fn a_user_makes_a_key_on_the_web_and_the_app_signs_in_with_it() {
    let state = tempfile::tempdir().expect("a directory");
    let (app, idp) = with_provider(state.path()).await;
    let alice = signed_in_as(&app, &idp, "alice", &["users"]).await;
    let (status, listing) = call(&app, "GET", "/api/keys", &alice, "").await;
    assert_eq!(status, StatusCode::OK, "{listing}");
    assert_eq!(
        (&listing["keys"], &listing["policy"]["allowed"]),
        (&json!([]), &json!(true))
    );
    assert_eq!(
        listing["policy"]["clients"],
        json!(["android", "chrome", "firefox", "ios", "other"])
    );
    let stamp = &listing["policy"]["web_sign_in"];
    let now = now();
    assert!(
        stamp["at"].as_f64().expect("at") <= now && now < stamp["until"].as_f64().expect("until")
    );
    let (status, made) = call(&app, "POST", "/api/keys", &alice, r#"{"name": "My phone"}"#).await;
    assert_eq!(status, StatusCode::CREATED, "{made}");
    let text = made["key"].as_str().expect("a key").to_owned();
    assert!(text.starts_with("ssk_"));
    assert_eq!(
        (
            &made["record"]["name"],
            &made["record"]["expires"],
            &made["record"]["state"]
        ),
        (&json!("My phone"), &Value::Null, &json!("active"))
    );
    // The key carries the server's address for the app to read; the server takes it with or
    // without.
    let (key, address) = text.split_once('@').expect("an address");
    assert!(!address.is_empty() && !address.contains('@'));
    assert_eq!(as_app(&app, &text, "android").await.0, StatusCode::OK);
    let (status, answer) = as_app(&app, key, "android").await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(
        (&answer["username"], &answer["via"], &answer["is_admin"]),
        (&json!("alice"), &json!("app_key"), &json!(false))
    );
    let (_, listing) = call(&app, "GET", "/api/keys", &alice, "").await;
    assert_eq!(listing["keys"][0]["client"], "android");
    assert!(listing["keys"][0]["last_used"].as_f64().unwrap_or_default() > 0.0);
    // A key cannot make keys, and a wrong secret under a known id is nobody's.
    let lane = app_lane(&app, key, "chrome", "203.0.113.1");
    assert_eq!(
        call(&app, "GET", "/api/keys", &lane, "").await.0,
        StatusCode::FORBIDDEN
    );
    let (id, _) = application_keys::parse(key).expect("a key");
    let (status, refused) = as_app(&app, &format!("ssk_{id}_wrong"), "chrome").await;
    assert_eq!(
        (status, &refused["detail"]),
        (StatusCode::UNAUTHORIZED, &json!("unknown"))
    );
    // A key on the API port, past the proxy, is refused before any handler.
    let bare = [("authorization", format!("Bearer {key}"))];
    assert_eq!(
        call(&app, "POST", STATUS_PATH, &bare, "{}").await.0,
        StatusCode::BAD_REQUEST
    );
    let (status, _) = call(&app, "DELETE", &format!("/api/keys/{id}"), &alice, "").await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert_eq!(as_app(&app, key, "chrome").await.1["detail"], "unknown");
}

#[tokio::test]
async fn the_companion_lane_takes_keys_alone() {
    let state = tempfile::tempdir().expect("a directory");
    let (app, idp) = with_provider(state.path()).await;
    let mut alice = signed_in_as(&app, &idp, "alice", &["users"]).await;
    let (_, made) = call(&app, "POST", "/api/keys", &alice, r#"{"name": "Phone"}"#).await;
    let key = made["key"].as_str().expect("a key");
    // The cookie counts for nothing there, nor does a proxy's header.
    alice.push(("x-sealskin-lane", "companion".into()));
    let (status, body) = call(&app, "POST", STATUS_PATH, &alice, "{}").await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert!(
        body["detail"]
            .as_str()
            .is_some_and(|detail| detail.contains("application keys alone")),
        "{body}"
    );
    let mut lane = app_lane(&app, key, "ios", "203.0.113.1");
    lane.push(("x-sealskin-lane", "companion".into()));
    let (status, answer) = call(&app, "POST", STATUS_PATH, &lane, "{}").await;
    assert_eq!(
        (status, &answer["via"]),
        (StatusCode::OK, &json!("app_key"))
    );
    // The lane is the proxy's to mark: a client saying so itself, past the proxy, is just a client.
    let bare = [
        ("x-sealskin-lane", "companion".to_owned()),
        ("authorization", format!("Bearer {key}")),
    ];
    assert_eq!(
        call(&app, "POST", STATUS_PATH, &bare, "{}").await.0,
        StatusCode::BAD_REQUEST
    );
}

#[tokio::test]
async fn dormant_keys_wait_for_a_web_sign_in_and_wake_with_it() {
    let state = tempfile::tempdir().expect("a directory");
    let (app, idp) = with_provider(state.path()).await;
    let alice = signed_in_as(&app, &idp, "alice", &["users"]).await;
    let (_, made) = call(&app, "POST", "/api/keys", &alice, r#"{"name": "Laptop"}"#).await;
    let key = made["key"].as_str().expect("a key");
    write_group(&app, "users", &json!({"application_key_dormant_hours": 24}));
    assert_eq!(as_app(&app, key, "chrome").await.0, StatusCode::OK);
    // A sign-in a day and a bit ago: the key sleeps, and the listing says so.
    {
        let mut directory = app.users.write().expect("the users");
        let user = directory.get("alice").expect("alice");
        let mut settings = user.settings.expect("settings");
        let until = settings["web_sign_in"]["until"].clone();
        settings.insert(
            "web_sign_in".into(),
            json!({ "at": now() - 25.0 * 3600.0, "until": until }),
        );
        let file = Path::new(&app.settings.keys_base_path).join("users/alice");
        crate::persistence::write_bytes(
            &file,
            crate::users::render_user_file(&user.public_key, &settings).as_bytes(),
        )
        .expect("written");
        directory.reload().expect("read");
    }
    let (status, refused) = as_app(&app, key, "chrome").await;
    assert_eq!(
        (status, &refused["detail"]),
        (StatusCode::UNAUTHORIZED, &json!("dormant"))
    );
    let (_, listing) = call(&app, "GET", "/api/keys", &alice, "").await;
    assert_eq!(listing["keys"][0]["state"], "dormant");
    // The browser still signed in wakes the keys on request.
    let (status, listing) = call(&app, "POST", "/api/keys/wake", &alice, "{}").await;
    assert_eq!(
        (status, &listing["keys"][0]["state"]),
        (StatusCode::OK, &json!("active"))
    );
    assert_eq!(as_app(&app, key, "chrome").await.0, StatusCode::OK);
    // Following the sign-in: the key lives while the provider's does, and sleeps when it ends.
    write_group(
        &app,
        "users",
        &json!({"application_key_follow_sign_in": true}),
    );
    assert_eq!(as_app(&app, key, "chrome").await.0, StatusCode::OK);
    app.users
        .write()
        .expect("the users")
        .end_web_sign_in("alice")
        .expect("ended");
    assert_eq!(as_app(&app, key, "chrome").await.1["detail"], "dormant");
    // A fresh sign-in through the provider wakes them again.
    signed_in_as(&app, &idp, "alice", &["users"]).await;
    assert_eq!(as_app(&app, key, "chrome").await.0, StatusCode::OK);
}

#[tokio::test]
async fn an_administrator_sees_and_revokes_a_users_keys_and_a_deleted_user_leaves_none() {
    let state = tempfile::tempdir().expect("a directory");
    let (app, idp) = with_provider(state.path()).await;
    let alice = signed_in_as(&app, &idp, "alice", &["users"]).await;
    let (_, made) = call(&app, "POST", "/api/keys", &alice, r#"{"name": "Phone"}"#).await;
    let (cookie, _) = sign_in(&app, &root_key(state.path())).await;
    let mut root = web(&app);
    root.push(("cookie", cookie));
    let listed = |app: Shared, root: Vec<(&'static str, String)>| async move {
        let (status, listed) = call(&app, "GET", "/api/admin/users/alice/keys", &root, "").await;
        assert_eq!(status, StatusCode::OK, "{listed}");
        listed
            .as_array()
            .expect("keys")
            .iter()
            .map(|key| key["name"].as_str().unwrap_or_default().to_owned())
            .collect::<Vec<_>>()
    };
    assert_eq!(listed(app.clone(), root.clone()).await, ["Phone"]);
    let id = made["record"]["id"].as_str().expect("an id");
    let path = format!("/api/admin/users/alice/keys/{id}");
    assert_eq!(
        call(&app, "DELETE", &path, &root, "").await.0,
        StatusCode::NO_CONTENT
    );
    assert!(listed(app.clone(), root.clone()).await.is_empty());
    let (_, made) = call(
        &app,
        "POST",
        "/api/keys",
        &alice,
        r#"{"name": "Phone again"}"#,
    )
    .await;
    let (status, _) = call(&app, "DELETE", "/api/admin/users/alice", &root, "").await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    {
        let directory = app.users.read().expect("the users");
        let keys = app.keys.lock().expect("the keys");
        assert!(keys.list_for(&directory, "alice").is_empty());
    }
    let key = made["key"].as_str().expect("a key");
    assert_eq!(as_app(&app, key, "chrome").await.1["detail"], "unknown");
}

#[tokio::test]
async fn an_administrators_keys_are_bound_by_the_rules_too() {
    let state = tempfile::tempdir().expect("a directory");
    let (app, idp) = with_provider(state.path()).await;
    let boss = signed_in_as(&app, &idp, "boss", &["admins"]).await;
    write_group(&app, "admins", &json!({"application_key_days": 1}));
    let (status, listing) = call(&app, "GET", "/api/keys", &boss, "").await;
    assert_eq!(
        (status, &listing["policy"]["max_days"]),
        (StatusCode::OK, &json!(1))
    );
    let (status, made) = call(
        &app,
        "POST",
        "/api/keys",
        &boss,
        r#"{"name": "Boss phone"}"#,
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{made}");
    assert!(made["record"]["expires"].as_f64().expect("an end") - now() <= 86_400.0);
    let (status, answer) = as_app(&app, made["key"].as_str().expect("a key"), "firefox").await;
    assert_eq!(
        (status, &answer["is_admin"], &answer["via"]),
        (StatusCode::OK, &json!(true), &json!("app_key"))
    );
}

#[tokio::test]
async fn the_app_names_itself_apart_from_the_address_the_proxy_marks() {
    let state = tempfile::tempdir().expect("a directory");
    let (app, idp) = with_provider(state.path()).await;
    let alice = signed_in_as(&app, &idp, "alice", &["users"]).await;
    write_group(
        &app,
        "users",
        &json!({"application_key_clients": ["android"]}),
    );
    let (status, made) = call(&app, "POST", "/api/keys", &alice, r#"{"name": "Phone"}"#).await;
    assert_eq!(status, StatusCode::CREATED);
    let key = made["key"].as_str().expect("a key");
    // The proxy writes the browser's address in `X-SealSkin-Client`; the app's own name rides
    // `X-SealSkin-App`.
    let (status, answer) = call(
        &app,
        "POST",
        STATUS_PATH,
        &app_lane(&app, key, "android", "203.0.113.9"),
        "{}",
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(application_keys::CLIENT_HEADER, "x-sealskin-app");
    let id = made["record"]["id"].as_str().expect("an id");
    assert_eq!(
        app.keys.lock().expect("the keys").get(id).expect("the key")["client"],
        "android"
    );
    let mut unnamed = app_lane(&app, key, "android", "203.0.113.9");
    unnamed.retain(|(name, _)| *name != application_keys::CLIENT_HEADER);
    let (status, refused) = call(&app, "POST", STATUS_PATH, &unnamed, "{}").await;
    assert_eq!(
        (status, &refused["detail"]),
        (StatusCode::UNAUTHORIZED, &json!("client"))
    );
}

#[tokio::test]
async fn a_key_made_while_another_is_revoked_does_not_bring_it_back() {
    let state = tempfile::tempdir().expect("a directory");
    let app = start(state.path());
    let made = |name: &str| {
        let directory = app.users.read().expect("the users");
        let mut keys = app.keys.lock().expect("the keys");
        keys.create(&directory, "carol", name, None, "")
            .expect("written")
            .expect("made")
    };
    let (_, phone) = made("phone");
    let id = phone["id"].as_str().expect("an id");
    std::thread::scope(|threads| {
        threads.spawn(|| {
            app.keys
                .lock()
                .expect("the keys")
                .revoke(id, None, "")
                .expect("written")
        });
        threads.spawn(|| made("laptop"));
    });
    let mut again = application_keys::Keys::new(
        Path::new(&app.settings.cluster_path),
        &app.settings.node_state_path,
    );
    again.load().expect("read");
    let directory = app.users.read().expect("the users");
    let names: Vec<Value> = again
        .list_for(&directory, "carol")
        .iter()
        .map(|key| key["name"].clone())
        .collect();
    assert_eq!(names, [json!("laptop")]);
}

#[tokio::test]
async fn a_provider_flow_this_server_never_started_is_refused_and_one_that_does_not_answer_failed()
{
    let state = tempfile::tempdir().expect("a directory");
    let app = start(state.path());
    let (code, headers, _) = call_full(&app, "GET", "/api/auth/oidc/login", &web(&app), "").await;
    assert_eq!(
        (code, header_text(&headers, "location")),
        (StatusCode::SEE_OTHER, Some("/#sso-error=notConfigured"))
    );
    assert!(
        header_text(&headers, "set-cookie")
            .is_some_and(|cookie| cookie.starts_with("sealskin_sso=\"\"; expires="))
    );
    let (_, headers, _) = call_full(
        &app,
        "GET",
        "/api/auth/oidc/callback?state=x&code=y",
        &web(&app),
        "",
    )
    .await;
    assert_eq!(
        header_text(&headers, "location"),
        Some("/#sso-error=expired")
    );
    let (code, refused) = call(
        &app,
        "POST",
        "/api/auth/register",
        &web(&app),
        r#"{"grant": "nothing"}"#,
    )
    .await;
    assert_eq!(
        (code, refused["detail"].as_str()),
        (StatusCode::BAD_REQUEST, Some("expired"))
    );
    let configured = start_with(
        state.path(),
        &[
            ("oidc_issuer", "https://idp.invalid"),
            ("oidc_client_id", "sealskin"),
            ("saml_metadata_url", "https://idp.invalid/md"),
        ],
    );
    for path in ["/api/auth/oidc/login", "/api/auth/saml/login"] {
        let (code, headers, _) = call_full(&configured, "GET", path, &web(&configured), "").await;
        assert_eq!(
            (code, header_text(&headers, "location")),
            (StatusCode::SEE_OTHER, Some("/#sso-error=failed")),
            "{path}"
        );
    }
    let (code, _) = call(
        &configured,
        "POST",
        "/api/auth/oidc/backchannel-logout",
        &web(&configured),
        "",
    )
    .await;
    assert_eq!(code, StatusCode::BAD_REQUEST);
    let (code, refused) = call(
        &configured,
        "GET",
        "/api/auth/saml/slo",
        &web(&configured),
        "",
    )
    .await;
    assert_eq!(
        (code, refused["detail"].as_str()),
        (StatusCode::BAD_REQUEST, Some("failed"))
    );
    let (code, headers, _) = call_full(
        &configured,
        "GET",
        "/api/auth/saml/done?ticket=x",
        &web(&configured),
        "",
    )
    .await;
    assert_eq!(
        (code, header_text(&headers, "location")),
        (StatusCode::SEE_OTHER, Some("/#sso-error=expired"))
    );
}

/// The Firefox entry of the test store, as `STORE_APP` holds it.
fn store_app() -> Value {
    json!({
        "id": "firefox", "name": "Firefox", "logo": "https://example.invalid/firefox.png",
        "url": "https://example.invalid/firefox", "provider": "docker",
        "provider_config": {
            "image": "lscr.io/linuxserver/firefox:latest", "port": 3000, "nvidia_support": true,
            "dri3_support": true, "type": "browser", "url_support": true, "open_support": false,
            "extensions": [["html", "htm"], "pdf"], "autostart": false,
        },
    })
}

/// A server whose `Test Store` holds the Firefox entry, as `store_with_firefox` makes one.
async fn with_test_store(state: &Path) -> Shared {
    let stores_file = state.join("storage/app_stores_path");
    std::fs::create_dir_all(stores_file.parent().expect("a parent")).expect("a directory");
    let listed = json!([{ "name": "Test Store", "url": "https://example.invalid/apps.yml" }]);
    crate::persistence::write_yaml(&stores_file, &listed).expect("written");
    let app = start(state);
    let cache = app
        .catalog
        .read()
        .await
        .cache_file("Test Store")
        .expect("a cache file");
    std::fs::create_dir_all(cache.parent().expect("a parent")).expect("a directory");
    std::fs::write(&cache, format!("apps:\n- {}\n", store_app())).expect("written");
    app.catalog.write().await.load_entries();
    app
}

/// An installation under `id` of the first entry the administrator is offered.
async fn install_body(app: &Shared, state: &Path, id: &str) -> String {
    let available = "/api/admin/apps/available?store_name=Test%20Store";
    let (status, entries) = call(app, "GET", available, &boss(app, state), "").await;
    assert_eq!(status, StatusCode::OK, "{entries}");
    let mut body = entries[0].clone();
    for (name, value) in [
        ("id", json!(id)),
        ("source", json!("Test Store")),
        ("source_app_id", json!("firefox")),
        ("home_directories", json!(true)),
        ("users", json!(["all"])),
        ("groups", json!([])),
        ("app_template", json!("Default")),
    ] {
        body[name] = value;
    }
    body.to_string()
}

/// The root key's requests on the plain lane: the administrator's.
fn boss(app: &Shared, state: &Path) -> Vec<(&'static str, String)> {
    let mut headers = app_lane(app, &root_key(state), "other", "203.0.113.1");
    headers.push(("content-type", "application/json".into()));
    headers
}

#[tokio::test]
async fn gpu_options_are_refreshed_when_offered() {
    let state = tempfile::tempdir().expect("a directory");
    let app = start_with(state.path(), &[("default_provider", "docker")]);
    // What the engine's refresh found: Docker keeps the render nodes it read at the start.
    *app.gpus.write().expect("the GPUs") = vec![crate::server::Gpu {
        device: "gpu-l40s".into(),
        driver: "nvidia".into(),
        model: None,
        index: None,
        offered: None,
    }];
    let (status, data) = call(
        &app,
        "POST",
        "/api/admin/data",
        &boss(&app, state.path()),
        "{}",
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{data}");
    let devices: Vec<&Value> = data["gpus"]
        .as_array()
        .expect("GPUs")
        .iter()
        .map(|gpu| &gpu["device"])
        .collect();
    assert_eq!(devices, [&json!("gpu-l40s")]);
}

#[tokio::test]
async fn idempotency_key_replays_without_reexecuting() {
    let state = tempfile::tempdir().expect("a directory");
    let app = with_test_store(state.path()).await;
    let mut headers = boss(&app, state.path());
    headers.push((
        "x-idempotency-key",
        "11111111-2222-3333-4444-555555555555".into(),
    ));
    let body = install_body(&app, state.path(), "inst-idem").await;
    let first = call(&app, "POST", "/api/admin/apps/installed", &headers, &body).await;
    let second = call(&app, "POST", "/api/admin/apps/installed", &headers, &body).await;
    assert_eq!(first.0, StatusCode::CREATED, "{}", first.1);
    assert_eq!(second, first);
    let (status, listing) = call(
        &app,
        "GET",
        "/api/admin/apps/installed",
        &boss(&app, state.path()),
        "",
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let installed = listing.as_array().expect("apps").iter();
    assert_eq!(installed.filter(|app| app["id"] == "inst-idem").count(), 1);
}

#[tokio::test]
async fn template_editors_keep_docker_settings_to_administrators() {
    let state = tempfile::tempdir().expect("a directory");
    let app = start(state.path());
    let key_of = |name: &str, edit: bool| {
        let mut directory = app.users.write().expect("the users");
        let settings = json!({ "edit_templates": edit });
        directory
            .create_user(name, Some(""), settings.as_object().expect("an object"))
            .expect("made");
        let (key, _) = app
            .keys
            .lock()
            .expect("the keys")
            .create(&directory, name, name, None, "")
            .expect("written")
            .expect("made");
        let mut headers = app_lane(&app, &key, "other", "203.0.113.1");
        headers.push(("content-type", "application/json".into()));
        headers
    };
    let (editor, plain, boss) = (
        key_of("editor", true),
        key_of("plain", false),
        boss(&app, state.path()),
    );
    let templates = "/api/admin/apps/templates";
    let ask = |who: &[(&'static str, String)], method: &str, path: &str, body: Value| {
        let (app, who) = (app.clone(), who.to_vec());
        let (method, path) = (method.to_owned(), path.to_owned());
        async move {
            let body = if body.is_null() {
                String::new()
            } else {
                body.to_string()
            };
            call(&app, &method, &path, &who, &body).await
        }
    };
    let save = |who: &[(&'static str, String)], name: &str, settings: Value| {
        ask(
            who,
            "POST",
            templates,
            json!({ "name": name, "settings": settings }),
        )
    };
    let delete = |who: &[(&'static str, String)], name: &str| {
        ask(who, "DELETE", &format!("{templates}/{name}"), Value::Null)
    };
    assert_eq!(
        ask(&plain, "GET", templates, Value::Null).await.0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        ask(&editor, "GET", templates, Value::Null).await.0,
        StatusCode::OK
    );
    assert_eq!(
        ask(&editor, "GET", "/api/admin/apps/stores", Value::Null)
            .await
            .0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        save(&editor, "Team", json!({"TITLE": "Team"})).await.0,
        StatusCode::CREATED
    );
    for refused in [
        json!({"DOCKER_PRIVILEGED": "true"}),
        json!({"KUBERNETES_POD_TEMPLATE": "cad"}),
    ] {
        assert_eq!(
            save(&editor, "Team", refused).await.0,
            StatusCode::FORBIDDEN
        );
    }
    let placed = json!({"KUBERNETES_POD_TEMPLATE": "../secrets/sealskin"});
    assert_eq!(
        save(&boss, "Placed", placed).await.0,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    let placed = json!({"KUBERNETES_POD_TEMPLATE": "cad"});
    assert_eq!(save(&boss, "Placed", placed).await.0, StatusCode::CREATED);
    assert_eq!(delete(&editor, "Placed").await.0, StatusCode::FORBIDDEN);
    assert_eq!(delete(&boss, "Placed").await.0, StatusCode::NO_CONTENT);

    // A pod overlay is an administrator's, held to the fields SealSkin takes; an editor saves it
    // as it is.
    let overlay = "spec:\n  runtimeClassName: gvisor\n  containers:\n  - name: app\n    resources: {limits: {memory: 4Gi}}\n";
    let refused = json!({"KUBERNETES_POD_OVERLAY": "spec: {volumes: [{name: s, secret: {secretName: tls}}]}"});
    let (status, body) = save(&boss, "Overlaid", refused).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(
        body["detail"].to_string().contains("spec.volumes"),
        "{body}"
    );
    let broken = json!({"KUBERNETES_POD_OVERLAY": "spec: ["});
    assert_eq!(
        save(&boss, "Overlaid", broken).await.0,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    let overlaid = json!({"KUBERNETES_POD_OVERLAY": overlay});
    assert_eq!(
        save(&editor, "Team", overlaid.clone()).await.0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        save(&boss, "Overlaid", overlaid).await.0,
        StatusCode::CREATED
    );
    let (status, saved) = save(&editor, "Overlaid", json!({"TITLE": "Kept"})).await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(
        saved["settings"],
        json!({"TITLE": "Kept", "KUBERNETES_POD_OVERLAY": overlay})
    );
    let same = json!({"TITLE": "Again", "KUBERNETES_POD_OVERLAY": overlay});
    assert_eq!(save(&editor, "Overlaid", same).await.0, StatusCode::CREATED);
    let flattened = json!({"TITLE": "Again", "KUBERNETES_POD_OVERLAY": overlay.replace('\n', " ")});
    assert_eq!(
        save(&editor, "Overlaid", flattened.clone()).await.0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        save(&boss, "Overlaid", flattened).await.0,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    assert_eq!(delete(&boss, "Overlaid").await.0, StatusCode::NO_CONTENT);

    let devices = "/dev/dri/renderD128";
    assert_eq!(
        save(&boss, "Hosted", json!({"DOCKER_DEVICES": devices}))
            .await
            .0,
        StatusCode::CREATED
    );
    let (status, saved) = save(&editor, "Hosted", json!({"TITLE": "Kept"})).await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(
        saved["settings"],
        json!({"TITLE": "Kept", "DOCKER_DEVICES": devices})
    );
    let changed = json!({"TITLE": "Kept", "DOCKER_DEVICES": "/dev/dri/renderD129"});
    assert_eq!(
        save(&editor, "Hosted", changed).await.0,
        StatusCode::FORBIDDEN
    );
    let same = json!({"TITLE": "Again", "DOCKER_DEVICES": devices});
    assert_eq!(save(&editor, "Hosted", same).await.0, StatusCode::CREATED);

    // Nor what the container would run as it starts, under any of its names.
    for name in [
        "S6_STAGE2_HOOK",
        "LD_PRELOAD",
        "BASH_ENV",
        "PATH",
        "FILE__PASSWORD",
    ] {
        let (status, _) = save(&editor, "Team", json!({ name: "/tmp/x" })).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{name}");
    }
    assert_eq!(
        save(&boss, "Hooked", json!({"S6_STAGE2_HOOK": "/x"}))
            .await
            .0,
        StatusCode::CREATED
    );
    let (status, saved) = save(&editor, "Hooked", json!({"TITLE": "Kept"})).await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(
        saved["settings"],
        json!({"TITLE": "Kept", "S6_STAGE2_HOOK": "/x"})
    );
    assert_eq!(delete(&editor, "Hooked").await.0, StatusCode::FORBIDDEN);
    assert_eq!(delete(&boss, "Hooked").await.0, StatusCode::NO_CONTENT);

    assert_eq!(delete(&editor, "Hosted").await.0, StatusCode::FORBIDDEN);
    for twin in ["hosted", "HOSTED"] {
        assert_eq!(
            save(&editor, twin, json!({"TITLE": "Twin"})).await.0,
            StatusCode::CONFLICT
        );
        assert_eq!(save(&boss, twin, json!({})).await.0, StatusCode::CONFLICT);
        assert_eq!(delete(&editor, twin).await.0, StatusCode::NOT_FOUND);
    }
    let (_, listed) = ask(&boss, "GET", templates, Value::Null).await;
    let listed: Vec<&Value> = listed.as_array().expect("templates").iter().collect();
    assert!(!listed.iter().any(|template| template["name"] == "hosted"));
    let hosted = listed
        .iter()
        .find(|template| template["name"] == "Hosted")
        .expect("Hosted");
    assert_eq!(hosted["settings"]["DOCKER_DEVICES"], devices);
    assert_eq!(delete(&editor, "Team").await.0, StatusCode::NO_CONTENT);
    assert_eq!(delete(&boss, "Hosted").await.0, StatusCode::NO_CONTENT);
    let (status, data) = ask(&boss, "POST", STATUS_PATH, json!({})).await;
    assert_eq!(
        (status, &data["settings"]["edit_templates"]),
        (StatusCode::OK, &json!(false))
    );
}

#[tokio::test]
async fn handshake_bodies_are_bounded() {
    let state = tempfile::tempdir().expect("a directory");
    let app = start(state.path());
    let typed = [("content-type", "application/json".to_owned())];
    let exchange = |body: String| {
        let (app, typed) = (app.clone(), typed.clone());
        async move {
            call(&app, "POST", "/api/handshake/exchange", &typed, &body)
                .await
                .0
        }
    };
    let key = |length: usize| json!({ "encrypted_session_key": "A".repeat(length) }).to_string();
    assert_eq!(exchange(key(20_000)).await, StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(exchange(key(2000)).await, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(
        exchange("{".repeat(100)).await,
        StatusCode::UNPROCESSABLE_ENTITY
    );
}

#[tokio::test]
async fn an_app_store_is_repointed_and_removed_by_administrators() {
    let document = format!("apps:\n- {}\n", store_app());
    let (port, asked) = crate::fetch::tests::listener(vec![
        ("/first.yml", 200, "text/yaml", document.into_bytes()),
        ("/down.yml", 404, "text/plain", Vec::new()),
        (
            "/other.yml",
            200,
            "text/yaml",
            b"not: [a, catalogue".to_vec(),
        ),
    ])
    .await;
    let at = |path: &str| format!("http://127.0.0.1:{port}{path}");
    let state = tempfile::tempdir().expect("a directory");
    let app = with_test_store(state.path()).await;
    let cache = app
        .catalog
        .read()
        .await
        .cache_file("Test Store")
        .expect("a cache file");
    let editor = {
        let mut directory = app.users.write().expect("the users");
        let settings = json!({ "edit_templates": true });
        directory
            .create_user("editor", Some(""), settings.as_object().expect("an object"))
            .expect("made");
        let (key, _) = app
            .keys
            .lock()
            .expect("the keys")
            .create(&directory, "editor", "editor", None, "")
            .expect("written")
            .expect("made");
        let mut headers = app_lane(&app, &key, "other", "203.0.113.1");
        headers.push(("content-type", "application/json".into()));
        headers
    };
    let boss = boss(&app, state.path());
    let ask = |who: &[(&'static str, String)], method: &str, path: &str, body: Value| {
        let (app, who) = (app.clone(), who.to_vec());
        let (method, path) = (method.to_owned(), path.to_owned());
        async move {
            let body = if body.is_null() {
                String::new()
            } else {
                body.to_string()
            };
            call(&app, &method, &path, &who, &body).await
        }
    };
    let (stores, ours) = (
        "/api/admin/apps/stores",
        "/api/admin/apps/stores/Test%20Store",
    );
    let first = at("/first.yml");
    // Only an administrator may change a store.
    assert_eq!(
        ask(&editor, "PUT", ours, json!({"url": first})).await.0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        ask(&editor, "DELETE", ours, Value::Null).await.0,
        StatusCode::FORBIDDEN
    );
    let nowhere = "/api/admin/apps/stores/Nowhere";
    assert_eq!(
        ask(&boss, "PUT", nowhere, json!({"url": first})).await.0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        ask(&boss, "DELETE", nowhere, Value::Null).await.0,
        StatusCode::NOT_FOUND
    );
    for body in [json!({}), json!({"url": "  "})] {
        assert_eq!(
            ask(&boss, "PUT", ours, body).await.0,
            StatusCode::UNPROCESSABLE_ENTITY
        );
    }
    // A new address is fetched before it is taken, and the name stays.
    let (status, store) = ask(&boss, "PUT", ours, json!({"url": first})).await;
    assert_eq!(
        (status, store),
        (StatusCode::OK, json!({"name": "Test Store", "url": first}))
    );
    let paths = || -> Vec<String> {
        asked
            .lock()
            .expect("the notes")
            .iter()
            .map(|(path, _)| path.clone())
            .collect()
    };
    assert_eq!(paths(), ["/first.yml"]);
    let kept = json!([{"name": "Test Store", "url": first}]);
    assert_eq!(ask(&boss, "GET", stores, Value::Null).await.1, kept);
    // An address that fails, or holds no catalogue, leaves the store and its catalogue as they
    // were.
    let (status, error) = ask(&boss, "PUT", ours, json!({"url": at("/down.yml")})).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(
        error["detail"]
            .to_string()
            .contains(&format!("127.0.0.1:{port}")),
        "{error}"
    );
    let other = json!({"url": at("/other.yml")});
    assert_eq!(
        ask(&boss, "PUT", ours, other).await.0,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    assert_eq!(ask(&boss, "GET", stores, Value::Null).await.1, kept);
    // A store an installed app comes from stays until the app goes.
    let body = install_body(&app, state.path(), "inst-1").await;
    let (status, installed) = call(&app, "POST", "/api/admin/apps/installed", &boss, &body).await;
    assert_eq!(status, StatusCode::CREATED, "{installed}");
    let (status, refused) = ask(&boss, "DELETE", ours, Value::Null).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert!(
        refused["detail"].to_string().contains("1 installed app"),
        "{refused}"
    );
    let gone = "/api/admin/apps/installed/inst-1";
    assert_eq!(
        ask(&boss, "DELETE", gone, Value::Null).await.0,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        ask(&boss, "DELETE", ours, Value::Null).await.0,
        StatusCode::NO_CONTENT
    );
    assert_eq!(ask(&boss, "GET", stores, Value::Null).await.1, json!([]));
    assert!(!cache.exists());
}

#[tokio::test]
async fn a_body_that_is_no_json_is_refused_before_the_caller_is_signed_in() {
    let state = tempfile::tempdir().expect("a directory");
    let app = start(state.path());
    let typed = [("content-type", "application/json".to_owned())];
    let (code, refused) = call(&app, "POST", "/api/keys", &typed, "{bad").await;
    assert_eq!(code, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(refused["detail"].is_array(), "{refused}");
    let (code, _) = call(&app, "POST", "/api/keys", &typed, r#"{"name": ""}"#).await;
    assert_eq!(
        code,
        StatusCode::UNAUTHORIZED,
        "a model's refusal waits for the sign-in"
    );
}

#[test]
fn an_edit_of_a_record_is_told_from_this_server_s_own_write() {
    let dir = tempfile::tempdir().expect("a directory");
    let file = dir.path().join("installed_apps.yml");
    let groups = dir.path().join("groups");
    std::fs::create_dir_all(&groups).expect("a folder");
    let targets = vec![
        (file.clone(), "installed_apps.yml"),
        (groups.clone(), "groups/"),
    ];
    let keys = |changed: &[&Path]| {
        let changed = changed.iter().map(|path| path.to_path_buf()).collect();
        let mut keys: Vec<String> = super::changed_keys(&targets, &changed)
            .into_iter()
            .collect();
        keys.sort();
        keys
    };
    crate::persistence::write_bytes(&file, b"[]\n").expect("written");
    assert!(keys(&[&file]).is_empty(), "the server's own write");
    std::fs::write(&file, b"- id: x\n").expect("edited");
    assert_eq!(keys(&[&file]), ["installed_apps.yml"]);
    let member = groups.join("staff.yml");
    assert_eq!(keys(&[&member, &file]), ["groups/", "installed_apps.yml"]);
    assert!(keys(&[&dir.path().join("other.yml")]).is_empty());
}

/// The routes of `tests/parity/routes.json`, each as its method and its path with every
/// parameter written `{}`, a parameter that takes the rest of the path `{*}`.
fn listed_routes() -> Vec<(String, String)> {
    let listed: Vec<Value> =
        serde_json::from_str(include_str!("../../../../tests/parity/routes.json"))
            .expect("the routes");
    let parameter = regex::Regex::new(r"\{[^}:]+(:[a-z]+)?\}").expect("a pattern");
    listed
        .iter()
        .map(|route| {
            let path = parameter.replace_all(
                route["path"].as_str().expect("a path"),
                |found: &regex::Captures| {
                    if found.get(1).is_some_and(|kind| kind.as_str() == ":path") {
                        "{*}"
                    } else {
                        "{}"
                    }
                },
            );
            (
                route["method"].as_str().expect("a method").to_owned(),
                path.into_owned(),
            )
        })
        .collect()
}

/// The routes the router's sources declare, as [`listed_routes`] writes them: `ANY` for a
/// route of `any`, whose handler answers the methods itself.
fn declared_routes() -> Vec<(String, String)> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = vec![root.join("api.rs")];
    let mut folders = vec![root.join("api")];
    while let Some(folder) = folders.pop() {
        for entry in std::fs::read_dir(folder).expect("a folder") {
            let path = entry.expect("an entry").path();
            if path.is_dir() {
                folders.push(path);
            } else if path.extension().is_some_and(|extension| extension == "rs")
                && path.file_stem().is_some_and(|stem| stem != "tests")
            {
                files.push(path);
            }
        }
    }
    let parameter = regex::Regex::new(r"\{(\*?)[^}]+\}").expect("a pattern");
    let method =
        regex::Regex::new(r"(?:^|[\s.:])(get|post|put|delete|patch|any)\(").expect("a pattern");
    let mut routes = Vec::new();
    for file in files {
        let text = std::fs::read_to_string(&file).expect("a source");
        let text = text
            .split("#[cfg(test)]\nmod tests {")
            .next()
            .unwrap_or_default();
        for (start, _) in text.match_indices(".route(") {
            let rest = &text[start + ".route(".len()..];
            let mut depth = 1;
            let end = rest
                .char_indices()
                .find(|(_, character)| {
                    depth += match character {
                        '(' => 1,
                        ')' => -1,
                        _ => 0,
                    };
                    depth == 0
                })
                .expect("a closing parenthesis")
                .0;
            let (path, chain) = rest[..end].split_once(',').expect("a path and a handler");
            let path = path.trim();
            let path = path.strip_prefix('"').map_or_else(
                || {
                    let constant = format!("const {path}: &str = \"");
                    let value = text.split_once(&constant).expect("the path's constant").1;
                    value.split_once('"').expect("a string").0.to_owned()
                },
                |literal| literal.trim_end_matches('"').to_owned(),
            );
            let path = parameter.replace_all(
                &path,
                |found: &regex::Captures| {
                    if found[1].is_empty() { "{}" } else { "{*}" }
                },
            );
            // A `fallback` serves the methods the route does not name, as the UI's files do.
            let chain = chain.split(".fallback(").next().unwrap_or_default();
            for found in method.captures_iter(chain) {
                routes.push((found[1].to_uppercase(), path.clone().into_owned()));
            }
        }
    }
    routes
}

#[test]
fn the_parity_harness_lists_every_route() {
    let listed = listed_routes();
    let mut declared: Vec<(String, String)> = Vec::new();
    for (method, path) in declared_routes() {
        // A static segment axum tries before a parameter, where Starlette takes the parameter's
        // route listed first: the same answer, the handler naming the segment's value.
        let path = match path.as_str() {
            "/api/keys/wake" if method == "DELETE" => "/api/keys/{}".to_owned(),
            "/api/admin/vpn/import" | "/api/admin/vpn/mesh" if method != "POST" => {
                "/api/admin/vpn/{}".to_owned()
            }
            // Starlette's `path` takes an empty rest too.
            "/peer/store/" => "/peer/store/{*}".to_owned(),
            _ => path,
        };
        if method == "ANY" {
            let methods: Vec<&String> = listed
                .iter()
                .filter(|(_, listed)| *listed == path)
                .map(|(method, _)| method)
                .collect();
            assert!(!methods.is_empty(), "routes.json does not list {path}");
            declared.extend(
                methods
                    .into_iter()
                    .map(|method| (method.clone(), path.clone())),
            );
        } else {
            declared.push((method, path));
        }
    }
    declared.sort();
    declared.dedup();
    let mut listed = listed;
    listed.sort();
    let missing: Vec<_> = listed
        .iter()
        .filter(|route| !declared.contains(route))
        .collect();
    let unlisted: Vec<_> = declared
        .iter()
        .filter(|route| !listed.contains(route))
        .collect();
    assert!(
        missing.is_empty() && unlisted.is_empty(),
        "routes.json lists routes the router lacks: {missing:?}; the router has routes routes.json does not list: {unlisted:?}"
    );
}

const SESSION_PAGE: &str = "checks the session's cookie or a collaborator's itself";
const SIGN_IN: &str =
    "a step of a sign-in, which checks the provider's answer or the browser's binding itself";
const SAML_LOGOUT: &str = "checks the provider's signed logout request itself";

/// Every route that takes no credential, as `routes.json` lists it, and why.
const PUBLIC: &[(&str, &str, &str)] = &[
    (
        "POST",
        "/api/handshake/initiate",
        "opens the encrypted lane a key-file client signs in over",
    ),
    (
        "POST",
        "/api/handshake/exchange",
        "opens the encrypted lane a key-file client signs in over",
    ),
    (
        "GET",
        "/api/logos/{name}",
        "this node's copies of the logos stores name, by a hash it handed out",
    ),
    (
        "GET",
        "/room/{session_id:uuid}",
        "checks the session's, the controller's, a viewer's, or an invite token itself",
    ),
    (
        "WS",
        "/ws/room/{session_id:uuid}",
        "checks the controller's or a viewer's token itself",
    ),
    (
        "GET",
        "/{session_id:uuid}/",
        "exchanges the session's one-time access token itself",
    ),
    ("GET", "/{session_id:uuid}/manifest.json", SESSION_PAGE),
    ("GET", "/{session_id:uuid}/icon.png", SESSION_PAGE),
    ("GET", "/{session_id:uuid}/icon-512.png", SESSION_PAGE),
    ("GET", "/{session_id:uuid}/favicon.ico", SESSION_PAGE),
    (
        "GET",
        "/public/{share_id}",
        "a public share, or the password prompt of a protected one",
    ),
    (
        "POST",
        "/public/{share_id}",
        "checks a protected share's password itself",
    ),
    (
        "GET",
        "/public/download/{token}",
        "checks the one-time token a share's password bought itself",
    ),
    (
        "GET",
        "/api/ui/template_schema",
        "the template editor's setting definitions, the same for everyone",
    ),
    (
        "GET",
        "/api/ui/version",
        "the server's version, for a client to check it speaks the same protocol",
    ),
    ("GET", "/", "the web app's page, which signs in itself"),
    ("GET", "/ui/", "sends the web app's old address to `/`"),
    (
        "GET",
        "/ui/index.html",
        "sends the web app's old address to `/`",
    ),
    (
        "GET",
        "/ui/manifest.webmanifest",
        "the web app's manifest, for installing it",
    ),
    (
        "GET",
        "/ui/opensearch.xml",
        "the web app's search engine description",
    ),
    ("GET", "/ui/{path:path}", "the web app's files"),
    (
        "GET",
        "/app/{app_id}",
        "sends an application's address to the one with its trailing slash",
    ),
    (
        "GET",
        "/app/{app_id}/",
        "an application's page, which signs in itself",
    ),
    (
        "GET",
        "/app/{app_id}/icon.png",
        "an application's icon, which an installing browser asks for without the sign-in",
    ),
    ("GET", "/api/auth/config", "the sign-ins this server offers"),
    (
        "GET",
        "/api/auth/proxy",
        "what a request carried, for the check of the reverse proxy in front",
    ),
    ("GET", "/api/auth/oidc/login", SIGN_IN),
    ("GET", "/api/auth/oidc/callback", SIGN_IN),
    (
        "POST",
        "/api/auth/oidc/backchannel-logout",
        "checks the provider's signed logout token itself",
    ),
    (
        "GET",
        "/api/auth/oidc/frontchannel-logout",
        "ends the sign-ins of the session the provider's issuer and session id name",
    ),
    ("GET", "/api/auth/saml/login", SIGN_IN),
    ("POST", "/api/auth/saml/acs", SIGN_IN),
    ("GET", "/api/auth/saml/done", SIGN_IN),
    (
        "GET",
        "/api/auth/saml/metadata",
        "the metadata an administrator registers this server with",
    ),
    ("GET", "/api/auth/saml/slo", SAML_LOGOUT),
    ("POST", "/api/auth/saml/slo", SAML_LOGOUT),
    (
        "POST",
        "/api/auth/register",
        "starts the sign-in a provider's grant names, in the browser that went through it",
    ),
    ("POST", "/api/auth/key", "checks the root key itself"),
    (
        "POST",
        "/api/auth/signout",
        "ends the sign-in the caller's own cookie names",
    ),
    (
        "GET",
        "/api/branding/logo",
        "the brand's logo, which the sign-in page shows",
    ),
    (
        "GET",
        "/api/branding/wallpaper",
        "the brand's wallpaper, which the sign-in page shows",
    ),
    (
        "GET",
        "/api/dashboard/icons/{name}",
        "an uploaded dashboard icon, which an `<img>` loads",
    ),
    (
        "POST",
        "/peer/join",
        "checks the peer listener and the proof of an administrator's join code itself",
    ),
];

/// Which credential a route refused a request without any for: none where it took the request.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Guard {
    /// A user's: the sealed lane's session, or a sign-in.
    User,
    /// The proxy's secret.
    Proxy,
    /// Another node's signature.
    Peer,
}

/// The guard whose refusal an answer is.
fn guard_of(status: StatusCode, answer: &Value) -> Option<Guard> {
    match (status.as_u16(), answer["detail"].as_str()) {
        (400, Some(SESSION_REQUIRED)) | (401, Some("Authorization header missing or invalid")) => {
            Some(Guard::User)
        }
        (403, Some("Forbidden.")) => Some(Guard::Proxy),
        (401, Some("Not a peer request.")) => Some(Guard::Peer),
        _ => None,
    }
}

/// Every route of `routes.json` with the guard that refuses it a request with no credential.
async fn guarded_routes(app: &Shared) -> Vec<(String, String, Option<Guard>)> {
    let listed: Vec<Value> =
        serde_json::from_str(include_str!("../../../../tests/parity/routes.json"))
            .expect("the routes");
    let parameter = regex::Regex::new(r"\{[^}]+\}").expect("a pattern");
    let mut routes = Vec::new();
    for route in listed {
        let method = route["method"].as_str().expect("a method");
        let template = route["path"].as_str().expect("a path");
        let path = parameter.replace_all(template, |found: &regex::Captures| {
            if found[0].ends_with(":uuid}") {
                "0b000000-0000-4000-8000-000000000001"
            } else {
                "x"
            }
        });
        let sent = if method == "WS" { "GET" } else { method };
        let (status, answer) = call(app, sent, &path, &[], "").await;
        routes.push((
            method.to_owned(),
            template.to_owned(),
            guard_of(status, &answer),
        ));
    }
    routes
}

#[tokio::test]
async fn every_route_takes_a_credential_but_the_public_ones() {
    let state = tempfile::tempdir().expect("a directory");
    let app = start(state.path());
    let open: Vec<(String, String)> = guarded_routes(&app)
        .await
        .into_iter()
        .filter(|(_, _, guard)| guard.is_none())
        .map(|(method, path, _)| (method, path))
        .collect();
    let listed: Vec<(String, String)> = PUBLIC
        .iter()
        .map(|(method, path, _)| ((*method).to_owned(), (*path).to_owned()))
        .collect();
    let unlisted: Vec<_> = open
        .iter()
        .filter(|route| !listed.contains(route))
        .collect();
    assert!(
        unlisted.is_empty(),
        "Routes anyone may call that PUBLIC does not list: {unlisted:?}"
    );
    let stale: Vec<_> = listed
        .iter()
        .filter(|route| !open.contains(route))
        .collect();
    assert!(
        stale.is_empty(),
        "PUBLIC lists routes the server does not answer without a credential: {stale:?}"
    );
}

#[tokio::test]
async fn every_change_by_a_proxys_administrator_waits_for_the_proxy_to_be_confirmed() {
    use super::proxy_auth::tests::{entrance, guarded_since, named, node};
    let state = tempfile::tempdir().expect("a directory");
    let plain = start(state.path());
    let routes = guarded_routes(&plain).await;
    // A check a moment ago found a guard that is gone now.
    let (port, _) = entrance("passes_on").await;
    let state = tempfile::tempdir().expect("a directory");
    let app = node(state.path(), port, &[]);
    app.users
        .write()
        .expect("the users")
        .ensure_user("alice", "proxy", "", &["admins".into()], true, false)
        .expect("a user");
    let mut headers = named(&app);
    headers.retain(|(name, _)| *name != "remote-groups");
    headers.push(("remote-groups", "admins".into()));
    let parameter = regex::Regex::new(r"\{[^}]+\}").expect("a pattern");
    let mut reads = Vec::new();
    for (method, template, guard) in routes {
        if guard != Some(Guard::User) || ["GET", "WS"].contains(&method.as_str()) {
            continue;
        }
        let path = parameter.replace_all(&template, "0b000000-0000-4000-8000-000000000001");
        guarded_since(&app, 1.0);
        let (status, answer) = call(&app, &method, &path, &headers, "{}").await;
        let confirmed = status == StatusCode::FORBIDDEN
            && answer["detail"]
                .as_str()
                .is_some_and(|why| why.contains("visitor can write"));
        if !confirmed {
            reads.push(format!("{method} {template} {status} {answer}"));
        }
    }
    let listed: Vec<String> = super::credentials::READS
        .iter()
        .map(|path| format!("POST {path}"))
        .collect();
    let slipped: Vec<_> = reads
        .iter()
        .filter(|route| {
            !listed
                .iter()
                .any(|read| route.starts_with(&format!("{read} ")))
        })
        .collect();
    assert!(
        slipped.is_empty(),
        "Changes that do not wait for the proxy to be confirmed: {slipped:#?}"
    );
    assert_eq!(
        reads.len(),
        listed.len(),
        "READS lists a route that is none"
    );
}

#[tokio::test]
async fn the_proxy_refuses_clients_every_prefix_of_the_proxys_and_the_nodes_routes() {
    let state = tempfile::tempdir().expect("a directory");
    let app = start(state.path());
    let routes = guarded_routes(&app).await;
    let prefixes = |guard: Guard| -> Vec<String> {
        let mut prefixes: Vec<String> = routes
            .iter()
            .filter(|(_, _, refused)| *refused == Some(guard))
            .map(|(_, path, _)| format!("/{}", path.split('/').nth(1).unwrap_or_default()))
            .collect();
        prefixes.dedup();
        prefixes
    };
    let (proxy_only, peer_only) = (prefixes(Guard::Proxy), prefixes(Guard::Peer));
    assert!(!proxy_only.is_empty() && !peer_only.is_empty());
    let proxy_only: Vec<&str> = proxy_only.iter().map(String::as_str).collect();
    let peer_only: Vec<&str> = peer_only.iter().map(String::as_str).collect();
    crate::server::tests::assert_the_proxy_refuses(&proxy_only, &peer_only);
}

#[tokio::test]
async fn the_internal_routes_answer_the_proxys_sub_requests_alone() {
    let state = tempfile::tempdir().expect("a directory");
    let app = start(state.path());
    let sid = "3487533d-0e2d-47e1-a1a9-9620aee90512";
    for (secret, status) in [
        (None, StatusCode::FORBIDDEN),
        (Some("not-it".to_owned()), StatusCode::FORBIDDEN),
        (Some(app.proxy_secret.clone()), StatusCode::OK),
    ] {
        let headers: Vec<(&str, String)> = secret
            .into_iter()
            .map(|secret| ("x-sealskin-secret", secret))
            .chain([("x-forwarded-for", "203.0.113.9".to_owned())])
            .collect();
        let (code, _) = call(&app, "GET", &format!("/internal/route/{sid}"), &headers, "").await;
        assert_eq!(code, status);
        let (code, _) = call(
            &app,
            "GET",
            &format!("/internal/resolve_session/{sid}"),
            &headers,
            "",
        )
        .await;
        let missing = if status == StatusCode::OK {
            StatusCode::NOT_FOUND
        } else {
            status
        };
        assert_eq!(code, missing);
    }
}

#[tokio::test]
async fn root_signs_in_with_the_key_and_the_plain_lane_needs_the_proxy_and_the_apps_own_origin() {
    const ROOT_KEY: &str = "a-root-key-for-the-tests";
    let state = tempfile::tempdir().expect("a directory");
    let app = start_with(state.path(), &[("root_key", ROOT_KEY)]);
    let body = |key: &str| json!({ "key": key }).to_string();
    let plain = vec![("content-type", "application/json".to_owned())];
    assert_eq!(
        call(&app, "POST", "/api/auth/key", &plain, &body(ROOT_KEY))
            .await
            .0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        call(&app, "POST", "/api/auth/key", &web(&app), &body("wrong"))
            .await
            .0,
        StatusCode::FORBIDDEN
    );
    let (status, headers, _) =
        call_full(&app, "POST", "/api/auth/key", &web(&app), &body(ROOT_KEY)).await;
    assert_eq!(status, StatusCode::OK);
    let set = header_text(&headers, "set-cookie")
        .expect("a cookie")
        .to_owned();
    assert!(
        set.contains("HttpOnly") && set.starts_with(&format!("{}=", crate::sso::SESSION_COOKIE))
    );
    let cookie = ("cookie", set.split(';').next().expect("a pair").to_owned());
    let signed = |extra: &[(&'static str, String)]| {
        let mut headers = web(&app);
        headers.retain(|(name, _)| !extra.iter().any(|(given, _)| given == name));
        headers.extend(extra.iter().cloned());
        headers.push(cookie.clone());
        headers
    };
    let (status, answer) = call(&app, "POST", STATUS_PATH, &signed(&[]), "{}").await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(
        (&answer["username"], &answer["is_admin"], &answer["via"]),
        (&json!("admin"), &json!(true), &json!("root"))
    );
    let bare = call(
        &app,
        "POST",
        STATUS_PATH,
        std::slice::from_ref(&cookie),
        "{}",
    )
    .await
    .0;
    assert!(
        matches!(bare, StatusCode::BAD_REQUEST | StatusCode::UNAUTHORIZED),
        "{bare}"
    );
    let sibling = signed(&[("sec-fetch-site", "same-site".to_owned())]);
    assert_eq!(
        call(&app, "POST", STATUS_PATH, &sibling, "{}").await.0,
        StatusCode::FORBIDDEN
    );
    let (_, overview) = call(&app, "GET", "/api/admin/cluster", &signed(&[]), "").await;
    assert_eq!(overview["store"]["kind"], json!("file"));
    assert_eq!(
        call(&app, "POST", "/api/auth/signout", &signed(&[]), "{}")
            .await
            .0,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        call(&app, "POST", STATUS_PATH, &signed(&[]), "{}").await.0,
        StatusCode::UNAUTHORIZED
    );
    let (kept, _) = crate::store::get(&app, "cluster/application_keys.yml")
        .expect("read")
        .expect("kept");
    assert!(!kept.windows(10).any(|window| window == b"a-root-key"));
}

#[tokio::test]
async fn the_address_of_a_request_is_what_this_nodes_proxy_resolved() {
    let state = tempfile::tempdir().expect("a directory");
    let app = start(state.path());
    let address = |pairs: &[(&'static str, &str)]| {
        let mut headers = HeaderMap::new();
        for (name, value) in pairs {
            headers.insert(*name, value.parse().expect("a header value"));
        }
        credentials::client_address(&app, &headers)
    };
    let secret = app.proxy_secret.clone();
    assert_eq!(
        address(&[
            ("x-sealskin-secret", &secret),
            ("x-sealskin-client", "198.51.100.7"),
            ("x-forwarded-for", "6.6.6.6"),
        ]),
        "198.51.100.7"
    );
    // A session on a network trusted whole says nothing about where a request came from.
    app.sessions
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .insert(
            "123e4567-e89b-12d3-a456-426614174000".into(),
            json!({ "ip": "10.1.2.3" }),
        );
    assert_eq!(
        address(&[
            ("x-sealskin-secret", &secret),
            ("x-sealskin-remote", "10.1.2.3"),
            ("x-sealskin-client", "198.51.100.7"),
        ]),
        "10.1.2.3"
    );
    // Past the proxy secret, the header is anyone's to write.
    assert_ne!(
        address(&[("x-sealskin-client", "198.51.100.7")]),
        "198.51.100.7"
    );
}

#[tokio::test]
async fn a_record_that_cannot_be_read_leaves_the_catch_up_to_the_next_round() {
    let state = tempfile::tempdir().expect("a state");
    let app = start(state.path());
    let path = app.settings.collaboration_profiles_path.clone();
    std::fs::write(&path, "- id: [\n").expect("written");
    assert!(!super::catch_up(&app).await, "tried again next round");
    std::fs::write(&path, "[]\n").expect("written");
    assert!(super::catch_up(&app).await);
}

/// The client of an access line, as uvicorn's `ProxyHeadersMiddleware` (trusting 127.0.0.1 and
/// ::1, as the Python server runs it) gave each peer and `X-Forwarded-For`.
#[test]
fn an_access_line_names_the_client_uvicorn_names() {
    type Case<'a> = (&'a str, &'a [&'a str], &'a str);
    let cases: &[Case] = &[
        ("10.0.0.5:4000", &["1.2.3.4"], "10.0.0.5:4000"),
        ("127.0.0.1:5000", &[], "127.0.0.1:5000"),
        ("127.0.0.1:5000", &["1.2.3.4"], "1.2.3.4:0"),
        ("127.0.0.1:5000", &["1.2.3.4:81, 127.0.0.1"], "1.2.3.4:81"),
        ("[::1]:5000", &["[2001:db8::1]:443"], "2001:db8::1:443"),
        ("127.0.0.1:5000", &["127.0.0.1, ::1"], "127.0.0.1:0"),
        ("127.0.0.1:5000", &["a:b:c"], "a:b:c:0"),
        ("127.0.0.1:5000", &["5.6.7.8", "9.9.9.9"], "9.9.9.9:0"),
        ("127.0.0.1:5000", &[""], "127.0.0.1:5000"),
    ];
    for (peer, forwarded, expected) in cases {
        let mut headers = HeaderMap::new();
        for value in *forwarded {
            headers.append("x-forwarded-for", value.parse().expect("a header value"));
        }
        let (host, port) = super::uvicorn_client(Some(peer.parse().expect("an address")), &headers)
            .expect("a client");
        assert_eq!(&format!("{host}:{port}"), expected, "{peer} {forwarded:?}");
    }
}

/// The most a route may read of anyone: what axum's extractors take.
const ANYONES_BODY_MAX: usize = 2 * 1024 * 1024;

/// The routes that read more of a body than they may of a caller who shows no credential, in
/// either encoding a body is read in: any of it where the route takes a credential.
pub(super) async fn read_of_strangers(app: &Shared) -> Vec<String> {
    let parameter = regex::Regex::new(r"\{[^}]+\}").expect("a pattern");
    let mut read_of = Vec::new();
    for (method, template, _) in guarded_routes(app).await {
        if ["GET", "WS"].contains(&method.as_str()) {
            continue;
        }
        let path = parameter.replace_all(&template, "0b000000-0000-4000-8000-000000000001");
        let open = PUBLIC
            .iter()
            .any(|(public, path, _)| *public == method && *path == template);
        for encoding in ["application/json", "application/x-www-form-urlencoded"] {
            let mut headers = web(app);
            headers.push(("content-type", encoding.to_owned()));
            let (status, read) = call_counted(app, &method, &path, &headers).await;
            let bound = match template.as_str() {
                // Told that it is not JSON before its caller is known.
                "/api/keys" => 64 * 1024 / PIECE + 1,
                _ if open => ANYONES_BODY_MAX / PIECE + 1,
                _ => 0,
            };
            if read > bound {
                read_of.push(format!("{method} {template} {encoding} {status} {read}"));
            }
        }
    }
    read_of
}

#[tokio::test]
async fn a_strangers_body_is_not_read() {
    let state = tempfile::tempdir().expect("a directory");
    let app = start(state.path());
    let read_of = read_of_strangers(&app).await;
    assert!(read_of.is_empty(), "{read_of:#?}");
    // What a route bounds itself is refused past the bound.
    let share = format!("/public/{}", crate::application_keys::random_hex(16));
    for path in ["/api/keys", share.as_str()] {
        let (status, read) = call_counted(&app, "POST", path, &web(&app)).await;
        assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE, "{path}");
        assert!(read <= 5, "{path}: {read} pieces");
    }
}
