// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A port of `test_kubernetes_provider.py`'s `FakeApi`: the REST calls the provider makes,
//! answered from what a test sets, the pods it creates and deletes kept.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};

use super::{Answer, Call, Handler};

/// The server's own pod: a Deployment's, its config on a `ReadWriteOnce` claim and its storage on
/// a `ReadWriteMany` one under `data`.
pub(crate) fn server_pod() -> Value {
    json!({
        "metadata": {
            "name": "sealskin-0",
            "uid": "pod-uid",
            "labels": {"app.kubernetes.io/name": "sealskin", "pod-template-hash": "5d4f"},
            "ownerReferences": [
                {"apiVersion": "apps/v1", "kind": "ReplicaSet", "name": "sealskin-5d4f", "uid": "rs-uid", "controller": true}
            ],
        },
        "spec": {
            "nodeName": "node-a",
            "containers": [{
                "name": "sealskin",
                "volumeMounts": [
                    {"name": "config", "mountPath": "/config"},
                    {"name": "storage", "mountPath": "/storage/", "subPath": "data"},
                    {"name": "token", "mountPath": "/var/run/secrets/kubernetes.io/serviceaccount"},
                ],
            }],
            "volumes": [
                {"name": "config", "persistentVolumeClaim": {"claimName": "config"}},
                {"name": "storage", "persistentVolumeClaim": {"claimName": "storage"}},
                {"name": "token", "projected": {"sources": []}},
            ],
        },
    })
}

/// What the stand-in holds and answers.
pub(crate) struct State {
    pub pods: BTreeMap<String, Value>,
    pub posted: Vec<Value>,
    pub deleted: Vec<String>,
    pub pvc_modes: BTreeMap<String, Value>,
    pub nodes: Vec<Value>,
    pub quotas: Vec<Value>,
    pub nodes_forbidden: bool,
    pub device_classes: Option<Vec<Value>>,
    pub reject_runtime_class: bool,
    pub refuse_pods: bool,
    pub pod_status: Value,
    /// The limits a LimitRange gives a container that sets none of its own.
    pub default_limits: Value,
    pub pod_templates: BTreeMap<String, Value>,
    pub pod_templates_failure: Option<u16>,
    pub pod_templates_unanswered: bool,
    pub secrets: BTreeMap<String, Value>,
    pub events: Vec<Value>,
    pub log: String,
}

impl Default for State {
    fn default() -> Self {
        Self {
            pods: BTreeMap::from([("sealskin-0".to_owned(), server_pod())]),
            posted: Vec::new(),
            deleted: Vec::new(),
            pvc_modes: BTreeMap::from([
                ("config".to_owned(), json!(["ReadWriteOnce"])),
                ("storage".to_owned(), json!(["ReadWriteMany"])),
            ]),
            nodes: Vec::new(),
            quotas: Vec::new(),
            nodes_forbidden: false,
            device_classes: None,
            reject_runtime_class: false,
            refuse_pods: false,
            pod_status: json!({"phase": "Running", "podIP": "fd00::5"}),
            default_limits: json!({}),
            pod_templates: BTreeMap::new(),
            pod_templates_failure: None,
            pod_templates_unanswered: false,
            secrets: BTreeMap::new(),
            events: Vec::new(),
            log: String::new(),
        }
    }
}

fn message(status: u16, text: &str) -> Answer {
    Answer::Json(status, json!({ "message": text }))
}

fn last_segment(path: &str) -> String {
    path.rsplit('/').next().unwrap_or_default().to_owned()
}

/// The pairs of a query's `labelSelector`, decoded.
fn selector(target: &str) -> Option<String> {
    let query = target.split_once('?')?.1;
    url::form_urlencoded::parse(query.as_bytes())
        .find(|(name, _)| name == "labelSelector")
        .map(|(_, value)| value.into_owned())
}

fn labelled(object: &Value, wanted: &str) -> bool {
    wanted
        .split(',')
        .filter(|pair| !pair.is_empty())
        .all(|pair| {
            let (name, value) = pair.split_once('=').unwrap_or((pair, ""));
            object["metadata"]["labels"][name] == value
        })
}

impl State {
    fn answer(&mut self, call: &Call) -> Answer {
        let path = call.target.split('?').next().unwrap_or_default().to_owned();
        let method = call.method.as_str();
        if path == "/api/v1/nodes" {
            if self.nodes_forbidden {
                return message(403, "nodes is forbidden");
            }
            return Answer::Json(200, json!({ "items": self.nodes }));
        }
        if path.ends_with("/podtemplates") {
            if self.pod_templates_unanswered {
                return Answer::Silence;
            }
            if let Some(status) = self.pod_templates_failure {
                return message(status, "podtemplates failed");
            }
            let wanted = selector(&call.target).unwrap_or_default();
            let items: Vec<Value> = self
                .pod_templates
                .iter()
                .map(|(name, template)| {
                    let mut item = template.clone();
                    item["metadata"]["name"] = json!(name);
                    item
                })
                .filter(|item| {
                    item["metadata"]["labels"]
                        .as_object()
                        .is_some_and(|labels| labels.contains_key(&wanted))
                })
                .collect();
            return Answer::Json(200, json!({ "items": items }));
        }
        if path == "/apis/resource.k8s.io/v1/deviceclasses" {
            return match &self.device_classes {
                Some(classes) => Answer::Json(200, json!({ "items": classes })),
                None => message(404, "the server could not find the requested resource"),
            };
        }
        if path.ends_with("/secrets") && method == "POST" {
            let body = call.body.clone().unwrap_or_default();
            let name = body["metadata"]["name"]
                .as_str()
                .unwrap_or_default()
                .to_owned();
            if self.secrets.contains_key(&name) {
                return message(409, "exists");
            }
            self.secrets.insert(name, body.clone());
            return Answer::Json(201, body);
        }
        if path.contains("/secrets/") {
            let name = last_segment(&path);
            let Some(secret) = self.secrets.get_mut(&name) else {
                return message(404, &format!("secrets \"{name}\" not found"));
            };
            match method {
                "DELETE" => {
                    self.secrets.remove(&name);
                    return Answer::Json(200, json!({}));
                }
                "PATCH" => {
                    for (field, value) in call
                        .body
                        .clone()
                        .unwrap_or_default()
                        .as_object()
                        .into_iter()
                        .flatten()
                    {
                        let mut merged = secret[field.as_str()]
                            .as_object()
                            .cloned()
                            .unwrap_or_default();
                        merged.extend(value.as_object().cloned().unwrap_or_default());
                        secret[field.as_str()] = Value::Object(merged);
                    }
                    return Answer::Json(200, secret.clone());
                }
                _ => return Answer::Json(200, secret.clone()),
            }
        }
        if path.contains("/podtemplates/") {
            return match self.pod_templates.get(&last_segment(&path)) {
                Some(template) => Answer::Json(200, template.clone()),
                None => message(404, "not found"),
            };
        }
        if path.ends_with("/events") {
            return Answer::Json(200, json!({ "items": self.events }));
        }
        if path.ends_with("/resourcequotas") {
            return Answer::Json(200, json!({ "items": self.quotas }));
        }
        if path.contains("/persistentvolumeclaims/") {
            let modes = self
                .pvc_modes
                .get(&last_segment(&path))
                .cloned()
                .unwrap_or_default();
            return Answer::Json(200, json!({ "spec": { "accessModes": modes } }));
        }
        if path.contains("/replicasets/") {
            return Answer::Json(
                200,
                json!({ "metadata": { "ownerReferences": [
                    {"apiVersion": "apps/v1", "kind": "Deployment", "name": "sealskin", "uid": "dep-uid", "controller": true}
                ] } }),
            );
        }
        if path.ends_with("/pods") && method == "POST" {
            let mut body = call.body.clone().unwrap_or_default();
            if self.refuse_pods {
                return message(403, "pods is forbidden");
            }
            if self.reject_runtime_class && body["spec"]["runtimeClassName"] == "nvidia" {
                return message(403, "pod rejected: RuntimeClass \"nvidia\" not found");
            }
            let name = format!(
                "{}x1y2z",
                body["metadata"]["generateName"]
                    .as_str()
                    .unwrap_or_default()
            );
            body["metadata"]["name"] = json!(name);
            body["metadata"]["uid"] = json!(format!("uid-{name}"));
            body["status"] = self.pod_status.clone();
            self.pods.insert(name, body.clone());
            self.posted.push(body.clone());
            for container in body["spec"]["containers"]
                .as_array_mut()
                .into_iter()
                .flatten()
            {
                for (name, limit) in self.default_limits.as_object().into_iter().flatten() {
                    let limits = &mut container["resources"]["limits"];
                    if limits[name].is_null() {
                        limits[name] = limit.clone();
                    }
                }
            }
            return Answer::Json(201, body);
        }
        if path.ends_with("/pods") && method == "GET" {
            let wanted = selector(&call.target);
            let items: Vec<Value> = self
                .pods
                .values()
                .filter(|pod| wanted.as_deref().is_none_or(|wanted| labelled(pod, wanted)))
                .cloned()
                .collect();
            return Answer::Json(200, json!({ "items": items }));
        }
        if path.ends_with("/log") {
            return Answer::Text(200, self.log.clone());
        }
        if path.contains("/pods/") {
            let name = last_segment(&path);
            if method == "DELETE" {
                self.deleted.push(name.clone());
                let status = if self.pods.remove(&name).is_some() {
                    200
                } else {
                    404
                };
                return message(status, "gone");
            }
            return match self.pods.get(&name) {
                Some(pod) => Answer::Json(200, pod.clone()),
                None => message(404, &format!("pods \"{name}\" not found")),
            };
        }
        message(404, &format!("unexpected {method} {path}"))
    }
}

/// The stand-in's state, shared with its handler.
#[derive(Clone, Default)]
pub(crate) struct Fake(pub Arc<Mutex<State>>);

impl Fake {
    /// Hold the state a while.
    pub fn with<T>(&self, change: impl FnOnce(&mut State) -> T) -> T {
        change(&mut self.0.lock().expect("not poisoned"))
    }

    /// The handler of a stand-in serving this state.
    pub fn handler(&self) -> Handler {
        let state = Arc::clone(&self.0);
        Arc::new(move |call: &Call| state.lock().expect("not poisoned").answer(call))
    }
}
