// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The web client of an application image, exported once per image digest and served by this
//! node, as the Python server's `webclient` keeps it.
//!
//! A session's page is the Selkies web client. Served by the container it is code of the image on
//! whatever origin the browser reached it on, which on the web app's origin could act as the
//! signed-in user; so the node takes the client out of the image instead, with a container of the
//! image that never starts, through the engine's copy API ([`crate::provider::export_web_client`]),
//! and serves it at `/<session id>/` itself (`X-Web-Root`). The export runs after every pull and,
//! failing that, at the first launch of the image on this node.
//!
//! Bundles live under `<node_state_path>/web/<digest>/` as the image keeps them: the one client of
//! Selkies 2.3.0 and later in `web/`, or one directory per dashboard in older images, where
//! [`dashboard_dir`] picks the one a session's `DASHBOARD` names. An export is checked whole
//! before anything is written: no entry or link may land outside the bundle, devices and pipes are
//! passed over, and it is unpacked as Python's `tarfile` data filter unpacks (no set-id bits, no
//! group or other write, owner read and write on files).

use std::collections::HashMap;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Map, Value};

use crate::fsutil::normpath;
use crate::server::App;

/// The dashboard a session without `DASHBOARD` serves.
pub const DEFAULT_DASHBOARD: &str = "selkies-dashboard";
/// Where the base image keeps the one client of Selkies 2.3.0 and later.
pub const SINGLE_CLIENT: &str = "web";
/// Bytes an export may be at most, unpacked: a dashboard is a few megabytes.
pub const MAX_BUNDLE_BYTES: u64 = 256 * 1024 * 1024;
/// How long an export of one image may take, its container's making included.
pub const EXPORT_TIMEOUT: Duration = Duration::from_secs(300);

static LOCKS: Mutex<Option<HashMap<String, Arc<tokio::sync::Mutex<()>>>>> = Mutex::new(None);

/// The directory the exported clients are kept under.
#[must_use]
pub fn bundles_root(node_state_path: &str) -> PathBuf {
    Path::new(node_state_path).join("web")
}

/// The directory of an image's exported client, by its digest.
#[must_use]
pub fn bundle_dir(node_state_path: &str, digest: &str) -> PathBuf {
    let last = digest.rsplit(':').next().unwrap_or_default();
    bundles_root(node_state_path).join(last.rsplit('/').next().unwrap_or_default())
}

/// The directory of the dashboard a session serves inside a bundle: the one its `DASHBOARD`
/// names, the default one, the single client, any other, or the bundle itself for an image that
/// keeps one client at `web_client_path`; none where the bundle holds no client.
#[must_use]
pub fn dashboard_dir(bundle: &Path, env: Option<&Map<String, Value>>) -> Option<PathBuf> {
    let named = env
        .and_then(|env| env.get("DASHBOARD"))
        .filter(|value| crate::users::truthy(Some(value)))
        .map(crate::config_store::python_str)
        .unwrap_or_default();
    let wanted = match named.trim() {
        "" => DEFAULT_DASHBOARD.to_owned(),
        name => name.to_owned(),
    };
    let mut candidates = vec![wanted, DEFAULT_DASHBOARD.into(), SINGLE_CLIENT.into()];
    let mut others: Vec<String> = std::fs::read_dir(bundle)
        .ok()?
        .filter_map(Result::ok)
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| !candidates.contains(name))
        .collect();
    others.sort();
    candidates.extend(others);
    candidates
        .iter()
        .filter(|name| !name.starts_with('.') && !name.contains('/'))
        .map(|name| bundle.join(name))
        .find(|path| path.join("index.html").is_file())
        .or_else(|| {
            bundle
                .join("index.html")
                .is_file()
                .then(|| bundle.to_path_buf())
        })
}

/// What an entry of an export is.
enum Kind {
    File,
    Dir,
    Symlink(String),
    Hardlink(String),
}

/// An entry kept, by its index in the archive.
struct Kept {
    index: usize,
    name: String,
    kind: Kind,
    mode: u32,
    mtime: u64,
}

fn archive(data: &[u8]) -> Result<tar::Archive<Box<dyn std::io::Read + '_>>, String> {
    let reader: Box<dyn std::io::Read> = if data.starts_with(&[0x1f, 0x8b]) {
        Box::new(flate2::read::GzDecoder::new(data))
    } else {
        Box::new(data)
    };
    Ok(tar::Archive::new(reader))
}

/// Check every entry of an export as `webclient._unpack` checks it: what is kept, under its name
/// with the exported directory's own first component dropped.
fn checked(data: &[u8], top: &str) -> Result<Vec<Kept>, String> {
    let mut kept = Vec::new();
    let mut total = 0u64;
    let mut archive = archive(data)?;
    for (index, entry) in archive
        .entries()
        .map_err(|error| error.to_string())?
        .enumerate()
    {
        let entry = entry.map_err(|error| error.to_string())?;
        let raw = String::from_utf8_lossy(&entry.path_bytes()).into_owned();
        let raw = raw.trim_end_matches('/').to_owned();
        let mut name = normpath(&raw);
        if name.starts_with('/') || name.starts_with("..") || raw.starts_with('/') {
            return Err(format!(
                "The export names a path outside the bundle: '{raw}'."
            ));
        }
        if !top.is_empty() {
            if name == top {
                continue;
            }
            if let Some(rest) = name.strip_prefix(&format!("{top}/")).map(str::to_owned) {
                name = rest;
            }
        }
        let header = entry.header();
        let link = || {
            entry
                .link_name_bytes()
                .map(|link| String::from_utf8_lossy(&link).into_owned())
                .unwrap_or_default()
        };
        let kind = match header.entry_type() {
            tar::EntryType::Symlink | tar::EntryType::Link => {
                let linkname = link();
                let base = Path::new(&name)
                    .parent()
                    .map(|parent| parent.to_string_lossy().into_owned())
                    .unwrap_or_default();
                let joined = if base.is_empty() {
                    linkname.clone()
                } else {
                    format!("{base}/{linkname}")
                };
                if normpath(&joined).starts_with("..") || linkname.starts_with('/') {
                    return Err(format!("The export links outside the bundle: '{name}'."));
                }
                if header.entry_type() == tar::EntryType::Symlink {
                    Kind::Symlink(linkname)
                } else {
                    Kind::Hardlink(linkname)
                }
            }
            kind if kind.is_file() => Kind::File,
            tar::EntryType::Directory => Kind::Dir,
            _ => continue,
        };
        total += header.size().unwrap_or(0);
        if total > MAX_BUNDLE_BYTES {
            return Err("The export is larger than a web client can be.".into());
        }
        kept.push(Kept {
            index,
            name,
            kind,
            mode: header.mode().unwrap_or(0o644),
            mtime: header.mtime().unwrap_or(0),
        });
    }
    Ok(kept)
}

fn set_times(path: &Path, mtime: u64) {
    let when = std::time::UNIX_EPOCH + Duration::from_secs(mtime);
    let times = std::fs::FileTimes::new()
        .set_accessed(when)
        .set_modified(when);
    if let Ok(file) = std::fs::File::open(path) {
        let _ = file.set_times(times);
    }
}

/// Where a path lands as `os.path.realpath` resolves it: the links of the part that exists
/// followed, the rest taken as written.
fn resolved(path: &Path) -> PathBuf {
    let mut rest = Vec::new();
    let mut existing = path.to_path_buf();
    loop {
        if let Ok(real) = existing.canonicalize() {
            let joined = rest
                .iter()
                .rev()
                .fold(real, |path: PathBuf, part: &std::ffi::OsString| {
                    path.join(part)
                });
            return PathBuf::from(normpath(&joined.to_string_lossy()));
        }
        match (existing.file_name(), existing.parent()) {
            (Some(name), Some(parent)) => {
                rest.push(name.to_os_string());
                existing = parent.to_path_buf();
            }
            _ => return PathBuf::from(normpath(&path.to_string_lossy())),
        }
    }
}

/// Unpack an export into `target`, refusing anything that would land outside it, as the data
/// filter does: each entry's place and each link's target resolved against what is on disk then.
///
/// # Errors
///
/// An entry or link outside the bundle, an export larger than [`MAX_BUNDLE_BYTES`], or what
/// writing it failed with.
pub fn unpack(data: &[u8], target: &Path, top: &str) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt as _;
    let kept = checked(data, top)?;
    let wanted: HashMap<usize, &Kept> = kept.iter().map(|entry| (entry.index, entry)).collect();
    let failed = |error: std::io::Error| error.to_string();
    let mut directories = Vec::new();
    let root = target.canonicalize().map_err(failed)?;
    let mut archive = archive(data)?;
    for (index, entry) in archive.entries().map_err(failed)?.enumerate() {
        let mut entry = entry.map_err(failed)?;
        let Some(member) = wanted.get(&index) else {
            continue;
        };
        let path = target.join(&member.name);
        let outside = |path: &Path| !resolved(path).starts_with(&root);
        let link_outside = match &member.kind {
            Kind::Symlink(linkname) => outside(&path.parent().unwrap_or(target).join(linkname)),
            Kind::Hardlink(linkname) => outside(&target.join(linkname)),
            _ => false,
        };
        if outside(&path) || link_outside {
            return Err(format!(
                "The export places '{}' outside the bundle.",
                member.name
            ));
        }
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(failed)?;
        }
        match &member.kind {
            Kind::Dir => {
                std::fs::create_dir_all(&path).map_err(failed)?;
                directories.push((path, member.mtime));
            }
            Kind::File => {
                let mut content = Vec::new();
                entry.read_to_end(&mut content).map_err(failed)?;
                std::fs::write(&path, content).map_err(failed)?;
                let mut mode = member.mode & 0o755;
                if mode & 0o100 == 0 {
                    mode &= !0o111;
                }
                std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode | 0o600))
                    .map_err(failed)?;
                set_times(&path, member.mtime);
            }
            Kind::Symlink(linkname) => {
                std::os::unix::fs::symlink(linkname, &path).map_err(failed)?;
            }
            Kind::Hardlink(linkname) => {
                let linked = normpath(linkname);
                let linked = linked.strip_prefix(&format!("{top}/")).unwrap_or(&linked);
                std::fs::hard_link(target.join(linked), &path).map_err(failed)?;
            }
        }
    }
    for (path, mtime) in directories.iter().rev() {
        set_times(path, *mtime);
    }
    Ok(())
}

/// Export an image's client into its bundle directory.
async fn export(app: &App, image: &str, digest: &str) -> Result<PathBuf, String> {
    use std::os::unix::fs::{DirBuilderExt as _, PermissionsExt as _};
    let settings = &app.settings;
    let root = bundles_root(&settings.node_state_path);
    let target = bundle_dir(&settings.node_state_path, digest);
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&root)
        .map_err(|error| error.to_string())?;
    let instance = app
        .running
        .host
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .instance_name
        .clone();
    let data = tokio::time::timeout(
        EXPORT_TIMEOUT,
        crate::provider::export_web_client(
            image,
            &settings.web_client_path,
            &settings.image_mirrors,
            &instance,
        ),
    )
    .await
    .map_err(|_| "the export took too long".to_owned())??;
    let staging = tempfile::Builder::new()
        .prefix(".export-")
        .permissions(std::fs::Permissions::from_mode(0o700))
        .tempdir_in(&root)
        .map_err(|error| error.to_string())?;
    let top = settings
        .web_client_path
        .trim_end_matches('/')
        .rsplit('/')
        .next()
        .unwrap_or_default()
        .to_owned();
    let place = staging.path().to_path_buf();
    tokio::task::spawn_blocking(move || {
        unpack(&data, &place, &top)?;
        if dashboard_dir(&place, None).is_none() {
            return Err(String::new());
        }
        Ok(())
    })
    .await
    .map_err(|error| error.to_string())?
    .map_err(|why| {
        if why.is_empty() {
            format!(
                "'{}' in the image holds no web client (no index.html).",
                settings.web_client_path
            )
        } else {
            why
        }
    })?;
    if let Err(error) = std::fs::rename(staging.path(), &target) {
        // Another export of the same image got in first.
        if !target.is_dir() {
            return Err(error.to_string());
        }
    }
    let short: String = digest.chars().take(19).collect();
    log::info!("Exported the web client of '{image}' ({short}).");
    Ok(target)
}

/// The digest of the image sessions of `image` run now, pulling it where none is known; recorded
/// where an installed application runs it.
async fn digest(app: &App, image: &str) -> Result<Option<String>, String> {
    let mirrors = &app.settings.image_mirrors;
    let mut info = crate::provider::local_image_info(image, mirrors)
        .await
        .map_err(|error| error.to_string())?;
    if info.is_none() {
        let client = crate::docker::client().await?;
        let reference = crate::registries::mirror(image, mirrors);
        crate::provider::pull(&client, &reference, &app.settings.registry_auth_path)
            .await
            .map_err(|failure| failure.to_string())?;
        info = crate::provider::local_image_info(image, mirrors)
            .await
            .map_err(|error| error.to_string())?;
    }
    let installed = app
        .catalog
        .read()
        .await
        .apps()
        .any(|entry| entry["provider_config"]["image"].as_str() == Some(image));
    if let Some(found) = info.as_ref().filter(|_| installed) {
        app.running.record_image(image, Some(found));
    }
    Ok(info.and_then(|info| info["id"].as_str().map(str::to_owned)))
}

/// The bundle directory of an image's client, exported where this node has none.
///
/// # Errors
///
/// An image without a digest, or an export that failed.
pub async fn ensure(app: &App, image: &str) -> Result<PathBuf, String> {
    let Some(digest) = digest(app, image)
        .await?
        .filter(|digest| !digest.is_empty())
    else {
        return Err(format!(
            "The digest of image '{image}' is unknown; pull it first."
        ));
    };
    let target = bundle_dir(&app.settings.node_state_path, &digest);
    if target.is_dir() {
        return Ok(target);
    }
    let lock = LOCKS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get_or_insert_default()
        .entry(digest.clone())
        .or_default()
        .clone();
    let _held = lock.lock().await;
    if target.is_dir() {
        return Ok(target);
    }
    export(app, image, &digest)
        .await
        .map_err(|why| format!("The web client of image '{image}' could not be exported: {why}"))
}

/// Export an image's client after a pull, logging a failure rather than raising it.
pub async fn export_quietly(app: &App, image: &str) {
    if let Err(why) = ensure(app, image).await {
        log::warn!("{why}");
    }
}

/// The directory a new session's client is served from: none where it could not be exported and
/// the session may be served by its container.
///
/// # Errors
///
/// Why, where `required` (a web sign-in's session on the web app's origin) and it cannot be had.
pub async fn root_for_session(
    app: &App,
    image: &str,
    env: &Map<String, Value>,
    required: bool,
) -> Result<Option<String>, String> {
    let found = async {
        let bundle = ensure(app, image).await?;
        let env = env.clone();
        tokio::task::spawn_blocking(move || dashboard_dir(&bundle, Some(&env)))
            .await
            .map_err(|error| error.to_string())?
            .ok_or_else(|| format!("The exported client of image '{image}' holds no dashboard."))
    };
    match found.await {
        Ok(root) => Ok(Some(root.to_string_lossy().into_owned())),
        Err(why) if required => Err(format!(
            "{why} A session of a web sign-in is served by this node's copy of the application's web client; see SEALSKIN_WEB_CLIENT_PATH."
        )),
        Err(why) => {
            log::warn!("{why} The container serves its own web client.");
            Ok(None)
        }
    }
}

#[cfg(test)]
mod tests;
