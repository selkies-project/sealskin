// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The Bakery's recipes and files, as the Python server's `bakery` keeps them.
//!
//! A recipe belongs to one installed application and is the shared record
//! `bakery_path/recipes.yml`, written with each recipe's defaults left out; the files it copies
//! into the image are the shared objects `bakery_path/files/<sha256>`, named by their content.
//! What a node built and why a build failed are its own, under `node_state_path/bakery`: the
//! state of each recipe's image (`<app id>.yml`) and the output of its last build
//! (`<app id>.log`).

use std::io;
use std::path::{Path, PathBuf};
use std::sync::{RwLock, RwLockReadGuard, RwLockWriteGuard};

use regex::Regex;
use serde_json::{Map, Value, json};

use crate::form::{self, Field, Kind};
use crate::persistence;

/// The record of the recipes, in `bakery_path`.
pub const RECIPES_NAME: &str = "recipes.yml";
/// The folder of the recipes' files, in `bakery_path`.
pub const FILES_DIR: &str = "files";
/// The largest recipe file.
pub const MAX_FILE_BYTES: u64 = 64 * 1024 * 1024;
const MAX_FILES: usize = 64;
const MAX_DOCKERFILE_BYTES: usize = 256 * 1024;

/// The distribution families a step renders for, with the package manager of each.
pub const FAMILIES: [(&str, &str); 4] = [
    ("alpine", "apk"),
    ("arch", "pacman"),
    ("debian", "apt"),
    ("fedora", "dnf"),
];

const STEP_KINDS: &str = "^(packages|app|ppa|download|desktop|files|fonts|certificates|env|proxy|docker|devkit|launch|startup|run|raw)$";

fn file_name_pattern() -> &'static Regex {
    static NAME: std::sync::LazyLock<Regex> = std::sync::LazyLock::new(|| {
        #[expect(clippy::expect_used, reason = "a literal pattern")]
        Regex::new(r"^[^/\\\x00-\x1f]{1,128}$").expect("a pattern")
    });
    &NAME
}

fn is_sha256(text: &str) -> bool {
    text.len() == 64
        && text
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

/// A recipe that cannot be kept, rendered, or built as it stands, in the Python server's words.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecipeError(pub String);

/// What a step's `options` take: a switch, text, or a list of text, as pydantic's union of them
/// takes a value in lax mode.
fn options(value: Value) -> Result<Value, String> {
    let Value::Object(options) = value else {
        return Err("Input should be a valid dictionary".into());
    };
    if options.len() > 32 {
        return Err("Dictionary should have at most 32 items after validation".into());
    }
    let mut taken = Map::new();
    for (name, value) in options {
        let value = match value {
            Value::Bool(_) | Value::String(_) => value,
            Value::Number(number) if number.as_f64() == Some(1.0) => json!(true),
            Value::Number(number) if number.as_f64() == Some(0.0) => json!(false),
            Value::Array(items) if items.iter().all(Value::is_string) => Value::Array(items),
            _ => {
                return Err(format!(
                    "{name}\n  Input should be a valid boolean, string, or list"
                ));
            }
        };
        taken.insert(name, value);
    }
    Ok(Value::Object(taken))
}

fn env_fields() -> Vec<Field> {
    vec![
        Field::required("name", Kind::Text),
        Field::with_default("value", Kind::Text, json!("")),
    ]
}

fn file_fields() -> Vec<Field> {
    vec![
        Field::required("name", Kind::Text),
        Field::required("hash", Kind::Text),
        Field::with_default("size", Kind::Int, json!(0)),
    ]
}

/// The fields of the Python server's `BakeStep`, in its order; `id` is filled where the body
/// leaves it out.
fn step_fields() -> Vec<Field> {
    vec![
        Field::with_default("id", Kind::Text, Value::Null),
        Field::required("kind", Kind::Text).matching(STEP_KINDS),
        Field::with_default("note", Kind::Text, json!("")).length(0, 120),
        Field::with_default("enabled", Kind::Bool, json!(true)),
        Field::with_default("packages", Kind::Texts, json!([])),
        Field::with_default("files", Kind::Texts, json!([])),
        Field::with_default("dest", Kind::Text, json!("")),
        Field::with_default("executable", Kind::Bool, json!(false)),
        Field::with_default("extract", Kind::Bool, json!(false)),
        Field::with_default("url", Kind::Text, json!("")),
        Field::with_default("sha256", Kind::Text, json!("")),
        Field::with_default("action", Kind::Text, json!("save"))
            .matching("^(save|extract|install|appimage)$"),
        Field::with_default("env", Kind::Models(env_fields), json!([])),
        Field::with_default("script", Kind::Text, json!("")),
        Field::with_default("text", Kind::Text, json!("")),
        Field::with_default("options", Kind::Dict, json!({})).checked(options),
    ]
}

/// The fields of the Python server's `BakeRecipe`, in its order.
fn recipe_fields() -> Vec<Field> {
    vec![
        Field::required("app_id", Kind::Text),
        Field::with_default("mode", Kind::Text, json!("guided")).matching("^(guided|dockerfile)$"),
        Field::with_default("family", Kind::Text, json!("")),
        Field::with_default("steps", Kind::Models(step_fields), json!([])).length(0, 200),
        Field::with_default("dockerfile", Kind::Text, json!("")),
        Field::with_default("files", Kind::Models(file_fields), json!([])),
        Field::with_default("enabled", Kind::Bool, json!(true)),
        Field::with_default("revision", Kind::Int, json!(0)),
    ]
}

/// A recipe as the model takes it, each step without an id given a new one.
///
/// # Errors
///
/// pydantic's account of what the model refuses.
pub fn recipe(body: &Map<String, Value>) -> Result<Map<String, Value>, String> {
    let mut taken = form::validate("BakeRecipe", &recipe_fields(), body)?;
    if let Some(Value::Array(steps)) = taken.get_mut("steps") {
        for step in steps.iter_mut().filter_map(Value::as_object_mut) {
            if step.get("id").is_none_or(Value::is_null) {
                step.insert(
                    "id".into(),
                    json!(&crate::catalog::uuid4().replace('-', "")[..8]),
                );
            }
        }
    }
    Ok(taken)
}

/// How a nested model is written without its defaults.
type Trim = fn(&Map<String, Value>) -> Value;

/// A recipe as `model_dump(exclude_defaults=True)` writes it, its id first.
fn without_defaults(recipe: &Map<String, Value>) -> Value {
    fn trimmed(
        record: &Map<String, Value>,
        fields: &[Field],
        nested: &[(&str, Trim)],
    ) -> Map<String, Value> {
        let mut kept = Map::new();
        for field in fields {
            let Some(value) = record.get(field.name) else {
                continue;
            };
            if field.default.as_ref() == Some(value) && field.name != "id" {
                continue;
            }
            let value = match (nested.iter().find(|(name, _)| *name == field.name), value) {
                (Some((_, trim)), Value::Array(items)) => Value::Array(
                    items
                        .iter()
                        .map(|item| item.as_object().map_or_else(|| item.clone(), trim))
                        .collect(),
                ),
                _ => value.clone(),
            };
            kept.insert(field.name.into(), value);
        }
        kept
    }
    fn env(item: &Map<String, Value>) -> Value {
        Value::Object(trimmed(item, &env_fields(), &[]))
    }
    fn file(item: &Map<String, Value>) -> Value {
        Value::Object(trimmed(item, &file_fields(), &[]))
    }
    fn step(item: &Map<String, Value>) -> Value {
        Value::Object(trimmed(item, &step_fields(), &[("env", env)]))
    }
    Value::Object(trimmed(
        recipe,
        &recipe_fields(),
        &[("steps", step), ("files", file)],
    ))
}

/// The recipes kept, by application id, and where the Bakery keeps its records and state.
#[derive(Debug)]
pub struct Recipes {
    directory: PathBuf,
    node_state: PathBuf,
    kept: RwLock<Map<String, Value>>,
}

impl Recipes {
    /// The recipes of `bakery_path`, each that validates.
    #[must_use]
    pub fn load(directory: &Path, node_state: &Path) -> Self {
        let document =
            persistence::read_yaml(&directory.join(RECIPES_NAME)).unwrap_or_else(|error| {
                log::warn!("Could not read the Bakery recipes: {error}");
                Value::Null
            });
        let mut kept = Map::new();
        for item in document
            .get("recipes")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let Some(item) = item.as_object() else {
                log::warn!("Skipping a Bakery recipe that does not validate: not a mapping");
                continue;
            };
            match recipe(item) {
                Ok(taken) => {
                    let id = taken["app_id"].as_str().unwrap_or_default().to_owned();
                    kept.insert(id, Value::Object(taken));
                }
                Err(why) => log::warn!("Skipping a Bakery recipe that does not validate: {why}"),
            }
        }
        Self {
            directory: directory.to_path_buf(),
            node_state: node_state.to_path_buf(),
            kept: RwLock::new(kept),
        }
    }

    /// The recipes, by application id.
    pub fn read(&self) -> RwLockReadGuard<'_, Map<String, Value>> {
        self.kept
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// The recipes, to change and then [`Recipes::save`].
    pub fn write(&self) -> RwLockWriteGuard<'_, Map<String, Value>> {
        self.kept
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// The recipe of an application.
    #[must_use]
    pub fn get(&self, app_id: &str) -> Option<Map<String, Value>> {
        self.read().get(app_id).and_then(Value::as_object).cloned()
    }

    /// The ids of the applications with a recipe.
    #[must_use]
    pub fn ids(&self) -> Vec<String> {
        self.read().keys().cloned().collect()
    }

    /// Write the recipes to the shared record.
    ///
    /// # Errors
    ///
    /// The record could not be written.
    pub fn save(&self, kept: &Map<String, Value>) -> io::Result<()> {
        let recipes: Vec<Value> = kept
            .values()
            .filter_map(Value::as_object)
            .map(without_defaults)
            .collect();
        persistence::write_yaml(
            &self.directory.join(RECIPES_NAME),
            &json!({ "recipes": recipes }),
        )
    }

    /// Drop the recipe of an application that is being removed, if it has one.
    ///
    /// # Errors
    ///
    /// The record could not be written.
    pub fn forget(&self, app_id: &str) -> io::Result<()> {
        let mut kept = self.write();
        if kept.shift_remove(app_id).is_some() {
            self.save(&kept)?;
        }
        Ok(())
    }

    /// The recipe an application's sessions run the image of: its own, else that of the
    /// application a meta-app was made from while both run the same image.
    #[must_use]
    pub fn recipe_for(
        &self,
        installed: &Map<String, Value>,
        base: Option<&Map<String, Value>>,
    ) -> Option<Map<String, Value>> {
        if let Some(own) = self.get(
            installed
                .get("id")
                .and_then(Value::as_str)
                .unwrap_or_default(),
        ) {
            return Some(own);
        }
        let base = base?;
        let image = |app: &Map<String, Value>| {
            app.get("provider_config")
                .and_then(|config| config.get("image"))
                .cloned()
        };
        (image(base) == image(installed))
            .then(|| self.get(base.get("id").and_then(Value::as_str).unwrap_or_default()))
            .flatten()
    }

    fn file_path(&self, digest: &str) -> Result<PathBuf, RecipeError> {
        if !is_sha256(digest) {
            return Err(RecipeError("A recipe file is named by its SHA-256.".into()));
        }
        Ok(self.directory.join(FILES_DIR).join(digest))
    }

    fn state_path(&self, name: &str) -> Option<PathBuf> {
        crate::fsutil::safe_join(&self.node_state, &["bakery", name])
    }

    /// Check what a recipe names before it is kept.
    ///
    /// # Errors
    ///
    /// An application not installed, an unknown family, a file never uploaded, or text too long.
    pub fn validate(
        &self,
        recipe: &Map<String, Value>,
        installed: bool,
    ) -> Result<(), RecipeError> {
        let text = |name: &str| recipe.get(name).and_then(Value::as_str).unwrap_or_default();
        if !installed {
            return Err(RecipeError(
                "The recipe's application is not installed.".into(),
            ));
        }
        let family = text("family");
        if !family.is_empty() && !FAMILIES.iter().any(|(known, _)| *known == family) {
            let names: Vec<&str> = FAMILIES.iter().map(|(name, _)| *name).collect();
            return Err(RecipeError(format!(
                "'{family}' is not a distribution family: {}.",
                names.join(", ")
            )));
        }
        if text("dockerfile").len() > MAX_DOCKERFILE_BYTES {
            return Err(RecipeError("The Dockerfile is too long.".into()));
        }
        let files = recipe
            .get("files")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        if files.len() > MAX_FILES {
            return Err(RecipeError(format!(
                "A recipe holds at most {MAX_FILES} files."
            )));
        }
        let mut names: Vec<&str> = Vec::new();
        for item in &files {
            let name = item["name"].as_str().unwrap_or_default();
            if !file_name_pattern().is_match(name)
                || name == "."
                || name == ".."
                || names.contains(&name)
            {
                return Err(RecipeError(format!(
                    "'{name}' is not a file name, or is there twice."
                )));
            }
            names.push(name);
            let path = self.file_path(item["hash"].as_str().unwrap_or_default())?;
            if !persistence::exists(&path) {
                return Err(RecipeError(format!(
                    "The file '{name}' is not on the server; upload it again."
                )));
            }
        }
        Ok(())
    }

    /// Keep an uploaded file for recipes to copy into their images: its `name`, `hash`, and
    /// `size`.
    ///
    /// # Errors
    ///
    /// A name no build context can hold, a file too large, or one that could not be written.
    pub fn save_file(&self, name: &str, data: &[u8]) -> Result<Value, RecipeError> {
        let name =
            crate::fsutil::basename(name.trim_matches(|ch: char| {
                ch.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&ch)
            }));
        if !file_name_pattern().is_match(name) || name == "." || name == ".." {
            return Err(RecipeError(
                "A file's name is at most 128 characters, with no slash.".into(),
            ));
        }
        if data.len() as u64 > MAX_FILE_BYTES {
            return Err(RecipeError(format!(
                "A recipe file is at most {} MiB; download larger ones in a step.",
                MAX_FILE_BYTES / (1024 * 1024)
            )));
        }
        let digest: String = aws_lc_rs::digest::digest(&aws_lc_rs::digest::SHA256, data)
            .as_ref()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        let path = self.file_path(&digest)?;
        if !persistence::exists(&path) {
            persistence::write_bytes(&path, data)
                .map_err(|error| RecipeError(error.to_string()))?;
        }
        Ok(json!({ "name": name, "hash": digest, "size": data.len() }))
    }

    /// This node's state of a recipe's image.
    #[must_use]
    pub fn status_of(&self, app_id: &str) -> Map<String, Value> {
        let stored = self
            .state_path(&format!("{app_id}.yml"))
            .and_then(|path| persistence::read_yaml(&path).ok())
            .and_then(|stored| stored.as_object().cloned())
            .unwrap_or_default();
        let Value::Object(mut status) = json!({ "state": "pending", "image": "", "key": "", "base": "", "built_at": 0.0, "error": "" })
        else {
            unreachable!("an object literal")
        };
        status.extend(stored);
        if status["state"] == "building" {
            let built = status["image"]
                .as_str()
                .is_some_and(|image| !image.is_empty());
            status.insert(
                "state".into(),
                json!(if built { "ready" } else { "pending" }),
            );
        }
        status
    }

    /// Write this node's state of a recipe's image.
    pub fn keep_status(&self, app_id: &str, status: &Map<String, Value>) {
        let written = self
            .state_path(&format!("{app_id}.yml"))
            .ok_or_else(|| io::Error::other("not a file of the Bakery's state"))
            .and_then(|path| persistence::write_yaml(&path, &Value::Object(status.clone())));
        if let Err(error) = written {
            log::warn!("Could not keep the Bakery state of '{app_id}': {error}");
        }
    }

    /// Write the output of a saved recipe's build where the next start finds it.
    pub fn keep_log(&self, app_id: &str, lines: &[String]) {
        use std::os::unix::fs::DirBuilderExt as _;
        let written = self
            .state_path(&format!("{app_id}.log"))
            .ok_or_else(|| io::Error::other("not a file of the Bakery's state"))
            .and_then(|path| {
                if let Some(parent) = path.parent() {
                    std::fs::DirBuilder::new()
                        .recursive(true)
                        .mode(0o700)
                        .create(parent)?;
                }
                std::fs::write(&path, format!("{}\n", lines.join("\n")))
            });
        if let Err(error) = written {
            log::warn!("Could not keep the build log of '{app_id}': {error}");
        }
    }

    /// The bytes of a stored recipe file, none where the store has no such file.
    #[must_use]
    pub fn read_file(&self, digest: &str) -> Option<Vec<u8>> {
        std::fs::read(self.file_path(digest).ok()?).ok()
    }

    /// The names (hashes) of the files in the store.
    #[must_use]
    pub fn stored_files(&self) -> Vec<String> {
        persistence::list_names(&self.directory.join(FILES_DIR))
            .into_iter()
            .filter(|name| is_sha256(name))
            .collect()
    }

    /// Remove a stored file.
    pub fn remove_file(&self, digest: &str) {
        if let Ok(path) = self.file_path(digest)
            && let Err(error) = std::fs::remove_file(path)
            && error.kind() != io::ErrorKind::NotFound
        {
            log::warn!("Could not remove the Bakery file {digest}: {error}");
        }
    }

    /// Remove this node's state and last build output of the applications that have no recipe.
    pub fn forget_states_except(&self, kept: &[String]) {
        let Some(folder) = self.state_path("") else {
            return;
        };
        for name in persistence::list_names(&folder) {
            let stem = name
                .strip_suffix(".yml")
                .or_else(|| name.strip_suffix(".log"));
            if let Some(stem) = stem
                && !kept.iter().any(|kept| kept == stem)
            {
                let _ = std::fs::remove_file(folder.join(&name));
            }
        }
    }

    /// The output of the last build of a saved recipe on this node.
    #[must_use]
    pub fn last_log(&self, app_id: &str) -> Vec<String> {
        self.state_path(&format!("{app_id}.log"))
            .and_then(|path| std::fs::read_to_string(path).ok())
            .map(|text| {
                crate::widgets::documents::split_lines(&text)
                    .into_iter()
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default()
    }
}

/// A recipe as the editor takes it, with its application's name, logo, and image, and this node's
/// state of its image.
#[must_use]
pub fn view(
    recipe: &Map<String, Value>,
    app: Option<&Map<String, Value>>,
    status: &Map<String, Value>,
) -> Value {
    let mut shown = recipe.clone();
    let of_app = |pick: fn(&Map<String, Value>) -> Value| app.map_or_else(|| json!(""), pick);
    shown.insert(
        "app_name".into(),
        of_app(|app| app.get("name").cloned().unwrap_or(json!(""))),
    );
    shown.insert(
        "app_logo".into(),
        of_app(|app| app.get("logo").cloned().unwrap_or(json!(""))),
    );
    shown.insert(
        "image".into(),
        of_app(|app| {
            app["provider_config"]
                .get("image")
                .cloned()
                .unwrap_or(json!(""))
        }),
    );
    let float = |value: &Value| {
        value
            .as_f64()
            .and_then(serde_json::Number::from_f64)
            .map_or_else(|| value.clone(), Value::Number)
    };
    shown.insert(
        "status".into(),
        json!({
            "state": status["state"],
            "image": status["image"],
            "built_at": float(&status["built_at"]),
            "error": status["error"],
            "build": "",
        }),
    );
    Value::Object(shown)
}

/// The families as the editor lists them, with the package manager of each.
#[must_use]
pub fn families() -> Value {
    Value::Object(
        FAMILIES
            .iter()
            .map(|(family, manager)| ((*family).to_owned(), json!(manager)))
            .collect(),
    )
}

pub mod builds;
pub mod kits;
pub mod packages;
pub mod render;

impl Recipes {
    /// Read the recipes again, as another node or an administrator left them.
    pub fn reload(&self) {
        let fresh = Self::load(&self.directory, &self.node_state);
        *self
            .kept
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = fresh
            .kept
            .into_inner()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
    }
}

#[cfg(test)]
mod tests;
