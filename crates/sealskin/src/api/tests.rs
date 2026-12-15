// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The server's first start and a key-file client's calls, through the router as a request
//! reaches it, as the Python server's `test_application_keys.py` and `test_api_smoke.py` hold
//! them.

use super::*;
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
