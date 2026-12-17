// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A node's copy of a catalog brought to its record, as the Python server's `prootapps` syncs it,
//! in the layout `proot-apps` reads through `PA_REPO_FOLDER`:
//!
//! ```text
//! metadata/metadata.yml          the apps, for the graphical installer
//! metadata/img/<icon>            their icons
//! <registry>_<app>/              app.tar.gz, the image's layer, and SHALAYER, its digest
//! ```
//!
//! A sync fetches only the apps whose layer digest changed, with the node's registry credentials
//! and mirrors, and removes the folders of apps no longer picked; one sync of a catalog runs at a
//! time, and a record changed while it ran is synced again.

use std::collections::{BTreeSet, HashMap};
use std::io::Write as _;
use std::os::unix::fs::DirBuilderExt as _;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use hyper::Method;
use serde_json::{Map, Value, json};

use super::{Remote, image_folder, install_name};
use crate::config_store::python_str;
use crate::registries::{Auths, distribution};
use crate::server::App;

/// Accept types a registry answers a manifest request with.
const MANIFEST_TYPES: [&str; 4] = [
    "application/vnd.oci.image.index.v1+json",
    "application/vnd.oci.image.manifest.v1+json",
    "application/vnd.docker.distribution.manifest.list.v2+json",
    "application/vnd.docker.distribution.manifest.v2+json",
];
/// How a registry is reached: TLS, plain for the tests' stand-ins on loopback.
const SCHEME: &str = if cfg!(test) { "http" } else { "https" };
/// How long one read of a registry or a remote may wait.
const READ_TIMEOUT: Duration = Duration::from_secs(300);

/// Set at shutdown so a download stops at its next chunk.
static STOPPING: AtomicBool = AtomicBool::new(false);

/// This node's architecture as image platforms name it.
#[must_use]
pub fn node_arch() -> &'static str {
    match std::env::consts::ARCH {
        "x86_64" => "amd64",
        "aarch64" => "arm64",
        other => other,
    }
}

/// Pull access to one repository of a distribution registry, with the node's credential for it.
pub struct Registry {
    origin: String,
    registry: String,
    repository: String,
    tag: String,
    credential: Option<(String, String)>,
    headers: Vec<(&'static str, String)>,
    client: distribution::Pool,
}

impl Registry {
    /// The registry of `image`, its credential among `auths`.
    #[must_use]
    pub fn new(image: &str, auths: &Auths) -> Self {
        let (registry, repository, tag) = crate::registries::split_reference(image);
        Self {
            origin: format!("{SCHEME}://{registry}"),
            credential: crate::registries::credential(&registry, auths),
            registry,
            repository,
            tag,
            headers: vec![("Accept", MANIFEST_TYPES.join(", "))],
            client: distribution::pool(READ_TIMEOUT),
        }
    }

    fn url(&self, kind: &str, reference: &str) -> String {
        format!("{}/v2/{}/{kind}/{reference}", self.origin, self.repository)
    }

    fn authorized(&self) -> bool {
        self.headers
            .iter()
            .any(|(name, _)| *name == "Authorization")
    }

    /// Answer a `401` with what its challenge asks for: whether anything serves.
    async fn authorize(&mut self, headers: &hyper::HeaderMap) -> Result<bool, String> {
        let Some(authorization) = distribution::authorize(
            &self.client,
            headers,
            self.credential.as_ref(),
            READ_TIMEOUT,
        )
        .await?
        else {
            return Ok(false);
        };
        self.headers.retain(|(name, _)| *name != "Authorization");
        self.headers.push(("Authorization", authorization));
        Ok(true)
    }

    /// A manifest or index by tag or digest.
    async fn manifest(&mut self, reference: &str) -> Result<Value, String> {
        let url = self.url("manifests", reference);
        let mut answer = distribution::ask(
            &self.client,
            &Method::GET,
            &url,
            &self.headers,
            READ_TIMEOUT,
        )
        .await?;
        if answer.status == 401 && !self.authorized() && self.authorize(&answer.headers).await? {
            answer = distribution::ask(
                &self.client,
                &Method::GET,
                &url,
                &self.headers,
                READ_TIMEOUT,
            )
            .await?;
        }
        if answer.status == 404 {
            return Err(format!(
                "{}:{reference} is not on {}.",
                self.repository, self.registry
            ));
        }
        crate::fetch::error_for_status(answer.status, &url)?;
        serde_json::from_slice(&answer.body).map_err(|error| error.to_string())
    }

    /// The digest of the first layer of the tag's image for `arch`.
    ///
    /// # Errors
    ///
    /// A tag that is unknown, built for other architectures only, or has no layer, or a registry
    /// that could not be asked.
    pub async fn layer_digest(&mut self, arch: &str) -> Result<String, String> {
        let tag = self.tag.clone();
        let mut document = self.manifest(&tag).await?;
        if let Some(manifests) = document.get("manifests").and_then(Value::as_array) {
            // Attestation manifests carry annotations and no platform worth running.
            let mut candidates: Vec<&Value> = manifests
                .iter()
                .filter(|listed| !crate::users::truthy(listed.get("annotations")))
                .collect();
            if candidates.len() > 1 {
                candidates.retain(|listed| listed["platform"]["architecture"] == arch);
            }
            let Some(first) = candidates.first() else {
                return Err(format!(
                    "{}:{tag} is not built for {arch}.",
                    self.repository
                ));
            };
            let digest = python_str(&first["digest"]);
            document = self.manifest(&digest).await?;
        }
        document["layers"]
            .as_array()
            .and_then(|layers| layers.first())
            .map(|layer| &layer["digest"])
            .filter(|digest| crate::users::truthy(Some(digest)))
            .map(python_str)
            .ok_or_else(|| format!("{}:{tag} has no layer to install.", self.repository))
    }

    /// Stream a blob to `destination`, its digest checked: its size.
    ///
    /// # Errors
    ///
    /// Bytes that do not hash to `digest`, a registry that refused, or a file not written.
    pub async fn download_blob(&mut self, digest: &str, destination: &Path) -> Result<u64, String> {
        let (algorithm, expected) = digest.split_once(':').unwrap_or(("", digest));
        let algorithm = match algorithm {
            "" | "sha256" => &aws_lc_rs::digest::SHA256,
            "sha384" => &aws_lc_rs::digest::SHA384,
            "sha512" => &aws_lc_rs::digest::SHA512,
            other => return Err(format!("unsupported hash type {other}")),
        };
        let url = self.url("blobs", digest);
        let mut part = destination.as_os_str().to_owned();
        part.push(".part");
        let part = std::path::PathBuf::from(part);
        let mut attempt = 0;
        let (hasher, size) = loop {
            let mut answer =
                distribution::stream(&self.client, &url, &self.headers, READ_TIMEOUT).await?;
            if answer.status == 401 && attempt == 0 && self.authorize(&answer.headers).await? {
                attempt += 1;
                continue;
            }
            crate::fetch::error_for_status(answer.status, &url)?;
            let mut hasher = aws_lc_rs::digest::Context::new(algorithm);
            let mut size = 0;
            // The file is written on the blocking pool as chunks arrive, a few chunks behind at most.
            let (chunks, mut written) = tokio::sync::mpsc::channel::<hyper::body::Bytes>(8);
            let file = part.clone();
            let writer = tokio::task::spawn_blocking(move || {
                let mut file = std::io::BufWriter::new(std::fs::File::create(file)?);
                while let Some(chunk) = written.blocking_recv() {
                    file.write_all(&chunk)?;
                }
                file.flush()
            });
            let read = async {
                while let Some(chunk) = answer.chunk().await? {
                    if STOPPING.load(Ordering::Relaxed) {
                        return Err("The server is shutting down.".to_owned());
                    }
                    hasher.update(&chunk);
                    size += chunk.len() as u64;
                    if chunks.send(chunk).await.is_err() {
                        break;
                    }
                }
                Ok(())
            }
            .await;
            drop(chunks);
            let wrote = crate::fsutil::joined(writer).await;
            read?;
            wrote.map_err(|error| error.to_string())?;
            break (hasher, size);
        };
        let found: String = hasher
            .finish()
            .as_ref()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        if found != expected {
            let _ = crate::fsutil::joined(tokio::task::spawn_blocking(move || {
                std::fs::remove_file(part)
            }))
            .await;
            return Err(format!(
                "The package of {}:{} did not match its digest.",
                self.repository, self.tag
            ));
        }
        let placed = destination.to_path_buf();
        crate::fsutil::joined(tokio::task::spawn_blocking(move || {
            std::fs::rename(part, placed)
        }))
        .await
        .map_err(|error| error.to_string())?;
        Ok(size)
    }
}

/// A listed app's fields with nothing but its remote and name known.
fn unlisted(remote: &str, name: &str) -> Map<String, Value> {
    let Value::Object(app) = json!({
        "remote": remote, "name": name, "full_name": name, "description": "", "arch": "",
        "category": "", "icon": "", "disabled": false,
    }) else {
        unreachable!("an object literal")
    };
    app
}

fn text<'a>(app: &'a Map<String, Value>, key: &str) -> &'a str {
    app.get(key).and_then(Value::as_str).unwrap_or_default()
}

fn make_dir(path: &Path) -> std::io::Result<()> {
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o755)
        .create(path)
}

/// Write the catalog's `metadata/metadata.yml` and fetch the icons it names that are missing.
///
/// # Errors
///
/// The folder or the file could not be written.
pub async fn write_metadata(
    app: &App,
    folder: &Path,
    apps: &[Map<String, Value>],
    status: &mut Map<String, Value>,
) -> std::io::Result<()> {
    let default_remote = &app.settings.proot_apps_remote;
    let images = folder.join("metadata").join("img");
    make_dir(&images)?;
    let mut include = Vec::new();
    for listed in apps {
        let (remote, name) = (text(listed, "remote"), text(listed, "name"));
        let mut entry = Map::new();
        entry.insert(
            "name".into(),
            json!(install_name(remote, name, default_remote).unwrap_or_default()),
        );
        for key in ["full_name", "arch", "description"] {
            entry.insert(key.into(), json!(text(listed, key)));
        }
        if !text(listed, "category").is_empty() {
            entry.insert("category".into(), json!(text(listed, "category")));
        }
        let icon = text(listed, "icon");
        if !icon.is_empty()
            && let Ok(parsed) = Remote::parse(remote)
        {
            let file = super::icon_file(remote, icon, default_remote).unwrap_or_default();
            entry.insert("icon".into(), json!(file));
            let target = images.join(&file);
            if !target.exists() {
                let fetched = async {
                    let answer = crate::fetch::get(
                        &parsed.icon_url(icon),
                        true,
                        READ_TIMEOUT,
                        &app.settings.netrc_path,
                        &[],
                        None,
                    )
                    .await?;
                    answer.error_for_status()?;
                    let (part, placed) = (images.join(format!("{file}.part")), target.clone());
                    crate::fsutil::joined(tokio::task::spawn_blocking(move || {
                        std::fs::write(&part, answer.body)?;
                        std::fs::rename(&part, placed)
                    }))
                    .await
                    .map_err(|error| error.to_string())
                };
                if let Err(error) = fetched.await {
                    status.insert(
                        "message".into(),
                        json!(format!("Icon of {name} not fetched: {error}")),
                    );
                }
            }
        }
        if crate::users::truthy(listed.get("disabled")) {
            entry.insert("disabled".into(), json!(true));
        }
        include.push(Value::Object(entry));
    }
    crate::persistence::write_yaml(
        &folder.join("metadata").join("metadata.yml"),
        &json!({ "include": include }),
    )
}

/// The bytes under a folder.
fn folder_size(folder: &Path) -> u64 {
    let mut total = 0;
    let mut pending = vec![folder.to_path_buf()];
    while let Some(directory) = pending.pop() {
        for entry in std::fs::read_dir(&directory)
            .into_iter()
            .flatten()
            .flatten()
        {
            match entry.file_type() {
                Ok(kind) if kind.is_dir() => pending.push(entry.path()),
                Ok(_) => total += std::fs::metadata(entry.path()).map_or(0, |found| found.len()),
                Err(_) => {}
            }
        }
    }
    total
}

/// The digest a folder's `SHALAYER` names, empty without one.
fn kept_digest(app_dir: &Path) -> String {
    std::fs::read_to_string(app_dir.join("SHALAYER"))
        .map(|digest| digest.trim().to_owned())
        .unwrap_or_default()
}

/// Fetch an app's package unless the copy holds its layer already; its record's digest and size.
async fn fetch_package(
    app: &App,
    image: &str,
    app_dir: &Path,
    catalog_name: &str,
    auths: &Auths,
    record: &mut Map<String, Value>,
) -> Result<(), String> {
    let mut registry = Registry::new(
        &crate::registries::mirror(image, &app.settings.image_mirrors),
        auths,
    );
    let digest = registry.layer_digest(node_arch()).await?;
    let package = app_dir.join("app.tar.gz");
    if kept_digest(app_dir) != digest || !package.exists() {
        make_dir(app_dir).map_err(|error| error.to_string())?;
        let size = registry.download_blob(&digest, &package).await?;
        let (part, kept) = (app_dir.join("SHALAYER.part"), app_dir.join("SHALAYER"));
        let written = format!("{digest}\n");
        crate::fsutil::joined(tokio::task::spawn_blocking(move || {
            std::fs::write(&part, written)?;
            std::fs::rename(&part, kept)
        }))
        .await
        .map_err(|error| error.to_string())?;
        record.insert("fetched_at".into(), json!(crate::running::now()));
        log::info!("Fetched {image} ({size} bytes) into catalog '{catalog_name}'.");
    }
    record.insert("digest".into(), json!(digest));
    let size = crate::fsutil::joined(tokio::task::spawn_blocking(move || {
        std::fs::metadata(package)
    }))
    .await
    .map_err(|error| error.to_string())?;
    record.insert("size".into(), json!(size.len()));
    Ok(())
}

/// Bring this node's copy of a catalog to what the record names, `status` kept current as it goes
/// and handed to `publish` at each step.
///
/// # Errors
///
/// The copy's folder could not be made or written.
pub async fn sync_apps(
    app: &App,
    catalog: &Map<String, Value>,
    listings: &HashMap<String, Vec<Map<String, Value>>>,
    status: &mut Map<String, Value>,
    auths: &Auths,
    publish: &(dyn Fn(&Map<String, Value>) + Sync),
) -> Result<(), String> {
    let arch = node_arch();
    let id = text(catalog, "id");
    let catalog_name = text(catalog, "name");
    let default_remote = &app.settings.proot_apps_remote;
    let folder = crate::fsutil::safe_join(Path::new(&app.settings.proot_apps_path), &[id])
        .ok_or_else(|| format!("Path escapes base directory: {id}"))?;
    make_dir(&folder).map_err(|error| error.to_string())?;
    let mut wanted = Vec::new();
    let mut missing = Vec::new();
    for picked in catalog["apps"].as_array().into_iter().flatten() {
        let (remote, name) = (python_str(&picked["remote"]), python_str(&picked["name"]));
        let key = Remote::parse(&remote)?.key;
        let listed = listings
            .get(&key)
            .and_then(|apps| apps.iter().find(|listed| text(listed, "name") == name))
            .cloned();
        wanted.push(listed.unwrap_or_else(|| {
            missing.push(install_name(&remote, &name, default_remote).unwrap_or_default());
            unlisted(&remote, &name)
        }));
    }
    let mut present = Map::new();
    let mut failures = Vec::new();
    status.insert("total".into(), json!(wanted.len()));
    status.insert("done".into(), json!(0));
    status.insert("current".into(), json!(""));
    publish(status);
    write_metadata(app, &folder, &wanted, status)
        .await
        .map_err(|error| error.to_string())?;
    for (done, listed) in wanted.iter().enumerate() {
        let (remote, name) = (text(listed, "remote"), text(listed, "name"));
        let image = Remote::parse(remote)?.image(name);
        let folder_name = image_folder(&image);
        status.insert("current".into(), json!(name));
        publish(status);
        let app_dir = folder.join(&folder_name);
        let mut record = Map::new();
        record.insert("image".into(), json!(image));
        record.insert("remote".into(), json!(remote));
        record.insert("name".into(), json!(name));
        let built_for = text(listed, "arch");
        if !built_for.is_empty()
            && !built_for
                .split(',')
                .any(|one| one == format!("linux/{arch}"))
        {
            record.insert("skipped".into(), json!(format!("not built for {arch}")));
        } else if let Err(error) =
            fetch_package(app, &image, &app_dir, catalog_name, auths, &mut record).await
        {
            failures.push(format!("{name}: {error}"));
            log::warn!("Could not fetch {image} for catalog '{catalog_name}': {error}");
            if app_dir.join("SHALAYER").exists() {
                record.insert("digest".into(), json!(kept_digest(&app_dir)));
                let package = app_dir.join("app.tar.gz");
                let size = crate::fsutil::joined(tokio::task::spawn_blocking(move || {
                    std::fs::metadata(package)
                }))
                .await
                .map_err(|error| error.to_string())?;
                record.insert("size".into(), json!(size.len()));
            } else {
                let _ = crate::fsutil::remove_tree(app_dir.clone()).await;
                record.insert("skipped".into(), json!(error));
            }
        }
        present.insert(folder_name, Value::Object(record));
        status.insert("done".into(), json!(done + 1));
        publish(status);
    }
    // Folders of apps no longer picked go; loose files and the metadata stay.
    let (pruned, picked): (_, Vec<String>) = (folder.clone(), present.keys().cloned().collect());
    crate::fsutil::joined(tokio::task::spawn_blocking(move || {
        for entry in std::fs::read_dir(&pruned)?.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name != "metadata" && !picked.contains(&name) && entry.path().is_dir() {
                let _ = std::fs::remove_dir_all(entry.path());
            }
        }
        Ok(())
    }))
    .await
    .map_err(|error| error.to_string())?;
    status.insert("present".into(), Value::Object(present));
    status.insert("size".into(), json!(folder_size(&folder)));
    status.insert("current".into(), json!(""));
    let mut notes = Vec::new();
    if !missing.is_empty() {
        notes.push(format!(
            "not listed by their remote: {}",
            missing.join(", ")
        ));
    }
    if !failures.is_empty() {
        notes.push(failures.join("; "));
        status.insert("state".into(), json!("error"));
        status.insert("message".into(), json!(notes.join("; ")));
    } else {
        status.insert("state".into(), json!("ready"));
        if !notes.is_empty() {
            status.insert("message".into(), json!(notes.join("; ")));
        }
    }
    Ok(())
}

/// Sync this node's copy of one record of a catalog, and keep the outcome.
async fn sync_once(app: &App, catalog: &Map<String, Value>) {
    let id = text(catalog, "id");
    let name = text(catalog, "name");
    let publish = |status: &Map<String, Value>| app.proot.set_status(id, status);
    let mut status = app.proot.status_of(id);
    let apps = catalog["apps"].as_array().cloned().unwrap_or_default();
    status.insert("state".into(), json!("syncing"));
    status.insert("message".into(), json!(""));
    status.insert("done".into(), json!(0));
    status.insert("total".into(), json!(apps.len()));
    status.insert("current".into(), json!(""));
    publish(&status);
    let remotes: Result<BTreeSet<String>, String> = apps
        .iter()
        .map(|picked| Remote::parse(&python_str(&picked["remote"])).map(|remote| remote.key))
        .collect();
    let remotes = match remotes {
        Ok(remotes) => remotes,
        Err(why) => {
            status.insert("state".into(), json!("error"));
            status.insert("message".into(), json!(why));
            status.insert("current".into(), json!(""));
            publish(&status);
            return;
        }
    };
    let mut listings = HashMap::new();
    for remote in remotes {
        match app.proot.fetch_remote(&remote, false).await {
            Ok((_, apps)) => {
                listings.insert(remote, apps);
            }
            Err(error) => {
                status.insert(
                    "message".into(),
                    json!(format!("Metadata of {remote} not fetched: {error}")),
                );
                log::warn!("Could not fetch the PRoot Apps metadata of {remote}: {error}");
            }
        }
    }
    let auths = crate::backend::registry_auths(app).await;
    match sync_apps(app, catalog, &listings, &mut status, &auths, &publish).await {
        Ok(()) => {
            status.insert("synced_revision".into(), catalog["revision"].clone());
        }
        Err(error) => {
            status.insert("state".into(), json!("error"));
            status.insert("message".into(), json!(error));
            status.insert("current".into(), json!(""));
            log::warn!("Syncing PRoot Apps catalog '{name}' failed: {error}");
        }
    }
    status.insert("synced_at".into(), json!(crate::running::now()));
    publish(&status);
    if let Some(path) = app.proot.status_file(id)
        && let Err(error) = crate::persistence::write_yaml(&path, &Value::Object(status))
    {
        log::warn!("Could not keep the sync state of catalog '{name}': {error}");
    }
}

/// Sync this node's copy of a catalog with its record, one sync per catalog at a time; a record
/// changed while its sync ran is synced again before the next may start.
pub async fn sync(app: &App, catalog_id: &str) {
    let lock = Arc::clone(
        app.proot
            .locks
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .entry(catalog_id.to_owned())
            .or_default(),
    );
    let _held = lock.lock().await;
    loop {
        let Some(current) = app.proot.get(catalog_id) else {
            return;
        };
        sync_once(app, &current).await;
        match app.proot.get(catalog_id) {
            Some(now) if now != current => {}
            _ => return,
        }
    }
}

/// Sync a catalog in the background unless a sync of it is already under way.
pub fn start(app: &Arc<App>, catalog: &Map<String, Value>) {
    let id = text(catalog, "id").to_owned();
    let mut syncs = app
        .proot
        .syncs
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if syncs.get(&id).is_some_and(|running| !running.is_finished()) {
        return;
    }
    let synced = Arc::clone(app);
    let catalog_id = id.clone();
    syncs.insert(
        id,
        tokio::spawn(async move { sync(&synced, &catalog_id).await }),
    );
}

/// Have this node's copies follow the records: the stale synced, the deleted removed.
pub fn reconcile(app: &Arc<App>) {
    for catalog in app.proot.stale() {
        start(app, &catalog);
    }
}

/// Sync every catalog that asks to be kept current, one after the other; the update job calls this.
pub async fn auto_update(app: &App) {
    for catalog in app.proot.all() {
        if crate::users::truthy(catalog.get("auto_update")) {
            sync(app, text(&catalog, "id")).await;
        }
    }
}

/// Stop the running syncs, a download at its next chunk; the shutdown calls this.
pub fn stop(app: &App) {
    STOPPING.store(true, Ordering::Relaxed);
    for (_, running) in app
        .proot
        .syncs
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .drain()
    {
        running.abort();
    }
}

#[cfg(test)]
mod tests;
