// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! VPN gateways on Kubernetes, as the Python server's `vpn_kube` keeps them: a hub pod per profile
//! and endpoint, and a spoke beside every session.
//!
//! Pods have no internal network beside a gateway, and a session pod may land on any node, so the
//! gateway is a hub: a pod per profile and endpoint, owned by the server like a session pod, that
//! holds the one tunnel to the provider and a WireGuard interface of its own behind a ClusterIP
//! Service. A session pod gets a native sidecar from the same image (`spoke` mode,
//! [`crate::kubernetes::pods::pod_manifest`]) that connects to the hub over the pod network with a
//! key pair of its own. The hub's rendered files are a Secret the pod mounts: the profile's files,
//! the hub's private key, and the spokes' peers with their preshared keys, which the server also
//! adds to the running hub through `pods/exec`, the key on the command's stdin, so a session does
//! not wait on the kubelet's Secret sync. A spoke gets a preshared key only when the hub's image
//! takes one (its `peer` command answers), so neither end holds a key the other lacks. A hub that
//! failed or was evicted is created again over the same Secret and Service, so its spokes reconnect
//! with the keys they have. The hub's objects carry the server's instance in their names and
//! labels ([`super::kube::hub_name`]), so two servers in one namespace keep hubs of their own, and
//! an object under a hub's name that is another's is left alone (409).

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use base64::Engine as _;
use hyper::{Method, StatusCode};
use serde_json::{Map, Value, json};

use super::gateways::{
    ENDPOINT_LABEL, KEY_LABEL, MANAGED_LABEL, MANAGED_VALUE, ORPHAN_GRACE, PROFILE_LABEL, in_use,
    label_of, remote_tunnels, sessions_using, text,
};
use super::render;
use crate::kubernetes::{Kube, KubeError, instance_name};
use crate::provider::{INSTANCE_LABEL, LaunchError, Step};
use crate::server::App;

/// The hub's WireGuard port.
const HUB_PORT: u16 = 51820;
/// The component label of a hub's objects.
const COMPONENT: &str = "vpn-gateway";
/// The image's entrypoint, whose `peer` command adds a spoke with its preshared key on stdin.
const ENTRYPOINT: &str = "/usr/local/bin/sealskin-vpn";
/// Lines of a hub's log the server logs when the hub does not come up.
const LAST_WORDS: usize = 20;

/// Why a hub could not be had: an object under its name that is another's, the API server's
/// answer, or a refusal of the profile's.
enum Failure {
    Foreign(String),
    Kube(KubeError),
    Refused(LaunchError),
}

impl From<KubeError> for Failure {
    fn from(error: KubeError) -> Self {
        Self::Kube(error)
    }
}

impl std::fmt::Display for Failure {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Foreign(why) => formatter.write_str(why),
            Self::Kube(error) => write!(formatter, "{error}"),
            Self::Refused(LaunchError::Refused(_, detail) | LaunchError::Failed(detail)) => {
                formatter.write_str(detail)
            }
        }
    }
}

fn name(app: &App, key: &str) -> String {
    super::kube::hub_name(&instance_name(app), key)
}

fn labels(app: &App, key: &str, profile_id: &str, endpoint_id: &str) -> Value {
    json!({
        "app.kubernetes.io/name": "sealskin",
        "app.kubernetes.io/component": COMPONENT,
        INSTANCE_LABEL: instance_name(app),
        MANAGED_LABEL: MANAGED_VALUE,
        KEY_LABEL: key,
        PROFILE_LABEL: profile_id,
        ENDPOINT_LABEL: endpoint_id,
    })
}

fn selector(app: &App) -> String {
    format!(
        "{MANAGED_LABEL}={MANAGED_VALUE},{INSTANCE_LABEL}={}",
        instance_name(app)
    )
}

fn subnet_address(app: &App) -> String {
    super::kube::hub_address(&app.settings.vpn_hub_subnet).unwrap_or_default()
}

fn prefix_length(app: &App) -> String {
    app.settings
        .vpn_hub_subnet
        .trim()
        .split_once('/')
        .map_or_else(|| "32".to_owned(), |(_, prefix)| prefix.to_owned())
}

fn encode(text: &str) -> String {
    base64::engine::general_purpose::STANDARD.encode(text)
}

fn decode(data: &Value, name: &str) -> String {
    base64::engine::general_purpose::STANDARD
        .decode(data[name].as_str().unwrap_or_default())
        .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
        .unwrap_or_default()
}

/// The Secret, Pod, and Service of a hub; the pod takes the pull secrets, tolerations, and node
/// selector of `template`, the spec session pods start from, as session and export pods do.
fn manifests(
    app: &App,
    kube: &Kube,
    key: &str,
    record: &Map<String, Value>,
    endpoint: &Map<String, Value>,
    files: &indexmap::IndexMap<String, String>,
    template: &Value,
) -> (Value, Value, Value) {
    let name = name(app, key);
    let labels = labels(app, key, &text(record, "id"), &text(endpoint, "id"));
    let owner: Vec<Value> = kube.seen().owner.into_iter().collect();
    let data: Map<String, Value> = files
        .iter()
        .map(|(file, content)| (file.clone(), json!(encode(content))))
        .collect();
    let secret = json!({
        "apiVersion": "v1",
        "kind": "Secret",
        "metadata": { "name": name, "labels": labels, "ownerReferences": owner },
        "data": data,
    });
    let node_selector = match &template["nodeSelector"] {
        Value::Object(selector) if !selector.is_empty() => Value::Object(selector.clone()),
        _ => json!({ "kubernetes.io/os": "linux" }),
    };
    let mut pod = json!({
        "apiVersion": "v1",
        "kind": "Pod",
        "metadata": { "name": name, "labels": labels, "ownerReferences": owner },
        "spec": {
            "restartPolicy": "Always",
            "automountServiceAccountToken": false,
            "enableServiceLinks": false,
            "terminationGracePeriodSeconds": 5,
            "nodeSelector": node_selector,
            "containers": [{
                "name": "gateway",
                "image": crate::registries::mirror(&app.settings.vpn_image, &app.settings.image_mirrors),
                "args": ["hub"],
                "securityContext": { "capabilities": { "add": ["NET_ADMIN"] } },
                // A packet a session sends to the address of the node this hub runs on never leaves
                // it, so `direct` egress is held off it; the cluster names the node.
                "env": [{ "name": "NODE_ADDRESSES", "valueFrom": { "fieldRef": { "fieldPath": "status.hostIP" } } }],
                "readinessProbe": {
                    "exec": { "command": [ENTRYPOINT, "health"] },
                    "periodSeconds": 5,
                    "initialDelaySeconds": 5,
                    "failureThreshold": 2,
                },
                "volumeMounts": [
                    { "name": "profile", "mountPath": "/run/sealskin-vpn", "readOnly": true },
                    { "name": "tun", "mountPath": "/dev/net/tun" },
                ],
            }],
            "volumes": [
                { "name": "profile", "secret": { "secretName": name, "defaultMode": 0o400 } },
                { "name": "tun", "hostPath": { "path": "/dev/net/tun", "type": "CharDevice" } },
            ],
        },
    });
    for field in ["imagePullSecrets", "tolerations"] {
        if crate::users::truthy(template.get(field)) {
            pod["spec"][field] = template[field].clone();
        }
    }
    let service = json!({
        "apiVersion": "v1",
        "kind": "Service",
        "metadata": { "name": name, "labels": labels, "ownerReferences": owner },
        "spec": {
            "selector": { KEY_LABEL: key, INSTANCE_LABEL: instance_name(app) },
            "ports": [{ "name": "wireguard", "protocol": "UDP", "port": HUB_PORT, "targetPort": HUB_PORT }],
        },
    });
    (secret, pod, service)
}

fn ready(pod: &Value) -> bool {
    pod["status"]["conditions"]
        .as_array()
        .into_iter()
        .flatten()
        .any(|condition| condition["type"] == "Ready" && condition["status"] == "True")
}

/// Whether the hub's container failed again after a restart, which waiting longer does not mend.
fn crash_looping(pod: &Value) -> bool {
    pod["status"]["containerStatuses"]
        .as_array()
        .into_iter()
        .flatten()
        .any(|status| status["state"]["waiting"]["reason"] == "CrashLoopBackOff")
}

/// Whether a hub pod is going or has ended, and is to be created again.
fn ended(pod: &Value) -> bool {
    pod["metadata"]
        .get("deletionTimestamp")
        .is_some_and(|stamp| !stamp.is_null())
        || matches!(
            pod["status"]["phase"].as_str(),
            Some("Failed" | "Succeeded")
        )
}

/// The last lines of the hub's log: of the run that failed, when the container has restarted.
async fn last_words(kube: &Kube, name: &str, pod: &Value) -> Vec<String> {
    let restarted = pod["status"]["containerStatuses"]
        .as_array()
        .into_iter()
        .flatten()
        .any(|status| crate::users::truthy(status.get("restartCount")));
    let tail = LAST_WORDS.to_string();
    let path = format!("{}/log", kube.path("pods", name, ""));
    for previous in if restarted {
        &[true, false][..]
    } else {
        &[false][..]
    } {
        let mut query = vec![("container", "gateway"), ("tailLines", tail.as_str())];
        if *previous {
            query.push(("previous", "true"));
        }
        let Ok(log) = kube.text(&path, &query).await else {
            continue;
        };
        if !log.trim().is_empty() {
            return log.trim().lines().map(str::to_owned).collect();
        }
    }
    Vec::new()
}

/// A hub's object by name, none where there is none.
async fn own(app: &App, kube: &Kube, resource: &str, key: &str) -> Result<Option<Value>, Failure> {
    let name = name(app, key);
    let Some(found) = kube.get(resource, &name).await? else {
        return Ok(None);
    };
    let labels = &found["metadata"]["labels"];
    if labels[INSTANCE_LABEL].as_str() != Some(instance_name(app).as_str())
        || labels[KEY_LABEL].as_str() != Some(key)
    {
        return Err(Failure::Foreign(format!(
            "{resource}/{name} in the namespace is not this server's VPN hub."
        )));
    }
    Ok(Some(found))
}

async fn delete(kube: &Kube, resource: &str, name: &str) -> Result<(), KubeError> {
    match kube
        .request(
            Method::DELETE,
            &kube.path(resource, name, ""),
            &[("gracePeriodSeconds", "5")],
            None,
        )
        .await
    {
        Err(error) if !error.is(404) => Err(error),
        _ => Ok(()),
    }
}

/// Delete a hub's pod and wait until its name is free, keeping its Secret and Service.
async fn remove_pod(app: &App, kube: &Kube, key: &str) -> Result<(), KubeError> {
    let name = name(app, key);
    delete(kube, "pods", &name).await?;
    let deadline = tokio::time::Instant::now()
        + std::time::Duration::from_secs_f64(kube.waits.hub_gone.max(0.0));
    while tokio::time::Instant::now() < deadline && kube.get("pods", &name).await?.is_some() {
        tokio::time::sleep(kube.waits.poll_gone).await;
    }
    Ok(())
}

/// Block until the hub pod is ready, or report why it is not: a hub that crash-loops is given up
/// at once, and the last lines of its failed run are logged.
async fn wait_ready(
    app: &App,
    kube: &Kube,
    key: &str,
    record: &Map<String, Value>,
    endpoint: &Map<String, Value>,
) -> Result<Value, Failure> {
    let name = name(app, key);
    let deadline = tokio::time::Instant::now()
        + std::time::Duration::from_secs_f64(kube.waits.hub_ready.max(0.0));
    let mut pod = json!({});
    while tokio::time::Instant::now() < deadline {
        pod = kube.get("pods", &name).await?.unwrap_or_else(|| json!({}));
        if ready(&pod) {
            return Ok(pod);
        }
        if matches!(
            pod["status"]["phase"].as_str(),
            Some("Failed" | "Succeeded")
        ) || crash_looping(&pod)
        {
            break;
        }
        tokio::time::sleep(kube.waits.poll).await;
    }
    let lines = last_words(kube, &name, &pod).await;
    let reason = super::gateways::reason_of(&lines)
        .filter(|line| !line.is_empty())
        .map(str::to_owned)
        .or_else(|| {
            pod["status"]["reason"]
                .as_str()
                .filter(|reason| !reason.is_empty())
                .map(str::to_owned)
        })
        .unwrap_or_else(|| "the hub pod did not become ready".into());
    log::error!(
        "VPN hub {name} for '{}' ({}) did not come up: {reason}\n{}",
        text(record, "name"),
        text(endpoint, "label"),
        lines.join("\n")
    );
    if in_use(app, key) > 0 {
        // Sessions keep their keys for the hub; the next launch or reconcile pass brings the pod back.
        remove_pod(app, kube, key).await?;
    } else {
        teardown(app, kube, key).await;
    }
    Err(Failure::Refused(LaunchError::Refused(
        StatusCode::BAD_GATEWAY,
        format!(
            "The VPN '{}' ({}) did not connect: {reason}",
            text(record, "name"),
            text(endpoint, "label")
        ),
    )))
}

/// The hub's Secret, its Service's address, and its public key, what is missing of the hub
/// created; a pod that ended is created again over the Secret it had, so the spokes keep their
/// keys.
async fn ensure_hub(
    app: &Arc<App>,
    kube: &Kube,
    record: &Map<String, Value>,
    endpoint: &Map<String, Value>,
    key: &str,
    step: &Step,
) -> Result<(Value, String, String), Failure> {
    let name = name(app, key);
    let mut secret = own(app, kube, "secrets", key).await?;
    let mut pod = own(app, kube, "pods", key).await?;
    if let Some(found) = pod.as_ref().filter(|found| ended(found)) {
        let phase = found["status"]["phase"]
            .as_str()
            .filter(|phase| !phase.is_empty())
            .unwrap_or("going");
        log::info!("The VPN hub {name} is {phase}; starting it again with its keys.");
        remove_pod(app, kube, key).await?;
        pod = None;
    }
    if secret.is_none() {
        super::gateways::claim(app, record, endpoint)
            .await
            .map_err(Failure::Refused)?;
        let (private, public) = super::kube::keypair()
            .map_err(|_| Failure::Refused(LaunchError::Failed("no key was made".into())))?;
        let hub = subnet_address(app);
        let mut files = render::render(
            record,
            endpoint,
            &hub,
            &[],
            &app.node_id,
            &app.settings.store_key,
        )
        .map_err(|unusable| {
            Failure::Refused(LaunchError::Refused(
                StatusCode::SERVICE_UNAVAILABLE,
                unusable.0,
            ))
        })?;
        let env = files.entry("env".into()).or_default();
        env.push_str(&format!(
            "HUB_ADDRESS={hub}/{}\nHUB_PORT={HUB_PORT}\nLOCAL_CIDRS={}\n",
            prefix_length(app),
            app.settings.vpn_local_cidrs
        ));
        files.insert("hub.key".into(), format!("{private}\n"));
        files.insert("hub.pub".into(), format!("{public}\n"));
        files.insert("peers".into(), String::new());
        let (manifest, _, _) = manifests(app, kube, key, record, endpoint, &files, &json!({}));
        secret = Some(
            kube.request(
                Method::POST,
                &kube.path("secrets", "", ""),
                &[],
                Some((&manifest, "application/json")),
            )
            .await?,
        );
    }
    if pod.is_none() {
        step(
            "vpn",
            &[
                ("vpn", &text(record, "name")),
                ("endpoint", &text(endpoint, "label")),
            ],
        );
        let template = crate::kubernetes::sessions::session_template(app, kube, false)
            .await
            .map_err(|failure| Failure::Kube(failure.into()))?;
        let (_, manifest, service) = manifests(
            app,
            kube,
            key,
            record,
            endpoint,
            &indexmap::IndexMap::new(),
            &template["spec"],
        );
        if own(app, kube, "services", key).await?.is_none() {
            kube.request(
                Method::POST,
                &kube.path("services", "", ""),
                &[],
                Some((&service, "application/json")),
            )
            .await?;
        }
        kube.request(
            Method::POST,
            &kube.path("pods", "", ""),
            &[],
            Some((&manifest, "application/json")),
        )
        .await?;
        log::info!(
            "Started the VPN hub {name} for '{}' ({}).",
            text(record, "name"),
            text(endpoint, "label")
        );
    }
    let Some(service) = own(app, kube, "services", key).await? else {
        return Err(Failure::Refused(LaunchError::Refused(
            StatusCode::INTERNAL_SERVER_ERROR,
            "The VPN hub has no Service.".into(),
        )));
    };
    let secret = secret.unwrap_or_default();
    let public = decode(&secret["data"], "hub.pub").trim().to_owned();
    let address = service["spec"]["clusterIP"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    Ok((secret, address, public))
}

/// Keep the hub's peers and their preshared keys in its Secret, for the next time it starts.
async fn set_peers(
    app: &App,
    kube: &Kube,
    key: &str,
    peers: &BTreeMap<String, String>,
    psks: &BTreeMap<String, String>,
) -> Result<(), KubeError> {
    let content: String = peers
        .iter()
        .map(|(public, address)| format!("{public} {address}/32\n"))
        .collect();
    let keys: String = psks
        .iter()
        .filter(|(public, _)| peers.contains_key(*public))
        .map(|(public, psk)| format!("{public} {psk}\n"))
        .collect();
    let patch = json!({ "data": { "peers": encode(&content), "psks": encode(&keys) } });
    kube.request(
        Method::PATCH,
        &kube.path("secrets", &name(app, key), ""),
        &[],
        Some((&patch, "application/merge-patch+json")),
    )
    .await
    .map(|_| ())
}

/// The spokes of the hub's Secret, by public key, and their addresses.
fn peers_of(secret: &Value) -> BTreeMap<String, String> {
    decode(&secret["data"], "peers")
        .lines()
        .filter_map(|line| {
            let (public, address) = line.split_once(' ')?;
            (!public.is_empty() && !address.is_empty()).then(|| {
                (
                    public.to_owned(),
                    address.split('/').next().unwrap_or_default().to_owned(),
                )
            })
        })
        .collect()
}

/// The preshared keys of the hub's spokes that have one, by public key.
fn psks_of(secret: &Value) -> BTreeMap<String, String> {
    decode(&secret["data"], "psks")
        .lines()
        .filter_map(|line| {
            let (public, psk) = line.split_once(' ')?;
            (!public.is_empty() && !psk.is_empty())
                .then(|| (public.to_owned(), psk.trim().to_owned()))
        })
        .collect()
}

/// Whether the hub pod's image adds a spoke with a preshared key: its `peer` command answers. Only
/// a yes is kept, so an exec that failed for another reason leaves that spoke without a key and
/// the next one asks again.
async fn takes_psk(app: &App, kube: &Kube, key: &str, pod: &Value) -> bool {
    let name = name(app, key);
    let uid = pod["metadata"]["uid"]
        .as_str()
        .filter(|uid| !uid.is_empty())
        .map_or_else(|| name.clone(), str::to_owned);
    let held = |kube: &Kube| {
        kube.takes_psk
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .contains(&uid)
    };
    if held(kube) {
        return true;
    }
    if kube
        .exec(&name, "gateway", &[ENTRYPOINT, "peer"], None)
        .await
        .is_err()
    {
        log::info!("The VPN hub {name} did not take a preshared key; its new spoke has none.");
        return false;
    }
    kube.takes_psk
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .insert(uid);
    true
}

/// The spoke addresses the sessions of this node hold on a hub.
fn spokes_in_use(app: &App, key: &str) -> Vec<String> {
    app.sessions
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .values()
        .filter(|session| session["vpn"]["key"].as_str() == Some(key))
        .filter_map(|session| session["vpn"]["spoke_address"].as_str())
        .filter(|address| !address.is_empty())
        .map(str::to_owned)
        .collect()
}

/// What a session pod's spoke needs, the hub started where it is not running: the gateway's
/// `key`, the spoke's `spoke_public_key` and `spoke_address`, and `spoke`, the environment of the
/// sidecar, with `SPOKE_PRESHARED_KEY` when the hub takes one. `who` is what the spoke is for,
/// which gives it its address.
///
/// # Errors
///
/// 409 at the profile's cap or where another server's object holds the hub's name, 502 when the
/// hub does not come up, 503 when the profile's secrets cannot be read, 500 for the API server's
/// refusals.
pub async fn acquire(
    app: &Arc<App>,
    kube: &Kube,
    record: &Map<String, Value>,
    endpoint: &Map<String, Value>,
    who: &str,
    step: &Step,
) -> Result<Value, LaunchError> {
    let key = render::key_for(&text(record, "id"), &text(endpoint, "id"));
    let joined = async {
        let (secret, service_ip, hub_public) =
            ensure_hub(app, kube, record, endpoint, &key, step).await?;
        let pod = wait_ready(app, kube, &key, record, endpoint).await?;
        let (private, public) = super::kube::keypair()
            .map_err(|_| Failure::Refused(LaunchError::Failed("no key was made".into())))?;
        let mut peers = peers_of(&secret);
        let mut psks = psks_of(&secret);
        let mut taken = spokes_in_use(app, &key);
        taken.extend(peers.values().cloned());
        let address = super::kube::spoke_address(&app.settings.vpn_hub_subnet, who, &taken)
            .map_err(|why| Failure::Refused(LaunchError::Failed(why)))?;
        peers.insert(public.clone(), address.clone());
        let psk = if takes_psk(app, kube, &key, &pod).await {
            super::kube::preshared_key()
                .map_err(|_| Failure::Refused(LaunchError::Failed("no key was made".into())))?
        } else {
            String::new()
        };
        if !psk.is_empty() {
            psks.insert(public.clone(), psk.clone());
        }
        // The Secret first, so a hub that restarts before the spoke is added live still has it.
        set_peers(app, kube, &key, &peers, &psks).await?;
        let hub = name(app, &key);
        let allowed = format!("{address}/32");
        if psk.is_empty() {
            kube.exec(
                &hub,
                "gateway",
                &[
                    "wg",
                    "set",
                    "hub0",
                    "peer",
                    &public,
                    "allowed-ips",
                    &allowed,
                ],
                None,
            )
            .await?;
        } else {
            kube.exec(
                &hub,
                "gateway",
                &[ENTRYPOINT, "peer", &public, &allowed],
                Some(&format!("{psk}\n")),
            )
            .await?;
        }
        Ok::<_, Failure>((private, public, address, psk, service_ip, hub_public))
    }
    .await;
    let (private, public, address, psk, service_ip, hub_public) = match joined {
        Ok(joined) => joined,
        Err(Failure::Refused(refused)) => return Err(refused),
        Err(Failure::Foreign(why)) => return Err(LaunchError::Refused(StatusCode::CONFLICT, why)),
        Err(Failure::Kube(error)) => {
            return Err(LaunchError::Refused(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("Kubernetes error at the VPN hub: {error}"),
            ));
        }
    };
    let mut spoke = json!({
        "SPOKE_PRIVATE_KEY": private,
        "SPOKE_ADDRESS": format!("{address}/32"),
        "HUB_PUBLIC_KEY": hub_public,
        "HUB_ENDPOINT": format!("{service_ip}:{HUB_PORT}"),
        "HUB_ADDRESS": subnet_address(app),
        "LOCAL_CIDRS": app.settings.vpn_local_cidrs,
    });
    if !psk.is_empty() {
        spoke["SPOKE_PRESHARED_KEY"] = json!(psk);
    }
    Ok(json!({ "key": key, "spoke_public_key": public, "spoke_address": address, "spoke": spoke }))
}

/// Take a session's spoke off its hub, and the hub down once no session or launch of this node
/// uses it.
pub async fn release(app: &App, kube: &Kube, info: &Value) {
    let Some(key) = info["key"].as_str().filter(|key| !key.is_empty()) else {
        return;
    };
    if let Some(public) = info["spoke_public_key"]
        .as_str()
        .filter(|public| !public.is_empty())
    {
        let taken = async {
            if let Some(secret) = own(app, kube, "secrets", key).await? {
                let mut peers = peers_of(&secret);
                peers.remove(public);
                set_peers(app, kube, key, &peers, &psks_of(&secret)).await?;
            }
            kube.exec(
                &name(app, key),
                "gateway",
                &["wg", "set", "hub0", "peer", public, "remove"],
                None,
            )
            .await?;
            Ok::<_, Failure>(())
        }
        .await;
        if let Err(failure) = taken {
            log::info!(
                "Could not take the spoke off the VPN hub {}: {failure}",
                name(app, key)
            );
        }
    }
    if in_use(app, key) == 0 {
        teardown(app, kube, key).await;
    }
}

/// Delete a hub's pod, Service, and Secret; a part already gone is not an error, another
/// server's is left alone.
pub async fn teardown(app: &App, kube: &Kube, key: &str) {
    for resource in ["pods", "services", "secrets"] {
        let removed = async {
            if own(app, kube, resource, key).await?.is_some() {
                delete(kube, resource, &name(app, key)).await?;
            }
            Ok::<_, Failure>(())
        }
        .await;
        match removed {
            Ok(()) => {}
            Err(Failure::Foreign(why)) => log::warn!("Not deleting {why}"),
            Err(failure) => log::error!(
                "Could not delete the VPN hub's {resource} {}: {failure}",
                name(app, key)
            ),
        }
    }
}

/// The profile and endpoint of every hub a session of this node leaves through, by key.
fn hubs_in_use(app: &App) -> BTreeMap<String, (String, String)> {
    let mut found = BTreeMap::new();
    for session in app
        .sessions
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .values()
    {
        let entries = session["container_registry"]
            .as_object()
            .into_iter()
            .flatten()
            .map(|(_, entry)| &entry["vpn"]);
        for info in std::iter::once(&session["vpn"]).chain(entries) {
            let field = |name: &str| info[name].as_str().filter(|value| !value.is_empty());
            if let (Some(key), Some(profile), Some(endpoint)) =
                (field("key"), field("profile"), field("endpoint"))
            {
                found.insert(key.to_owned(), (profile.to_owned(), endpoint.to_owned()));
            }
        }
    }
    found
}

/// Keep the hubs of this node in step with its sessions: a hub no session or launch uses is
/// taken down once it has been there for the orphan grace; one whose sessions still exist and
/// whose pod failed or is gone gets its pod again, over the Secret and Service it has, without
/// waiting for it.
pub async fn reconcile(app: &Arc<App>, kube: &Kube) {
    let pods = match kube
        .request(
            Method::GET,
            &kube.path("pods", "", ""),
            &[("labelSelector", &selector(app))],
            None,
        )
        .await
    {
        Ok(pods) => pods,
        Err(error) => {
            log::warn!("Could not list the VPN hubs: {error}");
            return;
        }
    };
    let cutoff = crate::running::now() - ORPHAN_GRACE;
    let used = hubs_in_use(app);
    let mut seen = BTreeSet::new();
    for pod in pods["items"].as_array().into_iter().flatten() {
        let Some(key) = pod["metadata"]["labels"][KEY_LABEL]
            .as_str()
            .filter(|key| !key.is_empty())
        else {
            continue;
        };
        seen.insert(key.to_owned());
        let created = pod["metadata"]["creationTimestamp"]
            .as_str()
            .and_then(crate::provider::epoch)
            .unwrap_or(f64::MAX);
        if in_use(app, key) == 0 && created < cutoff {
            log::info!(
                "Taking down the VPN hub {}, which no session uses.",
                pod["metadata"]["name"].as_str().unwrap_or_default()
            );
            teardown(app, kube, key).await;
        } else if let Some((profile, endpoint)) = used.get(key).filter(|_| ended(pod)) {
            restore(app, kube, key, profile, endpoint).await;
        }
    }
    for (key, (profile, endpoint)) in &used {
        if !seen.contains(key) {
            restore(app, kube, key, profile, endpoint).await;
        }
    }
}

/// Create the pod of a hub again for the sessions that leave through it, when its profile is
/// still there.
async fn restore(app: &Arc<App>, kube: &Kube, key: &str, profile_id: &str, endpoint_id: &str) {
    let record = app
        .vpn
        .read()
        .get(profile_id)
        .and_then(Value::as_object)
        .cloned();
    let endpoint = record
        .as_ref()
        .and_then(|record| super::endpoint_of(record, endpoint_id));
    let (Some(record), Some(endpoint)) = (record, endpoint) else {
        log::warn!(
            "The VPN hub {} has sessions but its profile is gone; leaving it.",
            name(app, key)
        );
        return;
    };
    let lock = app.gateways.lock(key);
    let _held = lock.lock().await;
    let restored = async {
        if let Some(pod) = own(app, kube, "pods", key).await?
            && !ended(&pod)
        {
            return Ok(());
        }
        log::info!(
            "Starting the VPN hub {} again for the sessions that use it.",
            name(app, key)
        );
        ensure_hub(app, kube, &record, &endpoint, key, &|_: &str,
                                                         _: &[(
            &str,
            &str,
        )]| {})
        .await
        .map(|_| ())
    }
    .await;
    if let Err(failure) = restored {
        log::error!(
            "Could not start the VPN hub {} again: {failure}",
            name(app, key)
        );
    }
}

/// The hubs of a profile, each one connection to the provider, with those the other nodes report.
pub async fn tunnels(app: &App, kube: &Kube, record: &Map<String, Value>) -> Vec<Value> {
    let profile_id = text(record, "id");
    let wanted = format!("{},{PROFILE_LABEL}={profile_id}", selector(app));
    let Ok(pods) = kube
        .request(
            Method::GET,
            &kube.path("pods", "", ""),
            &[("labelSelector", &wanted)],
            None,
        )
        .await
    else {
        return Vec::new();
    };
    let sessions = app
        .sessions
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    let mut found: Vec<Value> = pods["items"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|pod| {
            pod["metadata"]
                .get("deletionTimestamp")
                .is_none_or(Value::is_null)
        })
        .map(|pod| {
            let labels = &pod["metadata"]["labels"];
            let endpoint_id = labels[ENDPOINT_LABEL].as_str().unwrap_or_default();
            let state = if ready(pod) {
                "healthy".to_owned()
            } else {
                pod["status"]["phase"]
                    .as_str()
                    .unwrap_or_default()
                    .to_lowercase()
            };
            json!({
                "endpoint": endpoint_id,
                "label": label_of(record, endpoint_id),
                "node": app.node_name,
                "sessions": sessions_using(&sessions, labels[KEY_LABEL].as_str().unwrap_or_default()),
                "state": state,
            })
        })
        .collect();
    found.extend(remote_tunnels(app, record));
    found
}

#[cfg(test)]
mod tests;
