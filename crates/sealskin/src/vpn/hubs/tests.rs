// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! VPN hubs against stand-in API servers: the Python server's requests of `write_kube.py`'s hub
//! flow held to this server's, and `test_vpn_kube.py`'s cases against a port of its `HubApi`.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Arc, Mutex};

use base64::Engine as _;
use serde_json::{Map, Value, json};

use crate::kubernetes::tests::{Answer, Call, Stand, server_with, set};
use crate::provider::LaunchError;
use crate::server::App;
use crate::vpn::gateways;

const SESSION: &str = "11111111-2222-3333-4444-555555555555";
const OTHER: &str = "66666666-7777-8888-9999-000000000000";
const ENTRYPOINT: &str = "/usr/local/bin/sealskin-vpn";

fn wireguard() -> Map<String, Value> {
    json!({
        "id": "p-wg", "name": "Office", "kind": "wireguard",
        "secret": {"template": "[Interface]\nPrivateKey = cGVlci1wcml2YXRlLWtleS1wZWVyLXByaXZhdGUta2V5MQ=\nAddress = 10.64.1.2/32\nDNS = 10.64.0.1\n"},
        "endpoints": [{"id": "e-1", "label": "Home", "host": "vpn.example.com", "port": 51820, "proto": "udp", "public_key": "cHVi"}],
    })
    .as_object()
    .cloned()
    .unwrap_or_default()
}

fn endpoint(record: &Map<String, Value>, at: usize) -> Map<String, Value> {
    record["endpoints"][at]
        .as_object()
        .cloned()
        .unwrap_or_default()
}

fn no_step(_: &str, _: &[(&str, &str)]) {}

/// A server on Kubernetes whose namespace is the stand-in's, owned by a Deployment `sealskin`.
fn hub_server(stand: &Stand, dir: &Path, own: &[(&str, &str)]) -> Arc<App> {
    let app = server_with(dir, stand.kube(dir), own);
    app.kube
        .get()
        .expect("a client")
        .seen
        .write()
        .expect("not poisoned")
        .owner = Some(
        json!({"apiVersion": "apps/v1", "kind": "Deployment", "name": "sealskin", "uid": "dep-uid", "blockOwnerDeletion": false}),
    );
    app.running
        .host
        .write()
        .expect("not poisoned")
        .instance_name = "sealskin".into();
    app
}

fn keep(app: &App, record: &Map<String, Value>) {
    app.vpn.write().insert(
        record["id"].as_str().unwrap_or_default().to_owned(),
        Value::Object(record.clone()),
    );
}

async fn acquire(
    app: &Arc<App>,
    record: &Map<String, Value>,
    endpoint: &Map<String, Value>,
    who: &str,
) -> Result<Value, LaunchError> {
    gateways::acquire(app, record, endpoint, who, &no_step)
        .await
        .map(|(info, _hold)| info)
}

fn register(app: &App, session_id: &str, record: &Map<String, Value>, got: &Value) {
    app.sessions.write().expect("not poisoned").insert(
        session_id.to_owned(),
        json!({"vpn": {
            "profile": record["id"], "endpoint": record["endpoints"][0]["id"], "key": got["key"],
            "spoke_public_key": got["spoke_public_key"], "spoke_address": got["spoke_address"],
        }}),
    );
}

/// Keys as the hubs make them, and the fixture's placeholders, as one mark.
fn masked(text: &str) -> String {
    static KEY: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"[A-Za-z0-9+/]{43}=|placeholder-(private|public|psk)-[0-9]+")
            .expect("a pattern")
    });
    KEY.replace_all(text, "<key>").into_owned()
}

fn mask(value: Value) -> Value {
    match value {
        Value::String(text) => Value::String(masked(&text)),
        Value::Array(items) => Value::Array(items.into_iter().map(mask).collect()),
        Value::Object(map) => Value::Object(
            map.into_iter()
                .map(|(name, value)| {
                    if name == "data"
                        && let Value::Object(files) = &value
                    {
                        let decoded: Map<String, Value> = files
                            .iter()
                            .map(|(file, content)| {
                                let text = base64::engine::general_purpose::STANDARD
                                    .decode(content.as_str().unwrap_or_default())
                                    .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
                                    .unwrap_or_default();
                                let mut text = masked(&text);
                                if file == "peers" || file == "psks" {
                                    // Sorted by public key, which is random: the lines in any order.
                                    let mut lines: Vec<&str> = text.lines().collect();
                                    lines.sort_unstable();
                                    text = lines.join("\n");
                                }
                                (file.clone(), json!(text))
                            })
                            .collect();
                        return (name, Value::Object(decoded));
                    }
                    if name == "target" {
                        let text = value.as_str().unwrap_or_default();
                        let (path, query) = text.split_once('?').unwrap_or((text, ""));
                        let pairs: Vec<Value> = url::form_urlencoded::parse(query.as_bytes())
                            .map(|(name, value)| json!([name, masked(&value)]))
                            .collect();
                        return (name, json!({"path": path, "query": pairs}));
                    }
                    (name, mask(value))
                })
                .collect(),
        ),
        other => other,
    }
}

#[tokio::test]
async fn a_hub_is_made_joined_listed_restored_and_left_as_python_does() {
    let recorded = crate::kubernetes::tests::fixture("hub");
    let stand = crate::kubernetes::tests::replaying(&recorded).await;
    let dir = tempfile::tempdir().expect("a directory");
    let app = hub_server(&stand, dir.path(), &[]);
    let mut record = wireguard();
    record["secret"]["template"] = json!(
        "[Interface]\nPrivateKey = placeholder-not-a-key\nAddress = 10.64.1.2/32\nDNS = 10.64.0.1\n"
    );
    keep(&app, &record);
    let first = acquire(&app, &record, &endpoint(&record, 0), SESSION)
        .await
        .expect("a spoke");
    register(&app, SESSION, &record, &first);
    let second = acquire(&app, &record, &endpoint(&record, 0), OTHER)
        .await
        .expect("a spoke");
    let mut tunnels = gateways::tunnels(&app, &record).await;
    for tunnel in &mut tunnels {
        tunnel["node"] = json!("sealskin");
    }
    let listed = recorded
        .iter()
        .find(|call| call["method"] == "TUNNELS")
        .expect("a line");
    assert_eq!(Value::Array(tunnels), listed["tunnels"]);
    gateways::reconcile(&app).await;
    // The recorded answers hold the Python server's spokes: each leaves under the key it had there.
    let publics: Vec<String> = recorded
        .iter()
        .filter(|call| call["method"] == "EXEC")
        .filter_map(|call| {
            let target = call["target"].as_str()?;
            let commands: Vec<String> =
                url::form_urlencoded::parse(target.split_once('?')?.1.as_bytes())
                    .filter(|(name, _)| name == "command")
                    .map(|(_, value)| value.into_owned())
                    .collect();
            (commands.len() == 4 && commands[1] == "peer").then(|| commands[2].clone())
        })
        .collect();
    let as_recorded = |got: &Value, public: &str| {
        let mut info = got.clone();
        info["spoke_public_key"] = json!(public);
        info
    };
    gateways::release(&app, &as_recorded(&second, &publics[1])).await;
    app.sessions.write().expect("not poisoned").remove(SESSION);
    gateways::release(&app, &as_recorded(&first, &publics[0])).await;
    assert_eq!(
        (
            first["spoke_address"].clone(),
            second["spoke_address"].clone()
        ),
        (json!("10.231.201.85"), json!("10.231.65.100"))
    );
    crate::kubernetes::tests::assert_sent(&stand, &recorded, mask);
}

/// A port of `test_vpn_kube.py`'s `HubApi`: the pods, Secrets, and Services of a namespace, and a
/// hub whose `peer` command answers or not.
struct HubState {
    pods: BTreeMap<String, Value>,
    secrets: BTreeMap<String, Value>,
    services: BTreeMap<String, Value>,
    pod_templates: BTreeMap<String, Value>,
    ready: bool,
    crash_looping: bool,
    log: String,
    log_requests: Vec<Vec<(String, String)>>,
    takes_psk: bool,
    executed: Vec<(String, Vec<String>)>,
}

impl Default for HubState {
    fn default() -> Self {
        Self {
            pods: BTreeMap::from([(
                "sealskin-0".to_owned(),
                crate::kubernetes::tests::fake::server_pod(),
            )]),
            secrets: BTreeMap::new(),
            services: BTreeMap::new(),
            pod_templates: BTreeMap::new(),
            ready: true,
            crash_looping: false,
            log: "[sealskin-vpn] traffic leaves as 1.2.3.4".into(),
            log_requests: Vec::new(),
            takes_psk: true,
            executed: Vec::new(),
        }
    }
}

fn not_found(text: &str) -> Answer {
    Answer::Json(404, json!({ "message": text }))
}

impl HubState {
    fn answer(&mut self, call: &Call) -> Answer {
        let (path, query) = call.target.split_once('?').unwrap_or((&call.target, ""));
        let params: Vec<(String, String)> = url::form_urlencoded::parse(query.as_bytes())
            .into_owned()
            .collect();
        if call.method == "EXEC" {
            let pod = path
                .split("/pods/")
                .nth(1)
                .unwrap_or_default()
                .split('/')
                .next()
                .unwrap_or_default();
            let command: Vec<String> = params
                .iter()
                .filter(|(name, _)| name == "command")
                .map(|(_, value)| value.clone())
                .collect();
            self.executed.push((pod.to_owned(), command.clone()));
            if command.len() >= 2
                && command[0] == ENTRYPOINT
                && command[1] == "peer"
                && !self.takes_psk
            {
                return Answer::Exec(
                    String::new(),
                    "exec: peer: not found".into(),
                    json!({"status": "Failure"}),
                );
            }
            return Answer::Exec(String::new(), String::new(), json!({"status": "Success"}));
        }
        if let Some((_, name)) = path.split_once("/podtemplates/") {
            return match self.pod_templates.get(name) {
                Some(template) => Answer::Json(200, template.clone()),
                None => not_found("not found"),
            };
        }
        let body = call.body.clone().unwrap_or_default();
        let (ready, crash_looping) = (self.ready, self.crash_looping);
        for resource in ["pods", "secrets", "services"] {
            let marker = format!("/{resource}");
            if !(path.ends_with(&marker) || path.contains(&format!("{marker}/"))) {
                continue;
            }
            let store = match resource {
                "pods" => &mut self.pods,
                "secrets" => &mut self.secrets,
                _ => &mut self.services,
            };
            if path.ends_with(&marker) && call.method == "POST" {
                let mut body = body;
                let name = body["metadata"]["name"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned();
                if resource == "pods" {
                    body["status"] = json!({"phase": "Running", "podIP": "10.244.1.9", "conditions": [{"type": "Ready", "status": if ready { "True" } else { "False" }}]});
                    if crash_looping {
                        body["status"]["containerStatuses"] = json!([{"name": "gateway", "restartCount": 2, "state": {"waiting": {"reason": "CrashLoopBackOff"}}}]);
                    }
                    body["metadata"]["creationTimestamp"] = json!("2026-10-14T00:00:00Z");
                }
                if resource == "services" {
                    body["spec"]["clusterIP"] = json!("10.96.0.50");
                }
                store.insert(name, body.clone());
                return Answer::Json(201, body);
            }
            if path.ends_with(&marker) && call.method == "GET" {
                let wanted = params
                    .iter()
                    .find(|(name, _)| name == "labelSelector")
                    .map(|(_, value)| value.clone())
                    .unwrap_or_default();
                let items: Vec<Value> = store
                    .values()
                    .filter(|object| {
                        wanted
                            .split(',')
                            .filter(|pair| pair.contains('='))
                            .all(|pair| {
                                let (name, value) = pair.split_once('=').unwrap_or_default();
                                object["metadata"]["labels"][name] == value
                            })
                    })
                    .cloned()
                    .collect();
                return Answer::Json(200, json!({"items": items}));
            }
            let name = path
                .split(&format!("{marker}/"))
                .nth(1)
                .unwrap_or_default()
                .split('/')
                .next()
                .unwrap_or_default()
                .to_owned();
            if path.ends_with("/log") {
                self.log_requests.push(params);
                return Answer::Text(200, self.log.clone());
            }
            if call.method == "DELETE" {
                return if store.remove(&name).is_some() {
                    Answer::Json(200, json!({"message": "gone"}))
                } else {
                    not_found("gone")
                };
            }
            let Some(object) = store.get_mut(&name) else {
                return not_found(&format!("{resource} {name} not found"));
            };
            if call.method == "PATCH" {
                let mut data = object["data"].as_object().cloned().unwrap_or_default();
                data.extend(body["data"].as_object().cloned().unwrap_or_default());
                object["data"] = Value::Object(data);
            }
            return Answer::Json(200, object.clone());
        }
        not_found(&format!("unexpected {} {path}", call.method))
    }
}

#[derive(Clone, Default)]
struct Hubs(Arc<Mutex<HubState>>);

impl Hubs {
    fn with<T>(&self, change: impl FnOnce(&mut HubState) -> T) -> T {
        change(&mut self.0.lock().expect("not poisoned"))
    }

    async fn stand(&self) -> Stand {
        let state = Arc::clone(&self.0);
        Stand::start(Arc::new(move |call: &Call| {
            state.lock().expect("not poisoned").answer(call)
        }))
        .await
    }
}

fn files(hubs: &Hubs, name: &str) -> BTreeMap<String, String> {
    hubs.with(|state| {
        state.secrets[name]["data"]
            .as_object()
            .into_iter()
            .flatten()
            .map(|(file, content)| {
                let bytes = base64::engine::general_purpose::STANDARD
                    .decode(content.as_str().unwrap_or_default())
                    .unwrap_or_default();
                (file.clone(), String::from_utf8_lossy(&bytes).into_owned())
            })
            .collect()
    })
}

fn key_of(record: &Map<String, Value>) -> String {
    crate::vpn::render::key_for(
        "p-wg",
        record["endpoints"][0]["id"].as_str().unwrap_or_default(),
    )
}

fn stdin_sent(stand: &Stand) -> Vec<String> {
    stand
        .calls()
        .into_iter()
        .filter_map(|(_, stdin)| stdin)
        .collect()
}

#[tokio::test]
async fn a_session_starts_the_hub_and_joins_it_as_a_spoke() {
    let (hubs, dir) = (Hubs::default(), tempfile::tempdir().expect("a directory"));
    let stand = hubs.stand().await;
    let app = hub_server(&stand, dir.path(), &[]);
    let record = wireguard();
    keep(&app, &record);
    let key = key_of(&record);
    let got = acquire(&app, &record, &endpoint(&record, 0), "session-a")
        .await
        .expect("a spoke");
    let name = format!("sealskin-vpn-sealskin-{key}");
    hubs.with(|state| {
        assert_eq!(
            state.pods.keys().collect::<Vec<_>>(),
            ["sealskin-0", name.as_str()]
        );
        assert!(state.secrets.contains_key(&name) && state.services.contains_key(&name));
        let pod = &state.pods[&name];
        let gateway = &pod["spec"]["containers"][0];
        assert_eq!(gateway["args"], json!(["hub"]));
        assert_eq!(
            gateway["securityContext"],
            json!({"capabilities": {"add": ["NET_ADMIN"]}})
        );
        assert_eq!(pod["metadata"]["ownerReferences"][0]["kind"], "Deployment");
        assert_eq!(
            pod["spec"]["volumes"][1]["hostPath"],
            json!({"path": "/dev/net/tun", "type": "CharDevice"})
        );
        assert_eq!(
            state.services[&name]["spec"]["selector"],
            json!({"sealskin.vpn": key, "app.kubernetes.io/instance": "sealskin"})
        );
    });
    let kept = files(&hubs, &name);
    assert!(kept["env"].contains("HUB_ADDRESS=10.231.0.1/16\nHUB_PORT=51820\nLOCAL_CIDRS=10.0.0.0/8,172.16.0.0/12,192.168.0.0/16\n"), "{}", kept["env"]);
    assert_eq!(kept["hub.pub"].trim(), got["spoke"]["HUB_PUBLIC_KEY"]);
    assert!(kept["wg0.conf"].contains("PrivateKey = cGVl"));
    assert_eq!(got["spoke"]["HUB_ENDPOINT"], "10.96.0.50:51820");
    assert_eq!(
        got["spoke"]["SPOKE_ADDRESS"],
        format!("{}/32", got["spoke_address"].as_str().unwrap_or_default())
    );
    let public = got["spoke_public_key"].as_str().unwrap_or_default();
    let address = got["spoke_address"].as_str().unwrap_or_default();
    assert_eq!(kept["peers"], format!("{public} {address}/32\n"));
    assert_eq!(
        kept["psks"],
        format!(
            "{public} {}\n",
            got["spoke"]["SPOKE_PRESHARED_KEY"]
                .as_str()
                .unwrap_or_default()
        )
    );
    let executed = hubs.with(|state| state.executed.clone());
    assert_eq!(
        executed,
        [
            (name.clone(), vec![ENTRYPOINT.to_owned(), "peer".into()]),
            (
                name.clone(),
                vec![
                    ENTRYPOINT.to_owned(),
                    "peer".into(),
                    public.to_owned(),
                    format!("{address}/32")
                ]
            ),
        ]
    );
    // A second session shares the hub and takes an address of its own.
    app.sessions.write().expect("not poisoned").insert(
        "s-a".into(),
        json!({"vpn": {"key": key, "spoke_public_key": public, "spoke_address": address}}),
    );
    let second = acquire(&app, &record, &endpoint(&record, 0), "session-b")
        .await
        .expect("a spoke");
    assert_eq!(hubs.with(|state| state.pods.len()), 2);
    assert_ne!(second["spoke_address"], got["spoke_address"]);
    assert_eq!(
        hubs.with(|state| state.executed.len()),
        3,
        "the hub's image is asked once whether it takes preshared keys"
    );
    let tunnels = gateways::tunnels(&app, &record).await;
    let seen: Vec<(Value, Value, Value)> = tunnels
        .iter()
        .map(|tunnel| {
            (
                tunnel["endpoint"].clone(),
                tunnel["sessions"].clone(),
                tunnel["state"].clone(),
            )
        })
        .collect();
    assert_eq!(seen, [(json!("e-1"), json!(1), json!("healthy"))]);
    // The last session gone takes the hub down; the first only its spoke.
    gateways::release(&app, &second).await;
    hubs.with(|state| {
        assert!(state.pods.contains_key(&name));
        let last = &state.executed.last().expect("a command").1;
        assert_eq!(
            last,
            &[
                "wg",
                "set",
                "hub0",
                "peer",
                second["spoke_public_key"].as_str().unwrap_or_default(),
                "remove"
            ]
        );
    });
    app.sessions.write().expect("not poisoned").remove("s-a");
    gateways::release(&app, &got).await;
    hubs.with(|state| {
        assert!(
            !state.pods.contains_key(&name)
                && !state.services.contains_key(&name)
                && !state.secrets.contains_key(&name)
        );
    });
}

#[tokio::test]
async fn a_hub_that_does_not_come_up_is_taken_down_with_its_last_words() {
    let (hubs, dir) = (Hubs::default(), tempfile::tempdir().expect("a directory"));
    hubs.with(|state| {
        state.ready = false;
        state.log = "[sealskin-vpn] cannot resolve vpn.example.com".into();
    });
    let stand = hubs.stand().await;
    let app = server_with(
        dir.path(),
        {
            let mut kube = stand.kube(dir.path());
            kube.waits.hub_ready = 0.0;
            kube
        },
        &[],
    );
    app.running
        .host
        .write()
        .expect("not poisoned")
        .instance_name = "sealskin".into();
    let record = wireguard();
    match acquire(&app, &record, &endpoint(&record, 0), "session-a").await {
        Err(LaunchError::Refused(status, detail)) => {
            assert_eq!(status.as_u16(), 502);
            assert!(
                detail.contains("cannot resolve vpn.example.com"),
                "{detail}"
            );
        }
        other => panic!("a refusal, not {other:?}"),
    }
    hubs.with(|state| {
        assert!(state.pods.len() == 1 && state.secrets.is_empty() && state.services.is_empty())
    });
}

#[tokio::test]
async fn a_crash_looping_hub_is_given_up_at_once_with_the_log_of_its_failed_run() {
    crate::logging::captured::start();
    let (hubs, dir) = (Hubs::default(), tempfile::tempdir().expect("a directory"));
    hubs.with(|state| {
        state.ready = false;
        state.crash_looping = true;
        state.log = "[sealskin-vpn] endpoint vpn.example.com is 192.0.2.7:51820/udp\nfopen: Permission denied\n[sealskin-vpn] failed with status 1 at line 181".into();
    });
    let stand = hubs.stand().await;
    // The deadline stands at its five minutes, with real waits between looks; only the crash loop ends it.
    let app = server_with(
        dir.path(),
        {
            let mut kube = stand.kube(dir.path());
            kube.waits.poll = std::time::Duration::from_secs(2);
            kube
        },
        &[],
    );
    app.running
        .host
        .write()
        .expect("not poisoned")
        .instance_name = "sealskin".into();
    let record = wireguard();
    let started = std::time::Instant::now();
    match acquire(&app, &record, &endpoint(&record, 0), "session-a").await {
        Err(LaunchError::Refused(status, detail)) => {
            assert_eq!(status.as_u16(), 502);
            assert!(
                detail.contains("failed with status 1 at line 181"),
                "{detail}"
            );
        }
        other => panic!("a refusal, not {other:?}"),
    }
    assert!(
        started.elapsed() < std::time::Duration::from_secs(2),
        "still waiting on a hub that crash-loops"
    );
    hubs.with(|state| {
        let first: Vec<(&str, &str)> = state.log_requests[0]
            .iter()
            .map(|(name, value)| (name.as_str(), value.as_str()))
            .collect();
        assert_eq!(
            first,
            [
                ("container", "gateway"),
                ("tailLines", "20"),
                ("previous", "true")
            ]
        );
        assert!(state.pods.len() == 1 && state.secrets.is_empty());
    });
    assert!(!crate::logging::captured::containing("fopen: Permission denied").is_empty());
}

#[tokio::test]
async fn the_cap_counts_hubs_across_the_deployment() {
    let (hubs, dir) = (Hubs::default(), tempfile::tempdir().expect("a directory"));
    let stand = hubs.stand().await;
    let app = hub_server(&stand, dir.path(), &[]);
    let record = json!({
        "id": "p-nord", "name": "Nord", "kind": "openvpn", "max_tunnels": 1,
        "secret": {"template": "client\ndev tun\nauth-user-pass\n", "username": "u", "password": "p"},
        "endpoints": [
            {"id": "e-tcp", "label": "us1 TCP", "host": "us1.example.com", "port": 443, "proto": "tcp"},
            {"id": "e-udp", "label": "us1 UDP", "host": "us1.example.com", "port": 1194, "proto": "udp"},
        ],
    });
    let record = record.as_object().cloned().unwrap_or_default();
    keep(&app, &record);
    acquire(&app, &record, &endpoint(&record, 0), "session-a")
        .await
        .expect("a spoke");
    match acquire(&app, &record, &endpoint(&record, 1), "session-b").await {
        Err(LaunchError::Refused(status, detail)) => {
            assert_eq!(status.as_u16(), 409);
            assert!(detail.contains("1 of its 1 connections"), "{detail}");
        }
        other => panic!("a refusal, not {other:?}"),
    }
}

#[tokio::test]
async fn another_servers_hub_under_the_name_is_refused_and_left_alone() {
    let (hubs, dir) = (Hubs::default(), tempfile::tempdir().expect("a directory"));
    let stand = hubs.stand().await;
    let app = hub_server(&stand, dir.path(), &[]);
    let record = wireguard();
    let key = key_of(&record);
    let name = format!("sealskin-vpn-sealskin-{key}");
    hubs.with(|state| {
        state.pods.insert(
            name.clone(),
            json!({"metadata": {"name": name, "labels": {"sealskin.vpn": key, "app.kubernetes.io/instance": "other"}}, "status": {"phase": "Failed"}}),
        );
    });
    match acquire(&app, &record, &endpoint(&record, 0), "session-a").await {
        Err(LaunchError::Refused(status, detail)) => {
            assert_eq!(status.as_u16(), 409);
            assert!(detail.contains("not this server's"), "{detail}");
        }
        other => panic!("a refusal, not {other:?}"),
    }
    hubs.with(|state| assert!(state.pods.contains_key(&name) && state.secrets.is_empty()));
    gateways::release(&app, &json!({"key": key})).await;
    hubs.with(|state| assert!(state.pods.contains_key(&name)));
}

#[tokio::test]
async fn a_failed_hub_pod_comes_back_over_its_secret() {
    let (hubs, dir) = (Hubs::default(), tempfile::tempdir().expect("a directory"));
    let stand = hubs.stand().await;
    let app = hub_server(&stand, dir.path(), &[]);
    let record = wireguard();
    keep(&app, &record);
    let key = key_of(&record);
    let name = format!("sealskin-vpn-sealskin-{key}");
    let got = acquire(&app, &record, &endpoint(&record, 0), "session-a")
        .await
        .expect("a spoke");
    register(&app, "s-a", &record, &got);
    let secret_before = hubs.with(|state| state.secrets[&name]["data"].clone());
    let service_before = hubs.with(|state| state.services[&name].clone());
    // Evicted: reconcile creates the pod again without waiting, the Secret and Service as they were.
    hubs.with(|state| {
        state.pods.get_mut(&name).expect("the hub")["status"]["phase"] = json!("Failed")
    });
    gateways::reconcile(&app).await;
    hubs.with(|state| {
        assert_eq!(state.pods[&name]["status"]["phase"], "Running");
        assert_eq!(state.secrets[&name]["data"], secret_before);
        assert_eq!(state.services[&name], service_before);
    });
    // Gone altogether: the same, as long as a session leaves through it.
    hubs.with(|state| state.pods.remove(&name));
    gateways::reconcile(&app).await;
    hubs.with(|state| {
        assert!(state.pods.contains_key(&name) && state.secrets[&name]["data"] == secret_before)
    });
    // A launch on a failed hub brings it back the same way, and the new spoke joins the old one.
    hubs.with(|state| {
        state.pods.get_mut(&name).expect("the hub")["status"]["phase"] = json!("Failed")
    });
    let second = acquire(&app, &record, &endpoint(&record, 0), "session-b")
        .await
        .expect("a spoke");
    assert_eq!(
        hubs.with(|state| state.pods[&name]["status"]["phase"].clone()),
        "Running"
    );
    assert_eq!(
        second["spoke"]["HUB_PUBLIC_KEY"],
        got["spoke"]["HUB_PUBLIC_KEY"]
    );
    let kept = files(&hubs, &name);
    let (first_public, second_public) = (
        got["spoke_public_key"].as_str().unwrap_or_default(),
        second["spoke_public_key"].as_str().unwrap_or_default(),
    );
    assert!(kept["peers"].contains(first_public) && kept["peers"].contains(second_public));
    assert_eq!(
        hubs.with(|state| state.secrets[&name]["data"]["hub.key"].clone()),
        secret_before["hub.key"]
    );
    // The hub that starts again from the Secret holds each spoke's own preshared key, as the spoke does.
    let psks: BTreeMap<&str, &str> = kept["psks"]
        .lines()
        .filter_map(|line| line.split_once(' '))
        .collect();
    assert_eq!(
        psks,
        BTreeMap::from([
            (
                first_public,
                got["spoke"]["SPOKE_PRESHARED_KEY"]
                    .as_str()
                    .unwrap_or_default()
            ),
            (
                second_public,
                second["spoke"]["SPOKE_PRESHARED_KEY"]
                    .as_str()
                    .unwrap_or_default()
            ),
        ])
    );
    // With the profile gone, reconcile leaves what is there.
    app.vpn.write().clear();
    hubs.with(|state| {
        state.pods.get_mut(&name).expect("the hub")["status"]["phase"] = json!("Failed")
    });
    gateways::reconcile(&app).await;
    hubs.with(|state| {
        assert!(
            state.pods[&name]["status"]["phase"] == "Failed" && state.secrets.contains_key(&name)
        )
    });
}

#[tokio::test]
async fn the_hub_pod_takes_its_placement_from_the_session_template() {
    let (hubs, dir) = (Hubs::default(), tempfile::tempdir().expect("a directory"));
    hubs.with(|state| {
        state.pod_templates.insert(
            "sealskin-session".into(),
            json!({"template": {"spec": {
                "imagePullSecrets": [{"name": "registry"}],
                "tolerations": [{"key": "vpn", "operator": "Exists"}],
                "nodeSelector": {"egress": "true"},
                "runtimeClassName": "kata",
                "containers": [{"name": "app", "image": "x"}],
            }}}),
        );
    });
    let stand = hubs.stand().await;
    let app = hub_server(&stand, dir.path(), &[]);
    let record = wireguard();
    acquire(&app, &record, &endpoint(&record, 0), "session-a")
        .await
        .expect("a spoke");
    let pod = hubs
        .with(|state| state.pods[&format!("sealskin-vpn-sealskin-{}", key_of(&record))].clone());
    assert_eq!(
        pod["spec"]["imagePullSecrets"],
        json!([{"name": "registry"}])
    );
    assert_eq!(
        pod["spec"]["tolerations"],
        json!([{"key": "vpn", "operator": "Exists"}])
    );
    assert_eq!(pod["spec"]["nodeSelector"], json!({"egress": "true"}));
    assert!(pod["spec"].get("runtimeClassName").is_none());
    assert_eq!(pod["spec"]["containers"].as_array().map(Vec::len), Some(1));
}

#[tokio::test]
async fn the_hub_pod_takes_the_session_overlays_placement_too() {
    let (hubs, dir) = (Hubs::default(), tempfile::tempdir().expect("a directory"));
    let stand = hubs.stand().await;
    let app = hub_server(&stand, dir.path(), &[]);
    set(
        &app,
        &[(
            "kubernetes_session_overlay",
            "spec: {nodeSelector: {egress: 'true'}, tolerations: [{key: vpn, operator: Exists}]}",
        )],
    );
    let record = wireguard();
    acquire(&app, &record, &endpoint(&record, 0), "session-a")
        .await
        .expect("a spoke");
    let pod = hubs
        .with(|state| state.pods[&format!("sealskin-vpn-sealskin-{}", key_of(&record))].clone());
    assert_eq!(pod["spec"]["nodeSelector"], json!({"egress": "true"}));
    assert_eq!(
        pod["spec"]["tolerations"],
        json!([{"key": "vpn", "operator": "Exists"}])
    );
}

#[tokio::test]
async fn the_session_pod_gets_the_spoke_sidecar_and_resolves_at_the_hub() {
    let spoke = json!({
        "SPOKE_PRIVATE_KEY": "k", "SPOKE_ADDRESS": "10.231.4.5/32", "HUB_PUBLIC_KEY": "h", "HUB_ENDPOINT": "10.96.0.50:51820",
        "HUB_ADDRESS": "10.231.0.1", "LOCAL_CIDRS": "10.0.0.0/8", "SPOKE_PRESHARED_KEY": "p",
    });
    let vpn = json!({"key": "k", "spoke": spoke});
    let config = json!({"image": "lscr.io/linuxserver/firefox:latest", "port": 3000, "docker_overrides": {}});
    let seen = crate::kubernetes::Seen::default();
    let manifest = |vpn: Option<&Value>| {
        crate::kubernetes::pods::pod_manifest(&crate::kubernetes::pods::Plan {
            session_id: "sess",
            config: &config,
            image: "lscr.io/linuxserver/firefox:latest",
            env: &Map::new(),
            volumes: &Map::new(),
            gpu: None,
            template: None,
            vpn,
            seen: &seen,
            instance_name: "sealskin",
            vpn_image: "ghcr.io/selkies-project/sealskin-vpn:latest",
        })
        .expect("a pod")
    };
    let pod = manifest(Some(&vpn));
    let sidecar = &pod["spec"]["initContainers"][0];
    assert_eq!(
        pod["spec"]["initContainers"].as_array().map(Vec::len),
        Some(1)
    );
    assert_eq!(
        (
            sidecar["name"].clone(),
            sidecar["image"].clone(),
            sidecar["args"].clone()
        ),
        (
            json!("vpn"),
            json!("ghcr.io/selkies-project/sealskin-vpn:latest"),
            json!(["spoke"])
        )
    );
    assert_eq!(sidecar["restartPolicy"], "Always");
    assert_eq!(
        sidecar["securityContext"],
        json!({"capabilities": {"add": ["NET_ADMIN"]}})
    );
    let plain: Map<String, Value> = sidecar["env"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|item| item.get("value").is_some())
        .map(|item| {
            (
                item["name"].as_str().unwrap_or_default().to_owned(),
                item["value"].clone(),
            )
        })
        .collect();
    let mut expected = spoke.as_object().cloned().unwrap_or_default();
    expected.shift_remove("SPOKE_PRIVATE_KEY");
    expected.shift_remove("SPOKE_PRESHARED_KEY");
    assert_eq!(plain, expected);
    for secret in ["SPOKE_PRIVATE_KEY", "SPOKE_PRESHARED_KEY"] {
        let entries: Vec<&Value> = sidecar["env"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|item| item["name"] == secret)
            .collect();
        assert_eq!(
            entries,
            [
                &json!({"name": secret, "valueFrom": {"secretKeyRef": {"name": "sealskin-spoke-sess", "key": secret}}})
            ]
        );
    }
    assert_eq!(
        sidecar["startupProbe"]["exec"]["command"],
        json!([ENTRYPOINT, "health"])
    );
    assert_eq!(
        (
            pod["spec"]["dnsPolicy"].clone(),
            pod["spec"]["dnsConfig"].clone()
        ),
        (json!("None"), json!({"nameservers": ["10.231.0.1"]}))
    );
    assert_eq!(pod["spec"]["containers"][0]["name"], "app");
    assert!(
        pod["spec"]["containers"][0]
            .get("securityContext")
            .is_none()
    );
    let plain = manifest(None);
    assert!(
        plain["spec"].get("initContainers").is_none() && plain["spec"].get("dnsPolicy").is_none()
    );
}

#[tokio::test]
async fn a_new_spoke_and_its_hub_hold_one_preshared_key_of_its_own_off_every_command_line() {
    let (hubs, dir) = (Hubs::default(), tempfile::tempdir().expect("a directory"));
    let stand = hubs.stand().await;
    let app = hub_server(&stand, dir.path(), &[]);
    let record = wireguard();
    let name = format!("sealskin-vpn-sealskin-{}", key_of(&record));
    let first = acquire(&app, &record, &endpoint(&record, 0), "session-a")
        .await
        .expect("a spoke");
    let second = acquire(&app, &record, &endpoint(&record, 0), "session-b")
        .await
        .expect("a spoke");
    let keys = [
        first["spoke"]["SPOKE_PRESHARED_KEY"]
            .as_str()
            .unwrap_or_default(),
        second["spoke"]["SPOKE_PRESHARED_KEY"]
            .as_str()
            .unwrap_or_default(),
    ];
    assert!(keys.iter().all(|psk| {
        base64::engine::general_purpose::STANDARD
            .decode(psk)
            .map(|bytes| bytes.len())
            == Ok(32)
    }));
    assert_ne!(keys[0], keys[1]);
    // The hub was handed each key on the exec's stdin, never in its command, which the API's URL carries.
    assert_eq!(
        stdin_sent(&stand),
        [format!("{}\n", keys[0]), format!("{}\n", keys[1])]
    );
    assert!(
        !stand
            .calls()
            .iter()
            .any(|(call, _)| keys.iter().any(|psk| call.target.contains(psk)
                || call.target.contains(
                    &url::form_urlencoded::byte_serialize(psk.as_bytes()).collect::<String>()
                )))
    );
    let mut pairs = [
        (
            first["spoke_public_key"].as_str().unwrap_or_default(),
            keys[0],
        ),
        (
            second["spoke_public_key"].as_str().unwrap_or_default(),
            keys[1],
        ),
    ];
    pairs.sort_unstable();
    assert_eq!(
        files(&hubs, &name)["psks"],
        pairs
            .iter()
            .map(|(public, psk)| format!("{public} {psk}\n"))
            .collect::<String>()
    );
    // A spoke that leaves takes its key off the hub's Secret with it.
    register(&app, "s-a", &record, &first);
    gateways::release(&app, &second).await;
    assert_eq!(
        files(&hubs, &name)["psks"],
        format!(
            "{} {}\n",
            first["spoke_public_key"].as_str().unwrap_or_default(),
            keys[0]
        )
    );
}

#[tokio::test]
async fn a_hub_of_an_earlier_image_has_spokes_without_keys_on_either_end() {
    let (hubs, dir) = (Hubs::default(), tempfile::tempdir().expect("a directory"));
    hubs.with(|state| state.takes_psk = false);
    let stand = hubs.stand().await;
    let app = hub_server(&stand, dir.path(), &[]);
    let record = wireguard();
    let name = format!("sealskin-vpn-sealskin-{}", key_of(&record));
    let got = acquire(&app, &record, &endpoint(&record, 0), "session-a")
        .await
        .expect("a spoke");
    assert!(got["spoke"].get("SPOKE_PRESHARED_KEY").is_none() && stdin_sent(&stand).is_empty());
    let public = got["spoke_public_key"].as_str().unwrap_or_default();
    let allowed = format!("{}/32", got["spoke_address"].as_str().unwrap_or_default());
    assert_eq!(
        hubs.with(|state| state.executed.last().cloned()),
        Some((
            name.clone(),
            ["wg", "set", "hub0", "peer", public, "allowed-ips", &allowed]
                .map(str::to_owned)
                .to_vec()
        ))
    );
    assert_eq!(files(&hubs, &name)["psks"], "");
    // A no is not kept: once the hub's `peer` answers, the next spoke gets a key on both ends.
    register(&app, "s-a", &record, &got);
    hubs.with(|state| state.takes_psk = true);
    let second = acquire(&app, &record, &endpoint(&record, 0), "session-b")
        .await
        .expect("a spoke");
    let psk = second["spoke"]["SPOKE_PRESHARED_KEY"]
        .as_str()
        .unwrap_or_default();
    assert_eq!(stdin_sent(&stand), [format!("{psk}\n")]);
    assert_eq!(
        files(&hubs, &name)["psks"],
        format!(
            "{} {psk}\n",
            second["spoke_public_key"].as_str().unwrap_or_default()
        )
    );
}

#[tokio::test]
async fn a_spoke_an_earlier_server_started_keeps_no_key_beside_new_spokes_with_theirs() {
    let (hubs, dir) = (Hubs::default(), tempfile::tempdir().expect("a directory"));
    let stand = hubs.stand().await;
    let app = hub_server(&stand, dir.path(), &[]);
    let record = wireguard();
    let name = format!("sealskin-vpn-sealskin-{}", key_of(&record));
    acquire(&app, &record, &endpoint(&record, 0), "session-a")
        .await
        .expect("a spoke");
    // The hub's Secret as an earlier server left it: a spoke in `peers` and no `psks` at all.
    let (_, old_public) = crate::vpn::kube::keypair().expect("a key pair");
    hubs.with(|state| {
        let data = state.secrets.get_mut(&name).expect("the Secret")["data"]
            .as_object_mut()
            .expect("a map");
        data.shift_remove("psks");
        data.insert(
            "peers".into(),
            json!(
                base64::engine::general_purpose::STANDARD
                    .encode(format!("{old_public} 10.231.9.9/32\n"))
            ),
        );
    });
    let new = acquire(&app, &record, &endpoint(&record, 0), "session-b")
        .await
        .expect("a spoke");
    let kept = files(&hubs, &name);
    assert!(
        kept["peers"].contains(&format!("{old_public} 10.231.9.9/32\n"))
            && !kept["psks"].contains(&old_public)
    );
    assert_eq!(
        kept["psks"],
        format!(
            "{} {}\n",
            new["spoke_public_key"].as_str().unwrap_or_default(),
            new["spoke"]["SPOKE_PRESHARED_KEY"]
                .as_str()
                .unwrap_or_default()
        )
    );
}

/// The kind cluster `vpn/tests/kind.sh` makes, from its `SEALSKIN_KIND_*` settings: the API
/// server, its CA and the service account's token (files), the namespace, the image under test
/// and the previous release's, the OpenVPN server's config and its password (files), the
/// cluster's networks for `vpn_local_cidrs`, and the address the server answers on in its tunnel.
/// None without them, failing instead where `SEALSKIN_KIND_TESTS=required`.
fn kind_cluster() -> Option<BTreeMap<&'static str, String>> {
    let names = [
        "API",
        "CA",
        "TOKEN",
        "NAMESPACE",
        "IMAGE",
        "PREVIOUS_IMAGE",
        "PROFILE",
        "PASSWORD",
        "LOCAL_CIDRS",
        "SERVER_TUN_IP",
    ];
    let found: BTreeMap<&str, String> = names
        .iter()
        .filter_map(|name| {
            std::env::var(format!("SEALSKIN_KIND_{name}"))
                .ok()
                .filter(|value| !value.is_empty())
                .map(|value| (*name, value))
        })
        .collect();
    if found.len() == names.len() {
        return Some(found);
    }
    assert!(
        std::env::var("SEALSKIN_KIND_TESTS").as_deref() != Ok("required"),
        "no kind cluster"
    );
    eprintln!("skipped: no kind cluster; vpn/tests/kind.sh makes one and runs these");
    None
}

/// A server on the kind cluster, signed in with the service account's token, as instance `kind`.
fn kind_server(kind: &BTreeMap<&str, String>, dir: &Path, image: &str) -> Arc<App> {
    use rustls_pki_types::pem::PemObject as _;
    let mut roots = rustls::RootCertStore::empty();
    for cert in rustls_pki_types::CertificateDer::pem_file_iter(&kind["CA"]).expect("the CA") {
        roots.add(cert.expect("a certificate")).expect("added");
    }
    let kube = crate::kubernetes::Kube::new(
        &kind["API"],
        &kind["NAMESPACE"],
        roots,
        Path::new(&kind["TOKEN"]),
    );
    let app = server_with(
        dir,
        kube,
        &[
            ("vpn_image", image),
            ("vpn_local_cidrs", &kind["LOCAL_CIDRS"]),
        ],
    );
    app.running
        .host
        .write()
        .expect("not poisoned")
        .instance_name = "kind".into();
    app
}

/// The OpenVPN server's config imported as an administrator does, a profile of its own per call.
fn kind_profile(kind: &BTreeMap<&str, String>, app: &App, name: &str) -> Map<String, Value> {
    let data = std::fs::read(&kind["PROFILE"]).expect("the profile");
    let password = std::fs::read_to_string(&kind["PASSWORD"]).expect("the password");
    let asked = crate::vpn::Import {
        name: name.into(),
        username: "sealskin".into(),
        password: password.trim().into(),
        ..crate::vpn::Import::default()
    };
    let mut kept = Map::new();
    let record = crate::vpn::import_profiles(&mut kept, &asked, "provider.ovpn", &data, "")
        .expect("imported")
        .remove(0);
    keep(app, &record);
    record
}

async fn until<F: std::future::Future<Output = bool>>(
    seconds: u64,
    what: &str,
    check: impl Fn() -> F,
) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(seconds);
    while !check().await {
        assert!(
            std::time::Instant::now() < deadline,
            "not {what} in {seconds} s"
        );
        tokio::time::sleep(std::time::Duration::from_secs(2)).await;
    }
}

async fn pod_ready(kube: &crate::kubernetes::Kube, name: &str) -> bool {
    kube.get("pods", name)
        .await
        .ok()
        .flatten()
        .is_some_and(|pod| {
            pod["status"]["conditions"]
                .as_array()
                .is_some_and(|conditions| {
                    conditions.iter().any(|condition| {
                        condition["type"] == "Ready" && condition["status"] == "True"
                    })
                })
        })
}

/// A session's pod with the spoke sidecar and its Secret, as a launch makes them, its own
/// container idling.
async fn kind_session(
    app: &App,
    kube: &crate::kubernetes::Kube,
    session_id: &str,
    got: &Value,
) -> String {
    let image = app.settings.vpn_image.clone();
    let config = json!({"image": image, "port": 8080});
    let seen = kube.seen();
    let mut pod = crate::kubernetes::pods::pod_manifest(&crate::kubernetes::pods::Plan {
        session_id,
        config: &config,
        image: &image,
        env: &Map::new(),
        volumes: &Map::new(),
        gpu: None,
        template: None,
        vpn: Some(got),
        seen: &seen,
        instance_name: "kind",
        vpn_image: &image,
    })
    .expect("a pod");
    pod["spec"]["containers"][0]["args"] = json!(["sleep", "3600"]);
    let secret = pod["spec"]["initContainers"][0]["env"]
        .as_array()
        .and_then(|env| {
            env.iter()
                .find_map(|entry| entry["valueFrom"]["secretKeyRef"]["name"].as_str())
        })
        .expect("the spoke's Secret")
        .to_owned();
    let data: Map<String, Value> = ["SPOKE_PRIVATE_KEY", "SPOKE_PRESHARED_KEY"]
        .iter()
        .filter_map(|name| {
            got["spoke"][*name].as_str().map(|value| {
                (
                    (*name).to_owned(),
                    json!(base64::engine::general_purpose::STANDARD.encode(value)),
                )
            })
        })
        .collect();
    let body =
        json!({"apiVersion": "v1", "kind": "Secret", "metadata": {"name": secret}, "data": data});
    kube.request(
        axum::http::Method::POST,
        &kube.path("secrets", "", ""),
        &[],
        Some((&body, "application/json")),
    )
    .await
    .expect("the spoke's Secret");
    let made = kube
        .request(
            axum::http::Method::POST,
            &kube.path("pods", "", ""),
            &[],
            Some((&pod, "application/json")),
        )
        .await
        .expect("the session's pod");
    let name = made["metadata"]["name"]
        .as_str()
        .expect("a name")
        .to_owned();
    until(180, &format!("the session pod {name} ready"), || {
        pod_ready(kube, &name)
    })
    .await;
    name
}

/// Whether an interface holds a preshared key for a peer, and whether it had a handshake with it.
async fn wg_peer(
    kube: &crate::kubernetes::Kube,
    pod: &str,
    container: &str,
    interface: &str,
    peer: &str,
) -> (bool, bool) {
    let shown = kube
        .exec(pod, container, &["wg", "show", interface], None)
        .await
        .expect("wg show");
    let (mut current, mut key, mut handshake) = ("", false, false);
    for line in shown.lines().map(str::trim) {
        if let Some(named) = line.strip_prefix("peer: ") {
            current = named;
        } else if current == peer && line == "preshared key: (hidden)" {
            key = true;
        } else if current == peer && line.starts_with("latest handshake: ") {
            handshake = true;
        }
    }
    (key, handshake)
}

async fn reaches_the_server(
    kind: &BTreeMap<&str, String>,
    kube: &crate::kubernetes::Kube,
    pod: &str,
) -> bool {
    kube.exec(
        pod,
        "app",
        &["ping", "-c", "2", "-W", "3", &kind["SERVER_TUN_IP"]],
        None,
    )
    .await
    .is_ok()
}

#[tokio::test]
async fn a_spoke_and_its_hub_hold_its_key_and_a_hub_reconcile_starts_again_takes_it_back() {
    let Some(kind) = kind_cluster() else {
        return;
    };
    let dir = tempfile::tempdir().expect("a directory");
    let app = kind_server(&kind, dir.path(), &kind["IMAGE"]);
    let kube = crate::kubernetes::kube(&app).expect("a client");
    let record = kind_profile(&kind, &app, "current");
    let got = acquire(&app, &record, &endpoint(&record, 0), "kind-current")
        .await
        .expect("a hub");
    let hub = crate::vpn::kube::hub_name("kind", got["key"].as_str().expect("a key"));
    assert!(
        got["spoke"]["SPOKE_PRESHARED_KEY"]
            .as_str()
            .is_some_and(|key| !key.is_empty()),
        "the hub of the image under test takes a preshared key"
    );
    let pod = kind_session(&app, kube, "kind-current", &got).await;
    let spoke_public = got["spoke_public_key"].as_str().expect("a key");
    let hub_public = got["spoke"]["HUB_PUBLIC_KEY"].as_str().expect("a key");
    assert!(reaches_the_server(&kind, kube, &pod).await);
    assert_eq!(
        wg_peer(kube, &hub, "gateway", "hub0", spoke_public).await,
        (true, true)
    );
    assert_eq!(
        wg_peer(kube, &pod, "vpn", "wg0", hub_public).await,
        (true, true)
    );
    // The hub's pod goes; the session that leaves through it has reconcile start it again over its Secret.
    register(&app, "kind-current", &record, &got);
    let uid =
        |pod: Option<Value>| pod.and_then(|pod| pod["metadata"]["uid"].as_str().map(str::to_owned));
    let before = uid(kube.get("pods", &hub).await.expect("the hub"));
    kube.request(
        axum::http::Method::DELETE,
        &kube.path("pods", &hub, ""),
        &[("gracePeriodSeconds", "0")],
        None,
    )
    .await
    .expect("deleted");
    gateways::reconcile(&app).await;
    until(300, "the hub started again and ready", || async {
        let now = uid(kube.get("pods", &hub).await.ok().flatten());
        now.is_some() && now != before && pod_ready(kube, &hub).await
    })
    .await;
    until(
        120,
        "the session reaching the server through the hub again",
        || reaches_the_server(&kind, kube, &pod),
    )
    .await;
    assert_eq!(
        wg_peer(kube, &hub, "gateway", "hub0", spoke_public).await,
        (true, true)
    );
    assert_eq!(
        wg_peer(kube, &pod, "vpn", "wg0", hub_public).await,
        (true, true)
    );
}

#[tokio::test]
async fn a_hub_of_the_previous_image_gives_its_spoke_no_key_and_carries_it_all_the_same() {
    let Some(kind) = kind_cluster() else {
        return;
    };
    let dir = tempfile::tempdir().expect("a directory");
    let app = kind_server(&kind, dir.path(), &kind["PREVIOUS_IMAGE"]);
    let kube = crate::kubernetes::kube(&app).expect("a client");
    let record = kind_profile(&kind, &app, "previous");
    let got = acquire(&app, &record, &endpoint(&record, 0), "kind-previous")
        .await
        .expect("a hub");
    let hub = crate::vpn::kube::hub_name("kind", got["key"].as_str().expect("a key"));
    let found = kube
        .get("pods", &hub)
        .await
        .expect("read")
        .expect("the hub");
    assert_eq!(
        found["spec"]["containers"][0]["image"],
        json!(kind["PREVIOUS_IMAGE"])
    );
    assert!(got["spoke"].get("SPOKE_PRESHARED_KEY").is_none());
    // The server has moved on to the image under test, which the session's spoke is of.
    set(&app, &[("vpn_image", &kind["IMAGE"])]);
    let pod = kind_session(&app, kube, "kind-previous", &got).await;
    assert!(reaches_the_server(&kind, kube, &pod).await);
    let spoke_public = got["spoke_public_key"].as_str().expect("a key");
    let hub_public = got["spoke"]["HUB_PUBLIC_KEY"].as_str().expect("a key");
    assert_eq!(
        wg_peer(kube, &hub, "gateway", "hub0", spoke_public).await,
        (false, true)
    );
    assert_eq!(
        wg_peer(kube, &pod, "vpn", "wg0", hub_public).await,
        (false, true)
    );
}
