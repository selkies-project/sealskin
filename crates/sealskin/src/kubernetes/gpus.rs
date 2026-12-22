// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The GPUs sessions on Kubernetes may request, as the Python server's provider offers them.
//!
//! The options of `kubernetes_gpu_options` and the PodTemplates labelled `sealskin.app/gpu` are
//! the options when there are any, each carrying what its GPU needs (a device plugin resource or a
//! DRA claim, node placement); [`refresh`] reads them again whenever the options are offered or
//! used, and an option of the setting takes the place of a PodTemplate of its name. Otherwise, as
//! nodes are cluster-scoped: the GPU resources schedulable nodes advertise or DRA device classes
//! map, when the server may list them; else those the namespace's quota grants; else the GPUs of
//! the server's own node. Resources a quota covering session pods caps at zero are left out, GPUs
//! handed to virtual machines are skipped, and nodes labelled with their GPUs' model are offered
//! per model. The cluster is scanned once, when the templates are first found missing; the options
//! offered stand when the templates cannot be listed for any reason but the Role withholding them,
//! so an API server that is slow or restarting neither holds up the launcher nor swaps the
//! templates for the scanned GPUs.

use std::collections::{BTreeMap, BTreeSet};

use hyper::Method;
use serde_json::{Map, Value, json};

use super::pods::{gpu_type, product_label, quota_applies};
use super::{Kube, KubeError};
use crate::launch::python_str;
use crate::server::{App, Gpu};

/// The label of the PodTemplates that are the namespace's GPU options, valued with the GPU's
/// kernel driver.
pub const GPU_TEMPLATE_LABEL: &str = "sealskin.app/gpu";
/// Seconds the GPU PodTemplates may take to list before the options offered stand as they are.
const TEMPLATES_SECONDS: f64 = 5.0;
/// Node label the NVIDIA GPU Operator sets when a node's GPUs serve virtual machines.
const NVIDIA_WORKLOAD_LABEL: &str = "nvidia.com/gpu.workload.config";
/// Where NVIDIA's driver lists the GPUs it holds.
const NVIDIA_GPUS_DIR: &str = "/proc/driver/nvidia/gpus";

/// The device plugin resource of a render node's driver, for the server's own node.
fn driver_resource(driver: &str) -> Option<&'static str> {
    match driver {
        "nvidia" => Some("nvidia.com/gpu"),
        "amdgpu" => Some("amd.com/gpu"),
        "i915" => Some("gpu.intel.com/i915"),
        "xe" => Some("gpu.intel.com/xe"),
        _ => None,
    }
}

/// The resources of the GPUs this node holds: its render nodes' drivers, and NVIDIA's GPUs, which
/// often have no render node on a headless node.
#[must_use]
pub fn local_resources() -> Vec<String> {
    resources_of(
        &crate::server::render_nodes(),
        std::path::Path::new(NVIDIA_GPUS_DIR),
    )
}

/// The resources of the render nodes `render`, and NVIDIA's where its driver lists a GPU in
/// `nvidia_gpus`.
pub(crate) fn resources_of(
    render: &[crate::server::Gpu],
    nvidia_gpus: &std::path::Path,
) -> Vec<String> {
    let mut local: Vec<String> = render
        .iter()
        .filter_map(|gpu| driver_resource(&gpu.driver).map(str::to_owned))
        .collect();
    if std::fs::read_dir(nvidia_gpus).is_ok_and(|mut entries| entries.next().is_some()) {
        local.push("nvidia.com/gpu".into());
    }
    local
}

fn offered(app: &App, found: Vec<Value>) -> Vec<Gpu> {
    let named: Vec<String> = app
        .settings
        .node_gpus
        .split(',')
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(str::to_owned)
        .collect();
    found
        .into_iter()
        .filter(|gpu| named.is_empty() || named.iter().any(|name| gpu["device"] == name.as_str()))
        .map(|gpu| Gpu {
            device: python_str(&gpu["device"]),
            driver: python_str(&gpu["driver"]),
            model: None,
            index: None,
            offered: gpu.as_object().cloned(),
        })
        .collect()
}

fn offer(app: &App, gpus: Vec<Gpu>) {
    *app.gpus
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = gpus;
}

/// Offer the GPUs sessions can request, the cluster scanned anew where there are no options.
///
/// # Errors
///
/// The API server could not be reached while scanning.
pub async fn detect(app: &App, kube: &Kube) -> Result<(), KubeError> {
    *kube.scanned.lock().await = None;
    refresh(app, kube).await
}

/// Offer the GPU options of `kubernetes_gpu_options` and the namespace's GPU PodTemplates, else
/// the scanned GPUs.
///
/// # Errors
///
/// The API server could not be reached while scanning.
pub async fn refresh(app: &App, kube: &Kube) -> Result<(), KubeError> {
    refresh_with(app, kube, local_resources).await
}

pub(crate) async fn refresh_with(
    app: &App,
    kube: &Kube,
    local: impl FnOnce() -> Vec<String>,
) -> Result<(), KubeError> {
    let listed = kube
        .request_within(
            Method::GET,
            &kube.path("podtemplates", "", ""),
            &[("labelSelector", GPU_TEMPLATE_LABEL)],
            None,
            TEMPLATES_SECONDS,
        )
        .await;
    let templates = match listed {
        Ok(found) => found["items"].as_array().cloned().unwrap_or_default(),
        Err(error) if error.is(403) => Vec::new(),
        Err(error) => {
            log::warn!(
                "Keeping the GPU options offered: the GPU PodTemplates could not be listed ({error})."
            );
            return Ok(());
        }
    };
    let own = super::sessions::gpu_options(app, kube);
    let own_names: BTreeSet<String> = own
        .iter()
        .map(|option| python_str(&option["name"]))
        .collect();
    let mut found: Vec<Value> = own
        .iter()
        .map(|option| json!({ "device": option["name"], "driver": option["driver"], "option": option["name"] }))
        .collect();
    for template in &templates {
        let name = python_str(&template["metadata"]["name"]);
        if own_names.contains(&name) {
            continue;
        }
        let driver = template["metadata"]["labels"][GPU_TEMPLATE_LABEL]
            .as_str()
            .filter(|driver| !driver.is_empty())
            .unwrap_or("gpu");
        found.push(json!({ "device": name, "driver": driver, "template": name }));
    }
    if !found.is_empty() {
        found.sort_by_key(|gpu| (python_str(&gpu["device"]), python_str(&gpu["driver"])));
        let typed: Vec<Value> = found
            .into_iter()
            .map(|mut gpu| {
                let kind = if gpu["driver"] == "nvidia" {
                    "nvidia"
                } else {
                    "dri3"
                };
                gpu["type"] = json!(kind);
                gpu
            })
            .collect();
        let count = typed.len();
        let devices: Vec<String> = typed.iter().map(|gpu| python_str(&gpu["device"])).collect();
        let gpus = offered(app, typed);
        let before: Vec<Option<Map<String, Value>>> = app
            .gpus
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .map(|gpu| gpu.offered.clone())
            .collect();
        if gpus
            .iter()
            .map(|gpu| gpu.offered.clone())
            .collect::<Vec<_>>()
            != before
        {
            log::info!(
                "Offering {count} GPU option(s): {}",
                crate::config_store::python_str(&serde_json::json!(devices))
            );
        }
        offer(app, gpus);
        return Ok(());
    }
    let mut scanned = kube.scanned.lock().await;
    if scanned.is_none() {
        let found = scan(app, kube, local).await?;
        let devices: Vec<String> = found.iter().map(|gpu| python_str(&gpu["device"])).collect();
        log::info!(
            "Detected {} GPU type(s): {}",
            found.len(),
            crate::config_store::python_str(&serde_json::json!(devices))
        );
        *scanned = Some(found);
    }
    offer(app, offered(app, scanned.clone().unwrap_or_default()));
    Ok(())
}

/// The GPUs the cluster's nodes and device classes, the quota, or this node offer.
async fn scan(
    app: &App,
    kube: &Kube,
    local: impl FnOnce() -> Vec<String>,
) -> Result<Vec<Value>, KubeError> {
    let session = super::sessions::session_template(app, kube, false)
        .await
        .map_err(KubeError::from)?;
    let session = &session["spec"];
    let quotas = match kube
        .request(Method::GET, &kube.path("resourcequotas", "", ""), &[], None)
        .await
    {
        Ok(found) => found["items"].as_array().cloned().unwrap_or_default(),
        Err(error) if error.status.is_some() => Vec::new(),
        Err(error) => return Err(error),
    };
    let mut hard: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    static SCOPE: std::sync::LazyLock<regex::Regex> =
        std::sync::LazyLock::new(|| regex::Regex::new(r"^(requests|limits)\.").expect("a pattern"));
    for quota in quotas.iter().filter(|quota| quota_applies(quota, session)) {
        let caps = match &quota["status"]["hard"] {
            Value::Object(caps) if !caps.is_empty() => caps.clone(),
            _ => quota["spec"]["hard"]
                .as_object()
                .cloned()
                .unwrap_or_default(),
        };
        for (key, value) in caps {
            hard.entry(SCOPE.replace(&key, "").into_owned())
                .or_default()
                .insert(python_str(&value));
        }
    }
    let nodes = match kube.request(Method::GET, "/api/v1/nodes", &[], None).await {
        Ok(found) => Some(found["items"].as_array().cloned().unwrap_or_default()),
        Err(error) if error.status.is_some() => {
            log::info!("Cannot list nodes ({}).", error.message);
            None
        }
        Err(error) => return Err(error),
    };
    let mut found: Vec<(String, Option<String>)> = Vec::new();
    for node in nodes.iter().flatten() {
        let labels = &node["metadata"]["labels"];
        let workload = labels[NVIDIA_WORKLOAD_LABEL]
            .as_str()
            .unwrap_or("container");
        if crate::users::truthy(node["spec"].get("unschedulable")) || workload != "container" {
            continue;
        }
        for (resource, amount) in node["status"]["allocatable"]
            .as_object()
            .into_iter()
            .flatten()
        {
            let amount = python_str(amount);
            let Some((_, driver)) = gpu_type(resource) else {
                continue;
            };
            if !amount.is_empty()
                && amount.chars().all(|ch| ch.is_ascii_digit())
                && amount.parse::<u64>().is_ok_and(|count| count > 0)
            {
                let product = product_label(&driver)
                    .and_then(|label| labels[label].as_str())
                    .map(str::to_owned);
                found.push((resource.clone(), product));
            }
        }
    }
    match &nodes {
        Some(_) => {
            let classes = match kube
                .request(
                    Method::GET,
                    "/apis/resource.k8s.io/v1/deviceclasses",
                    &[],
                    None,
                )
                .await
            {
                Ok(found) => found["items"].as_array().cloned().unwrap_or_default(),
                Err(error) if error.status.is_some() => Vec::new(),
                Err(error) => return Err(error),
            };
            // A DRA driver's class that pods request as an extended resource.
            found.extend(
                classes
                    .iter()
                    .map(|class| python_str(&class["spec"]["extendedResourceName"]))
                    .filter(|name| gpu_type(name).is_some())
                    .map(|name| (name, None)),
            );
        }
        None => {
            let granted: Vec<(String, Option<String>)> = hard
                .iter()
                .filter(|(resource, values)| gpu_type(resource).is_some() && !values.contains("0"))
                .map(|(resource, _)| (resource.clone(), None))
                .collect();
            found = if granted.is_empty() {
                local()
                    .into_iter()
                    .map(|resource| (resource, None))
                    .collect()
            } else {
                granted
            };
        }
    }
    let mut gpus: BTreeMap<String, Value> = BTreeMap::new();
    for (resource, product) in found {
        if hard
            .get(&resource)
            .is_some_and(|values| values.contains("0"))
        {
            continue;
        }
        let Some((kind, driver)) = gpu_type(&resource) else {
            continue;
        };
        let device = match &product {
            Some(product) => format!("{resource}/{product}"),
            None => resource.clone(),
        };
        let mut selector = Map::new();
        if let (Some(product), Some(label)) = (&product, product_label(&driver)) {
            selector.insert(label.into(), json!(product));
        }
        gpus.insert(
            device.clone(),
            json!({
                "device": device,
                "driver": driver,
                "type": kind,
                "resource": resource,
                "node_selector": selector,
            }),
        );
    }
    Ok(gpus.into_values().collect())
}

/// The GPUs sessions can request now, read again on Kubernetes, as `_gpu_list` answers them.
pub async fn listed(app: &App) -> Vec<Gpu> {
    if super::selected(&app.settings.default_provider) {
        match super::kube(app) {
            Ok(kube) => {
                if let Err(error) = refresh(app, kube).await {
                    log::error!("The GPUs were not read again: {error}");
                }
            }
            Err(error) => log::error!("The GPUs were not read again: {error}"),
        }
    }
    app.gpus
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone()
}
