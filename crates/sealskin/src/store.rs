// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The shared records as objects under fixed keys, kept in this node's own files, as the Python
//! server's `store.FileStore` keeps them: what this node serves to the nodes that joined through
//! it. An object's entity tag is the SHA-256 of its bytes; a write may be conditional on it or on
//! the object's absence.
//!
//! A bucket (`SEALSKIN_STORE_URL`) and another node's store, which a node that joined with a code
//! keeps its records on, are not ported: such a node does not start.

use std::io::Write as _;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use crate::cluster::hex;
use crate::server::App;
use crate::settings::Settings;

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

/// A conditional write found the object changed, or already there.
#[derive(Debug)]
pub enum Failed {
    /// The condition does not hold.
    Conflict,
    /// The file could not be read or written.
    Io(std::io::Error),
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

/// An object of the store this node keeps the shared records in: its bytes and entity tag, none
/// where it does not exist.
///
/// # Errors
///
/// The store could not be read.
pub fn get(app: &App, key: &str) -> Result<Option<(Vec<u8>, String)>, Failed> {
    Ok(app.files.get(&app.settings, key))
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
    app.files.put(&app.settings, key, data, if_match, if_absent)
}

/// This node's files as a store of objects.
#[derive(Default)]
pub struct FileStore {
    lock: Mutex<()>,
}

impl FileStore {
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
                if let Some(data) = read(&root) {
                    found.insert((*mount).to_owned(), tag_of(&data).into());
                }
                continue;
            }
            walk(&root, &root, mount, prefix, &mut found);
        }
        found
    }
}

/// The files under `directory`, in name order, names starting with `.` passed over.
fn walk(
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
            let is_dir = std::fs::metadata(entry.path()).is_ok_and(|metadata| metadata.is_dir());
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
            && let Some(data) = read(path)
        {
            found.insert(key, tag_of(&data).into());
        }
    }
    for (_, path, is_dir) in entries {
        if is_dir {
            walk(root, &path, mount, prefix, found);
        }
    }
}
