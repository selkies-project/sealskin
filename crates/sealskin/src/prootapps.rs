// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! PRoot Apps catalogs: folders of application packages that sessions install from, as the
//! Python server's `prootapps` keeps their records.
//!
//! A catalog is a shared record of `proot_catalogs.yml` naming the apps an administrator picked
//! from one or more remotes. A remote ([`Remote`]) is a repository built like
//! linuxserver/proot-apps: its `metadata/metadata.yml` lists the apps and each app is a one-layer
//! image tagged with its name under one registry prefix. A GitHub `owner/repo` names one served
//! from raw.githubusercontent.com with images on `ghcr.io/<owner>/<repo>`; any other is named by
//! the base URL `metadata/` is served under and the registry prefix, one space apart.
//!
//! Every node keeps its own copy of a catalog's content under `proot_apps_path/<id>` and the
//! state of that copy in `node_state_path/proot-apps/<id>.yml`; a catalog that is no longer a
//! record loses both. The copy follows the record ([`sync`]): a node syncs a catalog whenever the
//! record's `revision` is newer than its copy, and the update job syncs every catalog that asks
//! for it.

pub mod sync;

use std::collections::HashMap;
use std::io;
use std::os::unix::fs::DirBuilderExt as _;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex, RwLock};
use std::time::{Duration, Instant};

use regex::Regex;
use serde_json::{Map, Value, json};

use crate::config_store::python_str;
use crate::form::{self, Field, Kind};
use crate::persistence;
use crate::users::truthy;

/// What [`Remote::parse`] refuses with.
/// Where a session mounts its user's catalog.
pub const MOUNT_PATH: &str = "/mnt/proot-apps";
/// The refusal of a remote setting that is none.
pub const NOT_A_REMOTE: &str = "A remote is a GitHub owner/repo, or the base URL of a proot-apps repository and the registry of its images, separated by a space.";
/// How long a remote's metadata is served from memory before it is fetched again.
const REMOTE_CACHE: Duration = Duration::from_secs(900);
/// How long a fetch of a remote's metadata may take.
const REMOTE_TIMEOUT: Duration = Duration::from_secs(20);

static SHORTHAND: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+$").expect("a pattern"));
static URL_FORM: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(https?://\S+) (\S+)$").expect("a pattern"));
static REGISTRY: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[a-z0-9.-]+(:\d+)?(/[a-z0-9._-]+)+$").expect("a pattern"));
// Python's `$` also matches before a final newline.
static ICON: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[A-Za-z0-9][A-Za-z0-9._-]*\n?$").expect("a pattern"));

/// A PRoot Apps remote: where its metadata is served and the registry its apps are tags of.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Remote {
    /// The remote as records and listings name it: `owner/repo` in lower case, or the base URL
    /// and the registry one space apart.
    pub key: String,
    /// URL of the `metadata/` directory, holding `metadata.yml` and `img/`.
    pub metadata: String,
    /// Image prefix the apps are tags of, `ghcr.io/owner/repo`.
    pub registry: String,
}

impl Remote {
    /// A remote from a GitHub `owner/repo`, or a base URL and a registry separated by a space.
    ///
    /// # Errors
    ///
    /// [`NOT_A_REMOTE`] for anything else.
    pub fn parse(remote: &str) -> Result<Self, String> {
        let text = remote.split_whitespace().collect::<Vec<_>>().join(" ");
        if SHORTHAND.is_match(&text) {
            let key = text.to_lowercase();
            return Ok(Self {
                metadata: format!("https://raw.githubusercontent.com/{key}/master/metadata"),
                registry: format!("ghcr.io/{key}"),
                key,
            });
        }
        if let Some(found) = URL_FORM.captures(&text) {
            let registry = found[2].to_lowercase();
            if REGISTRY.is_match(&registry) {
                let base = found[1].trim_end_matches('/');
                return Ok(Self {
                    key: format!("{base} {registry}"),
                    metadata: format!("{base}/metadata"),
                    registry,
                });
            }
        }
        Err(NOT_A_REMOTE.into())
    }

    /// The URL of the metadata file.
    #[must_use]
    pub fn metadata_url(&self) -> String {
        format!("{}/metadata.yml", self.metadata)
    }

    /// The URL of an icon the metadata names.
    #[must_use]
    pub fn icon_url(&self, icon: &str) -> String {
        format!("{}/img/{icon}", self.metadata)
    }

    /// The image reference of an app.
    #[must_use]
    pub fn image(&self, name: &str) -> String {
        format!("{}:{name}", self.registry)
    }

    /// Whether short names belong to this remote: it is `default_remote`.
    #[must_use]
    pub fn is_default(&self, default_remote: &str) -> bool {
        Self::parse(default_remote).is_ok_and(|default| default.key == self.key)
    }
}

/// The registry the short names of a session's catalog are tags of, from `proot_apps_remote`;
/// none when the setting is no remote.
#[must_use]
pub fn default_repo(default_remote: &str) -> Option<String> {
    Remote::parse(default_remote)
        .ok()
        .map(|remote| remote.registry)
}

/// The folder `proot-apps` keeps an image under: the reference with `/` and `:` as `_`.
#[must_use]
pub fn image_folder(image: &str) -> String {
    image.replace(['/', ':'], "_")
}

/// What a user types to install an app: the short name from the default remote, else the image.
///
/// # Errors
///
/// A remote that is none.
pub fn install_name(remote: &str, name: &str, default_remote: &str) -> Result<String, String> {
    let parsed = Remote::parse(remote)?;
    Ok(if parsed.is_default(default_remote) {
        name.to_owned()
    } else {
        parsed.image(name)
    })
}

/// The file name an icon is kept under in a catalog, distinct per remote.
///
/// # Errors
///
/// A remote that is none.
pub fn icon_file(remote: &str, icon: &str, default_remote: &str) -> Result<String, String> {
    let parsed = Remote::parse(remote)?;
    Ok(if parsed.is_default(default_remote) {
        icon.to_owned()
    } else {
        format!("{}_{icon}", image_folder(&parsed.registry))
    })
}

/// The apps a remote's metadata lists, as `{remote, name, full_name, description, arch,
/// category, icon, disabled}`.
///
/// # Errors
///
/// Metadata that is not YAML, or holds no `include` list.
pub fn parse_metadata(raw: &[u8], remote: &str) -> Result<Vec<Map<String, Value>>, Fetch> {
    let text =
        std::str::from_utf8(raw).map_err(|error| Fetch::Invalid(decode_error(raw, &error)))?;
    let document =
        crate::yaml::parse(text).map_err(|error| Fetch::Unreadable(error.to_string()))?;
    let entries = document
        .as_object()
        .and_then(|document| document.get("include"))
        .and_then(Value::as_array)
        .ok_or_else(|| Fetch::Invalid("The metadata has no `include` list.".into()))?;
    let text_of = |value: Option<&Value>| value.map(python_str).unwrap_or_default();
    let mut apps = Vec::new();
    for entry in entries {
        let Some(entry) = entry.as_object().filter(|entry| truthy(entry.get("name"))) else {
            continue;
        };
        let name = text_of(entry.get("name"));
        let or = |key: &str, fallback: &str| {
            entry
                .get(key)
                .filter(|value| truthy(Some(value)))
                .map_or_else(|| fallback.to_owned(), python_str)
        };
        let icon = or("icon", "");
        let icon = if ICON.is_match(&icon) {
            icon
        } else {
            String::new()
        };
        let mut app = Map::new();
        app.insert("remote".into(), json!(remote));
        app.insert("name".into(), json!(name));
        app.insert("full_name".into(), json!(or("full_name", &name).trim()));
        app.insert("description".into(), json!(or("description", "").trim()));
        app.insert("arch".into(), json!(or("arch", "")));
        app.insert("category".into(), json!(or("category", "").trim()));
        app.insert("icon".into(), json!(icon));
        app.insert("disabled".into(), json!(truthy(entry.get("disabled"))));
        apps.push(app);
    }
    Ok(apps)
}

/// Python's account of bytes that are not UTF-8, as `bytes.decode` raises it.
fn decode_error(raw: &[u8], error: &std::str::Utf8Error) -> String {
    let at = error.valid_up_to();
    match error.error_len() {
        Some(_) => {
            let byte = raw.get(at).copied().unwrap_or_default();
            let why = if (0x80..0xc2).contains(&byte) || byte > 0xf4 {
                "invalid start byte"
            } else {
                "invalid continuation byte"
            };
            format!("'utf-8' codec can't decode byte 0x{byte:02x} in position {at}: {why}")
        }
        None if raw.len() - at > 1 => format!(
            "'utf-8' codec can't decode bytes in position {at}-{}: unexpected end of data",
            raw.len() - 1
        ),
        None => format!(
            "'utf-8' codec can't decode byte 0x{:02x} in position {at}: unexpected end of data",
            raw.get(at).copied().unwrap_or_default()
        ),
    }
}

/// Why a remote's apps could not be listed.
#[derive(Debug)]
pub enum Fetch {
    /// The remote is none, or its metadata is not a list of apps.
    Invalid(String),
    /// The metadata could not be fetched, in httpx's words.
    Failed(String),
    /// The metadata is not YAML.
    Unreadable(String),
}

impl std::fmt::Display for Fetch {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Invalid(why) | Self::Failed(why) | Self::Unreadable(why) => {
                formatter.write_str(why)
            }
        }
    }
}

/// The apps a remote publishes as the API lists them, the icons served by this node.
#[must_use]
pub fn remote_apps(remote: &Remote, apps: &[Map<String, Value>]) -> Vec<Value> {
    apps.iter()
        .map(|app| {
            let icon = app["icon"].as_str().unwrap_or_default();
            let icon = if icon.is_empty() {
                String::new()
            } else {
                crate::logos::local(&remote.icon_url(icon), false)
            };
            json!({
                "remote": app["remote"],
                "name": app["name"],
                "full_name": app["full_name"],
                "description": app["description"],
                "arch": app["arch"],
                "icon": icon,
                "disabled": app["disabled"],
            })
        })
        .collect()
}

/// The fields of the Python server's `ProotCatalogApp`.
fn app_fields() -> Vec<Field> {
    vec![
        Field::required("remote", Kind::Text)
            .length(0, 512)
            .matching(r"^([A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+|https?://\S+\s+\S+)$"),
        Field::required("name", Kind::Text).matching(r"^[A-Za-z0-9][A-Za-z0-9_.-]{0,127}$"),
    ]
}

/// The fields of the Python server's `ProotCatalog`, in its order.
#[must_use]
pub fn fields() -> Vec<Field> {
    vec![
        Field::required("id", Kind::Text).matching(r"^[A-Za-z0-9_-]{1,64}$"),
        Field::required("name", Kind::Text).length(1, 80),
        Field::with_default(
            "apps",
            Kind::Models("ProotCatalogApp", app_fields),
            json!([]),
        ),
        Field::with_default("auto_update", Kind::Bool, json!(true)),
        Field::with_default("revision", Kind::Int, json!(1)),
    ]
}

/// The fields `ProotCatalogStatus` adds: the state of this node's copy.
fn status_fields() -> Vec<Field> {
    vec![
        Field::with_default("state", Kind::Text, json!("pending")),
        Field::with_default("message", Kind::Text, json!("")),
        Field::with_default("synced_revision", Kind::Int, json!(0)),
        Field::optional("synced_at", Kind::Float),
        Field::with_default("done", Kind::Int, json!(0)),
        Field::with_default("total", Kind::Int, json!(0)),
        Field::with_default("current", Kind::Text, json!("")),
        Field::with_default("size", Kind::Int, json!(0)),
        Field::with_default("present", Kind::Dict, json!({})),
    ]
}

/// A catalog as the model takes it, or pydantic's account of why not.
///
/// # Errors
///
/// A field the model refuses.
pub fn model(body: &Map<String, Value>) -> Result<Map<String, Value>, String> {
    form::validate("ProotCatalog", &fields(), body)
}

/// A remote's apps and when they were fetched.
type Fetched = (Instant, Vec<Map<String, Value>>);

/// The catalogs kept, this node's copies' state, and the remotes' metadata as last fetched.
#[derive(Debug)]
pub struct Proot {
    path: PathBuf,
    apps_path: PathBuf,
    state_path: PathBuf,
    netrc: String,
    catalogs: RwLock<Map<String, Value>>,
    status: Mutex<HashMap<String, Map<String, Value>>>,
    remotes: Mutex<HashMap<String, Fetched>>,
    syncs: Mutex<HashMap<String, tokio::task::JoinHandle<()>>>,
    locks: Mutex<HashMap<String, std::sync::Arc<tokio::sync::Mutex<()>>>>,
}

impl Proot {
    /// The record at `path`, each entry that validates.
    ///
    /// # Errors
    ///
    /// The record exists and cannot be read.
    pub fn load(settings: &crate::settings::Settings) -> std::io::Result<Self> {
        let path = PathBuf::from(&settings.proot_catalogs_path);
        let records = persistence::read_yaml(&path)?;
        let mut catalogs = Map::new();
        for record in records.as_array().into_iter().flatten() {
            match record
                .as_object()
                .ok_or_else(|| "not a mapping".to_owned())
                .and_then(model)
            {
                Ok(catalog) => {
                    let id = catalog["id"].as_str().unwrap_or_default().to_owned();
                    catalogs.insert(id, Value::Object(catalog));
                }
                Err(why) => {
                    log::warn!(
                        "Skipping a PRoot Apps catalog record that does not validate: {why}"
                    );
                    persistence::note_unread(&path);
                }
            }
        }
        Ok(Self {
            path,
            apps_path: PathBuf::from(&settings.proot_apps_path),
            state_path: Path::new(&settings.node_state_path).join("proot-apps"),
            netrc: settings.netrc_path.clone(),
            catalogs: RwLock::new(catalogs),
            status: Mutex::default(),
            remotes: Mutex::default(),
            syncs: Mutex::default(),
            locks: Mutex::default(),
        })
    }

    /// The catalogs whose copy on this node is older than their record or missing, after the
    /// copies of catalogs that are no longer records are removed.
    #[must_use]
    pub fn stale(&self) -> Vec<Map<String, Value>> {
        let folders = std::fs::read_dir(&self.apps_path)
            .into_iter()
            .flatten()
            .flatten();
        for folder in folders {
            let name = folder.file_name().to_string_lossy().into_owned();
            if folder.path().is_dir() && !self.contains(&name) {
                self.discard(&name);
            }
        }
        self.all()
            .into_iter()
            .filter(|catalog| {
                let id = catalog["id"].as_str().unwrap_or_default();
                let synced = self.status_of(id)["synced_revision"].as_i64().unwrap_or(0);
                synced < catalog["revision"].as_i64().unwrap_or(1)
                    || self.folder(id).is_none_or(|folder| !folder.is_dir())
            })
            .collect()
    }

    /// This node's folder of a catalog's content.
    fn folder(&self, catalog_id: &str) -> Option<PathBuf> {
        crate::fsutil::safe_join(&self.apps_path, &[catalog_id])
    }

    fn read(&self) -> std::sync::RwLockReadGuard<'_, Map<String, Value>> {
        self.catalogs
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn write(&self) -> std::sync::RwLockWriteGuard<'_, Map<String, Value>> {
        self.catalogs
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Every catalog, in the record's order.
    #[must_use]
    pub fn all(&self) -> Vec<Map<String, Value>> {
        self.read()
            .values()
            .filter_map(|catalog| catalog.as_object().cloned())
            .collect()
    }

    /// A catalog by id.
    #[must_use]
    pub fn get(&self, catalog_id: &str) -> Option<Map<String, Value>> {
        self.read()
            .get(catalog_id)
            .and_then(Value::as_object)
            .cloned()
    }

    /// Whether a catalog of the id is kept.
    #[must_use]
    pub fn contains(&self, catalog_id: &str) -> bool {
        self.read().contains_key(catalog_id)
    }

    /// The `id` and `name` of every catalog, sorted by name in any case, as the user and group
    /// settings pick one.
    #[must_use]
    pub fn names(&self) -> Vec<Value> {
        let mut names: Vec<(String, Value)> = self
            .read()
            .values()
            .map(|catalog| {
                let name = catalog["name"].as_str().unwrap_or_default();
                (
                    name.to_lowercase(),
                    json!({ "id": catalog["id"], "name": name }),
                )
            })
            .collect();
        names.sort_by(|a, b| a.0.cmp(&b.0));
        names.into_iter().map(|(_, named)| named).collect()
    }

    fn status_file(&self, catalog_id: &str) -> Option<PathBuf> {
        crate::fsutil::safe_join(&self.state_path, &[&format!("{catalog_id}.yml")])
    }

    /// This node's state of a catalog's copy, read on first use: `pending` before its first
    /// sync, and a sync the last run left unfinished is pending again.
    #[must_use]
    pub fn status_of(&self, catalog_id: &str) -> Map<String, Value> {
        let mut status = self
            .status
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        status
            .entry(catalog_id.to_owned())
            .or_insert_with(|| {
                let stored = self
                    .status_file(catalog_id)
                    .and_then(|path| persistence::read_yaml(&path).ok())
                    .and_then(|stored| stored.as_object().cloned())
                    .unwrap_or_default();
                let Value::Object(mut fresh) = json!({
                    "state": "pending", "message": "", "synced_revision": 0, "present": {}, "size": 0,
                }) else {
                    unreachable!("an object literal")
                };
                fresh.extend(stored);
                if fresh["state"] == "syncing" {
                    fresh.insert("state".into(), json!("pending"));
                }
                fresh
            })
            .clone()
    }

    /// Keep the state of a catalog's copy while the catalog is a record.
    fn set_status(&self, catalog_id: &str, state: &Map<String, Value>) {
        if self.contains(catalog_id) {
            self.status
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .insert(catalog_id.to_owned(), state.clone());
        }
    }

    /// A catalog with the state of this node's copy, as `ProotCatalogStatus` answers.
    ///
    /// # Errors
    ///
    /// A kept state the model refuses.
    pub fn with_status(&self, catalog: &Map<String, Value>) -> Result<Value, String> {
        let id = catalog["id"].as_str().unwrap_or_default();
        let status = form::validate("ProotCatalogStatus", &status_fields(), &self.status_of(id))?;
        let mut shown = catalog.clone();
        shown.extend(status);
        Ok(Value::Object(shown))
    }

    fn save(&self, catalogs: &Map<String, Value>) -> io::Result<()> {
        let records: Vec<Value> = catalogs.values().cloned().collect();
        persistence::write_yaml(&self.path, &Value::Array(records))
    }

    /// Keep a catalog, new or changed; [`sync::start`] has this node's copy follow it.
    ///
    /// # Errors
    ///
    /// The record could not be written; nothing changed.
    pub fn put(&self, catalog: Map<String, Value>) -> io::Result<()> {
        let id = catalog["id"].as_str().unwrap_or_default().to_owned();
        let mut kept = self.write();
        let mut changed = kept.clone();
        changed.insert(id, Value::Object(catalog));
        self.save(&changed)?;
        *kept = changed;
        Ok(())
    }

    /// Remove a catalog, and this node's copy of it.
    ///
    /// # Errors
    ///
    /// The record could not be written; nothing changed.
    pub fn delete(&self, catalog_id: &str) -> io::Result<()> {
        {
            let mut kept = self.write();
            let mut left = kept.clone();
            left.shift_remove(catalog_id);
            self.save(&left)?;
            *kept = left;
        }
        self.discard(catalog_id);
        Ok(())
    }

    /// Remove this node's copy and state of a catalog that is no longer a record, its sync
    /// stopped.
    fn discard(&self, catalog_id: &str) {
        if let Some(running) = self
            .syncs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(catalog_id)
        {
            running.abort();
        }
        self.status
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(catalog_id);
        if let Some(folder) = self.folder(catalog_id)
            && folder.is_dir()
            && let Err(error) = std::fs::remove_dir_all(&folder)
        {
            log::warn!(
                "Could not remove the content of the deleted catalog '{catalog_id}': {error}"
            );
            return;
        }
        if let Some(path) = self.status_file(catalog_id)
            && let Err(error) = persistence::remove(&path)
        {
            log::warn!("Could not remove the sync state of the catalog '{catalog_id}': {error}");
            return;
        }
        log::info!("Removed the content of the deleted PRoot Apps catalog '{catalog_id}'.");
    }

    /// The folder a user's sessions mount as their catalog, made where this node has no copy
    /// yet so the session mounts an empty catalog; none without one.
    #[must_use]
    pub fn mount_path_for(&self, effective: &Map<String, Value>) -> Option<PathBuf> {
        let catalog_id = effective
            .get("proot_catalog")
            .and_then(Value::as_str)
            .filter(|catalog_id| !catalog_id.is_empty() && self.contains(catalog_id))?;
        let path = self.folder(catalog_id)?;
        let images = path.join("metadata").join("img");
        if let Err(error) = std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o755)
            .create(&images)
        {
            log::warn!("Could not make {}: {error}", images.display());
        }
        Some(path)
    }

    /// The apps a remote publishes, from memory unless stale or `refresh`.
    ///
    /// # Errors
    ///
    /// A remote that is none, metadata that is not a list of apps, or a fetch that failed.
    pub async fn fetch_remote(
        &self,
        remote: &str,
        refresh: bool,
    ) -> Result<(Remote, Vec<Map<String, Value>>), Fetch> {
        let parsed = Remote::parse(remote).map_err(Fetch::Invalid)?;
        let cached = self
            .remotes
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&parsed.key)
            .filter(|(at, _)| !refresh && at.elapsed() < REMOTE_CACHE)
            .map(|(_, apps)| apps.clone());
        if let Some(apps) = cached {
            return Ok((parsed, apps));
        }
        let fetched = crate::fetch::get(
            &parsed.metadata_url(),
            true,
            REMOTE_TIMEOUT,
            &self.netrc,
            &[],
            None,
        )
        .await
        .map_err(Fetch::Failed)?;
        fetched.error_for_status().map_err(Fetch::Failed)?;
        let apps = parse_metadata(&fetched.body, &parsed.key)?;
        self.remotes
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(parsed.key.clone(), (Instant::now(), apps.clone()));
        Ok((parsed, apps))
    }
}

impl Proot {
    /// Read the catalogs again, as another node or an administrator left them; a record that
    /// cannot be read leaves the catalogs held.
    ///
    /// # Errors
    ///
    /// The record exists and cannot be read.
    pub fn reload(&self, settings: &crate::settings::Settings) -> std::io::Result<()> {
        let fresh = Self::load(settings)?;
        *self
            .catalogs
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = fresh
            .catalogs
            .into_inner()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DEFAULT: &str = "linuxserver/proot-apps";

    fn image(remote: &str, name: &str) -> String {
        Remote::parse(remote).expect("a remote").image(name)
    }

    #[test]
    fn names_follow_proot_apps() {
        assert_eq!(
            image_folder("ghcr.io/linuxserver/proot-apps:firefox"),
            "ghcr.io_linuxserver_proot-apps_firefox"
        );
        assert_eq!(
            image("MyOrg/proot-apps", "gimp"),
            "ghcr.io/myorg/proot-apps:gimp"
        );
        assert_eq!(
            install_name("linuxserver/proot-apps", "firefox", DEFAULT).as_deref(),
            Ok("firefox")
        );
        assert_eq!(
            install_name("myorg/proot-apps", "gimp", DEFAULT).as_deref(),
            Ok("ghcr.io/myorg/proot-apps:gimp")
        );
        assert_eq!(
            icon_file("myorg/proot-apps", "gimp.svg", DEFAULT).as_deref(),
            Ok("ghcr.io_myorg_proot-apps_gimp.svg")
        );
        assert_eq!(
            Remote::parse("MyOrg/proot-apps")
                .expect("a remote")
                .icon_url("gimp.svg"),
            "https://raw.githubusercontent.com/myorg/proot-apps/master/metadata/img/gimp.svg"
        );
        assert!(Remote::parse(DEFAULT).is_ok());
        assert_eq!(Remote::parse("not a remote"), Err(NOT_A_REMOTE.into()));
    }

    #[test]
    fn a_remote_may_be_a_url_and_a_registry() {
        let remote =
            "  https://git.example/raw/IT/proot-apps/Main/   Registry.example:5000/it/proot-apps ";
        let parsed = Remote::parse(remote).expect("a remote");
        assert_eq!(
            parsed.key,
            "https://git.example/raw/IT/proot-apps/Main registry.example:5000/it/proot-apps"
        );
        assert_eq!(
            parsed.metadata_url(),
            "https://git.example/raw/IT/proot-apps/Main/metadata/metadata.yml"
        );
        assert_eq!(
            parsed.icon_url("gimp.svg"),
            "https://git.example/raw/IT/proot-apps/Main/metadata/img/gimp.svg"
        );
        assert_eq!(
            image(remote, "gimp"),
            "registry.example:5000/it/proot-apps:gimp"
        );
        assert_eq!(
            install_name(remote, "gimp", DEFAULT).as_deref(),
            Ok("registry.example:5000/it/proot-apps:gimp")
        );
        assert_eq!(
            icon_file(remote, "gimp.svg", DEFAULT).as_deref(),
            Ok("registry.example_5000_it_proot-apps_gimp.svg")
        );
        assert_eq!(
            image_folder(&image(remote, "gimp")),
            "registry.example_5000_it_proot-apps_gimp"
        );
        for refused in [
            "https://git.example/raw/it/proot-apps/main",
            "https://git.example/raw/it/proot-apps/main not a registry",
            "ftp://git.example/x registry.example/it/proot-apps",
        ] {
            assert!(Remote::parse(refused).is_err(), "{refused}");
        }
    }

    #[test]
    fn metadata_lists_the_named_apps_and_drops_icons_that_are_no_file_name() {
        let raw = b"include:\n  - name: a\n    full_name: ' A '\n    icon: ../x.png\n    category: Office\n  - name: b\n    icon: b.png\n    disabled: 1\n    arch: linux/amd64\n  - full_name: none\n  - x\n";
        let apps = parse_metadata(raw, "r/s").expect("apps");
        assert_eq!(apps.len(), 2);
        assert_eq!(
            Value::Object(apps[0].clone()),
            json!({"remote": "r/s", "name": "a", "full_name": "A", "description": "", "arch": "", "category": "Office", "icon": "", "disabled": false})
        );
        assert_eq!(apps[1]["full_name"], "b");
        assert_eq!(apps[1]["icon"], "b.png");
        assert_eq!(apps[1]["disabled"], true);
        assert!(matches!(
            parse_metadata(b"apps: []", "r/s"),
            Err(Fetch::Invalid(_))
        ));
        assert!(matches!(
            parse_metadata(b"\xff", "r/s"),
            Err(Fetch::Invalid(why)) if why == "'utf-8' codec can't decode byte 0xff in position 0: invalid start byte"
        ));
    }

    #[test]
    fn a_user_s_catalog_is_mounted_from_this_node_s_copy() {
        let directory = tempfile::tempdir().expect("a directory");
        let mut settings = crate::settings::Settings::read(|_| None);
        settings.proot_catalogs_path = directory
            .path()
            .join("catalogs.yml")
            .to_string_lossy()
            .into_owned();
        settings.proot_apps_path = directory.path().join("apps").to_string_lossy().into_owned();
        settings.node_state_path = directory
            .path()
            .join("state")
            .to_string_lossy()
            .into_owned();
        let proot = Proot::load(&settings).expect("readable");
        let catalog = model(
            json!({"id": "c1", "name": "C"})
                .as_object()
                .expect("an object"),
        )
        .expect("a catalog");
        proot.put(catalog).expect("kept");
        let mut effective = Map::new();
        assert_eq!(proot.mount_path_for(&effective), None);
        effective.insert("proot_catalog".into(), json!("gone"));
        assert_eq!(proot.mount_path_for(&effective), None);
        effective.insert("proot_catalog".into(), json!("c1"));
        let path = proot.mount_path_for(&effective).expect("a folder");
        assert_eq!(path, directory.path().join("apps/c1"));
        assert!(path.join("metadata/img").is_dir());
        assert_eq!(
            default_repo(DEFAULT).as_deref(),
            Some("ghcr.io/linuxserver/proot-apps")
        );
        assert_eq!(default_repo("not a remote"), None);
    }

    #[test]
    fn a_custom_default_remote_keeps_short_names() {
        let custom = "http://10.0.0.5:8889 harbor1.test/sealskin/proot-apps";
        assert_eq!(
            default_repo(custom).as_deref(),
            Some("harbor1.test/sealskin/proot-apps")
        );
        assert_eq!(install_name(custom, "kind", custom).as_deref(), Ok("kind"));
        assert_eq!(
            install_name(DEFAULT, "firefox", custom).as_deref(),
            Ok("ghcr.io/linuxserver/proot-apps:firefox")
        );
        assert_eq!(default_repo("not a remote"), None);
    }

    #[test]
    fn a_catalog_is_held_to_its_model() {
        let catalog = |body: Value| model(body.as_object().expect("an object"));
        let taken =
            catalog(json!({"id": "c", "name": "C", "apps": [{"remote": "a/b", "name": "x"}]}))
                .expect("a catalog");
        assert_eq!(
            Value::Object(taken),
            json!({"id": "c", "name": "C", "apps": [{"remote": "a/b", "name": "x"}], "auto_update": true, "revision": 1})
        );
        assert!(
            catalog(json!({"id": "c", "name": "C", "apps": [{"remote": "nothing", "name": "x"}]}))
                .is_err()
        );
        assert!(catalog(json!({"id": "c", "name": "C", "apps": null})).is_err());
        assert!(catalog(json!({"id": "c", "name": ""})).is_err());
    }
}
