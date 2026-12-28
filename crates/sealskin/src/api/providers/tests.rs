// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The identity providers' routes against a stand-in OpenID Connect provider on the loopback
//! address: the Python server's `test_sso.py`'s sign-in, grant, refresh, and token request cases.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use aws_lc_rs::rand::SystemRandom;
use aws_lc_rs::signature::{self, EcdsaKeyPair, KeyPair as _};
use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use serde_json::{Value, json};

use super::*;
use crate::api::tests::{call_full, start_with, web};
use crate::sso::SESSION_COOKIE;

#[test]
fn an_attribute_is_quoted_as_python_quotes_it() {
    assert_eq!(
        quoteattr("https://a/b?x=1&y=2"),
        "\"https://a/b?x=1&amp;y=2\""
    );
    assert_eq!(quoteattr("say \"hi\""), "'say \"hi\"'");
    assert_eq!(quoteattr("both \" and '"), "\"both &quot; and '\"");
}

/// The address of the web app the sign-in tests are asked for.
const BASE: &str = "https://sealskin.example";

/// What the stand-in's token endpoint answers a refresh with.
#[derive(Clone)]
enum Refresh {
    Answer(u16, Value),
    Down,
}

/// A stand-in identity provider serving discovery, keys, tokens, and UserInfo.
pub(crate) struct Provider {
    issuer: String,
    key: EcdsaKeyPair,
    codes: HashMap<String, (String, Value)>,
    refresh: Refresh,
    token_calls: Vec<HashMap<String, String>>,
    /// What UserInfo answers; none is published while this is `None`.
    userinfo: Option<Value>,
    /// The SAML metadata served at `/saml/metadata.xml`, and how often it was.
    saml_metadata: String,
    saml_metadata_reads: usize,
    /// The client's identifier and secret as `/token` takes them from HTTP Basic.
    client: &'static str,
    /// The grants that client may ask with, looked at before its secret, as Authentik does.
    grants: &'static [&'static str],
    /// What an answer of `/token` waits for, where it is slow.
    held: Option<Arc<tokio::sync::Notify>>,
}

fn key() -> EcdsaKeyPair {
    let document = EcdsaKeyPair::generate_pkcs8(
        &signature::ECDSA_P256_SHA256_FIXED_SIGNING,
        &SystemRandom::new(),
    )
    .expect("a key");
    EcdsaKeyPair::from_pkcs8(
        &signature::ECDSA_P256_SHA256_FIXED_SIGNING,
        document.as_ref(),
    )
    .expect("a key")
}

impl Provider {
    fn id_token(&self, claims: &Value, key: Option<&EcdsaKeyPair>) -> String {
        #[expect(clippy::cast_possible_truncation, reason = "whole seconds")]
        let now = crate::running::now() as i64;
        let mut body =
            json!({ "iss": self.issuer, "aud": "sealskin", "iat": now, "exp": now + 300 });
        for (name, value) in claims.as_object().into_iter().flatten() {
            body[name] = value.clone();
        }
        let header = URL_SAFE_NO_PAD.encode(br#"{"alg":"ES256","kid":"k1","typ":"JWT"}"#);
        let signed = format!("{header}.{}", URL_SAFE_NO_PAD.encode(body.to_string()));
        let signature = key
            .unwrap_or(&self.key)
            .sign(&SystemRandom::new(), signed.as_bytes())
            .expect("signed");
        format!("{signed}.{}", URL_SAFE_NO_PAD.encode(signature.as_ref()))
    }

    fn issue_code(&mut self, claims: &Value, challenge: &str, tokens: &Value) -> String {
        let code = crate::application_keys::token_urlsafe(16);
        let mut answer = json!({ "id_token": self.id_token(claims, None), "refresh_token": "r1" });
        for (name, value) in tokens.as_object().into_iter().flatten() {
            answer[name] = value.clone();
        }
        self.codes
            .insert(code.clone(), (challenge.to_owned(), answer));
        code
    }

    fn handle(
        &mut self,
        method: &str,
        path: &str,
        authorization: Option<&str>,
        body: &str,
    ) -> Option<(u16, Value)> {
        let issuer = self.issuer.clone();
        match (method, path) {
            ("GET", "/.well-known/openid-configuration") => {
                let mut doc = json!({
                    "issuer": issuer,
                    "authorization_endpoint": format!("{issuer}/auth"),
                    "token_endpoint": format!("{issuer}/token"),
                    "jwks_uri": format!("{issuer}/certs"),
                    "token_endpoint_auth_methods_supported": ["client_secret_basic"],
                });
                if self.userinfo.is_some() {
                    doc["userinfo_endpoint"] = json!(format!("{issuer}/userinfo"));
                }
                Some((200, doc))
            }
            ("GET", "/certs") => {
                let point = self.key.public_key().as_ref().to_vec();
                Some((
                    200,
                    json!({ "keys": [{
                        "kty": "EC", "crv": "P-256", "kid": "k1", "use": "sig", "alg": "ES256",
                        "x": URL_SAFE_NO_PAD.encode(&point[1..33]),
                        "y": URL_SAFE_NO_PAD.encode(&point[33..]),
                    }] }),
                ))
            }
            ("GET", "/saml/metadata.xml") => {
                self.saml_metadata_reads += 1;
                Some((200, Value::String(self.saml_metadata.clone())))
            }
            ("GET", "/userinfo") if authorization == Some("Bearer at-1") => {
                Some((200, self.userinfo.clone().unwrap_or_default()))
            }
            ("POST", "/token") => {
                let form: HashMap<String, String> = url::form_urlencoded::parse(body.as_bytes())
                    .into_owned()
                    .collect();
                self.token_calls.push(form.clone());
                if !self.grants.contains(&form["grant_type"].as_str()) {
                    return Some((400, json!({ "error": "invalid_grant" })));
                }
                let basic = format!("Basic {}", STANDARD.encode(self.client));
                if authorization != Some(basic.as_str()) {
                    return Some((401, json!({ "error": "invalid_client" })));
                }
                if form.get("grant_type").map(String::as_str) == Some("refresh_token") {
                    return match self.refresh.clone() {
                        Refresh::Answer(status, answer) => Some((status, answer)),
                        Refresh::Down => None,
                    };
                }
                let verifier = form.get("code_verifier").cloned().unwrap_or_default();
                let challenge = URL_SAFE_NO_PAD.encode(aws_lc_rs::digest::digest(
                    &aws_lc_rs::digest::SHA256,
                    verifier.as_bytes(),
                ));
                match self
                    .codes
                    .remove(form.get("code").map_or("", String::as_str))
                {
                    Some((expected, tokens)) if expected == challenge => Some((200, tokens)),
                    _ => Some((400, json!({ "error": "invalid_grant" }))),
                }
            }
            _ => Some((404, json!({}))),
        }
    }
}

pub(crate) type Shared = Arc<Mutex<Provider>>;

/// Serve a stand-in provider on the loopback address; a reply of `None` closes the connection
/// unanswered.
pub(crate) async fn provider() -> Shared {
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    let socket = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("a port");
    let port = socket.local_addr().expect("an address").port();
    let shared = Arc::new(Mutex::new(Provider {
        issuer: format!("http://127.0.0.1:{port}"),
        key: key(),
        codes: HashMap::new(),
        refresh: Refresh::Answer(200, json!({ "refresh_token": "r2", "expires_in": 300 })),
        token_calls: Vec::new(),
        userinfo: None,
        saml_metadata: String::new(),
        saml_metadata_reads: 0,
        client: "sealskin:s3cret",
        grants: &["authorization_code", "refresh_token"],
        held: None,
    }));
    let served = shared.clone();
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = socket.accept().await {
            let mut request = Vec::new();
            let mut chunk = [0u8; 4096];
            let head_end = loop {
                if let Some(at) = request.windows(4).position(|window| window == b"\r\n\r\n") {
                    break at + 4;
                }
                match stream.read(&mut chunk).await {
                    Ok(0) | Err(_) => break request.len(),
                    Ok(read) => request.extend_from_slice(&chunk[..read]),
                }
            };
            let head = String::from_utf8_lossy(&request[..head_end]).into_owned();
            let header = |name: &str| {
                head.lines().find_map(|line| {
                    let (key, value) = line.split_once(':')?;
                    key.eq_ignore_ascii_case(name)
                        .then(|| value.trim().to_owned())
                })
            };
            let length: usize = header("content-length")
                .and_then(|length| length.parse().ok())
                .unwrap_or(0);
            while request.len() < head_end + length {
                match stream.read(&mut chunk).await {
                    Ok(0) | Err(_) => break,
                    Ok(read) => request.extend_from_slice(&chunk[..read]),
                }
            }
            let body = String::from_utf8_lossy(&request[head_end..]).into_owned();
            let mut words = head.split_whitespace();
            let (method, path) = (
                words.next().unwrap_or_default().to_owned(),
                words.next().unwrap_or_default().to_owned(),
            );
            let reply = served.lock().expect("the provider").handle(
                &method,
                &path,
                header("authorization").as_deref(),
                &body,
            );
            let held = served.lock().expect("the provider").held.clone();
            if let Some(held) = held.filter(|_| path == "/token") {
                held.notified().await;
            }
            let Some((status, answer)) = reply else {
                continue;
            };
            let (kind, text) = match answer {
                Value::String(text) => ("application/samlmetadata+xml", text),
                other => ("application/json", other.to_string()),
            };
            let head = format!(
                "HTTP/1.1 {status} X\r\ncontent-type: {kind}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                text.len()
            );
            let _ = stream.write_all(head.as_bytes()).await;
            let _ = stream.write_all(text.as_bytes()).await;
        }
    });
    shared
}

pub(crate) fn server(
    state: &std::path::Path,
    idp: &Shared,
    own: &[(&str, &str)],
) -> crate::api::Shared {
    let issuer = idp.lock().expect("the provider").issuer.clone();
    let mut settings = vec![
        ("oidc_issuer", issuer.as_str()),
        ("oidc_client_id", "sealskin"),
        ("oidc_client_secret", "s3cret"),
        ("sso_admin_group", "admins"),
        ("sso_groups_claim", "groups"),
        ("sso_username_claim", ""),
    ];
    settings.retain(|(name, _)| !own.iter().any(|(overridden, _)| overridden == name));
    settings.extend_from_slice(own);
    let admins = state.join("config/.config/sealskin/keys/admins");
    std::fs::create_dir_all(&admins).expect("a directory");
    std::fs::write(admins.join("tester"), "a key\n").expect("written");
    start_with(state, &settings)
}

fn cookies(headers: &HeaderMap) -> Vec<String> {
    headers
        .get_all(header::SET_COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .map(str::to_owned)
        .collect()
}

/// A browser: the flow cookie it was handed, and the query the provider was sent.
struct Browser {
    flow: String,
    query: HashMap<String, String>,
}

async fn begin(app: &crate::api::Shared) -> Browser {
    let (status, headers, _) = call_full(app, "GET", "/api/auth/oidc/login", &web(app), "").await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    let location = header_text(&headers, "location").expect("a location");
    let query = url::Url::parse(location)
        .expect("an address")
        .query_pairs()
        .into_owned()
        .collect();
    let flow = cookies(&headers)[0]
        .split(';')
        .next()
        .expect("a pair")
        .to_owned();
    Browser { flow, query }
}

/// The fragment the callback sends the browser to the web app with.
async fn callback(
    app: &crate::api::Shared,
    flow: &str,
    state: &str,
    code: &str,
) -> (String, String) {
    let path = format!("/api/auth/oidc/callback?state={state}&code={code}");
    let (status, headers, _) =
        call_full(app, "GET", &path, &[("cookie", flow.to_owned())], "").await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    let location = header_text(&headers, "location").expect("a location");
    let (kind, value) = location
        .strip_prefix("/#")
        .and_then(|fragment| fragment.split_once('='))
        .expect("a fragment");
    (kind.to_owned(), value.to_owned())
}

async fn sign_in_callback(
    app: &crate::api::Shared,
    idp: &Shared,
    claims: Value,
    tokens: Value,
) -> (Browser, (String, String)) {
    let browser = begin(app).await;
    let mut claims = claims;
    claims["nonce"] = claims
        .get("nonce")
        .cloned()
        .unwrap_or_else(|| json!(browser.query["nonce"]));
    let code = idp.lock().expect("the provider").issue_code(
        &claims,
        &browser.query["code_challenge"],
        &tokens,
    );
    let fragment = callback(app, &browser.flow, &browser.query["state"], &code).await;
    (browser, fragment)
}

async fn register(
    app: &crate::api::Shared,
    flow: &str,
    grant: &str,
) -> (StatusCode, Vec<String>, Value) {
    let mut headers = web(app);
    headers.push(("cookie", flow.to_owned()));
    let body = json!({ "grant": grant }).to_string();
    let (status, headers, answer) =
        call_full(app, "POST", "/api/auth/register", &headers, &body).await;
    (status, cookies(&headers), answer)
}

/// The web app's requests with a sign-in's cookie.
pub(crate) struct SignedIn {
    pub(crate) cookie: String,
    pub(crate) kid: String,
}

impl SignedIn {
    async fn call(
        &self,
        app: &crate::api::Shared,
        method: &str,
        path: &str,
    ) -> (StatusCode, Value) {
        let mut headers = web(app);
        headers.push(("cookie", self.cookie.clone()));
        let body = if method == "POST" { "{}" } else { "" };
        let (status, _, answer) = call_full(app, method, path, &headers, body).await;
        (status, answer)
    }

    async fn status(&self, app: &crate::api::Shared) -> (StatusCode, Value) {
        self.call(app, "POST", "/api/admin/status").await
    }
}

pub(crate) async fn sign_in(
    app: &crate::api::Shared,
    idp: &Shared,
    claims: Value,
    tokens: Value,
) -> SignedIn {
    let (browser, (kind, grant)) = sign_in_callback(app, idp, claims, tokens).await;
    assert_eq!(kind, "sso", "{grant}");
    let (status, set, answer) = register(app, &browser.flow, &grant).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert!(set[0].starts_with("sealskin_sso=\"\"; expires="), "{set:?}");
    let cookie = set[1].split(';').next().expect("a pair").to_owned();
    let token = cookie
        .strip_prefix(&format!("{SESSION_COOKIE}="))
        .expect("the sign-in's cookie");
    SignedIn {
        kid: crate::sso::session_id(token),
        cookie,
    }
}

fn age(app: &crate::api::Shared, kid: &str, name: &str, value: Value) {
    let mut sign_ins = app
        .sign_ins
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(Value::Object(record)) = sign_ins.keys_mut().get_mut(kid) {
        record.insert(name.into(), value);
    }
}

#[tokio::test]
async fn an_oidc_sign_in_creates_the_user_and_starts_a_web_sign_in() {
    let (state, idp) = (tempfile::tempdir().expect("a directory"), provider().await);
    let app = server(state.path(), &idp, &[]);
    let client = sign_in(
        &app,
        &idp,
        json!({ "sub": "a-1", "preferred_username": "alice", "groups": ["users"] }),
        json!({}),
    )
    .await;
    let (status, data) = client.status(&app).await;
    assert_eq!(status, StatusCode::OK, "{data}");
    assert_eq!(
        (
            &data["username"],
            &data["is_admin"],
            &data["provider_groups"]
        ),
        (&json!("alice"), &json!(false), &json!(["users"]))
    );
    assert!(data["expires"].as_f64().unwrap_or(0.0) > crate::running::now());
    let user = app
        .users
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get("alice")
        .expect("made");
    assert_eq!(user.public_key, "");
    let settings = user.settings.expect("settings");
    assert_eq!(
        (&settings["auth"], &settings["approved"]),
        (
            &json!({ "oidc": format!("oidc {} a-1", idp.lock().expect("the provider").issuer) }),
            &json!(false)
        )
    );
    let mode = std::fs::metadata(&app.settings.sso_keys_path)
        .map(|meta| std::os::unix::fs::PermissionsExt::mode(&meta.permissions()) & 0o777)
        .ok();
    assert_eq!(mode, Some(0o600));
    // A held user is told so and may do nothing else.
    assert_eq!(data["held"], json!(true));
    assert_eq!(
        client.call(&app, "GET", "/api/sessions").await.0,
        StatusCode::FORBIDDEN
    );
    // Registrations survive a restart.
    let restarted = server(state.path(), &idp, &[]);
    assert_eq!(client.status(&restarted).await.0, StatusCode::OK);
    // A sign-in past its end is refused; signing out ends one.
    let other = sign_in(
        &app,
        &idp,
        json!({ "sub": "a-1", "preferred_username": "alice" }),
        json!({}),
    )
    .await;
    assert_eq!(
        client.call(&app, "POST", "/api/auth/signout").await.0,
        StatusCode::NO_CONTENT
    );
    assert_eq!(client.status(&app).await.0, StatusCode::UNAUTHORIZED);
    age(
        &app,
        &other.kid,
        "expires",
        json!(crate::running::now() - 1.0),
    );
    assert_eq!(other.status(&app).await.0, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn a_sign_in_for_a_user_nobody_created_names_the_missing_account() {
    let (state, idp) = (tempfile::tempdir().expect("a directory"), provider().await);
    let app = server(state.path(), &idp, &[("sso_create_users", "false")]);
    let (browser, (kind, grant)) = sign_in_callback(
        &app,
        &idp,
        json!({ "sub": "n-1", "preferred_username": "nobody" }),
        json!({}),
    )
    .await;
    assert_eq!(kind, "sso");
    let (status, set, answer) = register(&app, &browser.flow, &grant).await;
    assert_eq!(
        (status, &answer["detail"], set.len()),
        (StatusCode::BAD_REQUEST, &json!("noAccount"), 0)
    );
}

#[tokio::test]
async fn the_user_and_groups_an_id_token_leaves_out_come_from_userinfo_for_its_account() {
    let (state, idp) = (tempfile::tempdir().expect("a directory"), provider().await);
    let app = server(state.path(), &idp, &[]);
    idp.lock().expect("the provider").userinfo =
        Some(json!({ "sub": "b-1", "preferred_username": "bob", "groups": ["admins"] }));
    let client = sign_in(
        &app,
        &idp,
        json!({ "sub": "b-1" }),
        json!({ "access_token": "at-1" }),
    )
    .await;
    let (_, data) = client.status(&app).await;
    assert_eq!(
        (&data["username"], &data["is_admin"]),
        (&json!("bob"), &json!(true))
    );
    // UserInfo for another account signs nobody in.
    idp.lock().expect("the provider").userinfo =
        Some(json!({ "sub": "someone-else", "preferred_username": "bob" }));
    let (_, fragment) = sign_in_callback(
        &app,
        &idp,
        json!({ "sub": "b-1" }),
        json!({ "access_token": "at-1" }),
    )
    .await;
    assert_eq!(fragment, ("sso-error".into(), "failed".into()));
    // An ID token that names the user is not checked against UserInfo.
    idp.lock().expect("the provider").userinfo =
        Some(json!({ "sub": "c-1", "preferred_username": "mallory", "groups": ["admins"] }));
    let client = sign_in(
        &app,
        &idp,
        json!({ "sub": "c-1", "preferred_username": "carol", "groups": [] }),
        json!({ "access_token": "at-1" }),
    )
    .await;
    let (_, data) = client.status(&app).await;
    assert_eq!(
        (&data["username"], &data["is_admin"]),
        (&json!("carol"), &json!(false))
    );
}

#[tokio::test]
async fn a_refresh_takes_the_groups_the_provider_names_now_and_its_refusal_ends_the_sign_in() {
    let (state, idp) = (tempfile::tempdir().expect("a directory"), provider().await);
    let app = server(state.path(), &idp, &[]);
    let client = sign_in(
        &app,
        &idp,
        json!({ "sub": "b-1", "preferred_username": "bob", "groups": ["/admins"] }),
        json!({}),
    )
    .await;
    assert_eq!(client.status(&app).await.1["is_admin"], json!(true));
    let token = idp
        .lock()
        .expect("the provider")
        .id_token(&json!({ "sub": "b-1", "groups": ["users"] }), None);
    idp.lock().expect("the provider").refresh =
        Refresh::Answer(200, json!({ "refresh_token": "r2", "id_token": token }));
    age(&app, &client.kid, "checked", json!(0.0));
    let (status, data) = client.status(&app).await;
    assert_eq!((status, &data["is_admin"]), (StatusCode::OK, &json!(false)));
    let calls = idp.lock().expect("the provider").token_calls.clone();
    assert_eq!(
        calls.last().map(|form| form["refresh_token"].as_str()),
        Some("r1")
    );
    // An unreachable provider keeps the sign-in, and the next refresh sends the new token.
    idp.lock().expect("the provider").refresh = Refresh::Down;
    age(&app, &client.kid, "checked", json!(0.0));
    assert_eq!(client.status(&app).await.0, StatusCode::OK);
    // An ID token of another account ends it, as does the provider's refusal.
    idp.lock().expect("the provider").refresh =
        Refresh::Answer(400, json!({ "error": "invalid_grant" }));
    age(&app, &client.kid, "checked", json!(0.0));
    let (status, data) = client.status(&app).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert!(
        data["detail"]
            .as_str()
            .is_some_and(|detail| detail.contains("ended"))
    );
    let calls = idp.lock().expect("the provider").token_calls.clone();
    assert_eq!(
        calls.last().map(|form| form["refresh_token"].as_str()),
        Some("r2")
    );
    assert!(
        app.sign_ins
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .refresh_due(&client.kid)
            .is_none()
    );
    let other = sign_in(
        &app,
        &idp,
        json!({ "sub": "b-1", "preferred_username": "bob" }),
        json!({}),
    )
    .await;
    let token = idp
        .lock()
        .expect("the provider")
        .id_token(&json!({ "sub": "b-2" }), None);
    idp.lock().expect("the provider").refresh = Refresh::Answer(200, json!({ "id_token": token }));
    age(&app, &other.kid, "checked", json!(0.0));
    assert_eq!(other.status(&app).await.0, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn a_refresh_without_an_id_token_takes_the_groups_userinfo_names() {
    let (state, idp) = (tempfile::tempdir().expect("a directory"), provider().await);
    let app = server(state.path(), &idp, &[]);
    let says = |info: Value| idp.lock().expect("the provider").userinfo = Some(info);
    let answers = |tokens: Value| {
        idp.lock().expect("the provider").refresh = Refresh::Answer(200, tokens);
    };
    let checked = async |client: &SignedIn| {
        age(&app, &client.kid, "checked", json!(0.0));
        let (status, data) = client.status(&app).await;
        (status, data["is_admin"].clone())
    };
    let admin = (StatusCode::OK, json!(true));
    let user = (StatusCode::OK, json!(false));
    answers(json!({ "access_token": "at-1" }));
    let kept = |client: &SignedIn, field: &str| {
        let mut sign_ins = app.sign_ins.lock().expect("the sign-ins");
        sign_ins.keys_mut()[&client.kid][field].clone()
    };
    says(json!({ "sub": "b-1", "groups": ["/admins"] }));
    // The groups in the ID token of the sign-in, then left to UserInfo.
    let named = json!({ "sub": "b-1", "preferred_username": "bob", "groups": ["admins"] });
    let bare = json!({ "sub": "b-1", "preferred_username": "bob" });
    let client = sign_in(&app, &idp, named.clone(), json!({ "access_token": "at-1" })).await;
    let other = sign_in(&app, &idp, bare, json!({ "access_token": "at-1" })).await;
    // An answer that is refused, names no account, or says nothing of groups takes nothing.
    answers(json!({ "access_token": "at-2" }));
    assert_eq!(checked(&client).await, admin);
    answers(json!({ "access_token": "at-1" }));
    says(json!({ "error": "busy" }));
    assert_eq!(checked(&client).await, admin);
    says(json!({ "sub": "b-1" }));
    assert_eq!(checked(&client).await, admin);
    let unread = kept(&client, "oidc_groups_unread");
    assert!(
        unread
            .as_str()
            .is_some_and(|why| why.contains("no groups claim"))
    );
    // Where the sign-in's groups came from UserInfo, its silence means none.
    assert_eq!(checked(&other).await, user);
    // Once UserInfo has named them, the same silence means none for the first as well.
    says(json!({ "sub": "b-1", "groups": ["admins"] }));
    assert_eq!(checked(&client).await, admin);
    assert_eq!(kept(&client, "oidc_groups_unread"), Value::Null);
    says(json!({ "sub": "b-1" }));
    assert_eq!(checked(&client).await, user);
    // Another account ends the sign-in.
    says(json!({ "sub": "b-2", "groups": ["users"] }));
    assert_eq!(checked(&client).await.0, StatusCode::UNAUTHORIZED);
    // A provider without UserInfo ends none and takes nothing.
    idp.lock().expect("the provider").userinfo = None;
    let app = server(&state.path().join("bare"), &idp, &[]);
    let client = sign_in(&app, &idp, named, json!({})).await;
    age(&app, &client.kid, "checked", json!(0.0));
    let (status, data) = client.status(&app).await;
    assert_eq!((status, data["is_admin"].clone()), admin);
}

/// Make `client`'s user an application key and return it.
async fn app_key(app: &crate::api::Shared, client: &SignedIn) -> String {
    let mut headers = web(app);
    headers.push(("cookie", client.cookie.clone()));
    let body = r#"{"name": "Phone"}"#;
    let (status, _, made) = call_full(app, "POST", "/api/keys", &headers, body).await;
    assert_eq!(status, StatusCode::CREATED, "{made}");
    made["key"].as_str().expect("a key").to_owned()
}

/// What the server answers an app that signs in with `key`.
async fn with_app_key(app: &crate::api::Shared, key: &str) -> (StatusCode, Value) {
    let headers = [
        ("x-sealskin-secret", app.proxy_secret.clone()),
        ("authorization", format!("Bearer {key}")),
        ("x-sealskin-app", "chrome".into()),
        ("x-sealskin-client", "203.0.113.1".into()),
    ];
    let path = crate::api::STATUS_PATH;
    let (status, _, answer) = call_full(app, "POST", path, &headers, "{}").await;
    (status, answer)
}

/// Switch `username`'s **Active Account**, as the dashboard saves a user.
fn set_active(app: &crate::api::Shared, username: &str, more: &Value) {
    let mut settings = crate::users::default_user_settings();
    settings.extend(more.as_object().expect("an object").clone());
    app.users
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .update_user_settings(username, &settings)
        .expect("saved");
}

#[tokio::test]
async fn an_application_key_loses_what_a_refresh_takes_from_its_user() {
    let (state, idp) = (tempfile::tempdir().expect("a directory"), provider().await);
    let app = server(state.path(), &idp, &[]);
    let claims = json!({ "sub": "b-1", "preferred_username": "bob", "groups": ["/admins"] });
    let client = sign_in(&app, &idp, claims, json!({})).await;
    let key = app_key(&app, &client).await;
    assert_eq!(with_app_key(&app, &key).await.1["is_admin"], json!(true));
    let token = idp
        .lock()
        .expect("the provider")
        .id_token(&json!({ "sub": "b-1", "groups": ["users"] }), None);
    idp.lock().expect("the provider").refresh =
        Refresh::Answer(200, json!({ "refresh_token": "r2", "id_token": token }));
    age(&app, &client.kid, "checked", json!(0.0));
    assert_eq!(client.status(&app).await.1["is_admin"], json!(false));
    let (status, answer) = with_app_key(&app, &key).await;
    assert_eq!(
        (status, &answer["is_admin"], &answer["provider_groups"]),
        (StatusCode::OK, &json!(false), &json!(["users"]))
    );
    let mut group = serde_json::Map::new();
    group.insert("application_key_follow_sign_in".into(), json!(true));
    app.users
        .write()
        .expect("the users")
        .write_group("users", &group)
        .expect("written");
    // A provider that cannot be reached takes nothing; its refusal puts the keys to sleep at once.
    idp.lock().expect("the provider").refresh = Refresh::Down;
    age(&app, &client.kid, "checked", json!(0.0));
    assert_eq!(client.status(&app).await.0, StatusCode::OK);
    assert_eq!(with_app_key(&app, &key).await.0, StatusCode::OK);
    idp.lock().expect("the provider").refresh =
        Refresh::Answer(400, json!({ "error": "invalid_grant" }));
    age(&app, &client.kid, "checked", json!(0.0));
    assert_eq!(client.status(&app).await.0, StatusCode::UNAUTHORIZED);
    assert_eq!(with_app_key(&app, &key).await.1["detail"], json!("dormant"));
}

/// Bob, an administrator by the provider's group, signed in with `tokens`, and a key of his.
async fn bob_with_key(app: &crate::api::Shared, idp: &Shared, tokens: Value) -> (SignedIn, String) {
    let claims = json!({ "sub": "b-1", "preferred_username": "bob", "groups": ["/admins"] });
    let client = sign_in(app, idp, claims, tokens).await;
    let key = app_key(app, &client).await;
    assert_eq!(with_app_key(app, &key).await.1["is_admin"], json!(true));
    (client, key)
}

/// Let the provider's last answer about a sign-in be old, and the last try with it.
fn long_unasked(app: &crate::api::Shared, client: &SignedIn) {
    age(app, &client.kid, "checked", json!(0.0));
    age(app, &client.kid, "answered", json!(1.0));
}

/// Have the provider answer a refresh with `groups` for bob.
fn names_groups(idp: &Shared, groups: &Value) {
    let mut idp = idp.lock().expect("the provider");
    let token = idp.id_token(&json!({ "sub": "b-1", "groups": groups }), None);
    idp.refresh = Refresh::Answer(
        200,
        json!({ "refresh_token": "r2", "id_token": token, "refresh_expires_in": 86_400 }),
    );
}

fn refreshes(idp: &Shared) -> usize {
    let idp = idp.lock().expect("the provider");
    let asked = |form: &&HashMap<String, String>| form["grant_type"] == "refresh_token";
    idp.token_calls.iter().filter(asked).count()
}

#[tokio::test]
async fn an_application_key_alone_loses_the_group_its_user_left() {
    let (state, idp) = (tempfile::tempdir().expect("a directory"), provider().await);
    let app = server(state.path(), &idp, &[]);
    let tokens = json!({ "refresh_expires_in": 1800 });
    let (client, key) = bob_with_key(&app, &idp, tokens).await;
    names_groups(&idp, &json!(["users"]));
    // The provider's last answer is young still, however long ago the browser asked.
    age(&app, &client.kid, "checked", json!(0.0));
    assert_eq!(with_app_key(&app, &key).await.1["is_admin"], json!(true));
    assert_eq!(refreshes(&idp), 0);
    let kept = |field: &str| {
        let mut sign_ins = app.sign_ins.lock().expect("the sign-ins");
        sign_ins.keys_mut()[&client.kid][field].clone()
    };
    let expires = kept("expires");
    long_unasked(&app, &client);
    // Of the requests of an app that starts, one asks, and all are judged by the answer.
    let (one, other) = tokio::join!(with_app_key(&app, &key), with_app_key(&app, &key));
    for (status, answer) in [one, other] {
        assert_eq!(
            (status, &answer["is_admin"], &answer["provider_groups"]),
            (StatusCode::OK, &json!(false), &json!(["users"]))
        );
    }
    assert_eq!(refreshes(&idp), 1);
    // The new refresh token is kept, and the browser's sign-in ends when it would have.
    assert_eq!(kept("refresh_token"), json!("r2"));
    assert_eq!(kept("expires"), expires);
    assert_eq!(with_app_key(&app, &key).await.0, StatusCode::OK);
    assert_eq!(refreshes(&idp), 1);
    // A sign-in that ended is asked about no more.
    long_unasked(&app, &client);
    age(&app, &client.kid, "expires", json!(1.0));
    assert_eq!(with_app_key(&app, &key).await.0, StatusCode::OK);
    assert_eq!(refreshes(&idp), 1);
}

#[tokio::test]
async fn a_key_outlasts_a_provider_that_is_down_and_waits_for_a_slow_one_briefly() {
    let (state, idp) = (tempfile::tempdir().expect("a directory"), provider().await);
    let app = server(state.path(), &idp, &[]);
    let (client, key) = bob_with_key(&app, &idp, json!({})).await;
    let admin = async || {
        let began = std::time::Instant::now();
        let (status, answer) = with_app_key(&app, &key).await;
        assert_eq!(status, StatusCode::OK, "{answer}");
        (answer["is_admin"] == true, began.elapsed())
    };
    idp.lock().expect("the provider").refresh = Refresh::Down;
    long_unasked(&app, &client);
    assert!(admin().await.0);
    let asked = refreshes(&idp);
    assert!(asked > 0);
    // Not at every request, but as soon as a browser would ask again.
    assert!(admin().await.0);
    assert_eq!(refreshes(&idp), asked);
    names_groups(&idp, &json!(["users"]));
    age(&app, &client.kid, "checked", json!(0.0));
    let held = Arc::new(tokio::sync::Notify::new());
    idp.lock().expect("the provider").held = Some(held.clone());
    let (still, waited) = admin().await;
    assert!(still && waited < 2 * KEY_WAIT, "{waited:?}");
    // Those that come later wait no more for the same answer, which goes to the next one after it.
    let (still, waited) = admin().await;
    assert!(still && waited < KEY_WAIT / 2, "{waited:?}");
    held.notify_one();
    for _ in 0..200 {
        if client_groups(&app) == json!(["users"]) {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert!(!admin().await.0);
    assert_eq!(refreshes(&idp), asked + 1);
}

/// The provider's groups on bob's record.
fn client_groups(app: &crate::api::Shared) -> Value {
    let directory = app.users.read().expect("the users");
    let settings = directory.get("bob").and_then(|user| user.settings);
    settings.map_or(Value::Null, |settings| settings["provider_groups"].clone())
}

#[tokio::test]
async fn a_key_finds_its_users_sign_in_ended_and_asks_with_the_next() {
    let (state, idp) = (tempfile::tempdir().expect("a directory"), provider().await);
    let app = server(state.path(), &idp, &[]);
    let (first, key) = bob_with_key(&app, &idp, json!({})).await;
    let (second, _) = bob_with_key(&app, &idp, json!({})).await;
    let mut group = serde_json::Map::new();
    group.insert("application_key_follow_sign_in".into(), json!(true));
    app.users
        .write()
        .expect("the users")
        .write_group("admins", &group)
        .expect("written");
    let lasting = || {
        let mut sign_ins = app.sign_ins.lock().expect("the sign-ins");
        [&first, &second].map(|client| sign_ins.keys_mut().contains_key(&client.kid))
    };
    idp.lock().expect("the provider").refresh =
        Refresh::Answer(400, json!({ "error": "invalid_grant" }));
    // The other browser was heard of a moment ago as far as the server knows.
    long_unasked(&app, &first);
    assert_eq!(with_app_key(&app, &key).await.0, StatusCode::OK);
    assert_eq!((lasting(), refreshes(&idp)), ([true, true], 0));
    // The provider ends the one, and the other, tried a moment ago, still counts.
    age(&app, &first.kid, "answered", json!(2.0));
    age(&app, &second.kid, "answered", json!(1.0));
    assert_eq!(with_app_key(&app, &key).await.0, StatusCode::OK);
    assert_eq!((lasting(), refreshes(&idp)), ([false, true], 1));
    // With the last one gone, a key that follows the sign-in sleeps at once.
    age(&app, &second.kid, "checked", json!(0.0));
    assert_eq!(with_app_key(&app, &key).await.1["detail"], json!("dormant"));
    assert_eq!((lasting(), refreshes(&idp)), ([false, false], 2));
}

#[tokio::test]
async fn an_inactive_administrator_of_the_provider_is_refused_by_either_protocol_and_by_key() {
    for saml in [false, true] {
        let (state, idp) = (tempfile::tempdir().expect("a directory"), provider().await);
        let app;
        let client = if saml {
            let published = SamlIdp::publish(&idp);
            app = saml_server(state.path(), &idp, &[]);
            saml_signed_in(&app, &published, 1).await
        } else {
            app = server(state.path(), &idp, &[]);
            let claims =
                json!({ "sub": "a-1", "preferred_username": "alice", "groups": ["admins"] });
            sign_in(&app, &idp, claims, json!({})).await
        };
        let key = app_key(&app, &client).await;
        let answers = async || {
            [
                client.status(&app).await,
                with_app_key(&app, &key).await,
                client.call(&app, "GET", "/api/sessions").await,
            ]
            .map(|(status, _)| status)
        };
        assert_eq!(answers().await, [StatusCode::OK; 3], "SAML: {saml}");
        set_active(&app, "alice", &json!({ "active": false }));
        assert_eq!(answers().await, [StatusCode::FORBIDDEN; 3], "SAML: {saml}");
        // The user's own switch is the administrators' to give, and it holds.
        set_active(&app, "alice", &json!({ "active": false, "admin": true }));
        assert_eq!(answers().await, [StatusCode::OK; 3], "SAML: {saml}");
        set_active(&app, "alice", &json!({}));
        assert_eq!(answers().await, [StatusCode::OK; 3], "SAML: {saml}");
    }
}

#[tokio::test]
async fn an_id_token_that_does_not_verify_or_answers_another_flow_is_refused() {
    let (state, idp) = (tempfile::tempdir().expect("a directory"), provider().await);
    let app = server(state.path(), &idp, &[]);
    #[expect(clippy::cast_possible_truncation, reason = "whole seconds")]
    let now = crate::running::now() as i64;
    for claims in [
        json!({ "aud": "someone-else" }),
        json!({ "exp": now - 600, "iat": now - 900 }),
        json!({ "iss": "https://evil.example" }),
        json!({ "nonce": "other" }),
        json!({ "aud": ["sealskin", "other"] }),
    ] {
        let mut claims = claims;
        claims["sub"] = json!("a-1");
        claims["preferred_username"] = json!("alice");
        let (_, fragment) = sign_in_callback(&app, &idp, claims.clone(), json!({})).await;
        assert_eq!(fragment, ("sso-error".into(), "failed".into()), "{claims}");
    }
    let browser = begin(&app).await;
    let forged = idp.lock().expect("the provider").id_token(
        &json!({ "sub": "a-1", "preferred_username": "alice", "nonce": browser.query["nonce"] }),
        Some(&key()),
    );
    let code = crate::application_keys::token_urlsafe(16);
    idp.lock().expect("the provider").codes.insert(
        code.clone(),
        (
            browser.query["code_challenge"].clone(),
            json!({ "id_token": forged }),
        ),
    );
    let fragment = callback(&app, &browser.flow, &browser.query["state"], &code).await;
    assert_eq!(fragment, ("sso-error".into(), "failed".into()));
}

#[tokio::test]
async fn a_flow_and_its_grant_finish_once_and_only_in_their_browser() {
    let (state, idp) = (tempfile::tempdir().expect("a directory"), provider().await);
    let app = server(state.path(), &idp, &[]);
    let browser = begin(&app).await;
    let code = idp.lock().expect("the provider").issue_code(
        &json!({ "sub": "a-1", "preferred_username": "alice", "nonce": browser.query["nonce"] }),
        &browser.query["code_challenge"],
        &json!({}),
    );
    let state_token = &browser.query["state"];
    assert_eq!(
        callback(&app, "sealskin_sso=stranger", state_token, &code).await,
        ("sso-error".into(), "browser".into())
    );
    assert_eq!(
        callback(&app, &browser.flow, state_token, &code).await,
        ("sso-error".into(), "expired".into())
    );
    assert_eq!(
        callback(&app, &browser.flow, "unknown", "x").await,
        ("sso-error".into(), "expired".into())
    );
    let (browser, (_, grant)) = sign_in_callback(
        &app,
        &idp,
        json!({ "sub": "a-1", "preferred_username": "alice" }),
        json!({}),
    )
    .await;
    assert_eq!(
        register(&app, &browser.flow, &grant).await.0,
        StatusCode::OK
    );
    assert_eq!(
        register(&app, &browser.flow, &grant).await.2["detail"],
        json!("expired")
    );
    let (browser, (_, grant)) = sign_in_callback(
        &app,
        &idp,
        json!({ "sub": "a-1", "preferred_username": "alice" }),
        json!({}),
    )
    .await;
    assert_eq!(
        register(&app, "sealskin_sso=victim", &grant).await.2["detail"],
        json!("browser")
    );
    assert_eq!(
        register(&app, &browser.flow, &grant).await.2["detail"],
        json!("expired")
    );
}

#[tokio::test]
async fn a_name_sealskin_cannot_take_or_one_bound_to_another_account_is_refused() {
    let (state, idp) = (tempfile::tempdir().expect("a directory"), provider().await);
    let app = server(state.path(), &idp, &[]);
    for (claims, code) in [
        (
            json!({ "sub": "d-1", "preferred_username": "dave.smith@example.com" }),
            "invalidUsername",
        ),
        (json!({ "sub": "d-1" }), "invalidUsername"),
        (
            json!({ "sub": "t-1", "preferred_username": "tester" }),
            "adminName",
        ),
        (
            json!({ "sub": "t-1", "preferred_username": "admin" }),
            "adminName",
        ),
    ] {
        let (_, fragment) = sign_in_callback(&app, &idp, claims.clone(), json!({})).await;
        assert_eq!(fragment, ("sso-error".into(), code.into()), "{claims}");
    }
    sign_in(
        &app,
        &idp,
        json!({ "sub": "a-1", "preferred_username": "alice" }),
        json!({}),
    )
    .await;
    let (_, fragment) = sign_in_callback(
        &app,
        &idp,
        json!({ "sub": "a-2", "preferred_username": "alice" }),
        json!({}),
    )
    .await;
    assert_eq!(fragment, ("sso-error".into(), "otherIdentity".into()));
    sign_in(
        &app,
        &idp,
        json!({ "sub": "a-1", "preferred_username": "alice" }),
        json!({}),
    )
    .await;
}

#[tokio::test]
async fn a_backchannel_logout_ends_the_session_its_token_names() {
    let (state, idp) = (tempfile::tempdir().expect("a directory"), provider().await);
    let app = server(state.path(), &idp, &[]);
    let first = sign_in(
        &app,
        &idp,
        json!({ "sub": "a-1", "sid": "s-1", "preferred_username": "alice" }),
        json!({}),
    )
    .await;
    let second = sign_in(
        &app,
        &idp,
        json!({ "sub": "a-1", "sid": "s-2", "preferred_username": "alice" }),
        json!({}),
    )
    .await;
    let token = idp.lock().expect("the provider").id_token(
        &json!({
            "sid": "s-1", "sub": "a-1", "jti": "j-1",
            "events": { "http://schemas.openid.net/event/backchannel-logout": {} },
        }),
        None,
    );
    let body = format!("logout_token={token}");
    let typed = [(
        "content-type",
        "application/x-www-form-urlencoded".to_owned(),
    )];
    let (status, _, _) = call_full(
        &app,
        "POST",
        "/api/auth/oidc/backchannel-logout",
        &typed,
        &body,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(first.status(&app).await.0, StatusCode::UNAUTHORIZED);
    assert_eq!(second.status(&app).await.0, StatusCode::OK);
}

#[tokio::test]
async fn a_client_secret_of_any_characters_reaches_providers_that_decode_it_and_that_do_not() {
    let idp = provider().await;
    let doc = json!({
        "token_endpoint": format!("{}/token", idp.lock().expect("the provider").issuer),
        "token_endpoint_auth_methods_supported": ["client_secret_basic", "client_secret_post"],
    });
    let doc = doc.as_object().expect("an object");
    let asked = async |secret: &str, takes: &'static str| {
        let settings = crate::settings::Settings::read(|name| match name {
            "oidc_client_id" => Some("sealskin".into()),
            "oidc_client_secret" => Some(secret.into()),
            _ => None,
        });
        {
            let mut idp = idp.lock().expect("the provider");
            idp.client = takes;
            idp.token_calls.clear();
        }
        let grant = [("grant_type", "refresh_token"), ("refresh_token", "rt")];
        let answer = oidc::token_request(&settings, doc, &grant)
            .await
            .expect("no 500");
        let calls = idp.lock().expect("the provider").token_calls.len();
        (answer.is_ok(), calls)
    };
    let secret = "a+b/c%2Fd ==";
    let written = "sealskin:a+b/c%2Fd ==";
    let encoded = "sealskin:a%2Bb%2Fc%252Fd%20%3D%3D";
    // Written as it is first, then whichever way was taken last.
    assert_eq!(asked(secret, written).await, (true, 1));
    assert_eq!(asked(secret, encoded).await, (true, 2));
    assert_eq!(asked(secret, encoded).await, (true, 1));
    assert_eq!(asked(secret, written).await, (true, 2));
    assert_eq!(asked(secret, "sealskin:other").await, (false, 2));
    // One that reads the same either way is sent once, and so is a refused grant.
    assert_eq!(asked("s3-cr_e.t~", "sealskin:other").await, (false, 1));
    idp.lock().expect("the provider").refresh =
        Refresh::Answer(400, json!({ "error": "invalid_grant" }));
    assert_eq!(asked(secret, written).await, (false, 1));
}

#[tokio::test]
async fn a_token_request_is_not_replayed_to_another_origin() {
    let idp = provider().await;
    let port = idp
        .lock()
        .expect("the provider")
        .issuer
        .rsplit(':')
        .next()
        .and_then(|port| port.parse::<u16>().ok())
        .expect("a port");
    // A listener that moves /token to another origin (another host name for the same address)
    // and /moved to /token-here on its own.
    let (relay, seen) = crate::fetch::tests::listener(vec![
        (
            "/token",
            307,
            "application/json",
            format!("http://localhost:{port}/token").into_bytes(),
        ),
        ("/moved", 308, "application/json", b"/token-here".to_vec()),
        (
            "/token-here",
            200,
            "application/json",
            br#"{"access_token": "a"}"#.to_vec(),
        ),
    ])
    .await;
    let settings = crate::settings::Settings::read(|name| match name {
        "oidc_client_id" => Some("sealskin".into()),
        "oidc_client_secret" => Some("s3cret".into()),
        _ => None,
    });
    for methods in [
        json!(["client_secret_basic"]),
        json!(["client_secret_post"]),
    ] {
        let doc = json!({
            "token_endpoint": format!("http://127.0.0.1:{relay}/token"),
            "token_endpoint_auth_methods_supported": methods,
        });
        let doc = doc.as_object().expect("an object");
        let refused = oidc::token_request(
            &settings,
            doc,
            &[("grant_type", "refresh_token"), ("refresh_token", "rt")],
        )
        .await
        .expect("no 500");
        assert!(
            matches!(refused, Err(oidc::TokenFailure::Failed(_))),
            "{refused:?}"
        );
        assert!(
            idp.lock().expect("the provider").token_calls.is_empty(),
            "nothing reaches the other origin"
        );
        let mut moved = doc.clone();
        moved["token_endpoint"] = json!(format!("http://127.0.0.1:{relay}/moved"));
        let tokens = oidc::token_request(
            &settings,
            &moved,
            &[("grant_type", "refresh_token"), ("refresh_token", "rt")],
        )
        .await
        .expect("no 500")
        .expect("tokens");
        assert_eq!(tokens.get("access_token"), Some(&json!("a")));
    }
    let seen = seen.lock().expect("the notes").clone();
    let paths: Vec<&str> = seen.iter().map(|(path, _)| path.as_str()).collect();
    assert_eq!(
        paths,
        [
            "/token",
            "/moved",
            "/token-here",
            "/token",
            "/moved",
            "/token-here"
        ]
    );
    let basic = format!("Basic {}", STANDARD.encode("sealskin:s3cret"));
    assert_eq!(
        seen[2].1.as_deref(),
        Some(basic.as_str()),
        "the same origin is followed as it was"
    );
    assert_eq!(
        seen[5].1, None,
        "the client is in the form where the provider takes no Basic"
    );
}

const SAMLP: &str = "urn:oasis:names:tc:SAML:2.0:protocol";
const SAML: &str = "urn:oasis:names:tc:SAML:2.0:assertion";
const DS_NS: &str = "http://www.w3.org/2000/09/xmldsig#";
const EXC: &str = "http://www.w3.org/2001/10/xml-exc-c14n#";
const ACS: &str = "https://sealskin.test/api/auth/saml/acs";

/// A SAML identity provider's signing key and its entity ID.
struct SamlIdp {
    key: EcdsaKeyPair,
    entity: String,
    /// The key as PKCS#8, which signs a message by redirect in ASN.1.
    pkcs8: Vec<u8>,
}

impl SamlIdp {
    /// Make a key and a certificate of it, and publish them in `idp`'s metadata.
    fn publish(idp: &Shared) -> Self {
        let pair = rcgen::KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256).expect("a key");
        let cert = rcgen::CertificateParams::new(vec!["idp.test".to_owned()])
            .expect("parameters")
            .self_signed(&pair)
            .expect("a certificate");
        let key = EcdsaKeyPair::from_pkcs8(
            &signature::ECDSA_P256_SHA256_FIXED_SIGNING,
            &pair.serialize_der(),
        )
        .expect("a key");
        let mut provider = idp.lock().expect("the provider");
        let entity = format!("{}/saml", provider.issuer);
        provider.saml_metadata = format!(
            "<md:EntityDescriptor xmlns:md=\"urn:oasis:names:tc:SAML:2.0:metadata\" entityID=\"{entity}\">\
             <md:IDPSSODescriptor protocolSupportEnumeration=\"{SAMLP}\"><md:KeyDescriptor use=\"signing\">\
             <ds:KeyInfo xmlns:ds=\"{DS_NS}\"><ds:X509Data><ds:X509Certificate>{}</ds:X509Certificate></ds:X509Data></ds:KeyInfo>\
             </md:KeyDescriptor><md:SingleLogoutService Binding=\"urn:oasis:names:tc:SAML:2.0:bindings:HTTP-Redirect\" Location=\"{entity}/slo\"/>\
             <md:SingleSignOnService Binding=\"urn:oasis:names:tc:SAML:2.0:bindings:HTTP-Redirect\" Location=\"{entity}/sso\"/>\
             </md:IDPSSODescriptor></md:EntityDescriptor>",
            STANDARD.encode(cert.der())
        );
        Self {
            key,
            entity,
            pkcs8: pair.serialize_der(),
        }
    }

    /// `template` signed at its root.
    fn sign(&self, template: &str) -> String {
        self.sign_at(template, crate::sso::xmldsig::Location::Root)
    }

    /// `template` signed where `location` names.
    fn sign_at(&self, template: &str, location: crate::sso::xmldsig::Location) -> String {
        crate::sso::xmldsig::sign_template(template, location, |data| {
            self.key
                .sign(&SystemRandom::new(), data)
                .expect("signed")
                .as_ref()
                .to_vec()
        })
    }

    /// A signature over the element of ID `id`, its values left for [`Self::sign`].
    fn signature(id: &str) -> String {
        format!(
            "<ds:Signature xmlns:ds=\"{DS_NS}\"><ds:SignedInfo><ds:CanonicalizationMethod Algorithm=\"{EXC}\"/>\
             <ds:SignatureMethod Algorithm=\"http://www.w3.org/2001/04/xmldsig-more#ecdsa-sha256\"/>\
             <ds:Reference URI=\"#{id}\"><ds:Transforms><ds:Transform Algorithm=\"http://www.w3.org/2000/09/xmldsig#enveloped-signature\"/>\
             <ds:Transform Algorithm=\"{EXC}\"/></ds:Transforms><ds:DigestMethod Algorithm=\"http://www.w3.org/2001/04/xmlenc#sha256\"/>\
             <ds:DigestValue>DIGEST</ds:DigestValue></ds:Reference></ds:SignedInfo><ds:SignatureValue>SIGNATURE</ds:SignatureValue></ds:Signature>"
        )
    }

    /// A Response to `request` asserting `name`, signed as a whole.
    fn response(&self, request: &str, name: &str, serial: u32) -> String {
        self.response_edited(request, name, serial, |template| template)
    }

    /// [`Self::response`] with `edit` applied to it before it is signed.
    fn response_edited(
        &self,
        request: &str,
        name: &str,
        serial: u32,
        edit: impl Fn(String) -> String,
    ) -> String {
        self.sign(&edit(self.template(request, name, serial)))
    }

    /// The Response [`Self::response`] signs.
    fn template(&self, request: &str, name: &str, serial: u32) -> String {
        let entity = &self.entity;
        format!(
            "<samlp:Response xmlns:samlp=\"{SAMLP}\" xmlns:saml=\"{SAML}\" ID=\"r-{serial}\" Version=\"2.0\" \
             IssueInstant=\"2026-12-16T00:00:00Z\" Destination=\"{ACS}\" InResponseTo=\"{request}\">\
             <saml:Issuer>{entity}</saml:Issuer>{}<samlp:Status><samlp:StatusCode Value=\"urn:oasis:names:tc:SAML:2.0:status:Success\"/></samlp:Status>\
             <saml:Assertion ID=\"a-{serial}\" Version=\"2.0\" IssueInstant=\"2026-12-16T00:00:00Z\"><saml:Issuer>{entity}</saml:Issuer>\
             <saml:Subject><saml:NameID>{name}</saml:NameID><saml:SubjectConfirmation Method=\"urn:oasis:names:tc:SAML:2.0:cm:bearer\">\
             <saml:SubjectConfirmationData InResponseTo=\"{request}\" NotOnOrAfter=\"2099-01-01T00:00:00Z\" Recipient=\"{ACS}\"/>\
             </saml:SubjectConfirmation></saml:Subject><saml:Conditions NotBefore=\"2000-01-01T00:00:00Z\" NotOnOrAfter=\"2099-01-01T00:00:00Z\">\
             <saml:AudienceRestriction><saml:Audience>https://sealskin.test/api/auth/saml/metadata</saml:Audience></saml:AudienceRestriction></saml:Conditions>\
             <saml:AuthnStatement AuthnInstant=\"2026-12-16T00:00:00Z\" SessionIndex=\"s-{serial}\"/>\
             <saml:AttributeStatement><saml:Attribute Name=\"groups\"><saml:AttributeValue>admins</saml:AttributeValue></saml:Attribute></saml:AttributeStatement>\
             </saml:Assertion></samlp:Response>",
            Self::signature(&format!("r-{serial}"))
        )
    }

    /// A Response to `request` asserting `name`, its Assertion alone signed.
    fn assertion_signed(&self, request: &str, name: &str, serial: u32) -> String {
        let template = self.template(request, name, serial).replacen(
            &Self::signature(&format!("r-{serial}")),
            "",
            1,
        );
        let issuer = format!("<saml:Issuer>{}</saml:Issuer>", self.entity);
        let at = template
            .match_indices(&issuer)
            .nth(1)
            .map(|(at, _)| at + issuer.len())
            .expect("the assertion's issuer");
        let template = format!(
            "{}{}{}",
            &template[..at],
            Self::signature(&format!("a-{serial}")),
            &template[at..]
        );
        self.sign_at(&template, crate::sso::xmldsig::Location::Assertion)
    }

    /// A LogoutRequest for `name`'s session `session`, signed at its root.
    fn logout(&self, name: &str, session: &str) -> String {
        self.sign(&format!(
            "<samlp:LogoutRequest xmlns:samlp=\"{SAMLP}\" xmlns:saml=\"{SAML}\" ID=\"l-1\" Version=\"2.0\" \
             IssueInstant=\"2026-12-16T00:00:00Z\"><saml:Issuer>{}</saml:Issuer>{}<saml:NameID>{name}</saml:NameID>\
             <samlp:SessionIndex>{session}</samlp:SessionIndex></samlp:LogoutRequest>",
            self.entity,
            Self::signature("l-1")
        ))
    }
}

/// A browser starting a SAML flow: its flow cookie, the RelayState, and the AuthnRequest's ID.
async fn saml_begin(app: &crate::api::Shared) -> (String, String, String) {
    let (flow, relay, id, _) = saml_request(app).await;
    (flow, relay, id)
}

/// [`saml_begin`], with the AuthnRequest itself.
async fn saml_request(app: &crate::api::Shared) -> (String, String, String, String) {
    let (status, headers, _) = call_full(app, "GET", "/api/auth/saml/login", &web(app), "").await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    let location = url::Url::parse(header_text(&headers, "location").expect("a location"))
        .expect("an address");
    let query: HashMap<String, String> = location.query_pairs().into_owned().collect();
    let deflated = STANDARD.decode(&query["SAMLRequest"]).expect("base64");
    let mut request = String::new();
    std::io::Read::read_to_string(
        &mut flate2::read::DeflateDecoder::new(deflated.as_slice()),
        &mut request,
    )
    .expect("deflated");
    let id = request
        .split("ID=\"")
        .nth(1)
        .and_then(|rest| rest.split('"').next())
        .expect("an ID")
        .to_owned();
    let flow = cookies(&headers)[0]
        .split(';')
        .next()
        .expect("a pair")
        .to_owned();
    (flow, query["RelayState"].clone(), id, request)
}

fn form_body(pairs: &[(&str, &str)]) -> String {
    let mut body = url::form_urlencoded::Serializer::new(String::new());
    for (name, value) in pairs {
        body.append_pair(name, value);
    }
    body.finish()
}

const FORM: [(&str, &str); 1] = [("content-type", "application/x-www-form-urlencoded")];

fn form_headers() -> Vec<(&'static str, String)> {
    FORM.iter()
        .map(|(name, value)| (*name, (*value).to_owned()))
        .collect()
}

/// Post `document` to the consumer for `relay`: where the browser is sent.
async fn post_acs(app: &crate::api::Shared, document: &str, relay: &str) -> String {
    let body = form_body(&[
        ("SAMLResponse", &STANDARD.encode(document)),
        ("RelayState", relay),
    ]);
    let (status, headers, _) =
        call_full(app, "POST", "/api/auth/saml/acs", &form_headers(), &body).await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    header_text(&headers, "location")
        .expect("a location")
        .to_owned()
}

/// Redeem a consumer's ticket in the browser holding `flow` and register its grant: the user
/// name, and the sign-in's cookie.
async fn redeem(app: &crate::api::Shared, location: &str, flow: &str) -> (Value, String) {
    let (_, headers, _) = call_full(app, "GET", location, &[("cookie", flow.to_owned())], "").await;
    let grant = header_text(&headers, "location")
        .and_then(|location| location.strip_prefix("/#sso="))
        .expect("a grant")
        .to_owned();
    let (status, set, answer) = register(app, flow, &grant).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    (
        answer["username"].clone(),
        set[1].split(';').next().expect("a pair").to_owned(),
    )
}

fn saml_server(state: &std::path::Path, idp: &Shared, own: &[(&str, &str)]) -> crate::api::Shared {
    let metadata = format!(
        "{}/saml/metadata.xml",
        idp.lock().expect("the provider").issuer
    );
    let mut settings = vec![
        ("saml_metadata_url", metadata.as_str()),
        ("public_url", "https://sealskin.test"),
    ];
    settings.extend_from_slice(own);
    server(state, idp, &settings)
}

#[tokio::test]
async fn a_saml_assertion_is_checked_at_the_consumer_and_redeemed_in_its_own_browser() {
    let (state, idp) = (tempfile::tempdir().expect("a directory"), provider().await);
    let saml = SamlIdp::publish(&idp);
    let app = saml_server(state.path(), &idp, &[]);
    // A ticket another browser shows is spent all the same.
    let (_, relay, request) = saml_begin(&app).await;
    let location = post_acs(&app, &saml.response(&request, "alice", 1), &relay).await;
    for refused in ["/#sso-error=browser", "/#sso-error=expired"] {
        let (status, headers, _) = call_full(&app, "GET", &location, &[], "").await;
        assert_eq!(
            (status, header_text(&headers, "location")),
            (StatusCode::SEE_OTHER, Some(refused))
        );
    }
    // The browser that started the flow gets a grant and signs in.
    let (flow, relay, request) = saml_begin(&app).await;
    let location = post_acs(&app, &saml.response(&request, "alice", 2), &relay).await;
    assert!(
        location.starts_with("/api/auth/saml/done?ticket="),
        "{location}"
    );
    let (username, cookie) = redeem(&app, &location, &flow).await;
    assert_eq!(username, json!("alice"));
    let kid = crate::sso::session_id(cookie.split_once('=').expect("a pair").1);
    let record = app
        .sign_ins
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .keys_mut()
        .get(&kid)
        .cloned()
        .expect("a sign-in");
    assert_eq!(
        [
            &record["via"],
            &record["name_id"],
            &record["session_index"],
            &record["admin"],
            &record["subject"]
        ],
        [
            &json!("saml"),
            &json!("alice"),
            &json!("s-2"),
            &json!(true),
            &json!(format!("saml {} alice", saml.entity))
        ]
    );
    let client = SignedIn { cookie, kid };
    assert_eq!(client.status(&app).await.0, StatusCode::OK);
    // A logout by form the provider signed ends the sign-in and answers the provider.
    let body = form_body(&[
        ("SAMLRequest", &STANDARD.encode(saml.logout("alice", "s-2"))),
        ("RelayState", "r"),
    ]);
    let (status, headers, _) =
        call_full(&app, "POST", "/api/auth/saml/slo", &form_headers(), &body).await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    let location = url::Url::parse(header_text(&headers, "location").expect("a location"))
        .expect("an address");
    let query: HashMap<String, String> = location.query_pairs().into_owned().collect();
    assert_eq!(
        (location.path(), query.get("RelayState").map(String::as_str)),
        ("/saml/slo", Some("r"))
    );
    assert!(query.contains_key("SAMLResponse"));
    assert_eq!(client.status(&app).await.0, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn a_saml_response_is_read_only_from_what_the_provider_signed() {
    let (state, idp) = (tempfile::tempdir().expect("a directory"), provider().await);
    let saml = SamlIdp::publish(&idp);
    let app = saml_server(state.path(), &idp, &[]);
    // A comment inside the name is not signed, and does not cut the name the provider signed.
    let (flow, relay, request) = saml_begin(&app).await;
    let signed = saml.response(&request, "alice-evil", 1);
    let injected = signed.replace(">alice-evil<", ">alice<!---->-evil<");
    let location = post_acs(&app, &injected, &relay).await;
    assert!(location.starts_with("/api/auth/saml/done?"), "{location}");
    assert_eq!(redeem(&app, &location, &flow).await.0, json!("alice-evil"));
    // A name changed after signing, an assertion added beside the signed one, a signature by
    // another key, and a response with no signature are refused.
    let other = SamlIdp {
        key: key(),
        entity: saml.entity.clone(),
        pkcs8: Vec::new(),
    };
    let (_, _, request) = saml_begin(&app).await;
    let signed = saml.response(&request, "alice", 2);
    let start = signed.find("<ds:Signature").expect("a signature");
    let end = signed.find("</ds:Signature>").expect("its end") + "</ds:Signature>".len();
    let unsigned = format!("{}{}", &signed[..start], &signed[end..]);
    let wrapped = signed.replace(
        "</samlp:Response>",
        &format!(
            "<saml:Assertion ID=\"evil\"><saml:Issuer>{}</saml:Issuer></saml:Assertion></samlp:Response>",
            saml.entity
        ),
    );
    for document in [
        signed.replace(">alice<", ">mallory<"),
        wrapped,
        other.response(&request, "alice", 2),
        unsigned,
    ] {
        let (_, relay, _) = saml_begin(&app).await;
        assert_eq!(
            post_acs(&app, &document, &relay).await,
            "/#sso-error=failed"
        );
    }
    // A logout by form signed by another key is refused.
    let body = form_body(&[(
        "SAMLRequest",
        &STANDARD.encode(other.logout("alice", "s-1")),
    )]);
    let (status, _, answer) =
        call_full(&app, "POST", "/api/auth/saml/slo", &form_headers(), &body).await;
    assert_eq!(
        (status, answer),
        (StatusCode::BAD_REQUEST, json!({ "detail": "failed" }))
    );
}

#[tokio::test]
async fn a_saml_assertion_for_elsewhere_past_its_time_or_another_request_is_refused() {
    let (state, idp) = (tempfile::tempdir().expect("a directory"), provider().await);
    let saml = SamlIdp::publish(&idp);
    let app = saml_server(state.path(), &idp, &[]);
    let edits: [(&str, &str); 4] = [
        (
            "<saml:Audience>https://sealskin.test/api/auth/saml/metadata",
            "<saml:Audience>https://other.test/metadata",
        ),
        (
            "Recipient=\"https://sealskin.test/api/auth/saml/acs\"",
            "Recipient=\"https://other.test/acs\"",
        ),
        (
            "NotOnOrAfter=\"2099-01-01T00:00:00Z\"><saml:AudienceRestriction>",
            "NotOnOrAfter=\"2001-01-01T00:00:00Z\"><saml:AudienceRestriction>",
        ),
        (
            "<samlp:StatusCode Value=\"urn:oasis:names:tc:SAML:2.0:status:Success\"/>",
            "",
        ),
    ];
    for (serial, (old, new)) in (1..).zip(edits) {
        let (_, relay, request) = saml_begin(&app).await;
        let document = saml.response_edited(&request, "alice", serial, |template| {
            template.replacen(old, new, 1)
        });
        let expected = if new.is_empty() {
            "/#sso-error=refused"
        } else {
            "/#sso-error=failed"
        };
        assert_eq!(post_acs(&app, &document, &relay).await, expected, "{old}");
    }
    // A Response for another request, and one posted again once its flow is spent.
    let (_, relay, _) = saml_begin(&app).await;
    let elsewhere = saml.response("_other", "alice", 9);
    assert_eq!(
        post_acs(&app, &elsewhere, &relay).await,
        "/#sso-error=failed"
    );
    let (_, relay, request_again) = saml_begin(&app).await;
    let document = saml.response(&request_again, "alice", 10);
    assert!(
        post_acs(&app, &document, &relay)
            .await
            .starts_with("/api/auth/saml/done?")
    );
    assert_eq!(
        post_acs(&app, &document, &relay).await,
        "/#sso-error=expired"
    );
    assert_eq!(
        post_acs(&app, &document, "unknown").await,
        "/#sso-error=expired"
    );
}

#[tokio::test]
async fn a_saml_attribute_answers_to_its_friendly_name_and_saml_names_its_own() {
    let (state, idp) = (tempfile::tempdir().expect("a directory"), provider().await);
    let saml = SamlIdp::publish(&idp);
    let statement = |user: &str, groups: &str| {
        format!(
            "<saml:AttributeStatement><saml:Attribute {user}><saml:AttributeValue>carol</saml:AttributeValue></saml:Attribute>\
             <saml:Attribute {groups}><saml:AttributeValue>admins</saml:AttributeValue></saml:Attribute></saml:AttributeStatement>"
        )
    };
    let replace_statement = |template: String, with: &str| {
        let start = template
            .find("<saml:AttributeStatement>")
            .expect("a statement");
        let end = template
            .find("</saml:AttributeStatement>")
            .expect("its end")
            + "</saml:AttributeStatement>".len();
        format!("{}{with}{}", &template[..start], &template[end..])
    };
    let friendly = statement(
        "Name=\"urn:oid:0.9.2342.19200300.100.1.1\" FriendlyName=\"username\"",
        "Name=\"urn:oid:1.2.840.113556.1.2.102\" FriendlyName=\"memberOf\"",
    );
    let own = statement("Name=\"urn:example:user\"", "Name=\"urn:example:groups\"");
    for (settings, attributes) in [
        (vec![("sso_groups_claim", "memberOf")], friendly),
        (
            vec![
                ("sso_username_claim", "preferred_username"),
                ("saml_username_attribute", "urn:example:user"),
                ("saml_groups_attribute", "urn:example:groups"),
            ],
            own,
        ),
    ] {
        let state = state.path().join(settings.len().to_string());
        let app = saml_server(&state, &idp, &settings);
        let (flow, relay, request) = saml_begin(&app).await;
        let document = saml.response_edited(&request, "c-1", 1, |template| {
            replace_statement(template, &attributes)
        });
        let location = post_acs(&app, &document, &relay).await;
        assert!(location.starts_with("/api/auth/saml/done?"), "{location}");
        let (username, cookie) = redeem(&app, &location, &flow).await;
        assert_eq!(username, json!("carol"));
        let kid = crate::sso::session_id(cookie.split_once('=').expect("a pair").1);
        let (status, data) = SignedIn { cookie, kid }.status(&app).await;
        assert_eq!(
            (status, &data["is_admin"]),
            (StatusCode::OK, &json!(true)),
            "{data}"
        );
        if settings.len() > 1 {
            // The OpenID Connect sign-in beside it still reads its own claims.
            let client = sign_in(
                &app,
                &idp,
                json!({ "sub": "e-1", "preferred_username": "erin", "groups": ["users"] }),
                json!({}),
            )
            .await;
            assert_eq!(client.status(&app).await.1["username"], json!("erin"));
        }
    }
}

#[tokio::test]
async fn config_names_the_configured_sign_ins() {
    let (state, idp) = (tempfile::tempdir().expect("a directory"), provider().await);
    SamlIdp::publish(&idp);
    let config = |app: crate::api::Shared| async move {
        call_full(&app, "GET", "/api/auth/config", &[], "").await.2
    };
    let offered = json!({ "proxy": false, "root": true, "key": true, "auto": "" });
    let with = |oidc: bool, saml: bool| {
        let mut expected = offered.clone();
        expected["oidc"] = json!(oidc);
        expected["saml"] = json!(saml);
        expected
    };
    assert_eq!(
        config(saml_server(state.path(), &idp, &[])).await,
        with(true, true)
    );
    assert_eq!(
        config(server(state.path(), &idp, &[])).await,
        with(true, false)
    );
    // The browser is sent to a provider at once only while that provider is configured.
    let auto = |name: &'static str| server(state.path(), &idp, &[("auto_sign_in", name)]);
    assert_eq!(config(auto("saml")).await["auto"], "");
    assert_eq!(config(auto("oidc")).await["auto"], "oidc");
}

#[tokio::test]
async fn a_held_user_is_told_so_and_may_do_nothing_else() {
    let (state, idp) = (tempfile::tempdir().expect("a directory"), provider().await);
    let app = server(state.path(), &idp, &[]);
    let client = sign_in(
        &app,
        &idp,
        json!({ "sub": "h-1", "preferred_username": "held", "groups": ["nobody"] }),
        json!({}),
    )
    .await;
    let (status, data) = client.status(&app).await;
    assert_eq!((status, &data["held"]), (StatusCode::OK, &json!(true)));
    assert_eq!(
        (
            &data["settings"]["session_limit"],
            &data["settings"]["persistent_storage"]
        ),
        (&json!(0), &json!(false))
    );
    let (status, refused) = client.call(&app, "GET", "/api/sessions").await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert!(
        refused["detail"]
            .as_str()
            .is_some_and(|detail| detail.contains("administrator")),
        "{refused}"
    );
    let staff = json!({ "sso_groups": ["nobody"] });
    app.users
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .write_group("staff", staff.as_object().expect("an object"))
        .expect("written");
    let (status, data) = client.status(&app).await;
    assert_eq!(
        (status, &data["held"], &data["settings"]["groups"]),
        (StatusCode::OK, &json!(false), &json!(["staff"]))
    );
}

#[tokio::test]
async fn approving_a_held_user_lets_them_in() {
    let (state, idp) = (tempfile::tempdir().expect("a directory"), provider().await);
    let app = server(state.path(), &idp, &[]);
    let client = sign_in(
        &app,
        &idp,
        json!({ "sub": "h-2", "preferred_username": "waiting" }),
        json!({}),
    )
    .await;
    assert_eq!(client.status(&app).await.1["held"], json!(true));
    app.users
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .approve("waiting", &[])
        .expect("approved");
    let (status, data) = client.status(&app).await;
    assert_eq!(
        (status, &data["held"], &data["settings"]["approved"]),
        (StatusCode::OK, &json!(false), &json!(true))
    );
    assert_eq!(
        client.call(&app, "GET", "/api/sessions").await.0,
        StatusCode::OK
    );
}

#[tokio::test]
async fn a_key_file_token_never_reaches_a_user_with_no_key() {
    let (state, idp) = (tempfile::tempdir().expect("a directory"), provider().await);
    let app = server(state.path(), &idp, &[]);
    let client = sign_in(
        &app,
        &idp,
        json!({ "sub": "a-1", "preferred_username": "alice" }),
        json!({}),
    )
    .await;
    let pair = rcgen::KeyPair::generate_for(&rcgen::PKCS_RSA_SHA256).expect("a key");
    let key_file = json!({ "private_key": pair.serialize_pem() });
    let (sid, _) = crate::api::tests::handshake(&app).await;
    let headers = [
        (
            "authorization",
            format!(
                "Bearer {}",
                crate::api::tests::token_for(&key_file, "alice", Some(&sid))
            ),
        ),
        ("x-session-id", sid),
    ];
    let (status, _, _) = call_full(&app, "POST", "/api/admin/status", &headers, "").await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(client.status(&app).await.0, StatusCode::OK);
}

#[tokio::test]
async fn each_protocol_binds_the_user_to_its_own_subject() {
    let (state, idp) = (tempfile::tempdir().expect("a directory"), provider().await);
    let saml = SamlIdp::publish(&idp);
    let app = saml_server(state.path(), &idp, &[]);
    sign_in(
        &app,
        &idp,
        json!({ "sub": "a-1", "preferred_username": "alice" }),
        json!({}),
    )
    .await;
    let (flow, relay, request) = saml_begin(&app).await;
    let location = post_acs(&app, &saml.response(&request, "alice", 1), &relay).await;
    assert_eq!(redeem(&app, &location, &flow).await.0, json!("alice"));
    let (_, fragment) = sign_in_callback(
        &app,
        &idp,
        json!({ "sub": "a-2", "preferred_username": "alice" }),
        json!({}),
    )
    .await;
    assert_eq!(fragment, ("sso-error".into(), "otherIdentity".into()));
}

/// A back-channel logout token of the provider's, with `claims` over a logout event and an ID.
fn logout_token(idp: &Shared, claims: &Value, key: Option<&EcdsaKeyPair>) -> String {
    let mut body = json!({
        "jti": crate::application_keys::token_urlsafe(16),
        "events": { "http://schemas.openid.net/event/backchannel-logout": {} },
    });
    for (name, value) in claims.as_object().into_iter().flatten() {
        body[name] = value.clone();
    }
    idp.lock().expect("the provider").id_token(&body, key)
}

async fn backchannel(app: &crate::api::Shared, token: &str) -> StatusCode {
    let body = format!("logout_token={token}");
    call_full(
        app,
        "POST",
        "/api/auth/oidc/backchannel-logout",
        &form_headers(),
        &body,
    )
    .await
    .0
}

#[tokio::test]
async fn a_backchannel_logout_ends_the_session_or_the_subject_it_names() {
    let (state, idp) = (tempfile::tempdir().expect("a directory"), provider().await);
    let app = server(state.path(), &idp, &[]);
    let first = sign_in(
        &app,
        &idp,
        json!({ "sub": "a-1", "sid": "s-1", "preferred_username": "alice" }),
        json!({}),
    )
    .await;
    let second = sign_in(
        &app,
        &idp,
        json!({ "sub": "a-1", "sid": "s-2", "preferred_username": "alice" }),
        json!({}),
    )
    .await;
    let forged = key();
    for (claims, key) in [
        (json!({ "sid": "s-1", "nonce": "n" }), None),
        (json!({ "sid": "s-1", "aud": "someone-else" }), None),
        (json!({ "sid": "s-1", "events": {} }), None),
        (json!({}), None),
        (json!({ "sid": "s-1" }), Some(&forged)),
    ] {
        let token = logout_token(&idp, &claims, key);
        assert_eq!(
            backchannel(&app, &token).await,
            StatusCode::BAD_REQUEST,
            "{claims}"
        );
    }
    let token = logout_token(&idp, &json!({ "sid": "s-1", "sub": "a-1" }), None);
    assert_eq!(backchannel(&app, &token).await, StatusCode::OK);
    assert_eq!(first.status(&app).await.0, StatusCode::UNAUTHORIZED);
    assert_eq!(second.status(&app).await.0, StatusCode::OK);
    assert_eq!(backchannel(&app, &token).await, StatusCode::BAD_REQUEST);
    let token = logout_token(&idp, &json!({ "sub": "a-1" }), None);
    assert_eq!(backchannel(&app, &token).await, StatusCode::OK);
    assert_eq!(second.status(&app).await.0, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn a_backchannel_logout_reaches_a_sign_in_whose_id_token_named_no_session() {
    let (state, idp) = (tempfile::tempdir().expect("a directory"), provider().await);
    let app = server(state.path(), &idp, &[]);
    let client = sign_in(
        &app,
        &idp,
        json!({ "sub": "a-1", "preferred_username": "alice" }),
        json!({}),
    )
    .await;
    let only_sid = logout_token(&idp, &json!({ "sid": "s-9" }), None);
    assert_eq!(backchannel(&app, &only_sid).await, StatusCode::OK);
    assert_eq!(client.status(&app).await.0, StatusCode::OK);
    let token = logout_token(&idp, &json!({ "sid": "s-9", "sub": "a-1" }), None);
    assert_eq!(backchannel(&app, &token).await, StatusCode::OK);
    assert_eq!(client.status(&app).await.0, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn a_frontchannel_logout_ends_the_session_it_names_for_this_provider() {
    let (state, idp) = (tempfile::tempdir().expect("a directory"), provider().await);
    let app = server(state.path(), &idp, &[]);
    let client = sign_in(
        &app,
        &idp,
        json!({ "sub": "a-1", "sid": "s-1", "preferred_username": "alice" }),
        json!({}),
    )
    .await;
    let issuer = idp.lock().expect("the provider").issuer.clone();
    let logout = |issuer: String| {
        let app = app.clone();
        async move {
            let query = form_body(&[("iss", &issuer), ("sid", "s-1")]);
            let path = format!("/api/auth/oidc/frontchannel-logout?{query}");
            let (status, headers, _) = call_full(&app, "GET", &path, &[], "").await;
            (
                status,
                header_text(&headers, "cache-control").map(str::to_owned),
            )
        }
    };
    logout("https://evil.example".into()).await;
    assert_eq!(client.status(&app).await.0, StatusCode::OK);
    assert_eq!(
        logout(issuer).await,
        (StatusCode::OK, Some("no-store".to_owned()))
    );
    assert_eq!(client.status(&app).await.0, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn saml_sign_in_asks_for_a_fresh_authentication_and_starts_a_web_sign_in() {
    let (state, idp) = (tempfile::tempdir().expect("a directory"), provider().await);
    let saml = SamlIdp::publish(&idp);
    let app = saml_server(state.path(), &idp, &[("sso_force_login", "true")]);
    for (serial, signed) in [(1, "assertion"), (2, "response")] {
        let (flow, relay, request, text) = saml_request(&app).await;
        assert!(text.contains("ForceAuthn=\"true\""), "{text}");
        assert!(
            text.contains(&format!("AssertionConsumerServiceURL=\"{ACS}\"")),
            "{text}"
        );
        assert!(
            text.contains(">https://sealskin.test/api/auth/saml/metadata</saml:Issuer>"),
            "{text}"
        );
        let document = if signed == "assertion" {
            saml.assertion_signed(&request, "alice", serial)
        } else {
            saml.response(&request, "alice", serial)
        };
        let location = post_acs(&app, &document, &relay).await;
        assert!(
            location.starts_with("/api/auth/saml/done?"),
            "{signed}: {location}"
        );
        let (username, cookie) = redeem(&app, &location, &flow).await;
        assert_eq!(username, json!("alice"));
        let kid = crate::sso::session_id(cookie.split_once('=').expect("a pair").1);
        let (status, data) = SignedIn { cookie, kid }.status(&app).await;
        assert_eq!(
            (status, &data["is_admin"]),
            (StatusCode::OK, &json!(true)),
            "{signed}"
        );
    }
}

#[tokio::test]
async fn a_wrapped_forged_assertion_is_refused() {
    let (state, idp) = (tempfile::tempdir().expect("a directory"), provider().await);
    let saml = SamlIdp::publish(&idp);
    let app = saml_server(state.path(), &idp, &[]);
    let assertion_of = |document: &str| {
        let start = document.find("<saml:Assertion ").expect("an assertion");
        let end = document.find("</saml:Assertion>").expect("its end") + "</saml:Assertion>".len();
        (start, end)
    };
    let unsigned = |assertion: &str| {
        let start = assertion.find("<ds:Signature").expect("a signature");
        let end = assertion.find("</ds:Signature>").expect("its end") + "</ds:Signature>".len();
        format!("{}{}", &assertion[..start], &assertion[end..]).replace(">alice<", ">mallory<")
    };
    // An unsigned copy naming another user before the signed one, under its ID.
    let (_, relay, request) = saml_begin(&app).await;
    let document = saml.assertion_signed(&request, "alice", 1);
    let (start, end) = assertion_of(&document);
    let wrapped = format!(
        "{}{}{}",
        &document[..start],
        unsigned(&document[start..end]),
        &document[start..]
    );
    assert_eq!(post_acs(&app, &wrapped, &relay).await, "/#sso-error=failed");
    // The signed assertion hidden in Extensions, an unsigned one of another user in its place.
    let (_, relay, request) = saml_begin(&app).await;
    let document = saml.assertion_signed(&request, "alice", 2);
    let (start, end) = assertion_of(&document);
    let forged = unsigned(&document[start..end]).replace("ID=\"a-2\"", "ID=\"a-forged\"");
    let hidden = format!(
        "{}<samlp:Extensions>{}</samlp:Extensions>{forged}{}",
        &document[..start],
        &document[start..end],
        &document[end..]
    );
    assert_eq!(post_acs(&app, &hidden, &relay).await, "/#sso-error=failed");
}

/// A browser signed in through the SAML provider as alice, with the session index `s-<serial>`.
async fn saml_signed_in(app: &crate::api::Shared, saml: &SamlIdp, serial: u32) -> SignedIn {
    let (flow, relay, request) = saml_begin(app).await;
    let location = post_acs(app, &saml.response(&request, "alice", serial), &relay).await;
    let (_, cookie) = redeem(app, &location, &flow).await;
    let kid = crate::sso::session_id(cookie.split_once('=').expect("a pair").1);
    SignedIn { cookie, kid }
}

/// A LogoutRequest by redirect for `name`'s session `session`, unsigned, as the query is signed.
fn logout_redirect(entity: &str, name: &str, session: &str, sig_alg: &str) -> String {
    let request = format!(
        "<samlp:LogoutRequest xmlns:samlp=\"{SAMLP}\" xmlns:saml=\"{SAML}\" ID=\"l-2\" Version=\"2.0\" \
         IssueInstant=\"2026-12-16T00:00:00Z\" Destination=\"https://sealskin.test/api/auth/saml/slo\">\
         <saml:Issuer>{entity}</saml:Issuer><saml:NameID>{name}</saml:NameID>\
         <samlp:SessionIndex>{session}</samlp:SessionIndex></samlp:LogoutRequest>"
    );
    let mut deflater =
        flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::default());
    std::io::Write::write_all(&mut deflater, request.as_bytes()).expect("deflated");
    let encoded = STANDARD.encode(deflater.finish().expect("deflated"));
    form_body(&[
        ("SAMLRequest", &encoded),
        ("RelayState", "r"),
        ("SigAlg", sig_alg),
    ])
}

fn with_signature(query: &str, signature: &[u8]) -> String {
    format!(
        "{query}&{}",
        form_body(&[("Signature", &STANDARD.encode(signature))])
    )
}

async fn slo(app: &crate::api::Shared, query: &str) -> (StatusCode, Option<String>) {
    let (status, headers, _) =
        call_full(app, "GET", &format!("/api/auth/saml/slo?{query}"), &[], "").await;
    (status, header_text(&headers, "location").map(str::to_owned))
}

#[tokio::test]
async fn a_signed_logout_request_ends_the_saml_sign_in() {
    let (state, idp) = (tempfile::tempdir().expect("a directory"), provider().await);
    let saml = SamlIdp::publish(&idp);
    let app = saml_server(state.path(), &idp, &[]);
    let client = saml_signed_in(&app, &saml, 1).await;
    assert_eq!(client.status(&app).await.0, StatusCode::OK);
    let query = logout_redirect(
        &saml.entity,
        "alice",
        "s-1",
        "http://www.w3.org/2001/04/xmldsig-more#ecdsa-sha256",
    );
    assert_eq!(slo(&app, &query).await.0, StatusCode::BAD_REQUEST);
    assert_eq!(client.status(&app).await.0, StatusCode::OK);
    let asn1 = EcdsaKeyPair::from_pkcs8(&signature::ECDSA_P256_SHA256_ASN1_SIGNING, &saml.pkcs8)
        .expect("a key");
    let signed = asn1
        .sign(&SystemRandom::new(), query.as_bytes())
        .expect("signed");
    let (status, location) = slo(&app, &with_signature(&query, signed.as_ref())).await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    let location = location.expect("a location");
    assert!(
        location.starts_with(&format!("{}/slo?SAMLResponse=", saml.entity)),
        "{location}"
    );
    assert_eq!(client.status(&app).await.0, StatusCode::UNAUTHORIZED);
}

/// A LogoutRequest by redirect for alice's session `session`, signed by `saml`'s key.
fn signed_logout_redirect(saml: &SamlIdp, session: &str) -> String {
    let query = logout_redirect(
        &saml.entity,
        "alice",
        session,
        "http://www.w3.org/2001/04/xmldsig-more#ecdsa-sha256",
    );
    let signed = EcdsaKeyPair::from_pkcs8(&signature::ECDSA_P256_SHA256_ASN1_SIGNING, &saml.pkcs8)
        .expect("a key")
        .sign(&SystemRandom::new(), query.as_bytes())
        .expect("signed");
    with_signature(&query, signed.as_ref())
}

/// A LogoutRequest by form for alice's session `session`, signed by `saml`'s key.
async fn slo_form(app: &crate::api::Shared, saml: &SamlIdp, session: &str) -> StatusCode {
    let body = form_body(&[(
        "SAMLRequest",
        &STANDARD.encode(saml.logout("alice", session)),
    )]);
    call_full(app, "POST", "/api/auth/saml/slo", &form_headers(), &body)
        .await
        .0
}

#[tokio::test]
async fn a_response_signed_with_the_saml_providers_new_key_signs_in() {
    let (state, idp) = (tempfile::tempdir().expect("a directory"), provider().await);
    let app = saml_server(state.path(), &idp, &[]);
    saml_signed_in(&app, &SamlIdp::publish(&idp), 1).await;
    let exchanged = SamlIdp::publish(&idp);
    let (_, relay, request) = saml_begin(&app).await;
    let location = post_acs(&app, &exchanged.response(&request, "alice", 2), &relay).await;
    assert!(
        location.starts_with("/api/auth/saml/done?ticket="),
        "{location}"
    );
}

#[tokio::test]
async fn a_logout_signed_with_the_saml_providers_new_key_ends_the_sign_in() {
    let idp = provider().await;
    for by_form in [true, false] {
        let state = tempfile::tempdir().expect("a directory");
        let app = saml_server(state.path(), &idp, &[]);
        let client = saml_signed_in(&app, &SamlIdp::publish(&idp), 1).await;
        let exchanged = SamlIdp::publish(&idp);
        let status = if by_form {
            slo_form(&app, &exchanged, "s-1").await
        } else {
            slo(&app, &signed_logout_redirect(&exchanged, "s-1"))
                .await
                .0
        };
        assert_eq!(status, StatusCode::SEE_OTHER, "by form: {by_form}");
        assert_eq!(client.status(&app).await.0, StatusCode::UNAUTHORIZED);
    }
}

#[tokio::test]
async fn a_stranger_has_the_saml_metadata_read_again_once_a_minute_at_most() {
    let (state, idp) = (tempfile::tempdir().expect("a directory"), provider().await);
    let saml = SamlIdp::publish(&idp);
    let app = saml_server(state.path(), &idp, &[]);
    let stranger = SamlIdp {
        key: key(),
        entity: saml.entity.clone(),
        pkcs8: rcgen::KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256)
            .expect("a key")
            .serialize_der(),
    };
    let reads = || idp.lock().expect("the provider").saml_metadata_reads;
    let (_, relay, request) = saml_begin(&app).await;
    assert_eq!(reads(), 1);
    // Sent at once, they wait for the one reading.
    let (document, query) = (
        stranger.response(&request, "alice", 1),
        signed_logout_redirect(&stranger, "s-1"),
    );
    let (location, (redirect, _), form) = tokio::join!(
        post_acs(&app, &document, &relay),
        slo(&app, &query),
        slo_form(&app, &stranger, "s-1"),
    );
    assert_eq!(
        (location.as_str(), redirect, form),
        (
            "/#sso-error=failed",
            StatusCode::BAD_REQUEST,
            StatusCode::BAD_REQUEST
        )
    );
    assert_eq!(reads(), 2);
    // Within the minute nothing has it read again, a new key of the provider's included.
    let exchanged = SamlIdp::publish(&idp);
    assert_eq!(
        slo_form(&app, &exchanged, "s-1").await,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(reads(), 2);
}

#[tokio::test]
async fn a_logout_request_by_redirect_signed_with_ml_dsa_is_checked_against_a_key_of_its_level() {
    use aws_lc_rs::signature::{ML_DSA_65_SIGNING, PqdsaKeyPair};
    let (state, idp) = (tempfile::tempdir().expect("a directory"), provider().await);
    let saml = SamlIdp::publish(&idp);
    let pair = rcgen::KeyPair::generate_for(&rcgen::PKCS_ML_DSA_65).expect("a key");
    let cert = rcgen::CertificateParams::new(vec!["idp.test".to_owned()])
        .expect("parameters")
        .self_signed(&pair)
        .expect("a certificate");
    let ml_dsa =
        PqdsaKeyPair::from_pkcs8(&ML_DSA_65_SIGNING, &pair.serialize_der()).expect("a key");
    {
        let mut provider = idp.lock().expect("the provider");
        provider.saml_metadata = provider.saml_metadata.replacen(
            "</md:KeyDescriptor>",
            &format!(
                "</md:KeyDescriptor><md:KeyDescriptor use=\"signing\"><ds:KeyInfo xmlns:ds=\"{DS_NS}\"><ds:X509Data>\
                 <ds:X509Certificate>{}</ds:X509Certificate></ds:X509Data></ds:KeyInfo></md:KeyDescriptor>",
                STANDARD.encode(cert.der())
            ),
            1,
        );
    }
    let app = saml_server(state.path(), &idp, &[]);
    let client = saml_signed_in(&app, &saml, 1).await;
    let more26 = crate::sso::xmldsig::MORE26;
    let signed = |level: &str| {
        let query = logout_redirect(
            &saml.entity,
            "alice",
            "s-1",
            &format!("{more26}ml-dsa-{level}"),
        );
        let mut signature = vec![0; ML_DSA_65_SIGNING.signature_len()];
        let length = ml_dsa
            .sign(query.as_bytes(), &mut signature)
            .expect("signed");
        signature.truncate(length);
        with_signature(&query, &signature)
    };
    for refused in [signed("44"), format!("{}&RelayState=other", signed("65"))] {
        assert_eq!(slo(&app, &refused).await.0, StatusCode::BAD_REQUEST);
    }
    assert_eq!(client.status(&app).await.0, StatusCode::OK);
    assert_eq!(slo(&app, &signed("65")).await.0, StatusCode::SEE_OTHER);
    assert_eq!(client.status(&app).await.0, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn a_malformed_logout_request_is_refused() {
    let (state, idp) = (tempfile::tempdir().expect("a directory"), provider().await);
    SamlIdp::publish(&idp);
    let app = saml_server(state.path(), &idp, &[]);
    for query in [
        "SAMLRequest=%%%&Signature=!!&SigAlg=x",
        "SAMLRequest=bm90IGRlZmxhdGVk",
    ] {
        assert_eq!(slo(&app, query).await.0, StatusCode::BAD_REQUEST, "{query}");
    }
    let body = form_body(&[("SAMLRequest", "not base64!")]);
    let (status, _, _) =
        call_full(&app, "POST", "/api/auth/saml/slo", &form_headers(), &body).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn a_sign_in_short_for_want_of_a_refresh_token_is_logged_with_the_remedy() {
    crate::logging::captured::start();
    crate::sso::oidc::forget_short_sign_in();
    let (state, idp) = (tempfile::tempdir().expect("a directory"), provider().await);
    let app = server(state.path(), &idp, &[]);
    let short = "since the provider gave no refresh token";
    let logged = || crate::logging::captured::containing(short);
    let no_refresh = json!({ "refresh_token": null });
    sign_in(
        &app,
        &idp,
        json!({ "sub": "short-1", "preferred_username": "shorty" }),
        no_refresh.clone(),
    )
    .await;
    let lines = logged();
    assert!(
        lines.len() == 1 && lines[0].contains("offline_access"),
        "{lines:?}"
    );
    let answer = crate::sso::provider::test(&app.settings, &app.sso_flows, "oidc", BASE).await;
    assert_eq!(answer["short_sign_in"], true);
    // Said once an hour, and never for a sign-in that refreshes.
    sign_in(
        &app,
        &idp,
        json!({ "sub": "short-2", "preferred_username": "shorty2" }),
        no_refresh,
    )
    .await;
    crate::sso::oidc::forget_short_sign_in();
    sign_in(
        &app,
        &idp,
        json!({ "sub": "long-1", "preferred_username": "longy" }),
        json!({}),
    )
    .await;
    assert_eq!(logged().len(), 1);
}

#[tokio::test]
async fn the_oidc_test_finds_a_client_the_provider_refuses() {
    // What the client is registered with -> whether the test passes. The settings name `sealskin`
    // with `s3cret`.
    let grants: &[&str] = &["authorization_code", "refresh_token"];
    for (client, grants, passes) in [
        ("sealskin:s3cret", grants, true),
        ("sealskin:another", grants, false),
        // A client that may not refresh, whose secret is told all the same.
        ("sealskin:s3cret", &grants[..1], true),
        ("sealskin:another", &grants[..1], false),
    ] {
        let (state, idp) = (tempfile::tempdir().expect("a directory"), provider().await);
        {
            let mut idp = idp.lock().expect("the provider");
            idp.client = client;
            idp.grants = grants;
        }
        let app = server(state.path(), &idp, &[]);
        let answer = crate::sso::provider::test(&app.settings, &app.sso_flows, "oidc", BASE).await;
        assert_eq!(answer["ok"], passes, "{client}, {grants:?}: {answer}");
        let told = answer["error"].as_str().unwrap_or_default();
        assert_eq!(told.contains("client secret"), !passes, "{told}");
        // Authentik refuses the client for a redirect address it does not know, too.
        let asked = idp.lock().expect("the provider").token_calls[0].clone();
        assert_eq!(
            asked["redirect_uri"],
            format!("{BASE}/api/auth/oidc/callback")
        );
    }
}

#[tokio::test]
async fn the_oidc_test_says_whether_refresh_tokens_are_asked_for() {
    let (state, idp) = (tempfile::tempdir().expect("a directory"), provider().await);
    let app = server(state.path(), &idp, &[]);
    let answer = crate::sso::provider::test(&app.settings, &app.sso_flows, "oidc", BASE).await;
    assert_eq!(
        (&answer["ok"], &answer["offline_access"]),
        (&json!(true), &json!("absent"))
    );
}
