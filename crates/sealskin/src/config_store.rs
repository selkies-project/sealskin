// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The application templates, as the Python server's `config_store` keeps them: one YAML file a
//! template under `app_templates_path` (and the defaults under `default_app_templates_path`), the
//! Selkies keys an older release wrote translated as they are read, and a blank `Default` written
//! where there is none; with the rules of who may set what in one (`routers/admin.py`).

use std::path::{Path, PathBuf};

use indexmap::IndexMap;
use serde_json::{Map, Value, json};

use crate::form::{self, Field, Kind};
use crate::{fsutil, persistence};

/// The limits of a user's settings a template may set for the sessions of its applications.
pub const TEMPLATE_LIMITS: [&str; 2] = ["session_hours", "session_idle_minutes"];
/// The prefixes of the settings that become container run options or the pod a session starts
/// from, which carry authority over the Docker host or the namespace.
const RUN_OPTION_PREFIXES: [&str; 2] = ["DOCKER_", "KUBERNETES_"];
/// The template setting naming a PodTemplate.
const POD_TEMPLATE_SETTING: &str = "KUBERNETES_POD_TEMPLATE";
/// The template setting holding the pod overlay laid over that PodTemplate.
const POD_OVERLAY_SETTING: &str = "KUBERNETES_POD_OVERLAY";
/// The variables that name a session's identity, which the launch sets itself.
const RESERVED_ENV: [&str; 7] = [
    "SUBFOLDER",
    "PUID",
    "PGID",
    "CUSTOM_USER",
    "PASSWORD",
    "SELKIES_MASTER_TOKEN",
    "SELKIES_ALLOWED_ORIGINS",
];
/// What a store never sets: [`RESERVED_ENV`], and what the image's init or the loader runs as root.
const STORE_ENV_DENIED: [&str; 14] = [
    "SUBFOLDER",
    "PUID",
    "PGID",
    "CUSTOM_USER",
    "PASSWORD",
    "SELKIES_MASTER_TOKEN",
    "SELKIES_ALLOWED_ORIGINS",
    "DOCKER_MODS",
    "BASH_ENV",
    "SHELLOPTS",
    "ENV",
    "PATH",
    "HOME",
    "IFS",
];
const STORE_ENV_DENIED_PREFIXES: [&str; 3] = ["S6_", "LD_", "FILE__"];

/// Selkies keys whose name changed, by their old name.
const LEGACY_TEMPLATE_KEYS: [(&str, &str); 6] = [
    (
        "SELKIES_IS_MANUAL_RESOLUTION_MODE",
        "SELKIES_MANUAL_RESOLUTION",
    ),
    ("SELKIES_H264_CRF", "SELKIES_VIDEO_CRF"),
    ("SELKIES_H264_FULLCOLOR", "SELKIES_VIDEO_FULLCOLOR"),
    (
        "SELKIES_H264_STREAMING_MODE",
        "SELKIES_VIDEO_STREAMING_MODE",
    ),
    ("SELKIES_H264_PAINTOVER_CRF", "SELKIES_VIDEO_PAINTOVER_CRF"),
    (
        "SELKIES_H264_PAINTOVER_BURST_FRAMES",
        "SELKIES_VIDEO_PAINTOVER_BURST_FRAMES",
    ),
];
const LEGACY_CLIPBOARD_KEYS: [&str; 3] = [
    "SELKIES_CLIPBOARD_ENABLED",
    "SELKIES_CLIPBOARD_IN_ENABLED",
    "SELKIES_CLIPBOARD_OUT_ENABLED",
];
/// Encoders the current Selkies no longer lists, by the one that serves them.
const LEGACY_ENCODER_NAMES: [(&str, &str); 3] = [
    ("x264enc", "h264enc"),
    ("x264enc-striped", "h264enc"),
    ("h264enc-striped", "h264enc"),
];
const LEGACY_DASHBOARD_KEY: &str = "DASHBOARD";

/// Whether a store or template name is safe in a file path: letters, digits, spaces, `_`, `.`,
/// and `-`, not reducing to `.` or `..`.
#[must_use]
pub fn is_safe_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, ' ' | '_' | '.' | '-'))
        && !name.trim_matches(['.', ' ']).is_empty()
}

/// Whether a store's app may set the environment variable `name`: one of plain characters that is
/// not denied. The container is handed `<name>=<value>` and reads the name up to the first `=`, and
/// bash takes `BASH_FUNC_<command>%%` for a function to run in the command's place.
#[must_use]
pub fn store_env_allowed(name: &str) -> bool {
    !name.is_empty()
        && name
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '.' | '-'))
        && !STORE_ENV_DENIED.contains(&name)
        && !STORE_ENV_DENIED_PREFIXES
            .iter()
            .any(|prefix| name.starts_with(prefix))
}

/// Python's `str.isspace` for one character.
#[must_use]
pub fn is_space(ch: char) -> bool {
    ch.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&ch)
}

/// Python's `str.strip()`.
#[must_use]
pub fn strip(text: &str) -> &str {
    text.trim_matches(is_space)
}

/// Python's `str.split()`.
#[must_use]
pub fn split(text: &str) -> Vec<&str> {
    text.split(is_space)
        .filter(|part| !part.is_empty())
        .collect()
}

/// A value as Python's `str()` writes it.
#[must_use]
pub fn python_str(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        other => python_repr(other),
    }
}

/// A value as Python's `repr()` writes it.
pub fn python_repr(value: &Value) -> String {
    match value {
        Value::Null => "None".into(),
        Value::Bool(true) => "True".into(),
        Value::Bool(false) => "False".into(),
        Value::Number(number) if number.is_f64() => {
            crate::yaml::python_repr(number.as_f64().unwrap_or_default())
        }
        Value::Number(number) => number.to_string(),
        Value::String(text) => crate::users::python_repr(text),
        Value::Array(items) => {
            let items: Vec<String> = items.iter().map(python_repr).collect();
            format!("[{}]", items.join(", "))
        }
        Value::Object(map) => {
            let items: Vec<String> = map
                .iter()
                .map(|(key, value)| {
                    format!("{}: {}", crate::users::python_repr(key), python_repr(value))
                })
                .collect();
            format!("{{{}}}", items.join(", "))
        }
    }
}

fn is_true(value: Option<&Value>, default: &str) -> bool {
    let text = value.map_or_else(|| default.to_owned(), python_str);
    matches!(text.trim().to_lowercase().as_str(), "true" | "1" | "yes")
}

/// A template's settings with the Selkies keys of older releases made current: renamed keys move
/// to their current name unless it is there already, the three clipboard switches become one
/// policy, the Wish dashboard its layout, and encoders no longer listed the ones that serve them.
#[must_use]
pub fn migrate_legacy_template_settings(settings: &Map<String, Value>) -> Map<String, Value> {
    let renamed = |key: &str| {
        LEGACY_TEMPLATE_KEYS
            .iter()
            .find(|(legacy, _)| *legacy == key)
            .map_or(key, |(_, current)| *current)
            .to_owned()
    };
    let mut migrated = Map::new();
    for (key, value) in settings {
        if LEGACY_CLIPBOARD_KEYS.contains(&key.as_str()) || key == LEGACY_DASHBOARD_KEY {
            continue;
        }
        migrated.insert(renamed(key), value.clone());
    }
    for (legacy, current) in LEGACY_TEMPLATE_KEYS {
        if settings.contains_key(legacy)
            && let Some(value) = settings.get(current)
        {
            migrated.insert(current.into(), value.clone());
        }
    }
    if !settings.contains_key("SELKIES_ENABLE_CLIPBOARD")
        && LEGACY_CLIPBOARD_KEYS
            .iter()
            .any(|key| settings.contains_key(*key))
    {
        let enabled = is_true(settings.get("SELKIES_CLIPBOARD_ENABLED"), "true");
        let inbound = enabled && is_true(settings.get("SELKIES_CLIPBOARD_IN_ENABLED"), "true");
        let outbound = enabled && is_true(settings.get("SELKIES_CLIPBOARD_OUT_ENABLED"), "true");
        let policy = match (inbound, outbound) {
            (true, true) => "true",
            (true, false) => "in",
            (false, true) => "out",
            (false, false) => "false",
        };
        migrated.insert("SELKIES_ENABLE_CLIPBOARD".into(), json!(policy));
    }
    let dashboard = settings
        .get(LEGACY_DASHBOARD_KEY)
        .filter(|value| crate::users::truthy(Some(value)))
        .map(python_str)
        .unwrap_or_default();
    if dashboard.trim() == "selkies-dashboard-wish" && !settings.contains_key("SELKIES_UI_LAYOUT") {
        migrated.insert("SELKIES_UI_LAYOUT".into(), json!("wish,default,edge"));
    }
    if let Some(encoder) = migrated
        .get("SELKIES_ENCODER")
        .and_then(Value::as_str)
        .filter(|encoder| !encoder.trim().is_empty())
        .map(str::to_owned)
    {
        let mut names: Vec<String> = Vec::new();
        for name in encoder.split(',') {
            let lowered = name.trim().to_lowercase();
            let name = LEGACY_ENCODER_NAMES
                .iter()
                .find(|(legacy, _)| *legacy == lowered)
                .map_or_else(
                    || name.trim().to_owned(),
                    |(_, current)| (*current).to_owned(),
                );
            if !name.is_empty() && !names.contains(&name) {
                names.push(name);
            }
        }
        migrated.insert("SELKIES_ENCODER".into(), json!(names.join(",")));
    }
    migrated
}

/// The session limits a template sets, each as a number; one that is not is left out and logged
/// with `source`, the template's file, or else its name.
#[must_use]
pub fn template_limits(template: &Map<String, Value>, source: &str) -> Map<String, Value> {
    let mut limits = Map::new();
    for name in TEMPLATE_LIMITS {
        let Some(value) = template.get(name).filter(|value| !value.is_null()) else {
            continue;
        };
        let body: Map<String, Value> = [(name.to_owned(), value.clone())].into_iter().collect();
        match form::validate("float", &[Field::required(name, Kind::Float)], &body) {
            Ok(taken) => {
                limits.insert(name.into(), taken[name].clone());
            }
            Err(_) => log::error!(
                "Ignoring {name} of template {}: {} is not a number.",
                if source.is_empty() {
                    template.get("name").map(python_str).unwrap_or_default()
                } else {
                    source.to_owned()
                },
                python_repr(value)
            ),
        }
    }
    limits
}

/// The `AppTemplate` model's fields.
#[must_use]
pub fn template_fields() -> Vec<Field> {
    vec![
        Field::required("name", Kind::Text),
        Field::required("settings", Kind::Dict),
        Field::optional("session_hours", Kind::Float),
        Field::optional("session_idle_minutes", Kind::Float),
    ]
}

/// Why a template was refused or could not be kept: the status and what it says.
#[derive(Debug, PartialEq, Eq)]
pub struct Refused(pub u16, pub String);

fn refused(status: u16, why: impl Into<String>) -> Refused {
    Refused(status, why.into())
}

/// The templates, by name, and the file each was read from.
#[derive(Debug)]
pub struct Templates {
    directory: PathBuf,
    defaults: PathBuf,
    templates: IndexMap<String, Map<String, Value>>,
    files: IndexMap<String, PathBuf>,
}

impl Templates {
    /// The templates of the two directories, a blank `Default` written where there are none.
    #[must_use]
    pub fn load(directory: &Path, defaults: &Path) -> Self {
        let mut templates = Self {
            directory: directory.to_path_buf(),
            defaults: defaults.to_path_buf(),
            templates: IndexMap::new(),
            files: IndexMap::new(),
        };
        templates.reload();
        templates
    }

    fn reload(&mut self) {
        self.templates.clear();
        self.files.clear();
        let (defaults, directory) = (self.defaults.clone(), self.directory.clone());
        self.load_from(&defaults, "default");
        self.load_from(&directory, "user");
        if self.templates.is_empty() {
            log::warn!("No app templates found. Creating a blank 'Default' template.");
            let path = self.directory.join("default.yml");
            let blank = json!({ "name": "Default", "settings": {} });
            if let Err(error) = persistence::write_yaml(&path, &blank) {
                log::error!("Could not write default template file: {error}");
            }
            if let Value::Object(blank) = blank {
                self.templates.insert("Default".into(), blank);
            }
            self.files.insert("Default".into(), path);
        }
        log::info!("Loaded {} application template(s).", self.templates.len());
    }

    fn load_from(&mut self, directory: &Path, source: &str) {
        for name in persistence::list_names(directory) {
            if !name.ends_with(".yml") && !name.ends_with(".yaml") {
                continue;
            }
            let path = directory.join(&name);
            let data = match persistence::read_yaml(&path) {
                Ok(Value::Object(data)) => data,
                Ok(_) => continue,
                Err(error) => {
                    log::error!("Error loading {source} template {name}: {error}");
                    continue;
                }
            };
            let Some(template_name) = data
                .get("name")
                .filter(|value| crate::users::truthy(Some(value)))
                .map(python_str)
            else {
                continue;
            };
            let settings = match data.get("settings") {
                None | Some(Value::Null) => Map::new(),
                Some(Value::Object(settings)) => settings.clone(),
                Some(other) if !crate::users::truthy(Some(other)) => Map::new(),
                Some(_) => {
                    log::error!("Error loading {source} template {name}: its settings are no map");
                    continue;
                }
            };
            let mut template = Map::new();
            template.insert("name".into(), json!(template_name));
            template.insert(
                "settings".into(),
                Value::Object(migrate_legacy_template_settings(&settings)),
            );
            template.extend(template_limits(&data, &path.to_string_lossy()));
            self.templates.insert(template_name.clone(), template);
            self.files.insert(template_name, path);
        }
    }

    /// Every template as `AppTemplate` answers it, by name.
    #[must_use]
    pub fn listed(&self) -> Vec<Value> {
        let mut listed: Vec<&Map<String, Value>> = self.templates.values().collect();
        listed.sort_by(|a, b| python_str(&a["name"]).cmp(&python_str(&b["name"])));
        listed
            .into_iter()
            .map(|template| {
                let mut shown = Map::new();
                shown.insert("name".into(), template["name"].clone());
                shown.insert(
                    "settings".into(),
                    template
                        .get("settings")
                        .cloned()
                        .unwrap_or_else(|| json!({})),
                );
                for limit in TEMPLATE_LIMITS {
                    shown.insert(
                        limit.into(),
                        template.get(limit).cloned().unwrap_or(Value::Null),
                    );
                }
                Value::Object(shown)
            })
            .collect()
    }

    /// The template of a name as held, or an empty one.
    #[must_use]
    pub fn get(&self, name: &str) -> Map<String, Value> {
        self.templates.get(name).cloned().unwrap_or_default()
    }

    /// The names of the templates.
    pub fn names(&self) -> impl Iterator<Item = &String> {
        self.templates.keys()
    }

    /// Write a template to its file, the one it was read from where that is in the user
    /// directory, and read them all again.
    ///
    /// # Errors
    ///
    /// 409 where another template's file is the one its name maps to; 500 where it cannot be
    /// written.
    pub fn save(&mut self, template: &Map<String, Value>) -> Result<(), Refused> {
        let name = template
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let user_directory = fsutil::abspath(&self.directory);
        let path = match self.files.get(name) {
            Some(existing)
                if existing
                    .to_string_lossy()
                    .starts_with(&*user_directory.to_string_lossy()) =>
            {
                existing.clone()
            }
            _ => self.directory.join(template_filename(name)),
        };
        let real = fsutil::realpath(&path);
        if let Some(holder) = self
            .files
            .iter()
            .find(|(other, file)| other.as_str() != name && fsutil::realpath(file) == real)
            .map(|(other, _)| other.clone())
        {
            return Err(refused(
                409,
                format!("The template '{holder}' is stored under that name; choose another."),
            ));
        }
        let mut kept = Map::new();
        for (key, value) in template {
            if TEMPLATE_LIMITS.contains(&key.as_str()) && value.is_null() {
                continue;
            }
            kept.insert(key.clone(), value.clone());
        }
        persistence::write_yaml(&path, &Value::Object(kept)).map_err(|error| {
            crate::log_as!(
                "app.routers.admin",
                error,
                "Error saving app template: {error}"
            );
            refused(500, "Internal server error while saving template.")
        })?;
        self.reload();
        Ok(())
    }

    /// Delete a user template by name.
    ///
    /// # Errors
    ///
    /// 404 for no such template; 403 for a default template; 500 where it cannot be removed.
    pub fn delete(&mut self, name: &str) -> Result<(), Refused> {
        let not_found = || refused(404, format!("Template '{name}' not found."));
        let known = self.files.get(name).ok_or_else(not_found)?.clone();
        let root = fsutil::realpath(&self.directory);
        let resolved = fsutil::realpath(&known);
        if resolved != root && !resolved.starts_with(&root) {
            return Err(refused(
                403,
                format!(
                    "Cannot delete the default template '{name}'. You can override it by creating a new template with the same name."
                ),
            ));
        }
        if resolved == root {
            return Err(not_found());
        }
        let file = known.file_name().map(PathBuf::from).unwrap_or_default();
        persistence::remove(&self.directory.join(file)).map_err(|error| {
            crate::log_as!(
                "app.routers.admin",
                error,
                "Error deleting template '{name}': {error}"
            );
            refused(500, "Failed to delete template file.")
        })?;
        self.reload();
        Ok(())
    }
}

/// The file name a template's name maps to.
#[must_use]
pub fn template_filename(name: &str) -> String {
    format!("{}.yml", name.to_lowercase().replace(' ', "_"))
}

/// A template's `DOCKER_*` and `KUBERNETES_*` settings, as text.
fn run_option_settings(settings: &Map<String, Value>) -> Map<String, Value> {
    settings
        .iter()
        .filter(|(key, _)| {
            RUN_OPTION_PREFIXES
                .iter()
                .any(|prefix| key.starts_with(prefix))
        })
        .map(|(key, value)| {
            let text = match value {
                Value::Bool(true) => "true".to_owned(),
                Value::Bool(false) => "false".to_owned(),
                other => python_str(other),
            };
            (key.clone(), json!(text))
        })
        .collect()
}

/// A template's settings naming the session's identity, as text.
fn identity_settings(settings: &Map<String, Value>) -> Map<String, Value> {
    settings
        .iter()
        .filter(|(key, _)| RESERVED_ENV.contains(&key.as_str()))
        .map(|(key, value)| (key.clone(), json!(python_str(value))))
        .collect()
}

/// A template's variables the image's init, the loader, or a shell runs or reads code from.
fn init_settings(settings: &Map<String, Value>) -> Map<String, Value> {
    settings
        .iter()
        .filter(|(key, _)| {
            !store_env_allowed(key)
                && !RESERVED_ENV.contains(&key.as_str())
                && !RUN_OPTION_PREFIXES
                    .iter()
                    .any(|prefix| key.starts_with(prefix))
        })
        .map(|(key, value)| (key.clone(), json!(python_str(value))))
        .collect()
}

/// Whether a template holds what only an administrator sets: run options, identity, init
/// variables, or a limit.
#[must_use]
pub fn administrators_only(template: &Map<String, Value>) -> bool {
    let empty = Map::new();
    let settings = template
        .get("settings")
        .and_then(Value::as_object)
        .unwrap_or(&empty);
    !run_option_settings(settings).is_empty()
        || !identity_settings(settings).is_empty()
        || !init_settings(settings).is_empty()
        || !template_limits(template, "").is_empty()
}

/// The settings a template editor who is not an administrator may save: the stored run options,
/// identity, and init variables stay as they are.
///
/// # Errors
///
/// 403 for a changed run option, identity setting, or init variable.
pub fn editor_settings(
    stored: &Map<String, Value>,
    submitted: &Map<String, Value>,
) -> Result<Map<String, Value>, Refused> {
    let kept = run_option_settings(stored);
    if run_option_settings(submitted)
        .iter()
        .any(|(key, value)| kept.get(key) != Some(value))
    {
        return Err(refused(
            403,
            "Only an administrator can change a template's Docker or Kubernetes settings.",
        ));
    }
    let identity = identity_settings(stored);
    if identity_settings(submitted)
        .iter()
        .any(|(key, value)| identity.get(key) != Some(value))
    {
        return Err(refused(
            403,
            "Only an administrator can set a session's user, password, or Selkies tokens in a template.",
        ));
    }
    let init = init_settings(stored);
    let mut changed: Vec<String> = init_settings(submitted)
        .iter()
        .filter(|(key, value)| init.get(*key) != Some(value))
        .map(|(key, _)| key.clone())
        .collect();
    changed.sort();
    if !changed.is_empty() {
        return Err(refused(
            403,
            format!(
                "Only an administrator can set {} in a template: the container runs it as it starts.",
                changed.join(", ")
            ),
        ));
    }
    let mut merged = submitted.clone();
    for part in [kept, identity, init] {
        for (key, value) in part {
            merged.insert(key, value);
        }
    }
    Ok(merged)
}

/// Whether `name` can name a PodTemplate: a DNS subdomain.
fn valid_pod_template_name(name: &str) -> bool {
    name.len() <= 253
        && regex::Regex::new("^[a-z0-9]([-a-z0-9.]*[a-z0-9])?$").is_ok_and(|re| re.is_match(name))
}

/// A template submitted, checked as `POST /api/admin/apps/templates` checks it before it is
/// kept: its name, its PodTemplate and overlay, an editor's settings, and its limits, which a
/// submission that leaves one out keeps as stored.
///
/// # Errors
///
/// 400, 403, and 422 as the route answers them.
pub fn checked_template(
    templates: &Templates,
    mut template: Map<String, Value>,
    given: &[String],
    administrator: bool,
) -> Result<Map<String, Value>, Refused> {
    let name = python_str(&template["name"]);
    if !is_safe_name(&name) {
        return Err(refused(400, "Invalid template name."));
    }
    let setting = |template: &Map<String, Value>, key: &str| {
        template
            .get("settings")
            .and_then(|settings| settings.get(key))
            .filter(|value| crate::users::truthy(Some(value)))
            .map(python_str)
            .unwrap_or_default()
    };
    let pod_template = setting(&template, POD_TEMPLATE_SETTING).trim().to_owned();
    if !pod_template.is_empty() && !valid_pod_template_name(&pod_template) {
        return Err(refused(
            422,
            format!(
                "'{pod_template}' is not a PodTemplate name: lowercase letters, digits, '-' and '.'."
            ),
        ));
    }
    let stored = templates.get(&name);
    if !administrator {
        let empty = Map::new();
        let stored_settings = stored
            .get("settings")
            .and_then(Value::as_object)
            .unwrap_or(&empty);
        let submitted = template["settings"]
            .as_object()
            .cloned()
            .unwrap_or_default();
        template.insert(
            "settings".into(),
            Value::Object(editor_settings(stored_settings, &submitted)?),
        );
    }
    let kept = template_limits(&stored, "");
    for limit in TEMPLATE_LIMITS {
        let held = kept.get(limit).cloned().unwrap_or(Value::Null);
        if !given.iter().any(|field| field == limit) {
            template.insert(limit.into(), held);
        } else if !administrator && !same_number(&template[limit], &held) {
            return Err(refused(
                403,
                "Only an administrator can change a template's session limits.",
            ));
        }
    }
    let overlay = setting(&template, POD_OVERLAY_SETTING);
    if overlay != setting(&stored, POD_OVERLAY_SETTING)
        && let Err(why) = crate::pod_overlays::parse_overlay(&overlay, POD_OVERLAY_SETTING)
    {
        return Err(refused(
            422,
            format!("The Kubernetes pod overlay is refused: {why}"),
        ));
    }
    Ok(template)
}

fn same_number(a: &Value, b: &Value) -> bool {
    match (a.as_f64(), b.as_f64()) {
        (Some(a), Some(b)) => a.partial_cmp(&b) == Some(std::cmp::Ordering::Equal),
        _ => a.is_null() && b.is_null(),
    }
}

#[cfg(test)]
mod tests;
