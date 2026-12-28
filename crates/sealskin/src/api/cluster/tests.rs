// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The cluster's records and the peer listener through the router, as the Python server's
//! `test_cluster.py`, `test_store.py`, and `test_peer_pq_certificate.py` hold them.

use std::path::Path;

use axum::http::StatusCode;
use serde_json::{Map, Value, json};

use super::super::tests::{call_counted, call_full, root_key, sign_in, start_with, web};
use super::Shared;
use crate::cluster::{self, peer};
use crate::persistence;

/// A server whose node is named `east`.
fn start(state: &Path) -> Shared {
    start_with(state, &[])
}

/// Another node of the cluster, whose key the test holds: its id and its key.
fn other_node(
    app: &Shared,
    name: &str,
    roles: &[&str],
    approved: bool,
) -> (String, crate::keys::ServerKey) {
    let (private, public) =
        crate::keys::generate(aws_lc_rs::rsa::KeySize::Rsa2048).expect("a key pair");
    let node_id = format!("{name}-node");
    let record = json!({
        "id": node_id, "name": name, "public_key": public, "address": format!("{name}:8444"),
        "roles": roles, "approved": approved, "pool": "default", "peer_cert": "",
    });
    persistence::write_yaml(
        &app.cluster.node_file(&node_id).expect("a record path"),
        &record,
    )
    .expect("written");
    cluster::apply_registry(app);
    let key = crate::keys::ServerKey::from_pem(private.as_bytes()).expect("a key");
    (node_id, key)
}

/// A peer request's `Authorization`, signed as `node_id` with `key`.
fn signed(
    app: &Shared,
    node_id: &str,
    key: &crate::keys::ServerKey,
    method: &str,
    path: &str,
    body: &[u8],
    act: Option<Value>,
) -> String {
    let now = cluster::now().floor() as i64;
    let mut claims = Map::new();
    claims.insert("iss".into(), json!(node_id));
    claims.insert("aud".into(), json!(app.cluster.node_id));
    claims.insert("iat".into(), json!(now));
    claims.insert("exp".into(), json!(now + 60));
    claims.insert(
        "jti".into(),
        json!(crate::application_keys::token_urlsafe(12)),
    );
    claims.insert("m".into(), json!(method));
    claims.insert("p".into(), json!(peer::wire_path(path)));
    let hash = aws_lc_rs::digest::digest(&aws_lc_rs::digest::SHA256, body);
    claims.insert("b".into(), json!(cluster::hex(hash.as_ref())));
    if let Some(act) = act {
        claims.insert("act".into(), act);
    }
    let token = crate::jwt::encode(&claims, |data| key.sign_pkcs1(data)).expect("signed");
    format!("SealSkin-Node {token}")
}

/// What the web app sends for the administrator signed in with the root key.
async fn as_root(app: &Shared, state: &Path) -> Vec<(&'static str, String)> {
    let (cookie, _) = sign_in(app, &root_key(state)).await;
    let mut headers = web(app);
    headers.push(("cookie", cookie));
    headers
}

/// What the proxy's peer listener marks a request with, and a signature.
fn on_peer(app: &Shared, authorization: String) -> Vec<(&'static str, String)> {
    vec![
        ("x-sealskin-secret", app.proxy_secret.clone()),
        ("x-sealskin-listener", "peer".into()),
        ("authorization", authorization),
    ]
}

#[tokio::test]
async fn the_first_node_of_a_store_approves_itself_and_is_known_by_its_name() {
    let state = tempfile::tempdir().expect("a directory");
    let app = start(state.path());
    assert!(app.cluster.is_approved(None) && !app.cluster.is_clustered());
    let record = app.cluster.node("east").expect("its record");
    assert_eq!(record["approved"], json!(true));
    assert_eq!(record["pool"], json!("default"));
    assert!(
        record["peer_cert"]
            .as_str()
            .is_some_and(|pem| pem.contains("BEGIN CERTIFICATE"))
    );
    assert_eq!(record["public_key"], json!(app.key.public_pem()));
    assert_eq!(
        app.cluster.node_id,
        crate::server::node_id_for(&app.settings.node_name)
    );
    assert_eq!(crate::server::node_id_for(" GPU Box #2 "), "gpu-box-2");
    assert_eq!(crate::server::node_id_for("***"), "node");
}

#[tokio::test]
async fn a_node_started_again_with_a_new_key_takes_its_record_over() {
    let state = tempfile::tempdir().expect("a directory");
    let app = start(state.path());
    let mut record = app.cluster.node("east").expect("its record");
    record.insert(
        "public_key".into(),
        json!("-----BEGIN PUBLIC KEY-----\nold\n-----END PUBLIC KEY-----\n"),
    );
    record.insert("pool".into(), json!("gpu"));
    persistence::write_yaml(
        &app.cluster.node_file("east").expect("a record path"),
        &Value::Object(record),
    )
    .expect("written");
    cluster::apply_registry(&app);
    let taken = app.cluster.node("east").expect("its record");
    assert_eq!(taken["public_key"], json!(app.key.public_pem()));
    assert_eq!(
        (taken["pool"].as_str(), taken["approved"].as_bool()),
        (Some("gpu"), Some(true))
    );
}

#[tokio::test]
async fn a_peer_request_is_taken_only_signed_by_an_approved_node_on_the_peer_listener() {
    let state = tempfile::tempdir().expect("a directory");
    let app = start(state.path());
    let (node_id, key) = other_node(&app, "bravo", &["runtime"], true);
    let token = signed(&app, &node_id, &key, "GET", "/peer/status", b"", None);
    let off = vec![("authorization", token.clone())];
    assert_eq!(
        call_full(&app, "GET", "/peer/status", &off, "").await.0,
        StatusCode::UNAUTHORIZED
    );
    let (status, _, answer) = call_full(
        &app,
        "GET",
        "/peer/status",
        &on_peer(&app, token.clone()),
        "",
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(answer["id"], json!("east"));
    assert_eq!(
        call_full(&app, "GET", "/peer/status", &on_peer(&app, token), "")
            .await
            .0,
        StatusCode::UNAUTHORIZED,
        "a token is taken once"
    );
    let other = signed(&app, &node_id, &key, "POST", "/peer/notify", b"", None);
    assert_eq!(
        call_full(&app, "GET", "/peer/status", &on_peer(&app, other), "")
            .await
            .0,
        StatusCode::UNAUTHORIZED
    );
    let mut record = app.cluster.node(&node_id).expect("its record");
    record.insert("approved".into(), json!(false));
    persistence::write_yaml(
        &app.cluster.node_file(&node_id).expect("a record path"),
        &Value::Object(record),
    )
    .expect("written");
    cluster::apply_registry(&app);
    let fresh = signed(&app, &node_id, &key, "GET", "/peer/status", b"", None);
    assert_eq!(
        call_full(&app, "GET", "/peer/status", &on_peer(&app, fresh), "")
            .await
            .0,
        StatusCode::FORBIDDEN
    );
}

#[tokio::test]
async fn a_frontend_does_not_act_for_an_inactive_administrator_of_the_provider() {
    let state = tempfile::tempdir().expect("a directory");
    let app = start(state.path());
    let (front, front_key) = other_node(&app, "charlie", &["frontend"], true);
    let act = json!({
        "username": "alice", "provider_groups": ["admins"], "is_admin": true, "via": "saml",
    });
    for (active, expected) in [(true, StatusCode::OK), (false, StatusCode::FORBIDDEN)] {
        let mut settings = crate::users::default_user_settings();
        settings.insert("active".into(), json!(active));
        {
            let mut users = app
                .users
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if active {
                users.create_user("alice", None, &settings).expect("a user");
            } else {
                users
                    .update_user_settings("alice", &settings)
                    .expect("saved");
            }
        }
        let path = "/api/admin/status";
        let act = Some(act.clone());
        let token = signed(&app, &front, &front_key, "POST", path, b"{}", act);
        let (status, _, answer) = call_full(&app, "POST", path, &on_peer(&app, token), "{}").await;
        assert_eq!(status, expected, "{answer}");
    }
}

#[tokio::test]
async fn only_a_frontend_may_act_for_a_user() {
    let state = tempfile::tempdir().expect("a directory");
    let app = start(state.path());
    app.users
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .create_user("alice", None, &crate::users::default_user_settings())
        .expect("a user");
    let act =
        json!({ "username": "alice", "provider_groups": [], "is_admin": false, "via": "oidc" });
    let (runtime, runtime_key) = other_node(&app, "bravo", &["runtime"], true);
    let token = signed(
        &app,
        &runtime,
        &runtime_key,
        "POST",
        "/api/admin/status",
        b"{}",
        Some(act.clone()),
    );
    let (status, _, _) = call_full(
        &app,
        "POST",
        "/api/admin/status",
        &on_peer(&app, token),
        "{}",
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (front, front_key) = other_node(&app, "charlie", &["frontend"], true);
    let token = signed(
        &app,
        &front,
        &front_key,
        "POST",
        "/api/admin/status",
        b"{}",
        Some(act.clone()),
    );
    let (status, _, answer) = call_full(
        &app,
        "POST",
        "/api/admin/status",
        &on_peer(&app, token),
        "{}",
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(
        (answer["username"].as_str(), answer["via"].as_str()),
        (Some("alice"), Some("oidc"))
    );
    let tampered = signed(
        &app,
        &front,
        &front_key,
        "POST",
        "/api/admin/status",
        b"{}",
        Some(act),
    );
    let (status, _, _) = call_full(
        &app,
        "POST",
        "/api/admin/status",
        &on_peer(&app, tampered),
        "{\"x\":1}",
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn a_join_code_admits_one_node_that_proves_it() {
    let state = tempfile::tempdir().expect("a directory");
    let app = start(state.path());
    let issued = cluster::create_join_code(&app, "gpu").expect("a code");
    let (code_id, secret) = issued["code"]
        .as_str()
        .expect("a code")
        .split_once('.')
        .expect("two halves");
    let mut record = cluster::self_record(&app);
    record.insert("id".into(), json!("bravo"));
    record.insert("name".into(), json!("bravo"));
    let record = Value::Object(record);
    let proof = cluster::proof(&cluster::join_key(secret), &record);
    let wrong = cluster::proof(&cluster::join_key("guess"), &record);
    let marks = vec![
        ("x-sealskin-secret", app.proxy_secret.clone()),
        ("x-sealskin-listener", "peer".into()),
        ("content-type", "application/json".into()),
    ];
    let body =
        |proof: &str| json!({ "code_id": code_id, "record": record, "proof": proof }).to_string();
    assert_eq!(
        call_full(&app, "POST", "/peer/join", &marks, &body(&wrong))
            .await
            .0,
        StatusCode::FORBIDDEN
    );
    let plain = vec![("content-type", "application/json".into())];
    assert_eq!(
        call_full(&app, "POST", "/peer/join", &plain, &body(&proof))
            .await
            .0,
        StatusCode::NOT_FOUND
    );
    let (charlie, _) = other_node(&app, "charlie", &["runtime"], true);
    self::status(&app, &charlie, Vec::new());
    peer::tests::answer_calls([]);
    let (status, _, admitted) = call_full(&app, "POST", "/peer/join", &marks, &body(&proof)).await;
    assert_eq!(
        peer::tests::called(&charlie),
        ["POST /peer/notify"],
        "the others hear of it before it asks them"
    );
    assert_eq!(status, StatusCode::OK, "{admitted}");
    assert_eq!(admitted["store_node"]["id"], json!("east"));
    assert_eq!(
        admitted["proof"],
        json!(cluster::proof(
            &cluster::join_key(secret),
            &admitted["store_node"]
        ))
    );
    let joined = app.cluster.node("bravo").expect("its record");
    assert_eq!(
        (joined["approved"].as_bool(), joined["pool"].as_str()),
        (Some(true), Some("gpu"))
    );
    assert_eq!(
        call_full(&app, "POST", "/peer/join", &marks, &body(&proof))
            .await
            .0,
        StatusCode::FORBIDDEN,
        "once"
    );
}

#[tokio::test]
async fn a_node_that_joined_itself_sends_a_new_one_to_the_keeper() {
    let state = tempfile::tempdir().expect("a directory");
    let app = start(state.path());
    let (keeper, _) = other_node(&app, "keeper", &["frontend"], true);
    let mut joined = app.cluster.node(&keeper).expect("its record");
    joined.insert("address".into(), json!("before:8444"));
    persistence::write_yaml(
        &std::path::Path::new(&app.settings.node_state_path).join("join.yml"),
        &json!({ "store_node": joined, "joined_at": 1.0 }),
    )
    .expect("written");
    let issued = cluster::create_join_code(&app, "gpu").expect("a code");
    let (code_id, secret) = issued["code"]
        .as_str()
        .and_then(|code| code.split_once('.'))
        .expect("two halves");
    let mut record = cluster::self_record(&app);
    record.insert("id".into(), json!("bravo"));
    let proof = cluster::proof(&cluster::join_key(secret), &Value::Object(record.clone()));
    let admitted = cluster::accept_join(&app, code_id, &record, &proof).expect("admitted");
    assert_eq!(admitted["store_node"]["id"], json!(keeper));
    assert_eq!(
        admitted["store_node"]["address"], "keeper:8444",
        "where it is now"
    );
}

#[tokio::test]
async fn the_keeper_serves_shared_objects_to_peers_within_what_each_may_write() {
    let state = tempfile::tempdir().expect("a directory");
    let app = start(state.path());
    let (node_id, key) = other_node(&app, "bravo", &["runtime"], true);
    let send = |method: &'static str,
                path: String,
                body: &'static str,
                extra: Vec<(&'static str, String)>| {
        let app = app.clone();
        let (node_id, token) = (
            node_id.clone(),
            signed(&app, &node_id, &key, method, &path, body.as_bytes(), None),
        );
        let _ = node_id;
        async move {
            let mut headers = on_peer(&app, token);
            headers.extend(extra);
            call_full(&app, method, &path, &headers, body).await
        }
    };
    persistence::write_yaml(
        &Path::new(&app.settings.cluster_path).join("application_keys.yml"),
        &json!({}),
    )
    .expect("written");
    assert_eq!(
        send(
            "GET",
            "/peer/store/cluster/application_keys.yml".into(),
            "",
            vec![]
        )
        .await
        .0,
        StatusCode::OK
    );
    assert_eq!(
        send("GET", "/peer/store/sessions.yml".into(), "", vec![])
            .await
            .0,
        StatusCode::BAD_REQUEST
    );
    let (_, _, listed) = send(
        "GET",
        "/peer/store/".into(),
        "",
        vec![("x-sealskin-list", "cluster/".into())],
    )
    .await;
    assert!(listed.get("cluster/nodes/east.yml").is_some(), "{listed}");
    assert_eq!(
        send("PUT", "/peer/store/keys/users/mallory".into(), "x", vec![])
            .await
            .0,
        StatusCode::FORBIDDEN
    );
    let own = format!("/peer/store/cluster/nodes/{node_id}.yml");
    // A node with no record has no standing to keep.
    let record = app.cluster.node(&node_id).expect("its record");
    persistence::remove(&app.cluster.node_file(&node_id).expect("a record path")).expect("removed");
    assert_eq!(
        send(
            "PUT",
            own.clone(),
            "id: x\n",
            vec![("if-none-match", "*".into())]
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );
    persistence::write_yaml(
        &app.cluster.node_file(&node_id).expect("a record path"),
        &Value::Object(record),
    )
    .expect("written");
    assert_eq!(
        send(
            "PUT",
            own.clone(),
            "id: y\n",
            vec![("if-none-match", "*".into())]
        )
        .await
        .0,
        StatusCode::PRECONDITION_FAILED
    );
    // It rewrites its own record, and keeps the roles, approval, and pool it was admitted with.
    let asked = format!(
        "id: {node_id}\nname: bravo2\nroles:\n- frontend\n- runtime\npool: gpu\napproved: true\n"
    );
    let asked: &'static str = Box::leak(asked.into_boxed_str());
    assert_eq!(send("PUT", own, asked, vec![]).await.0, StatusCode::OK);
    let kept = app.cluster.node(&node_id).expect("its record");
    assert_eq!(
        (
            &kept["name"],
            &kept["roles"],
            &kept["pool"],
            &kept["approved"]
        ),
        (
            &json!("bravo2"),
            &json!(["runtime"]),
            &json!("default"),
            &json!(true)
        )
    );
}

#[tokio::test]
async fn a_peer_signature_binds_the_path_as_it_goes_on_the_wire() {
    let state = tempfile::tempdir().expect("a directory");
    let app = start(state.path());
    let (node_id, key) = other_node(&app, "bravo", &["runtime"], true);
    for (wire, kept) in [
        ("files/alice/My%20Doc.txt", "files/alice/My Doc.txt"),
        (
            "files/alice/%C3%9Cberblick.txt",
            "files/alice/Überblick.txt",
        ),
        ("files/alice/a%2Bb%26c%3Dd.txt", "files/alice/a+b&c=d.txt"),
    ] {
        let path = format!("/peer/store/{wire}");
        let token = signed(&app, &node_id, &key, "PUT", &path, b"hello", None);
        let (status, _, answer) =
            call_full(&app, "PUT", &path, &on_peer(&app, token), "hello").await;
        assert_eq!(status, StatusCode::OK, "{wire}: {answer}");
        assert_eq!(
            app.files.get(&app.settings, kept).map(|(data, _)| data),
            Some(b"hello".to_vec())
        );
        let token = signed(
            &app,
            &node_id,
            &key,
            "GET",
            "/peer/store/files/alice/other.txt",
            b"",
            None,
        );
        assert_eq!(
            call_full(&app, "GET", &path, &on_peer(&app, token), "")
                .await
                .0,
            StatusCode::UNAUTHORIZED
        );
    }
    // A path given decoded is signed as the client will encode it.
    let token = signed(
        &app,
        &node_id,
        &key,
        "GET",
        "/peer/store/files/alice/My Doc.txt",
        b"",
        None,
    );
    let (status, _, _) = call_full(
        &app,
        "GET",
        "/peer/store/files/alice/My%20Doc.txt",
        &on_peer(&app, token),
        "",
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        peer::wire_path("/peer/status?q=a b"),
        "/peer/status?q=a%20b"
    );
}

#[tokio::test]
async fn a_home_recorded_on_a_node_that_is_gone_is_this_nodes_again() {
    let state = tempfile::tempdir().expect("a directory");
    let app = start(state.path());
    app.users
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .create_user("alice", None, &crate::users::default_user_settings())
        .expect("a user");
    let storage = Path::new(&app.settings.storage_path);
    for home in ["work", "games", "old"] {
        std::fs::create_dir_all(storage.join("alice").join(home)).expect("a home");
    }
    let (other, _) = other_node(&app, "bravo", &["runtime"], true);
    let records = Path::new(&app.settings.cluster_path);
    crate::homes::record_home(records, "alice", "work", Some(&other)).expect("recorded");
    crate::homes::record_home(records, "alice", "games", Some("east")).expect("recorded");
    crate::homes::record_home(records, "alice", "old", Some("deadbeefdeadbeef")).expect("recorded");
    cluster::adopt_local_homes(&app);
    // A living node's record stands; a vanished node's home, like an unrecorded one, is adopted.
    assert_eq!(app.cluster.node_of_home("alice", "work"), Some(other));
    assert_eq!(
        app.cluster.node_of_home("alice", "games").as_deref(),
        Some("east")
    );
    assert_eq!(
        app.cluster.node_of_home("alice", "old").as_deref(),
        Some("east")
    );
}

#[tokio::test]
async fn only_a_frontend_has_another_node_drop_a_users_storage_or_hand_an_upload_over() {
    let state = tempfile::tempdir().expect("a directory");
    let app = start(state.path());
    let home = Path::new(&app.settings.storage_path).join("alice/games");
    std::fs::create_dir_all(&home).expect("a home");
    let (runtime, runtime_key) = other_node(&app, "delta", &["runtime"], true);
    let (front, front_key) = other_node(&app, "charlie", &["frontend"], true);
    let drop = |node_id: &str, key: &crate::keys::ServerKey| {
        on_peer(
            &app,
            signed(&app, node_id, key, "DELETE", "/peer/users/alice", b"", None),
        )
    };
    assert_eq!(
        call_full(
            &app,
            "DELETE",
            "/peer/users/alice",
            &drop(&runtime, &runtime_key),
            ""
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );
    assert!(home.is_dir());
    assert_eq!(
        call_full(
            &app,
            "DELETE",
            "/peer/users/alice",
            &drop(&front, &front_key),
            ""
        )
        .await
        .0,
        StatusCode::NO_CONTENT
    );
    assert!(!home.parent().expect("a parent").exists());
    let upload = "123e4567-e89b-42d3-a456-426614174000";
    let put = |node_id: &str, key: &crate::keys::ServerKey, name: &str, body: &'static str| {
        let path = format!("/peer/upload/alice/{upload}/{name}");
        let headers = on_peer(
            &app,
            signed(&app, node_id, key, "PUT", &path, body.as_bytes(), None),
        );
        (path, headers, body)
    };
    let (path, headers, body) = put(&runtime, &runtime_key, "chunk_0", "evil");
    assert_eq!(
        call_full(&app, "PUT", &path, &headers, body).await.0,
        StatusCode::FORBIDDEN
    );
    assert!(
        !Path::new(&app.settings.upload_dir)
            .join("alice")
            .join(upload)
            .exists()
    );
    for (name, expected) in [
        ("chunk_0", StatusCode::NO_CONTENT),
        ("metadata.json", StatusCode::NO_CONTENT),
        ("chunk_x", StatusCode::BAD_REQUEST),
    ] {
        let (path, headers, body) = put(&front, &front_key, name, "data");
        assert_eq!(
            call_full(&app, "PUT", &path, &headers, body).await.0,
            expected,
            "{name}"
        );
    }
    let written = std::fs::read(
        Path::new(&app.settings.upload_dir)
            .join("alice")
            .join(upload)
            .join("chunk_0"),
    );
    assert_eq!(written.ok(), Some(b"data".to_vec()));
    let (path, headers, body) = put(&front, &front_key, "..%2Fescape", "data");
    let escaped = call_full(&app, "PUT", &path, &headers, body).await.0;
    // The decoded `..` matches no route, as in Starlette, so nothing is written.
    assert_eq!(escaped, StatusCode::NOT_FOUND);
    assert!(
        !Path::new(&app.settings.upload_dir)
            .join("alice/escape")
            .exists()
    );
}

#[tokio::test]
async fn only_the_node_holding_a_home_moves_it_here_or_takes_it_back() {
    let state = tempfile::tempdir().expect("a directory");
    let app = start(state.path());
    let (owner, owner_key) = other_node(&app, "echo", &["runtime"], true);
    let (other, other_key) = other_node(&app, "foxtrot", &["runtime"], true);
    let records = Path::new(&app.settings.cluster_path);
    crate::homes::record_home(records, "alice", "games", Some(&owner)).expect("recorded");
    let home = Path::new(&app.settings.storage_path).join("alice/games");
    let path = "/peer/homes/alice/games";
    let token = signed(&app, &other, &other_key, "PUT", path, b"", None);
    assert_eq!(
        call_full(&app, "PUT", path, &on_peer(&app, token), "")
            .await
            .0,
        StatusCode::FORBIDDEN
    );
    std::fs::create_dir_all(&home).expect("a home");
    let token = signed(&app, &other, &other_key, "DELETE", path, b"", None);
    assert_eq!(
        call_full(&app, "DELETE", path, &on_peer(&app, token), "")
            .await
            .0,
        StatusCode::FORBIDDEN
    );
    assert!(
        home.is_dir(),
        "another node cannot remove a copy it did not send"
    );
    let token = signed(&app, &owner, &owner_key, "DELETE", path, b"", None);
    assert_eq!(
        call_full(&app, "DELETE", path, &on_peer(&app, token), "")
            .await
            .0,
        StatusCode::NO_CONTENT
    );
    assert!(
        !home.exists(),
        "the node that sent it takes back a move that failed"
    );
}

#[tokio::test]
async fn a_home_sent_whole_is_unpacked_in_place_and_one_that_is_not_leaves_nothing() {
    let state = tempfile::tempdir().expect("a directory");
    let app = start(state.path());
    let (owner, owner_key) = other_node(&app, "echo", &["runtime"], true);
    let records = Path::new(&app.settings.cluster_path);
    crate::homes::record_home(records, "alice", "games", Some(&owner)).expect("recorded");
    let source = tempfile::tempdir().expect("a directory");
    std::fs::create_dir_all(source.path().join("games/saves")).expect("a home");
    std::fs::write(source.path().join("games/saves/one.sav"), "progress").expect("a file");
    let mode = |path: &Path, mode: u32| {
        std::fs::set_permissions(path, std::os::unix::fs::PermissionsExt::from_mode(mode))
            .expect("a mode");
    };
    let modules = source.path().join("games/go/mod");
    std::fs::create_dir_all(&modules).expect("a cache");
    std::fs::write(modules.join("go.sum"), "sums").expect("a file");
    std::fs::hard_link(modules.join("go.sum"), source.path().join("games/twin")).expect("a link");
    std::os::unix::fs::symlink("/etc/hosts", source.path().join("games/hosts")).expect("a link");
    std::fs::hard_link(
        source.path().join("games/hosts"),
        source.path().join("games/go/hosts"),
    )
    .expect("a link to a link");
    mode(&modules.join("go.sum"), 0o666);
    mode(&modules, 0o555);
    let archive = tokio::process::Command::new("tar")
        .arg("-C")
        .arg(source.path())
        .args(["-cf", "-", "--", "games"])
        .output()
        .await
        .expect("tar");
    let path = "/peer/homes/alice/games";
    // A streamed body is not bound: its token says `-`.
    let unbound = |key: &crate::keys::ServerKey| {
        let now = cluster::now().floor() as i64;
        let claims = json!({
            "iss": owner, "aud": "east", "iat": now, "exp": now + 60,
            "jti": crate::application_keys::token_urlsafe(12), "m": "PUT", "p": path, "b": "-",
        });
        let Value::Object(claims) = claims else {
            unreachable!("an object")
        };
        format!(
            "SealSkin-Node {}",
            crate::jwt::encode(&claims, |data| key.sign_pkcs1(data)).expect("signed")
        )
    };
    let home = Path::new(&app.settings.storage_path).join("alice/games");
    let sent = axum::body::Bytes::from(archive.stdout);
    for cut in [true, false] {
        let mut request = axum::http::Request::builder().method("PUT").uri(path);
        for (name, value) in on_peer(&app, unbound(&owner_key)) {
            request = request.header(name, value);
        }
        let mut chunks = vec![Ok(sent.clone())];
        if cut {
            chunks.push(Err(std::io::Error::other("the sender died")));
        }
        let body = axum::body::Body::from_stream(futures_util::stream::iter(chunks));
        let response = tower::ServiceExt::oneshot(
            super::super::router(app.clone()),
            request.body(body).expect("a request"),
        )
        .await
        .expect("an answer");
        assert_eq!(response.status().is_success(), !cut);
        assert_eq!(home.exists(), !cut, "whole or not at all");
    }
    assert_eq!(
        std::fs::read_to_string(home.join("saves/one.sav"))
            .ok()
            .as_deref(),
        Some("progress")
    );
    let modes = |path: &str| {
        use std::os::unix::fs::MetadataExt as _;
        let found = std::fs::symlink_metadata(home.join(path)).expect("there");
        (found.mode() & 0o7777, found.nlink())
    };
    assert_eq!(modes("go/mod").0, 0o555, "a read-only directory, filled");
    assert_eq!(modes("go/mod/go.sum"), (0o666, 2), "whatever the umask");
    assert_eq!(
        std::fs::read_link(home.join("hosts")).expect("a link"),
        Path::new("/etc/hosts")
    );
    assert_eq!(modes("go/hosts").1, 2, "a second name of a link");
    assert!(
        !Path::new(&app.settings.storage_path)
            .join("alice/.incoming-games")
            .exists()
    );
    let mut request = axum::http::Request::builder().method("PUT").uri(path);
    for (name, value) in on_peer(&app, unbound(&owner_key)) {
        request = request.header(name, value);
    }
    let response = tower::ServiceExt::oneshot(
        super::super::router(app.clone()),
        request
            .body(axum::body::Body::from(sent.clone()))
            .expect("a request"),
    )
    .await
    .expect("an answer");
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "the sender stopped before it recorded the move, and sends it again"
    );
    crate::homes::record_home(records, "alice", "games", Some("east")).expect("recorded");
    let changed = std::collections::HashSet::from(["cluster/homes/alice.yml".to_owned()]);
    super::reload(&app, &changed).await;
    crate::homes::record_home(records, "alice", "games", Some(&owner)).expect("recorded");
    let mut request = axum::http::Request::builder().method("PUT").uri(path);
    for (name, value) in on_peer(&app, unbound(&owner_key)) {
        request = request.header(name, value);
    }
    let response = tower::ServiceExt::oneshot(
        super::super::router(app.clone()),
        request
            .body(axum::body::Body::from(sent))
            .expect("a request"),
    )
    .await
    .expect("an answer");
    assert_eq!(
        response.status(),
        StatusCode::CONFLICT,
        "one that was this node's own is not replaced"
    );
}

#[tokio::test]
async fn a_home_on_its_way_is_neither_launched_into_nor_changed_nor_deleted() {
    use cluster::peer::tests::answer_calls;
    let state = tempfile::tempdir().expect("a directory");
    let app = start(state.path());
    let (bravo, _) = other_node(&app, "bravo", &["runtime"], true);
    status(&app, &bravo, Vec::new());
    let home = Path::new(&app.settings.storage_path).join("admin/voyage");
    std::fs::create_dir_all(&home).expect("a home");
    let records = Path::new(&app.settings.cluster_path);
    crate::homes::record_home(records, "admin", "voyage", Some(&app.cluster.node_id))
        .expect("recorded");
    answer_calls([(
        (bravo.clone(), "PUT /peer/homes/admin/voyage".to_owned()),
        (
            std::time::Duration::from_millis(1500),
            StatusCode::OK,
            json!({ "status": "success" }),
        ),
    )]);
    let headers = as_root(&app, state.path()).await;
    let to = json!({ "node": bravo }).to_string();
    let path = "/api/cluster/homedirs/voyage/move";
    let folder = "/api/files/create_folder/voyage";
    let named = json!({ "path": "/", "folder_name": "late" }).to_string();
    {
        let _launch = super::moves::InUse::of("admin", "voyage").expect("free");
        let (code, _, _) = call_full(&app, "POST", path, &headers, &to).await;
        assert_eq!(code, StatusCode::CONFLICT, "a launch is mounting it");
    }
    let meanwhile = async {
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        assert!(
            super::moves::InUse::of("admin", "voyage").is_err(),
            "no launch now"
        );
        let (code, _, body) = call_full(&app, "POST", folder, &headers, &named).await;
        assert_eq!(code, StatusCode::CONFLICT, "{body}");
        let (code, _, body) = call_full(&app, "DELETE", "/api/homedirs/voyage", &headers, "").await;
        assert_eq!(code, StatusCode::CONFLICT, "{body}");
        assert!(home.is_dir() && !home.join("late").exists());
    };
    let ((code, _, body), ()) =
        tokio::join!(call_full(&app, "POST", path, &headers, &to), meanwhile);
    assert_eq!(code, StatusCode::OK, "{body}");
    assert_eq!(
        app.cluster.node_of_home("admin", "voyage").as_deref(),
        Some(bravo.as_str())
    );
    assert!(!home.exists());
    assert!(
        super::moves::InUse::of("admin", "voyage").is_ok(),
        "and let go"
    );
}

#[tokio::test]
async fn what_a_move_cut_short_leaves_is_no_home_and_goes_at_the_next_start() {
    let state = tempfile::tempdir().expect("a directory");
    let app = start(state.path());
    let storage = Path::new(&app.settings.storage_path);
    for name in ["work", ".incoming-games", ".leaving-old/cache", ".mine"] {
        std::fs::create_dir_all(storage.join("alice").join(name)).expect("a directory");
    }
    assert_eq!(crate::users::home_dirs(storage, "alice"), ["work"]);
    crate::homes::clear_moves(storage, Path::new(&app.settings.cluster_path), "east");
    let mut left = crate::users::dir_names(&storage.join("alice"));
    left.sort();
    assert_eq!(left, [".mine", "work"]);
}

#[tokio::test]
async fn a_home_made_a_moment_ago_is_taken_once_the_records_say_who_holds_it() {
    let state = tempfile::tempdir().expect("a directory");
    let app = start(state.path());
    let (bravo, _) = other_node(&app, "bravo", &["runtime"], true);
    let records = Path::new(&app.settings.cluster_path);
    let looked = |within| super::peers::recorded_on(&app, Some(&bravo), ("alice", "new"), within);
    assert!(!looked(std::time::Duration::ZERO).await);
    let recorded = async {
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        crate::homes::record_home(records, "alice", "new", Some(&bravo)).expect("recorded");
    };
    let (found, ()) = tokio::join!(looked(std::time::Duration::from_secs(5)), recorded);
    assert!(found);
}

#[tokio::test]
async fn the_audit_log_is_searched_and_paged_newest_first() {
    let state = tempfile::tempdir().expect("a directory");
    let app = start(state.path());
    let node_state = app.settings.node_state_path.clone();
    for n in 0..7 {
        let user = if n % 2 == 1 { "alice" } else { "bob" };
        crate::audit::record(
            &node_state,
            "launch",
            user,
            &[
                ("session", json!(format!("s{n}"))),
                ("app", json!("Firefox")),
            ],
        );
    }
    crate::audit::record(
        &node_state,
        "admin",
        "admin",
        &[
            ("method", json!("PUT")),
            ("path", json!("/api/admin/groups/staff")),
        ],
    );
    let (cookie, _) = sign_in(&app, &root_key(state.path())).await;
    let mut headers = web(&app);
    headers.push(("cookie", cookie));
    let get = |path: &'static str| call_full(&app, "GET", path, &headers, "");
    let (status, _, page) = get("/api/admin/cluster/audit?limit=3").await;
    assert_eq!(status, StatusCode::OK, "{page}");
    assert_eq!(
        (
            page["total"].as_u64(),
            page["events"].as_array().map(Vec::len)
        ),
        (Some(9), Some(3))
    );
    assert_eq!(page["events"][0]["event"], json!("sign_in"));
    let (year, month, day) = crate::quota::civil((cluster::now() / 86_400.0).floor() as i64);
    assert_eq!(
        page["days"],
        json!([format!("{year:04}-{month:02}-{day:02}")])
    );
    let (_, _, found) = get("/api/admin/cluster/audit?q=ALICE+firefox&limit=50").await;
    assert_eq!(found["total"], json!(3));
    assert!(
        found["events"]
            .as_array()
            .is_some_and(|events| events.iter().all(|event| event["user"] == "alice"))
    );
    let (_, _, later) = get("/api/admin/cluster/audit?q=launch&offset=5&limit=5").await;
    assert_eq!(
        (
            later["total"].as_u64(),
            later["events"].as_array().map(Vec::len)
        ),
        (Some(7), Some(2))
    );
    assert_eq!(
        get("/api/admin/cluster/audit?day=2020-01-01").await.2["total"],
        json!(0)
    );
    assert_eq!(
        get("/api/admin/cluster/audit?since=2020-01-01&q=staff")
            .await
            .2["total"],
        json!(1)
    );
}

#[tokio::test]
async fn a_recreated_container_takes_over_the_records_of_its_earlier_names_and_stays_alone() {
    let state = tempfile::tempdir().expect("a directory");
    let app = start(state.path());
    let mut stale = cluster::self_record(&app);
    let joined = cluster::now() - 86_400.0;
    for (key, value) in [
        ("id", json!("0123456789ab")),
        ("name", json!("0123456789ab")),
        (
            "public_key",
            json!("-----BEGIN PUBLIC KEY-----\nold\n-----END PUBLIC KEY-----"),
        ),
        ("approved", json!(true)),
        ("pool", json!("gpu")),
        ("joined_at", json!(joined)),
    ] {
        stale.insert(key.into(), value);
    }
    persistence::write_yaml(
        &app.cluster
            .node_file("0123456789ab")
            .expect("a record path"),
        &Value::Object(stale),
    )
    .expect("written");
    persistence::remove(&app.cluster.node_file("east").expect("a record path")).expect("removed");
    cluster::register_self(&app);
    app.cluster.reload();
    assert_eq!(
        app.cluster.registry().nodes.keys().collect::<Vec<_>>(),
        ["east"]
    );
    let taken = app.cluster.node("east").expect("its record");
    assert_eq!(
        (taken["approved"].as_bool(), taken["pool"].as_str()),
        (Some(true), Some("gpu"))
    );
    assert_eq!(taken["joined_at"].as_f64(), Some(joined));
    assert!(app.cluster.is_approved(None) && !app.cluster.is_clustered());
    assert!(!crate::filesync::enabled(&app));
    assert_eq!(cluster::members(&app, None, true), ["east"]);
    assert!(app.cluster.peers().is_empty());
    // A record of another node, under another address and key, makes the new name a new node that waits.
    persistence::remove(&app.cluster.node_file("east").expect("a record path")).expect("removed");
    other_node(&app, "bravo", &["runtime"], true);
    cluster::register_self(&app);
    app.cluster.reload();
    assert!(!app.cluster.is_approved(None));
    assert_eq!(app.cluster.registry().nodes.len(), 2);
}

#[tokio::test]
async fn a_pod_overlay_setting_is_written_only_as_the_nodes_take_it() {
    let state = tempfile::tempdir().expect("a directory");
    let app = start(state.path());
    let path = Path::new(&app.settings.cluster_path).join("settings.yml");
    let (cookie, _) = sign_in(&app, &root_key(state.path())).await;
    let mut headers = web(&app);
    headers.push(("cookie", cookie));
    let put = |body: Value| {
        let (app, headers) = (app.clone(), headers.clone());
        async move {
            call_full(
                &app,
                "PUT",
                "/api/admin/cluster/settings",
                &headers,
                &body.to_string(),
            )
            .await
        }
    };
    let overlay = "spec:\n  runtimeClassName: gvisor\n";
    let options = "- name: l40s\n  driver: nvidia\n";
    for (name, value, named) in [
        (
            "kubernetes_session_overlay",
            "spec: {serviceAccountName: sealskin}",
            "serviceAccountName",
        ),
        (
            "kubernetes_gpu_options",
            "- {name: auto, driver: nvidia}",
            "'auto'",
        ),
        ("kubernetes_session_overlay", "spec: [", "not YAML"),
    ] {
        let (status, _, refused) = put(json!({ name: value, "files_sync": "on" })).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{name}");
        assert!(
            refused["detail"]
                .as_str()
                .is_some_and(|detail| detail.contains(named)),
            "{refused}"
        );
    }
    assert!(
        persistence::read_yaml(&path)
            .ok()
            .and_then(|record| record.get("files_sync").cloned())
            .is_none()
    );
    let (status, _, written) =
        put(json!({ "kubernetes_session_overlay": overlay, "kubernetes_gpu_options": options }))
            .await;
    assert_eq!(status, StatusCode::OK, "{written}");
    assert_eq!(
        written["written_settings"],
        json!(["kubernetes_gpu_options", "kubernetes_session_overlay"])
    );
    // Writing another setting leaves the overlays as they were written, newlines and all.
    put(json!({ "files_sync": "on" })).await;
    let record = persistence::read_yaml(&path).expect("the record");
    assert_eq!(
        (
            record["kubernetes_session_overlay"].as_str(),
            record["kubernetes_gpu_options"].as_str()
        ),
        (Some(overlay), Some(options))
    );
    assert_eq!(
        app.settings.kubernetes_session_overlay, overlay,
        "laid over this node's own"
    );
    put(json!({ "kubernetes_session_overlay": "", "kubernetes_gpu_options": "" })).await;
    assert_eq!(app.settings.kubernetes_session_overlay, "");
}

#[test]
fn the_cluster_settings_are_coerced_to_their_types_and_an_empty_one_is_the_nodes_own() {
    let environment = crate::settings::Settings::read(|name| {
        (name == "web_session_seconds").then(|| "60".to_owned())
    });
    let Value::Object(written) = json!({
        "web_session_seconds": "7200", "sso_create_users": "false", "sso_force_login": 1,
        "sso_username_claim": 5, "oidc_scopes": ["a", "b"], "auto_sign_in": "", "storage_path": "/elsewhere",
        "sso_max_age_seconds": "soon",
    }) else {
        unreachable!("an object")
    };
    let overlaid = environment.overlaid(&written);
    assert_eq!(overlaid.web_session_seconds, 7200);
    assert!(!overlaid.sso_create_users && overlaid.sso_force_login);
    assert_eq!(overlaid.sso_username_claim, "5");
    assert_eq!(overlaid.oidc_scopes, "['a', 'b']");
    assert_eq!(
        overlaid.storage_path, environment.storage_path,
        "not a cluster setting"
    );
    assert_eq!(
        overlaid.sso_max_age_seconds, 43_200,
        "a number that does not read keeps the node's"
    );
    let live = crate::settings::Live::new(environment, &Map::new());
    assert_eq!(live.web_session_seconds, 60);
    live.apply_overrides(&written);
    assert_eq!(live.web_session_seconds, 7200);
    live.apply_overrides(&Map::new());
    assert_eq!(
        live.web_session_seconds, 60,
        "handed back to the environment"
    );
}

#[tokio::test]
async fn the_pool_view_and_a_users_view_follow_the_pools() {
    let state = tempfile::tempdir().expect("a directory");
    let app = start(state.path());
    persistence::write_yaml(
        &app.cluster.pool_file("gpu").expect("a record path"),
        &json!({ "restricted": true, "users": ["alice"], "groups": ["render"], "cost": 2.5 }),
    )
    .expect("written");
    cluster::apply_registry(&app);
    let effective = |groups: Value, denied: Value| {
        let Value::Object(effective) =
            json!({ "groups": groups, "pools": [], "pools_denied": denied })
        else {
            unreachable!("an object")
        };
        effective
    };
    let may = |user: &str, admin: bool, groups: Value, denied: Value, pool: &str| {
        cluster::may_use_pool(&app.cluster, user, admin, &effective(groups, denied), pool)
    };
    assert!(may("alice", false, json!([]), json!([]), "gpu"));
    assert!(may("bob", false, json!(["render"]), json!([]), "gpu"));
    assert!(!may("bob", false, json!([]), json!([]), "gpu"));
    assert!(
        may("bob", true, json!([]), json!([]), "gpu"),
        "an administrator"
    );
    assert!(
        !may("alice", false, json!([]), json!(["gpu"]), "gpu"),
        "denied"
    );
    assert!(
        may("bob", false, json!([]), json!([]), "spare"),
        "no record: open"
    );
    let record = app.cluster.pool_record("gpu");
    assert_eq!(
        record.keys().collect::<Vec<_>>(),
        ["restricted", "cost", "users", "groups", "domain"]
    );
    assert_eq!(record["cost"], json!(2.5));
}

#[test]
fn a_key_outside_the_shared_objects_is_refused_and_a_write_is_conditional() {
    let root = tempfile::tempdir().expect("a directory");
    let settings = crate::settings::Settings::read(|name| {
        name.ends_with("_path")
            .then(|| root.path().join(name).to_string_lossy().into_owned())
    });
    for key in [
        "sessions.yml",
        "cluster/../x",
        "cluster//x",
        "cluster/.tmp-x",
        "keys/./a",
        "nothing/x",
    ] {
        assert!(crate::store::path_for(&settings, key).is_none(), "{key}");
    }
    assert_eq!(
        crate::store::path_for(&settings, "installed_apps.yml"),
        Some(root.path().join("installed_apps_path"))
    );
    let files = crate::store::FileStore::default();
    let tag = files
        .put(&settings, "cluster/a.yml", b"one", None, true)
        .expect("written");
    assert!(matches!(
        files.put(&settings, "cluster/a.yml", b"two", None, true),
        Err(crate::store::Failed::Conflict)
    ));
    assert!(matches!(
        files.put(&settings, "cluster/a.yml", b"two", Some("other"), false),
        Err(crate::store::Failed::Conflict)
    ));
    let tag = files
        .put(&settings, "cluster/a.yml", b"two", Some(&tag), false)
        .expect("written");
    assert_eq!(
        files.get(&settings, "cluster/a.yml"),
        Some((b"two".to_vec(), tag.clone()))
    );
    assert_eq!(
        files.list(&settings, "cluster/").get("cluster/a.yml"),
        Some(&json!(tag))
    );
    assert!(matches!(
        files.delete(&settings, "cluster/a.yml", Some("other")),
        Err(crate::store::Failed::Conflict)
    ));
    files
        .delete(&settings, "cluster/a.yml", Some(&tag))
        .expect("deleted");
    assert!(files.get(&settings, "cluster/a.yml").is_none());
}

/// What another node last told this one: its roles, four CPUs, and `sessions`.
fn status(app: &Shared, node_id: &str, sessions: Vec<Value>) {
    let roles = app.cluster.node(node_id).expect("its record")["roles"].clone();
    app.cluster.peers().insert(
        node_id.to_owned(),
        cluster::Peer {
            seen: cluster::now(),
            missed: 0,
            status: Some(json!({ "roles": roles, "cpus": 4, "sessions": sessions, "gpus": [] })),
            error: String::new(),
        },
    );
}

#[tokio::test]
async fn a_session_another_node_runs_is_passed_on_to_that_nodes_peer_listener() {
    const SID: &str = "0b000000-0000-4000-8000-0000000000aa";
    let state = tempfile::tempdir().expect("a directory");
    let app = start(state.path());
    let (bravo, _) = other_node(&app, "bravo", &["runtime"], true);
    status(
        &app,
        &bravo,
        vec![json!({ "session_id": SID, "username": "alice" })],
    );
    let ask = async |path: &str, more: &[(&'static str, String)]| {
        let mut headers = vec![("x-sealskin-secret", app.proxy_secret.clone())];
        headers.extend_from_slice(more);
        let (code, answered, _) = call_full(&app, "GET", path, &headers, "").await;
        let peer = answered
            .get("x-upstream-peer")
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned);
        (code, peer)
    };
    let route = format!("/internal/route/{SID}");
    let resolve = format!("/internal/resolve_session/{SID}");
    let page = [("sec-fetch-dest", "document".to_owned())];
    let there = (StatusCode::OK, Some("bravo:8444".to_owned()));
    assert_eq!(ask(&route, &page).await, there);
    assert_eq!(
        ask(
            &route
                .to_uppercase()
                .replace("/INTERNAL/ROUTE", "/internal/route"),
            &[]
        )
        .await,
        there
    );
    assert_eq!(
        ask(&resolve, &page).await,
        there,
        "with no token: that node authorizes the request"
    );

    let relayed = [("x-sealskin-listener", "peer".to_owned())];
    assert_eq!(ask(&route, &relayed).await, (StatusCode::OK, None));
    assert_eq!(
        ask(&resolve, &relayed).await,
        (StatusCode::NOT_FOUND, None),
        "a request another node passed on is not passed on again"
    );

    app.cluster.peers().get_mut(&bravo).expect("polled").missed = 100;
    for path in [&route, &resolve] {
        assert_eq!(
            ask(path, &page).await,
            (StatusCode::SERVICE_UNAVAILABLE, None),
            "its node is away, the session is not over"
        );
    }
}

fn effective(extra: Value) -> Map<String, Value> {
    let mut settings = crate::users::default_user_settings();
    if let Value::Object(extra) = extra {
        settings.extend(extra);
    }
    settings
}

#[tokio::test]
async fn launches_under_way_count_where_they_were_placed() {
    let state = tempfile::tempdir().expect("a directory");
    let app = start(state.path());
    let (bravo, _) = other_node(&app, "bravo", &["runtime"], true);
    let (charlie, _) = other_node(&app, "charlie", &["runtime"], true);
    for node in [&bravo, &charlie] {
        let mut record = app.cluster.node(node).expect("its record");
        record.insert("pool".into(), json!("others"));
        persistence::write_yaml(
            &app.cluster.node_file(node).expect("a record path"),
            &Value::Object(record),
        )
        .expect("written");
    }
    cluster::apply_registry(&app);
    let told = |sessions: usize, launching: usize, gpus: Value| {
        json!({ "roles": ["runtime"], "cpus": 4, "gpus": gpus, "max_sessions": 4,
            "sessions": vec![json!({ "session_id": "s", "username": "x" }); sessions],
            "launching": vec![json!({ "gpu": false }); launching] })
    };
    let gpu = json!([{ "device": "/dev/dri/renderD128", "type": "nvidia" }]);
    cluster::peer::tests::answer_polls(
        [
            (bravo.clone(), told(0, 0, gpu.clone())),
            (charlie.clone(), told(0, 0, gpu)),
        ]
        .into(),
    );
    for node in [&bravo, &charlie] {
        status(&app, node, Vec::new());
        app.cluster.peers().get_mut(node).expect("heard").seen -= 9.0;
    }
    cluster::peer::refresh_counts(&app).await;
    cluster::peer::refresh_counts(&app).await;
    let mut asked = cluster::peer::tests::polls();
    asked.sort();
    assert_eq!(asked, [bravo.clone(), charlie.clone()], "once a moment");

    let plain = effective(json!({}));
    let place = |gpu: Option<&[String]>, user: &Map<String, Value>| {
        cluster::place(
            &app,
            ("alice", false, user),
            None,
            Some("others"),
            None,
            gpu,
        )
    };
    let (first, one) = place(None, &plain).unwrap_or_else(|_| panic!("placed"));
    let (second, _two) = place(None, &plain).unwrap_or_else(|_| panic!("placed"));
    let (third, _three) = place(None, &plain).unwrap_or_else(|_| panic!("placed"));
    assert_eq!([&first, &second, &third], [&bravo, &charlie, &bravo]);
    drop(one);
    let (fourth, _four) = place(None, &plain).unwrap_or_else(|_| panic!("placed"));
    assert_eq!(fourth, bravo, "one that ended is counted no more");
    // What another frontend placed there, which the node tells of, and its room.
    let tell = |status: Value, later: f64| {
        let mut peers = app.cluster.peers();
        let peer = peers.get_mut(&bravo).expect("heard");
        peer.status = Some(status);
        peer.seen = cluster::now() + later;
    };
    tell(told(1, 2, json!([])), 0.0);
    let (fifth, _five) = place(None, &plain).unwrap_or_else(|_| panic!("placed"));
    assert_eq!(fifth, charlie);
    // A GPU promised to a launch alone is not free for the next.
    let alone = effective(json!({ "gpu_share": false }));
    let (sixth, _six) = place(Some(&[]), &alone).unwrap_or_else(|_| panic!("placed"));
    assert_eq!(sixth, charlie);
    assert!(place(Some(&[]), &plain).is_err());
    // A node that told since of what runs there is believed, as where the answer to a launch is
    // lost, and one of an earlier version, which tells of no launch, is not.
    assert_eq!(app.cluster.launching_on(&bravo).len(), 2);
    let mut idle = told(2, 0, json!([]));
    tell(idle.clone(), 5.0);
    let (seventh, _seven) = place(None, &plain).unwrap_or_else(|_| panic!("placed"));
    assert_eq!(seventh, bravo);
    idle.as_object_mut()
        .expect("a status")
        .shift_remove("launching");
    idle["max_sessions"] = json!(3);
    tell(idle, 5.0);
    let (eighth, _eight) = place(None, &plain).unwrap_or_else(|_| panic!("placed"));
    assert_eq!(eighth, charlie);
    assert_eq!(cluster::local_status(&app)["launching"], json!([]));
    let _here = cluster::Launching::on(&app, &app.cluster.node_id, true, false);
    assert_eq!(cluster::local_status(&app)["launching"][0]["gpu"], true);
}

#[tokio::test]
async fn a_launch_counts_on_its_node_until_it_ends_there_too() {
    use cluster::peer::tests::{answer_calls, called};
    let state = tempfile::tempdir().expect("a directory");
    let app = start(state.path());
    let (bravo, _) = other_node(&app, "bravo", &["runtime"], true);
    status(&app, &bravo, Vec::new());
    let ask = async |name: &str| {
        let body = json!({ "application_id": "none", "node": name });
        let headers = as_root(&app, state.path()).await;
        call_full(
            &app,
            "POST",
            "/api/launch/simple",
            &headers,
            &body.to_string(),
        )
        .await
    };
    // The answer comes after a while: the launch is under way meanwhile.
    let slow = std::time::Duration::from_millis(400);
    answer_calls([(
        (bravo.clone(), "POST /api/launch/simple".to_owned()),
        (slow, StatusCode::OK, json!({ "session_id": "s" })),
    )]);
    let watch = async {
        tokio::time::sleep(slow / 2).await;
        app.cluster.launching_on(&bravo).len()
    };
    let ((code, _, _), under_way) = tokio::join!(ask(&bravo), watch);
    assert_eq!((code, under_way), (StatusCode::OK, 1));
    assert_eq!(called(&bravo), ["POST /api/launch/simple"]);
    assert!(app.cluster.launching_on(&bravo).is_empty());
}

#[tokio::test]
async fn placement_follows_the_home_then_pool_access_then_room_and_load() {
    let state = tempfile::tempdir().expect("a directory");
    let app = start(state.path());
    let (bravo, _) = other_node(&app, "bravo", &["runtime"], true);
    let (charlie, _) = other_node(&app, "charlie", &["runtime"], true);
    let mut record = app.cluster.node(&charlie).expect("its record");
    record.insert("pool".into(), json!("gpu"));
    persistence::write_yaml(
        &app.cluster.node_file(&charlie).expect("a record path"),
        &Value::Object(record),
    )
    .expect("written");
    cluster::apply_registry(&app);
    let busy = (0..3)
        .map(|n| json!({ "session_id": n.to_string(), "username": "x", "gpu": false }))
        .collect();
    status(&app, &bravo, busy);
    status(&app, &charlie, Vec::new());
    let plain = effective(json!({}));
    let alice = ("alice", false, &plain);
    let choose = |user, home, pool, node| cluster::choose_node(&app, user, home, pool, node, None);
    assert_eq!(
        choose(alice, None, None, None),
        Ok("east".to_owned()),
        "this node on a tie"
    );
    let cluster_path = Path::new(&app.settings.cluster_path);
    crate::homes::record_home(cluster_path, "alice", "work", Some(&bravo)).expect("recorded");
    assert_eq!(choose(alice, Some("work"), None, None), Ok(bravo.clone()));
    assert_eq!(
        choose(alice, Some("work"), None, Some(&bravo)),
        Ok(bravo.clone())
    );
    let (refused, detail) = choose(alice, Some("work"), None, Some("east")).expect_err("refused");
    assert!(refused == 409 && detail.contains("work"), "{detail}");
    app.cluster.peers().get_mut(&bravo).expect("heard").missed = cluster::MISSED_POLLS;
    assert_eq!(
        choose(alice, Some("work"), None, None).map_err(|e| e.0),
        Err(503)
    );
    persistence::write_yaml(
        &app.cluster.pool_file("gpu").expect("a record path"),
        &json!({ "restricted": true, "groups": ["render"] }),
    )
    .expect("written");
    cluster::apply_registry(&app);
    status(&app, &charlie, Vec::new());
    assert_eq!(
        choose(alice, None, Some("gpu"), None).map_err(|e| e.0),
        Err(403)
    );
    let render = effective(json!({ "groups": ["render"] }));
    assert_eq!(
        choose(("alice", false, &render), None, Some("gpu"), None),
        Ok(charlie.clone())
    );
    let denied = effective(json!({ "groups": ["render"], "pools_denied": ["gpu"] }));
    assert_eq!(
        choose(("alice", false, &denied), None, None, None),
        Ok("east".to_owned())
    );
    // This node has no GPU: a GPU session goes to the node with one, and nowhere once it is held alone.
    let render_gpu = vec![json!({ "device": "/dev/dri/renderD128" })];
    status_with_gpus(&app, &charlie, Vec::new(), render_gpu.clone());
    let wants_gpu = |effective| {
        cluster::choose_node(
            &app,
            ("alice", false, effective),
            None,
            None,
            None,
            Some(&[]),
        )
    };
    assert_eq!(wants_gpu(&render), Ok(charlie.clone()));
    status_with_gpus(
        &app,
        &charlie,
        vec![json!({ "session_id": "g", "username": "y", "gpu": true, "gpu_exclusive": true })],
        render_gpu,
    );
    assert!(wants_gpu(&render).is_err());
    let full = json!({ "max_sessions": 1, "roles": ["runtime"], "cpus": 4, "sessions": [{ "session_id": "f" }] });
    app.cluster.peers().get_mut(&charlie).expect("heard").status = Some(full);
    assert_eq!(
        choose(("alice", false, &render), None, Some("gpu"), None),
        Err((
            503,
            "No node open to this account has room for the session.".to_owned()
        )),
        "a full node is passed over"
    );
}

#[tokio::test]
async fn the_status_says_whether_the_server_is_a_node_of_a_cluster() {
    let state = tempfile::tempdir().expect("a directory");
    let app = start(state.path());
    let (cookie, _) = sign_in(&app, &root_key(state.path())).await;
    let mut headers = web(&app);
    headers.push(("cookie", cookie));
    for clustered in [false, true] {
        if clustered {
            other_node(&app, "bravo", &["runtime"], true);
        }
        // The pages offer nodes, pools, and moves of home directories by it.
        let (status, _, answer) =
            call_full(&app, "POST", "/api/admin/status", &headers, "{}").await;
        assert_eq!(status, StatusCode::OK, "{answer}");
        assert_eq!(answer["clustered"], json!(clustered));
    }
}

#[tokio::test]
async fn the_session_limit_counts_sessions_on_every_node() {
    let state = tempfile::tempdir().expect("a directory");
    let app = start(state.path());
    let (bravo, _) = other_node(&app, "bravo", &["runtime"], true);
    status(
        &app,
        &bravo,
        vec![json!({ "session_id": "1", "username": "alice", "gpu": false })],
    );
    assert_eq!(cluster::sessions_of(&app, "alice").len(), 1);
    app.cluster.peers().get_mut(&bravo).expect("heard").missed = cluster::MISSED_POLLS;
    assert_eq!(
        cluster::sessions_of(&app, "alice").len(),
        1,
        "one away still counts"
    );
}

#[tokio::test]
async fn a_request_another_node_sent_on_is_verified_once_and_answered_here() {
    let state = tempfile::tempdir().expect("a directory");
    let app = start(state.path());
    app.users
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .create_user("alice", None, &crate::users::default_user_settings())
        .expect("a user");
    std::fs::create_dir_all(Path::new(&app.settings.storage_path).join("alice/work/saves"))
        .expect("a home");
    let (front, key) = other_node(&app, "charlie", &["frontend"], true);
    let act =
        json!({ "username": "alice", "provider_groups": [], "is_admin": false, "via": "oidc" });
    let path = "/api/files/list/work?path=/";
    let token = signed(&app, &front, &key, "GET", path, b"", Some(act));
    let (status, _, answer) = call_full(&app, "GET", path, &on_peer(&app, token), "").await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert!(answer.to_string().contains("saves"), "{answer}");
}

fn released(app: &Shared, key: &str) -> bool {
    crate::store::get(app, key)
        .expect("read")
        .is_some_and(|(data, _)| {
            let held = crate::yaml::parse(&String::from_utf8_lossy(&data)).expect("YAML");
            held["expires"].as_f64().expect("a time") <= cluster::now()
        })
}

fn lease_of(node: &str, expires: f64) -> Vec<u8> {
    crate::yaml::dump(&json!({ "node": node, "expires": expires }), true).into_bytes()
}

#[tokio::test]
async fn a_launch_lease_is_held_in_the_store_and_taken_over_when_it_expired() {
    use cluster::lease;
    use std::time::Duration;
    let state = tempfile::tempdir().expect("a directory");
    let app = start(state.path());
    other_node(&app, "bravo", &["runtime"], true);
    let key = lease::key_of("launch", "alice");
    let mine = |app: &Shared| {
        let (data, _) = crate::store::get(app, &key).expect("read").expect("held");
        String::from_utf8_lossy(&data).contains("node: east")
    };
    let wait = Duration::from_millis(600);
    let held = lease::take(&app, "launch", "alice", wait)
        .await
        .expect("taken");
    assert!(mine(&app));
    held.release().await;
    assert!(released(&app, &key), "given back, it is written expired");
    let path = crate::store::path_for(&app.settings, &key).expect("a shared object");
    std::fs::write(&path, lease_of("bravo", cluster::now() + 60.0)).expect("written");
    let refused = lease::take(&app, "launch", "alice", wait)
        .await
        .err()
        .expect("refused");
    assert_eq!(refused.0, 409);
    std::fs::write(&path, lease_of("bravo", cluster::now() - 1.0)).expect("written");
    let held = lease::take(&app, "launch", "alice", wait)
        .await
        .expect("taken over");
    assert!(mine(&app));
    held.release().await;
    assert!(released(&app, &key));
    let held = lease::take(&app, "launch", "alice", wait)
        .await
        .expect("an expired lease is taken again");
    assert!(mine(&app));
    // Another node takes it over meanwhile, as it would one it read as expired.
    let (_, tag) = crate::store::get(&app, &key).expect("read").expect("held");
    crate::store::put(
        &app,
        &key,
        &lease_of("bravo", cluster::now() + 60.0),
        Some(&tag),
        false,
    )
    .expect("taken over");
    held.release().await;
    assert!(
        !mine(&app) && !released(&app, &key),
        "giving it back leaves the other node's lease"
    );
}

#[tokio::test]
async fn a_lease_held_past_its_time_is_renewed_and_not_taken_over() {
    use cluster::lease;
    use std::time::Duration;
    let state = tempfile::tempdir().expect("a directory");
    let app = start(state.path());
    other_node(&app, "bravo", &["runtime"], true);
    let key = lease::key_of("launch", "alice");
    // Long enough that a machine which stands still for a second renews it in time.
    let ttl = 3.0;
    let held = lease::take_for(&app, "launch", "alice", Duration::from_secs(15), ttl)
        .await
        .expect("taken");
    tokio::time::sleep(Duration::from_millis(4500)).await;
    let (data, _) = crate::store::get(&app, &key).expect("read").expect("held");
    let record = crate::yaml::parse(&String::from_utf8_lossy(&data)).expect("YAML");
    assert_eq!(record["node"], json!("east"));
    assert!(
        record["expires"].as_f64().expect("a time") > cluster::now(),
        "renewed while held"
    );
    assert!(matches!(
        lease::take_object(&app, &key, ttl),
        Err(crate::store::Failed::Conflict)
    ));
    held.release().await;
    assert!(released(&app, &key), "given back after the renewals");
}

const NVIDIA: (&str, &str) = ("/dev/dri/renderD129", "nvidia");
const IGPU: (&str, &str) = ("/dev/dri/renderD128", "i915");

fn gpu((device, driver): (&str, &str)) -> crate::server::Gpu {
    crate::server::Gpu {
        device: device.into(),
        driver: driver.into(),
        model: None,
        index: None,
        offered: None,
    }
}

fn gpu_status((device, driver): (&str, &str)) -> Value {
    let kind = if driver == "nvidia" { "nvidia" } else { "dri3" };
    json!({ "device": device, "driver": driver, "type": kind })
}

/// A server whose node offers `gpus`.
fn start_with_gpus(state: &Path, gpus: Vec<crate::server::Gpu>) -> Shared {
    let app = start(state);
    *app.gpus.write().expect("not poisoned") = gpus;
    app
}

/// What another node last told this one, with its GPUs.
fn status_with_gpus(app: &Shared, node_id: &str, sessions: Vec<Value>, gpus: Vec<Value>) {
    status(app, node_id, sessions);
    let mut peers = app.cluster.peers();
    let told = peers.get_mut(node_id).expect("heard");
    if let Some(status) = told.status.as_mut() {
        status["gpus"] = json!(gpus);
    }
}

#[tokio::test]
async fn a_node_tells_the_others_the_kind_of_each_gpu_and_the_device_of_each_session() {
    let state = tempfile::tempdir().expect("a directory");
    let app = start_with_gpus(state.path(), vec![gpu(IGPU), gpu(NVIDIA)]);
    app.sessions
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .insert(
            "s1".into(),
            json!({ "username": "alice", "gpu_config": { "device": NVIDIA.0, "driver": "nvidia", "type": "nvidia", "index": 0 } }),
        );
    let told = cluster::local_status(&app);
    let gpus: Vec<(&str, &str, &str)> = told["gpus"]
        .as_array()
        .expect("listed")
        .iter()
        .map(|gpu| {
            (
                gpu["device"].as_str().unwrap_or_default(),
                gpu["type"].as_str().unwrap_or_default(),
                gpu["driver"].as_str().unwrap_or_default(),
            )
        })
        .collect();
    assert_eq!(
        gpus,
        [(IGPU.0, "dri3", IGPU.1), (NVIDIA.0, "nvidia", "nvidia")]
    );
    assert_eq!(told["sessions"][0]["gpu_device"], json!(NVIDIA.0));
}

#[tokio::test]
async fn a_gpu_session_of_a_kind_goes_to_a_node_with_a_free_gpu_of_that_kind() {
    let state = tempfile::tempdir().expect("a directory");
    let app = start_with_gpus(state.path(), vec![gpu(IGPU)]);
    let (bravo, _) = other_node(&app, "bravo", &["runtime"], true);
    status_with_gpus(
        &app,
        &bravo,
        Vec::new(),
        vec![gpu_status(IGPU), gpu_status(NVIDIA)],
    );
    let plain = effective(json!({}));
    let alone = effective(json!({ "gpu_share": false }));
    let kinds = |kinds: &[&str]| {
        kinds
            .iter()
            .map(|kind| (*kind).to_owned())
            .collect::<Vec<_>>()
    };
    let choose = |effective, wanted: &[String]| {
        cluster::choose_node(
            &app,
            ("alice", false, effective),
            None,
            None,
            None,
            Some(wanted),
        )
    };
    // The node signed in at wins a tie, unless the kind asked for is not there.
    assert_eq!(choose(&plain, &[]), Ok("east".to_owned()));
    assert_eq!(choose(&plain, &kinds(&["dri3"])), Ok("east".to_owned()));
    assert_eq!(choose(&plain, &kinds(&["nvidia"])), Ok(bravo.clone()));
    let session = |exclusive: bool| {
        vec![
            json!({ "session_id": "g", "username": "y", "gpu": true, "gpu_device": NVIDIA.0, "gpu_exclusive": exclusive }),
        ]
    };
    status_with_gpus(
        &app,
        &bravo,
        session(true),
        vec![gpu_status(IGPU), gpu_status(NVIDIA)],
    );
    let (refused, detail) = choose(&plain, &kinds(&["nvidia"])).expect_err("taken");
    assert_eq!(refused, 503);
    assert_eq!(
        detail,
        "No node open to this account has a free NVIDIA GPU."
    );
    // A GPU in shared use takes another shared session, but not one that wants it alone.
    status_with_gpus(
        &app,
        &bravo,
        session(false),
        vec![gpu_status(IGPU), gpu_status(NVIDIA)],
    );
    assert_eq!(choose(&plain, &kinds(&["nvidia"])), Ok(bravo));
    assert!(choose(&alone, &kinds(&["nvidia"])).is_err());
    assert_eq!(choose(&alone, &kinds(&["dri3"])), Ok("east".to_owned()));
}

/// A signed-in user with GPUs, through the web as Python's tests sign in.
fn launching(extra: Value) -> crate::api::SignedIn {
    let mut settings = effective(json!({ "gpu": true }));
    if let Value::Object(extra) = extra {
        settings.extend(extra);
    }
    crate::api::SignedIn {
        username: "alice".into(),
        is_admin: false,
        held: false,
        effective: settings,
        groups: Vec::new(),
        provider_groups: Vec::new(),
        via: "oidc".into(),
        expires: None,
        sid: None,
        key_id: None,
        forwarded: false,
    }
}

async fn install(app: &Shared, nvidia: bool) {
    let Value::Object(record) = json!({
        "id": "app-1", "source": "Nowhere", "source_app_id": "x", "app_template": "Default", "users": [], "groups": [],
        "auto_update": true, "home_directories": true, "is_meta_app": false,
        "overrides": { "name": "App", "logo": "", "url": "", "provider": "docker", "provider_config": {
            "image": "x", "port": 1, "nvidia_support": nvidia, "dri3_support": true, "type": "app",
            "url_support": false, "open_support": false, "extensions": [],
        } },
    }) else {
        unreachable!("an object literal")
    };
    assert!(app.catalog.write().await.set_record(record).is_some());
}

/// Where `_place` sends a launch of `app-1` with `body`: the node and the GPU asked of it, none
/// where this node runs it.
async fn placed(app: &Shared, body: Value) -> Option<(String, Value)> {
    let Value::Object(mut body) = body else {
        unreachable!("an object literal")
    };
    body.insert("application_id".into(), json!("app-1"));
    super::super::sessions::place(app, &launching(json!({})), &body)
        .await
        .expect("placed")
        .0
        .map(|(node, sent)| (node, sent.get("selected_gpu").cloned().unwrap_or_default()))
}

#[tokio::test]
async fn a_forwarded_launch_keeps_the_kind_or_the_device_of_the_gpu_it_asks_for() {
    let state = tempfile::tempdir().expect("a directory");
    let local = ("/dev/dri/renderD130", "nvidia");
    let app = start_with_gpus(state.path(), vec![gpu(IGPU)]);
    let (bravo, _) = other_node(&app, "bravo", &["runtime"], true);
    status_with_gpus(
        &app,
        &bravo,
        Vec::new(),
        vec![gpu_status(IGPU), gpu_status(NVIDIA)],
    );
    install(&app, true).await;
    assert_eq!(
        placed(&app, json!({ "selected_gpu": "auto:nvidia" })).await,
        Some((bravo.clone(), json!("auto:nvidia")))
    );
    assert_eq!(
        placed(&app, json!({ "selected_gpu": "auto:dri3" })).await,
        None
    );
    // A device of the node named stays that device.
    for device in [NVIDIA.0, IGPU.0] {
        assert_eq!(
            placed(&app, json!({ "selected_gpu": device, "node": bravo })).await,
            Some((bravo.clone(), json!(device)))
        );
    }
    // This node's NVIDIA GPU, held alone here, sends the launch on for an NVIDIA GPU there.
    let state = tempfile::tempdir().expect("a directory");
    let app = start_with_gpus(state.path(), vec![gpu(local)]);
    let (bravo, _) = other_node(&app, "bravo", &["runtime"], true);
    status_with_gpus(
        &app,
        &bravo,
        Vec::new(),
        vec![gpu_status(IGPU), gpu_status(NVIDIA)],
    );
    install(&app, true).await;
    assert_eq!(placed(&app, json!({ "selected_gpu": local.0 })).await, None);
    app.sessions
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .insert(
            "held".into(),
            json!({ "username": "y", "gpu_config": gpu_status(local), "gpu_exclusive": true }),
        );
    assert_eq!(
        placed(&app, json!({ "selected_gpu": local.0 })).await,
        Some((bravo, json!("auto:nvidia")))
    );
    // An app without NVIDIA support asks for no NVIDIA GPU at all.
    install(&app, false).await;
    let kinds = |body: Value| {
        let Value::Object(body) = body else {
            unreachable!("an object literal")
        };
        let app = &app;
        async move { super::super::sessions::gpu_kinds(app, &body, &launching(json!({}))).await }
    };
    assert_eq!(
        kinds(json!({ "application_id": "app-1", "selected_gpu": "auto:nvidia" })).await,
        (Vec::new(), None)
    );
    assert_eq!(
        kinds(json!({ "application_id": "app-1", "selected_gpu": "auto" })).await,
        (vec!["dri3".to_owned()], None)
    );
    let Value::Object(auto) = json!({ "application_id": "app-1", "selected_gpu": "auto" }) else {
        unreachable!("an object literal")
    };
    assert_eq!(
        super::super::sessions::gpu_kinds(&app, &auto, &launching(json!({ "gpu": false }))).await,
        (Vec::new(), None)
    );
}

#[tokio::test]
async fn a_launch_forwarded_to_a_node_of_the_earlier_version_asks_it_for_any_gpu() {
    let state = tempfile::tempdir().expect("a directory");
    let local = ("/dev/dri/renderD130", "nvidia");
    let app = start_with_gpus(state.path(), vec![gpu(local)]);
    app.sessions
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .insert(
            "held".into(),
            json!({ "username": "y", "gpu_config": gpu_status(local), "gpu_exclusive": true }),
        );
    let (bravo, _) = other_node(&app, "bravo", &["runtime"], true);
    // A node of the earlier version names its GPUs without their kind.
    status_with_gpus(
        &app,
        &bravo,
        Vec::new(),
        vec![json!({ "device": "/dev/dri/renderD128", "name": "renderD128" })],
    );
    install(&app, true).await;
    assert_eq!(
        placed(&app, json!({ "selected_gpu": "auto:nvidia" })).await,
        Some((bravo.clone(), json!("auto")))
    );
    assert_eq!(
        placed(&app, json!({ "selected_gpu": local.0 })).await,
        Some((bravo.clone(), json!("auto")))
    );
    assert_eq!(
        placed(
            &app,
            json!({ "selected_gpu": "/dev/dri/renderD128", "node": bravo })
        )
        .await,
        Some((bravo.clone(), json!("/dev/dri/renderD128")))
    );
    // A node without GPUs keeps the kind asked for, which it refuses rather than start the session with no GPU.
    status_with_gpus(&app, &bravo, Vec::new(), Vec::new());
    install(&app, false).await;
    assert_eq!(
        placed(
            &app,
            json!({ "selected_gpu": "auto:nvidia", "node": bravo })
        )
        .await,
        Some((bravo, json!("auto:nvidia")))
    );
}

#[tokio::test]
async fn a_capped_vpn_count_is_made_under_the_profiles_lease_in_a_cluster() {
    let state = tempfile::tempdir().expect("a directory");
    let app = start(state.path());
    other_node(&app, "bravo", &["runtime"], true);
    let Value::Object(record) = json!({
        "id": "nord", "name": "Nord", "kind": "openvpn", "max_tunnels": 1,
        "endpoints": [{ "id": "one", "label": "One" }],
    }) else {
        unreachable!("an object literal")
    };
    let endpoint = record["endpoints"][0]
        .as_object()
        .cloned()
        .expect("an endpoint");
    crate::vpn::gateways::claim(&app, &record, &endpoint)
        .await
        .map_err(|_| "refused")
        .expect("reserved");
    let key = cluster::lease::key_of("vpn", "nord");
    let (data, _) = crate::store::get(&app, &key).expect("read").expect("taken");
    let held = crate::yaml::parse(&String::from_utf8_lossy(&data)).expect("YAML");
    assert_eq!(held["node"], json!("east"));
    assert!(released(&app, &key), "given back once counted");
}

/// A user of the settings `extra` as [`launching`] makes one, an administrator or not.
fn user(extra: Value, is_admin: bool) -> crate::api::SignedIn {
    let mut user = launching(extra);
    user.is_admin = is_admin;
    user
}

#[tokio::test]
async fn limits_count_sessions_on_every_node_and_spend_the_allowance() {
    use super::super::sessions::launch::check_launch;
    let state = tempfile::tempdir().expect("a directory");
    let app = start(state.path());
    let (bravo, _) = other_node(&app, "bravo", &["runtime"], true);
    status(
        &app,
        &bravo,
        vec![json!({ "session_id": "1", "username": "alice", "gpu": false })],
    );
    app.cluster.peers().get_mut(&bravo).expect("heard").missed = cluster::MISSED_POLLS;
    let refused =
        check_launch(&app, &user(json!({ "session_limit": 1 }), false)).expect_err("limited");
    assert!(
        refused
            .detail
            .as_str()
            .is_some_and(|detail| detail.contains("Session limit")),
        "{:?}",
        refused.detail
    );
    assert!(check_launch(&app, &user(json!({ "session_limit": 2 }), false)).is_ok());
    assert!(check_launch(&app, &user(json!({ "session_limit": 0 }), true)).is_ok());
    persistence::write_yaml(
        &app.cluster.pool_file("default").expect("a record path"),
        &json!({ "cost": 2.0, "gpu_cost": 8.0 }),
    )
    .expect("written");
    cluster::apply_registry(&app);
    {
        let mut sessions = app
            .sessions
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        sessions.insert(
            "s1".into(),
            json!({ "username": "alice", "created_at": cluster::now() }),
        );
        sessions.insert(
            "s2".into(),
            json!({ "username": "alice", "created_at": cluster::now(), "gpu_config": { "device": "x" } }),
        );
    }
    app.usage.last_ticked_at(cluster::now() - 180.0);
    app.usage.tick(&app);
    let used = app.usage.used_hours(&app.node_id, "alice", "day");
    let expected = 180.0 * 10.0 / 3600.0;
    assert!((used - expected).abs() <= expected * 0.05, "{used}");
    let records = Path::new(&app.settings.cluster_path);
    app.usage.flush(records, &app.node_id);
    let (year, month, day) = crate::quota::civil((cluster::now() / 86_400.0).floor() as i64);
    let written = persistence::read_yaml(
        &records.join(format!("usage/{year:04}-{month:02}-{day:02}/east.yml")),
    )
    .expect("written");
    let seconds = written["alice"].as_f64().expect("a number");
    assert!((seconds - 1800.0).abs() <= 1800.0 * 0.05, "{seconds}");
    let spent = check_launch(
        &app,
        &user(
            json!({ "allowance_hours": 0.4, "allowance_period": "week" }),
            false,
        ),
    )
    .expect_err("spent");
    assert!(
        spent
            .detail
            .as_str()
            .is_some_and(|detail| detail.contains("allowance")),
        "{:?}",
        spent.detail
    );
    assert!(check_launch(&app, &user(json!({ "allowance_hours": 1 }), false)).is_ok());
}

#[tokio::test]
async fn deleting_a_user_forgets_its_homes_here_and_on_the_nodes_that_hold_them() {
    let state = tempfile::tempdir().expect("a directory");
    let app = start(state.path());
    app.users
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .create_user("alice", None, &crate::users::default_user_settings())
        .expect("a user");
    let (other, _) = other_node(&app, "bravo", &["runtime"], true);
    // A node that answers nothing at once: its address takes no connection.
    let mut record = app.cluster.node(&other).expect("its record");
    record.insert("address".into(), json!("127.0.0.1:1"));
    persistence::write_yaml(
        &app.cluster.node_file(&other).expect("a record path"),
        &Value::Object(record),
    )
    .expect("written");
    cluster::apply_registry(&app);
    let records = Path::new(&app.settings.cluster_path);
    crate::homes::record_home(records, "alice", "work", Some("east")).expect("recorded");
    crate::homes::record_home(records, "alice", "games", Some(&other)).expect("recorded");
    assert_eq!(peer::holders_elsewhere(&app, "alice"), [other]);
    let (cookie, _) = sign_in(&app, &root_key(state.path())).await;
    let mut headers = web(&app);
    headers.push(("cookie", cookie));
    let (status, _, answer) =
        call_full(&app, "DELETE", "/api/admin/users/alice", &headers, "").await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{answer}");
    assert!(crate::homes::record(records, "alice").is_empty());
    assert!(!records.join("homes/alice.yml").exists());
}

#[tokio::test]
async fn a_node_reports_which_sessions_leave_through_a_vpn() {
    let state = tempfile::tempdir().expect("a directory");
    let app = start(state.path());
    {
        let mut sessions = app
            .sessions
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        sessions.insert(
            "s1".into(),
            json!({ "username": "alice", "provider_app_id": "a", "app_name": "A", "created_at": 1.0,
                "vpn": { "profile": "p1", "endpoint": "e1", "key": "k", "name": "Nord", "label": "x" } }),
        );
        sessions.insert(
            "s2".into(),
            json!({ "username": "alice", "provider_app_id": "a", "app_name": "A", "created_at": 1.0 }),
        );
    }
    let reported: Map<String, Value> = cluster::local_status(&app)["sessions"]
        .as_array()
        .expect("listed")
        .iter()
        .map(|session| {
            (
                session["session_id"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned(),
                session["vpn"].clone(),
            )
        })
        .collect();
    // The other nodes count connections by profile and endpoint; the gateway's key and name stay home.
    assert_eq!(
        Value::Object(reported),
        json!({ "s1": { "profile": "p1", "endpoint": "e1" }, "s2": null })
    );
}

#[tokio::test]
async fn an_app_laboratory_session_is_one_per_admin_and_in_no_session_list() {
    let state = tempfile::tempdir().expect("a directory");
    let app = start(state.path());
    let lab = json!({
        "username": "admin", "lab": true, "provider_app_id": "meta", "app_name": "Meta", "app_logo": "",
        "created_at": cluster::now(), "access_token": "t", "instance_id": "",
    });
    let mut plain = lab.clone();
    plain["lab"] = json!(false);
    plain["app_name"] = json!("Plain");
    {
        let mut sessions = app
            .sessions
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        sessions.insert("11111111-1111-4111-8111-111111111111".into(), lab);
        sessions.insert("22222222-2222-4222-8222-222222222222".into(), plain);
    }
    let counted: Vec<String> = cluster::sessions_of(&app, "admin")
        .iter()
        .map(|session| session["session_id"].as_str().unwrap_or_default()[..8].to_owned())
        .collect();
    assert_eq!(counted, ["22222222"]);
}

#[tokio::test]
async fn a_refused_launch_is_reported_as_failed_and_only_to_its_owner() {
    let state = tempfile::tempdir().expect("a directory");
    let app = start(state.path());
    let (cookie, _) = sign_in(&app, &root_key(state.path())).await;
    let mut headers = web(&app);
    headers.push(("cookie", cookie));
    let launch = "123e4567-e89b-12d3-a456-426614174abe";
    let progress = format!("/api/launch/progress/{launch}");
    assert_eq!(
        call_full(&app, "GET", &progress, &headers, "").await.0,
        StatusCode::NOT_FOUND
    );
    let body = json!({ "application_id": "missing", "launch_id": launch }).to_string();
    let (status, _, _) = call_full(&app, "POST", "/api/launch/simple", &headers, &body).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _, seen) = call_full(&app, "GET", &progress, &headers, "").await;
    assert_eq!(status, StatusCode::OK, "{seen}");
    assert_eq!(seen["stage"], json!("failed"));
    assert!(
        seen["error"]
            .as_str()
            .is_some_and(|error| error.contains("not found")),
        "{seen}"
    );
    let unsigned = call_full(&app, "GET", &progress, &[], "").await.0;
    assert!(
        matches!(unsigned, StatusCode::BAD_REQUEST | StatusCode::UNAUTHORIZED),
        "{unsigned}"
    );
}

#[tokio::test]
async fn a_secret_cluster_setting_is_sealed_under_the_store_key() {
    const STORE_KEY: &str = "a-long-random-string-every-node-holds";
    let state = tempfile::tempdir().expect("a directory");
    let app = start_with(state.path(), &[("store_key", STORE_KEY)]);
    let path = Path::new(&app.settings.cluster_path).join("settings.yml");
    let put = |app: Shared, body: Value| {
        let key = root_key(state.path());
        async move {
            let (cookie, _) = sign_in(&app, &key).await;
            let mut headers = web(&app);
            headers.push(("cookie", cookie));
            call_full(
                &app,
                "PUT",
                "/api/admin/cluster/settings",
                &headers,
                &body.to_string(),
            )
            .await
        }
    };
    let (status, _, written) = put(
        app.clone(),
        json!({ "oidc_client_secret": "hunter2", "oidc_client_id": "app" }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{written}");
    assert_eq!(
        written["written_settings"],
        json!(["oidc_client_id", "oidc_client_secret"])
    );
    let bytes = std::fs::read(&path).expect("the record");
    assert!(!bytes.windows(7).any(|window| window == b"hunter2"));
    let record = persistence::read_yaml(&path).expect("the record");
    assert_eq!(
        record["oidc_client_secret"]["key_id"],
        json!(crate::filecrypt::key_id(STORE_KEY))
    );
    assert_eq!(record["oidc_client_id"], json!("app"));
    assert_eq!(
        (
            app.settings.oidc_client_secret.as_str(),
            app.settings.oidc_client_id.as_str()
        ),
        ("hunter2", "app")
    );
    // A value written before the key was set is read as it is; one sealed under another key is left to the node's own.
    let records = Path::new(&app.settings.cluster_path);
    let mut plain = record.clone();
    plain["oidc_client_secret"] = json!("plain-old");
    persistence::write_yaml(&path, &plain).expect("written");
    assert_eq!(
        cluster::settings_overrides(records, STORE_KEY)
            .expect("read")
            .get("oidc_client_secret"),
        Some(&json!("plain-old"))
    );
    persistence::write_yaml(&path, &record).expect("written");
    assert!(
        cluster::settings_overrides(records, "another-key")
            .expect("read")
            .get("oidc_client_secret")
            .is_none()
    );
    // Without a store key the secret is written as it is.
    let keyless = start(state.path());
    let (status, _, _) = put(keyless, json!({ "oidc_client_secret": "hunter3" })).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        persistence::read_yaml(&path).expect("the record")["oidc_client_secret"],
        json!("hunter3")
    );
}

#[tokio::test]
async fn a_pool_name_reaches_nothing_outside_the_pools() {
    let state = tempfile::tempdir().expect("a directory");
    let app = start(state.path());
    let outside = Path::new(&app.settings.cluster_path).join("settings.yml");
    std::fs::write(&outside, "kept: true\n").expect("written");
    let (cookie, _) = sign_in(&app, &root_key(state.path())).await;
    let mut headers = web(&app);
    headers.push(("cookie", cookie));
    let (status, _, _) = call_full(
        &app,
        "DELETE",
        "/api/admin/cluster/pools/..%2Fsettings",
        &headers,
        "",
    )
    .await;
    // The decoded `..` matches no route, as in Starlette; `pool_file` refuses the name itself.
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert!(outside.exists());
}

#[tokio::test]
async fn other_nodes_are_asked_at_once_and_a_slow_one_holds_no_page_up() {
    use cluster::peer::tests::{answer_calls, called};
    let state = tempfile::tempdir().expect("a directory");
    let app = start(state.path());
    let nodes: Vec<String> = ["Zulu", "bravo", "python", "slow"]
        .iter()
        .map(|name| other_node(&app, name, &["runtime"], true).0)
        .collect();
    for node in &nodes {
        status(&app, node, Vec::new());
    }
    let ready = json!({ "state": "ready" });
    let page = "GET /api/admin/bakery".to_owned();
    let answered = |node: usize, seconds: u64, body: Value| {
        (
            (nodes[node].clone(), page.clone()),
            (
                std::time::Duration::from_secs(seconds),
                StatusCode::OK,
                body,
            ),
        )
    };
    answer_calls([
        answered(
            0,
            1,
            json!({ "node": "Zulu", "apps": [{ "app_id": "a", "status": ready }], "recipes": [{ "id": "r" }] }),
        ),
        answered(1, 1, json!({ "node": "bravo", "apps": [] })),
        answered(
            2,
            1,
            json!({ "node": "python", "recipes": [{ "app_id": "b", "status": ready }] }),
        ),
        answered(3, 60, json!({ "node": "slow", "apps": [] })),
    ]);
    let began = std::time::Instant::now();
    let (code, _, body) = call_full(
        &app,
        "GET",
        "/api/admin/bakery",
        &as_root(&app, state.path()).await,
        "",
    )
    .await;
    let took = began.elapsed().as_secs_f64();
    assert_eq!(code, StatusCode::OK);
    assert_eq!(
        body["others"],
        json!([
            { "node": "bravo", "status": {} },
            { "node": "python", "status": { "b": ready } },
            { "node": "Zulu", "status": { "a": ready } },
        ])
    );
    assert!((2.5..4.5).contains(&took), "{took}");
    assert_eq!(called(&nodes[3]).len(), 1);
}

#[tokio::test]
async fn a_deletion_is_followed_on_the_node_of_its_home_and_a_file_there_is_not_shared_here() {
    use cluster::peer::tests::answer_calls;
    let state = tempfile::tempdir().expect("a directory");
    let app = start(state.path());
    let (bravo, _) = other_node(&app, "bravo", &["runtime"], true);
    status(&app, &bravo, Vec::new());
    let done = json!({ "status": "completed", "message": "Deleted." });
    answer_calls([(
        (
            bravo.clone(),
            "GET /api/files/delete_status/there".to_owned(),
        ),
        (std::time::Duration::ZERO, StatusCode::OK, done.clone()),
    )]);
    let ask = async |method: &str, path: &str, body: &str| {
        let headers = as_root(&app, state.path()).await;
        let (code, _, body) = call_full(&app, method, path, &headers, body).await;
        (code, body)
    };
    let followed = ask("GET", "/api/files/delete_status/there", "").await;
    assert_eq!(followed, (StatusCode::OK, done));
    let (code, _) = ask("GET", "/api/files/delete_status/nowhere", "").await;
    assert_eq!(code, StatusCode::NOT_FOUND);

    let records = Path::new(&app.settings.cluster_path);
    crate::homes::record_home(records, "admin", "work", Some(&bravo)).expect("recorded");
    let share = json!({ "home_dir": "work", "path": "/a.txt" }).to_string();
    let (code, refused) = ask("POST", "/api/files/share", &share).await;
    assert_eq!(code, StatusCode::CONFLICT);
    let detail = refused["detail"].as_str().expect("a reason");
    assert!(detail.contains("'work' is on node 'bravo'"), "{detail}");
}

#[tokio::test]
async fn another_node_is_told_the_state_of_each_image_as_0_5_3_reads_it_too() {
    let state = tempfile::tempdir().expect("a directory");
    let app = start(state.path());
    {
        let mut kept = app.bakery.write();
        let recipe = json!({ "id": "r", "name": "Tools", "base_app_id": "base", "versions": [] });
        kept.recipes.insert("r".into(), recipe);
        let bake = json!({ "app_id": "baked", "recipe_id": "r", "mode": "guided", "steps": [] });
        kept.bakes.insert("baked".into(), bake);
    }
    let (front, front_key) = other_node(&app, "bravo", &["frontend"], true);
    let act =
        json!({ "username": "admin", "provider_groups": [], "is_admin": true, "via": "root" });
    let path = "/api/admin/bakery";
    let token = signed(&app, &front, &front_key, "GET", path, b"", Some(act));
    let (code, _, told) = call_full(&app, "GET", path, &on_peer(&app, token), "").await;
    assert_eq!(code, StatusCode::OK, "{told}");
    for list in ["recipes", "apps"] {
        let images = told[list].as_array().expect("a list");
        assert_eq!(images.len(), 1);
        assert_eq!(images[0]["app_id"], "baked");
        assert_eq!(images[0]["status"]["state"], "pending");
    }
    let headers = as_root(&app, state.path()).await;
    let (_, _, own) = call_full(&app, "GET", path, &headers, "").await;
    assert_eq!(own["recipes"][0]["id"], "r");
}

#[tokio::test]
async fn a_cluster_setting_is_not_written_over_settings_that_cannot_be_read() {
    let state = tempfile::tempdir().expect("a directory");
    let app = start_with(state.path(), &[]);
    let path = Path::new(&app.settings.cluster_path).join("settings.yml");
    std::fs::write(&path, "legacy_auth: false\n").expect("written");
    cluster::apply_registry(&app);
    assert!(!app.settings.legacy_auth);
    let broken = "legacy_auth: false\n oidc_scopes: openid\n";
    std::fs::write(&path, broken).expect("written");
    cluster::apply_registry(&app);
    assert!(!app.settings.legacy_auth, "what was read last stays");
    let (cookie, _) = sign_in(&app, &root_key(state.path())).await;
    let mut headers = web(&app);
    headers.push(("cookie", cookie));
    let (status, _, _) = call_full(
        &app,
        "PUT",
        "/api/admin/cluster/settings",
        &headers,
        &json!({ "oidc_client_id": "app" }).to_string(),
    )
    .await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(std::fs::read_to_string(&path).expect("read"), broken);
}

#[tokio::test]
async fn a_body_no_approved_node_signed_for_is_not_read() {
    let state = tempfile::tempdir().expect("a directory");
    let app = start(state.path());
    let (front, front_key) = other_node(&app, "echo", &["frontend"], true);
    let (private, _) = crate::keys::generate(aws_lc_rs::rsa::KeySize::Rsa2048).expect("a key pair");
    let forged = crate::keys::ServerKey::from_pem(private.as_bytes()).expect("a key");
    let path = "/api/launch/simple";
    let act = Some(json!({ "username": "alice" }));
    for (key, all) in [(&forged, false), (&front_key, true)] {
        let token = signed(&app, &front, key, "POST", path, b"", act.clone());
        let (status, read) = call_counted(&app, "POST", path, &on_peer(&app, token)).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert_eq!(read > 0, all, "{read} pieces");
    }
    // Requests a clustered node may send on.
    assert!(app.cluster.is_clustered());
    let read_of = super::super::tests::read_of_strangers(&app).await;
    assert!(read_of.is_empty(), "{read_of:#?}");
}

#[tokio::test]
async fn a_home_sent_as_a_link_is_not_put_in_place() {
    let state = tempfile::tempdir().expect("a directory");
    let app = start(state.path());
    let source = tempfile::tempdir().expect("a directory");
    std::os::unix::fs::symlink(state.path(), source.path().join("games")).expect("a link");
    let archive = tokio::process::Command::new("tar")
        .arg("-C")
        .arg(source.path())
        .args(["-cf", "-", "--", "games"])
        .output()
        .await
        .expect("tar");
    let chunks = futures_util::stream::iter([Ok(axum::body::Bytes::from(archive.stdout))]);
    let received = super::moves::receive(&app, "alice", "games", chunks).await;
    assert_eq!(
        received.err().map(|refused| refused.status),
        Some(StatusCode::INTERNAL_SERVER_ERROR)
    );
    let home = Path::new(&app.settings.storage_path).join("alice/games");
    assert!(std::fs::symlink_metadata(home).is_err());
}
