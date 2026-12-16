// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! How much each user's storage directory on this node holds, measured rarely, as the Python
//! server's `storage_usage` measures it.
//!
//! A measure walks every file under the directory and adds up their sizes, one walk at a time on
//! the node, off the request threads: an ask somebody waits on goes ahead of background walks,
//! asks for a user already queued or walking join that walk, and bytes the server stores during a
//! walk are added to it. It is kept for [`MEASURE_SECONDS`], in `storage_usage.yml`
//! under `node_state_path` as well, so a restart keeps it; an ask with an older measure is
//! answered with it while the next walk runs, and one with none waits for a walk. A change the
//! server makes in bulk under a user's storage drops their measure ([`StorageUsage::changed`]).

use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use serde_json::{Map, Value, json};

use crate::persistence;

/// How old a measure may grow before the next ask walks again.
pub const MEASURE_SECONDS: f64 = 15.0 * 60.0;

/// When each kept measure's walk started, and the bytes it found.
type Measures = HashMap<String, (f64, u64)>;

/// A walk of one user's storage, asked for or under way.
#[derive(Debug)]
struct Walk {
    /// Its measure, for those who wait on it.
    done: tokio::sync::watch::Sender<Option<u64>>,
    /// Bytes stored while it ran, which it may have passed by.
    stored: u64,
    /// Whether its measure is kept: not when the storage changed in bulk under it.
    keep: bool,
}

/// The walks asked for, most wanted first, and the one under way.
#[derive(Debug, Default)]
struct Queue {
    waiting: HashMap<String, Walk>,
    order: BinaryHeap<Reverse<(u8, u64, String)>>,
    count: u64,
    /// The walk under way, and whether a later ask still joins it.
    running: Option<(String, Walk, bool)>,
    worker: bool,
}

const URGENT: u8 = 0;
const BACKGROUND: u8 = 1;

/// What adds up the bytes under a directory.
#[derive(Clone)]
struct Walker(Arc<dyn Fn(&Path) -> u64 + Send + Sync>);

impl std::fmt::Debug for Walker {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("Walker")
    }
}

/// The measures of this node.
#[derive(Debug)]
pub struct StorageUsage {
    storage: PathBuf,
    file: PathBuf,
    measures: Mutex<Option<Measures>>,
    queue: Mutex<Queue>,
    wake: tokio::sync::Notify,
    walker: Walker,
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
        Self::with_walker(storage, node_state, Walker(Arc::new(walk)))
    }

    fn with_walker(storage: &Path, node_state: &Path, walker: Walker) -> Self {
        Self {
            storage: storage.to_path_buf(),
            file: node_state.join("storage_usage.yml"),
            measures: Mutex::new(None),
            queue: Mutex::new(Queue::default()),
            wake: tokio::sync::Notify::new(),
            walker,
        }
    }

    fn with_measures<T>(&self, change: impl FnOnce(&mut Measures) -> T) -> T {
        let mut held = self.measures.lock().unwrap_or_else(PoisonError::into_inner);
        let measures = held.get_or_insert_with(|| self.load());
        change(measures)
    }

    fn queue(&self) -> std::sync::MutexGuard<'_, Queue> {
        self.queue.lock().unwrap_or_else(PoisonError::into_inner)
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

    /// Ask for a walk of a user's storage, or join the one asked for already; one somebody waits
    /// on goes ahead of the background walks.
    fn ask(
        self: &Arc<Self>,
        username: &str,
        urgent: bool,
    ) -> tokio::sync::watch::Receiver<Option<u64>> {
        let mut queue = self.queue();
        if let Some((name, walk, true)) = &queue.running
            && name == username
        {
            return walk.done.subscribe();
        }
        let receiver = match queue.waiting.get(username) {
            Some(walk) if !urgent => return walk.done.subscribe(),
            Some(walk) => walk.done.subscribe(),
            None => {
                let (done, receiver) = tokio::sync::watch::channel(None);
                let walk = Walk {
                    done,
                    stored: 0,
                    keep: true,
                };
                queue.waiting.insert(username.to_owned(), walk);
                receiver
            }
        };
        queue.count += 1;
        let entry = (
            if urgent { URGENT } else { BACKGROUND },
            queue.count,
            username.to_owned(),
        );
        queue.order.push(Reverse(entry));
        if !queue.worker {
            queue.worker = true;
            let usage = Arc::clone(self);
            tokio::spawn(async move { usage.work().await });
        }
        drop(queue);
        self.wake.notify_one();
        receiver
    }

    /// Walk what is asked for, most wanted first, one walk at a time on the node.
    async fn work(self: Arc<Self>) {
        loop {
            let next = {
                let mut queue = self.queue();
                loop {
                    let Some(Reverse((_, _, name))) = queue.order.pop() else {
                        break None;
                    };
                    // The copy an entry left behind when it went ahead of the queue.
                    if let Some(walk) = queue.waiting.remove(&name) {
                        queue.running = Some((name.clone(), walk, true));
                        break Some(name);
                    }
                }
            };
            let Some(name) = next else {
                self.wake.notified().await;
                continue;
            };
            let started = now();
            let (path, walker) = (self.storage.join(&name), self.walker.clone());
            let found = tokio::task::spawn_blocking(move || (walker.0)(&path))
                .await
                .unwrap_or_default();
            let Some((_, walk, _)) = self.queue().running.take() else {
                continue;
            };
            let total = found + walk.stored;
            if walk.keep {
                self.with_measures(|measures| {
                    measures.insert(name.clone(), (started, total));
                    self.save(measures);
                });
            }
            walk.done.send_replace(Some(total));
        }
    }

    async fn measured(self: &Arc<Self>, username: &str, current: bool) -> u64 {
        let kept = self.with_measures(|measures| measures.get(username).copied());
        if let Some((started, total)) = kept
            && now() - started < MEASURE_SECONDS
        {
            return total;
        }
        let waits = current || kept.is_none();
        let mut done = self.ask(username, waits);
        if let (Some((_, total)), false) = (kept, waits) {
            return total;
        }
        match done.wait_for(Option::is_some).await {
            Ok(total) => total.unwrap_or_default(),
            Err(_) => 0,
        }
    }

    /// The bytes under a user's storage directory on this node (see the module's account).
    pub async fn used(self: &Arc<Self>, username: &str) -> u64 {
        self.measured(username, false).await
    }

    /// The bytes under a user's storage directory, walked again where the kept measure is
    /// older than [`MEASURE_SECONDS`], as a storage limit asks for them.
    pub async fn current(self: &Arc<Self>, username: &str) -> u64 {
        self.measured(username, true).await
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
        if let Some((name, walk, true)) = &mut self.queue().running
            && *name == owner
        {
            walk.stored += size;
        }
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
        // Those who wait on a walk already past the change still get its answer; the next ask
        // walks again.
        if let Some((name, walk, joined)) = &mut self.queue().running
            && *name == owner
        {
            walk.keep = false;
            *joined = false;
        }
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

    /// Users `ann`, `bob`, and `cy`, ten bytes each in their storage; the walks made of it; and a
    /// gate ann's walks wait at while it is shut.
    struct Walks {
        root: tempfile::TempDir,
        usage: Arc<StorageUsage>,
        made: Arc<Mutex<Vec<String>>>,
        gate: Arc<(Mutex<bool>, std::sync::Condvar)>,
    }

    impl Walks {
        fn new(open: bool) -> Self {
            let root = tempfile::tempdir().expect("a directory");
            let storage = root.path().join("storage");
            for name in ["ann", "bob", "cy"] {
                std::fs::create_dir_all(storage.join(name)).expect("a home");
                std::fs::write(storage.join(name).join("a"), [b'x'; 10]).expect("a file");
            }
            let made = Arc::new(Mutex::new(Vec::new()));
            let gate = Arc::new((Mutex::new(open), std::sync::Condvar::new()));
            let (noted, held) = (Arc::clone(&made), Arc::clone(&gate));
            let walker = Walker(Arc::new(move |path: &Path| {
                let name = path
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_default();
                if name == "ann" {
                    let (open, opened) = &*held;
                    let mut open = open.lock().expect("the gate");
                    while !*open {
                        open = opened.wait(open).expect("the gate");
                    }
                }
                noted.lock().expect("the walks").push(name);
                walk(path)
            }));
            let usage = Arc::new(StorageUsage::with_walker(&storage, root.path(), walker));
            Self {
                root,
                usage,
                made,
                gate,
            }
        }

        fn made(&self) -> Vec<String> {
            self.made.lock().expect("the walks").clone()
        }

        fn age(&self, name: &str, seconds: f64) {
            self.usage.with_measures(|measures| {
                if let Some(measure) = measures.get_mut(name) {
                    measure.0 -= seconds;
                }
            });
        }

        fn write(&self, name: &str, file: &str, size: usize) {
            std::fs::write(
                self.root.path().join("storage").join(name).join(file),
                vec![b'x'; size],
            )
            .expect("a file");
        }

        /// What the walk of a user asked for now answers.
        fn pending(&self, name: &str) -> tokio::sync::watch::Receiver<Option<u64>> {
            let queue = self.usage.queue();
            match &queue.running {
                Some((running, walk, _)) if running == name => walk.done.subscribe(),
                _ => queue.waiting[name].done.subscribe(),
            }
        }

        fn open(&self) {
            let (open, opened) = &*self.gate;
            *open.lock().expect("the gate") = true;
            opened.notify_all();
        }
    }

    async fn answered(mut pending: tokio::sync::watch::Receiver<Option<u64>>) -> u64 {
        pending
            .wait_for(Option::is_some)
            .await
            .map(|total| total.unwrap_or_default())
            .expect("an answer")
    }

    #[tokio::test]
    async fn a_measure_is_kept_and_only_a_storage_limit_waits_for_a_stale_one() {
        let walks = Walks::new(true);
        let usage = &walks.usage;
        assert_eq!(tokio::join!(usage.used("ann"), usage.used("ann")), (10, 10));
        walks.write("ann", "b", 5);
        assert_eq!(usage.current("ann").await, 10);
        assert_eq!(walks.made(), ["ann"]);
        // Stale, the old measure answers the profile at once and the next one lands behind it.
        walks.age("ann", MEASURE_SECONDS + 1.0);
        assert_eq!(usage.used("ann").await, 10);
        answered(walks.pending("ann")).await;
        assert_eq!(usage.used("ann").await, 15);
        assert_eq!(walks.made(), ["ann", "ann"]);
        // A storage limit waits for a walk rather than judge on a stale measure.
        walks.write("ann", "c", 5);
        walks.age("ann", MEASURE_SECONDS + 1.0);
        assert_eq!(usage.current("ann").await, 20);
        assert_eq!(walks.made(), ["ann", "ann", "ann"]);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_walk_somebody_waits_on_goes_before_those_in_the_background() {
        let walks = Walks::new(false);
        let usage = Arc::clone(&walks.usage);
        let first = tokio::spawn({
            let usage = Arc::clone(&usage);
            async move { usage.used("ann").await }
        });
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        // Bob's stale measure is refreshed in the background; Cy's limit waits for one.
        usage.with_measures(|measures| measures.insert("bob".into(), (0.0, 10)));
        assert_eq!(usage.used("bob").await, 10);
        let behind = walks.pending("bob");
        let waiting = tokio::spawn({
            let usage = Arc::clone(&usage);
            async move { usage.current("cy").await }
        });
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        walks.open();
        assert_eq!(first.await.expect("ann"), 10);
        assert_eq!(waiting.await.expect("cy"), 10);
        assert_eq!(answered(behind).await, 10);
        assert_eq!(walks.made(), ["ann", "cy", "bob"]);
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

    #[tokio::test]
    async fn asks_for_one_user_at_once_share_one_walk() {
        let state = tempfile::tempdir().expect("a directory");
        let storage = state.path().join("storage");
        std::fs::create_dir_all(storage.join("cy")).expect("a home");
        std::fs::write(storage.join("cy/a"), [b'x'; 4]).expect("a file");
        let usage = Arc::new(StorageUsage::new(&storage, state.path()));
        let asks: Vec<_> = (0..20)
            .map(|_| {
                let usage = Arc::clone(&usage);
                tokio::spawn(async move { usage.current("cy").await })
            })
            .collect();
        for ask in asks {
            assert_eq!(ask.await.expect("answered"), 4);
        }
        let queue = usage.queue();
        assert!(queue.waiting.is_empty() && queue.running.is_none() && queue.count <= 20);
    }
}
