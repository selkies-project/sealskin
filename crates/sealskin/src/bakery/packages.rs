// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The packages an application's image can install, searched as the Python server's
//! `bakery.packages` searches them.
//!
//! The list is read once per image and family, by the family's own package manager in a
//! throwaway container of the image ([`crate::provider::run_script`]), and kept by this node under
//! `<node state>/bakery/index/` for [`KEEP_SECONDS`], so a restart reads it back rather than
//! running the container again.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex, PoisonError};

use regex::Regex;
use serde_json::{Map, Value, json};

use super::builds::{self, Refusal};
use super::render::FAMILIES;
use crate::server::App;

/// How long a throwaway container is given to list the packages.
const TIMEOUT: std::time::Duration = std::time::Duration::from_secs(300);
/// How long a package list is kept after it was last written.
pub const KEEP_SECONDS: u64 = 30 * 24 * 3600;
/// The most packages a search answers.
const RESULTS: usize = 60;

static PACKAGE: LazyLock<Regex> = LazyLock::new(|| {
    #[expect(clippy::expect_used, reason = "a fixed pattern")]
    Regex::new(r"^[A-Za-z0-9@][A-Za-z0-9+._:@=~-]*$").expect("the pattern")
});
static ALPINE_VERSION: LazyLock<Regex> = LazyLock::new(|| {
    #[expect(clippy::expect_used, reason = "a fixed pattern")]
    Regex::new(r"-\d[^-]*-r\d+$").expect("the pattern")
});

/// Packages by name, each with its description.
type Entries = Arc<Vec<(String, String)>>;

#[derive(Clone)]
struct Index {
    state: &'static str,
    entries: Entries,
    error: String,
}

/// The package lists this node has read or is reading, by image id and family.
#[derive(Default)]
pub struct Indexes(Mutex<HashMap<String, Index>>);

impl Indexes {
    fn get(&self, key: &str) -> Option<Index> {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(key)
            .cloned()
    }

    fn set(&self, key: &str, index: Index) {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(key.to_owned(), index);
    }
}

/// The `(name, description)` pairs a family's index script printed, sorted by name.
#[must_use]
pub fn parse_index(family: &str, output: &str) -> Vec<(String, String)> {
    let mut found: HashMap<String, String> = HashMap::new();
    let lines = crate::widgets::documents::split_lines(output);
    if family == "arch" {
        let mut name = String::new();
        for line in lines {
            if line.starts_with([' ', '\t']) {
                if !name.is_empty() && found.get(&name).is_none_or(String::is_empty) {
                    found.insert(name.clone(), line.trim().to_owned());
                }
            } else {
                let first = line.split(' ').next().unwrap_or_default();
                first
                    .rsplit('/')
                    .next()
                    .unwrap_or_default()
                    .clone_into(&mut name);
                if !name.is_empty() {
                    found.entry(name.clone()).or_default();
                }
            }
        }
    } else {
        for line in lines {
            let Some((name, description)) = line.split_once(" - ") else {
                continue;
            };
            let mut name = name.trim().to_owned();
            if family == "alpine" {
                name = ALPINE_VERSION.replace(&name, "").into_owned();
            }
            if PACKAGE.is_match(&name) {
                found
                    .entry(name)
                    .or_insert_with(|| description.trim().to_owned());
            }
        }
    }
    let mut entries: Vec<(String, String)> = found.into_iter().collect();
    entries.sort();
    entries
}

/// The packages matching a query: names that are its first word, then names starting with it,
/// then names holding it, then descriptions, shorter names first; every word has to be in the
/// name or the description.
#[must_use]
pub fn search_index(entries: &[(String, String)], query: &str) -> Vec<Value> {
    let lowered_query = query.to_lowercase();
    let words: Vec<&str> = lowered_query.split_whitespace().collect();
    let Some(first) = words.first() else {
        return Vec::new();
    };
    let mut ranked: Vec<(u8, &str, &str)> = entries
        .iter()
        .filter_map(|(name, description)| {
            let lowered = name.to_lowercase();
            let text = format!("{lowered} {}", description.to_lowercase());
            if !words.iter().all(|word| text.contains(word)) {
                return None;
            }
            let rank = if lowered == *first {
                0
            } else if lowered.starts_with(first) {
                1
            } else if lowered.contains(first) {
                2
            } else {
                3
            };
            Some((rank, name.as_str(), description.as_str()))
        })
        .collect();
    ranked.sort_by(|a, b| (a.0, a.1.chars().count(), a.1).cmp(&(b.0, b.1.chars().count(), b.1)));
    ranked
        .into_iter()
        .take(RESULTS)
        .map(|(_, name, description)| json!({ "name": name, "description": description }))
        .collect()
}

fn index_path(app: &App, key: &str) -> PathBuf {
    let name: String = key
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect();
    Path::new(&app.settings.node_state_path)
        .join("bakery")
        .join("index")
        .join(format!("{name}.tsv"))
}

fn load(path: &Path) -> Option<Vec<(String, String)>> {
    let text = std::fs::read_to_string(path).ok()?;
    Some(
        text.split_inclusive('\n')
            .filter_map(|line| {
                let (name, description) =
                    line.strip_suffix('\n').unwrap_or(line).split_once('\t')?;
                Some((name.to_owned(), description.to_owned()))
            })
            .collect(),
    )
}

fn keep(path: &Path, entries: &[(String, String)]) -> std::io::Result<()> {
    if let Some(folder) = path.parent() {
        std::os::unix::fs::DirBuilderExt::mode(std::fs::DirBuilder::new().recursive(true), 0o700)
            .create(folder)?;
    }
    let text: String = entries
        .iter()
        .map(|(name, description)| format!("{name}\t{}\n", description.replace('\t', " ")))
        .collect();
    std::fs::write(path, text)
}

/// Remove the package lists of images this node no longer searches.
pub fn prune(app: &App) {
    let folder = index_path(app, "x");
    let Some(Ok(entries)) = folder.parent().map(std::fs::read_dir) else {
        return;
    };
    for entry in entries.filter_map(Result::ok) {
        let old = entry
            .metadata()
            .and_then(|metadata| metadata.modified())
            .ok()
            .and_then(|modified| modified.elapsed().ok())
            .is_some_and(|age| age.as_secs() > KEEP_SECONDS);
        if old && let Err(error) = std::fs::remove_file(entry.path()) {
            log::warn!("Could not prune the Bakery's files: {error}");
        }
    }
}

/// Read a family's package list from a throwaway container of an image.
async fn build(app: Arc<App>, image: String, key: String, family: &'static str, script: &str) {
    let network = app
        .running
        .host
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .network
        .clone();
    let reference = crate::registries::mirror(&image, &app.settings.image_mirrors);
    let listed = match crate::docker::client().await {
        Ok(client) => {
            crate::provider::run_script(
                &client,
                (&reference, script),
                network.as_deref(),
                TIMEOUT,
                &app.settings.registry_auth_path,
            )
            .await
        }
        Err(error) => Err(format!("Docker could not run '{reference}': {error}")),
    };
    let result = listed.and_then(|(code, output)| {
        let entries = parse_index(family, &output);
        if entries.is_empty() {
            Err(format!("The image listed no packages (exit {code})."))
        } else {
            Ok(entries)
        }
    });
    match result {
        Ok(entries) => {
            if let Err(error) = keep(&index_path(&app, &key), &entries) {
                log::warn!("Could not keep the package list of '{image}': {error}");
            }
            app.bakes.indexes.set(
                &key,
                Index {
                    state: "ready",
                    entries: Arc::new(entries),
                    error: String::new(),
                },
            );
        }
        Err(error) => {
            log::warn!("Could not list the packages of '{image}': {error}");
            let entries = app
                .bakes
                .indexes
                .get(&key)
                .map(|index| index.entries)
                .unwrap_or_default();
            app.bakes.indexes.set(
                &key,
                Index {
                    state: "error",
                    entries,
                    error,
                },
            );
        }
    }
}

/// Search the packages an application's image can install: `state` (`indexing`, `ready`,
/// `error`, or `unknown` for an image of no known family), `results`, `total`, and `error`.
///
/// # Errors
///
/// The engine failed while the image was looked up.
pub async fn packages(
    app: &Arc<App>,
    installed: &Map<String, Value>,
    query: &str,
    family: &str,
    refresh: bool,
) -> Result<Value, String> {
    let base = match builds::base_of(app, installed, true).await {
        Ok(base) => base,
        Err(Refusal::Recipe(why)) => {
            return Ok(json!({ "state": "error", "results": [], "total": 0, "error": why }));
        }
        Err(Refusal::Engine(why)) => return Err(why),
    };
    let chosen = FAMILIES
        .iter()
        .find(|(name, _)| *name == family)
        .or_else(|| {
            FAMILIES
                .iter()
                .find(|(name, _)| Some(*name) == base["family"].as_str())
        });
    let image_id = base["image_id"].as_str().unwrap_or_default();
    let Some((family, kind)) = chosen.filter(|_| !image_id.is_empty()) else {
        return Ok(json!({ "state": "unknown", "results": [], "total": 0, "error": "" }));
    };
    let key = format!("{image_id}:{family}");
    let index = match app.bakes.indexes.get(&key) {
        Some(index) if !(refresh && index.state != "indexing") => index,
        _ => {
            let path = index_path(app, &key);
            let stored = if refresh {
                None
            } else {
                tokio::task::spawn_blocking(move || load(&path))
                    .await
                    .ok()
                    .flatten()
            };
            let index = match stored.filter(|stored| !stored.is_empty()) {
                Some(stored) => Index {
                    state: "ready",
                    entries: Arc::new(stored),
                    error: String::new(),
                },
                None => Index {
                    state: "indexing",
                    entries: Arc::default(),
                    error: String::new(),
                },
            };
            app.bakes.indexes.set(&key, index.clone());
            if index.state == "indexing" {
                let image = installed["provider_config"]["image"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned();
                tokio::spawn(build(app.clone(), image, key.clone(), family, kind.index));
            }
            index
        }
    };
    let results = if index.state == "ready" {
        search_index(&index.entries, query)
    } else {
        Vec::new()
    };
    Ok(json!({
        "state": index.state,
        "results": results,
        "total": index.entries.len(),
        "error": index.error,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn package_lists_are_read_and_searched_as_the_python_server_reads_them() {
        let fixture: Value =
            serde_json::from_str(include_str!("../../tests/fixtures/bakery/packages.json"))
                .expect("the fixture");
        let mut parsed = HashMap::new();
        for case in fixture["indexes"].as_array().expect("indexes") {
            let family = case["family"].as_str().expect("a family");
            let entries = parse_index(family, case["output"].as_str().expect("an output"));
            let expected: Vec<(String, String)> =
                serde_json::from_value(case["entries"].clone()).expect("entries");
            assert_eq!(entries, expected, "{family}");
            parsed.insert(family.to_owned(), entries);
        }
        for case in fixture["searches"].as_array().expect("searches") {
            let (family, query) = (
                case["family"].as_str().expect("a family"),
                case["query"].as_str().expect("a query"),
            );
            assert_eq!(
                Value::Array(search_index(&parsed[family], query)),
                case["results"],
                "{family} {query:?}"
            );
        }
    }

    #[test]
    fn a_package_list_is_kept_and_read_back_with_tabs_made_spaces() {
        let directory = tempfile::tempdir().expect("a directory");
        let path = directory.path().join("index/sha256_ab_debian.tsv");
        let entries = vec![
            ("jq".to_owned(), "JSON\tprocessor".to_owned()),
            ("vim".to_owned(), String::new()),
        ];
        keep(&path, &entries).expect("kept");
        assert_eq!(
            std::fs::read_to_string(&path).expect("read"),
            "jq\tJSON processor\nvim\t\n"
        );
        assert_eq!(
            load(&path),
            Some(vec![
                ("jq".to_owned(), "JSON processor".to_owned()),
                ("vim".to_owned(), String::new())
            ])
        );
        assert_eq!(load(&directory.path().join("none")), None);
    }
}
