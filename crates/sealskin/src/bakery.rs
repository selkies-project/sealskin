// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The Bakery's recipes and files, as the Python server's `bakery` keeps them.
//!
//! The recipes, each with its last `bakery_recipe_versions` versions, and what each baked
//! application was baked from (a copy of one version) are the shared record
//! `bakery_path/library.yml`, written with their defaults left out; the files they copy into the
//! image are the shared objects `bakery_path/files/<sha256>`, named by their content.
//!
//! `bakery_path/recipes.yml` holds what a node of a release before recipes had versions reads
//! and writes: one recipe per baked application, the version it was baked from. Every save writes
//! it after `library.yml`, which names the SHA-256 of the copy it goes with (`mirror`) and of the
//! one it replaces (`replaces`); a read that finds either there reads no change (the second is a
//! save between its two writes), and one that finds other content takes what an older node changed
//! there into the library ([`take_older`]). An older node rewrites only that file, so it never
//! overwrites the versions.
//! Without `library.yml`, `recipes.yml` is the whole record.
//! What a node built and why a build failed are its own, under `node_state_path/bakery`: the
//! state of each recipe's image (`<app id>.yml`) and the output of its last build
//! (`<app id>.log`).

use std::io;
use std::path::{Path, PathBuf};
use std::sync::{RwLock, RwLockReadGuard, RwLockWriteGuard};

use regex::Regex;
use serde_json::{Map, Value, json};

use crate::form::{self, Fault, Field, Kind};
use crate::persistence;

/// The record of the baked applications in the form older nodes read and write, in
/// `bakery_path`.
pub const RECIPES_NAME: &str = "recipes.yml";
/// The record of the recipes and their versions and of the baked applications, in `bakery_path`.
pub const LIBRARY_NAME: &str = "library.yml";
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

const STEP_KINDS: &[&str] = &[
    "packages",
    "app",
    "ppa",
    "download",
    "desktop",
    "files",
    "fonts",
    "certificates",
    "env",
    "proxy",
    "docker",
    "devkit",
    "launch",
    "startup",
    "run",
    "raw",
];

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
fn options(value: Value) -> Result<Value, Fault> {
    let Value::Object(options) = value else {
        return Err(Fault::new(
            "dict_type",
            "Input should be a valid dictionary",
            None,
        ));
    };
    if options.len() > 32 {
        let count = options.len();
        return Err(Fault::new(
            "too_long",
            &format!("Dictionary should have at most 32 items after validation, not {count}"),
            Some(json!({ "field_type": "Dictionary", "max_length": 32, "actual_length": count })),
        ));
    }
    let mut taken = Map::new();
    for (name, value) in options {
        let value = match value {
            Value::Bool(_) | Value::String(_) => value,
            Value::Number(number) if number.as_f64() == Some(1.0) => json!(true),
            Value::Number(number) if number.as_f64() == Some(0.0) => json!(false),
            Value::Array(items) if items.iter().all(Value::is_string) => Value::Array(items),
            _ => {
                return Err(Fault::new(
                    "bool_type",
                    &format!("{name}: Input should be a valid boolean, string, or list"),
                    None,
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
        Field::required("kind", Kind::Text).one_of(STEP_KINDS),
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
            .one_of(&["save", "extract", "install", "appimage"]),
        Field::with_default("env", Kind::Models("BakeEnv", env_fields), json!([])),
        Field::with_default("script", Kind::Text, json!("")),
        Field::with_default("text", Kind::Text, json!("")),
        Field::with_default("options", Kind::Dict, json!({})).checked(options),
    ]
}

/// The fields of the Python server's `RecipeContent`, in its order: what a recipe builds.
pub const CONTENT: [&str; 5] = ["mode", "family", "steps", "dockerfile", "files"];

fn content_fields() -> Vec<Field> {
    vec![
        Field::with_default("mode", Kind::Text, json!("guided")).one_of(&["guided", "dockerfile"]),
        Field::with_default("family", Kind::Text, json!("")),
        Field::with_default("steps", Kind::Models("BakeStep", step_fields), json!([]))
            .length(0, 200),
        Field::with_default("dockerfile", Kind::Text, json!("")),
        Field::with_default("files", Kind::Models("BakeFile", file_fields), json!([])),
    ]
}

/// The fields of the Python server's `BakeRecipe`, the application's id first as the record
/// writes it.
fn recipe_fields() -> Vec<Field> {
    let mut fields = vec![Field::required("app_id", Kind::Text)];
    fields.extend(content_fields());
    fields.extend([
        Field::with_default("enabled", Kind::Bool, json!(true)),
        Field::with_default("recipe_id", Kind::Text, json!("")),
        Field::with_default("version", Kind::Int, json!(0)),
    ]);
    fields
}

/// The fields of the Python server's `RecipeVersion`, in its order.
fn version_fields() -> Vec<Field> {
    let mut fields = content_fields();
    fields.extend([
        Field::required("version", Kind::Int),
        Field::with_default("saved_at", Kind::Float, json!(0.0)),
    ]);
    fields
}

/// The fields of the Python server's `Recipe`, in its order.
fn book_fields() -> Vec<Field> {
    vec![
        Field::required("id", Kind::Text),
        Field::required("name", Kind::Text),
        Field::required("base_app_id", Kind::Text),
        Field::required("versions", Kind::Models("RecipeVersion", version_fields))
            .length(1, usize::MAX),
    ]
}

/// Give each step without an id a new one, as the model's default does.
fn fill_ids(record: &mut Map<String, Value>) {
    if let Some(Value::Array(steps)) = record.get_mut("steps") {
        for step in steps.iter_mut().filter_map(Value::as_object_mut) {
            if step.get("id").is_none_or(Value::is_null) {
                step.insert(
                    "id".into(),
                    json!(&crate::catalog::random_uuid().replace('-', "")[..8]),
                );
            }
        }
    }
}

/// What an application is baked from as the model takes it, each step without an id given a new
/// one.
///
/// # Errors
///
/// pydantic's account of what the model refuses.
pub fn recipe(body: &Map<String, Value>) -> Result<Map<String, Value>, String> {
    let mut taken = form::validate("BakeRecipe", &recipe_fields(), body)?;
    fill_ids(&mut taken);
    Ok(taken)
}

/// What a recipe builds as the model takes it, each step without an id given a new one.
///
/// # Errors
///
/// pydantic's account of what the model refuses.
pub fn content(body: &Map<String, Value>) -> Result<Map<String, Value>, String> {
    let mut taken = form::validate("RecipeContent", &content_fields(), body)?;
    fill_ids(&mut taken);
    Ok(taken)
}

/// A recipe and its versions as the model takes them, each step without an id given a new one.
fn book(body: &Map<String, Value>) -> Result<Map<String, Value>, String> {
    let mut taken = form::validate("Recipe", &book_fields(), body)?;
    if let Some(Value::Array(versions)) = taken.get_mut("versions") {
        versions
            .iter_mut()
            .filter_map(Value::as_object_mut)
            .for_each(fill_ids);
    }
    Ok(taken)
}

/// How a nested model is written without its defaults.
type Trim = fn(&Map<String, Value>) -> Value;

/// A record as `model_dump(exclude_defaults=True)` writes it, in the order of its fields.
fn without_defaults(record: &Map<String, Value>, fields: &[Field]) -> Value {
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
    fn version(item: &Map<String, Value>) -> Value {
        Value::Object(trimmed(
            item,
            &version_fields(),
            &[("steps", step), ("files", file)],
        ))
    }
    Value::Object(trimmed(
        record,
        fields,
        &[("steps", step), ("files", file), ("versions", version)],
    ))
}

/// The shared record: the recipes, and what each baked application was baked from.
#[derive(Debug, Default)]
pub struct Kept {
    /// The recipes, by id.
    pub recipes: Map<String, Value>,
    /// What each baked application is built from, a copy of a recipe's version, by application id.
    pub bakes: Map<String, Value>,
}

/// The recipes and baked applications kept, and where the Bakery keeps its records and state.
#[derive(Debug)]
pub struct Recipes {
    directory: PathBuf,
    node_state: PathBuf,
    kept: RwLock<Kept>,
    /// The SHA-256 of `recipes.yml` as this node last read or wrote it.
    mirror_read: std::sync::Mutex<String>,
}

/// What a recipe builds, as its fields hold it.
#[must_use]
pub fn content_of(recipe: &Map<String, Value>) -> Map<String, Value> {
    CONTENT
        .iter()
        .filter_map(|name| Some(((*name).to_owned(), recipe.get(*name)?.clone())))
        .collect()
}

/// How a record of the Bakery is taken.
type Model = fn(&Map<String, Value>) -> Result<Map<String, Value>, String>;

/// Read the shared record (the module docblock): `library.yml` and what an older node changed in
/// `recipes.yml` since; without `library.yml`, a `recipes.yml` that holds `bakes` is the record,
/// and one written before recipes were kept apart from their applications holds one recipe per
/// application under `recipes`, each read as a recipe of its own at version 1 under the
/// application's id, named after the application and built on what the application is built on,
/// and the application as baked from it.
///
/// Returns the record and the SHA-256 of `recipes.yml` as read, empty for none.
///
/// # Errors
///
/// A file of the record exists and cannot be read.
fn read_kept(directory: &Path, catalog: &crate::catalog::Catalog) -> io::Result<(Kept, String)> {
    let library = persistence::read_yaml(&directory.join(LIBRARY_NAME))?;
    let recipes_path = directory.join(RECIPES_NAME);
    let raw = persistence::read_bytes(&recipes_path)?;
    let mirror_read = raw.as_deref().map(sha256_hex).unwrap_or_default();
    let document = match raw {
        None => Value::Null,
        Some(raw) => {
            let text = String::from_utf8(raw)
                .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
            crate::yaml::parse(&text)
                .inspect_err(|_| persistence::note_unread(&recipes_path))
                .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?
        }
    };
    let (record, path) = if library.is_object() {
        (&library, &directory.join(LIBRARY_NAME))
    } else {
        (&document, &recipes_path)
    };
    let mut kept = Kept::default();
    let versioned = record.get("bakes").is_some();
    for bake in entries(
        path,
        record,
        if versioned { "bakes" } else { "recipes" },
        recipe,
    ) {
        let id = bake["app_id"].as_str().unwrap_or_default().to_owned();
        kept.bakes.insert(id, Value::Object(bake));
    }
    if versioned {
        for recipe in entries(path, record, "recipes", book) {
            let id = recipe["id"].as_str().unwrap_or_default().to_owned();
            kept.recipes.insert(id, Value::Object(recipe));
        }
    } else {
        for (app_id, bake) in &mut kept.bakes {
            let Some(bake) = bake.as_object_mut() else {
                continue;
            };
            let mut version = content_of(bake);
            version.insert("version".into(), json!(1));
            version.insert("saved_at".into(), json!(0.0));
            kept.recipes.insert(
                app_id.clone(),
                recipe_of(app_id, vec![Value::Object(version)], catalog),
            );
            bake.insert("recipe_id".into(), json!(app_id));
            bake.insert("version".into(), json!(1));
        }
    }
    let older = if document.get("bakes").is_some() {
        "bakes"
    } else {
        "recipes"
    };
    let written = [&library["mirror"], &library["replaces"]]
        .iter()
        .any(|digest| digest.as_str() == Some(mirror_read.as_str()));
    if library.is_object() && !written && document.get(older).is_some_and(Value::is_array) {
        let older = entries(&recipes_path, &document, older, recipe)
            .into_iter()
            .map(|bake| {
                (
                    bake["app_id"].as_str().unwrap_or_default().to_owned(),
                    Value::Object(bake),
                )
            })
            .collect();
        take_older(&mut kept, older, catalog);
    }
    Ok((kept, mirror_read))
}

fn sha256_hex(data: &[u8]) -> String {
    crate::cluster::hex(aws_lc_rs::digest::digest(&aws_lc_rs::digest::SHA256, data).as_ref())
}

/// The entries of `document[name]` that `model` takes, each one it refuses logged and the file at
/// `path` noted as not read whole.
fn entries(path: &Path, document: &Value, name: &str, model: Model) -> Vec<Map<String, Value>> {
    let items = document
        .get(name)
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default();
    items
        .iter()
        .filter_map(|item| {
            let Some(item) = item.as_object() else {
                log::warn!("Skipping a Bakery recipe that does not validate: not a mapping");
                persistence::note_unread(path);
                return None;
            };
            model(item)
                .inspect_err(|why| {
                    log::warn!("Skipping a Bakery recipe that does not validate: {why}");
                    persistence::note_unread(path);
                })
                .ok()
        })
        .collect()
}

/// A recipe under an application's id, named after it and built on what it is built on.
fn recipe_of(app_id: &str, versions: Vec<Value>, catalog: &crate::catalog::Catalog) -> Value {
    let installed = catalog.app(app_id);
    let meta = installed.filter(|app| crate::users::truthy(app.get("is_meta_app")));
    let base = meta
        .and_then(|app| app.get("base_app_id"))
        .and_then(Value::as_str)
        .filter(|base| !base.is_empty())
        .unwrap_or(app_id);
    let name = installed
        .and_then(|app| app.get("name"))
        .cloned()
        .unwrap_or_else(|| json!(app_id));
    json!({ "id": app_id, "name": name, "base_app_id": base, "versions": versions })
}

/// A baked application as a node of a release before recipes had versions keeps it.
fn mirrored(bake: &Map<String, Value>) -> Value {
    let mut fields = vec![Field::required("app_id", Kind::Text)];
    fields.extend(content_fields());
    fields.push(Field::with_default("enabled", Kind::Bool, json!(true)));
    without_defaults(bake, &fields)
}

/// Take into the library what an older node changed in `recipes.yml`: a baked application whose
/// entry is gone was deleted there and is no longer baked (its recipe stays); an entry that
/// differs from what its application was baked from, or that names an application not baked, is
/// saved as the newest version of that application's recipe, or of a new recipe under the
/// application's id, with no time and none trimmed (so every node reads the same, whatever its
/// settings), and the application is baked from it.
fn take_older(kept: &mut Kept, older: Map<String, Value>, catalog: &crate::catalog::Catalog) {
    kept.bakes.retain(|app_id, _| older.contains_key(app_id));
    for (app_id, entry) in older {
        let Some(entry) = entry.as_object() else {
            continue;
        };
        let bake = kept.bakes.get(&app_id).and_then(Value::as_object);
        if bake.is_some_and(|bake| mirrored(bake) == mirrored(entry)) {
            continue;
        }
        let recipe_id = bake
            .and_then(|bake| bake["recipe_id"].as_str())
            .filter(|id| kept.recipes.contains_key(*id))
            .unwrap_or(&app_id)
            .to_owned();
        let content = content_of(entry);
        let version = match kept
            .recipes
            .get_mut(&recipe_id)
            .and_then(Value::as_object_mut)
        {
            None => {
                let mut version = content.clone();
                version.insert("version".into(), json!(1));
                version.insert("saved_at".into(), json!(0.0));
                kept.recipes.insert(
                    recipe_id.clone(),
                    recipe_of(&app_id, vec![Value::Object(version)], catalog),
                );
                1
            }
            Some(recipe) => {
                let Some(Value::Array(versions)) = recipe.get_mut("versions") else {
                    continue;
                };
                let head = versions.last().and_then(Value::as_object).map(|head| {
                    (
                        content_of(head),
                        head["version"].as_i64().unwrap_or_default(),
                    )
                });
                match head {
                    Some((head, number)) if head == content => number,
                    head => {
                        let number = head.map_or(1, |(_, number)| number + 1);
                        let mut version = content.clone();
                        version.insert("version".into(), json!(number));
                        version.insert("saved_at".into(), json!(0.0));
                        versions.push(Value::Object(version));
                        number
                    }
                }
            }
        };
        let mut bake = Map::new();
        bake.insert("app_id".into(), json!(app_id));
        bake.extend(content);
        bake.insert(
            "enabled".into(),
            entry.get("enabled").cloned().unwrap_or(json!(true)),
        );
        bake.insert("recipe_id".into(), json!(recipe_id));
        bake.insert("version".into(), json!(version));
        kept.bakes.insert(app_id, Value::Object(bake));
    }
}

impl Recipes {
    /// The recipes and baked applications of `bakery_path`, each that validates, read before
    /// any application is installed: [`Recipes::reload`] reads them again once they are.
    ///
    /// # Errors
    ///
    /// A file of the record exists and cannot be read.
    pub fn load(directory: &Path, node_state: &Path) -> io::Result<Self> {
        let (kept, mirror_read) = read_kept(directory, &crate::catalog::Catalog::default())?;
        Ok(Self {
            directory: directory.to_path_buf(),
            node_state: node_state.to_path_buf(),
            kept: RwLock::new(kept),
            mirror_read: std::sync::Mutex::new(mirror_read),
        })
    }

    fn mirror_read(&self) -> std::sync::MutexGuard<'_, String> {
        self.mirror_read
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// The recipes and baked applications.
    pub fn read(&self) -> RwLockReadGuard<'_, Kept> {
        self.kept
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// The recipes and baked applications, to change and then [`Recipes::save`].
    pub fn write(&self) -> RwLockWriteGuard<'_, Kept> {
        self.kept
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// What an application was baked from.
    #[must_use]
    pub fn get(&self, app_id: &str) -> Option<Map<String, Value>> {
        self.read()
            .bakes
            .get(app_id)
            .and_then(Value::as_object)
            .cloned()
    }

    /// A recipe.
    #[must_use]
    pub fn recipe(&self, recipe_id: &str) -> Option<Map<String, Value>> {
        self.read()
            .recipes
            .get(recipe_id)
            .and_then(Value::as_object)
            .cloned()
    }

    /// The ids of the baked applications.
    #[must_use]
    pub fn ids(&self) -> Vec<String> {
        self.read().bakes.keys().cloned().collect()
    }

    /// Write the recipes and baked applications to the shared record, `library.yml` first (the
    /// module docblock).
    ///
    /// # Errors
    ///
    /// The record could not be written.
    pub fn save(&self, kept: &Kept) -> io::Result<()> {
        let recipes: Vec<Value> = kept
            .recipes
            .values()
            .filter_map(Value::as_object)
            .map(|recipe| without_defaults(recipe, &book_fields()))
            .collect();
        let bakes: Vec<Value> = kept
            .bakes
            .values()
            .filter_map(Value::as_object)
            .map(|bake| without_defaults(bake, &recipe_fields()))
            .collect();
        let older: Vec<Value> = kept
            .bakes
            .values()
            .filter_map(Value::as_object)
            .map(mirrored)
            .collect();
        let mirror = crate::yaml::dump(&json!({ "recipes": older }), true);
        let digest = sha256_hex(mirror.as_bytes());
        let mut mirror_read = self.mirror_read();
        persistence::write_yaml(
            &self.directory.join(LIBRARY_NAME),
            &json!({ "recipes": recipes, "bakes": bakes, "mirror": digest, "replaces": *mirror_read }),
        )?;
        if digest != *mirror_read {
            persistence::write_bytes(&self.directory.join(RECIPES_NAME), mirror.as_bytes())?;
            *mirror_read = digest;
        }
        Ok(())
    }

    /// Drop what an application that is being removed was baked from, if it was; its recipe
    /// stays.
    ///
    /// # Errors
    ///
    /// The record could not be written.
    pub fn forget(&self, app_id: &str) -> io::Result<()> {
        let mut kept = self.write();
        if kept.bakes.shift_remove(app_id).is_some() {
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
        let name = crate::fsutil::basename(crate::config_store::strip(name));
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

/// A recipe as the editor takes it: as it is now, with the versions kept and what it builds on.
#[must_use]
pub fn recipe_view(recipe: &Map<String, Value>, base: Option<&Map<String, Value>>) -> Value {
    let versions = recipe["versions"].as_array().cloned().unwrap_or_default();
    let mut shown = Map::new();
    for name in ["id", "name", "base_app_id"] {
        shown.insert(name.into(), recipe[name].clone());
    }
    shown.insert(
        "base_name".into(),
        base.and_then(|base| base.get("name").cloned())
            .unwrap_or(json!("")),
    );
    shown.insert(
        "image".into(),
        base.and_then(|base| base["provider_config"].get("image").cloned())
            .unwrap_or(json!("")),
    );
    if let Some(Value::Object(head)) = versions.last() {
        shown.extend(head.clone());
    }
    shown.insert(
        "versions".into(),
        versions
            .iter()
            .map(
                |version| json!({ "version": version["version"], "saved_at": version["saved_at"] }),
            )
            .collect(),
    );
    Value::Object(shown)
}

/// The next version of a recipe with `content`, unless content is what the recipe is now; only
/// the last `keep` versions are kept. Whether a version was added.
pub fn add_version(
    recipe: &mut Map<String, Value>,
    content: &Map<String, Value>,
    keep: i64,
) -> bool {
    let Some(Value::Array(versions)) = recipe.get_mut("versions") else {
        return false;
    };
    let Some(Value::Object(head)) = versions.last() else {
        return false;
    };
    let content = content_of(content);
    if content_of(head) == content {
        return false;
    }
    let mut version = content;
    version.insert(
        "version".into(),
        json!(head["version"].as_i64().unwrap_or_default() + 1),
    );
    version.insert("saved_at".into(), json!(crate::running::now()));
    versions.push(Value::Object(version));
    let keep = usize::try_from(keep.max(1)).unwrap_or(1);
    let excess = versions.len().saturating_sub(keep);
    versions.drain(..excess);
    true
}

/// A baked application as the Bakery lists it: what it was baked from, with its name, logo, and
/// image, and this node's state of its image.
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
    /// Read the recipes again, as another node or an administrator left them; `catalog` names the
    /// applications a record from before recipes were kept apart was kept with. A record that
    /// cannot be read leaves the recipes held.
    ///
    /// # Errors
    ///
    /// A file of the record exists and cannot be read.
    pub fn reload(&self, catalog: &crate::catalog::Catalog) -> io::Result<()> {
        let mut kept = self.write();
        let (read, mirror_read) = read_kept(&self.directory, catalog)?;
        *kept = read;
        *self.mirror_read() = mirror_read;
        Ok(())
    }
}

#[cfg(test)]
mod tests;
