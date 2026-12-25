// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The containers and networks of a stand-in engine, for the cases of gateways: gateways made,
//! inspected, started, restarted, killed, and removed, their networks made, joined, and removed,
//! and the one-shot helpers run in a namespace, each recorded. The engine's version, ping, and
//! images are the stand-in's own.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, PoisonError};

use serde_json::{Map, Value, json};

use crate::docker::stand_in::{Call, OnCall, Reply};

fn decoded(text: &str) -> String {
    percent_encoding::percent_decode_str(text)
        .decode_utf8_lossy()
        .into_owned()
}

fn parameter(query: &str, name: &str) -> String {
    query
        .split('&')
        .find_map(|pair| pair.strip_prefix(&format!("{name}=")))
        .map(decoded)
        .unwrap_or_default()
}

/// A container as the stand-in holds it.
#[derive(Clone, Debug, Default)]
pub(crate) struct Container {
    pub id: String,
    pub status: String,
    pub health: String,
    pub created: String,
    pub labels: Value,
    /// A helper's command.
    pub command: Value,
    /// Its address on each network it is on.
    pub networks: BTreeMap<String, String>,
    /// What was done to it: `start`, `restart`, `kill`, `remove`, or `remove, keeping its volumes`.
    pub actions: Vec<String>,
    /// The body that made it.
    pub made: Value,
    /// The networks it was on when it was last started.
    pub started_on: Vec<String>,
}

/// A network as the stand-in holds it.
#[derive(Clone, Debug, Default)]
pub(crate) struct Network {
    pub id: String,
    pub subnet: String,
    /// The body that made it.
    pub made: Value,
    /// The containers on it by name, with the endpoint config each joined with.
    pub joined: BTreeMap<String, Value>,
}

/// The containers and networks of the stand-in, and the helpers run.
#[derive(Default)]
pub(crate) struct Fleet {
    /// The updates of containers, by name.
    pub updates: Vec<(String, Value)>,
    /// By name; a helper's name is its id.
    pub containers: BTreeMap<String, Container>,
    /// By name.
    pub networks: BTreeMap<String, Network>,
    /// The containers removed, as they were.
    pub removed: Vec<Container>,
    /// The create bodies of the helpers run.
    pub ran: Vec<Value>,
    /// What a helper run with `addresses` prints.
    pub addresses: String,
    /// Helpers fail to start.
    pub refuse_runs: bool,
    /// A container on a macvlan network fails to start.
    pub macvlan_refused: bool,
    /// A macvlan network without a parent is refused, as where the kernel has no dummy link.
    pub dummy_refused: bool,
    /// Answers as Podman does.
    pub podman: bool,
    /// A helper that gives the host a link fails.
    pub link_refused: bool,
    /// Containers by name whose health stays `starting` once started.
    pub slow: Vec<String>,
    made: usize,
}

impl Fleet {
    fn next(&mut self, kind: &str) -> String {
        self.made += 1;
        format!("{kind}{}", self.made)
    }

    /// A network of `name` on `subnet`.
    pub fn network(&mut self, name: &str, subnet: &str) {
        let network = Network {
            id: self.next("n"),
            subnet: subnet.into(),
            ..Network::default()
        };
        self.networks.insert(name.into(), network);
    }

    /// A running container of `name`.
    pub fn container(&mut self, name: &str) {
        let container = Container {
            id: self.next("c"),
            status: "running".into(),
            ..Container::default()
        };
        self.containers.insert(name.into(), container);
    }

    /// A gateway of `name` on the engine's default bridge, `status` and `health`, made at
    /// `created`, labelled with its key and as serving each session on a network of its own.
    pub fn gateway(&mut self, name: &str, status: &str, health: &str, created: &str) {
        let key = name.trim_start_matches("sealskin-vpn-");
        let container = Container {
            id: self.next("c"),
            status: status.into(),
            health: health.into(),
            created: created.into(),
            labels: json!({ "sealskin.vpn": key, "sealskin.vpn.layout": "session-networks" }),
            networks: BTreeMap::from([("bridge".to_owned(), "10.230.0.5".to_owned())]),
            ..Container::default()
        };
        self.join("bridge", name, json!({}));
        self.containers.insert(name.into(), container);
    }

    /// A gateway of `name` as an earlier server started it: on a network of its own that its
    /// sessions share, without the label of the layout.
    pub fn earlier_gateway(&mut self, name: &str, created: &str) {
        self.network(name, "10.230.0.0/24");
        let key = name.trim_start_matches("sealskin-vpn-");
        let container = Container {
            id: self.next("c"),
            status: "running".into(),
            health: "healthy".into(),
            created: created.into(),
            labels: json!({ "sealskin.vpn": key }),
            networks: BTreeMap::from([(name.to_owned(), "10.230.0.2".to_owned())]),
            ..Container::default()
        };
        self.join(name, name, json!({}));
        self.containers.insert(name.into(), container);
    }

    /// The gateways, by name.
    pub fn gateways(&self) -> Vec<String> {
        self.containers
            .keys()
            .filter(|name| name.starts_with("sealskin-vpn-"))
            .cloned()
            .collect()
    }

    fn join(&mut self, network: &str, container: &str, config: Value) {
        if let Some(network) = self.networks.get_mut(network) {
            network.joined.insert(container.into(), config);
        }
    }

    fn container_named(&self, name_or_id: &str) -> Option<String> {
        self.containers
            .iter()
            .find(|(name, container)| *name == name_or_id || container.id == name_or_id)
            .map(|(name, _)| name.clone())
    }

    fn network_named(&self, name_or_id: &str) -> Option<String> {
        self.networks
            .iter()
            .find(|(name, network)| *name == name_or_id || network.id == name_or_id)
            .map(|(name, _)| name.clone())
    }

    fn inspected(&self, name: &str) -> Value {
        let container = &self.containers[name];
        let networks: Map<String, Value> = container
            .networks
            .iter()
            .map(|(network, address)| (network.clone(), json!({ "IPAddress": address })))
            .collect();
        json!({
            "Id": container.id, "Name": format!("/{name}"), "Created": container.created,
            "State": { "Status": container.status, "Running": container.status == "running", "Health": { "Status": container.health } },
            "Config": { "Labels": container.labels },
            "NetworkSettings": { "Networks": networks },
            "HostConfig": { "LogConfig": { "Type": "json-file" } },
        })
    }

    fn create(&mut self, query: &str, body: Value) -> Option<Reply> {
        let name = parameter(query, "name");
        if name.is_empty() {
            if body["Labels"][crate::provider::MANAGED_BY_LABEL]
                != crate::vpn::gateways::HELPER_VALUE
            {
                return None;
            }
            let id = self.next("helper");
            let helper = Container {
                id: id.clone(),
                status: "created".into(),
                labels: body["Labels"].clone(),
                command: body["Cmd"].clone(),
                ..Container::default()
            };
            self.containers.insert(id.clone(), helper);
            self.ran.push(body);
            return Some(Reply::Json(201, json!({ "Id": id })));
        }
        let network = body["HostConfig"]["NetworkMode"]
            .as_str()
            .unwrap_or(&name)
            .to_owned();
        let address =
            body["NetworkingConfig"]["EndpointsConfig"][&network]["IPAMConfig"]["IPv4Address"]
                .as_str()
                .unwrap_or_default()
                .to_owned();
        let container = Container {
            id: self.next("c"),
            status: "created".into(),
            created: "2026-10-14T00:00:00Z".into(),
            labels: body["Labels"].clone(),
            networks: BTreeMap::from([(network.clone(), address)]),
            made: body.clone(),
            ..Container::default()
        };
        let id = container.id.clone();
        self.join(&network, &name, json!({}));
        self.containers.insert(name, container);
        Some(Reply::Json(201, json!({ "Id": id })))
    }

    fn start(&mut self, name: &str, action: &str) -> Reply {
        let helper = self.containers[name].command.is_array();
        if helper && self.refuse_runs {
            return refused("host networking is not available");
        }
        let on_macvlan = self.containers[name].networks.keys().any(|network| {
            self.networks
                .get(network)
                .is_some_and(|network| network.made["Driver"] == "macvlan")
        });
        if on_macvlan && self.macvlan_refused {
            return refused("failed to create the macvlan port: operation not supported");
        }
        let slow = self.slow.iter().any(|slow| slow == name);
        if let Some(container) = self.containers.get_mut(name) {
            container.actions.push(action.into());
            container.started_on = container.networks.keys().cloned().collect();
            container.status = if helper { "exited" } else { "running" }.into();
            container.health = if slow { "starting" } else { "healthy" }.into();
        }
        Reply::Text(204, String::new())
    }

    fn remove(&mut self, name: &str, query: &str) {
        if let Some(mut container) = self.containers.remove(name) {
            container.actions.push(if parameter(query, "v") == "True" {
                "remove".into()
            } else {
                "remove, keeping its volumes".into()
            });
            for network in self.networks.values_mut() {
                network.joined.remove(name);
            }
            self.removed.push(container);
        }
    }

    fn container_route(
        &mut self,
        method: &str,
        id: &str,
        rest: &[&str],
        query: &str,
        body: &Value,
    ) -> Option<Reply> {
        let Some(name) = self.container_named(&decoded(id)) else {
            return Some(no_such("container"));
        };
        let answer = match (method, rest) {
            ("GET", ["json"]) => Reply::Json(200, self.inspected(&name)),
            ("POST", [action @ ("start" | "restart")]) => self.start(&name, action),
            ("POST", ["kill"]) => {
                if let Some(container) = self.containers.get_mut(&name) {
                    container.actions.push("kill".into());
                    container.status = "exited".into();
                }
                Reply::Text(204, String::new())
            }
            ("POST", ["update"]) => {
                self.updates.push((name, body.clone()));
                Reply::Json(200, json!({ "Warnings": [] }))
            }
            ("POST", ["wait"]) => {
                let link = self.containers[&name].command[2] == crate::vpn::gateways::HOST_LINK;
                Reply::Json(
                    200,
                    json!({ "StatusCode": i32::from(link && self.link_refused) }),
                )
            }
            ("GET", ["logs"]) => {
                let printed = if self.containers[&name].command == json!(["addresses"]) {
                    self.addresses.clone()
                } else {
                    String::new()
                };
                Reply::Text(200, framed(&printed))
            }
            ("DELETE", []) => {
                self.remove(&name, query);
                Reply::Text(204, String::new())
            }
            _ => return None,
        };
        Some(answer)
    }

    fn network_route(
        &mut self,
        method: &str,
        id: &str,
        rest: &[&str],
        body: &Value,
    ) -> Option<Reply> {
        let Some(name) = self.network_named(&decoded(id)) else {
            return Some(no_such("network"));
        };
        let member = body["Container"].as_str().unwrap_or_default();
        let answer = match (method, rest) {
            ("GET", []) => {
                let network = &self.networks[&name];
                let members: Map<String, Value> = network
                    .joined
                    .keys()
                    .map(|joined| (joined.clone(), json!({ "Name": joined })))
                    .collect();
                Reply::Json(
                    200,
                    json!({
                        "Id": network.id, "Name": name, "Containers": members,
                        "Driver": network.made["Driver"],
                        "IPAM": { "Config": [{ "Subnet": network.subnet }] },
                        "Labels": network.made["Labels"], "Created": "2026-10-14T00:00:00Z",
                    }),
                )
            }
            ("DELETE", []) => {
                self.networks.remove(&name);
                Reply::Text(204, String::new())
            }
            ("POST", ["connect"]) => {
                let Some(container) = self.container_named(member) else {
                    return Some(no_such("container"));
                };
                if self.macvlan_refused && self.networks[&name].made["Driver"] == "macvlan" {
                    return Some(refused(
                        "failed to create the macvlan port: operation not supported",
                    ));
                }
                let address = body["EndpointConfig"]["IPAMConfig"]["IPv4Address"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned();
                if let Some(joining) = self.containers.get_mut(&container) {
                    joining.networks.insert(name.clone(), address);
                }
                self.join(&name, &container, body["EndpointConfig"].clone());
                Reply::Text(200, if self.podman { "OK\n" } else { "" }.into())
            }
            ("POST", ["disconnect"]) => {
                if let Some(container) = self.container_named(member)
                    && let Some(network) = self.networks.get_mut(&name)
                {
                    network.joined.remove(&container);
                    if let Some(left) = self.containers.get_mut(&container) {
                        left.networks.remove(&name);
                    }
                }
                Reply::Text(200, if self.podman { "OK\n" } else { "" }.into())
            }
            _ => return None,
        };
        Some(answer)
    }

    /// The answer to a call on containers or networks; none for another, or for a container
    /// made without a name that is no helper.
    fn answer(&mut self, call: &Call) -> Option<Reply> {
        let (method, query) = (call.method.as_str(), call.query.as_str());
        let body = call.body.clone().unwrap_or(Value::Null);
        let parts: Vec<&str> = call.path.trim_start_matches('/').split('/').collect();
        match (method, parts.as_slice()) {
            ("GET", ["networks"]) => {
                let listed: Vec<Value> = self
                    .networks
                    .iter()
                    .map(|(name, network)| {
                        json!({ "Id": network.id, "Name": name, "IPAM": { "Config": [{ "Subnet": network.subnet }] } })
                    })
                    .collect();
                Some(Reply::Json(200, Value::Array(listed)))
            }
            ("POST", ["networks", "create"])
                if self.dummy_refused && body["Driver"] == "macvlan" =>
            {
                Some(refused("operation not supported"))
            }
            ("POST", ["networks", "create"]) => {
                let name = body["Name"].as_str().unwrap_or_default().to_owned();
                let subnet = body["IPAM"]["Config"][0]["Subnet"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned();
                self.network(&name, &subnet);
                let network = self.networks.get_mut(&name)?;
                network.made = body;
                Some(Reply::Json(201, json!({ "Id": network.id })))
            }
            (_, ["networks", id, rest @ ..]) => self.network_route(method, id, rest, &body),
            ("GET", ["containers", "json"]) => {
                let listed: Vec<Value> = self
                    .gateways()
                    .iter()
                    .map(|name| json!({ "Id": self.containers[name].id }))
                    .collect();
                Some(Reply::Json(200, Value::Array(listed)))
            }
            ("POST", ["containers", "create"]) => self.create(query, body),
            (_, ["containers", id, rest @ ..]) => {
                self.container_route(method, id, rest, query, &body)
            }
            _ => None,
        }
    }
}

/// Answer the calls on containers and networks from `fleet`.
pub(super) fn on_call(fleet: &Arc<Mutex<Fleet>>) -> OnCall {
    let fleet = Arc::clone(fleet);
    Box::new(move |call| {
        fleet
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .answer(call)
    })
}

fn no_such(what: &str) -> Reply {
    Reply::Json(404, json!({ "message": format!("No such {what}") }))
}

fn refused(message: &str) -> Reply {
    Reply::Json(500, json!({ "message": message }))
}

/// Docker's multiplexed stream: `text` as one frame of stdout; under 128 bytes, so that each
/// byte of the header is a character of its own.
fn framed(text: &str) -> String {
    assert!(text.len() < 128, "a frame of one byte's length");
    let length = u32::try_from(text.len()).unwrap_or(0).to_be_bytes();
    let mut framed: String = [1, 0, 0, 0]
        .into_iter()
        .chain(length)
        .map(char::from)
        .collect();
    framed.push_str(text);
    framed
}
