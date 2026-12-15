// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Browser policies: named sets of browser settings an application's sessions start under, as
//! the Python server's `browser_policies` keeps them.
//!
//! A policy holds a Chromium-family part, the Chromium defaults a user may change, and a
//! Firefox-family part, each a map of the engine's own policy names to values. The names and the
//! shape of their values come from the catalogs under `server/app/browser_policy_catalog`, built
//! into the binary; a name the catalog lacks (a policy only one fork reads, or one newer than the
//! catalog) is kept as it was given. A catalog asked for in a language is the engine's own
//! translation where one is packaged under `browser_policy_catalog/l10n` beside the executable,
//! and the English one otherwise.
//!
//! The policies are one shared record, `browser_policies.yml`, read at start, records that do
//! not validate left out. An installed application names at most one.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, RwLock};

use serde_json::{Map, Value, json};

use crate::collaboration_profiles::casefold;
use crate::config_store::python_str;
use crate::form::{self, Field, Kind};
use crate::persistence;

/// The engines a policy has parts for.
pub const ENGINES: [&str; 2] = ["chromium", "firefox"];
/// Name of the file written into a Chromium policy directory.
pub const CHROMIUM_FILE: &str = "sealskin.json";
/// Where each Chromium-family browser reads policies.
pub const CHROMIUM_DIRECTORIES: [(&str, &str); 6] = [
    (
        "Chromium, ungoogled-chromium, Helium",
        "/etc/chromium/policies",
    ),
    ("Google Chrome", "/etc/opt/chrome/policies"),
    ("Brave", "/etc/brave/policies"),
    ("Microsoft Edge", "/etc/opt/edge/policies"),
    ("Opera", "/etc/opt/opera/policies"),
    ("Vivaldi", "/etc/vivaldi/policies"),
];
/// Where each Firefox-family browser reads its one policies file.
pub const FIREFOX_FILES: [(&str, &str); 7] = [
    ("Firefox", "/etc/firefox/policies/policies.json"),
    ("Firefox ESR", "/etc/firefox-esr/policies/policies.json"),
    ("LibreWolf", "/etc/librewolf/policies/policies.json"),
    (
        "LibreWolf",
        "/usr/share/librewolf/distribution/policies.json",
    ),
    ("Zen", "/etc/zen/policies/policies.json"),
    ("Zen", "/opt/zen/distribution/policies.json"),
    ("Mullvad Browser", "/app/Browser/distribution/policies.json"),
];
/// Languages of the web UI a catalog's translation may be packaged in.
pub const LANGUAGES: [&str; 17] = [
    "ar", "da", "de", "es", "fil", "fr", "hi", "it", "ja", "ko", "nl", "pt", "ru", "th", "tr",
    "vi", "zh",
];
/// Most bytes one engine's part of a policy takes as JSON.
pub const MAX_PART_BYTES: usize = 1024 * 1024;
const MAX_NAME_LENGTH: usize = 128;
const MODEL: &str = "BrowserPolicy";

static CHROMIUM: LazyLock<Value> = LazyLock::new(|| {
    serde_json::from_str(include_str!(
        "../../../server/app/browser_policy_catalog/chromium.json"
    ))
    .unwrap_or(Value::Null)
});
static FIREFOX: LazyLock<Value> = LazyLock::new(|| {
    serde_json::from_str(include_str!(
        "../../../server/app/browser_policy_catalog/firefox.json"
    ))
    .unwrap_or(Value::Null)
});

/// An engine's catalog: its source, its groups, and its policies; none for another engine.
#[must_use]
pub fn catalog(engine: &str) -> Option<&'static Value> {
    match engine {
        "chromium" => Some(&CHROMIUM),
        "firefox" => Some(&FIREFOX),
        _ => None,
    }
}

/// Where translations of the catalogs are packaged: `browser_policy_catalog/l10n` beside the
/// executable.
fn translations() -> Option<PathBuf> {
    let executable = std::env::current_exe().ok()?;
    Some(executable.parent()?.join("browser_policy_catalog/l10n"))
}

/// An engine's catalog with the titles and descriptions the engine publishes in a language, the
/// texts a translation lacks left in English; none for another engine.
#[must_use]
pub fn localized(engine: &str, language: &str) -> Option<Value> {
    let english = catalog(engine)?;
    let code = language
        .replace('_', "-")
        .split('-')
        .next()
        .unwrap_or_default()
        .to_lowercase();
    if !LANGUAGES.contains(&code.as_str()) {
        return Some(english.clone());
    }
    let read = translations()
        .and_then(|folder| std::fs::read(folder.join(format!("{engine}.{code}.json"))).ok())
        .and_then(|data| serde_json::from_slice::<Value>(&data).ok());
    Some(read.map_or_else(
        || english.clone(),
        |translation| localize(english, &translation, &code),
    ))
}

/// A catalog with a translation laid over it.
fn localize(english: &Value, translation: &Value, code: &str) -> Value {
    let mut result = english.clone();
    result["language"] = json!(code);
    let groups = &translation["groups"];
    for group in result["groups"].as_array_mut().into_iter().flatten() {
        if let Some(title) = group["id"].as_str().and_then(|id| groups.get(id)) {
            group["title"] = title.clone();
        }
    }
    let texts = &translation["policies"];
    for policy in result["policies"].as_array_mut().into_iter().flatten() {
        let Some(texts) = policy["name"]
            .as_str()
            .and_then(|name| texts.get(name))
            .filter(|texts| !texts.is_null())
        else {
            continue;
        };
        for key in ["title", "description"] {
            if let Some(text) = texts.get(key) {
                policy[key] = text.clone();
            }
        }
        let labels = texts.get("labels").and_then(Value::as_array);
        let schema = &mut policy["schema"];
        let holder = if schema.get("x-labels").is_some() {
            Some(schema)
        } else {
            schema.get_mut("items")
        };
        if let (Some(labels), Some(holder)) = (labels, holder.and_then(Value::as_object_mut)) {
            let count = holder
                .get("x-labels")
                .and_then(Value::as_array)
                .map_or(0, Vec::len);
            if !labels.is_empty() && labels.len() == count {
                holder.insert("x-labels".into(), Value::Array(labels.clone()));
            }
        }
    }
    result
}

/// Where each engine's files are mounted, with the browsers that read each place.
#[must_use]
pub fn paths() -> Value {
    let chromium: Vec<Value> = CHROMIUM_DIRECTORIES
        .iter()
        .map(|(browser, directory)| {
            json!({ "browser": browser, "path": format!("{directory}/managed/{CHROMIUM_FILE}") })
        })
        .collect();
    let firefox: Vec<Value> = FIREFOX_FILES
        .iter()
        .map(|(browser, path)| json!({ "browser": browser, "path": path }))
        .collect();
    json!({ "chromium": chromium, "firefox": firefox })
}

fn matches_kind(kind: &str, value: &Value) -> bool {
    match kind {
        "boolean" => value.is_boolean(),
        "integer" => value.is_i64() || value.is_u64(),
        "number" => value.is_number(),
        "string" => value.is_string(),
        "array" => value.is_array(),
        "object" => value.is_object(),
        _ => true,
    }
}

fn below(value: &Value, bound: &Value) -> bool {
    matches!((value.as_f64(), bound.as_f64()), (Some(value), Some(bound)) if value < bound)
}

/// Hold a value to a catalog schema: types, choices, bounds, and required properties; a property
/// the schema does not name passes, as a browser newer than the catalog may read it.
///
/// # Errors
///
/// What does not fit, naming its place in the value.
pub fn check_value(schema: &Value, value: &Value, place: &str) -> Result<(), String> {
    let kind = schema
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if !kind.is_empty() && !matches_kind(kind, value) {
        return Err(format!("{place} takes a value of type {kind}."));
    }
    if let Some(choices) = schema
        .get("enum")
        .and_then(Value::as_array)
        .filter(|choices| !choices.is_empty())
        && !choices
            .iter()
            .any(|choice| crate::catalog::python_eq(choice, value))
    {
        let named: Vec<String> = choices.iter().map(python_str).collect();
        return Err(format!("{place} takes one of: {}.", named.join(", ")));
    }
    if matches!(kind, "integer" | "number") {
        if let Some(least) = schema.get("minimum")
            && below(value, least)
        {
            return Err(format!("{place} is at least {}.", python_str(least)));
        }
        if let Some(most) = schema.get("maximum")
            && below(most, value)
        {
            return Err(format!("{place} is at most {}.", python_str(most)));
        }
    }
    if kind == "array"
        && let Some(items) = schema.get("items").filter(|items| items.is_object())
    {
        for (index, item) in value.as_array().into_iter().flatten().enumerate() {
            check_value(items, item, &format!("{place}[{index}]"))?;
        }
    }
    if kind == "object"
        && let Some(value) = value.as_object()
    {
        let properties = schema.get("properties").and_then(Value::as_object);
        for name in schema
            .get("required")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let name = python_str(name);
            if !value.contains_key(&name) {
                return Err(format!("{place} needs '{name}'."));
            }
        }
        for (name, item) in value {
            if let Some(property) = properties.and_then(|properties| properties.get(name)) {
                check_value(property, item, &format!("{place}.{name}"))?;
            }
        }
    }
    Ok(())
}

/// Policies that carry a credential, which the shared record does not hold.
fn refused_names(engine: &str) -> &'static [&'static str] {
    if engine == "chromium" {
        &["CloudManagementEnrollmentToken"]
    } else {
        &[]
    }
}

fn definition(engine: &str, name: &str) -> Option<&'static Value> {
    catalog(engine)?["policies"]
        .as_array()?
        .iter()
        .find(|policy| policy["name"] == name)
}

fn check_part(engine: &str, part: &Map<String, Value>, recommended: bool) -> Result<(), String> {
    for (name, value) in part {
        let length = name.chars().count();
        if length == 0 || length > MAX_NAME_LENGTH {
            return Err("A policy name is a string of 1 to 128 characters.".into());
        }
        if refused_names(engine).contains(&name.as_str()) {
            return Err(format!(
                "{name} carries a credential and is not kept in a browser policy."
            ));
        }
        let Some(definition) = definition(engine, name) else {
            continue;
        };
        if recommended && !crate::users::truthy(definition.get("recommended")) {
            return Err(format!(
                "{name} cannot be a default the user changes; set it as enforced."
            ));
        }
        check_value(&definition["schema"], value, name)?;
    }
    let written = crate::audit::python_dumps(&Value::Object(part.clone()), false);
    if written.chars().count() > MAX_PART_BYTES {
        return Err("The policies of one browser family take at most 1 MiB.".into());
    }
    Ok(())
}

/// Hold a policy to the catalogs.
///
/// # Errors
///
/// A value its policy does not take, a refused policy, a policy both enforced and recommended,
/// or a part over the size limit.
pub fn validate(policy: &Map<String, Value>) -> Result<(), String> {
    let part = |name: &str| {
        policy
            .get(name)
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default()
    };
    let (chromium, recommended, firefox) = (
        part("chromium"),
        part("chromium_recommended"),
        part("firefox"),
    );
    check_part("chromium", &chromium, false)?;
    check_part("chromium", &recommended, true)?;
    check_part("firefox", &firefox, false)?;
    let mut both: Vec<&String> = chromium
        .keys()
        .filter(|name| recommended.contains_key(*name))
        .collect();
    both.sort();
    if !both.is_empty() {
        let both: Vec<&str> = both.iter().map(|name| name.as_str()).collect();
        return Err(format!(
            "{} is set both as enforced and as a default; keep one.",
            both.join(", ")
        ));
    }
    Ok(())
}

/// The fields of the Python server's `BrowserPolicy`, in its order.
#[must_use]
pub fn fields() -> Vec<Field> {
    vec![
        Field::required("id", Kind::Text).matching(r"^[A-Za-z0-9_-]{1,64}$"),
        Field::required("name", Kind::Text).length(1, 80),
        Field::with_default("chromium", Kind::Dict, json!({})),
        Field::with_default("chromium_recommended", Kind::Dict, json!({})),
        Field::with_default("firefox", Kind::Dict, json!({})),
    ]
}

/// A policy as the model takes it, or pydantic's account of why not.
///
/// # Errors
///
/// A field the model refuses.
pub fn model(body: &Map<String, Value>) -> Result<Map<String, Value>, String> {
    form::validate(MODEL, &fields(), body)
}

/// Why a policy was not kept or removed.
#[derive(Debug)]
pub enum Refused {
    /// The catalogs refuse it, another policy has its name, or applications name it.
    Invalid(String),
    /// No policy has the id.
    Missing,
    /// The record could not be written; nothing changed.
    Failed(io::Error),
}

/// The policies kept, by id, in the record's order.
#[derive(Debug)]
pub struct Policies {
    path: PathBuf,
    files: PathBuf,
    kept: RwLock<Map<String, Value>>,
}

impl Policies {
    /// The record at `path`, each entry that validates; the folders under `files` of policies it
    /// does not hold are removed.
    #[must_use]
    pub fn load(path: &Path, files: &Path) -> Self {
        let records = persistence::read_yaml(path).unwrap_or_else(|error| {
            log::warn!("Could not read {}: {error}", path.display());
            Value::Null
        });
        let mut kept = Map::new();
        for record in records.as_array().into_iter().flatten() {
            match record
                .as_object()
                .ok_or_else(|| "not a mapping".to_owned())
                .and_then(model)
            {
                Ok(policy) => {
                    let id = policy["id"].as_str().unwrap_or_default().to_owned();
                    kept.insert(id, Value::Object(policy));
                }
                Err(why) => {
                    log::warn!("Skipping a browser policy record that does not validate: {why}");
                }
            }
        }
        let folders = std::fs::read_dir(files).into_iter().flatten().flatten();
        for folder in folders {
            let name = folder.file_name().to_string_lossy().into_owned();
            if !kept.contains_key(&name) {
                forget_files(files, &name);
            }
        }
        Self {
            path: path.to_path_buf(),
            files: files.to_path_buf(),
            kept: RwLock::new(kept),
        }
    }

    fn read(&self) -> std::sync::RwLockReadGuard<'_, Map<String, Value>> {
        self.kept
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn write(&self) -> std::sync::RwLockWriteGuard<'_, Map<String, Value>> {
        self.kept
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Every policy, in the record's order.
    #[must_use]
    pub fn all(&self) -> Vec<Map<String, Value>> {
        self.read()
            .values()
            .filter_map(|policy| policy.as_object().cloned())
            .collect()
    }

    /// Whether a policy of the id is kept.
    #[must_use]
    pub fn contains(&self, policy_id: &str) -> bool {
        self.read().contains_key(policy_id)
    }

    /// The `id` and `name` of every policy, sorted by name in any case, as an application picks
    /// one.
    #[must_use]
    pub fn names(&self) -> Vec<Value> {
        let mut names: Vec<(String, Value)> = self
            .read()
            .values()
            .map(|policy| {
                let name = policy["name"].as_str().unwrap_or_default();
                (
                    name.to_lowercase(),
                    json!({ "id": policy["id"], "name": name }),
                )
            })
            .collect();
        names.sort_by(|a, b| a.0.cmp(&b.0));
        names.into_iter().map(|(_, named)| named).collect()
    }

    fn save(&self, kept: &Map<String, Value>) -> io::Result<()> {
        let records: Vec<Value> = kept.values().cloned().collect();
        persistence::write_yaml(&self.path, &Value::Array(records))
    }

    /// Keep a policy, new or changed.
    ///
    /// # Errors
    ///
    /// The catalogs refuse it, another policy has its name, or the record could not be written.
    pub fn put(&self, policy: Map<String, Value>) -> Result<Map<String, Value>, Refused> {
        validate(&policy).map_err(Refused::Invalid)?;
        let id = policy["id"].as_str().unwrap_or_default().to_owned();
        let name = policy["name"].as_str().unwrap_or_default().to_owned();
        let mut kept = self.write();
        let taken = kept.iter().any(|(other, record)| {
            *other != id && casefold(record["name"].as_str().unwrap_or_default()) == casefold(&name)
        });
        if taken {
            return Err(Refused::Invalid(format!(
                "Another browser policy is named '{name}'."
            )));
        }
        let mut changed = kept.clone();
        changed.insert(id, Value::Object(policy.clone()));
        self.save(&changed).map_err(Refused::Failed)?;
        *kept = changed;
        Ok(policy)
    }

    /// Remove a policy no application names.
    ///
    /// # Errors
    ///
    /// No such policy, applications name it, or the record could not be written.
    pub fn delete(&self, policy_id: &str, holders: &[String]) -> Result<(), Refused> {
        let mut kept = self.write();
        if !kept.contains_key(policy_id) {
            return Err(Refused::Missing);
        }
        if !holders.is_empty() {
            return Err(Refused::Invalid(format!(
                "{} use this browser policy. Assign them another first.",
                holders.join(", ")
            )));
        }
        let mut left = kept.clone();
        left.shift_remove(policy_id);
        self.save(&left).map_err(Refused::Failed)?;
        *kept = left;
        forget_files(&self.files, policy_id);
        Ok(())
    }
}

/// Remove this node's files of a policy; a running session keeps the ones it mounted.
fn forget_files(files: &Path, policy_id: &str) {
    let name = Path::new(policy_id).file_name().unwrap_or_default();
    if let Some(folder) = crate::fsutil::safe_join(files, &[&name.to_string_lossy()])
        && let Err(error) = std::fs::remove_dir_all(&folder)
        && error.kind() != io::ErrorKind::NotFound
    {
        log::debug!("Could not remove {}: {error}", folder.display());
    }
}

/// The names of the installed applications that name a policy, sorted.
pub fn used_by<'a>(
    apps: impl Iterator<Item = &'a Map<String, Value>>,
    policy_id: &str,
) -> Vec<String> {
    let mut names: Vec<String> = apps
        .filter(|app| app.get("browser_policy").and_then(Value::as_str) == Some(policy_id))
        .map(|app| python_str(app.get("name").unwrap_or(&Value::Null)))
        .collect();
    names.sort();
    names
}

#[cfg(test)]
mod tests {
    use super::*;

    fn policy(parts: &Value) -> Map<String, Value> {
        let mut body = parts.as_object().cloned().unwrap_or_default();
        body.insert("id".into(), json!("p1"));
        body.insert("name".into(), json!("Kiosk"));
        model(&body).expect("a policy")
    }

    #[test]
    fn the_catalogs_hold_every_policy_in_the_shape_the_editor_draws() {
        fn walk(schema: &Value) {
            assert!(schema.is_object());
            let kind = schema.get("type").and_then(Value::as_str);
            assert!(matches!(
                kind,
                None | Some("boolean" | "integer" | "number" | "string" | "array" | "object")
            ));
            if let Some(labels) = schema.get("x-labels") {
                assert_eq!(
                    labels.as_array().map(Vec::len),
                    schema["enum"].as_array().map(Vec::len)
                );
            }
            for sub in schema
                .get("properties")
                .and_then(Value::as_object)
                .into_iter()
                .flat_map(|properties| properties.values())
            {
                walk(sub);
            }
            if let Some(items) = schema.get("items") {
                walk(items);
            }
        }
        for engine in ENGINES {
            let catalog = catalog(engine).expect("a catalog");
            assert!(crate::users::truthy(catalog.get("revision")));
            let groups: Vec<&Value> = catalog["groups"]
                .as_array()
                .expect("groups")
                .iter()
                .map(|group| &group["id"])
                .collect();
            let policies = catalog["policies"].as_array().expect("policies");
            assert!(!policies.is_empty());
            let mut names: Vec<&str> = policies
                .iter()
                .map(|policy| policy["name"].as_str().expect("a name"))
                .collect();
            names.sort_unstable();
            names.dedup();
            assert_eq!(names.len(), policies.len());
            for policy in policies {
                assert!(groups.contains(&&policy["group"]));
                assert!(crate::users::truthy(policy.get("title")));
                walk(&policy["schema"]);
            }
            let mut common: Vec<i64> = policies
                .iter()
                .filter_map(|policy| policy.get("common").and_then(Value::as_i64))
                .collect();
            common.sort_unstable();
            assert_eq!(
                common,
                (1..=i64::try_from(common.len()).expect("few")).collect::<Vec<_>>()
            );
        }
        assert!(catalog("../chromium").is_none());
    }

    #[test]
    fn a_policy_is_held_to_the_catalog_and_an_unknown_name_is_kept() {
        validate(&policy(&json!({
            "chromium": {
                "HomepageLocation": "https://example.org",
                "URLBlocklist": ["*"],
                "EdgeOnlyPolicy": {"a": 1},
            },
            "chromium_recommended": {"ShowHomeButton": true},
            "firefox": {
                "Homepage": {"URL": "https://example.org", "StartPage": "homepage"},
                "DisableAppUpdate": true,
            },
        })))
        .expect("taken");
        for parts in [
            json!({"chromium": {"HomepageLocation": 3}}),
            json!({"chromium": {"URLBlocklist": ["*", 4]}}),
            json!({"chromium": {"IncognitoModeAvailability": 9}}),
            json!({"chromium": {"CloudManagementEnrollmentToken": "secret"}}),
            json!({"chromium": {"ShowHomeButton": true}, "chromium_recommended": {"ShowHomeButton": false}}),
            json!({"chromium_recommended": {"URLBlocklist": ["*"]}}),
            json!({"firefox": {"Homepage": {"StartPage": "everywhere"}}}),
            json!({"firefox": {"DisableAppUpdate": "yes"}}),
        ] {
            assert!(validate(&policy(&parts)).is_err(), "{parts}");
        }
    }

    #[test]
    fn a_refusal_names_the_place_and_words_the_bound_as_python_does() {
        let check = |schema: Value, value: Value| check_value(&schema, &value, "P").err();
        assert_eq!(
            check(json!({"type": "integer", "enum": [0, 1, 2]}), json!(true)),
            Some("P takes a value of type integer.".into())
        );
        assert_eq!(check(json!({"enum": [0, 1, 2]}), json!(true)), None);
        assert_eq!(
            check(json!({"enum": [true, "x", 1.5]}), json!(2)),
            Some("P takes one of: True, x, 1.5.".into())
        );
        assert_eq!(
            check(json!({"type": "number", "minimum": 1.0}), json!(0)),
            Some("P is at least 1.0.".into())
        );
        assert_eq!(
            check(
                json!({"type": "object", "properties": {"a": {"type": "array", "items": {"type": "string"}}}}),
                json!({"a": ["x", 1]})
            ),
            Some("P.a[1] takes a value of type string.".into())
        );
        assert_eq!(
            check(json!({"type": "object", "required": ["b"]}), json!({})),
            Some("P needs 'b'.".into())
        );
    }

    #[test]
    fn a_translation_replaces_the_texts_it_has_and_labels_of_the_same_count() {
        let english = json!({
            "groups": [{"id": "g", "title": "Group"}],
            "policies": [
                {"name": "A", "title": "A", "description": "a", "schema": {"enum": [0, 1], "x-labels": ["no", "yes"]}},
                {"name": "B", "title": "B", "description": "b", "schema": {"type": "array", "items": {"enum": [0], "x-labels": ["x"]}}},
                {"name": "C", "title": "C", "description": "c", "schema": {}},
            ],
        });
        let translation = json!({
            "groups": {"g": "Gruppe"},
            "policies": {
                "A": {"title": "A!", "labels": ["nein", "ja"]},
                "B": {"description": "b!", "labels": ["x", "y"]},
            },
        });
        let laid = localize(&english, &translation, "de");
        assert_eq!(laid["language"], "de");
        assert_eq!(laid["groups"][0]["title"], "Gruppe");
        assert_eq!(laid["policies"][0]["title"], "A!");
        assert_eq!(laid["policies"][0]["description"], "a");
        assert_eq!(
            laid["policies"][0]["schema"]["x-labels"],
            json!(["nein", "ja"])
        );
        assert_eq!(laid["policies"][1]["description"], "b!");
        assert_eq!(
            laid["policies"][1]["schema"]["items"]["x-labels"],
            json!(["x"])
        );
        assert_eq!(laid["policies"][2], english["policies"][2]);
        assert_eq!(localized("chromium", "xx"), catalog("chromium").cloned());
        assert!(localized("safari", "").is_none());
    }
}
