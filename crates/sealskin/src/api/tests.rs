// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The server's first start and a key-file client's calls, through the router as a request
//! reaches it, as the Python server's `test_application_keys.py` and `test_api_smoke.py` hold
//! them.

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
async fn handshake(app: &Shared) -> (String, Vec<u8>) {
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
    let pem = key_file["private_key"].as_str().expect("a key");
    let PrivateKeyDer::Pkcs8(der) = PrivateKeyDer::from_pem_slice(pem.as_bytes()).expect("PEM")
    else {
        panic!("PKCS#8")
    };
    let pair = RsaKeyPair::from_pkcs8(der.secret_pkcs8_der()).expect("an RSA key");
    let now = now() as i64;
    let mut claims = json!({ "sub": "admin", "iat": now, "exp": now + 300 });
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
