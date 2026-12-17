// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Images on Kubernetes, as the Python server's provider keeps them: the kubelet pulls them, so a
//! pull pins the digest the registry serves now ([`pull`]), sessions run that exact image
//! ([`session_image`]), and an image's web client is read from the log of a pod that writes it as
//! base64 ([`export_web_client`]). The registry is asked with the node's credential for it: the
//! session template's pull secrets ([`registry_credentials`]) under the node's credentials file,
//! through the bearer token the registry's challenge asks for, or as basic authentication.

use std::time::Duration;

use base64::Engine as _;
use hyper::Method;
use serde_json::{Map, Value, json};

use super::pods::{container_state, pull_policy};
use super::{Auths, Kube, KubeError, instance_name};
use crate::provider::{INSTANCE_LABEL, MANAGED_BY_LABEL};
use crate::registries::distribution::{self, ask};
use crate::server::App;

/// Seconds the session template's pull secrets are kept before they are read again.
const PULL_SECRET_SECONDS: u64 = 60;
/// How long a registry may take to answer, as the Python provider's client waits.
const REGISTRY_TIMEOUT: Duration = Duration::from_secs(15);
/// The deadline an export pod runs under, in seconds.
const EXPORT_DEADLINE: i64 = 900;
/// The kinds of manifest a registry is asked for.
const MANIFEST_TYPES: [&str; 4] = [
    "application/vnd.oci.image.index.v1+json",
    "application/vnd.docker.distribution.manifest.list.v2+json",
    "application/vnd.oci.image.manifest.v1+json",
    "application/vnd.docker.distribution.manifest.v2+json",
];

/// The digest pinned for an image, none before its first pull.
#[must_use]
pub fn pinned(app: &App, image: &str) -> Option<String> {
    app.running
        .images
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(image)
        .and_then(|entry| entry.get("pinned"))
        .and_then(Value::as_str)
        .filter(|digest| !digest.is_empty())
        .map(str::to_owned)
}

/// The reference sessions run: the mirror's, at the pinned digest once there is one.
#[must_use]
pub fn session_image(app: &App, image: &str) -> String {
    let reference = crate::registries::mirror(image, &app.settings.image_mirrors);
    match pinned(app, image) {
        Some(digest) if !reference.contains('@') => {
            format!("{}@{digest}", crate::registries::repository_of(&reference))
        }
        _ => reference,
    }
}

/// The digest sessions run for an image, once one was pinned, in the shape of a local image's
/// information.
#[must_use]
pub fn local_image_info(app: &App, image: &str) -> Option<Value> {
    let digest = pinned(app, image)?;
    let repository = crate::registries::repository_of(&crate::registries::mirror(
        image,
        &app.settings.image_mirrors,
    ));
    let short: String = digest
        .rsplit(':')
        .next()
        .unwrap_or_default()
        .chars()
        .take(12)
        .collect();
    Some(json!({
        "id": digest,
        "short_id": short,
        "digests": [format!("{repository}@{digest}")],
    }))
}

/// The credentials a pull secret holds, in either of the two forms Kubernetes takes. `label`
/// names the secret in the log by where the template lists it, and a secret that cannot be read is
/// logged by the kind of failure alone: neither its name nor its content reaches the log.
#[must_use]
pub fn secret_auths(secret: &Value, label: &str) -> Auths {
    let data = &secret["data"];
    let decode = |name: &str| -> Result<Value, &'static str> {
        let encoded = data[name].as_str().unwrap_or_default();
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(encoded.split_whitespace().collect::<String>())
            .map_err(|_| "Error")?;
        let text = String::from_utf8(bytes).map_err(|_| "UnicodeDecodeError")?;
        serde_json::from_str(&text).map_err(|_| "JSONDecodeError")
    };
    let document = if data.get(".dockerconfigjson").is_some() {
        decode(".dockerconfigjson")
    } else if data.get(".dockercfg").is_some() {
        decode(".dockercfg").map(|auths| json!({ "auths": auths }))
    } else {
        log::warn!("{label} holds no Docker configuration.");
        return Auths::new();
    };
    match document {
        Ok(document) => {
            if document.get("credsStore").is_some() || document.get("credHelpers").is_some() {
                crate::log_as!(
                    "app.registries",
                    warn,
                    "{label} names a credential helper, which this server cannot run; only its `auths` serve."
                );
            }
            crate::registries::parse_docker_config(&document)
        }
        Err(kind) => {
            log::warn!("{label} is not readable ({kind}).");
            Auths::new()
        }
    }
}

/// The credentials of the pull secrets the session template names, read again each minute.
///
/// # Errors
///
/// The API server could not be reached.
pub async fn registry_credentials(app: &App, kube: &Kube) -> Result<Auths, KubeError> {
    let mut kept = kube.pull_secrets.lock().await;
    if let Some((at, auths)) = kept.as_ref()
        && at.elapsed() < Duration::from_secs(PULL_SECRET_SECONDS)
    {
        return Ok(auths.clone());
    }
    let template = super::sessions::session_template(app, kube, false).await?;
    let mut auths = Auths::new();
    for (index, entry) in template["spec"]["imagePullSecrets"]
        .as_array()
        .into_iter()
        .flatten()
        .enumerate()
    {
        let Some(name) = entry["name"].as_str().filter(|name| !name.is_empty()) else {
            continue;
        };
        let label = format!("Pull secret {} of the session template", index + 1);
        match kube
            .request(Method::GET, &kube.path("secrets", name, ""), &[], None)
            .await
        {
            Ok(secret) => auths.extend(secret_auths(&secret, &label)),
            Err(error) if error.status.is_some() => log::warn!(
                "{label} not read: HTTP {}.",
                error.status.unwrap_or_default()
            ),
            Err(error) => return Err(error),
        }
    }
    *kept = Some((std::time::Instant::now(), auths.clone()));
    Ok(auths)
}

/// Every registry credential this node holds ([`crate::registries::registry_auths`]): the pull
/// secrets under the credentials file's.
pub async fn registry_auths(app: &App, kube: &Kube) -> Auths {
    let secrets = match registry_credentials(app, kube).await {
        Ok(auths) => auths,
        Err(error) => {
            crate::log_as!(
                "app.registries",
                warn,
                "The backend's registry credentials were not read: {error}"
            );
            Auths::new()
        }
    };
    crate::registries::registry_auths(secrets, &app.settings.registry_auth_path)
}

/// The digest the image's reference, or its mirror's, points to now; none where the registry
/// refuses or cannot be asked.
pub async fn registry_digest(app: &App, kube: &Kube, image: &str) -> Option<String> {
    let reference = crate::registries::mirror(image, &app.settings.image_mirrors);
    let (registry, repository, tag) = crate::registries::split_reference(&reference);
    if tag.starts_with("sha256:") {
        return Some(tag);
    }
    let auths = registry_auths(app, kube).await;
    let found = crate::registries::credential(&registry, &auths);
    let url = format!("https://{registry}/v2/{repository}/manifests/{tag}");
    let client = distribution::pool(REGISTRY_TIMEOUT);
    let asked = async {
        let mut headers = vec![("Accept", MANIFEST_TYPES.join(", "))];
        let mut answer = ask(&client, &Method::HEAD, &url, &headers, REGISTRY_TIMEOUT).await?;
        if answer.status == 401 {
            let Some(authorization) =
                distribution::authorize(&client, &answer.headers, found.as_ref(), REGISTRY_TIMEOUT)
                    .await?
            else {
                return Ok(None);
            };
            headers.push(("Authorization", authorization));
            answer = ask(&client, &Method::HEAD, &url, &headers, REGISTRY_TIMEOUT).await?;
        }
        if answer.status != 200 {
            log::warn!("Registry answered {} for image '{image}'.", answer.status);
            return Ok(None);
        }
        if let Some(digest) = answer
            .headers
            .get("docker-content-digest")
            .and_then(|digest| digest.to_str().ok())
            .filter(|digest| !digest.is_empty())
        {
            return Ok(Some(digest.to_owned()));
        }
        let manifest = ask(&client, &Method::GET, &url, &headers, REGISTRY_TIMEOUT).await?;
        crate::fetch::error_for_status(manifest.status, &url)?;
        Ok::<_, String>(Some(
            manifest
                .headers
                .get("docker-content-digest")
                .and_then(|digest| digest.to_str().ok())
                .filter(|digest| !digest.is_empty())
                .map_or_else(
                    || {
                        let hash =
                            aws_lc_rs::digest::digest(&aws_lc_rs::digest::SHA256, &manifest.body);
                        let hex: String = hash
                            .as_ref()
                            .iter()
                            .map(|byte| format!("{byte:02x}"))
                            .collect();
                        format!("sha256:{hex}")
                    },
                    str::to_owned,
                ),
        ))
    };
    match asked.await {
        Ok(digest) => digest,
        Err(error) => {
            log::warn!("Could not resolve the digest of image '{image}': {error}");
            None
        }
    }
}

/// Pin the registry's current digest; nodes pull it when a session needs it.
///
/// # Errors
///
/// The registry could not be asked.
pub async fn pull(app: &App, kube: &Kube, image: &str) -> Result<String, String> {
    let Some(digest) = registry_digest(app, kube, image).await else {
        return Err(format!(
            "Could not resolve image '{image}' in its registry."
        ));
    };
    app.running
        .images
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .entry(image.to_owned())
        .or_default()
        .insert("pinned".into(), json!(digest));
    log::info!("Pinned '{image}' to {digest}.");
    Ok(digest)
}

/// Run `tar` in a pod of the image and read what it wrote from the pod's log; a log is text, so
/// the pod writes the stream in base64. The pod takes the session template's placement and pull
/// secrets, nothing else.
///
/// # Errors
///
/// The pod was refused, could not start, ended otherwise than with success, or wrote no archive.
pub async fn export_web_client(
    app: &App,
    kube: &Kube,
    image: &str,
    path: &str,
) -> Result<Vec<u8>, String> {
    let template = super::sessions::session_template(app, kube, false)
        .await
        .map_err(|failure| KubeError::from(failure).to_string())?;
    let template = &template["spec"];
    let reference = session_image(app, image);
    let mut spec = Map::new();
    spec.insert("restartPolicy".into(), json!("Never"));
    spec.insert("automountServiceAccountToken".into(), json!(false));
    spec.insert("enableServiceLinks".into(), json!(false));
    spec.insert("activeDeadlineSeconds".into(), json!(EXPORT_DEADLINE));
    spec.insert(
        "nodeSelector".into(),
        match &template["nodeSelector"] {
            Value::Object(selector) if !selector.is_empty() => Value::Object(selector.clone()),
            _ => json!({ "kubernetes.io/os": "linux" }),
        },
    );
    spec.insert(
        "containers".into(),
        json!([{
            "name": "export",
            "image": reference,
            "imagePullPolicy": pull_policy(&reference),
            "command": ["sh", "-c", format!("tar -cz -C {} . | base64 | tr -d '\\n'", crate::vpn::render::shell_quote(path))],
            "resources": { "limits": { "memory": "256Mi" } },
            "securityContext": { "readOnlyRootFilesystem": true },
        }]),
    );
    for key in ["imagePullSecrets", "tolerations", "runtimeClassName"] {
        if crate::users::truthy(template.get(key)) {
            spec.insert(key.into(), template[key].clone());
        }
    }
    let mut metadata = Map::new();
    metadata.insert("generateName".into(), json!("sealskin-web-"));
    metadata.insert(
        "labels".into(),
        json!({
            "app.kubernetes.io/name": "sealskin",
            "app.kubernetes.io/component": "web-export",
            MANAGED_BY_LABEL: "sealskin",
            INSTANCE_LABEL: instance_name(app),
        }),
    );
    if let Some(owner) = kube.seen().owner {
        metadata.insert("ownerReferences".into(), json!([owner]));
    }
    let body = json!({ "apiVersion": "v1", "kind": "Pod", "metadata": metadata, "spec": spec });
    let pod = kube
        .request(
            Method::POST,
            &kube.path("pods", "", ""),
            &[],
            Some((&body, "application/json")),
        )
        .await
        .map_err(|error| {
            format!(
                "Kubernetes refused the export pod of '{image}': {}",
                error.message
            )
        })?;
    let name = pod["metadata"]["name"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    let exported = async {
        let deadline =
            tokio::time::Instant::now() + Duration::from_secs_f64(kube.waits.export.max(0.0));
        let mut phase = String::new();
        while tokio::time::Instant::now() < deadline {
            let found = kube
                .request(Method::GET, &kube.path("pods", &name, ""), &[], None)
                .await
                .map_err(|error| Err(error.message))?;
            phase = found["status"]["phase"]
                .as_str()
                .unwrap_or_default()
                .to_owned();
            if phase == "Succeeded" || phase == "Failed" {
                break;
            }
            let waiting = container_state(&found["status"], "waiting");
            let reason = waiting
                .get("reason")
                .and_then(Value::as_str)
                .unwrap_or_default();
            if super::sessions::FATAL_WAITING_REASONS.contains(&reason) {
                let message = waiting
                    .get("message")
                    .and_then(Value::as_str)
                    .filter(|message| !message.is_empty())
                    .unwrap_or(reason);
                return Err(Ok(format!(
                    "The export pod of '{image}' cannot start: {message}"
                )));
            }
            tokio::time::sleep(kube.waits.poll).await;
        }
        let log = kube
            .text(&format!("{}/log", kube.path("pods", &name, "")), &[])
            .await
            .map_err(|error| Err(error.message))?;
        let log = log.trim();
        let tail: String = {
            let count = log.chars().count();
            log.chars().skip(count.saturating_sub(300)).collect()
        };
        if phase != "Succeeded" {
            let ended = if phase.is_empty() {
                "a timeout"
            } else {
                &phase
            };
            return Err(Ok(format!(
                "The export pod of '{image}' ended with {ended}: {tail}"
            )));
        }
        base64::engine::general_purpose::STANDARD
            .decode(log)
            .map_err(|_| {
                Ok(format!(
                    "The export pod of '{image}' wrote no archive: {tail}"
                ))
            })
    }
    .await;
    let _ = kube
        .request(
            Method::DELETE,
            &kube.path("pods", &name, ""),
            &[("gracePeriodSeconds", "0")],
            None,
        )
        .await;
    exported.map_err(|failure| match failure {
        Ok(said) => said,
        Err(message) => format!("Kubernetes error exporting '{image}': {message}"),
    })
}
