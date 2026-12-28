// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Session pods: the server's own pod read at the start, the templates a session pod is laid
//! over, and a pod's launch, readiness, and end, as the Python server's provider runs them.
//!
//! A launch lays the session template (the PodTemplate `<owner>-session` under the session
//! overlay), the PodTemplate the application's template names, the overlay it holds, and the GPU
//! option's PodTemplate or overlay over one another in that order, so the GPU a user picked wins
//! over the application's defaults. A VPN session's spoke keys go into a Secret of its own before
//! the pod is made, owned by the server until the pod owns it.

use hyper::{Method, StatusCode};
use serde_json::{Map, Value, json};

use super::pods::{self, Plan, SPOKE_SECRETS, container_state, overlay, spoke_secret_name};
use super::{Kube, KubeError, Seen, instance_name};
use crate::provider::{Instance, LaunchError, Room, Step};
use crate::server::App;

/// Waiting reasons a pod does not get past.
pub const FATAL_WAITING_REASONS: [&str; 5] = [
    "CreateContainerConfigError",
    "CreateContainerError",
    "ErrImageNeverPull",
    "InvalidImageName",
    "RunContainerError",
];
/// Waiting reasons of an image that cannot be pulled, retried for a while.
const PULL_WAITING_REASONS: [&str; 2] = ["ErrImagePull", "ImagePullBackOff"];
/// Seconds an unreferenced pod may belong to a launch still in progress: a pod's scheduling and
/// pull, and the readiness check after.
pub const ORPHAN_GRACE: f64 = 900.0 + crate::provider::ORPHAN_GRACE;

/// Why a step of the provider failed: the API server's answer, or a refusal the client is told as
/// it is.
#[derive(Debug)]
pub enum Failure {
    /// The API server refused, or could not be reached.
    Kube(KubeError),
    /// An `HTTPException` of the provider's.
    Refused(StatusCode, String),
}

impl From<KubeError> for Failure {
    fn from(error: KubeError) -> Self {
        Self::Kube(error)
    }
}

impl From<Failure> for KubeError {
    fn from(failure: Failure) -> Self {
        match failure {
            Failure::Kube(error) => error,
            Failure::Refused(status, message) => Self {
                status: Some(status.as_u16()),
                message,
            },
        }
    }
}

fn refused(status: StatusCode, detail: impl Into<String>) -> Failure {
    Failure::Refused(status, detail.into())
}

/// The pod template of the namespace's PodTemplate `name`, none without one or the Role to read
/// it.
///
/// # Errors
///
/// Any other error status, or no answer.
pub async fn read_pod_template(kube: &Kube, name: &str) -> Result<Option<Value>, KubeError> {
    match kube
        .request(Method::GET, &kube.path("podtemplates", name, ""), &[], None)
        .await
    {
        Ok(found) => Ok(Some(match found.get("template") {
            Some(Value::Object(template)) if !template.is_empty() => {
                Value::Object(template.clone())
            }
            _ => json!({}),
        })),
        Err(error) if error.is(403) || error.is(404) => Ok(None),
        Err(error) => Err(error),
    }
}

/// `kubernetes_session_overlay`, the pod overlay under every session pod; with `strict`, a setting
/// [`crate::pod_overlays`] refuses stops the launch (500), otherwise it is logged and nothing is
/// laid.
///
/// # Errors
///
/// A refused setting, when `strict`.
pub fn session_overlay(app: &App, strict: bool) -> Result<Value, Failure> {
    match crate::pod_overlays::parse_overlay(
        &app.settings.kubernetes_session_overlay,
        "kubernetes_session_overlay",
    ) {
        Ok(found) => Ok(found),
        Err(why) if strict => Err(refused(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("The session overlay is refused: {why}"),
        )),
        Err(why) => {
            log::error!("Laying no session overlay: {why}");
            Ok(json!({}))
        }
    }
}

/// What every session pod starts from: the PodTemplate `<owner>-session` with the session overlay
/// over it.
///
/// # Errors
///
/// The PodTemplate could not be read, or, when `strict`, a refused overlay.
pub async fn session_template(app: &App, kube: &Kube, strict: bool) -> Result<Value, Failure> {
    let name = format!("{}-session", instance_name(app));
    let found = read_pod_template(kube, &name)
        .await?
        .unwrap_or_else(|| json!({}));
    let top = session_overlay(app, strict)?;
    if top.as_object().is_some_and(|top| !top.is_empty()) {
        Ok(overlay(&found, &top))
    } else {
        Ok(found)
    }
}

/// The GPU options of `kubernetes_gpu_options` as they are now, none while the setting is refused.
pub fn gpu_options(app: &App, kube: &Kube) -> Vec<Value> {
    let text = &app.settings.kubernetes_gpu_options;
    match crate::pod_overlays::parse_gpu_options(text) {
        Ok(options) => options,
        Err(why) => {
            let mut refused = kube
                .refused_gpu_options
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if *refused != *text {
                log::error!("Offering no GPU option of kubernetes_gpu_options: {why}");
                refused.clone_from(text);
            }
            Vec::new()
        }
    }
}

fn hostname() -> String {
    std::fs::read_to_string("/proc/sys/kernel/hostname")
        .unwrap_or_default()
        .trim()
        .to_owned()
}

/// Read the server's own pod: its volumes, labels, and owner, and take the owner's name as the
/// instance's. Session storage is resolved against these mounts, so a server path on a volume
/// sessions cannot share is reported here once.
///
/// # Errors
///
/// The pod could not be read or told apart from the others.
pub async fn inspect_self(app: &App, kube: &Kube) -> Result<(), String> {
    inspect_self_as(app, kube, &hostname()).await
}

pub(crate) async fn inspect_self_as(app: &App, kube: &Kube, hostname: &str) -> Result<(), String> {
    let pod = match kube.get("pods", hostname).await {
        Ok(Some(pod)) => pod,
        Ok(None) => {
            let address = tokio::net::lookup_host((hostname, 0))
                .await
                .ok()
                .and_then(|mut found| found.next())
                .map(|found| found.ip().to_string())
                .ok_or_else(|| format!("Could not identify the server's own pod ({hostname})."))?;
            let selector = format!("status.podIP={address}");
            let matches = kube
                .request(
                    Method::GET,
                    &kube.path("pods", "", ""),
                    &[("fieldSelector", &selector)],
                    None,
                )
                .await
                .map_err(|error| error.to_string())?;
            match matches["items"].as_array().map(Vec::as_slice) {
                Some([pod]) => pod.clone(),
                _ => {
                    return Err(format!(
                        "Could not identify the server's own pod ({hostname})."
                    ));
                }
            }
        }
        Err(error) => return Err(error.to_string()),
    };
    let spec = &pod["spec"];
    let mut seen = Seen {
        labels: pod["metadata"]["labels"]
            .as_object()
            .cloned()
            .unwrap_or_default(),
        ..Seen::default()
    };
    let volumes: Map<String, Value> = spec["volumes"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|volume| Some((volume["name"].as_str()?.to_owned(), volume.clone())))
        .collect();
    let containers = spec["containers"].as_array().cloned().unwrap_or_default();
    let storage = &app.settings.storage_path;
    let container = containers
        .iter()
        .find(|container| {
            container["volumeMounts"]
                .as_array()
                .into_iter()
                .flatten()
                .any(|mount| pods::under(storage, mount["mountPath"].as_str().unwrap_or_default()))
        })
        .or_else(|| containers.first())
        .cloned()
        .unwrap_or_else(|| json!({}));
    let mut mounts: Vec<super::Mount> = container["volumeMounts"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|mount| {
            let volume = volumes.get(mount["name"].as_str()?)?.as_object()?.clone();
            let path = mount["mountPath"]
                .as_str()
                .unwrap_or_default()
                .trim_end_matches('/');
            Some((
                if path.is_empty() {
                    "/".into()
                } else {
                    path.to_owned()
                },
                volume,
                mount["subPath"].as_str().unwrap_or_default().to_owned(),
            ))
        })
        .collect();
    mounts.sort_by_key(|mount| std::cmp::Reverse(mount.0.chars().count()));
    for (_, volume, _) in &mounts {
        let Some(claim) = volume
            .get("persistentVolumeClaim")
            .and_then(|claim| claim["claimName"].as_str())
            .filter(|claim| !claim.is_empty())
        else {
            continue;
        };
        let pvc = match kube
            .request(
                Method::GET,
                &kube.path("persistentvolumeclaims", claim, ""),
                &[],
                None,
            )
            .await
        {
            Ok(pvc) => pvc,
            Err(error) if error.status.is_some() => {
                log::info!(
                    "Cannot read claim '{claim}' ({}); sessions stay on this node.",
                    error.message
                );
                continue;
            }
            Err(error) => return Err(error.to_string()),
        };
        let modes = match &pvc["status"]["accessModes"] {
            Value::Array(modes) if !modes.is_empty() => modes.clone(),
            _ => pvc["spec"]["accessModes"]
                .as_array()
                .cloned()
                .unwrap_or_default(),
        };
        if modes.iter().any(|mode| mode == "ReadWriteMany") {
            seen.shared_claims.insert(claim.to_owned());
        }
    }
    seen.mounts = mounts;
    let controller = |object: &Value| {
        object["metadata"]["ownerReferences"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|reference| crate::users::truthy(reference.get("controller")))
            .cloned()
    };
    let mut owner = controller(&pod);
    if let Some(found) = owner.clone().filter(|found| found["kind"] == "ReplicaSet") {
        let name = found["name"].as_str().unwrap_or_default();
        match kube
            .request(
                Method::GET,
                &kube.path("replicasets", name, "apps/v1"),
                &[],
                None,
            )
            .await
        {
            Ok(replica_set) => owner = controller(&replica_set).or(Some(found)),
            Err(error) if error.status.is_some() => {
                log::info!("Cannot read ReplicaSet '{name}' ({}).", error.message);
                owner = None;
            }
            Err(error) => return Err(error.to_string()),
        }
    }
    let owner = owner.unwrap_or_else(|| {
        json!({
            "apiVersion": "v1",
            "kind": "Pod",
            "name": pod["metadata"]["name"],
            "uid": pod["metadata"]["uid"],
        })
    });
    let mut reference = Map::new();
    for key in ["apiVersion", "kind", "name", "uid"] {
        reference.insert(key.into(), owner[key].clone());
    }
    reference.insert("blockOwnerDeletion".into(), json!(false));
    let owner_name = owner["name"].as_str().unwrap_or_default().to_owned();
    log::info!(
        "Kubernetes: namespace {}, owner {}/{owner_name}, {} mount(s).",
        kube.namespace(),
        owner["kind"].as_str().unwrap_or_default(),
        seen.mounts.len()
    );
    seen.owner = Some(Value::Object(reference));
    let storage_mountable = pods::volume_for(&seen, storage).is_some();
    *kube
        .seen
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = seen;
    app.running
        .host
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .instance_name = owner_name;
    if !storage_mountable {
        log::error!(
            "The storage path {storage} is not on a volume session pods can mount; mount a PersistentVolumeClaim or a network volume there."
        );
    }
    Ok(())
}

/// Run `OPEN_URL_SCRIPT` in a session pod's application container; whether the session took the
/// address.
pub async fn open_url(kube: &Kube, instance_id: &str, url: &str) -> bool {
    let command = [
        "bash",
        "-c",
        crate::provider::OPEN_URL_SCRIPT,
        "sealskin-open",
        url,
    ];
    match kube.exec(instance_id, "app", &command, None).await {
        Ok(_) => true,
        Err(error) => {
            log::info!("Pod {instance_id} took no address: {error}");
            false
        }
    }
}

/// Keep a session's VPN spoke keys in a Secret of its own, owned by the server until its pod owns
/// it; a Secret of an earlier spoke of the session is written over, the keys the new one lacks
/// dropped.
async fn spoke_secret(
    kube: &Kube,
    app: &App,
    session_id: &str,
    spoke: &Value,
) -> Result<(), KubeError> {
    let mut values = Map::new();
    for name in SPOKE_SECRETS {
        if let Some(value) = spoke.get(name) {
            values.insert(name.into(), json!(crate::launch::python_str(value)));
        }
    }
    let name = spoke_secret_name(session_id);
    let mut metadata = Map::new();
    metadata.insert("name".into(), json!(name));
    metadata.insert(
        "labels".into(),
        Value::Object(pods::instance_labels(&instance_name(app), session_id)),
    );
    if let Some(owner) = kube.seen().owner {
        metadata.insert("ownerReferences".into(), json!([owner]));
    }
    let body = json!({ "apiVersion": "v1", "kind": "Secret", "metadata": metadata, "type": "Opaque", "stringData": values });
    match kube
        .request(
            Method::POST,
            &kube.path("secrets", "", ""),
            &[],
            Some((&body, "application/json")),
        )
        .await
    {
        Ok(_) => Ok(()),
        Err(error) if error.is(409) => {
            let stale: Map<String, Value> = SPOKE_SECRETS
                .iter()
                .filter(|key| !values.contains_key(**key))
                .map(|key| ((*key).to_owned(), Value::Null))
                .collect();
            let patch = if stale.is_empty() {
                json!({ "stringData": values })
            } else {
                json!({ "stringData": values, "data": stale })
            };
            kube.request(
                Method::PATCH,
                &kube.path("secrets", &name, ""),
                &[],
                Some((&patch, "application/merge-patch+json")),
            )
            .await
            .map(|_| ())
        }
        Err(error) => Err(error),
    }
}

/// Make the session's pod own its spoke Secret, so the cluster removes the two together.
async fn own_spoke_secret(kube: &Kube, session_id: &str, pod: &Value) {
    let owner = json!({
        "apiVersion": "v1",
        "kind": "Pod",
        "name": pod["metadata"]["name"],
        "uid": pod["metadata"]["uid"],
    });
    let patch = json!({ "metadata": { "ownerReferences": [owner] } });
    if let Err(error) = kube
        .request(
            Method::PATCH,
            &kube.path("secrets", &spoke_secret_name(session_id), ""),
            &[],
            Some((&patch, "application/merge-patch+json")),
        )
        .await
    {
        log::warn!(
            "[{session_id}] The spoke Secret stays the server's: {}",
            error.message
        );
    }
}

/// Remove a spoke Secret whose pod was never made.
async fn drop_spoke_secret(kube: &Kube, session_id: &str) {
    if let Err(error) = kube
        .request(
            Method::DELETE,
            &kube.path("secrets", &spoke_secret_name(session_id), ""),
            &[],
            None,
        )
        .await
        && !error.is(404)
    {
        log::warn!(
            "[{session_id}] The spoke Secret was not removed: {}",
            error.message
        );
    }
}

/// Create the pod, dropping the `nvidia` RuntimeClass where the cluster has none.
async fn create(
    kube: &Kube,
    session_id: &str,
    manifest: &mut Value,
    step: &Step,
) -> Result<Value, KubeError> {
    step("starting", &[]);
    let path = kube.path("pods", "", "");
    match kube
        .request(
            Method::POST,
            &path,
            &[],
            Some((manifest, "application/json")),
        )
        .await
    {
        Err(error)
            if manifest["spec"]["runtimeClassName"] == "nvidia"
                && error.message.contains("RuntimeClass \"nvidia\"") =>
        {
            log::info!("[{session_id}] No nvidia RuntimeClass; using the default runtime.");
            if let Some(spec) = manifest["spec"].as_object_mut() {
                spec.shift_remove("runtimeClassName");
            }
            kube.request(
                Method::POST,
                &path,
                &[],
                Some((manifest, "application/json")),
            )
            .await
        }
        other => other,
    }
}

/// Log the limits too low for a desktop that a session got from the cluster, the same ones once.
fn note_low_limits(kube: &Kube, session_id: &str, low: Option<&Value>) {
    let Some(low) = low else {
        return;
    };
    let given: Vec<String> = low
        .as_object()
        .into_iter()
        .flatten()
        .map(|(name, limit)| format!("{name} {}", limit.as_str().unwrap_or_default()))
        .collect();
    let given = given.join(" and ");
    let new = kube
        .low_limits
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .insert(given.clone());
    if !new {
        return;
    }
    log::warn!(
        "[{session_id}] The cluster limited the session to {given}, which SealSkin did not ask for and is little for a desktop. The likely cause is a LimitRange of the namespace. Set limits for the container app in the session overlay (kubernetes_session_overlay), or the CPU and memory limits of the application's template, the user, or a group."
    );
}

/// Wait until the pod runs and has an address.
///
/// # Errors
///
/// The pod failed (500), cannot pull its image (500), cannot be scheduled (503), or stays pending
/// too long (504, with the last warning event).
async fn wait_running(kube: &Kube, name: &str) -> Result<String, Failure> {
    let started = tokio::time::Instant::now();
    let deadline = started + std::time::Duration::from_secs_f64(kube.waits.pending.max(0.0));
    let mut since: std::collections::HashMap<&str, tokio::time::Instant> =
        std::collections::HashMap::new();
    let mut lasting = |condition: &'static str, active: bool, limit: f64| {
        if !active {
            since.remove(condition);
            return false;
        }
        let at = *since
            .entry(condition)
            .or_insert_with(tokio::time::Instant::now);
        at.elapsed().as_secs_f64() > limit
    };
    let mut last_reason = "The session pod did not start in time.".to_owned();
    while tokio::time::Instant::now() < deadline {
        let pod = kube
            .request(Method::GET, &kube.path("pods", name, ""), &[], None)
            .await?;
        let status = &pod["status"];
        if pod["metadata"]
            .get("deletionTimestamp")
            .is_some_and(|stamp| !stamp.is_null())
        {
            return Err(refused(
                StatusCode::INTERNAL_SERVER_ERROR,
                "The session pod was deleted while starting.",
            ));
        }
        let phase = status["phase"].as_str().unwrap_or_default();
        if let Some(ip) = status["podIP"]
            .as_str()
            .filter(|ip| phase == "Running" && !ip.is_empty())
        {
            return Ok(ip.to_owned());
        }
        if phase == "Failed" || phase == "Succeeded" {
            let ended = container_state(status, "terminated");
            let text = |value: Option<&Value>| {
                value
                    .and_then(Value::as_str)
                    .filter(|text| !text.is_empty())
                    .map(str::to_owned)
            };
            let detail = text(ended.get("message"))
                .or_else(|| text(ended.get("reason")))
                .or_else(|| text(status.get("reason")))
                .unwrap_or_else(|| phase.to_owned());
            return Err(refused(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("The session pod stopped: {detail}"),
            ));
        }
        let scheduling = status["conditions"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|condition| condition["type"] == "PodScheduled")
            .cloned()
            .unwrap_or_else(|| json!({}));
        let unschedulable = scheduling["status"] == "False";
        if unschedulable {
            last_reason = format!(
                "The session pod cannot be scheduled: {}",
                scheduling["message"].as_str().unwrap_or_default()
            );
        }
        if lasting("unschedulable", unschedulable, kube.waits.unschedulable) {
            return Err(refused(StatusCode::SERVICE_UNAVAILABLE, last_reason));
        }
        let waiting = container_state(status, "waiting");
        let reason = waiting
            .get("reason")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let message = waiting
            .get("message")
            .and_then(Value::as_str)
            .filter(|message| !message.is_empty())
            .unwrap_or(reason);
        if FATAL_WAITING_REASONS.contains(&reason) {
            return Err(refused(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("The session pod cannot start: {message}"),
            ));
        }
        let pulling = PULL_WAITING_REASONS.contains(&reason);
        if pulling {
            last_reason = format!("The session image cannot be pulled: {message}");
        }
        if lasting("pull", pulling, kube.waits.pull_failure) {
            return Err(refused(StatusCode::INTERNAL_SERVER_ERROR, last_reason));
        }
        tokio::time::sleep(kube.waits.poll).await;
    }
    let selector = format!("involvedObject.name={name},type=Warning");
    if let Ok(events) = kube
        .request(
            Method::GET,
            &kube.path("events", "", ""),
            &[("fieldSelector", &selector)],
            None,
        )
        .await
    {
        let mut warnings = events["items"].as_array().cloned().unwrap_or_default();
        warnings.sort_by_key(|event| {
            event["lastTimestamp"]
                .as_str()
                .unwrap_or_default()
                .to_owned()
        });
        if let Some(last) = warnings.last() {
            last_reason = format!(
                "The session pod did not start: {}",
                last["message"].as_str().unwrap_or_default()
            );
        }
    }
    Err(refused(StatusCode::GATEWAY_TIMEOUT, last_reason))
}

/// What a launch on Kubernetes takes besides the server and its client.
pub struct Launch<'a> {
    /// The session.
    pub session_id: &'a str,
    /// The environment, volumes, GPU, and application.
    pub spec: &'a crate::launch::LaunchSpec,
    /// The room, for a collaboration session.
    pub room: Option<Room>,
    /// Notes a stage the launch reached.
    pub step: &'a Step,
    /// The VPN spoke's environment under `spoke`, as [`crate::vpn::hubs::acquire`] makes it.
    pub vpn: Option<&'a Value>,
}

/// The layers a session pod is laid over, in their order.
async fn template_for(
    app: &App,
    kube: &Kube,
    config: &Value,
    gpu: Option<&Value>,
) -> Result<Value, Failure> {
    static NAME: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"^[a-z0-9]([-a-z0-9.]*[a-z0-9])?$").expect("a pattern")
    });
    let mut template = session_template(app, kube, true).await?;
    let app_template = config["pod_template"].as_str().unwrap_or_default();
    if !app_template.is_empty() {
        if app_template.len() > 253 || !NAME.is_match(app_template) {
            return Err(refused(
                StatusCode::BAD_REQUEST,
                format!("'{app_template}' is not a PodTemplate name."),
            ));
        }
        let Some(found) = read_pod_template(kube, app_template).await? else {
            return Err(refused(
                StatusCode::BAD_REQUEST,
                format!("The application's PodTemplate '{app_template}' is not in the namespace."),
            ));
        };
        template = overlay(&template, &found);
    }
    let app_overlay = config["pod_overlay"].as_str().unwrap_or_default();
    if !app_overlay.is_empty() {
        let top = crate::pod_overlays::parse_overlay(app_overlay, "KUBERNETES_POD_OVERLAY")
            .map_err(|why| {
                refused(
                    StatusCode::BAD_REQUEST,
                    format!("The app template's pod overlay is refused: {why}"),
                )
            })?;
        template = overlay(&template, &top);
    }
    let gone = |gpu: &Value| {
        refused(
            StatusCode::BAD_REQUEST,
            format!(
                "The GPU option '{}' is gone.",
                crate::launch::python_str(&gpu["device"])
            ),
        )
    };
    if let Some(gpu) = gpu
        && let Some(name) = gpu.get("option")
    {
        let option = gpu_options(app, kube)
            .into_iter()
            .find(|option| option["name"] == *name)
            .ok_or_else(|| gone(gpu))?;
        template = overlay(&template, &option["template"]);
    }
    if let Some(gpu) = gpu
        && let Some(name) = gpu.get("template")
    {
        let found = read_pod_template(kube, name.as_str().unwrap_or_default())
            .await?
            .ok_or_else(|| gone(gpu))?;
        template = overlay(&template, &found);
    }
    Ok(template)
}

/// Create the session pod and wait until its web endpoint answers; the pod's name and address.
///
/// # Errors
///
/// The pod was refused, failed, or never became ready; a pod that was made is deleted.
pub async fn launch(app: &App, kube: &Kube, launch: Launch<'_>) -> Result<Instance, LaunchError> {
    let Launch {
        session_id,
        spec,
        room,
        step,
        vpn,
    } = launch;
    let config = &spec.app_config["provider_config"];
    let created = async {
        let template = template_for(app, kube, config, spec.gpu_config.as_ref()).await?;
        let image = super::images::session_image(app, config["image"].as_str().unwrap_or_default());
        let vpn_image =
            crate::registries::mirror(&app.settings.vpn_image, &app.settings.image_mirrors);
        let instance = instance_name(app);
        let seen = kube.seen();
        let mut manifest = pods::pod_manifest(&Plan {
            session_id,
            config,
            image: &image,
            env: &spec.env,
            volumes: &spec.volumes,
            gpu: spec.gpu_config.as_ref(),
            template: Some(&template),
            vpn,
            seen: &seen,
            instance_name: &instance,
            vpn_image: &vpn_image,
        })
        .map_err(|error| refused(StatusCode::INTERNAL_SERVER_ERROR, error.message))?;
        if let Some(vpn) = vpn {
            spoke_secret(kube, app, session_id, &vpn["spoke"]).await?;
        }
        let pod = match create(kube, session_id, &mut manifest, step).await {
            Ok(pod) => pod,
            Err(error) => {
                if vpn.is_some() {
                    drop_spoke_secret(kube, session_id).await;
                }
                return Err(Failure::Kube(error));
            }
        };
        if vpn.is_some() {
            own_spoke_secret(kube, session_id, &pod).await;
        }
        Ok((pod, manifest))
    }
    .await;
    let (pod, manifest) = match created {
        Ok(created) => created,
        Err(Failure::Refused(status, detail)) => return Err(LaunchError::Refused(status, detail)),
        Err(Failure::Kube(error)) if error.status.is_some() => {
            log::error!(
                "[{session_id}] Kubernetes refused the session pod: {}",
                error.message
            );
            return Err(LaunchError::Refused(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("Kubernetes refused the session pod: {}", error.message),
            ));
        }
        Err(Failure::Kube(error)) => return Err(LaunchError::Failed(error.message)),
    };
    let name = pod["metadata"]["name"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    log::info!(
        "[{session_id}] Created pod {name} from image {}.",
        manifest["spec"]["containers"][0]["image"]
            .as_str()
            .unwrap_or_default()
    );
    let low_limits = pods::low_limits(&manifest, &pod);
    note_low_limits(kube, session_id, low_limits.as_ref());
    let port = config["port"].clone();
    let ready = async {
        let ip = wait_running(kube, &name).await?;
        #[cfg(test)]
        if kube.waits.ready_at_once {
            return Ok(ip);
        }
        let current = || {
            let ip = ip.clone();
            async move { Ok(Some(ip)) }
        };
        crate::provider::wait_until_ready(
            current,
            &port,
            &spec.env,
            room.as_ref(),
            session_id,
            step,
        )
        .await
        .map_err(|error| match error {
            LaunchError::Refused(status, detail) => Failure::Refused(status, detail),
            LaunchError::Failed(why) => Failure::Kube(KubeError {
                status: None,
                message: why,
            }),
        })
    }
    .await;
    match ready {
        Ok(ip) => Ok(Instance {
            instance_id: name,
            ip,
            port,
            launching: None,
            low_limits,
        }),
        Err(failure) => {
            stop(kube, &name).await;
            Err(match failure {
                Failure::Refused(status, detail) => LaunchError::Refused(status, detail),
                Failure::Kube(error) => LaunchError::Refused(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    format!("Kubernetes error: {error}"),
                ),
            })
        }
    }
}

/// Delete a session pod and wait until it is gone, as a Docker stop does; a missing pod is not an
/// error, and what fails is logged.
pub async fn stop(kube: &Kube, instance_id: &str) {
    let path = kube.path("pods", instance_id, "");
    let stopped = async {
        kube.request(Method::DELETE, &path, &[("gracePeriodSeconds", "5")], None)
            .await?;
        let deadline = tokio::time::Instant::now()
            + std::time::Duration::from_secs_f64(kube.waits.stop.max(0.0));
        while tokio::time::Instant::now() < deadline {
            kube.request(Method::GET, &path, &[], None).await?;
            tokio::time::sleep(kube.waits.poll_stop).await;
        }
        log::warn!("Pod {instance_id} is still terminating.");
        Ok::<(), KubeError>(())
    }
    .await;
    match stopped {
        Ok(()) => {}
        Err(error) if error.is(404) => log::info!("Deleted pod {instance_id}."),
        Err(error) if error.status.is_some() => {
            log::error!("Error deleting pod {instance_id}: {}", error.message);
        }
        Err(error) => log::error!("Error deleting pod {instance_id}: {error}"),
    }
}

/// Whether a pod exists, is not being deleted, and has not ended.
///
/// # Errors
///
/// Any error status but 404, or no answer.
pub async fn is_running(kube: &Kube, instance_id: &str) -> Result<bool, KubeError> {
    let Some(pod) = kube.get("pods", instance_id).await? else {
        return Ok(false);
    };
    if pod["metadata"]
        .get("deletionTimestamp")
        .is_some_and(|stamp| !stamp.is_null())
    {
        return Ok(false);
    }
    Ok(!matches!(
        pod["status"]["phase"].as_str(),
        Some("Failed" | "Succeeded")
    ))
}

/// This server's session pods with their creation times; one whose time cannot be read is never
/// taken for an orphan.
///
/// # Errors
///
/// The pods could not be listed.
pub async fn managed_instances(
    kube: &Kube,
    instance: &str,
) -> Result<std::collections::HashMap<String, f64>, KubeError> {
    let selector = format!(
        "{}=sealskin,{}={instance}",
        crate::provider::MANAGED_BY_LABEL,
        crate::provider::INSTANCE_LABEL
    );
    let pods = kube
        .request(
            Method::GET,
            &kube.path("pods", "", ""),
            &[("labelSelector", &selector)],
            None,
        )
        .await?;
    Ok(pods["items"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|pod| {
            (
                pod["metadata"]["name"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned(),
                pod["metadata"]["creationTimestamp"]
                    .as_str()
                    .and_then(crate::provider::epoch)
                    .unwrap_or(f64::MAX),
            )
        })
        .collect())
}
