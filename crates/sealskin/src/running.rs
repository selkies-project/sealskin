// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! What a node holds of the work it runs besides the sessions' records, as the Python server's
//! `progress`, `state`, and `config_store` keep it: the launches a client follows, the chunks of
//! uploads being written, the deletions running in the background, and the public shares with
//! their one-time download tokens and wrong passwords.
//!
//! A launch is followed when its request names it (`launch_id`, a UUID the client makes up) and
//! reports each stage it reaches until it ends `ready` or `failed`; the user who started it alone
//! may ask, for [`KEEP_SECONDS`] after it last moved.
//!
//! A session nobody has opened yet is known as such, so one whose client left during the launch
//! can be ended.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Instant;

use indexmap::IndexMap;
use serde_json::{Map, Value, json};

use crate::form::{self, Field, Kind};
use crate::persistence;

/// Seconds a finished or abandoned launch is remembered.
pub const KEEP_SECONDS: f64 = 900.0;
/// Launches followed at once.
const MAX_RUNS: usize = 5000;

/// Seconds since the epoch, as Python's `time.time()`.
#[must_use]
pub fn now() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0.0, |elapsed| elapsed.as_secs_f64())
}

fn held<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Whether a value is a UUID in any case, as `progress` takes a launch's id.
#[must_use]
pub fn is_uuid(text: &str) -> bool {
    let groups: Vec<&str> = text.split('-').collect();
    groups.len() == 5
        && groups.iter().zip([8, 4, 4, 4, 12]).all(|(group, length)| {
            group.len() == length && group.bytes().all(|byte| byte.is_ascii_hexdigit())
        })
}

/// A launch a client follows.
#[derive(Clone, Debug)]
struct Run {
    user: String,
    stage: String,
    detail: Map<String, Value>,
    started: f64,
    updated: f64,
    result: Map<String, Value>,
    error: String,
    forwarded_to: Option<String>,
    /// Its user asked after it ended, and so knows of the session.
    told: bool,
}

/// A public share as the Python server's `PublicShareMetadata` keeps it.
fn share_fields() -> Vec<Field> {
    vec![
        Field::required("owner_username", Kind::Text),
        Field::required("original_filename", Kind::Text),
        Field::required("created_at", Kind::Float),
        Field::required("size_bytes", Kind::Int),
        Field::optional("password_hash", Kind::Text),
        Field::optional("expiry_timestamp", Kind::Float),
    ]
}

/// What the server knows of the engine's view of itself (`docker_utils.inspect_self_container`).
#[derive(Clone, Debug, Default)]
pub struct Host {
    /// Paths inside the server's container to the engine host's paths they mount.
    pub path_prefix_map: Vec<(String, String)>,
    /// The network the server's container is on, which sessions join.
    pub network: Option<String>,
    /// The host's address as the server reaches it: where a session on the host's network
    /// answers.
    pub address: String,
    /// The name that labels this server's instances: its container's, else its host name.
    pub instance_name: String,
}

impl Host {
    /// A server on a host of its own, outside any container.
    #[must_use]
    pub fn on_host() -> Self {
        let name = std::fs::read_to_string("/proc/sys/kernel/hostname").unwrap_or_default();
        Self {
            path_prefix_map: Vec::new(),
            network: None,
            address: "127.0.0.1".into(),
            instance_name: name.trim().to_owned(),
        }
    }

    /// A path inside the server's container as the engine host has it.
    #[must_use]
    pub fn translate(&self, internal: &str) -> String {
        if internal.is_empty() {
            return internal.to_owned();
        }
        let mut prefixes: Vec<&(String, String)> = self.path_prefix_map.iter().collect();
        prefixes.sort_by_key(|(prefix, _)| std::cmp::Reverse(prefix.len()));
        for (prefix, host) in prefixes {
            if internal == prefix {
                return host.clone();
            }
            if let Some(rest) = internal.strip_prefix(&format!("{prefix}/")) {
                let translated = format!("{}/{rest}", host.trim_end_matches('/'));
                crate::log_as!(
                    "app.docker_utils",
                    debug,
                    "Translated path '{internal}' -> '{translated}'"
                );
                return translated;
            }
        }
        internal.to_owned()
    }
}

/// The chunks being written of each upload's directory: the writer's ticket, the chunk, its size.
pub type Writing = HashMap<PathBuf, Vec<(u64, String, u64)>>;

/// One session's last thumbnail and when it was taken, held through a capture so pages asking
/// at once share it.
pub type Screenshot = std::sync::Arc<tokio::sync::Mutex<Option<(f64, Option<Value>)>>>;

/// The work of this node.
#[derive(Debug, Default)]
pub struct Running {
    runs: Mutex<HashMap<String, Run>>,
    /// The sessions this node started that nothing has been served of.
    unopened: Mutex<HashSet<String>>,
    /// The deletions in the background, by task id: `status`, `username`, and `message`.
    pub deletions: Mutex<HashMap<String, Map<String, Value>>>,
    /// The chunks being written.
    pub writing: Mutex<Writing>,
    tickets: AtomicU64,
    /// The public shares, by id, in the order they were made.
    pub shares: Mutex<IndexMap<String, Map<String, Value>>>,
    /// The one-time download tokens of protected shares: the share and when the token ends.
    pub download_tokens: Mutex<HashMap<String, (String, f64)>>,
    /// When each share's latest wrong passwords were given, oldest first.
    pub password_failures: Mutex<HashMap<String, VecDeque<Instant>>>,
    /// Held while a share's password is checked: one at a time, each at scrypt's 16 MiB.
    pub password_check: tokio::sync::Mutex<()>,
    /// Session id to when its thumbnail was taken and the thumbnail, none for a refusal.
    pub screenshots: Mutex<HashMap<String, Screenshot>>,
    /// Held while the sessions' records are written.
    pub saving: tokio::sync::Mutex<()>,
    /// The engine's view of the server.
    pub host: std::sync::RwLock<Host>,
    /// What this node knows of each application image: `id`, `sha`, `digests`, and
    /// `last_checked_at`.
    pub images: Mutex<HashMap<String, Map<String, Value>>>,
    /// The images being pulled in the background.
    pub pulling: Mutex<HashSet<String>>,
    /// The lock of each cluster-wide lease this node takes, by the lease's key.
    pub leases: Mutex<HashMap<String, std::sync::Arc<tokio::sync::Mutex<()>>>>,
}

impl Running {
    /// A ticket that tells one writer of chunks from another.
    pub fn ticket(&self) -> u64 {
        self.tickets.fetch_add(1, Ordering::Relaxed)
    }

    /// Start following the launch a request names; the id when it is followed.
    pub fn begin(&self, launch_id: Option<&Value>, username: &str) -> Option<String> {
        let launch_id = launch_id.and_then(Value::as_str).filter(|id| is_uuid(id))?;
        let now = now();
        let mut runs = held(&self.runs);
        runs.retain(|_, run| now - run.updated <= KEEP_SECONDS);
        if let Some(known) = runs.get(launch_id) {
            return (known.user == username).then(|| launch_id.to_owned());
        }
        if runs.len() >= MAX_RUNS {
            return None;
        }
        runs.insert(
            launch_id.to_owned(),
            Run {
                user: username.to_owned(),
                stage: "placing".into(),
                detail: Map::new(),
                started: now,
                updated: now,
                result: Map::new(),
                error: String::new(),
                forwarded_to: None,
                told: false,
            },
        );
        Some(launch_id.to_owned())
    }

    /// Note that a launch reached `stage`; nothing for a launch not followed or ended.
    pub fn step(&self, launch_id: Option<&str>, stage: &str, detail: &[(&str, &str)]) {
        let mut runs = held(&self.runs);
        let Some(run) = launch_id.and_then(|id| runs.get_mut(id)) else {
            return;
        };
        if matches!(run.stage.as_str(), "ready" | "failed") {
            return;
        }
        stage.clone_into(&mut run.stage);
        run.detail = detail
            .iter()
            .filter(|(_, value)| !value.is_empty())
            .map(|(name, value)| ((*name).to_owned(), json!(value)))
            .collect();
        run.updated = now();
    }

    /// Note that a launch was handed to another node, which the page asks where it is.
    pub fn forwarded(&self, launch_id: Option<&str>, node_id: &str, node_name: &str) {
        self.step(launch_id, "forwarding", &[("node", node_name)]);
        let mut runs = held(&self.runs);
        if let Some(run) = launch_id.and_then(|id| runs.get_mut(id))
            && run.stage == "forwarding"
        {
            run.forwarded_to = Some(node_id.to_owned());
        }
    }

    /// The node a launch the user started was handed to, while it waits on that node.
    pub fn forwarded_to(&self, launch_id: &str, username: &str) -> Option<String> {
        held(&self.runs)
            .get(launch_id)
            .filter(|run| run.user == username && run.stage == "forwarding")
            .and_then(|run| run.forwarded_to.clone())
    }

    /// End a launch with its answer, or the reason it failed where `error` says one; a launch
    /// that ended keeps its first ending.
    pub fn finish(&self, launch_id: Option<&str>, result: Map<String, Value>, error: &str) {
        let mut runs = held(&self.runs);
        let Some(run) = launch_id.and_then(|id| runs.get_mut(id)) else {
            return;
        };
        if matches!(run.stage.as_str(), "ready" | "failed") {
            return;
        }
        if error.is_empty() {
            run.stage = "ready".into();
            run.result = result;
        } else {
            run.stage = "failed".into();
            error.clone_into(&mut run.error);
        }
        run.updated = now();
    }

    /// What the user who started a launch is told of it, as `LaunchProgress` with its unset
    /// fields left out.
    pub fn progress(&self, launch_id: &str, username: &str) -> Option<Value> {
        let mut runs = held(&self.runs);
        let run = runs.get_mut(launch_id).filter(|run| run.user == username)?;
        run.told |= run.stage == "ready";
        let elapsed = ((now() - run.started) * 10.0).round() / 10.0;
        let mut view = Map::new();
        view.insert("stage".into(), json!(run.stage));
        view.insert("detail".into(), Value::Object(run.detail.clone()));
        view.insert("elapsed".into(), json!(elapsed));
        if run.stage == "ready" {
            for name in ["session_url", "session_id", "own_origin", "low_limits"] {
                if let Some(value) = run.result.get(name).filter(|value| !value.is_null()) {
                    view.insert(name.into(), value.clone());
                }
            }
        }
        if run.stage == "failed" {
            view.insert("error".into(), json!(run.error));
        }
        Some(Value::Object(view))
    }

    /// Whether the user who started a launch has been told its session is ready.
    pub fn told(&self, launch_id: Option<&str>) -> bool {
        launch_id.is_some_and(|id| held(&self.runs).get(id).is_some_and(|run| run.told))
    }

    /// Note that a launch's session was ended for want of a client, which one that comes back
    /// is told.
    pub fn abandoned(&self, launch_id: Option<&str>, error: &str) {
        let mut runs = held(&self.runs);
        if let Some(run) = launch_id.and_then(|id| runs.get_mut(id)) {
            run.stage = "failed".into();
            error.clone_into(&mut run.error);
            run.updated = now();
        }
    }

    /// Note that a session started, which nobody has opened.
    pub fn started(&self, session_id: &str) {
        held(&self.unopened).insert(session_id.to_owned());
    }

    /// Note that a session was opened, or ended; whether it had not been until now.
    pub fn opened(&self, session_id: &str) -> bool {
        held(&self.unopened).remove(session_id)
    }

    /// Read the public shares, those that do not validate left out with a line in the log.
    pub fn load_shares(&self, path: &Path) {
        let document = persistence::read_yaml(path).unwrap_or_else(|error| {
            log::error!("Error loading public shares metadata: {error}");
            Value::Null
        });
        let mut shares = IndexMap::new();
        for (share_id, metadata) in document.as_object().into_iter().flatten() {
            let taken = metadata
                .as_object()
                .ok_or_else(|| "not a mapping".to_owned())
                .and_then(|metadata| {
                    form::validate("PublicShareMetadata", &share_fields(), metadata)
                });
            match taken {
                Ok(taken) => {
                    shares.insert(share_id.clone(), taken);
                }
                Err(error) => {
                    log::error!("Skipping invalid public share {share_id}: {error}");
                    persistence::note_unread(path);
                }
            }
        }
        log::info!(
            "Loaded {} public share(s) from metadata file.",
            shares.len()
        );
        *held(&self.shares) = shares;
    }

    /// Write the public shares, their unset fields left out.
    pub fn save_shares(&self, path: &Path) {
        let document: Map<String, Value> = held(&self.shares)
            .iter()
            .map(|(share_id, metadata)| {
                let kept: Map<String, Value> = metadata
                    .iter()
                    .filter(|(_, value)| !value.is_null())
                    .map(|(name, value)| (name.clone(), value.clone()))
                    .collect();
                (share_id.clone(), Value::Object(kept))
            })
            .collect();
        if let Err(error) = persistence::write_yaml(path, &Value::Object(document)) {
            log::error!("Failed to save public shares metadata: {error}");
        }
    }

    /// A new public share's record.
    #[must_use]
    pub fn share_record(
        owner: &str,
        filename: &str,
        size: u64,
        password_hash: Option<String>,
        expiry: Option<f64>,
    ) -> Map<String, Value> {
        let mut record = Map::new();
        record.insert("owner_username".into(), json!(owner));
        record.insert("original_filename".into(), json!(filename));
        record.insert("created_at".into(), json!(now()));
        record.insert("size_bytes".into(), json!(size));
        record.insert("password_hash".into(), json!(password_hash));
        record.insert("expiry_timestamp".into(), json!(expiry));
        record
    }
}

impl Running {
    /// Record what an image's local copy is, as `record_image_metadata` keeps it.
    pub fn record_image(&self, image: &str, info: Option<&Value>) {
        let mut images = held(&self.images);
        let entry = images.entry(image.to_owned()).or_default();
        match info {
            Some(info) => {
                entry.insert("id".into(), info["id"].clone());
                entry.insert("sha".into(), info["short_id"].clone());
                entry.insert("digests".into(), info["digests"].clone());
            }
            None => {
                entry.insert("id".into(), Value::Null);
                entry.insert("sha".into(), Value::Null);
                entry.insert("digests".into(), json!([]));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_launch_is_followed_by_its_user_alone_and_keeps_its_first_ending() {
        let running = Running::default();
        let id = "0d000000-0000-4000-8000-000000000001";
        assert_eq!(running.begin(Some(&json!("nope")), "alice"), None);
        let followed = running.begin(Some(&json!(id)), "alice");
        assert_eq!(followed.as_deref(), Some(id));
        assert_eq!(running.begin(Some(&json!(id)), "bob"), None);
        running.step(
            followed.as_deref(),
            "storage",
            &[("app", "Firefox"), ("x", "")],
        );
        let view = running.progress(id, "alice").expect("followed");
        assert_eq!(view["stage"], "storage");
        assert_eq!(view["detail"], json!({"app": "Firefox"}));
        running.finish(followed.as_deref(), Map::new(), "No.");
        running.finish(followed.as_deref(), Map::new(), "");
        let view = running.progress(id, "alice").expect("followed");
        assert_eq!(view["stage"], "failed");
        assert_eq!(view["error"], "No.");
        assert!(running.progress(id, "bob").is_none());
    }

    #[test]
    fn a_launch_reports_its_stages_to_the_user_who_started_it() {
        let running = Running::default();
        let launch = "123e4567-e89b-12d3-a456-426614174abc";
        assert_eq!(running.begin(Some(&json!("not-a-uuid")), "alice"), None);
        running.step(None, "storage", &[]);
        let followed = running.begin(Some(&json!(launch)), "alice");
        assert_eq!(followed.as_deref(), Some(launch));
        running.step(
            followed.as_deref(),
            "image",
            &[("image", "example/app:latest")],
        );
        assert!(running.progress(launch, "bob").is_none());
        assert_eq!(running.begin(Some(&json!(launch)), "bob"), None);
        running.begin(Some(&json!(launch)), "alice");
        let seen = running.progress(launch, "alice").expect("followed");
        assert_eq!(seen["stage"], "image");
        assert_eq!(seen["detail"], json!({ "image": "example/app:latest" }));
        let Value::Object(result) =
            json!({ "session_url": "/x/?access_token=t", "session_id": "x" })
        else {
            unreachable!("an object")
        };
        running.finish(followed.as_deref(), result, "");
        running.step(followed.as_deref(), "waiting", &[]);
        let done = running.progress(launch, "alice").expect("followed");
        assert_eq!(
            (&done["stage"], &done["session_id"]),
            (&json!("ready"), &json!("x"))
        );
        let other = "123e4567-e89b-12d3-a456-426614174abd";
        let followed = running.begin(Some(&json!(other)), "alice");
        running.finish(
            followed.as_deref(),
            Map::new(),
            "No node open to this account has room for the session.",
        );
        assert!(
            running.progress(other, "alice").expect("followed")["error"]
                .as_str()
                .is_some_and(|error| error.starts_with("No node"))
        );
    }
}
