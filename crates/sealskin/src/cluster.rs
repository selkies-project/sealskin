// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The cluster: this node's identity, the other nodes, and the calls between them, as the Python
//! server's `cluster` keeps them.
//!
//! A node is its name: its record, `cluster/nodes/<id>.yml`, publishes its server key, the address
//! of its peer listener, and the certificates that listener serves, one ECDSA P-384 and an
//! ML-DSA-65 one beside it where the node's Caddy loads that key ([`certificates`]). The first node
//! of an empty registry approves itself; any other waits for an administrator, unless it joined
//! with a code. Pools group nodes; a restricted pool is open to the users and groups it names.
//!
//! The records are read at start and again whenever this node changes them or another node writes
//! them through this node's peer listener ([`Cluster::reload`]). Another node's status is what it
//! answered its last poll ([`peer`]); this node's own is current.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError, RwLock};

use serde_json::{Map, Value, json};

use crate::server::App;
use crate::{audit, homes, persistence, users};

pub mod certificates;
pub mod join;
pub mod lease;
pub mod peer;

/// Name every peer certificate is issued for, since nodes are dialed by address.
pub const PEER_NAME: &str = "sealskin-peer";
/// The scheme of a peer request's `Authorization`.
pub const SCHEME: &str = "SealSkin-Node";
/// The pool a node or join code names when nothing else is said.
pub const DEFAULT_POOL: &str = "default";
/// Seconds a join code is good for.
const JOIN_CODE_SECONDS: f64 = 3600.0;
/// Polls a node may miss before it counts as away.
pub const MISSED_POLLS: u32 = 3;

/// Seconds since the epoch.
#[must_use]
pub fn now() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0.0, |elapsed| elapsed.as_secs_f64())
}

/// The node and pool records, by id and by name.
#[derive(Default)]
pub struct Registry {
    /// Approved and waiting nodes by id.
    pub nodes: Map<String, Value>,
    /// Pool records by name.
    pub pools: Map<String, Value>,
}

impl Registry {
    /// Read the records under `cluster`: a node's whose `id` names its file, every pool's.
    fn load(cluster: &Path) -> Self {
        let mut registry = Self::default();
        let directory = cluster.join("nodes");
        for name in persistence::list_names(&directory) {
            match persistence::read_yaml(&directory.join(&name)) {
                Ok(Value::Object(record)) => {
                    let id = record.get("id").filter(|id| users::truthy(Some(id)));
                    if let Some(Value::String(id)) = id
                        && format!("{id}.yml") == name
                    {
                        registry.nodes.insert(id.clone(), Value::Object(record));
                    }
                }
                Ok(_) => {}
                Err(error) => log::error!("Could not read node record {name}: {error}"),
            }
        }
        let directory = cluster.join("pools");
        for name in persistence::list_names(&directory) {
            match persistence::read_yaml(&directory.join(&name)) {
                Ok(Value::Object(record)) => {
                    let pool = name.strip_suffix(".yml").unwrap_or(&name).to_owned();
                    registry.pools.insert(pool, Value::Object(record));
                }
                Ok(_) => {}
                Err(error) => log::error!("Could not read pool record {name}: {error}"),
            }
        }
        registry
    }
}

/// What this node last heard of another.
#[derive(Clone, Default)]
pub struct Peer {
    /// When it last answered.
    pub seen: f64,
    /// Polls it missed since, at most [`MISSED_POLLS`].
    pub missed: u32,
    /// Its last answer to `/peer/status`.
    pub status: Option<Value>,
    /// Why its last poll failed.
    pub error: String,
}

/// The cluster as this node knows it.
pub struct Cluster {
    /// This node's id.
    pub node_id: String,
    cluster_path: PathBuf,
    registry: RwLock<Registry>,
    peers: Mutex<HashMap<String, Peer>>,
    /// The peer certificates this node serves and trusts.
    pub certificates: certificates::Certificates,
    /// The peer tokens seen, kept until they could no longer be taken.
    seen_tokens: Mutex<HashMap<String, f64>>,
    client: Mutex<Option<peer::Client>>,
    /// The id of this node's Caddy while it runs, which reads the trust bundle again on a change.
    pub proxy: Mutex<Option<u32>>,
    /// Woken to have the store's watcher look at once, as when another node announces a change.
    pub store_wake: tokio::sync::Notify,
    /// The launches under way that this node placed or runs.
    launching: Mutex<Launches>,
    /// Held from a choice of node until its launch is counted.
    choosing: Mutex<()>,
}

/// Launches under way.
#[derive(Default)]
struct Launches {
    last: u64,
    held: Vec<UnderWay>,
}

/// One of them: its number, its node, when it was placed there, and what the session will be to a
/// count, as a status gives it.
struct UnderWay {
    number: u64,
    node: String,
    since: f64,
    launch: Value,
}

/// A launch counted on the node it was placed on until this is dropped, however it ends.
pub struct Launching {
    app: Arc<App>,
    number: u64,
}

impl Launching {
    /// Count a launch on `node_id`: one that asks for a GPU where `gpu`, for itself alone where
    /// `exclusive`.
    #[must_use]
    pub fn on(app: &Arc<App>, node_id: &str, gpu: bool, exclusive: bool) -> Self {
        let mut held = app.cluster.launches();
        held.last += 1;
        let number = held.last;
        held.held.push(UnderWay {
            number,
            node: node_id.to_owned(),
            since: now(),
            launch: json!({ "gpu": gpu, "gpu_exclusive": gpu && exclusive }),
        });
        drop(held);
        Self {
            app: app.clone(),
            number,
        }
    }
}

impl Drop for Launching {
    fn drop(&mut self) {
        let number = self.number;
        self.app
            .cluster
            .launches()
            .held
            .retain(|held| held.number != number);
    }
}

impl Cluster {
    fn launches(&self) -> std::sync::MutexGuard<'_, Launches> {
        self.launching
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// The launches this node knows under way on a node.
    pub(crate) fn launching_on(&self, node_id: &str) -> Vec<Value> {
        self.launches()
            .held
            .iter()
            .filter(|held| held.node == node_id)
            .map(|held| held.launch.clone())
            .collect()
    }

    /// This node's id and certificates; the registry is read by [`apply_registry`].
    #[must_use]
    pub fn new(node_id: String, settings: &crate::settings::Settings) -> Self {
        Self {
            certificates: certificates::Certificates::init(Path::new(&settings.node_state_path)),
            node_id,
            cluster_path: PathBuf::from(&settings.cluster_path),
            registry: RwLock::new(Registry::default()),
            peers: Mutex::new(HashMap::new()),
            seen_tokens: Mutex::new(HashMap::new()),
            client: Mutex::new(None),
            proxy: Mutex::new(None),
            store_wake: tokio::sync::Notify::new(),
            launching: Mutex::default(),
            choosing: Mutex::default(),
        }
    }

    /// The registry, read.
    pub fn registry(&self) -> std::sync::RwLockReadGuard<'_, Registry> {
        self.registry.read().unwrap_or_else(PoisonError::into_inner)
    }

    /// A node's record.
    #[must_use]
    pub fn node(&self, node_id: &str) -> Option<Map<String, Value>> {
        self.registry()
            .nodes
            .get(node_id)
            .and_then(Value::as_object)
            .cloned()
    }

    /// The last heard of other nodes.
    pub fn peers(&self) -> std::sync::MutexGuard<'_, HashMap<String, Peer>> {
        self.peers.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The path of a record in `folder` of the cluster's records.
    ///
    /// # Errors
    ///
    /// A name that would put the record outside the cluster's records.
    fn record_file(&self, folder: &str, name: &str) -> std::io::Result<PathBuf> {
        let file = format!("{name}.yml");
        crate::fsutil::safe_join(&self.cluster_path, &[folder, &file])
            .map(|_| {
                self.cluster_path
                    .join(crate::fsutil::normpath(&format!("{folder}/{file}")))
            })
            .ok_or_else(|| {
                std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    format!("The record '{name}' would be outside the cluster's records."),
                )
            })
    }

    /// The path of a node record.
    ///
    /// # Errors
    ///
    /// A node id that would put the record outside the cluster's records.
    pub fn node_file(&self, node_id: &str) -> std::io::Result<PathBuf> {
        self.record_file("nodes", node_id)
    }

    /// The path of a pool record.
    ///
    /// # Errors
    ///
    /// A pool name that would put the record outside the cluster's records.
    pub fn pool_file(&self, name: &str) -> std::io::Result<PathBuf> {
        self.record_file("pools", name)
    }

    fn join_file(&self, code_id: &str) -> std::io::Result<PathBuf> {
        self.record_file("join", code_id)
    }

    /// The path of the cluster's written settings.
    #[must_use]
    pub fn settings_file(&self) -> PathBuf {
        self.cluster_path.join("settings.yml")
    }

    /// Whether a node, this one by default, is an approved member of the cluster.
    #[must_use]
    pub fn is_approved(&self, node_id: Option<&str>) -> bool {
        users::truthy(
            self.registry()
                .nodes
                .get(node_id.unwrap_or(&self.node_id))
                .and_then(|node| node.get("approved")),
        )
    }

    /// Whether the cluster has an approved node besides this one.
    #[must_use]
    pub fn is_clustered(&self) -> bool {
        self.registry()
            .nodes
            .iter()
            .any(|(id, node)| *id != self.node_id && users::truthy(node.get("approved")))
    }

    /// The pool a node is in.
    #[must_use]
    pub fn pool_of(&self, node_id: &str) -> String {
        self.registry()
            .nodes
            .get(node_id)
            .and_then(|node| node.get("pool"))
            .filter(|pool| users::truthy(Some(pool)))
            .map_or_else(
                || DEFAULT_POOL.to_owned(),
                |pool| {
                    pool.as_str()
                        .map_or_else(|| pool.to_string(), str::to_owned)
                },
            )
    }

    /// A pool's record, the defaults for one that has none.
    #[must_use]
    pub fn pool_record(&self, name: &str) -> Map<String, Value> {
        let mut record = Map::new();
        record.insert("restricted".into(), json!(false));
        record.insert("cost".into(), json!(1.0));
        record.insert("users".into(), json!([]));
        record.insert("groups".into(), json!([]));
        record.insert("domain".into(), json!(""));
        if let Some(Value::Object(kept)) = self.registry().pools.get(name) {
            for (key, value) in kept {
                record.insert(key.clone(), value.clone());
            }
        }
        record
    }

    /// Whether a node answered its recent polls; this one always does.
    #[must_use]
    pub fn is_alive(&self, node_id: &str) -> bool {
        node_id == self.node_id
            || self
                .peers()
                .get(node_id)
                .is_some_and(|peer| peer.missed < MISSED_POLLS)
    }

    /// The last known status of another node.
    #[must_use]
    pub fn peer_status(&self, node_id: &str) -> Option<Value> {
        self.peers()
            .get(node_id)
            .and_then(|peer| peer.status.clone())
    }

    /// The node that holds a user's home directory, where a record names one.
    #[must_use]
    pub fn node_of_home(&self, username: &str, home: &str) -> Option<String> {
        homes::node_of_home(&self.cluster_path, username, home)
    }

    /// Read the registry again.
    pub fn reload(&self) {
        let loaded = Registry::load(&self.cluster_path);
        let mut peers = self.peers();
        peers.retain(|id, _| loaded.nodes.contains_key(id));
        drop(peers);
        *self
            .registry
            .write()
            .unwrap_or_else(PoisonError::into_inner) = loaded;
    }

    /// Note a peer token's id, refusing one seen before; tokens seen are kept until they expire.
    fn first_sight(&self, jti: &str, until: f64) -> bool {
        let now = now();
        let mut seen = self
            .seen_tokens
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        seen.retain(|_, kept| *kept >= now);
        if seen.contains_key(jti) {
            return false;
        }
        seen.insert(jti.to_owned(), until);
        true
    }
}

/// This node's roles.
#[must_use]
pub fn roles(settings: &crate::settings::Settings) -> Vec<String> {
    let mut roles: Vec<String> = settings
        .node_roles
        .split(',')
        .map(|role| role.trim().to_lowercase())
        .filter(|role| !role.is_empty())
        .collect();
    roles.sort();
    roles.dedup();
    roles
}

/// Whether this node runs sessions, and so needs a backend and the images they run.
#[must_use]
pub fn runs_sessions(settings: &crate::settings::Settings) -> bool {
    roles(settings).iter().any(|role| role == "runtime")
}

/// The `host:port` other nodes reach this node's peer listener on.
#[must_use]
pub fn peer_address(settings: &crate::settings::Settings) -> String {
    if !settings.node_address.is_empty() {
        return settings.node_address.clone();
    }
    let (host, _) = crate::server::external_address();
    format!("{host}:{}", settings.peer_port)
}

/// What this node publishes about itself.
#[must_use]
pub fn self_record(app: &App) -> Map<String, Value> {
    let named = (app.node_id.as_str(), app.node_name.as_str());
    record_of(
        &app.settings,
        named,
        &app.key.public_pem(),
        &app.cluster.certificates,
    )
}

/// What a node of these settings, id and name, public key, and peer certificates publishes.
#[must_use]
pub fn record_of(
    settings: &crate::settings::Settings,
    (node_id, node_name): (&str, &str),
    public_key: &str,
    certificates: &certificates::Certificates,
) -> Map<String, Value> {
    let mut record = Map::new();
    record.insert("id".into(), json!(node_id));
    record.insert("name".into(), json!(node_name));
    record.insert("public_key".into(), json!(public_key));
    record.insert("peer_cert".into(), json!(certificates.own()));
    record.insert("address".into(), json!(peer_address(settings)));
    record.insert(
        "public_url".into(),
        json!(crate::server::public_url(settings)),
    );
    record.insert("session_domain".into(), json!(settings.session_domain));
    record.insert("roles".into(), json!(roles(settings)));
    record.insert("version".into(), json!(crate::server::VERSION.trim()));
    record.insert("max_sessions".into(), json!(settings.node_max_sessions));
    record.insert("gpu_slots".into(), json!(settings.node_gpu_slots));
    record
}

/// Write this node's record, keeping what an administrator set on it.
///
/// The first node of an empty registry approves itself and any other waits for approval, unless
/// it joined with a code, which approved it already. A node whose name changed, as a recreated
/// container's host name does, finds the records of its past names, each carrying its address or
/// key, and takes their place: the pool, approval, and joining time of the newest.
pub fn register_self(app: &App) {
    let cluster = &app.cluster;
    let path = match cluster.node_file(&cluster.node_id) {
        Ok(path) => path,
        Err(error) => {
            log::error!("Could not write this node's record: {error}");
            return;
        }
    };
    let by_right = members_by_right();
    for _attempt in 0..3 {
        let existing = match persistence::read_yaml(&path) {
            Ok(Value::Object(record)) => Some(record),
            _ => None,
        };
        let mut record = existing.clone().unwrap_or_default();
        for (key, value) in self_record(app) {
            record.insert(key, value);
        }
        match &existing {
            None => {
                let own = format!("{}.yml", cluster.node_id);
                let others: Vec<String> =
                    persistence::list_names(&cluster.cluster_path.join("nodes"))
                        .into_iter()
                        .filter(|name| *name != own)
                        .collect();
                let former = if by_right {
                    Vec::new()
                } else {
                    former_records(cluster, &record, &others)
                };
                if let Some(newest) = former.first() {
                    for key in ["approved", "pool", "joined_at"] {
                        if let Some(value) = newest.get(key) {
                            record.insert(key.into(), value.clone());
                        }
                    }
                }
                record
                    .entry("approved")
                    .or_insert(Value::Bool(by_right || others.is_empty()));
                let pool = if app.settings.node_pool.is_empty() {
                    DEFAULT_POOL
                } else {
                    &app.settings.node_pool
                };
                record.entry("pool").or_insert(json!(pool));
                record.entry("joined_at").or_insert(json!(now()));
                for past in &former {
                    if let Some(id) = past.get("id").and_then(Value::as_str)
                        && let Err(error) = cluster
                            .node_file(id)
                            .and_then(|path| persistence::remove(&path))
                    {
                        log::warn!("Could not remove the record of node {id}: {error}");
                    }
                }
            }
            Some(existing) if existing.get("public_key") != record.get("public_key") => {
                log::warn!(
                    "Taking over the record of node '{}' with a new key; a node still running under that name is replaced.",
                    cluster.node_id
                );
            }
            Some(_) => {}
        }
        if existing.as_ref() == Some(&record) {
            return;
        }
        match persistence::write_yaml(&path, &Value::Object(record)) {
            Ok(()) => return,
            Err(error) if error.to_string() == crate::store::CONFLICT => {}
            Err(error) => {
                log::error!("Could not write this node's record: {error}");
                return;
            }
        }
    }
    log::error!("Could not write this node's record: another node keeps changing it.");
}

/// Whether a node that can write the store is a member by that alone, as with a bucket.
#[must_use]
pub fn members_by_right() -> bool {
    crate::store::describe()["kind"] == "s3"
}

/// The records `names` hold when every one is this node's under an earlier name, newest first.
fn former_records(
    cluster: &Cluster,
    own: &Map<String, Value>,
    names: &[String],
) -> Vec<Map<String, Value>> {
    let mut found = Vec::new();
    let directory = cluster.cluster_path.join("nodes");
    for name in names {
        let Ok(Value::Object(past)) = persistence::read_yaml(&directory.join(name)) else {
            return Vec::new();
        };
        if past.get("id").and_then(Value::as_str) != Some(name.strip_suffix(".yml").unwrap_or(name))
        {
            return Vec::new();
        }
        if past.get("address") != own.get("address")
            && past.get("public_key") != own.get("public_key")
        {
            return Vec::new();
        }
        found.push(past);
    }
    if !found.is_empty() {
        let mut names: Vec<String> = found
            .iter()
            .map(|past| {
                past.get("name")
                    .filter(|name| users::truthy(Some(name)))
                    .or_else(|| past.get("id"))
                    .map(|name| {
                        name.as_str()
                            .map_or_else(|| name.to_string(), str::to_owned)
                    })
                    .unwrap_or_default()
            })
            .collect();
        names.sort();
        log::info!(
            "Node {} was known as {} before; taking that record over. SEALSKIN_NODE_NAME pins the name.",
            cluster.node_id,
            names.join(", ")
        );
    }
    let joined =
        |past: &Map<String, Value>| past.get("joined_at").and_then(Value::as_f64).unwrap_or(0.0);
    found.sort_by(|a, b| joined(b).total_cmp(&joined(a)));
    found
}

/// The written settings with a secret this node cannot open left out.
fn opened_settings(written: Map<String, Value>, store_key: &str) -> Map<String, Value> {
    let mut opened = written;
    for name in crate::settings::SECRET_SETTINGS {
        let Some(Value::Object(sealed)) = opened.get(*name) else {
            continue;
        };
        let what = format!("The cluster setting '{name}'");
        match crate::filecrypt::unwrap(store_key, sealed, &what)
            .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
        {
            Ok(text) => {
                opened.insert((*name).to_owned(), json!(text));
            }
            Err(why) => {
                log::error!("{why} This node runs on its own value.");
                opened.remove(*name);
            }
        }
    }
    opened
}

/// The cluster's written settings, as `cluster/settings.yml` holds them.
///
/// # Errors
///
/// A file that cannot be read or is not YAML: taken for none, it would undo what an administrator
/// turned off, and the next write would lose what it holds.
pub fn written_settings(cluster_path: &Path) -> std::io::Result<Map<String, Value>> {
    let path = cluster_path.join("settings.yml");
    match persistence::read_yaml(&path) {
        Ok(Value::Object(written)) => Ok(written),
        Ok(other) => {
            if users::truthy(Some(&other)) {
                log::error!("Ignoring {}: not a mapping.", path.display());
                persistence::note_unread(&path);
            }
            Ok(Map::new())
        }
        Err(error) => Err(std::io::Error::new(
            error.kind(),
            format!("{}: {error}", path.display()),
        )),
    }
}

/// The written settings a node runs on: the secrets it can open with `store_key`.
///
/// # Errors
///
/// As [`written_settings`].
pub fn settings_overrides(
    cluster_path: &Path,
    store_key: &str,
) -> std::io::Result<Map<String, Value>> {
    Ok(opened_settings(written_settings(cluster_path)?, store_key))
}

/// Read the cluster's records, lay its settings over this node's, put this node's own record back
/// if it is gone or another's, and rebuild the peer trust bundle.
pub fn apply_registry(app: &App) {
    let cluster = &app.cluster;
    cluster.reload();
    match settings_overrides(&cluster.cluster_path, &app.settings.store_key) {
        Ok(written) => app.settings.apply_overrides(&written),
        Err(error) => log::error!(
            "Could not read the cluster's settings; those read last stay in force: {error}"
        ),
    }
    let key = json!(app.key.public_pem());
    let own = cluster.node(&cluster.node_id);
    if own
        .as_ref()
        .is_some_and(|own| own.get("public_key") != Some(&key))
    {
        log::error!(
            "Another node registered under the name '{}'. Give every node its own SEALSKIN_NODE_NAME.",
            cluster.node_id
        );
    }
    if own.is_none_or(|own| own.get("public_key") != Some(&key)) {
        register_self(app);
        cluster.reload();
    }
    let mut trusted: Vec<String> = vec![cluster.certificates.own()];
    {
        let registry = cluster.registry();
        if let Some(store) = crate::store::remote()
            && let crate::store::Remote::Peer(keeper) = &store.remote
            && let Some(Value::String(address)) = registry
                .nodes
                .get(keeper.keeper())
                .and_then(|node| node.get("address"))
        {
            keeper.follow(address);
        }
        for (id, node) in &registry.nodes {
            if *id != cluster.node_id
                && users::truthy(node.get("approved"))
                && let Some(Value::String(pem)) = node.get("peer_cert")
                && !pem.is_empty()
            {
                trusted.push(pem.clone());
            }
        }
    }
    if cluster.certificates.write_trust(&trusted) {
        *cluster
            .client
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = None;
        reload_proxy(app);
    }
}

/// Have this node's running Caddy read its configuration again, as when the trust bundle changed.
fn reload_proxy(app: &App) {
    let Some(pid) = *app
        .cluster
        .proxy
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
    else {
        return;
    };
    let running = i32::try_from(pid)
        .is_ok_and(|pid| nix::sys::signal::kill(nix::unistd::Pid::from_raw(pid), None).is_ok());
    if !running {
        return;
    }
    let config = app.settings.caddyfile_path.clone();
    std::thread::spawn(move || {
        let reloaded = std::process::Command::new("caddy")
            .args([
                "reload",
                "--force",
                "--config",
                &config,
                "--adapter",
                "caddyfile",
            ])
            .stdin(std::process::Stdio::null())
            .output();
        match reloaded {
            Ok(output) if output.status.success() => {
                crate::log_as!("app.main", info, "Caddy reloaded its configuration.")
            }
            Ok(output) => crate::log_as!(
                "app.main",
                error,
                "Could not reload Caddy: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            ),
            Err(error) => crate::log_as!("app.main", error, "Could not reload Caddy: {error}"),
        }
    });
}

/// Whether a user's sessions may run in `pool`: not where their settings deny it, and in a
/// restricted pool only as an administrator or one of the users and groups it or their settings
/// name.
#[must_use]
pub fn may_use_pool(
    cluster: &Cluster,
    username: &str,
    is_admin: bool,
    effective: &Map<String, Value>,
    pool: &str,
) -> bool {
    let names = |value: Option<&Value>| -> Vec<String> {
        value
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .map(|item| {
                        item.as_str()
                            .map_or_else(|| item.to_string(), str::to_owned)
                    })
                    .collect()
            })
            .unwrap_or_default()
    };
    if names(effective.get("pools_denied"))
        .iter()
        .any(|denied| denied == pool)
    {
        return false;
    }
    let record = cluster.pool_record(pool);
    if !users::truthy(record.get("restricted")) || is_admin {
        return true;
    }
    let groups = names(effective.get("groups"));
    names(effective.get("pools"))
        .iter()
        .any(|named| named == pool)
        || record
            .get("users")
            .and_then(Value::as_array)
            .is_some_and(|named| named.iter().any(|name| name.as_str() == Some(username)))
        || names(record.get("groups"))
            .iter()
            .any(|group| groups.contains(group))
}

/// The ids of the approved nodes, of a role where one is named, and answering where asked.
#[must_use]
pub fn members(app: &App, role: Option<&str>, alive: bool) -> Vec<String> {
    let cluster = &app.cluster;
    let registry = cluster.registry();
    registry
        .nodes
        .iter()
        .filter(|(id, node)| {
            if !users::truthy(node.get("approved")) {
                return false;
            }
            if let Some(role) = role {
                let status = status_of(app, id);
                let held = status
                    .as_ref()
                    .and_then(|status| status.get("roles"))
                    .or_else(|| node.get("roles"));
                let holds = held
                    .and_then(Value::as_array)
                    .is_some_and(|roles| roles.iter().any(|held| held.as_str() == Some(role)));
                if !holds {
                    return false;
                }
            }
            !alive || cluster.is_alive(id)
        })
        .map(|(id, _)| id.clone())
        .collect()
}

/// The last known status of a node, this one's own being current.
#[must_use]
pub fn status_of(app: &App, node_id: &str) -> Option<Value> {
    if node_id == app.cluster.node_id {
        Some(local_status(app))
    } else {
        app.cluster.peer_status(node_id)
    }
}

/// The CPUs online, as `os.cpu_count()` counts them, whatever the cgroup allows.
fn cpu_count() -> usize {
    let online = std::fs::read_to_string("/sys/devices/system/cpu/online").unwrap_or_default();
    let count: usize = online
        .trim()
        .split(',')
        .filter(|range| !range.is_empty())
        .map(|range| match range.split_once('-') {
            Some((first, last)) => last
                .parse::<usize>()
                .ok()
                .zip(first.parse::<usize>().ok())
                .map_or(1, |(last, first)| last.saturating_sub(first) + 1),
            None => 1,
        })
        .sum();
    if count == 0 {
        std::thread::available_parallelism().map_or(1, std::num::NonZero::get)
    } else {
        count
    }
}

/// The one-minute load average.
fn load_average() -> f64 {
    std::fs::read_to_string("/proc/loadavg")
        .ok()
        .and_then(|text| {
            text.split_whitespace()
                .next()
                .and_then(|load| load.parse().ok())
        })
        .unwrap_or(0.0)
}

/// What this node tells the others about itself: its load, its sessions, and the VPN gateways it
/// holds for launches.
#[must_use]
pub fn local_status(app: &App) -> Value {
    let sessions: Vec<Value> =
        app.sessions
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .map(|(id, data)| {
                let gpu = data
                    .get("gpu_config")
                    .filter(|gpu| users::truthy(Some(gpu)));
                let vpn = data
                .get("vpn")
                .filter(|vpn| users::truthy(Some(vpn)))
                .map_or(Value::Null, |vpn| {
                    json!({ "profile": vpn.get("profile"), "endpoint": vpn.get("endpoint") })
                });
                json!({
                    "session_id": id,
                    "username": data.get("username"),
                    "app_id": data.get("provider_app_id"),
                    "app_name": data.get("app_name"),
                    "created_at": data.get("created_at"),
                    "gpu": gpu.is_some(),
                    "gpu_device": gpu.and_then(|gpu| gpu.get("device")),
                    "gpu_exclusive": users::truthy(data.get("gpu_exclusive")),
                    "is_collaboration": users::truthy(data.get("is_collaboration")),
                    "lab": users::truthy(data.get("lab")),
                    "vpn": vpn,
                })
            })
            .collect();
    let gpus: Vec<Value> = app
        .gpus
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .iter()
        .map(|gpu| json!({ "device": gpu.device, "name": gpu.model, "driver": gpu.driver, "type": gpu.kind() }))
        .collect();
    let mut status = json!({
        "id": app.node_id,
        "name": app.node_name,
        "version": app.version,
        "roles": roles(&app.settings),
        "cpus": cpu_count(),
        "load": load_average(),
        "gpus": gpus,
        "max_sessions": app.settings.node_max_sessions,
        "gpu_slots": app.settings.node_gpu_slots,
        "store_reachable": crate::store::remote().is_none_or(|store| store.reachable()),
        "sessions": sessions,
        "vpn": app.gateways.held(),
        "time": now(),
    });
    let gpu_note = app
        .gpu_note
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .clone();
    if !gpu_note.is_empty() {
        status["gpu_note"] = json!(gpu_note);
    }
    status["launching"] = json!(app.cluster.launching_on(&app.node_id));
    status
}

/// The sessions of a user across the cluster, an App Laboratory session not one of them.
#[must_use]
pub fn sessions_of(app: &App, username: &str) -> Vec<Value> {
    let mut found = Vec::new();
    for node_id in members(app, None, false) {
        let status = status_of(app, &node_id).unwrap_or(Value::Null);
        for session in status
            .get("sessions")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            if session.get("username").and_then(Value::as_str) == Some(username)
                && !users::truthy(session.get("lab"))
            {
                let mut session = session.clone();
                session["node"] = json!(node_id);
                found.push(session);
            }
        }
    }
    found
}

/// What the dashboard shows of a node.
#[must_use]
pub fn node_view(app: &App, node_id: &str, record: &Map<String, Value>) -> Value {
    let cluster = &app.cluster;
    let status = status_of(app, node_id).unwrap_or_else(|| json!({}));
    let peer = cluster.peers().get(node_id).cloned().unwrap_or_default();
    let sessions = status
        .get("sessions")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let held = |name: &str| {
        status
            .get(name)
            .cloned()
            .unwrap_or_else(|| record.get(name).cloned().unwrap_or(json!(0)))
    };
    let roles = status
        .get("roles")
        .filter(|roles| users::truthy(Some(roles)))
        .or_else(|| {
            record
                .get("roles")
                .filter(|roles| users::truthy(Some(roles)))
        })
        .cloned()
        .unwrap_or(json!([]));
    let pool = record
        .get("pool")
        .filter(|pool| users::truthy(Some(pool)))
        .cloned()
        .unwrap_or(json!(DEFAULT_POOL));
    let own = node_id == cluster.node_id;
    let mut view = json!({
        "id": node_id,
        "name": record.get("name"),
        "address": record.get("address"),
        "public_url": record.get("public_url"),
        "roles": roles,
        "pool": pool,
        "approved": users::truthy(record.get("approved")),
        "pending": !users::truthy(record.get("approved")) && !members_by_right(),
        "self": own,
        "alive": cluster.is_alive(node_id),
        "error": peer.error,
        "last_seen": if own || peer.seen == 0.0 { Value::Null } else { json!(peer.seen) },
        "version": status.get("version").filter(|version| users::truthy(Some(version))).or_else(|| record.get("version")),
        "cpus": status.get("cpus"),
        "load": status.get("load"),
        "gpus": status.get("gpus").filter(|gpus| users::truthy(Some(gpus))).cloned().unwrap_or(json!([])),
        "sessions": sessions.len(),
        "gpu_sessions": sessions.iter().filter(|session| users::truthy(session.get("gpu"))).count(),
        "max_sessions": held("max_sessions"),
        "gpu_slots": held("gpu_slots"),
        "store_reachable": status.get("store_reachable").cloned().unwrap_or(json!(true)),
    });
    if let Some(note) = status.get("gpu_note") {
        view["gpu_note"] = note.clone();
    }
    view
}

/// Why no node was chosen for a session: the status and the words of the refusal.
pub type Unplaced = (u16, String);

/// Whether a node's status leaves room for one more GPU session on a GPU of one of `kinds`, any
/// where `kinds` is empty: a GPU no session holds alone, and for an `exclusive` session one no
/// session uses. A status that gives no kind of its GPUs or no device of its sessions, as a node of
/// an earlier version sends, has its GPUs taken as of any kind and its GPU sessions counted
/// against all of them.
fn gpu_room(status: &Value, exclusive: bool, kinds: &[String]) -> bool {
    let listed = |name: &str| {
        status
            .get(name)
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
    };
    let gpus: Vec<Value> = listed("gpus")
        .into_iter()
        .filter(|gpu| {
            let kind = gpu.get("type");
            kinds.is_empty()
                || !users::truthy(kind)
                || kind
                    .and_then(Value::as_str)
                    .is_some_and(|kind| kinds.iter().any(|k| k == kind))
        })
        .collect();
    if gpus.is_empty() {
        return false;
    }
    let running: Vec<Value> = listed("sessions")
        .into_iter()
        .filter(|session| users::truthy(session.get("gpu")))
        .collect();
    let slots = status.get("gpu_slots").and_then(Value::as_u64).unwrap_or(0);
    if slots > 0 && running.len() as u64 >= slots {
        return false;
    }
    let alone_flag = |session: &Value| users::truthy(session.get("gpu_exclusive"));
    if running
        .iter()
        .any(|session| !users::truthy(session.get("gpu_device")))
    {
        let held_alone = running.iter().filter(|session| alone_flag(session)).count();
        return if exclusive {
            running.len() < gpus.len()
        } else {
            held_alone < gpus.len()
        };
    }
    let device = |value: &Value| value.get("gpu_device").map(crate::yaml::python_str);
    gpus.iter().any(|gpu| {
        let name = gpu.get("device").map(crate::yaml::python_str);
        let using = running.iter().filter(|session| device(session) == name);
        let mut using = using.peekable();
        let used = using.peek().is_some();
        !using.any(alone_flag) && !(exclusive && used)
    })
}

/// Seconds a launch this node placed may take to show in the status of the node it went to.
const REACHED: f64 = 0.5;

/// The sessions on a node and the launches under way there: those its status tells of, and those
/// this node placed there since. A node of an earlier version tells of none, so all that are
/// under way from here count there.
fn taken(app: &App, node_id: &str, status: &Value) -> Vec<Value> {
    let listed = |name: &str| {
        status
            .get(name)
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
    };
    let mut sessions = listed("sessions");
    sessions.extend(listed("launching"));
    if node_id != app.cluster.node_id {
        let told = status.get("launching").and_then(|_| {
            let peers = app.cluster.peers();
            peers.get(node_id).map(|peer| peer.seen - REACHED)
        });
        let placed = app.cluster.launches();
        sessions.extend(
            placed
                .held
                .iter()
                .filter(|held| held.node == node_id && told.is_none_or(|told| held.since > told))
                .map(|held| held.launch.clone()),
        );
    }
    sessions
}

/// [`choose_node`], with the launch counted on the node it names before another is placed.
///
/// # Errors
///
/// As [`choose_node`].
pub fn place(
    app: &Arc<App>,
    user: (&str, bool, &Map<String, Value>),
    home_name: Option<&str>,
    pool: Option<&str>,
    node: Option<&str>,
    gpu: Option<&[String]>,
) -> Result<(String, Launching), Unplaced> {
    let _turn = app
        .cluster
        .choosing
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    let chosen = choose_node(app, user, home_name, pool, node, gpu)?;
    let shares = user
        .2
        .get("gpu_share")
        .is_none_or(|share| users::truthy(Some(share)));
    let launching = Launching::on(app, &chosen, gpu.is_some(), !shares);
    Ok((chosen, launching))
}

/// The node a new session of a user starts on: the node a named home directory is on, else the
/// answering runtime node of a pool open to the user with room for the session, and where `gpu`
/// names the kinds of GPU it can use (any where it names none) a free GPU of one of them, with the
/// fewest sessions and launches under way per CPU, this one on a tie.
///
/// # Errors
///
/// 503 where the home's node is away or no node has room, 403 for a pool closed to the user, 409
/// where the named node or pool is not the home's.
pub fn choose_node(
    app: &App,
    user: (&str, bool, &Map<String, Value>),
    home_name: Option<&str>,
    pool: Option<&str>,
    node: Option<&str>,
    gpu: Option<&[String]>,
) -> Result<String, Unplaced> {
    let (username, is_admin, effective) = user;
    let cluster = &app.cluster;
    let held_by = home_name.and_then(|home| cluster.node_of_home(username, home));
    if let (Some(held_by), Some(home)) = (held_by.as_ref(), home_name)
        && let Some(record) = cluster.node(held_by)
    {
        let name = record
            .get("name")
            .map_or_else(|| held_by.clone(), crate::yaml::python_str);
        if !cluster.is_alive(held_by) {
            return Err((
                503,
                format!("Home directory '{home}' is on node '{name}', which is not answering."),
            ));
        }
        if node.is_some_and(|node| node != held_by)
            || pool.is_some_and(|pool| cluster.pool_of(held_by) != pool)
        {
            return Err((
                409,
                format!(
                    "Home directory '{home}' is on node '{name}', so a session with it starts there. Pick that node, move the directory, or use another."
                ),
            ));
        }
        return Ok(held_by.clone());
    }
    if let Some(pool) = pool
        && !may_use_pool(cluster, username, is_admin, effective, pool)
    {
        return Err((403, format!("Pool '{pool}' is not open to this account.")));
    }
    let exclusive = !effective
        .get("gpu_share")
        .is_none_or(|share| users::truthy(Some(share)));
    let mut candidates: Vec<(f64, u8, String)> = Vec::new();
    let mut short_of_gpu = false;
    for node_id in members(app, Some("runtime"), true) {
        if node.is_some_and(|node| node != node_id)
            || pool.is_some_and(|pool| cluster.pool_of(&node_id) != pool)
            || !may_use_pool(
                cluster,
                username,
                is_admin,
                effective,
                &cluster.pool_of(&node_id),
            )
        {
            continue;
        }
        let mut status = status_of(app, &node_id).unwrap_or(json!({}));
        let sessions = taken(app, &node_id, &status);
        let running = sessions.len();
        status["sessions"] = json!(sessions);
        let most = status
            .get("max_sessions")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        if most > 0 && running as u64 >= most {
            continue;
        }
        if let Some(kinds) = gpu
            && !gpu_room(&status, exclusive, kinds)
        {
            short_of_gpu = true;
            continue;
        }
        let cpus = status
            .get("cpus")
            .and_then(Value::as_f64)
            .filter(|cpus| *cpus >= 1.0)
            .unwrap_or(1.0);
        candidates.push((
            running as f64 / cpus,
            u8::from(node_id != cluster.node_id),
            node_id,
        ));
    }
    candidates
        .into_iter()
        .min_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)).then(a.2.cmp(&b.2)))
        .map(|(_, _, node_id)| node_id)
        .ok_or_else(|| {
            if short_of_gpu {
                let mut kinds: Vec<&String> = gpu.unwrap_or_default().iter().collect();
                kinds.sort();
                let named = kinds
                    .iter()
                    .map(|kind| {
                        crate::launch::GPU_KINDS
                            .iter()
                            .find(|(id, _)| id == kind)
                            .map_or(kind.as_str(), |(_, name)| name)
                    })
                    .collect::<Vec<_>>()
                    .join(" or ");
                let named = if named.is_empty() { named } else { named + " " };
                return (
                    503,
                    format!("No node open to this account has a free {named}GPU."),
                );
            }
            (
                503,
                "No node open to this account has room for the session.".to_owned(),
            )
        })
}

/// The key both sides of a join derive from the secret half of a join code.
pub(crate) fn join_key(secret: &str) -> Vec<u8> {
    aws_lc_rs::digest::digest(
        &aws_lc_rs::digest::SHA256,
        format!("sealskin-join {secret}").as_bytes(),
    )
    .as_ref()
    .to_vec()
}

/// The proof that the holder of `key` vouches for `record`.
pub(crate) fn proof(key: &[u8], record: &Value) -> String {
    let key = aws_lc_rs::hmac::Key::new(aws_lc_rs::hmac::HMAC_SHA256, key);
    let tag = aws_lc_rs::hmac::sign(&key, audit::python_dumps(record, true).as_bytes());
    hex(tag.as_ref())
}

/// Lower-case hexadecimal.
#[must_use]
pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn unhex(text: &str) -> Option<Vec<u8>> {
    if !text.len().is_multiple_of(2) {
        return None;
    }
    (0..text.len())
        .step_by(2)
        .map(|at| u8::from_str_radix(text.get(at..at + 2)?, 16).ok())
        .collect()
}

/// Issue a join code for one node, good for an hour: `{"code", "expires", "join_url"}`.
///
/// # Errors
///
/// The code's record could not be written.
pub fn create_join_code(app: &App, pool: &str) -> std::io::Result<Value> {
    let mut id = [0_u8; 6];
    aws_lc_rs::rand::fill(&mut id).map_err(|_| std::io::Error::other("no randomness"))?;
    let code_id = hex(&id);
    let secret = crate::application_keys::token_urlsafe(24);
    let expires = now() + JOIN_CODE_SECONDS;
    let pool = if pool.is_empty() { DEFAULT_POOL } else { pool };
    persistence::write_yaml(
        &app.cluster.join_file(&code_id)?,
        &json!({ "key": hex(&join_key(&secret)), "expires": expires, "pool": pool }),
    )?;
    Ok(json!({
        "code": format!("{code_id}.{secret}"),
        "expires": expires,
        "join_url": peer_address(&app.settings),
    }))
}

/// Why a join was refused.
#[derive(Debug)]
pub enum JoinRefused {
    /// An unknown, spent, or expired code, or a proof that does not verify.
    Invalid,
    /// The node's record could not be written.
    Failed(std::io::Error),
}

/// Admit the node a join request describes, once per code: the record of the node that keeps the
/// shared records, and the proof the joining node checks it with.
///
/// # Errors
///
/// [`JoinRefused::Invalid`] for a code that is not good or a proof that does not verify.
pub fn accept_join(
    app: &App,
    code_id: &str,
    record: &Map<String, Value>,
    given: &str,
) -> Result<Value, JoinRefused> {
    let cluster = &app.cluster;
    if code_id.is_empty() || !code_id.chars().all(char::is_alphanumeric) {
        return Err(JoinRefused::Invalid);
    }
    let Ok(path) = cluster.join_file(code_id) else {
        return Err(JoinRefused::Invalid);
    };
    let Ok(Value::Object(entry)) = persistence::read_yaml(&path) else {
        return Err(JoinRefused::Invalid);
    };
    let key = entry
        .get("key")
        .and_then(Value::as_str)
        .and_then(unhex)
        .ok_or(JoinRefused::Invalid)?;
    let node_id = record
        .get("id")
        .filter(|id| users::truthy(Some(id)))
        .map(|id| id.as_str().map_or_else(|| id.to_string(), str::to_owned))
        .unwrap_or_default();
    let expected = proof(&key, &Value::Object(record.clone()));
    let expired = entry.get("expires").and_then(Value::as_f64).unwrap_or(0.0) < now();
    let proven =
        aws_lc_rs::constant_time::verify_slices_are_equal(given.as_bytes(), expected.as_bytes())
            .is_ok();
    if expired
        || !proven
        || crate::server::node_id_for(&node_id) != node_id
        || node_id == cluster.node_id
    {
        return Err(JoinRefused::Invalid);
    }
    persistence::remove(&path).map_err(JoinRefused::Failed)?;
    let mut kept: Map<String, Value> = self_record(app)
        .keys()
        .map(|name| {
            (
                name.clone(),
                record.get(name).cloned().unwrap_or(Value::Null),
            )
        })
        .collect();
    let pool = entry
        .get("pool")
        .filter(|pool| users::truthy(Some(pool)))
        .cloned()
        .unwrap_or(json!(DEFAULT_POOL));
    kept.insert("approved".into(), json!(true));
    kept.insert("pool".into(), pool.clone());
    kept.insert("joined_at".into(), json!(now()));
    cluster
        .node_file(&node_id)
        .and_then(|path| persistence::write_yaml(&path, &Value::Object(kept.clone())))
        .map_err(JoinRefused::Failed)?;
    log::info!(
        "Node '{}' ({node_id}) joined with a join code.",
        kept.get("name").and_then(Value::as_str).unwrap_or_default()
    );
    audit::record(
        &app.settings.node_state_path,
        "node_joined",
        "",
        &[
            ("node", json!(node_id)),
            ("name", kept.get("name").cloned().unwrap_or(Value::Null)),
            ("pool", pool),
        ],
    );
    let keeper = Value::Object(keeper_record(app));
    Ok(json!({ "store_node": keeper, "proof": proof(&key, &keeper) }))
}

/// The record of the node that keeps the shared records: the one this node joined, as the
/// registry has it now, or this node.
fn keeper_record(app: &App) -> Map<String, Value> {
    let joined = Path::new(&app.settings.node_state_path).join("join.yml");
    let joined = persistence::read_yaml(&joined).unwrap_or_default();
    let Some(kept) = joined.get("store_node").and_then(Value::as_object) else {
        return self_record(app);
    };
    let mut keeper = kept.clone();
    let id = kept.get("id").and_then(Value::as_str).unwrap_or_default();
    if let Some(now) = app.cluster.node(id) {
        for (name, value) in &mut keeper {
            if let Some(current) = now.get(name) {
                value.clone_from(current);
            }
        }
    }
    keeper
}

/// Whether a node may write a shared object on this node, which keeps the store: a frontend
/// anything, a node that only runs sessions its own record, its usage, home directory locations,
/// and shared files.
#[must_use]
pub fn may_write(node: &Map<String, Value>, key: &str) -> bool {
    let holds = |role: &str| {
        node.get("roles")
            .and_then(Value::as_array)
            .is_some_and(|roles| roles.iter().any(|held| held.as_str() == Some(role)))
    };
    if holds("frontend") {
        return true;
    }
    let node_id = node.get("id").and_then(Value::as_str).unwrap_or_default();
    key == format!("cluster/nodes/{node_id}.yml")
        || (key.starts_with("cluster/usage/") && key.ends_with(&format!("/{node_id}.yml")))
        || key.starts_with("cluster/homes/")
        || key.starts_with("files/")
}

/// Record the home directories on this node that no record places yet, or that a record places
/// on a node that is gone.
pub fn adopt_local_homes(app: &App) {
    let cluster = &app.cluster;
    if !runs_sessions(&app.settings) || !cluster.is_approved(None) {
        return;
    }
    let storage = Path::new(&app.settings.storage_path);
    let Ok(entries) = std::fs::read_dir(storage) else {
        return;
    };
    let mut names: Vec<String> = entries
        .filter_map(Result::ok)
        .filter_map(|entry| entry.file_name().into_string().ok())
        .collect();
    names.sort();
    for username in names {
        let known = app
            .users
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&username)
            .is_some();
        if !known {
            continue;
        }
        for home in users::home_dirs(storage, &username) {
            if home.starts_with('_') {
                continue;
            }
            let holder = cluster.node_of_home(&username, &home);
            if holder
                .as_ref()
                .is_some_and(|holder| *holder == cluster.node_id || cluster.node(holder).is_some())
            {
                continue;
            }
            if let Some(holder) = &holder {
                log::info!(
                    "Taking over {username}'s home '{home}', recorded on node {holder}, which is gone."
                );
            }
            if let Err(error) = homes::record_home(
                &cluster.cluster_path,
                &username,
                &home,
                Some(&cluster.node_id),
            ) {
                log::warn!("Could not record {username}'s home '{home}': {error}");
            }
        }
    }
}

#[cfg(test)]
mod tests;
