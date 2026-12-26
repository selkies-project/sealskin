// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The backend sessions run on, as the Python server's `get_provider` picks it: pods in the
//! server's namespace ([`crate::kubernetes`]) where `default_provider` is `kubernetes`, or `auto`
//! inside a pod; else containers of the engine [`crate::docker`] reaches ([`crate::provider`]).
//! The operations every backend has are answered here for the one in use.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::server::App;

/// The client of the namespace where sessions run on Kubernetes, none where they run on Docker.
///
/// # Errors
///
/// The pod's service account cannot be read.
pub fn kube(app: &App) -> Option<Result<&crate::kubernetes::Kube, String>> {
    crate::kubernetes::selected(&app.settings.default_provider)
        .then(|| crate::kubernetes::kube(app))
}

/// Every registry credential this node holds, as the Python server's `registry_auths` gathers
/// them: a Kubernetes provider's pull secrets under the node's credentials file, the file's alone
/// on Docker.
pub async fn registry_auths(app: &App) -> crate::registries::Auths {
    match kube(app) {
        Some(Ok(kube)) => crate::kubernetes::images::registry_auths(app, kube).await,
        Some(Err(error)) => {
            crate::log_as!(
                "app.registries",
                warn,
                "The backend's registry credentials were not read: {error}"
            );
            crate::registries::registry_auths(HashMap::new(), &app.settings.registry_auth_path)
        }
        None => crate::registries::registry_auths(HashMap::new(), &app.settings.registry_auth_path),
    }
}

/// Remove the dangling images pulls left behind, as `prune_images` does: the engine's, logged;
/// on Kubernetes the kubelet's garbage collection does it.
pub async fn prune_images(app: &App) {
    if kube(app).is_some() {
        return;
    }
    let pruned = match crate::docker::client().await {
        Ok(client) => client
            .call(hyper::Method::POST, &prune_path(), None)
            .await
            .map(|_| ())
            .map_err(|failure| failure.to_string()),
        Err(error) => Err(error),
    };
    match pruned {
        Ok(()) => log::info!("Successfully cleaned up dangling images."),
        Err(error) => log::error!("Failed to prune dangling images: {error}"),
    }
}

/// docker-py's `images.prune(filters={"dangling": True})` path.
fn prune_path() -> String {
    let filters = crate::audit::python_dumps(&serde_json::json!({ "dangling": ["true"] }), false);
    format!(
        "/images/prune?{}",
        crate::docker::query(&[("filters", &filters)])
    )
}

/// Stop and remove an instance; a missing one is not an error.
///
/// # Errors
///
/// What the backend answered.
pub async fn stop(app: &App, instance_id: &str) -> Result<(), String> {
    match kube(app) {
        Some(kube) => {
            crate::kubernetes::sessions::stop(kube?, instance_id).await;
            Ok(())
        }
        None => crate::provider::stop(instance_id)
            .await
            .map_err(|error| error.to_string()),
    }
}

/// Remove a session's own network once its containers are gone, on Docker.
pub async fn release_session_network(app: &App, session_id: &str) {
    if kube(app).is_some() {
        return;
    }
    let Ok(client) = crate::docker::client().await else {
        return;
    };
    let host = app
        .running
        .host
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    if let Err(failure) = crate::provider::networks::release(&client, &host, session_id).await {
        log::error!("[{session_id}] Could not remove the session's network: {failure}");
    }
}

/// Remove the containers for one job a killed server left behind, on Docker
/// ([`crate::provider::helpers::reap`]).
pub async fn reap_helpers(app: &App) {
    if kube(app).is_some() {
        return;
    }
    let Ok(client) = crate::docker::client().await else {
        return;
    };
    let instance = app
        .running
        .host
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .instance_name
        .clone();
    let now = crate::running::now();
    if let Err(failure) = crate::provider::helpers::reap(&client, &instance, now).await {
        log::warn!("Could not list the helper containers a server left behind: {failure}");
    }
}

/// Keep the sessions' own networks in step with their containers, on Docker
/// ([`crate::provider::networks::reconcile`]).
pub async fn reconcile_session_networks(app: &App) {
    keep_session_networks(app, false).await;
}

/// The same pass where the router or a resolver of those networks ended
/// ([`crate::provider::networks::ended`]), which only a node with sessions looks for: whether one
/// had.
pub async fn mend_session_networks(app: &App) -> bool {
    let idle = app
        .sessions
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .is_empty();
    !idle && keep_session_networks(app, true).await
}

/// Where this node's sessions answer, by session.
fn session_addresses(app: &App) -> Vec<(String, std::net::SocketAddr)> {
    app.sessions
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .iter()
        .filter_map(|(session_id, session)| {
            let ip = session["ip"].as_str()?.parse().ok()?;
            let port = session["port"].as_u64()?.try_into().ok()?;
            Some((session_id.clone(), std::net::SocketAddr::new(ip, port)))
        })
        .collect()
}

async fn keep_session_networks(app: &App, where_ended: bool) -> bool {
    if kube(app).is_some() {
        return false;
    }
    let Ok(client) = crate::docker::client().await else {
        return false;
    };
    let host = app
        .running
        .host
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    let image = crate::registries::mirror(&app.settings.vpn_image, &app.settings.image_mirrors);
    let router = crate::provider::networks::Router {
        image: &image,
        registry_auth_path: &app.settings.registry_auth_path,
        pool: crate::provider::networks::pool_of(&app.settings.session_subnets),
    };
    if where_ended {
        if !crate::provider::networks::ended(&client, &host, &router).await {
            return false;
        }
    } else if let Err(failure) =
        crate::provider::networks::raise_links(&client, &host, &router, session_addresses(app))
            .await
    {
        log::warn!("Could not look at the links of the sessions' networks: {failure}");
    }
    if let Err(failure) =
        crate::provider::networks::reconcile(&client, &host, &router, crate::running::now()).await
    {
        log::warn!("Could not reconcile the sessions' networks: {failure}");
    }
    true
}

/// Whether an instance runs.
///
/// # Errors
///
/// The backend could not be asked.
pub async fn is_running(app: &App, instance_id: &str) -> Result<bool, String> {
    match kube(app) {
        Some(kube) => crate::kubernetes::sessions::is_running(kube?, instance_id)
            .await
            .map_err(|error| error.to_string()),
        None => crate::provider::is_running(instance_id)
            .await
            .map_err(|error| error.to_string()),
    }
}

/// This server's instances with their creation times.
///
/// # Errors
///
/// The backend could not be asked.
pub async fn managed_instances(app: &App, instance: &str) -> Result<HashMap<String, f64>, String> {
    match kube(app) {
        Some(kube) => crate::kubernetes::sessions::managed_instances(kube?, instance)
            .await
            .map_err(|error| error.to_string()),
        None => crate::provider::managed_instances(instance)
            .await
            .map_err(|error| error.to_string()),
    }
}

/// The directories of `base` an instance has mounted, on Docker.
pub async fn mounted_of(app: &App, instance_id: &str, base: &Path) -> Vec<PathBuf> {
    if kube(app).is_some() {
        return Vec::new();
    }
    let mounted = match crate::provider::mounted(instance_id).await {
        Ok(mounted) => mounted,
        Err(error) => {
            log::warn!("Could not read what instance {instance_id} has mounted: {error}");
            return Vec::new();
        }
    };
    let host = app
        .running
        .host
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    std::fs::read_dir(base)
        .into_iter()
        .flatten()
        .filter_map(|entry| Some(entry.ok()?.path()))
        .filter(|path| mounted.contains(&host.translate(&path.to_string_lossy())))
        .collect()
}

/// Seconds an unreferenced instance may belong to a launch still in progress.
#[must_use]
pub fn orphan_grace(app: &App) -> f64 {
    if crate::kubernetes::selected(&app.settings.default_provider) {
        crate::kubernetes::sessions::ORPHAN_GRACE
    } else {
        crate::provider::ORPHAN_GRACE
    }
}

/// Hand a running session an address; whether it took it.
///
/// # Errors
///
/// No engine to ask.
pub async fn open_url(app: &App, instance_id: &str, url: &str) -> Result<bool, String> {
    match kube(app) {
        Some(kube) => Ok(crate::kubernetes::sessions::open_url(kube?, instance_id, url).await),
        None => crate::provider::open_url(instance_id, url)
            .await
            .map_err(|error| error.to_string()),
    }
}

/// What sessions of an image run: its id, short id, and digests, none where there is no copy (on
/// Kubernetes, no pinned digest).
///
/// # Errors
///
/// No engine to ask.
pub async fn local_image_info(app: &App, image: &str) -> Result<Option<Value>, String> {
    match kube(app) {
        Some(_) => Ok(crate::kubernetes::images::local_image_info(app, image)),
        None => crate::provider::local_image_info(image, &app.settings.image_mirrors)
            .await
            .map_err(|error| error.to_string()),
    }
}

/// The digest the registry serves for an image now, none where it cannot be told.
///
/// # Errors
///
/// No engine to ask.
pub async fn remote_image_digest(app: &App, image: &str) -> Result<Option<String>, String> {
    match kube(app) {
        Some(kube) => Ok(crate::kubernetes::images::registry_digest(app, kube?, image).await),
        None => crate::provider::remote_image_digest(
            image,
            &app.settings.image_mirrors,
            &app.settings.registry_auth_path,
        )
        .await
        .map_err(|error| error.to_string()),
    }
}

/// Fetch an image where sessions run it: a pull through its mirror on Docker, the registry's
/// digest pinned on Kubernetes.
///
/// # Errors
///
/// The pull or the registry failed.
pub async fn pull(app: &App, image: &str) -> Result<(), String> {
    match kube(app) {
        Some(kube) => crate::kubernetes::images::pull(app, kube?, image)
            .await
            .map(|_| ()),
        None => {
            let client = crate::docker::client().await?;
            let reference = crate::registries::mirror(image, &app.settings.image_mirrors);
            crate::provider::pull(&client, &reference, &app.settings.registry_auth_path)
                .await
                .map_err(|failure| failure.to_string())
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn dangling_images_are_pruned_with_docker_py_s_query() {
        // requests' URL of docker-py 7.2.0's `client.images.prune(filters={"dangling": True})`.
        assert_eq!(
            super::prune_path(),
            "/images/prune?filters=%7B%22dangling%22%3A+%5B%22true%22%5D%7D"
        );
    }
}
