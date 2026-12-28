// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A session's pod as the Python server's `_pod_manifest` builds it, and the rules its layers are
//! laid together by.
//!
//! SealSkin's fields are laid over a template's as `_merge` lays them: maps merge, lists join, and
//! the rest is SealSkin's; two templates are laid one over the other the same way, their session
//! containers (named `app`, else the first) merged into one ([`overlay`]). The application's and
//! its template's Docker run options are mapped onto the pod where Kubernetes has an equivalent;
//! the others are logged and left out.

use serde_json::{Map, Value, json};

use super::{KubeError, Seen};
use crate::launch::python_str;
use crate::provider::{INSTANCE_LABEL, MANAGED_BY_LABEL, SESSION_LABEL};

/// Volume sources that belong to one pod and cannot back a session's storage.
const POD_LOCAL_VOLUMES: [&str; 9] = [
    "configMap",
    "csi",
    "downwardAPI",
    "emptyDir",
    "ephemeral",
    "gitRepo",
    "image",
    "projected",
    "secret",
];
/// Inline network volumes every node can mount at once.
const NETWORK_VOLUMES: [&str; 4] = ["azureFile", "cephfs", "glusterfs", "nfs"];
/// The spoke's environment that is secret, taken from its Secret rather than written in the pod.
pub const SPOKE_SECRETS: [&str; 2] = ["SPOKE_PRIVATE_KEY", "SPOKE_PRESHARED_KEY"];

/// The name of the Secret that holds a session's VPN spoke key.
#[must_use]
pub fn spoke_secret_name(session_id: &str) -> String {
    format!("sealskin-spoke-{session_id}")
        .to_lowercase()
        .chars()
        .take(253)
        .collect()
}

/// The least CPU and memory a desktop runs well in, below which a limit nobody asked for is told.
const DESKTOP_LEAST: [(&str, f64); 2] = [("cpu", 1.0), ("memory", 2_147_483_648.0)];

/// The number a Kubernetes quantity (`100m`, `1Gi`, `1e3`) stands for.
#[must_use]
pub fn quantity(text: &str) -> Option<f64> {
    const SUFFIXES: [(&str, f64); 15] = [
        ("Ki", 1024.0),
        ("Mi", 1_048_576.0),
        ("Gi", 1_073_741_824.0),
        ("Ti", 1_099_511_627_776.0),
        ("Pi", 1_125_899_906_842_624.0),
        ("Ei", 1_152_921_504_606_846_976.0),
        ("n", 1e-9),
        ("u", 1e-6),
        ("m", 1e-3),
        ("k", 1e3),
        ("M", 1e6),
        ("G", 1e9),
        ("T", 1e12),
        ("P", 1e15),
        ("E", 1e18),
    ];
    let text = text.trim();
    if let Ok(number) = text.parse() {
        return Some(number);
    }
    let (number, scale) = SUFFIXES
        .iter()
        .find_map(|(suffix, scale)| Some((text.strip_suffix(suffix)?, scale)))?;
    Some(number.parse::<f64>().ok()? * scale)
}

/// The CPU and memory limits of the session's container in the pod the API server admitted that
/// are too low for a desktop and not in the manifest sent, as `{"cpu", "memory"}` with what is
/// low; none where nothing is. A LimitRange of the namespace gives such limits.
#[must_use]
pub fn low_limits(sent: &Value, admitted: &Value) -> Option<Value> {
    let limits = |pod: &Value| {
        pod["spec"]["containers"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|container| container["name"] == "app")
            .map(|container| container["resources"]["limits"].clone())
            .unwrap_or_default()
    };
    let (asked, given) = (limits(sent), limits(admitted));
    let low: Map<String, Value> = DESKTOP_LEAST
        .iter()
        .filter(|(name, _)| asked[*name].is_null())
        .filter_map(|(name, least)| {
            let limit = given[*name].as_str()?;
            (quantity(limit)? < *least).then(|| ((*name).to_owned(), json!(limit)))
        })
        .collect();
    (!low.is_empty()).then_some(Value::Object(low))
}

/// A Docker size (`2g`, `512m`, bytes) as a Kubernetes quantity; anything else as it is.
#[must_use]
pub fn docker_quantity(value: &Value) -> String {
    static SIZE: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"(?i)^\s*(\d+(?:\.\d+)?)\s*([bkmgt]?)b?\s*$").expect("a pattern")
    });
    let text = python_str(value);
    let Some(found) = SIZE.captures(&text) else {
        return text;
    };
    let suffix = match found[2].to_lowercase().as_str() {
        "k" => "Ki",
        "m" => "Mi",
        "g" => "Gi",
        "t" => "Ti",
        _ => "",
    };
    format!("{}{suffix}", &found[1])
}

/// A capability the way Kubernetes spells it, without the `CAP_` prefix.
#[must_use]
pub fn capability(name: &Value) -> String {
    let name = python_str(name).trim().to_uppercase();
    name.strip_prefix("CAP_").unwrap_or(&name).to_owned()
}

/// The type and driver of a device plugin resource that is a whole GPU for a container.
/// NVIDIA's device plugin names its resources as DNS subdomains (`gpu`, `gpu.shared`,
/// `mig-1g.10gb`); the plugin that hands GPUs to virtual machines names them in capitals after
/// the PCI database.
#[must_use]
pub fn gpu_type(resource: &str) -> Option<(&'static str, String)> {
    static SUBDOMAIN: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"^[a-z0-9]([-a-z0-9.]*[a-z0-9])?$").expect("a pattern")
    });
    let (vendor, name) = resource.split_once('/').unwrap_or((resource, ""));
    if vendor == "nvidia.com" {
        return SUBDOMAIN
            .is_match(name)
            .then(|| ("nvidia", "nvidia".to_owned()));
    }
    match resource {
        "amd.com/gpu" => Some(("dri3", "amdgpu".to_owned())),
        "gpu.intel.com/i915" | "gpu.intel.com/xe" => Some(("dri3", name.to_owned())),
        _ => None,
    }
}

/// The node label naming the model of a node's GPUs, by driver.
#[must_use]
pub fn product_label(driver: &str) -> Option<&'static str> {
    match driver {
        "nvidia" => Some("nvidia.com/gpu.product"),
        "amdgpu" => Some("amd.com/gpu.product-name"),
        "i915" | "xe" => Some("gpu.intel.com/product"),
        _ => None,
    }
}

/// Whether `path` is `mount_path` or inside it.
#[must_use]
pub fn under(path: &str, mount_path: &str) -> bool {
    let mount_path = mount_path.trim_end_matches('/');
    path == mount_path || path.starts_with(&format!("{mount_path}/"))
}

/// The `waiting` or `terminated` details of the first container in that state.
#[must_use]
pub fn container_state(status: &Value, kind: &str) -> Map<String, Value> {
    status["containerStatuses"]
        .as_array()
        .into_iter()
        .flatten()
        .find_map(|found| found["state"].get(kind).and_then(Value::as_object).cloned())
        .unwrap_or_default()
}

/// SealSkin's fields laid over a template's: maps merge, lists join, the rest is ours.
#[must_use]
pub fn merge(base: Option<&Value>, ours: &Value) -> Value {
    match (base, ours) {
        (Some(Value::Object(base)), Value::Object(ours)) => {
            let mut merged = base.clone();
            for (key, value) in ours {
                merged.insert(key.clone(), merge(base.get(key), value));
            }
            Value::Object(merged)
        }
        (Some(Value::Array(base)), Value::Array(ours)) => {
            Value::Array(base.iter().chain(ours).cloned().collect())
        }
        _ => ours.clone(),
    }
}

/// A pod spec's containers split into the session's (named `app`, else the first) and the rest.
#[must_use]
pub fn app_container(spec: &Value) -> (Value, Vec<Value>) {
    let containers = spec["containers"].as_array().cloned().unwrap_or_default();
    let at = containers
        .iter()
        .position(|container| container["name"] == "app")
        .or_else(|| (!containers.is_empty()).then_some(0));
    match at {
        Some(at) => {
            let mut others = containers;
            let app = others.remove(at);
            (app, others)
        }
        None => (json!({}), containers),
    }
}

fn object_or_empty(value: Option<&Value>) -> Value {
    match value {
        Some(Value::Object(found)) if !found.is_empty() => Value::Object(found.clone()),
        _ => json!({}),
    }
}

/// Pod template `top` laid over `base` as [`merge`] lays them, their session containers merged.
#[must_use]
pub fn overlay(base: &Value, top: &Value) -> Value {
    let base_spec = object_or_empty(base.get("spec"));
    let top_spec = object_or_empty(top.get("spec"));
    let (app, others) = app_container(&base_spec);
    let (top_app, top_others) = app_container(&top_spec);
    let mut emptied = top_spec.as_object().cloned().unwrap_or_default();
    emptied.insert("containers".into(), json!([]));
    let mut spec = merge(Some(&base_spec), &Value::Object(emptied));
    let mut containers = vec![merge(Some(&app), &top_app)];
    containers.extend(others);
    containers.extend(top_others);
    spec["containers"] = Value::Array(containers);
    json!({
        "metadata": merge(Some(&object_or_empty(base.get("metadata"))), &object_or_empty(top.get("metadata"))),
        "spec": spec,
    })
}

/// Whether a ResourceQuota's scopes take in a GPU session pod built on `spec`, matched as the
/// quota admission does: a GPU session sets limits, so it is never `BestEffort`, and its priority
/// class and deadline come from the session template.
#[must_use]
pub fn quota_applies(quota: &Value, spec: &Value) -> bool {
    let mut terms: Vec<Value> = quota["spec"]["scopes"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|scope| json!({ "scopeName": scope, "operator": "Exists" }))
        .collect();
    terms.extend(
        quota["spec"]["scopeSelector"]["matchExpressions"]
            .as_array()
            .into_iter()
            .flatten()
            .cloned(),
    );
    let priority = spec["priorityClassName"].as_str().unwrap_or_default();
    let terminating = spec.get("activeDeadlineSeconds").is_some();
    terms.iter().all(|term| match term["scopeName"].as_str() {
        Some("PriorityClass") => {
            let values: Vec<&str> = term["values"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .collect();
            match term["operator"].as_str() {
                Some("Exists") => !priority.is_empty(),
                Some("In") => values.contains(&priority),
                Some("NotIn") => !values.contains(&priority),
                _ => false,
            }
        }
        Some("NotBestEffort") => true,
        Some("Terminating") => terminating,
        Some("NotTerminating") => !terminating,
        _ => false,
    })
}

/// The image reference a pull policy is chosen by: `@` for a digest, else the tag (empty for none).
#[must_use]
pub fn tag_of(reference: &str) -> String {
    if reference.contains('@') {
        return "@".into();
    }
    let last = reference.rsplit('/').next().unwrap_or_default();
    last.split_once(':')
        .map(|(_, tag)| tag.to_owned())
        .unwrap_or_default()
}

/// Kubernetes' own default pull policy for an image.
#[must_use]
pub fn pull_policy(reference: &str) -> &'static str {
    if matches!(tag_of(reference).as_str(), "" | "latest") {
        "Always"
    } else {
        "IfNotPresent"
    }
}

/// The server volume holding `server_path` and the `subPath` inside it, none where it is on no
/// volume sessions can mount.
#[must_use]
pub fn volume_for(seen: &Seen, server_path: &str) -> Option<(Map<String, Value>, String)> {
    for (mount_path, volume, sub_path) in &seen.mounts {
        if under(server_path, mount_path) {
            if POD_LOCAL_VOLUMES
                .iter()
                .any(|kind| volume.contains_key(*kind))
            {
                return None;
            }
            let relative = server_path
                .strip_prefix(mount_path.as_str())
                .unwrap_or_default()
                .trim_start_matches('/');
            let joined = if sub_path.is_empty() {
                relative.to_owned()
            } else if relative.is_empty() {
                sub_path.clone()
            } else {
                format!("{sub_path}/{relative}")
            };
            let path = crate::fsutil::normpath(&joined);
            return Some((
                volume.clone(),
                if path == "." { String::new() } else { path },
            ));
        }
    }
    None
}

/// Whether only the server's node can mount this volume alongside the server.
#[must_use]
pub fn node_bound(seen: &Seen, volume: &Map<String, Value>) -> bool {
    if let Some(claim) = volume
        .get("persistentVolumeClaim")
        .and_then(|claim| claim["claimName"].as_str())
        .filter(|claim| !claim.is_empty())
    {
        return !seen.shared_claims.contains(claim);
    }
    !NETWORK_VOLUMES
        .iter()
        .any(|kind| volume.contains_key(*kind))
}

/// The labels that mark an instance as this server's, for `managed_instances`.
#[must_use]
pub fn instance_labels(instance_name: &str, session_id: &str) -> Map<String, Value> {
    let mut labels = Map::new();
    labels.insert(MANAGED_BY_LABEL.into(), json!("sealskin"));
    labels.insert(INSTANCE_LABEL.into(), json!(instance_name));
    labels.insert(SESSION_LABEL.into(), json!(session_id));
    labels
}

/// What a session's pod is built from besides its template.
pub struct Plan<'a> {
    /// The session.
    pub session_id: &'a str,
    /// The application's `provider_config`.
    pub config: &'a Value,
    /// The image reference sessions run ([`super::images::session_image`]).
    pub image: &'a str,
    /// The environment.
    pub env: &'a Map<String, Value>,
    /// Server paths to mount, each to `{"bind", "mode"}`.
    pub volumes: &'a Map<String, Value>,
    /// The GPU, or none.
    pub gpu: Option<&'a Value>,
    /// The layers laid together, or none.
    pub template: Option<&'a Value>,
    /// The VPN spoke's environment under `spoke`, or none.
    pub vpn: Option<&'a Value>,
    /// What the server's pod showed.
    pub seen: &'a Seen,
    /// The server's instance name.
    pub instance_name: &'a str,
    /// The gateway image as this node pulls it, which the spoke runs.
    pub vpn_image: &'a str,
}

/// Python's truthiness of a value.
fn truthy(value: &Value) -> bool {
    crate::users::truthy(Some(value))
}

fn integer(value: &Value) -> Option<i64> {
    value
        .as_i64()
        .or_else(|| value.as_f64().map(|number| number as i64))
        .or_else(|| python_str(value).trim().parse().ok())
}

/// The pod's volumes and the session container's mounts as `add_volume` collects them: a volume
/// source used twice is one volume.
#[derive(Default)]
struct Volumes {
    volumes: Vec<Value>,
    mounts: Vec<Value>,
}

impl Volumes {
    fn add(
        &mut self,
        source: Map<String, Value>,
        mount_path: &str,
        sub_path: &str,
        read_only: bool,
    ) {
        let found = self.volumes.iter().find_map(|volume| {
            let name = volume["name"].as_str()?;
            let mut wanted = Map::new();
            wanted.insert("name".into(), json!(name));
            wanted.extend(source.clone());
            (*volume == Value::Object(wanted)).then(|| name.to_owned())
        });
        let name = found.unwrap_or_else(|| {
            let name = format!("sealskin-{}", self.volumes.len());
            let mut volume = Map::new();
            volume.insert("name".into(), json!(name));
            volume.extend(source);
            self.volumes.push(Value::Object(volume));
            name
        });
        let mut mount = Map::new();
        mount.insert("name".into(), json!(name));
        mount.insert("mountPath".into(), json!(mount_path));
        if !sub_path.is_empty() {
            mount.insert("subPath".into(), json!(sub_path));
        }
        if read_only {
            mount.insert("readOnly".into(), json!(true));
        }
        self.mounts.push(Value::Object(mount));
    }
}

fn host_path(path: &str) -> Map<String, Value> {
    let mut source = Map::new();
    source.insert("hostPath".into(), json!({ "path": path }));
    source
}

/// The session pod over its template, as `_pod_manifest` builds it. What NVIDIA sessions get by
/// default, the `nvidia` RuntimeClass and every driver capability, yields to the templates' own
/// choice. With a VPN, a native sidecar from the gateway image joins the pod: it makes the hub
/// the pod's default route before the app starts, and the pod resolves names at the hub; the
/// spoke's keys come from its own Secret ([`spoke_secret_name`]).
///
/// # Errors
///
/// A server path on no volume sessions can mount (500).
pub fn pod_manifest(plan: &Plan<'_>) -> Result<Value, KubeError> {
    let config = plan.config;
    let mut overrides = config["docker_overrides"]
        .as_object()
        .cloned()
        .unwrap_or_default();
    let template = plan.template.cloned().unwrap_or_else(|| json!({}));
    let mut base = object_or_empty(template.get("spec"));
    let (app, others) = app_container(&base);
    if let Some(base) = base.as_object_mut() {
        base.shift_remove("containers");
    }
    let mut env = plan.env.clone();
    let mut container_security = Map::new();
    let mut pod_security = Map::new();
    let mut limits = Map::new();
    let mut requests = Map::new();
    let mut volumes = Volumes::default();
    let mut annotations = Map::new();
    let mut spec = Map::new();
    spec.insert("restartPolicy".into(), json!("Never"));
    spec.insert("automountServiceAccountToken".into(), json!(false));
    spec.insert("enableServiceLinks".into(), json!(false));
    spec.insert("terminationGracePeriodSeconds".into(), json!(5));
    spec.insert(
        "nodeSelector".into(),
        json!({ "kubernetes.io/os": "linux" }),
    );
    let mut bound = false;
    for (server_path, bind) in plan.volumes {
        let Some((volume, sub_path)) = volume_for(plan.seen, server_path) else {
            return Err(KubeError {
                status: Some(500),
                message: format!("'{server_path}' is not on a volume session pods can mount."),
            });
        };
        let mut source = volume.clone();
        source.shift_remove("name");
        bound = bound || node_bound(plan.seen, &volume);
        volumes.add(
            source,
            bind["bind"].as_str().unwrap_or_default(),
            &sub_path,
            bind["mode"] == "ro",
        );
    }
    let shm = overrides
        .shift_remove("shm_size")
        .unwrap_or_else(|| json!("1g"));
    let mut shm_source = Map::new();
    shm_source.insert(
        "emptyDir".into(),
        json!({ "medium": "Memory", "sizeLimit": docker_quantity(&shm) }),
    );
    volumes.add(shm_source, "/dev/shm", "", false);
    for (key, value) in &overrides {
        match key.as_str() {
            "privileged" => {
                container_security.insert("privileged".into(), json!(truthy(value)));
            }
            "cap_add" | "cap_drop" => {
                let side = if key == "cap_add" { "add" } else { "drop" };
                let names: Vec<Value> = value
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|name| json!(capability(name)))
                    .collect();
                let capabilities = container_security
                    .entry("capabilities")
                    .or_insert_with(|| json!({}));
                capabilities[side] = Value::Array(names);
            }
            "security_opt" => {
                for option in value.as_array().into_iter().flatten() {
                    let text = python_str(option);
                    let (name, setting) = text
                        .find(['=', ':'])
                        .map_or((text.as_str(), ""), |at| (&text[..at], &text[at + 1..]));
                    match (name, setting) {
                        ("seccomp", "unconfined") => {
                            container_security
                                .insert("seccompProfile".into(), json!({ "type": "Unconfined" }));
                        }
                        ("apparmor", "unconfined") => {
                            container_security
                                .insert("appArmorProfile".into(), json!({ "type": "Unconfined" }));
                            annotations.insert(
                                "container.apparmor.security.beta.kubernetes.io/app".into(),
                                json!("unconfined"),
                            );
                        }
                        ("no-new-privileges", _) => {
                            container_security.insert(
                                "allowPrivilegeEscalation".into(),
                                json!(setting == "false"),
                            );
                        }
                        _ => log::info!(
                            "[{}] Security option '{text}' has no pod equivalent.",
                            plan.session_id
                        ),
                    }
                }
            }
            "devices" => {
                for device in value.as_array().into_iter().flatten() {
                    let text = python_str(device);
                    let (host, rest) = text.split_once(':').unwrap_or((&text, ""));
                    let target = rest.split(':').next().unwrap_or_default();
                    volumes.add(
                        host_path(host),
                        if target.is_empty() { host } else { target },
                        "",
                        false,
                    );
                }
            }
            "volumes" => match value {
                Value::Object(binds) => {
                    for (host, bind) in binds {
                        volumes.add(
                            host_path(host),
                            bind["bind"].as_str().unwrap_or_default(),
                            "",
                            bind["mode"] == "ro",
                        );
                    }
                }
                Value::Array(binds) => {
                    for mount in binds {
                        let text = python_str(mount);
                        let (host, rest) = text.split_once(':').unwrap_or((&text, ""));
                        let (path, mode) = rest.split_once(':').unwrap_or((rest, ""));
                        volumes.add(host_path(host), path, "", mode == "ro");
                    }
                }
                _ => {}
            },
            "tmpfs" => {
                static SIZE: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
                    regex::Regex::new(r"size=([^,]+)").expect("a pattern")
                });
                for (path, options) in value.as_object().into_iter().flatten() {
                    let mut source = json!({ "medium": "Memory" });
                    if let Some(size) = SIZE.captures(&python_str(options)) {
                        source["sizeLimit"] = json!(docker_quantity(&json!(&size[1])));
                    }
                    let mut empty_dir = Map::new();
                    empty_dir.insert("emptyDir".into(), source);
                    volumes.add(empty_dir, path, "", false);
                }
            }
            "mem_limit" => {
                limits.insert("memory".into(), json!(docker_quantity(value)));
            }
            "nano_cpus" => {
                let cpus = integer(value).unwrap_or(0).div_euclid(1_000_000);
                limits.insert("cpu".into(), json!(format!("{cpus}m")));
            }
            "cpu_shares" => {
                let shares = (integer(value).unwrap_or(0) * 1000).div_euclid(1024);
                requests.insert("cpu".into(), json!(format!("{shares}m")));
            }
            "network_mode" if value == "host" => {
                spec.insert("hostNetwork".into(), json!(true));
                spec.insert("dnsPolicy".into(), json!("ClusterFirstWithHostNet"));
            }
            "ipc_mode" if value == "host" => {
                spec.insert("hostIPC".into(), json!(true));
            }
            "pid_mode" if value == "host" => {
                spec.insert("hostPID".into(), json!(true));
            }
            "group_add" => {
                let groups: Vec<Value> = value
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(python_str)
                    .filter(|group| {
                        !group.is_empty() && group.chars().all(|ch| ch.is_ascii_digit())
                    })
                    .filter_map(|group| group.parse::<i64>().ok())
                    .map(Value::from)
                    .collect();
                if !groups.is_empty() {
                    pod_security.insert("supplementalGroups".into(), Value::Array(groups));
                }
            }
            "dns" => {
                spec.insert("dnsPolicy".into(), json!("None"));
                spec.insert(
                    "dnsConfig".into(),
                    json!({ "nameservers": value.as_array().cloned().unwrap_or_default() }),
                );
            }
            "extra_hosts" => {
                let mut aliases: indexmap::IndexMap<String, Vec<Value>> = indexmap::IndexMap::new();
                for (host, address) in value.as_object().into_iter().flatten() {
                    aliases
                        .entry(python_str(address))
                        .or_default()
                        .push(json!(host));
                }
                let listed: Vec<Value> = aliases
                    .into_iter()
                    .map(|(ip, names)| json!({ "ip": ip, "hostnames": names }))
                    .collect();
                spec.insert("hostAliases".into(), Value::Array(listed));
            }
            "sysctls" => {
                let listed: Vec<Value> = value
                    .as_object()
                    .into_iter()
                    .flatten()
                    .map(|(name, value)| json!({ "name": name, "value": python_str(value) }))
                    .collect();
                pod_security.insert("sysctls".into(), Value::Array(listed));
            }
            "runtime" => {
                spec.insert("runtimeClassName".into(), value.clone());
            }
            "labels" => {}
            _ => log::info!(
                "[{}] Run option '{key}' has no pod equivalent.",
                plan.session_id
            ),
        }
    }
    if let Some(gpu) = plan.gpu {
        if let Some(resource) = gpu.get("resource").map(python_str) {
            limits.insert(resource.clone(), json!("1"));
            // GPU node pools are commonly tainted `nvidia.com/gpu`, also for MIG and shared GPUs.
            let mut keys = vec![resource];
            if gpu["type"] == "nvidia" && !keys.iter().any(|key| key == "nvidia.com/gpu") {
                keys.push("nvidia.com/gpu".into());
            }
            let tolerations: Vec<Value> = keys
                .iter()
                .map(|key| json!({ "key": key, "operator": "Exists" }))
                .collect();
            spec.insert("tolerations".into(), Value::Array(tolerations));
            if let (Some(Value::Object(selector)), Some(Value::Object(wanted))) =
                (spec.get_mut("nodeSelector"), gpu.get("node_selector"))
            {
                selector.extend(wanted.clone());
            }
        }
        if gpu["type"] == "nvidia" {
            let set = app["env"]
                .as_array()
                .into_iter()
                .flatten()
                .any(|item| item["name"] == "NVIDIA_DRIVER_CAPABILITIES");
            if !set && !env.contains_key("NVIDIA_DRIVER_CAPABILITIES") {
                env.insert("NVIDIA_DRIVER_CAPABILITIES".into(), json!("all"));
            }
            if base.get("runtimeClassName").is_none() && !spec.contains_key("runtimeClassName") {
                spec.insert("runtimeClassName".into(), json!("nvidia"));
            }
        }
    }
    if bound && !plan.seen.labels.is_empty() {
        spec.insert(
            "affinity".into(),
            json!({
                "podAffinity": {
                    "requiredDuringSchedulingIgnoredDuringExecution": [
                        { "labelSelector": { "matchLabels": plan.seen.labels }, "topologyKey": "kubernetes.io/hostname" }
                    ]
                }
            }),
        );
    }
    let port = integer(&config["port"]).unwrap_or(0);
    let mut container = Map::new();
    container.insert("name".into(), json!("app"));
    container.insert("image".into(), json!(plan.image));
    // Kubernetes' own default for this image; a stored PodTemplate comes back defaulted for its
    // placeholder image instead.
    container.insert("imagePullPolicy".into(), json!(pull_policy(plan.image)));
    let listed: Vec<Value> = env
        .iter()
        .map(|(name, value)| json!({ "name": name, "value": python_str(value) }))
        .collect();
    container.insert("env".into(), Value::Array(listed));
    container.insert(
        "ports".into(),
        json!([{ "name": "http", "containerPort": port }]),
    );
    container.insert("volumeMounts".into(), Value::Array(volumes.mounts));
    let mut resources = Map::new();
    if !limits.is_empty() {
        resources.insert("limits".into(), Value::Object(limits));
    }
    if !requests.is_empty() {
        resources.insert("requests".into(), Value::Object(requests));
    }
    if !resources.is_empty() {
        container.insert("resources".into(), Value::Object(resources));
    }
    if !container_security.is_empty() {
        container.insert("securityContext".into(), Value::Object(container_security));
    }
    if !pod_security.is_empty() {
        spec.insert("securityContext".into(), Value::Object(pod_security));
    }
    spec.insert("volumes".into(), Value::Array(volumes.volumes));
    let mut containers = vec![merge(Some(&app), &Value::Object(container))];
    containers.extend(others);
    spec.insert("containers".into(), Value::Array(containers));
    if let Some(vpn) = plan.vpn {
        let mut init: Vec<Value> = base
            .as_object_mut()
            .and_then(|base| base.shift_remove("initContainers"))
            .and_then(|found| found.as_array().cloned())
            .unwrap_or_default();
        let secret = spoke_secret_name(plan.session_id);
        let spoke_env: Vec<Value> = vpn["spoke"]
            .as_object()
            .into_iter()
            .flatten()
            .map(|(name, value)| {
                if SPOKE_SECRETS.contains(&name.as_str()) {
                    json!({ "name": name, "valueFrom": { "secretKeyRef": { "name": secret, "key": name } } })
                } else {
                    json!({ "name": name, "value": python_str(value) })
                }
            })
            .collect();
        init.push(json!({
            "name": "vpn",
            "image": plan.vpn_image,
            "args": ["spoke"],
            "restartPolicy": "Always",
            "env": spoke_env,
            "securityContext": { "capabilities": { "add": ["NET_ADMIN"] } },
            "startupProbe": {
                "exec": { "command": ["/usr/local/bin/sealskin-vpn", "health"] },
                "periodSeconds": 2,
                "failureThreshold": 60,
            },
        }));
        spec.insert("initContainers".into(), Value::Array(init));
        spec.insert("dnsPolicy".into(), json!("None"));
        spec.insert(
            "dnsConfig".into(),
            json!({ "nameservers": [vpn["spoke"]["HUB_ADDRESS"]] }),
        );
    }
    let mut labels = overrides
        .get("labels")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    labels.insert("app.kubernetes.io/name".into(), json!("sealskin"));
    labels.insert("app.kubernetes.io/component".into(), json!("session"));
    labels.extend(instance_labels(plan.instance_name, plan.session_id));
    let session_prefix: String = plan.session_id.chars().take(8).collect();
    let mut metadata = Map::new();
    metadata.insert(
        "generateName".into(),
        json!(format!("sealskin-{session_prefix}-")),
    );
    metadata.insert("labels".into(), Value::Object(labels));
    if !annotations.is_empty() {
        metadata.insert("annotations".into(), Value::Object(annotations));
    }
    if let Some(owner) = &plan.seen.owner {
        metadata.insert("ownerReferences".into(), json!([owner]));
    }
    Ok(json!({
        "apiVersion": "v1",
        "kind": "Pod",
        "metadata": merge(Some(&object_or_empty(template.get("metadata"))), &Value::Object(metadata)),
        "spec": merge(Some(&base), &Value::Object(spec)),
    }))
}
