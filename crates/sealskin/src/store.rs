// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The shared records as objects under fixed keys, as the Python server's `store` keeps them.
//!
//! A node keeps them in its own files ([`FileStore`]: an object's entity tag is the SHA-256 of
//! its bytes), which it serves to the nodes that joined through it; in a bucket of an
//! S3-compatible service (`SEALSKIN_STORE_URL`); or on the node it joined with a code. Either
//! remote store is mirrored into this node's files ([`Mirrored`]) and installed for the process
//! ([`install`]), and `persistence` then reads and writes a shared object there, each write
//! conditional on the object being as this node last read it. A write may be conditional on an
//! object's tag or on its absence.

use std::io::{Read as _, Write as _};
use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};

use crate::cluster::hex;
use crate::server::App;
use crate::settings::Settings;

mod mirror;
mod remote;

pub use mirror::Mirrored;
pub use remote::{PeerStore, Remote, S3Store, blocking};

/// Key prefixes (or whole keys) of the shared objects, and the setting naming where each is kept.
/// Reads the path a mount is kept at from the settings.
type Root = fn(&Settings) -> &str;

const MOUNTS: &[(&str, Root)] = &[
    ("installed_apps.yml", |s| &s.installed_apps_path),
    ("app_stores.yml", |s| &s.app_stores_path),
    ("proot_catalogs.yml", |s| &s.proot_catalogs_path),
    ("browser_policies.yml", |s| &s.browser_policies_path),
    ("collaboration_profiles.yml", |s| {
        &s.collaboration_profiles_path
    }),
    ("vpn_profiles.yml", |s| &s.vpn_profiles_path),
    ("bakery/", |s| &s.bakery_path),
    ("app_templates/", |s| &s.app_templates_path),
    ("keys/", |s| &s.keys_base_path),
    ("groups/", |s| &s.groups_base_path),
    ("branding/", |s| &s.branding_path),
    ("dashboards/", |s| &s.dashboards_path),
    ("app_icons/", |s| &s.app_icons_path),
    ("cluster/", |s| &s.cluster_path),
    ("files/", |s| &s.shared_files_path),
];

/// Prefixes [`Mirrored::changed`] watches: everything shared but the users' files, which sync
/// on their own.
pub const WATCHED: [&str; 14] = [
    "installed_apps.yml",
    "app_stores.yml",
    "proot_catalogs.yml",
    "browser_policies.yml",
    "collaboration_profiles.yml",
    "vpn_profiles.yml",
    "bakery/",
    "app_templates/",
    "keys/",
    "groups/",
    "branding/",
    "dashboards/",
    "app_icons/",
    "cluster/",
];
/// Objects under the watched prefixes that come and go without meaning a record changed.
pub const UNWATCHED: [&str; 2] = ["cluster/leases/", "cluster/probe/"];

/// Why a store did not do what it was asked.
#[derive(Debug)]
pub enum Failed {
    /// A condition does not hold: the object changed, or is already there.
    Conflict,
    /// The store could not be reached.
    Unavailable(String),
    /// The file could not be read or written, or the store refused.
    Io(std::io::Error),
}

/// What a write another node got in ahead of is answered with.
pub const CONFLICT: &str = "Another node changed this record. Reload and try again.";

impl std::fmt::Display for Failed {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Conflict => formatter.write_str(CONFLICT),
            Self::Unavailable(reason) => formatter.write_str(reason),
            Self::Io(error) => error.fmt(formatter),
        }
    }
}

impl std::error::Error for Failed {}

impl From<Failed> for std::io::Error {
    fn from(failed: Failed) -> Self {
        match failed {
            Failed::Io(error) => error,
            other => Self::other(other),
        }
    }
}

/// Whether an error's words are those of a store that did not answer.
#[must_use]
pub fn is_unavailable(text: &str) -> bool {
    [
        "The object store did not answer",
        "The object store answered",
        "The node that keeps the store did not answer",
        "The node that keeps the store answered",
    ]
    .iter()
    .any(|start| text.starts_with(start))
}

impl From<std::io::Error> for Failed {
    fn from(error: std::io::Error) -> Self {
        Self::Io(error)
    }
}

fn absolute(path: &str) -> PathBuf {
    std::path::absolute(path).unwrap_or_else(|_| PathBuf::from(path))
}

/// The local file that holds the object `key` names; none for a key outside the shared prefixes
/// or one that steps out of its mount.
#[must_use]
pub fn path_for(settings: &Settings, key: &str) -> Option<PathBuf> {
    for (prefix, setting) in MOUNTS {
        let root = absolute(setting(settings));
        if !prefix.ends_with('/') {
            if key == *prefix {
                return Some(root);
            }
            continue;
        }
        if let Some(rest) = key.strip_prefix(prefix) {
            let parts: Vec<&str> = rest.split('/').collect();
            if parts.iter().any(|part| {
                part.is_empty() || *part == "." || *part == ".." || part.starts_with(".tmp-")
            }) {
                return None;
            }
            return Some(parts.iter().fold(root, |path, part| path.join(part)));
        }
    }
    None
}

fn tag_of(data: &[u8]) -> String {
    hex(aws_lc_rs::digest::digest(&aws_lc_rs::digest::SHA256, data).as_ref())
}

fn read(path: &Path) -> Option<Vec<u8>> {
    std::fs::read(path).ok()
}

/// [`tag_of`] a file, read in pieces: a user's shared file may be large.
fn tag_of_file(path: &Path) -> Option<String> {
    let mut file = std::fs::File::open(path).ok()?;
    let mut hash = aws_lc_rs::digest::Context::new(&aws_lc_rs::digest::SHA256);
    let mut piece = vec![0; 1 << 16];
    loop {
        match file.read(&mut piece).ok()? {
            0 => return Some(hex(hash.finish().as_ref())),
            length => hash.update(&piece[..length]),
        }
    }
}

static REMOTE: RwLock<Option<Arc<Mirrored>>> = RwLock::new(None);

/// Keep the shared records in `store` from now on, or in this node's files again.
pub fn install(store: Option<Mirrored>) {
    *REMOTE
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = store.map(Arc::new);
}

/// The remote store the shared records are kept in; none where they are this node's files.
#[must_use]
pub fn remote() -> Option<Arc<Mirrored>> {
    REMOTE
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone()
}

/// The key of the shared object kept at `path`, none for a node's own file.
#[must_use]
pub fn key_for(settings: &Settings, path: &Path) -> Option<String> {
    let absolute = crate::fsutil::abspath(path);
    for (prefix, setting) in MOUNTS {
        let root = crate::fsutil::abspath(Path::new(setting(settings)));
        if prefix.ends_with('/') {
            if absolute == root {
                return Some((*prefix).to_owned());
            }
            if let Ok(rest) = absolute.strip_prefix(&root) {
                return Some(format!("{prefix}{}", rest.to_string_lossy()));
            }
        } else if absolute == root {
            return Some((*prefix).to_owned());
        }
    }
    None
}

/// The remote store a path is kept in and its key there; none where it is a file read and
/// written in place.
#[must_use]
pub fn shared(path: &Path) -> Option<(Arc<Mirrored>, String)> {
    let store = remote()?;
    let key = key_for(store.settings(), path)?;
    Some((store, key))
}

/// An object of the store this node keeps the shared records in: its bytes and entity tag, none
/// where it does not exist.
///
/// # Errors
///
/// The store could not be read.
pub fn get(app: &App, key: &str) -> Result<Option<(Vec<u8>, String)>, Failed> {
    match remote() {
        Some(store) => Ok(store.get(key)),
        None => Ok(app.files.get(&app.settings, key)),
    }
}

/// Write an object of the store this node keeps the shared records in: its new tag.
///
/// # Errors
///
/// [`Failed::Conflict`] where the condition does not hold.
pub fn put(
    app: &App,
    key: &str,
    data: &[u8],
    if_match: Option<&str>,
    if_absent: bool,
) -> Result<String, Failed> {
    match remote() {
        Some(store) => store.put(key, data, if_match, if_absent),
        None => app.files.put(&app.settings, key, data, if_match, if_absent),
    }
}

/// Delete an object of the store this node keeps the shared records in; a missing one is no
/// error.
///
/// # Errors
///
/// The store failed.
pub fn delete(app: &App, key: &str) -> Result<(), Failed> {
    match remote() {
        Some(store) => store.delete(key, None),
        None => app.files.delete(&app.settings, key, None),
    }
}

/// The entity tag of every object of the store this node keeps the shared records in whose key
/// starts with `prefix`.
#[must_use]
pub fn list(app: &App, prefix: &str) -> serde_json::Map<String, serde_json::Value> {
    match remote() {
        Some(store) => store.list(prefix),
        None => app.files.list(&app.settings, prefix),
    }
}

/// The store built from `store_url`: none for this node's files.
///
/// # Errors
///
/// A URL that names no usable store, or a bucket without its keys.
pub fn from_url(settings: &Settings) -> Result<Option<Mirrored>, String> {
    let url = settings.store_url.as_str();
    if url.is_empty() || url == "file" {
        return Ok(None);
    }
    let unusable = || {
        "SEALSKIN_STORE_URL is `file` or `s3://<bucket>/<prefix>?endpoint=<url>&region=<region>`."
            .to_owned()
    };
    let parts = url::Url::parse(url).map_err(|_| unusable())?;
    let bucket = parts.host_str().unwrap_or_default();
    if parts.scheme() != "s3" || bucket.is_empty() {
        return Err(unusable());
    }
    let query: std::collections::HashMap<String, String> = parts
        .query_pairs()
        .map(|(name, value)| (name.into_owned(), value.into_owned()))
        .collect();
    let region = query
        .get("region")
        .filter(|region| !region.is_empty())
        .map_or("us-east-1", String::as_str);
    let endpoint = query
        .get("endpoint")
        .filter(|endpoint| !endpoint.is_empty())
        .cloned()
        .unwrap_or_else(|| format!("https://s3.{region}.amazonaws.com"));
    if settings.store_access_key.is_empty() || settings.store_secret_key.is_empty() {
        return Err(
            "An S3 store needs SEALSKIN_STORE_ACCESS_KEY and SEALSKIN_STORE_SECRET_KEY.".into(),
        );
    }
    let bucket_store = S3Store::new(
        &endpoint,
        bucket,
        parts.path(),
        (&settings.store_access_key, &settings.store_secret_key),
        region,
    );
    Ok(Some(Mirrored::new(
        Remote::S3(bucket_store),
        settings.clone(),
    )))
}

/// Prove that a bucket honors conditional writes, with one object written and removed: a
/// service may accept `If-Match` and `If-None-Match` and overwrite anyway, which two nodes would
/// then do to each other's records unseen. Nothing for any other store, which honors them by
/// construction.
///
/// # Errors
///
/// A write the condition should have refused went through, one with the right tag was refused,
/// or the store did not answer.
pub fn verify() -> Result<(), Failed> {
    let Some(store) = remote() else {
        return Ok(());
    };
    if !matches!(store.remote, Remote::S3(_)) {
        return Ok(());
    }
    let key = format!("cluster/probe/{}", crate::application_keys::random_hex(6));
    let tag = store.remote.put(&key, b"probe", None, true)?;
    let proved = (|| {
        for (if_match, if_absent, refused) in [
            (None, true, "If-None-Match"),
            (Some("\"0\""), false, "If-Match"),
        ] {
            match store.remote.put(&key, b"overwritten", if_match, if_absent) {
                Err(Failed::Conflict) => {}
                Err(other) => return Err(other),
                Ok(_) => {
                    return Err(Failed::Io(std::io::Error::other(format!(
                        "The object store took a write that {refused} should have refused, so two nodes could overwrite each other's records unseen. Use a service that honors conditional writes."
                    ))));
                }
            }
        }
        match store.remote.put(&key, b"probe", Some(&tag), false) {
            Err(Failed::Conflict) => Err(Failed::Io(std::io::Error::other(
                "The object store refused a write with the right entity tag, so no record could ever be changed.",
            ))),
            other => other.map(drop),
        }
    })();
    if let Err(error) = store.remote.delete(&key, None) {
        log::warn!("Could not remove the probe object '{key}': {error}");
    }
    proved
}

/// What the dashboard shows about the store: its kind, where it is, and whether it answers.
#[must_use]
pub fn describe() -> serde_json::Value {
    let Some(store) = remote() else {
        return serde_json::json!({ "kind": "file", "detail": "", "reachable": true });
    };
    let (kind, detail) = match &store.remote {
        Remote::S3(bucket) => (
            "s3",
            format!("{}/{}/{}", bucket.endpoint, bucket.bucket, bucket.prefix),
        ),
        Remote::Peer(_) => ("peer", String::new()),
    };
    serde_json::json!({ "kind": kind, "detail": detail, "reachable": store.reachable() })
}

/// This node's files as a store of objects.
#[derive(Default)]
pub struct FileStore {
    lock: Mutex<()>,
    /// Each file's content hash with what its status was, so a listing hashes a file again only
    /// once it changed.
    tags: Mutex<std::collections::HashMap<PathBuf, (Stamp, String)>>,
}

/// What changes with a file's content: its inode, size, and the times of its content and status.
type Stamp = (u64, u64, (i64, i64), (i64, i64));

impl FileStore {
    fn tags(
        &self,
    ) -> std::sync::MutexGuard<'_, std::collections::HashMap<PathBuf, (Stamp, String)>> {
        self.tags
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// The content hash of `path`, hashed again only where its status changed.
    fn tag(&self, path: &Path) -> Option<String> {
        let file = std::fs::metadata(path).ok();
        let Some(metadata) = file.filter(std::fs::Metadata::is_file) else {
            self.tags().remove(path);
            return None;
        };
        let stamp = (
            metadata.ino(),
            metadata.len(),
            (metadata.mtime(), metadata.mtime_nsec()),
            (metadata.ctime(), metadata.ctime_nsec()),
        );
        if let Some((held, tag)) = self.tags().get(path)
            && *held == stamp
        {
            return Some(tag.clone());
        }
        // Not under the lock: a large file takes a while, and other listings go on meanwhile.
        let tag = tag_of_file(path)?;
        self.tags().insert(path.to_path_buf(), (stamp, tag.clone()));
        Some(tag)
    }

    /// An object's bytes and entity tag, none where it does not exist.
    #[must_use]
    pub fn get(&self, settings: &Settings, key: &str) -> Option<(Vec<u8>, String)> {
        let data = read(&path_for(settings, key)?)?;
        let tag = tag_of(&data);
        Some((data, tag))
    }

    /// Replace the object `key` names atomically, private to the server's user: its new tag.
    ///
    /// # Errors
    ///
    /// [`Failed::Conflict`] where `if_match` names another tag or `if_absent` finds one.
    pub fn put(
        &self,
        settings: &Settings,
        key: &str,
        data: &[u8],
        if_match: Option<&str>,
        if_absent: bool,
    ) -> Result<String, Failed> {
        let path = path_for(settings, key)
            .ok_or_else(|| Failed::Io(std::io::Error::other("not a shared object")))?;
        let _held = self
            .lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        // A condition is checked against the content itself: two writes of one size within a
        // tick of the file system's clock leave the same time behind.
        let current = read(&path).map(|held| tag_of(&held));
        if (if_absent && current.is_some())
            || if_match.is_some_and(|tag| current.as_deref() != Some(tag))
        {
            return Err(Failed::Conflict);
        }
        let directory = path.parent().unwrap_or(Path::new("."));
        std::fs::create_dir_all(directory)?;
        let mut temporary = tempfile::Builder::new()
            .prefix(".tmp-")
            .tempfile_in(directory)?;
        temporary.write_all(data)?;
        temporary.as_file().sync_all()?;
        temporary
            .as_file()
            .set_permissions(std::fs::Permissions::from_mode(0o600))?;
        temporary.persist(&path).map_err(|error| error.error)?;
        Ok(tag_of(data))
    }

    /// Remove the object `key` names; a missing one is no error.
    ///
    /// # Errors
    ///
    /// [`Failed::Conflict`] where `if_match` names another tag.
    pub fn delete(
        &self,
        settings: &Settings,
        key: &str,
        if_match: Option<&str>,
    ) -> Result<(), Failed> {
        let path = path_for(settings, key)
            .ok_or_else(|| Failed::Io(std::io::Error::other("not a shared object")))?;
        let _held = self
            .lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(current) = read(&path).map(|held| tag_of(&held)) else {
            return Ok(());
        };
        if if_match.is_some_and(|tag| tag != current) {
            return Err(Failed::Conflict);
        }
        std::fs::remove_file(&path)?;
        self.tags().remove(&path);
        Ok(())
    }

    /// The entity tag of every object whose key starts with `prefix`.
    #[must_use]
    pub fn list(
        &self,
        settings: &Settings,
        prefix: &str,
    ) -> serde_json::Map<String, serde_json::Value> {
        let mut found = serde_json::Map::new();
        for (mount, setting) in MOUNTS {
            if !(mount.starts_with(prefix) || prefix.starts_with(mount)) {
                continue;
            }
            let root = absolute(setting(settings));
            if !mount.ends_with('/') {
                if let Some(tag) = self.tag(&root) {
                    found.insert((*mount).to_owned(), tag.into());
                }
                continue;
            }
            self.walk(&root, &root, mount, prefix, &mut found);
        }
        found
    }

    /// The files under `directory`, in name order, names starting with `.` passed over.
    fn walk(
        &self,
        root: &Path,
        directory: &Path,
        mount: &str,
        prefix: &str,
        found: &mut serde_json::Map<String, serde_json::Value>,
    ) {
        let Ok(entries) = std::fs::read_dir(directory) else {
            return;
        };
        let mut entries: Vec<(String, PathBuf, bool)> = entries
            .filter_map(Result::ok)
            .filter_map(|entry| {
                let name = entry.file_name().into_string().ok()?;
                let is_dir =
                    std::fs::metadata(entry.path()).is_ok_and(|metadata| metadata.is_dir());
                Some((name, entry.path(), is_dir))
            })
            .filter(|(name, _, _)| !name.starts_with('.'))
            .collect();
        entries.sort_by(|a, b| a.0.cmp(&b.0));
        for (_, path, is_dir) in &entries {
            if *is_dir {
                continue;
            }
            let relative = path
                .strip_prefix(root)
                .unwrap_or(path)
                .to_string_lossy()
                .into_owned();
            let key = format!("{mount}{relative}");
            if key.starts_with(prefix)
                && let Some(tag) = self.tag(path)
            {
                found.insert(key, tag.into());
            }
        }
        for (_, path, is_dir) in entries {
            if is_dir {
                self.walk(root, &path, mount, prefix, found);
            }
        }
    }
}
