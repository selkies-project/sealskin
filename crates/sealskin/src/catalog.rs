// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The app stores, the catalogs they publish, and the installed applications, as the Python
//! server's `config_store` keeps them.
//!
//! A store is a name and the address of its YAML catalog (`app_stores.yml`, a default one written
//! where there is no file); each catalog is cached under `app_store_cache_path/<name>.yml` with its
//! `ETag`, and the autostart scripts its apps declare under `autostart_cache_path/<store>/<id>`. An
//! installed application is kept as a record (`installed_apps.yml`): the store entry it comes from
//! and the fields an administrator changed (`overrides`), resolved against the cached catalog into
//! the application the API answers with; one that does not resolve is kept for mending and not
//! listed.

use std::path::{Path, PathBuf};
use std::time::Duration;

use base64::Engine as _;
use indexmap::IndexMap;
use serde_json::{Map, Value, json};

use crate::config_store::{is_safe_name, store_env_allowed};
use crate::form::{self, Field, Kind};
use crate::settings::Settings;
use crate::users::{python_repr, truthy};
use crate::{fsutil, logos, persistence, yaml};

/// The fields of an installed application that belong to its record rather than to the store.
pub const RECORD_FIELDS: [&str; 12] = [
    "id",
    "source",
    "source_app_id",
    "app_template",
    "browser_policy",
    "users",
    "groups",
    "auto_update",
    "home_directories",
    "is_meta_app",
    "base_app_id",
    "home_template_name",
];
/// The fields of a store entry an installed application derives.
const STORE_ENTRY_FIELDS: [&str; 5] = ["name", "logo", "url", "provider", "provider_config"];
/// The `docker_overrides` a store may set: the container's resources and runtime alone.
const STORE_DOCKER_KEYS: [&str; 10] = [
    "shm_size",
    "mem_limit",
    "cpu_shares",
    "nano_cpus",
    "ulimits",
    "tmpfs",
    "dns",
    "extra_hosts",
    "environment",
    "security_opt",
];
/// The `security_opt` entries a store may ask for.
const STORE_SECURITY_OPTS: [&str; 2] = ["seccomp=unconfined", "apparmor=unconfined"];
/// Autostart scripts fetched at once.
const AUTOSTART_FETCHES: usize = 8;

/// A model field that also takes `None`, with a default other than `None`.
fn nullable(name: &'static str, kind: Kind, default: Value) -> Field {
    let mut field = Field::with_default(name, kind, default);
    field.optional = true;
    field
}

fn env_fields() -> Vec<Field> {
    vec![
        Field::required("name", Kind::Text),
        Field::required("value", Kind::Text),
    ]
}

/// `AvailableAppProviderConfig`.
fn available_config_fields() -> Vec<Field> {
    vec![
        Field::required("image", Kind::Text),
        Field::required("port", Kind::Int),
        Field::required("nvidia_support", Kind::Bool),
        Field::required("dri3_support", Kind::Bool),
        Field::required("type", Kind::Text),
        Field::required("url_support", Kind::Bool),
        Field::required("open_support", Kind::Bool),
        Field::required("extensions", Kind::Texts),
        nullable("autostart", Kind::Bool, json!(false)),
        Field::optional("custom_autostart_script_b64", Kind::Text),
        Field::optional("custom_autostart_wayland_script_b64", Kind::Text),
        Field::optional("docker_overrides", Kind::Dict),
    ]
}

/// `InstalledAppProviderConfig`.
fn installed_config_fields() -> Vec<Field> {
    let mut fields = available_config_fields();
    fields.push(nullable(
        "env",
        Kind::Models("EnvVar", env_fields),
        json!([]),
    ));
    fields
}

/// `AvailableApp`, as a store's catalog is answered.
pub fn available_fields() -> Vec<Field> {
    vec![
        Field::required("id", Kind::Text),
        Field::required("name", Kind::Text),
        Field::required("logo", Kind::Text),
        Field::required("url", Kind::Text),
        Field::required("provider", Kind::Text),
        Field::required(
            "provider_config",
            Kind::Model("AvailableAppProviderConfig", available_config_fields),
        ),
    ]
}

/// `InstalledApp`, its `id` made where it is left out (see [`installed`]).
fn installed_fields() -> Vec<Field> {
    vec![
        Field::required("id", Kind::Text),
        Field::required("name", Kind::Text),
        Field::required("logo", Kind::Text),
        Field::required("url", Kind::Text),
        Field::required("source", Kind::Text),
        Field::required("source_app_id", Kind::Text),
        Field::required("provider", Kind::Text),
        Field::required("home_directories", Kind::Bool),
        Field::required("users", Kind::Texts),
        Field::required("groups", Kind::Texts),
        Field::required(
            "provider_config",
            Kind::Model("InstalledAppProviderConfig", installed_config_fields),
        ),
        Field::with_default("auto_update", Kind::Bool, json!(true)),
        Field::required("app_template", Kind::Text),
        Field::optional("browser_policy", Kind::Text),
        Field::with_default("is_meta_app", Kind::Bool, json!(false)),
        Field::optional("base_app_id", Kind::Text),
        Field::optional("home_template_name", Kind::Text),
    ]
}

/// `InstalledAppRecord`.
fn record_fields() -> Vec<Field> {
    vec![
        Field::required("id", Kind::Text),
        Field::required("source", Kind::Text),
        Field::required("source_app_id", Kind::Text),
        Field::with_default("app_template", Kind::Text, json!("Default")),
        Field::optional("browser_policy", Kind::Text),
        Field::with_default("users", Kind::Texts, json!([])),
        Field::with_default("groups", Kind::Texts, json!([])),
        Field::with_default("auto_update", Kind::Bool, json!(true)),
        Field::with_default("home_directories", Kind::Bool, json!(true)),
        Field::with_default("is_meta_app", Kind::Bool, json!(false)),
        Field::optional("base_app_id", Kind::Text),
        Field::optional("home_template_name", Kind::Text),
        Field::with_default("overrides", Kind::Dict, json!({})),
    ]
}

/// `CreateMetaAppRequest`.
#[must_use]
pub fn meta_request_fields() -> Vec<Field> {
    vec![
        Field::required("name", Kind::Text),
        Field::required("base_app_id", Kind::Text),
        Field::required("logo", Kind::Text),
        Field::optional("custom_autostart_script_b64", Kind::Text),
        Field::optional("custom_autostart_wayland_script_b64", Kind::Text),
        Field::required("users", Kind::Texts),
        Field::required("groups", Kind::Texts),
    ]
}

/// `AppStore`.
#[must_use]
pub fn store_fields() -> Vec<Field> {
    vec![
        Field::required("name", Kind::Text),
        Field::required("url", Kind::Text),
    ]
}

/// A body with a field of a `default_factory` filled where it is left out: an id of
/// `uuid.uuid4()`.
fn with_id(mut body: Map<String, Value>) -> Map<String, Value> {
    if !body.contains_key("id") {
        body.insert("id".into(), json!(random_uuid()));
    }
    body
}

/// A random UUID, as `str(uuid.uuid4())` writes it.
#[must_use]
pub fn random_uuid() -> String {
    let mut bytes: [u8; 16] = aws_lc_rs::rand::generate(&aws_lc_rs::rand::SystemRandom::new())
        .expect("the system's random source")
        .expose();
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let hex: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
    format!(
        "{}-{}-{}-{}-{}",
        &hex[..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..]
    )
}

/// A body as `InstalledApp(**body)` takes it.
///
/// # Errors
///
/// What the model refuses.
pub fn installed(body: Map<String, Value>) -> Result<Map<String, Value>, String> {
    with_generated_id("InstalledApp", &installed_fields(), body)
}

fn record(body: Map<String, Value>) -> Result<Map<String, Value>, String> {
    with_generated_id("InstalledAppRecord", &record_fields(), body)
}

/// A body as a model with a generated `id` takes it; a refusal names the body as it was given.
fn with_generated_id(
    model: &str,
    fields: &[Field],
    body: Map<String, Value>,
) -> Result<Map<String, Value>, String> {
    let given = Value::Object(body.clone());
    form::check(model, fields, &with_id(body)).map_err(|mut invalid| {
        for error in &mut invalid.errors {
            if error.kind == "missing" && error.loc.len() == 1 {
                error.input = given.clone();
            }
        }
        invalid.to_string()
    })
}

/// Python's `==` of two documents: numbers and switches by value, `1 == 1.0 == True`.
#[must_use]
pub fn python_eq(a: &Value, b: &Value) -> bool {
    let number = |value: &Value| match value {
        Value::Bool(flag) => Some(f64::from(u8::from(*flag))),
        Value::Number(number) => number.as_f64(),
        _ => None,
    };
    match (a, b) {
        (Value::Array(a), Value::Array(b)) => {
            a.len() == b.len() && a.iter().zip(b).all(|(a, b)| python_eq(a, b))
        }
        (Value::Object(a), Value::Object(b)) => {
            a.len() == b.len()
                && a.iter()
                    .all(|(key, value)| b.get(key).is_some_and(|other| python_eq(value, other)))
        }
        _ => match (number(a), number(b)) {
            (Some(a), Some(b)) => a.partial_cmp(&b) == Some(std::cmp::Ordering::Equal),
            _ => a == b,
        },
    }
}

/// `overrides` merged into a copy of `base`, maps key by key, anything else replaced.
#[must_use]
pub fn deep_merge(base: &Map<String, Value>, overrides: &Map<String, Value>) -> Map<String, Value> {
    let mut result = base.clone();
    for (key, value) in overrides {
        match (value, result.get(key)) {
            (Value::Object(value), Some(Value::Object(held))) => {
                let merged = deep_merge(held, value);
                result.insert(key.clone(), Value::Object(merged));
            }
            _ => {
                result.insert(key.clone(), value.clone());
            }
        }
    }
    result
}

/// What of `full` differs from `base`, maps compared key by key.
#[must_use]
pub fn diff_overrides(full: &Map<String, Value>, base: &Map<String, Value>) -> Map<String, Value> {
    let mut result = Map::new();
    for (key, value) in full {
        let Some(held) = base.get(key) else {
            let empty = value.is_null()
                || value.as_array().is_some_and(Vec::is_empty)
                || value.as_object().is_some_and(Map::is_empty);
            if !empty {
                result.insert(key.clone(), value.clone());
            }
            continue;
        };
        match (value, held) {
            (Value::Object(value), Value::Object(held)) => {
                let nested = diff_overrides(value, held);
                if !nested.is_empty() {
                    result.insert(key.clone(), Value::Object(nested));
                }
            }
            _ if !python_eq(value, held) => {
                result.insert(key.clone(), value.clone());
            }
            _ => {}
        }
    }
    result
}

/// The part of a store app's `docker_overrides` a store may set.
fn store_docker_overrides(overrides: &Value, app_id: &Value) -> Value {
    let Value::Object(overrides) = overrides else {
        return json!({});
    };
    let mut kept = Map::new();
    for (key, value) in overrides {
        let value = match key.as_str() {
            "security_opt" => match value {
                Value::Array(options) => Value::Array(
                    options
                        .iter()
                        .filter(|option| {
                            option
                                .as_str()
                                .is_some_and(|option| STORE_SECURITY_OPTS.contains(&option))
                        })
                        .cloned()
                        .collect(),
                ),
                _ => json!([]),
            },
            "environment" => match value {
                Value::Object(environment) => Value::Object(
                    environment
                        .iter()
                        .filter(|(name, _)| store_env_allowed(name))
                        .map(|(name, value)| (name.clone(), value.clone()))
                        .collect(),
                ),
                _ => json!({}),
            },
            _ => value.clone(),
        };
        if STORE_DOCKER_KEYS.contains(&key.as_str()) && truthy(Some(&value)) {
            kept.insert(key.clone(), value);
        }
    }
    let mut dropped: Map<String, Value> = overrides
        .iter()
        .filter(|(key, _)| !kept.contains_key(*key))
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect();
    if let Some(Value::Object(environment)) = overrides.get("environment") {
        let mut denied: Vec<&String> = environment
            .keys()
            .filter(|name| !store_env_allowed(name))
            .collect();
        denied.sort();
        if !denied.is_empty() {
            dropped.insert("environment".into(), json!(denied));
        }
    }
    if let (Some(Value::Array(taken)), Some(given)) =
        (kept.get("security_opt"), overrides.get("security_opt"))
        && Some(given) != kept.get("security_opt")
    {
        let refused: Vec<&Value> = given
            .as_array()
            .into_iter()
            .flatten()
            .filter(|option| !taken.contains(option))
            .collect();
        dropped.insert("security_opt".into(), json!(refused));
    }
    if !dropped.is_empty() {
        log::warn!(
            "Store app {}: ignoring docker_overrides only an admin may set: {}",
            crate::config_store::python_repr(app_id),
            crate::config_store::python_str(&Value::Object(dropped))
        );
    }
    Value::Object(kept)
}

/// Why a store's catalog could not be had: no exchange, an answer of 4xx or 5xx, or a document
/// that is no catalog.
#[derive(Debug)]
pub enum StoreError {
    /// What httpx raises as a `RequestError`.
    Request(String),
    /// What `raise_for_status` raises.
    Status(String),
    /// A document that is not YAML or no catalog.
    Document(String),
}

/// The app list of a parsed catalog: a list, or `{"apps": [...]}`; an app whose id is no plain
/// name left out.
fn extract_apps(data: &Value) -> Result<Vec<Value>, String> {
    let apps = match data {
        Value::Object(map) if map.contains_key("apps") => match &map["apps"] {
            Value::Array(apps) => apps.clone(),
            Value::Null => Vec::new(),
            Value::Object(apps) => apps.keys().map(|key| json!(key)).collect(),
            Value::String(text) => text.chars().map(|ch| json!(ch.to_string())).collect(),
            _ => return Err("'apps' is not a list".into()),
        },
        Value::Array(apps) => apps.clone(),
        _ => return Err("App store YAML has an invalid format.".into()),
    };
    Ok(apps
        .into_iter()
        .filter(|app| {
            let id = app.get("id").filter(|id| !id.is_null());
            let safe = id.is_none_or(|id| id.as_str().is_some_and(is_safe_name));
            if !safe {
                log::warn!(
                    "Skipping store app with unsafe id {}",
                    crate::config_store::python_repr(id.unwrap_or(&Value::Null))
                );
            }
            safe
        })
        .collect())
}

/// The stores, the cached catalogs' entries, the installed records and the applications they
/// resolve to.
#[derive(Debug, Default)]
pub struct Catalog {
    stores: Vec<Map<String, Value>>,
    entries: IndexMap<String, IndexMap<String, Map<String, Value>>>,
    records: IndexMap<String, Map<String, Value>>,
    apps: IndexMap<String, Map<String, Value>>,
    paths: Paths,
}

/// Where the catalog keeps its files.
#[derive(Clone, Debug, Default)]
struct Paths {
    stores: PathBuf,
    installed: PathBuf,
    cache: PathBuf,
    autostart: PathBuf,
    netrc: String,
}

fn text<'a>(map: &'a Map<String, Value>, name: &str) -> &'a str {
    map.get(name).and_then(Value::as_str).unwrap_or_default()
}

impl Catalog {
    /// The stores and the installed records as their files hold them; the catalogs as cached.
    #[must_use]
    pub fn load(settings: &Settings) -> Self {
        let mut catalog = Self {
            paths: Paths {
                stores: PathBuf::from(&settings.app_stores_path),
                installed: PathBuf::from(&settings.installed_apps_path),
                cache: PathBuf::from(&settings.app_store_cache_path),
                autostart: PathBuf::from(&settings.autostart_cache_path),
                netrc: settings.netrc_path.clone(),
            },
            ..Self::default()
        };
        catalog.load_stores(&settings.app_resource_path);
        catalog
    }

    fn ensure_dirs(&self) {
        for directory in [
            self.paths.installed.parent().map(Path::to_path_buf),
            Some(self.paths.cache.clone()),
            Some(self.paths.autostart.clone()),
        ]
        .into_iter()
        .flatten()
        {
            let _ = std::fs::create_dir_all(directory);
        }
    }

    fn load_stores(&mut self, resource: &str) {
        self.ensure_dirs();
        match persistence::read_yaml(&self.paths.stores) {
            Ok(Value::Null) => {
                self.stores = vec![store("SealSkin Apps", resource)];
                if let Err(why) = self.save_stores() {
                    log::error!("Failed to save app stores config: {why}");
                }
            }
            Ok(data) => {
                let raw = match data {
                    Value::Array(raw) => raw,
                    other if !truthy(Some(&other)) => Vec::new(),
                    _ => {
                        log::error!("Error loading app stores config: not a list");
                        persistence::note_unread(&self.paths.stores);
                        Vec::new()
                    }
                };
                self.stores = raw
                    .iter()
                    .filter_map(|entry| {
                        let taken = entry
                            .as_object()
                            .ok_or_else(|| "not a mapping".to_owned())
                            .and_then(|entry| form::validate("AppStore", &store_fields(), entry));
                        match taken {
                            Ok(taken) if is_safe_name(text(&taken, "name")) => Some(taken),
                            Ok(taken) => {
                                log::error!(
                                    "Skipping app store with unsafe name {}.",
                                    python_repr(text(&taken, "name"))
                                );
                                persistence::note_unread(&self.paths.stores);
                                None
                            }
                            Err(why) => {
                                log::error!(
                                    "Skipping invalid app store entry {}: {why}",
                                    crate::config_store::python_repr(entry)
                                );
                                persistence::note_unread(&self.paths.stores);
                                None
                            }
                        }
                    })
                    .collect();
            }
            // The stores read before stay, as the installed applications do.
            Err(error) => log::error!("Error loading app stores config: {error}"),
        }
        log::info!("Loaded {} app store(s).", self.stores.len());
    }

    /// Read the stores again, their cached catalogs, and resolve the applications anew.
    pub fn reload_stores(&mut self, resource: &str) {
        self.load_stores(resource);
        self.load_entries();
        self.resolve_all();
    }

    /// Write the stores; a failure of the file is logged, while another node's write or a store
    /// that is away is told, as the Python server raises those past its `OSError` handler.
    ///
    /// # Errors
    ///
    /// [`crate::store::CONFLICT`], or the words of a store that did not answer.
    fn save_stores(&self) -> Result<(), String> {
        self.ensure_dirs();
        let stores = Value::Array(self.stores.iter().cloned().map(Value::Object).collect());
        persistence::write_yaml(&self.paths.stores, &stores)
            .or_else(|error| told(&error, "Failed to save app stores config"))
    }

    /// The stores, in the order they were added.
    #[must_use]
    pub fn stores(&self) -> Vec<Value> {
        self.stores.iter().cloned().map(Value::Object).collect()
    }

    /// The store of a name.
    #[must_use]
    pub fn store(&self, name: &str) -> Option<Map<String, Value>> {
        self.stores
            .iter()
            .find(|store| text(store, "name") == name)
            .cloned()
    }

    /// Add a store.
    ///
    /// # Errors
    ///
    /// As the stores' write.
    pub fn add_store(&mut self, added: Map<String, Value>) -> Result<(), String> {
        self.stores.push(added);
        self.save_stores()
    }

    /// Point a store at an address and keep it.
    pub fn set_store_url(&mut self, name: &str, url: &str) {
        if let Some(store) = self
            .stores
            .iter_mut()
            .find(|store| text(store, "name") == name)
        {
            store.insert("url".into(), json!(url));
        }
    }

    /// Write the stores.
    ///
    /// # Errors
    ///
    /// As the stores' write.
    pub fn persist_stores(&self) -> Result<(), String> {
        self.save_stores()
    }

    /// Remove a store with its cached catalog.
    ///
    /// # Errors
    ///
    /// As the stores' write.
    pub fn remove_store(&mut self, name: &str) -> Result<(), String> {
        self.stores.retain(|store| text(store, "name") != name);
        if let Some(path) = self.cache_file(name) {
            for file in [
                path.clone(),
                PathBuf::from(format!("{}.meta", path.display())),
            ] {
                if let Err(error) = persistence::remove(&file) {
                    log::warn!("Could not delete {}: {error}", file.display());
                }
            }
        }
        self.load_entries();
        self.save_stores()
    }

    /// The installed records that come from a store.
    #[must_use]
    pub fn installed_from(&self, store_name: &str) -> usize {
        self.records
            .values()
            .filter(|record| text(record, "source") == store_name)
            .count()
    }

    /// A store's cache file, none where the name would place it outside the cache.
    #[must_use]
    pub fn cache_file(&self, store_name: &str) -> Option<PathBuf> {
        fsutil::safe_join(&self.paths.cache, &[&format!("{store_name}.yml")])
    }

    fn cached_script(&self, store_name: &str, app_id: &str, suffix: &str) -> Value {
        let base = |name: &str| {
            Path::new(name)
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default()
        };
        let Some(path) = fsutil::safe_join(
            &self.paths.autostart,
            &[&base(store_name), &base(&format!("{app_id}{suffix}"))],
        ) else {
            log::error!(
                "Refusing autostart cache lookup for unsafe name {}/{}",
                python_repr(store_name),
                python_repr(app_id)
            );
            return Value::Null;
        };
        if !std::fs::metadata(&path).is_ok_and(|metadata| metadata.len() > 0) {
            return Value::Null;
        }
        match std::fs::read(&path) {
            Ok(data) => json!(base64::engine::general_purpose::STANDARD.encode(data)),
            Err(error) => {
                log::error!("Failed to read autostart cache for {app_id}{suffix}: {error}");
                Value::Null
            }
        }
    }

    /// A catalog's entries as the clients and the resolver use them: logos served by this node,
    /// what a store may not set left out, cached autostart scripts put in, nested extension lists
    /// flattened.
    ///
    /// # Errors
    ///
    /// A document that is not YAML or no catalog.
    pub fn process(
        &self,
        content: &str,
        store_name: &str,
    ) -> Result<Vec<Map<String, Value>>, String> {
        let data = yaml::parse(content).map_err(|error| error.to_string())?;
        let mut processed = Vec::new();
        for app in extract_apps(&data)? {
            let Value::Object(mut app) = app else {
                continue;
            };
            if let Some(Value::String(logo)) = app.get("logo") {
                let local = logos::local(logo, false);
                app.insert("logo".into(), json!(local));
            }
            let id = app.get("id").cloned().unwrap_or(Value::Null);
            let config = app.entry("provider_config").or_insert_with(|| json!({}));
            let Value::Object(config) = config else {
                return Err("'provider_config' is not a mapping".into());
            };
            if truthy(config.get("docker_overrides")) {
                let kept = store_docker_overrides(&config["docker_overrides"], &id);
                config.insert("docker_overrides".into(), kept);
            }
            if truthy(config.get("env")) {
                let listed = config["env"].as_array().cloned().unwrap_or_default();
                let kept: Vec<Value> = listed
                    .into_iter()
                    .filter(|entry| {
                        entry.is_object()
                            && entry
                                .get("name")
                                .and_then(Value::as_str)
                                .is_some_and(store_env_allowed)
                    })
                    .collect();
                config.insert("env".into(), Value::Array(kept));
            }
            if truthy(config.get("autostart")) && truthy(Some(&id)) {
                let id = crate::config_store::python_str(&id);
                config.insert(
                    "custom_autostart_script_b64".into(),
                    self.cached_script(store_name, &id, ""),
                );
                config.insert(
                    "custom_autostart_wayland_script_b64".into(),
                    self.cached_script(store_name, &id, "-wayland"),
                );
            }
            if truthy(config.get("extensions")) {
                let mut flattened = Vec::new();
                for item in config["extensions"].as_array().cloned().unwrap_or_default() {
                    match item {
                        Value::Array(items) => flattened.extend(items),
                        item => flattened.push(item),
                    }
                }
                config.insert("extensions".into(), Value::Array(flattened));
            }
            processed.push(app);
        }
        Ok(processed)
    }

    /// Read the entries from the catalogs an earlier start cached, where every store has one.
    ///
    /// # Returns
    ///
    /// Whether they were read: false where a store has yet to be fetched for the first time.
    pub fn load_cached(&mut self) -> bool {
        let cached = self.stores.iter().all(|store| {
            self.cache_file(text(store, "name"))
                .is_none_or(|path| path.exists())
        });
        if cached {
            self.load_entries();
        }
        cached
    }

    /// Parse every cached catalog into the entries the records resolve against.
    pub fn load_entries(&mut self) {
        let mut entries = IndexMap::new();
        for store in &self.stores {
            let name = text(store, "name");
            let Some(path) = self.cache_file(name).filter(|path| path.exists()) else {
                continue;
            };
            let processed = std::fs::read_to_string(&path)
                .map_err(|error| error.to_string())
                .and_then(|content| self.process(&content, name));
            match processed {
                Ok(apps) => {
                    let by_id: IndexMap<String, Map<String, Value>> = apps
                        .into_iter()
                        .filter(|app| truthy(app.get("id")))
                        .map(|app| (crate::config_store::python_str(&app["id"]), app))
                        .collect();
                    entries.insert(name.to_owned(), by_id);
                }
                Err(error) => log::error!("Error reading cached store '{name}': {error}"),
            }
        }
        self.entries = entries;
    }

    /// The store entry a record derives from, restricted to the fields an application takes.
    fn store_base(&self, record: &Map<String, Value>) -> Option<Map<String, Value>> {
        let entry = self
            .entries
            .get(text(record, "source"))?
            .get(text(record, "source_app_id"))?;
        Some(
            STORE_ENTRY_FIELDS
                .iter()
                .filter_map(|key| {
                    entry
                        .get(*key)
                        .map(|value| ((*key).to_owned(), value.clone()))
                })
                .collect(),
        )
    }

    /// The application a record resolves to; none, logged, where it does not.
    fn resolve(&self, record: &Map<String, Value>) -> Option<Map<String, Value>> {
        let base = self.store_base(record).unwrap_or_default();
        let empty = Map::new();
        let overrides = record
            .get("overrides")
            .and_then(Value::as_object)
            .unwrap_or(&empty);
        let mut merged = deep_merge(&base, overrides);
        for key in RECORD_FIELDS {
            merged.insert(key.into(), record.get(key).cloned().unwrap_or(Value::Null));
        }
        if let Some(Value::String(logo)) = merged.get("logo") {
            let local = logos::local(logo, true);
            merged.insert("logo".into(), json!(local));
        }
        match installed(merged) {
            Ok(app) => Some(app),
            Err(why) => {
                log::error!(
                    "Installed app '{}' ({}/{}) cannot be resolved and is skipped: {}",
                    text(record, "id"),
                    text(record, "source"),
                    text(record, "source_app_id"),
                    why.lines().nth(2).map_or(why.as_str(), str::trim)
                );
                None
            }
        }
    }

    /// Resolve every record again.
    pub fn resolve_all(&mut self) {
        let resolved: IndexMap<String, Map<String, Value>> = self
            .records
            .iter()
            .filter_map(|(id, record)| self.resolve(record).map(|app| (id.clone(), app)))
            .collect();
        self.apps = resolved;
    }

    /// The record of an application as the administrator sent it whole: what differs from its
    /// store entry as overrides; an empty logo is the store's.
    ///
    /// # Errors
    ///
    /// A record the model refuses.
    pub fn record_from_app(&self, app: &Map<String, Value>) -> Result<Map<String, Value>, String> {
        let mut full = app.clone();
        let logo = logos::local(text(&full, "logo"), true);
        full.insert("logo".into(), json!(logo));
        let mut fields = Map::new();
        for key in RECORD_FIELDS {
            fields.insert(key.into(), full.shift_remove(key).unwrap_or(Value::Null));
        }
        let temp = record(fields.clone())?;
        let base = self.store_base(&temp);
        let mut overrides = match &base {
            Some(base) => diff_overrides(&full, base),
            None => full,
        };
        if base.is_some() && overrides.get("logo") == Some(&json!("")) {
            overrides.shift_remove("logo");
        }
        fields.insert("overrides".into(), Value::Object(overrides));
        record(fields)
    }

    /// A record with a partial update merged in: record fields set, anything else merged into
    /// its overrides.
    ///
    /// # Errors
    ///
    /// A record the model refuses.
    pub fn apply_partial_update(
        &self,
        held: &Map<String, Value>,
        patch: &Map<String, Value>,
    ) -> Result<Map<String, Value>, String> {
        let mut data = held.clone();
        let mut override_patch = Map::new();
        for (key, value) in patch {
            if key == "id" {
                continue;
            }
            if RECORD_FIELDS.contains(&key.as_str()) {
                data.insert(key.clone(), value.clone());
            } else if key == "overrides" && value.is_object() {
                override_patch =
                    deep_merge(&override_patch, value.as_object().unwrap_or(&Map::new()));
            } else if let (true, Value::String(logo)) = (key == "logo", value) {
                override_patch.insert(key.clone(), json!(logos::local(logo, true)));
            } else {
                override_patch.insert(key.clone(), value.clone());
            }
        }
        let held_overrides = data
            .get("overrides")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        data.insert(
            "overrides".into(),
            Value::Object(deep_merge(&held_overrides, &override_patch)),
        );
        let mut updated = record(data)?;
        if let Some(base) = self.store_base(&updated) {
            let overrides = updated["overrides"]
                .as_object()
                .cloned()
                .unwrap_or_default();
            let diffed = diff_overrides(&deep_merge(&base, &overrides), &base);
            updated.insert("overrides".into(), Value::Object(diffed));
        }
        Ok(updated)
    }

    /// Keep a record and resolve it; the application, or none where it does not resolve (the
    /// record kept for mending).
    pub fn set_record(&mut self, record: Map<String, Value>) -> Option<Map<String, Value>> {
        let id = text(&record, "id").to_owned();
        let app = self.resolve(&record);
        self.records.insert(id.clone(), record);
        match &app {
            Some(app) => {
                self.apps.insert(id, app.clone());
            }
            None => {
                self.apps.shift_remove(&id);
            }
        }
        app
    }

    /// Forget an installed application.
    pub fn remove_record(&mut self, app_id: &str) {
        self.records.shift_remove(app_id);
        self.apps.shift_remove(app_id);
    }

    /// The record of an application.
    #[must_use]
    pub fn record(&self, app_id: &str) -> Option<&Map<String, Value>> {
        self.records.get(app_id)
    }

    /// The application of an id, resolved.
    #[must_use]
    pub fn app(&self, app_id: &str) -> Option<&Map<String, Value>> {
        self.apps.get(app_id)
    }

    /// The resolved applications, in the order they were kept.
    pub fn apps(&self) -> impl Iterator<Item = &Map<String, Value>> {
        self.apps.values()
    }

    /// Read the installed records, the records of a release before overrides migrated (and the
    /// file written again), and resolve them.
    pub fn load_installed(&mut self) {
        self.ensure_dirs();
        let data = match persistence::read_yaml(&self.paths.installed) {
            Ok(data) => data,
            Err(error) => {
                log::error!("Error loading installed apps config: {error}");
                return;
            }
        };
        let raw = match data {
            Value::Array(raw) => raw,
            other => {
                if truthy(Some(&other)) {
                    log::error!("Error loading installed apps config: not a list");
                    persistence::note_unread(&self.paths.installed);
                }
                Vec::new()
            }
        };
        let mut records = IndexMap::new();
        let mut legacy = Vec::new();
        for entry in raw {
            let Value::Object(entry) = entry else {
                log::error!(
                    "Skipping malformed installed app entry: {}",
                    crate::config_store::python_repr(&entry)
                );
                persistence::note_unread(&self.paths.installed);
                continue;
            };
            if !entry.contains_key("overrides") && entry.contains_key("provider_config") {
                legacy.push(entry);
                continue;
            }
            match record(entry.clone()) {
                Ok(taken) => {
                    records.insert(text(&taken, "id").to_owned(), taken);
                }
                Err(why) => {
                    log::error!(
                        "Skipping invalid installed app entry {}: {why}",
                        crate::config_store::python_repr(entry.get("id").unwrap_or(&Value::Null))
                    );
                    persistence::note_unread(&self.paths.installed);
                }
            }
        }
        self.records = records;
        legacy.sort_by_key(|entry| truthy(entry.get("is_meta_app")));
        let migrated = !legacy.is_empty();
        for entry in legacy {
            match self.migrate_legacy(&entry) {
                Ok(taken) => {
                    self.records.insert(text(&taken, "id").to_owned(), taken);
                }
                Err(why) => {
                    log::error!(
                        "Skipping invalid legacy installed app entry {}: {why}",
                        crate::config_store::python_repr(entry.get("id").unwrap_or(&Value::Null))
                    );
                    persistence::note_unread(&self.paths.installed);
                }
            }
        }
        self.resolve_all();
        log::info!("Loaded {} installed application(s).", self.apps.len());
        if migrated {
            log::info!(
                "Migrated installed apps to the reference+overrides format; rewriting file."
            );
            if let Err(why) = self.save_installed() {
                log::error!("Failed to save installed apps config: {why}");
            }
        }
    }

    fn migrate_legacy(&self, raw: &Map<String, Value>) -> Result<Map<String, Value>, String> {
        let mut fields: Map<String, Value> = RECORD_FIELDS
            .iter()
            .filter_map(|key| {
                raw.get(*key)
                    .map(|value| ((*key).to_owned(), value.clone()))
            })
            .collect();
        let mut temp = record(fields.clone())?;
        let mut full: Map<String, Value> = raw
            .iter()
            .filter(|(key, _)| !RECORD_FIELDS.contains(&key.as_str()))
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect();
        if let Some(Value::String(logo)) = full.get("logo") {
            let local = logos::local(logo, true);
            full.insert("logo".into(), json!(local));
        }
        let mut base = self.store_base(&temp);
        if base.is_none() && truthy(temp.get("is_meta_app")) && truthy(temp.get("base_app_id")) {
            let base_id = text(&temp, "base_app_id").to_owned();
            if let Some(base_record) = self
                .records
                .values()
                .find(|record| text(record, "id") == base_id)
            {
                for key in ["source", "source_app_id"] {
                    temp.insert(key.into(), base_record[key].clone());
                    fields.insert(key.into(), base_record[key].clone());
                }
                base = self.store_base(&temp);
            }
        }
        let overrides = match &base {
            Some(base) => diff_overrides(&full, base),
            None => full,
        };
        fields.insert("overrides".into(), Value::Object(overrides));
        record(fields)
    }

    /// Write the installed records, empty overrides and unset references left out; a failure of
    /// the file is logged, as the stores' write logs it.
    ///
    /// # Errors
    ///
    /// [`crate::store::CONFLICT`], or the words of a store that did not answer.
    pub fn save_installed(&self) -> Result<(), String> {
        self.ensure_dirs();
        let records: Vec<Value> = self
            .records
            .values()
            .map(|record| {
                let mut data = record.clone();
                if !truthy(data.get("overrides")) {
                    data.shift_remove("overrides");
                }
                for key in ["base_app_id", "home_template_name", "browser_policy"] {
                    if data.get(key).is_none_or(Value::is_null) {
                        data.shift_remove(key);
                    }
                }
                Value::Object(data)
            })
            .collect();
        persistence::write_yaml(&self.paths.installed, &Value::Array(records))
            .or_else(|error| told(&error, "Failed to save installed apps config"))
    }

    /// The extensions the installed applications open.
    #[must_use]
    pub fn extensions(&self) -> Vec<String> {
        self.apps
            .values()
            .flat_map(|app| {
                app["provider_config"]["extensions"]
                    .as_array()
                    .cloned()
                    .unwrap_or_default()
            })
            .filter_map(|extension| extension.as_str().map(str::to_owned))
            .collect()
    }

    /// The stores and where their catalogs are cached, for a fetch outside the lock.
    #[must_use]
    pub fn netrc(&self) -> String {
        self.paths.netrc.clone()
    }

    /// The autostart cache's directory.
    #[must_use]
    pub fn autostart_directory(&self) -> PathBuf {
        self.paths.autostart.clone()
    }

    /// The autostart scripts the stores' apps declare: the store, its base address, and the app.
    #[must_use]
    pub fn autostart_jobs(&self) -> Vec<(String, String, String)> {
        let mut jobs = Vec::new();
        for store in &self.stores {
            let name = text(store, "name");
            let url = text(store, "url");
            let base = url
                .rsplit_once('/')
                .map_or(url, |(base, _)| base)
                .to_owned();
            let apps: Vec<Map<String, Value>> = match self.entries.get(name) {
                Some(apps) => apps.values().cloned().collect(),
                None => {
                    let Some(path) = self.cache_file(name).filter(|path| path.exists()) else {
                        continue;
                    };
                    let raw = std::fs::read_to_string(&path)
                        .map_err(|error| error.to_string())
                        .and_then(|content| {
                            yaml::parse(&content).map_err(|error| error.to_string())
                        })
                        .and_then(|data| extract_apps(&data));
                    match raw {
                        Ok(apps) => apps
                            .into_iter()
                            .filter_map(|app| app.as_object().cloned())
                            .filter(|app| truthy(app.get("id")))
                            .collect(),
                        Err(error) => {
                            log::error!("Error reading cached store '{name}': {error}");
                            continue;
                        }
                    }
                }
            };
            for app in apps {
                if truthy(
                    app.get("provider_config")
                        .and_then(|config| config.get("autostart")),
                ) {
                    jobs.push((
                        name.to_owned(),
                        base.clone(),
                        crate::config_store::python_str(&app["id"]),
                    ));
                }
            }
        }
        jobs
    }

    /// A store's catalog, from its cache unless `refresh`, fetched from its address otherwise and
    /// cached.
    ///
    /// # Errors
    ///
    /// The catalog cannot be had.
    pub async fn fetch_store_apps(
        catalog: &tokio::sync::RwLock<Self>,
        store: &Map<String, Value>,
        refresh: bool,
    ) -> Result<Vec<Map<String, Value>>, StoreError> {
        let name = text(store, "name").to_owned();
        let url = text(store, "url").to_owned();
        let (cache_path, netrc) = {
            let held = catalog.read().await;
            let cache_path = held
                .cache_file(&name)
                .ok_or_else(|| StoreError::Document(format!("'{name}' is not a store name.")))?;
            if !refresh && cache_path.exists() {
                let read = cache_path.clone();
                match crate::fsutil::joined(tokio::task::spawn_blocking(move || {
                    std::fs::read_to_string(read)
                }))
                .await
                .map_err(|error| error.to_string())
                .and_then(|content| held.process(&content, &name))
                {
                    Ok(apps) => return Ok(apps),
                    Err(error) => log::warn!("Cache read failed for {name}: {error}"),
                }
            }
            (cache_path, held.paths.netrc.clone())
        };
        let answer = crate::fetch::get(&url, true, Duration::from_secs(15), &netrc, &[], None)
            .await
            .map_err(StoreError::Request)?;
        answer.error_for_status().map_err(StoreError::Status)?;
        let content = answer.text();
        let mut held = catalog.write().await;
        held.ensure_dirs();
        let (written, cached) = (cache_path.clone(), content.clone());
        crate::fsutil::joined(tokio::task::spawn_blocking(move || {
            std::fs::write(written, cached)
        }))
        .await
        .map_err(|error| StoreError::Document(error.to_string()))?;
        let apps = held
            .process(&content, &name)
            .map_err(StoreError::Document)?;
        held.load_entries();
        held.resolve_all();
        Ok(apps)
    }

    /// Point a store at `url` and fetch its catalog from there; where that fails, the store keeps
    /// its address and its catalog.
    ///
    /// # Errors
    ///
    /// The catalog of the new address cannot be had.
    pub async fn repoint_store(
        catalog: &tokio::sync::RwLock<Self>,
        name: &str,
        url: &str,
    ) -> Result<(), StoreError> {
        let (cache_path, previous_url) = {
            let held = catalog.read().await;
            let store = held.store(name).unwrap_or_default();
            (held.cache_file(name), text(&store, "url").to_owned())
        };
        let read = cache_path.clone();
        let previous =
            tokio::task::spawn_blocking(move || read.and_then(|path| std::fs::read(path).ok()))
                .await
                .ok()
                .flatten();
        catalog.write().await.set_store_url(name, url);
        let store = catalog.read().await.store(name).unwrap_or_default();
        if let Err(error) = Self::fetch_store_apps(catalog, &store, true).await {
            let mut held = catalog.write().await;
            held.set_store_url(name, &previous_url);
            if let Some(path) = cache_path {
                let _ =
                    crate::fsutil::joined(tokio::task::spawn_blocking(move || match previous {
                        None => persistence::remove(&path),
                        Some(previous) => std::fs::write(path, previous),
                    }))
                    .await;
            }
            held.load_entries();
            held.resolve_all();
            return Err(error);
        }
        if let Some(path) = cache_path {
            let _ = persistence::remove(Path::new(&format!("{}.meta", path.display())));
        }
        Ok(())
    }
}

/// A write's failure as the Python server's `except OSError` sees it: another node's write and a
/// store that is away are no `OSError` and go on to the caller; anything else is logged.
fn told(error: &std::io::Error, what: &str) -> Result<(), String> {
    let words = error.to_string();
    if words == crate::store::CONFLICT || crate::store::is_unavailable(&words) {
        return Err(words);
    }
    log::error!("{what}: {error}");
    Ok(())
}

fn store(name: &str, url: &str) -> Map<String, Value> {
    let mut store = Map::new();
    store.insert("name".into(), json!(name));
    store.insert("url".into(), json!(url));
    store
}

/// The `ETag` kept beside a cached file.
fn kept_etag(meta: &Path) -> Result<Option<String>, ()> {
    if !meta.exists() {
        return Ok(None);
    }
    let text = std::fs::read_to_string(meta).map_err(drop)?;
    let meta: Value = serde_json::from_str(&text).map_err(drop)?;
    Ok(meta.get("etag").map(crate::config_store::python_str))
}

fn write_with_etag(
    path: &Path,
    content: &str,
    answer: &crate::fetch::Answer,
) -> std::io::Result<()> {
    std::fs::write(path, content)?;
    if let Some(etag) = answer
        .headers
        .get("etag")
        .and_then(|etag| etag.to_str().ok())
    {
        std::fs::write(
            format!("{}.meta", path.display()),
            crate::audit::python_json(&json!({ "etag": etag })),
        )?;
    }
    Ok(())
}

/// Refresh every store's cached catalog with its `ETag`, read the entries again, and fetch the
/// pictures they name.
pub async fn refresh_store_caches(catalog: &tokio::sync::RwLock<Catalog>) {
    log::info!("Starting app store cache refresh...");
    let (stores, netrc, cache) = {
        let held = catalog.read().await;
        held.ensure_dirs();
        let stores: Vec<(String, String, Option<PathBuf>)> = held
            .stores
            .iter()
            .map(|store| {
                let name = text(store, "name").to_owned();
                let path = held.cache_file(&name);
                (name, text(store, "url").to_owned(), path)
            })
            .collect();
        (stores, held.paths.netrc.clone(), held.paths.cache.clone())
    };
    let mut fetches = tokio::task::JoinSet::new();
    for (name, url, path) in stores {
        let netrc = netrc.clone();
        fetches.spawn(async move {
            let Some(path) = path else {
                log::error!("Failed to update cache for app store '{name}': unsafe name");
                return None;
            };
            let meta = PathBuf::from(format!("{}.meta", path.display()));
            let headers: Vec<(&str, String)> = kept_etag(&meta)
                .ok()
                .flatten()
                .map(|etag| vec![("If-None-Match", etag)])
                .unwrap_or_default();
            let answer = match crate::fetch::get(
                &url,
                true,
                Duration::from_secs(15),
                &netrc,
                &headers,
                None,
            )
            .await
            {
                Ok(answer) => answer,
                Err(error) => {
                    log::error!("Failed to update cache for app store '{name}': {error}");
                    return None;
                }
            };
            if answer.status == 304 {
                log::debug!("App store '{name}' is up to date.");
                return None;
            }
            if let Err(error) = answer.error_for_status() {
                log::error!("Failed to update cache for app store '{name}': {error}");
                return None;
            }
            let content = answer.text();
            if yaml::parse(&content).is_err() {
                log::error!("Invalid YAML content for store '{name}'. Skipping cache.");
                return None;
            }
            Some((name, url, path, content, answer))
        });
    }
    while let Some(fetched) = fetches.join_next().await {
        let Ok(Some((name, url, path, content, answer))) = fetched else {
            continue;
        };
        // Held over the write, so that no administrator removes or moves the store under it.
        let held = catalog.read().await;
        if held
            .store(&name)
            .is_none_or(|store| text(&store, "url") != url)
        {
            log::info!("App store '{name}' was removed or moved meanwhile. Skipping cache.");
            continue;
        }
        match write_with_etag(&path, &content, &answer) {
            Ok(()) => log::info!("Successfully cached app store '{name}'."),
            Err(error) => log::error!("Failed to update cache for app store '{name}': {error}"),
        }
    }
    catalog.write().await.load_entries();
    logos::prefetch(&cache.join("logos"), &netrc).await;
    log::info!("App store cache refresh complete.");
}

/// Fetch one autostart script into the cache with its `ETag`; an address that answers 404 leaves
/// an empty file.
pub(crate) async fn fetch_script(
    client: &crate::fetch::Pool,
    directory: PathBuf,
    netrc: String,
    store: String,
    base: String,
    app_id: String,
    suffix: &'static str,
) {
    let name = |text: &str| {
        Path::new(text)
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default()
    };
    let Some(cache_dir) = fsutil::safe_join(&directory, &[&name(&store)]) else {
        log::error!(
            "Refusing autostart cache for unsafe name {}/{}",
            python_repr(&store),
            python_repr(&app_id)
        );
        return;
    };
    let Some(cache_path) = fsutil::safe_join(&cache_dir, &[&name(&format!("{app_id}{suffix}"))])
    else {
        log::error!(
            "Refusing autostart cache for unsafe name {}/{}",
            python_repr(&store),
            python_repr(&app_id)
        );
        return;
    };
    let meta = PathBuf::from(format!("{}.meta", cache_path.display()));
    let read = meta.clone();
    let etag = tokio::task::spawn_blocking(move || {
        let _ = std::fs::create_dir_all(&cache_dir);
        kept_etag(&read)
    })
    .await
    .unwrap_or(Ok(None))
    .unwrap_or_else(|()| {
        log::warn!("Could not read meta file for {app_id}{suffix}");
        None
    });
    let headers: Vec<(&str, String)> = etag
        .map(|etag| vec![("If-None-Match", etag)])
        .unwrap_or_default();
    let url = format!("{base}/autostart/{app_id}{suffix}");
    let answer = match crate::fetch::get_with(
        client,
        &url,
        true,
        Duration::from_secs(10),
        &netrc,
        &headers,
        None,
    )
    .await
    {
        Ok(answer) => answer,
        Err(error) => {
            log::warn!("Failed to fetch autostart script for '{app_id}{suffix}': {error}");
            return;
        }
    };
    match answer.status {
        304 => log::debug!("Autostart script for '{app_id}{suffix}' in '{store}' is up to date."),
        404 => {
            let _ = tokio::task::spawn_blocking(move || {
                let _ = std::fs::write(&cache_path, "");
                let _ = persistence::remove(&meta);
            })
            .await;
        }
        _ => {
            if let Err(error) = answer.error_for_status() {
                log::error!(
                    "Unexpected error updating autostart script for '{app_id}{suffix}': {error}"
                );
                return;
            }
            match write_with_etag(&cache_path, &answer.text(), &answer) {
                Ok(()) => log::info!(
                    "Cached autostart script for '{app_id}{suffix}' from store '{store}'."
                ),
                Err(error) => log::error!(
                    "Unexpected error updating autostart script for '{app_id}{suffix}': {error}"
                ),
            }
        }
    }
}

/// Fetch the autostart scripts of every store app that declares one, and read the entries again.
pub async fn refresh_autostart_caches(catalog: &tokio::sync::RwLock<Catalog>) {
    log::info!("Starting autostart script cache refresh for all app stores...");
    let (jobs, directory, netrc) = {
        let held = catalog.read().await;
        (
            held.autostart_jobs(),
            held.paths.autostart.clone(),
            held.paths.netrc.clone(),
        )
    };
    let gate = std::sync::Arc::new(tokio::sync::Semaphore::new(AUTOSTART_FETCHES));
    // Two scripts an application, most from one host: a connection each would be a handshake each.
    let client = crate::fetch::pool();
    let mut fetches = tokio::task::JoinSet::new();
    for (store, base, app_id) in jobs {
        for suffix in ["", "-wayland"] {
            let (gate, client) = (gate.clone(), client.clone());
            let (directory, netrc) = (directory.clone(), netrc.clone());
            let (store, base, app_id) = (store.clone(), base.clone(), app_id.clone());
            fetches.spawn(async move {
                let _permit = gate.acquire().await;
                fetch_script(&client, directory, netrc, store, base, app_id, suffix).await;
            });
        }
    }
    fetches.join_all().await;
    catalog.write().await.load_entries();
    log::info!("Autostart script cache refresh complete.");
}

/// Fetch the autostart scripts of one installed application again.
pub async fn refresh_autostart_for_app(
    catalog: &tokio::sync::RwLock<Catalog>,
    app: &Map<String, Value>,
) {
    if !truthy(app["provider_config"].get("autostart")) {
        return;
    }
    let (store, directory, netrc) = {
        let held = catalog.read().await;
        (
            held.store(text(app, "source")),
            held.paths.autostart.clone(),
            held.paths.netrc.clone(),
        )
    };
    let Some(store) = store else {
        log::error!(
            "Could not find app store named '{}' for app '{}'. Cannot fetch autostart script.",
            text(app, "source"),
            text(app, "name")
        );
        return;
    };
    let url = text(&store, "url");
    if !url.ends_with(".yml") && !url.ends_with(".yaml") {
        log::error!("App store URL does not appear to be a YAML file: {url}");
        return;
    }
    let base = url
        .rsplit_once('/')
        .map_or(url, |(base, _)| base)
        .to_owned();
    let client = crate::fetch::pool();
    for suffix in ["", "-wayland"] {
        fetch_script(
            &client,
            directory.clone(),
            netrc.clone(),
            text(&store, "name").to_owned(),
            base.clone(),
            text(app, "source_app_id").to_owned(),
            suffix,
        )
        .await;
    }
    let mut held = catalog.write().await;
    held.load_entries();
    held.resolve_all();
}

#[cfg(test)]
mod tests;
