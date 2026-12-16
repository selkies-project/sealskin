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
    }
    assert_eq!(status(cookie.clone()).await, StatusCode::OK);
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
    let off = start_with(state.path(), &[("root_sign_in", "false")]);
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
