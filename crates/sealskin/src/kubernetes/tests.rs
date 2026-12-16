// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The Kubernetes provider against stand-in API servers: the requests the Python server's
//! provider made of its tests' stand-ins (`tests/fixtures/kube/`, written by `write_kube.py`)
//! answered as they were and held against what this server sends, and the cases of
//! `test_kubernetes_provider.py` against a port of its `FakeApi`.

use std::path::Path;
use std::sync::{Arc, Mutex};

use axum::body::Body;
use axum::http::{HeaderValue, Request, StatusCode, header};
use axum::response::{IntoResponse as _, Response};
use futures_util::{SinkExt as _, StreamExt as _};
use hyper_util::rt::TokioIo;
use serde_json::{Map, Value, json};

use super::*;
use crate::server::App;

/// A request as a stand-in API server saw it.
#[derive(Debug, Clone)]
pub(crate) struct Call {
    pub method: String,
    pub target: String,
    pub content_type: Option<String>,
    pub authorization: Option<String>,
    pub body: Option<Value>,
}

impl Call {
    /// The call as the fixtures write it.
    pub fn as_json(&self) -> Value {
        json!({
            "method": self.method,
            "target": self.target,
            "content_type": self.content_type,
            "authorization": self.authorization,
            "body": self.body,
        })
    }
}

/// What a stand-in answers: a status with JSON or text, or, for an exec, the output, the error
/// output, and the status the channel ends with.
#[derive(Debug, Clone)]
pub(crate) enum Answer {
    Json(u16, Value),
    Text(u16, String),
    Exec(String, String, Value),
    Redirect(String),
    /// No answer at all, as an API server that cannot be reached.
    Silence,
}

/// The requests a stand-in got, each with what an exec sent on its stdin.
pub(crate) type Calls = Arc<Mutex<Vec<(Call, Option<String>)>>>;

/// The handler of a stand-in, from a request to its answer.
pub(crate) type Handler = Arc<dyn Fn(&Call) -> Answer + Send + Sync>;

/// A stand-in API server on a loopback port, keeping every request it gets with what an exec sent
/// on its stdin.
pub(crate) struct Stand {
    pub base: String,
    pub calls: Calls,
}

/// RFC 6455's GUID, hashed after the client's key into `Sec-WebSocket-Accept`.
const ACCEPT_GUID: &[u8] = b"258EAFA5-E914-47DA-95CA-C5AB0DC85B11";

async fn respond(handler: Handler, calls: Calls, mut request: Request<Body>) -> Response {
    let (method, target, content_type, authorization, key) = {
        let header_text = |name: header::HeaderName| {
            request
                .headers()
                .get(name)
                .and_then(|value| value.to_str().ok())
                .map(str::to_owned)
        };
        let upgrade = header_text(header::UPGRADE)
            .is_some_and(|value| value.eq_ignore_ascii_case("websocket"));
        let method = if upgrade {
            "EXEC".to_owned()
        } else {
            request.method().to_string()
        };
        let target = request
            .uri()
            .path_and_query()
            .map(ToString::to_string)
            .unwrap_or_default();
        (
            method,
            target,
            header_text(header::CONTENT_TYPE),
            header_text(header::AUTHORIZATION),
            header_text(header::SEC_WEBSOCKET_KEY),
        )
    };
    let on_upgrade = request
        .extensions_mut()
        .remove::<hyper::upgrade::OnUpgrade>();
    let bytes = request
        .into_body()
        .collect()
        .await
        .map(|collected| collected.to_bytes())
        .unwrap_or_default();
    let body = (!bytes.is_empty()).then(|| serde_json::from_slice(&bytes).unwrap_or(Value::Null));
    let call = Call {
        method,
        target,
        content_type,
        authorization,
        body,
    };
    let answer = handler(&call);
    let index = {
        let mut kept = calls.lock().expect("not poisoned");
        kept.push((call.clone(), None));
        kept.len() - 1
    };
    match answer {
        Answer::Silence => std::future::pending().await,
        Answer::Json(status, value) => (
            StatusCode::from_u16(status).unwrap_or(StatusCode::OK),
            [(header::CONTENT_TYPE, "application/json")],
            value.to_string(),
        )
            .into_response(),
        Answer::Text(status, text) => {
            (StatusCode::from_u16(status).unwrap_or(StatusCode::OK), text).into_response()
        }
        Answer::Redirect(location) => {
            (StatusCode::FOUND, [(header::LOCATION, location)], "").into_response()
        }
        Answer::Exec(stdout, stderr, status) => {
            use base64::Engine as _;
            let (Some(key), Some(on_upgrade)) = (key, on_upgrade) else {
                return StatusCode::BAD_REQUEST.into_response();
            };
            let wants_stdin = call.target.contains("stdin=true");
            tokio::spawn(async move {
                let Ok(upgraded) = on_upgrade.await else {
                    return;
                };
                let mut socket =
                    tokio_websockets::ServerBuilder::new().serve(TokioIo::new(upgraded));
                if wants_stdin && let Some(Ok(message)) = socket.next().await {
                    let payload = message.into_payload();
                    let text =
                        String::from_utf8_lossy(payload.get(1..).unwrap_or_default()).into_owned();
                    calls.lock().expect("not poisoned")[index].1 = Some(text);
                }
                for (channel, data) in [
                    (1u8, stdout.into_bytes()),
                    (2, stderr.into_bytes()),
                    (3, status.to_string().into_bytes()),
                ] {
                    if data.is_empty() || (channel == 3 && status.is_null()) {
                        continue;
                    }
                    let mut frame = vec![channel];
                    frame.extend(data);
                    let _ = socket.send(tokio_websockets::Message::binary(frame)).await;
                }
                let _ = socket.close().await;
            });
            let hashed = aws_lc_rs::digest::digest(
                &aws_lc_rs::digest::SHA1_FOR_LEGACY_USE_ONLY,
                &[key.as_bytes(), ACCEPT_GUID].concat(),
            );
            let mut response = StatusCode::SWITCHING_PROTOCOLS.into_response();
            let headers = response.headers_mut();
            headers.insert(header::CONNECTION, HeaderValue::from_static("upgrade"));
            headers.insert(header::UPGRADE, HeaderValue::from_static("websocket"));
            headers.insert(
                header::SEC_WEBSOCKET_PROTOCOL,
                HeaderValue::from_static(EXEC_PROTOCOL),
            );
            if let Ok(accept) = HeaderValue::from_str(
                &base64::engine::general_purpose::STANDARD.encode(hashed.as_ref()),
            ) {
                headers.insert(header::SEC_WEBSOCKET_ACCEPT, accept);
            }
            response
        }
    }
}

impl Stand {
    /// Serve `handler` on a loopback port.
    pub async fn start(handler: Handler) -> Self {
        let calls: Calls = Arc::default();
        let kept = Arc::clone(&calls);
        let router = axum::Router::new().fallback(move |request: Request<Body>| {
            let (handler, kept) = (Arc::clone(&handler), Arc::clone(&kept));
            async move { respond(handler, kept, request).await }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("a port");
        let address = listener.local_addr().expect("an address");
        tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });
        Self {
            base: format!("http://{address}"),
            calls,
        }
    }

    /// The requests so far.
    pub fn calls(&self) -> Vec<(Call, Option<String>)> {
        self.calls.lock().expect("not poisoned").clone()
    }

    /// A client of this stand-in for the namespace `team-a`, waiting for nothing.
    pub fn kube(&self, dir: &Path) -> Kube {
        let token = dir.join("token");
        std::fs::write(&token, "t0k3n\n").expect("the token");
        let mut kube = Kube::new(&self.base, "team-a", rustls::RootCertStore::empty(), &token);
        kube.waits = Waits {
            poll: std::time::Duration::ZERO,
            poll_stop: std::time::Duration::ZERO,
            poll_gone: std::time::Duration::ZERO,
            ready_at_once: true,
            ..Waits::default()
        };
        kube
    }
}

/// A server on Kubernetes over `dir` with the client `kube`. Its storage is under `dir`, not on
/// the stand-in pod's `/storage`, which only the log of the start tells.
pub(crate) fn server(dir: &Path, kube: Kube) -> Arc<App> {
    server_with(dir, kube, &[])
}

/// A server as [`server`] makes one, with settings of the test's own.
pub(crate) fn server_with(dir: &Path, kube: Kube, own: &[(&str, &str)]) -> Arc<App> {
    let mut settings = vec![("default_provider", "kubernetes"), ("node_gpus", "")];
    settings.extend_from_slice(own);
    let app = crate::api::tests::start_with(dir, &settings);
    app.kube.set(kube).expect("set once");
    app
}

/// Lay cluster-written settings over the server's, as an administrator's change does.
pub(crate) fn set(app: &App, written: &[(&str, &str)]) {
    let written: Map<String, Value> = written
        .iter()
        .map(|(name, value)| ((*name).to_owned(), json!(value)))
        .collect();
    app.settings.apply_overrides(&written);
}

/// The calls of a fixture, each with its answer.
pub(crate) fn fixture(name: &str) -> Vec<Value> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/kube")
        .join(format!("{name}.json"));
    serde_json::from_slice(&std::fs::read(path).expect("the fixture")).expect("JSON")
}

const SENT: [&str; 5] = ["GET", "POST", "PATCH", "DELETE", "EXEC"];

/// A stand-in that answers each request with the next recorded answer.
pub(crate) async fn replaying(recorded: &[Value]) -> Stand {
    let answers: std::collections::VecDeque<Answer> = recorded
        .iter()
        .filter(|call| SENT.contains(&call["method"].as_str().unwrap_or_default()))
        .map(|call| {
            if call["method"] == "EXEC" {
                return Answer::Exec(String::new(), String::new(), json!({ "status": "Success" }));
            }
            let answer = &call["answer"];
            let status = u16::try_from(answer["status"].as_u64().unwrap_or(200)).unwrap_or(200);
            match answer.get("json") {
                Some(value) => Answer::Json(status, value.clone()),
                None => Answer::Text(
                    status,
                    answer["text"].as_str().unwrap_or_default().to_owned(),
                ),
            }
        })
        .collect();
    let next = Mutex::new(answers);
    Stand::start(Arc::new(move |_: &Call| {
        next.lock()
            .expect("not poisoned")
            .pop_front()
            .unwrap_or_else(|| Answer::Json(599, json!({ "message": "no more answers" })))
    }))
    .await
}

/// The requests of a fixture as they were sent, its own lines (results the flow records) left out.
fn sent(recorded: &[Value]) -> Vec<Value> {
    recorded
        .iter()
        .filter(|call| SENT.contains(&call["method"].as_str().unwrap_or_default()))
        .map(|call| {
            let mut kept = call.clone();
            if let Some(kept) = kept.as_object_mut() {
                kept.shift_remove("answer");
                kept.shift_remove("subprotocols");
                kept.shift_remove("stdin");
                if kept["method"] == "EXEC" {
                    kept.insert("content_type".into(), Value::Null);
                    kept.insert("body".into(), Value::Null);
                }
            }
            kept
        })
        .collect()
}

/// Hold what was sent to what the Python server sent, request by request.
pub(crate) fn assert_sent(stand: &Stand, recorded: &[Value], mask: impl Fn(Value) -> Value) {
    let expected: Vec<Value> = sent(recorded).into_iter().map(&mask).collect();
    let actual: Vec<Value> = stand
        .calls()
        .iter()
        .map(|(call, _)| mask(call.as_json()))
        .collect();
    for (at, (want, got)) in expected.iter().zip(&actual).enumerate() {
        assert_eq!(got, want, "request {at}");
    }
    assert_eq!(actual.len(), expected.len(), "the number of requests");
}

const SESSION: &str = "11111111-2222-3333-4444-555555555555";
const OTHER: &str = "66666666-7777-8888-9999-000000000000";
const IMAGE: &str = "lscr.io/linuxserver/firefox:latest";
const SESSION_OVERLAY: &str = r#"
metadata: {labels: {tier: desktop}}
spec:
  tolerations: [{key: sealskin, operator: Exists}]
  imagePullSecrets: [{name: regcred}]
  containers:
  - name: app
    resources:
      requests: {cpu: "1", ephemeral-storage: 4Gi}
      limits: {cpu: 1200m, ephemeral-storage: 4800Mi}
"#;
const GPU_OPTIONS: &str = "- name: l40s\n  driver: nvidia\n  template:\n    spec:\n      nodeSelector: {gpu: l40s}\n      containers: [{name: app, resources: {limits: {nvidia.com/gpu: 1}}}]\n";

/// The spec of a launch of the tests' application with `overrides` as its run options.
pub(crate) fn spec(
    overrides: Value,
    env: Value,
    volumes: Value,
    gpu: Option<Value>,
) -> crate::launch::LaunchSpec {
    let app_config = json!({ "provider_config": { "image": IMAGE, "port": 3000, "docker_overrides": overrides } });
    crate::launch::LaunchSpec {
        env: env.as_object().cloned().unwrap_or_default(),
        volumes: volumes.as_object().cloned().unwrap_or_default(),
        gpu_config: gpu,
        app_config: app_config.as_object().cloned().unwrap_or_default(),
        launch_context: Value::Null,
        limits: Map::new(),
    }
}

fn no_step(_: &str, _: &[(&str, &str)]) {}

/// Launch a session of `spec` on the server's client.
pub(crate) async fn launch_on(
    app: &App,
    session_id: &str,
    spec: &crate::launch::LaunchSpec,
    vpn: Option<&Value>,
) -> Result<crate::provider::Instance, crate::provider::LaunchError> {
    let kube = app.kube.get().expect("a client");
    sessions::launch(
        app,
        kube,
        sessions::Launch {
            session_id,
            spec,
            room: None,
            step: &no_step,
            vpn,
        },
    )
    .await
}

fn offered(app: &App) -> Vec<Value> {
    app.gpus
        .read()
        .expect("not poisoned")
        .iter()
        .filter_map(|gpu| gpu.offered.clone().map(Value::Object))
        .collect()
}

#[tokio::test]
async fn a_launch_over_templates_and_overlays_sends_what_python_sends() {
    let recorded = fixture("launch");
    let stand = replaying(&recorded).await;
    let dir = tempfile::tempdir().expect("a directory");
    let app = server(dir.path(), stand.kube(dir.path()));
    set(
        &app,
        &[
            ("kubernetes_session_overlay", SESSION_OVERLAY),
            ("kubernetes_gpu_options", GPU_OPTIONS),
        ],
    );
    let kube = app.kube.get().expect("a client");
    sessions::inspect_self_as(&app, kube, "sealskin-0")
        .await
        .expect("its pod");
    gpus::detect(&app, kube).await.expect("the GPUs");
    let options = offered(&app);
    let gpu = |device: &str| options.iter().find(|gpu| gpu["device"] == device).cloned();
    let mut first = spec(
        json!({
            "shm_size": "2g", "mem_limit": "4g", "nano_cpus": 1_500_000_000_i64, "cpu_shares": 512,
            "security_opt": ["seccomp=unconfined", "apparmor:unconfined", "no-new-privileges"], "cap_add": ["CAP_SYS_NICE"],
            "extra_hosts": {"a.test": "10.0.0.1", "b.test": "10.0.0.1"}, "sysctls": {"net.ipv4.ping_group_range": "0 2147483647"},
            "group_add": ["44", "video"], "volumes": ["/srv/models:/models:ro"], "tmpfs": {"/scratch": "size=64m"},
            "devices": ["/dev/dri/renderD128"], "labels": {"extra": "1"}, "ulimits": ["ignored"], "dns": ["1.1.1.1"],
        }),
        json!({ "SUBFOLDER": "/s/", "PASSWORD": "p" }),
        json!({
            "/storage/alice/work": {"bind": "/config", "mode": "rw"},
            "/storage/alice/_sealskin_shared_files": {"bind": "/config/Desktop/files", "mode": "rw"},
        }),
        gpu("radeon"),
    );
    first.app_config["provider_config"]["pod_template"] = json!("cad-workstation");
    first.app_config["provider_config"]["pod_overlay"] =
        json!("spec:\n  nodeSelector: {workload-type: cad-gpu}\n");
    let first = launch_on(&app, SESSION, &first, None)
        .await
        .expect("a session");
    let spoke = json!({ "key": "k", "spoke": {
        "SPOKE_PRIVATE_KEY": "private-key", "SPOKE_ADDRESS": "10.231.4.5/32", "HUB_PUBLIC_KEY": "h",
        "HUB_ENDPOINT": "10.96.0.50:51820", "HUB_ADDRESS": "10.231.0.1", "LOCAL_CIDRS": "10.0.0.0/8",
        "SPOKE_PRESHARED_KEY": "preshared-key",
    }});
    let second = spec(
        json!({}),
        json!({ "TZ": "Etc/UTC" }),
        json!({}),
        gpu("l40s"),
    );
    let second = launch_on(&app, OTHER, &second, Some(&spoke))
        .await
        .expect("a session");
    assert!(
        sessions::is_running(kube, &first.instance_id)
            .await
            .expect("an answer")
    );
    let owned = sessions::managed_instances(kube, "sealskin")
        .await
        .expect("an answer");
    assert_eq!(owned.len(), 2);
    sessions::stop(kube, &second.instance_id).await;
    assert!(
        !sessions::is_running(kube, &second.instance_id)
            .await
            .expect("an answer")
    );
    assert_sent(&stand, &recorded, |call| call);
    assert_eq!(
        (first.ip.as_str(), first.port.clone()),
        ("fd00::5", json!(3000))
    );
}

#[tokio::test]
async fn failed_launches_send_and_answer_what_python_does() {
    let recorded = fixture("failures");
    let stand = replaying(&recorded).await;
    let dir = tempfile::tempdir().expect("a directory");
    let mut kube = stand.kube(dir.path());
    kube.waits.unschedulable = -1.0;
    kube.waits.pull_failure = -1.0;
    let app = server(dir.path(), kube);
    let kube = app.kube.get().expect("a client");
    sessions::inspect_self_as(&app, kube, "sealskin-0")
        .await
        .expect("its pod");
    let expected: Vec<(u64, String)> = recorded
        .iter()
        .filter(|call| call["method"] == "RAISED")
        .map(|call| {
            (
                call["status"].as_u64().unwrap_or_default(),
                call["detail"].as_str().unwrap_or_default().to_owned(),
            )
        })
        .collect();
    let mut raised = Vec::new();
    for _ in &expected {
        match launch_on(
            &app,
            SESSION,
            &spec(json!({}), json!({}), json!({}), None),
            None,
        )
        .await
        {
            Err(crate::provider::LaunchError::Refused(status, detail)) => {
                raised.push((u64::from(status.as_u16()), detail));
            }
            other => panic!("a refusal, not {other:?}"),
        }
    }
    assert_eq!(raised, expected);
    assert_sent(&stand, &recorded, |call| call);
}

#[tokio::test]
async fn gpus_are_found_as_python_finds_them() {
    let recorded = fixture("gpus");
    let stand = replaying(&recorded).await;
    let dir = tempfile::tempdir().expect("a directory");
    let app = server(dir.path(), stand.kube(dir.path()));
    let kube = app.kube.get().expect("a client");
    sessions::inspect_self_as(&app, kube, "sealskin-0")
        .await
        .expect("its pod");
    let found: Vec<&Value> = recorded
        .iter()
        .filter(|call| call["method"] == "OFFERED")
        .collect();
    *kube.scanned.lock().await = None;
    gpus::refresh_with(&app, kube, Vec::new)
        .await
        .expect("the GPUs");
    assert_eq!(Value::Array(offered(&app)), found[0]["gpus"]);
    set(
        &app,
        &[("kubernetes_gpu_options", "- {name: arc, driver: xe}")],
    );
    gpus::refresh(&app, kube).await.expect("the GPUs");
    assert_eq!(Value::Array(offered(&app)), found[1]["gpus"]);
    assert_sent(&stand, &recorded, |call| call);
}

#[tokio::test]
async fn the_web_client_and_pull_secrets_are_read_as_python_reads_them() {
    let recorded = fixture("images");
    let stand = replaying(&recorded).await;
    let dir = tempfile::tempdir().expect("a directory");
    let app = server(dir.path(), stand.kube(dir.path()));
    let kube = app.kube.get().expect("a client");
    sessions::inspect_self_as(&app, kube, "sealskin-0")
        .await
        .expect("its pod");
    app.running
        .images
        .lock()
        .expect("not poisoned")
        .entry(IMAGE.to_owned())
        .or_default()
        .insert("pinned".into(), json!(format!("sha256:{}", "a".repeat(64))));
    let data = images::export_web_client(&app, kube, IMAGE, "/usr/share/selkies")
        .await
        .expect("the archive");
    let exported = recorded
        .iter()
        .find(|call| call["method"] == "EXPORTED")
        .expect("a line");
    assert_eq!(
        String::from_utf8_lossy(&data),
        exported["data"].as_str().unwrap_or_default()
    );
    let auths = images::registry_credentials(&app, kube)
        .await
        .expect("credentials");
    let listed: Map<String, Value> = auths
        .iter()
        .map(|(host, (user, password))| (host.clone(), json!([user, password])))
        .collect();
    let credentials = recorded
        .iter()
        .find(|call| call["method"] == "CREDENTIALS")
        .expect("a line");
    assert_eq!(Value::Object(listed), credentials["auths"]);
    assert_sent(&stand, &recorded, |call| call);
}

pub(crate) mod fake;
mod provider;
