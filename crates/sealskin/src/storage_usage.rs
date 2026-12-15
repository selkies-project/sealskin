// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! How much each user's storage directory on this node holds, measured rarely, as the Python
//! server's `storage_usage` measures it.
//!
//! A measure walks every file under the directory and adds up their sizes, one walk at a time on
//! the node, off the request threads. It is kept for [`MEASURE_SECONDS`], in `storage_usage.yml`
//! under `node_state_path` as well, so a restart keeps it; an ask with an older measure is
//! answered with it while the next walk runs, and one with none waits for a walk. A change the
//! server makes in bulk under a user's storage drops their measure ([`StorageUsage::changed`]).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use serde_json::{Map, Value, json};

use crate::persistence;

/// How old a measure may grow before the next ask walks again.
pub const MEASURE_SECONDS: f64 = 15.0 * 60.0;

/// When each kept measure's walk started, and the bytes it found.
type Measures = HashMap<String, (f64, u64)>;

/// The measures of this node.
#[derive(Debug)]
pub struct StorageUsage {
    storage: PathBuf,
    file: PathBuf,
    measures: Mutex<Option<Measures>>,
    walking: tokio::sync::Mutex<()>,
}

fn now() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0.0, |elapsed| elapsed.as_secs_f64())
}

/// The bytes of every file under a directory, a link to a file counted as itself.
fn walk(path: &Path) -> u64 {
    let mut total = 0;
    let mut pending = vec![path.to_path_buf()];
    while let Some(directory) = pending.pop() {
        let Ok(entries) = std::fs::read_dir(&directory) else {
            continue;
        };
        for entry in entries.filter_map(Result::ok) {
            let Ok(metadata) = std::fs::symlink_metadata(entry.path()) else {
                continue;
            };
            if metadata.is_dir() {
                pending.push(entry.path());
            } else if !(metadata.is_symlink() && entry.path().is_dir()) {
                // `os.walk` lists a link to a directory among the directories, and does not follow it.
                total += metadata.len();
            }
        }
    }
    total
}

impl StorageUsage {
    /// The measures of the users under `storage`, kept in `node_state`.
    #[must_use]
    pub fn new(storage: &Path, node_state: &Path) -> Self {
        Self {
            storage: storage.to_path_buf(),
            file: node_state.join("storage_usage.yml"),
            measures: Mutex::new(None),
            walking: tokio::sync::Mutex::new(()),
        }
    }

    fn with_measures<T>(&self, change: impl FnOnce(&mut Measures) -> T) -> T {
        let mut held = self.measures.lock().unwrap_or_else(PoisonError::into_inner);
        let measures = held.get_or_insert_with(|| self.load());
        change(measures)
    }

    fn load(&self) -> Measures {
        let saved = persistence::read_yaml(&self.file).unwrap_or_else(|error| {
            log::warn!("Could not read the storage measures: {error}");
            Value::Null
        });
        let mut measures = Measures::new();
        for (name, measure) in saved.as_object().into_iter().flatten() {
            let started = measure.get(0).and_then(Value::as_f64);
            let total = measure.get(1).and_then(Value::as_f64);
            if let (Some(started), Some(total)) = (started, total) {
                #[expect(
                    clippy::cast_possible_truncation,
                    clippy::cast_sign_loss,
                    reason = "a count of bytes, as Python's int() takes it"
                )]
                measures.insert(name.clone(), (started, total as u64));
            }
        }
        measures
    }

    fn save(&self, measures: &Measures) {
        let mut names: Vec<&String> = measures.keys().collect();
        names.sort();
        let document: Map<String, Value> = names
            .into_iter()
            .map(|name| (name.clone(), json!([measures[name].0, measures[name].1])))
            .collect();
        if let Err(error) = persistence::write_yaml(&self.file, &Value::Object(document)) {
            log::warn!("Could not save the storage measures: {error}");
        }
    }

    /// Walk a user's storage now, one walk at a time on the node, and keep the measure.
    async fn measure(self: &Arc<Self>, username: &str) -> u64 {
        let _turn = self.walking.lock().await;
        let started = now();
        let path = self.storage.join(username);
        let total = tokio::task::spawn_blocking(move || walk(&path))
            .await
            .unwrap_or_default();
        self.with_measures(|measures| {
            measures.insert(username.to_owned(), (started, total));
            self.save(measures);
        });
        total
    }

    /// The bytes under a user's storage directory on this node (see the module's account).
    pub async fn used(self: &Arc<Self>, username: &str) -> u64 {
        let kept = self.with_measures(|measures| measures.get(username).copied());
        match kept {
            Some((started, total)) if now() - started < MEASURE_SECONDS => total,
            Some((_, total)) => {
                let usage = Arc::clone(self);
                let username = username.to_owned();
                tokio::spawn(async move { usage.measure(&username).await });
                total
            }
            None => self.measure(username).await,
        }
    }

    /// The bytes under a user's storage directory, walked again where the kept measure is
    /// older than [`MEASURE_SECONDS`], as a storage limit asks for them.
    pub async fn current(self: &Arc<Self>, username: &str) -> u64 {
        let kept = self.with_measures(|measures| measures.get(username).copied());
        match kept {
            Some((started, total)) if now() - started < MEASURE_SECONDS => total,
            _ => self.measure(username).await,
        }
    }

    /// The name of the storage directory that holds `path`, none for a path outside them.
    fn owner(&self, path: &Path) -> Option<String> {
        let root = crate::fsutil::realpath(&self.storage);
        let real = crate::fsutil::realpath(path);
        let relative = real.strip_prefix(&root).ok()?;
        let owner = relative.components().next()?;
        Some(owner.as_os_str().to_string_lossy().into_owned())
    }

    /// Count `size` bytes the server placed at or under `path` in the measure of the storage
    /// that holds it.
    pub fn stored(&self, path: &Path, size: u64) {
        let Some(owner) = self.owner(path) else {
            return;
        };
        self.with_measures(|measures| {
            if let Some(measure) = measures.get_mut(&owner) {
                measure.1 += size;
                self.save(measures);
            }
        });
    }

    /// Drop the measure of the storage that holds `path`, after files there changed in bulk.
    pub fn changed(&self, path: &Path) {
        let Some(owner) = self.owner(path) else {
            return;
        };
        self.with_measures(|measures| {
            if measures.remove(&owner).is_some() {
                self.save(measures);
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_measure_adds_up_the_files_and_is_kept_until_storage_changes() {
        let root = tempfile::tempdir().expect("a directory");
        let storage = root.path().join("storage");
        std::fs::create_dir_all(storage.join("alice/work/Desktop")).expect("directories");
        std::fs::write(storage.join("alice/work/a"), [0; 10]).expect("a file");
        std::fs::write(storage.join("alice/work/Desktop/b"), [0; 5]).expect("a file");
        std::os::unix::fs::symlink(storage.join("alice/work"), storage.join("alice/linked"))
            .expect("a link");
        let usage = Arc::new(StorageUsage::new(&storage, root.path()));
        assert_eq!(
            usage.used("alice").await,
            15,
            "a link to a directory is not followed"
        );
        assert_eq!(usage.used("nobody").await, 0);
        std::fs::write(storage.join("alice/c"), [0; 7]).expect("a file");
        assert_eq!(usage.used("alice").await, 15, "the kept measure answers");
        let saved = persistence::read_yaml(&root.path().join("storage_usage.yml")).expect("saved");
        assert_eq!(saved["alice"][1], json!(15));
        usage.changed(&storage.join("alice/work"));
        assert_eq!(usage.used("alice").await, 22, "a change walks again");
        let restarted = Arc::new(StorageUsage::new(&storage, root.path()));
        std::fs::write(storage.join("alice/d"), [0; 1]).expect("a file");
        assert_eq!(
            restarted.used("alice").await,
            22,
            "a restart keeps the measure"
        );
    }

    #[tokio::test]
    async fn what_the_server_stores_counts_at_once_and_a_bulk_change_measures_again() {
        let state = tempfile::tempdir().expect("a directory");
        let storage = state.path().join("storage");
        let home = storage.join("ann");
        std::fs::create_dir_all(&home).expect("a home");
        std::fs::write(home.join("a"), [b'x'; 10]).expect("a file");
        let usage = Arc::new(StorageUsage::new(&storage, state.path()));
        assert_eq!(usage.used("ann").await, 10);
        std::fs::write(home.join("upload"), [b'x'; 7]).expect("a file");
        usage.stored(&home, 7);
        usage.stored(&storage.join("bob"), 100);
        usage.stored(Path::new("/elsewhere"), 100);
        std::fs::write(home.join("unseen"), [b'x'; 3]).expect("a file");
        assert_eq!(
            usage.current("ann").await,
            17,
            "no walk: the measure is fresh"
        );
        usage.changed(&home.join("upload"));
        assert_eq!(usage.current("ann").await, 20);
    }
}
