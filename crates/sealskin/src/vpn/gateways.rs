// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The gateways of this node as the Python server's `vpn` finds them on Docker: containers it
//! labelled for a profile and an endpoint, each one connection to the provider.

use hyper::Method;
use serde_json::{Map, Value, json};

use crate::docker::{self, query};
use crate::provider::INSTANCE_LABEL;

/// The label of every gateway container and network, and its value.
pub const MANAGED_LABEL: &str = "sealskin.managed-by";
/// The value of [`MANAGED_LABEL`] on a gateway.
pub const MANAGED_VALUE: &str = "sealskin-vpn";
/// The label that holds a gateway's key.
pub const KEY_LABEL: &str = "sealskin.vpn";
/// The label that holds a gateway's profile.
pub const PROFILE_LABEL: &str = "sealskin.vpn.profile";
/// The label that holds a gateway's endpoint.
pub const ENDPOINT_LABEL: &str = "sealskin.vpn.endpoint";

/// How many of this node's sessions leave through a gateway.
#[must_use]
pub fn sessions_using(sessions: &Map<String, Value>, key: &str) -> usize {
    sessions
        .values()
        .filter(|session| session["vpn"]["key"].as_str() == Some(key))
        .count()
}

/// This node's gateway containers, inspected as docker-py's `containers.list(all=True)` returns
/// them; none where the engine does not answer.
async fn running_gateways(instance: &str) -> Vec<Value> {
    let Ok(client) = docker::client().await else {
        return Vec::new();
    };
    let filters = json!({ "label": [format!("{MANAGED_LABEL}={MANAGED_VALUE}"), format!("{INSTANCE_LABEL}={instance}")] });
    let path = format!(
        "/containers/json?{}",
        query(&[
            ("limit", "-1"),
            ("all", "1"),
            ("size", "0"),
            ("trunc_cmd", "0"),
            ("filters", &crate::audit::python_json(&filters)),
        ])
    );
    let Ok(listed) = client.call(Method::GET, &path, None).await else {
        return Vec::new();
    };
    let mut found = Vec::new();
    for summary in listed.as_array().into_iter().flatten() {
        let Some(id) = summary["Id"].as_str() else {
            continue;
        };
        let path = format!("/containers/{}/json", docker::escaped(id));
        match client.call(Method::GET, &path, None).await {
            Ok(container) => found.push(container),
            Err(_) => return Vec::new(),
        }
    }
    found
}

/// The gateways of a profile up on this node (`VpnTunnel`): the endpoint, its label, this node,
/// the sessions leaving through it, and the container's health.
pub async fn tunnels(
    record: &Map<String, Value>,
    instance: &str,
    node_name: &str,
    sessions: &Map<String, Value>,
) -> Vec<Value> {
    let profile_id = record.get("id").and_then(Value::as_str).unwrap_or_default();
    let mut tunnels = Vec::new();
    for container in running_gateways(instance).await {
        let labels = &container["Config"]["Labels"];
        let status = container["State"]["Status"].as_str().unwrap_or_default();
        if labels[PROFILE_LABEL].as_str() != Some(profile_id) || status != "running" {
            continue;
        }
        let endpoint_id = labels[ENDPOINT_LABEL].as_str().unwrap_or_default();
        let label = super::endpoint_of(record, endpoint_id)
            .and_then(|endpoint| {
                endpoint
                    .get("label")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
            })
            .unwrap_or_else(|| "?".into());
        let health = container["State"]["Health"]["Status"]
            .as_str()
            .filter(|health| !health.is_empty())
            .unwrap_or(status);
        tunnels.push(json!({
            "endpoint": endpoint_id,
            "label": label,
            "node": node_name,
            "sessions": sessions_using(sessions, labels[KEY_LABEL].as_str().unwrap_or_default()),
            "state": health,
        }));
    }
    tunnels
}
