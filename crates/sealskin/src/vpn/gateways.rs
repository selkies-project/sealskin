// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The gateways that carry sessions' traffic through a VPN profile on Docker, as the Python
//! server's `vpn` keeps them.
//!
//! A session that chose a profile and an endpoint starts on an internal network of its own (a
//! `/27` of `vpn_subnets`, [`attach`]), which has no route out, and which the gateway container
//! (`vpn_image`) of that profile and endpoint joins at
//! [`crate::provider::networks::INFRA_HOST`]: the gateway holds the one tunnel to the endpoint,
//! forwards each session's traffic into it and nowhere else, never from one session's network to
//! another's, and answers their DNS through it, so the sessions of one profile share no segment.
//! The server's own container joins the network to reach the session, the session's
//! `/etc/resolv.conf` names the gateway, and a one-shot helper from the same image, run in the
//! session's network namespace, points its default route at the gateway
//! ([`crate::provider::launch`]). Where the server joins it as a container on Docker, the network
//! is a macvlan one on a dummy link of its own: the host holds no address on it, and its frames
//! never cross a host bridge, whose `br_netfilter` would hand the sessions' routed packets to
//! Docker's rules for internal networks, which drop them before they reach the gateway; a kernel
//! without macvlan refuses the link, and the network is made again as a bridge. A server on the
//! host has no container to join with: the host gets a link of its own beside the containers'
//! ([`HOST_LINK`]), which forwards nothing and goes with the network. The server's
//! container, which inherits the host's `ip_forward`, is held to forwarding nothing
//! ([`SERVER_ENDPOINT`], [`SERVER_RULES`]), so it is no way out past the gateway. A gateway runs
//! on the server's network alone until sessions join it; one an earlier server started, on a
//! network shared by its sessions, is not given new ones.
//!
//! One gateway per profile and endpoint on a node carries every session that picked them, so a
//! provider's device limit is spent once per endpoint in use, and `max_tunnels` caps the gateways
//! of a profile across the deployment. A gateway starts with the first session that needs it and
//! stops with the last; its rendered files live under `node_state_path/vpn/<key>` while it runs.
//! [`Gateways`] holds what this node counts besides its sessions: the launches that acquired a
//! gateway and have not registered their session, and the gateways starting under a cap.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use hyper::{Method, StatusCode};
use serde_json::{Map, Value, json};

use super::render;
use super::{MESH_KINDS, mesh_egress, truthy};
use crate::docker::{self, Client, Failure, escaped, query};
use crate::provider::{INSTANCE_LABEL, LaunchError, Step};
use crate::server::App;

/// The label of every gateway container and network, and its value.
pub const MANAGED_LABEL: &str = "sealskin.managed-by";
/// The value of [`MANAGED_LABEL`] on a gateway.
pub const MANAGED_VALUE: &str = "sealskin-vpn";
/// The label that holds a gateway's key.
pub const KEY_LABEL: &str = "sealskin.vpn";
/// The label that holds a gateway's profile.
pub const PROFILE_LABEL: &str = "sealskin.vpn.profile";
/// The label that holds a gateway's endpoint.
pub const ENDPOINT_LABEL: &str = "sealskin.vpn.endpoint";
/// The start of the name of every gateway's container and network.
pub const NAME_PREFIX: &str = "sealskin-vpn-";
/// The label of a gateway that serves each session on a network of its own, and its value.
const LAYOUT_LABEL: (&str, &str) = ("sealskin.vpn.layout", "session-networks");
/// What the one-shot helpers run from the gateway image are labelled.
pub const HELPER_VALUE: &str = "sealskin-vpn-helper";
/// The gateway image's label that names the modes it runs in.
const MODES_LABEL: &str = "sealskin.modes";
/// Held while the gateway image is looked for and pulled, so launches side by side pull it once.
static PULL: std::sync::LazyLock<tokio::sync::Mutex<()>> =
    std::sync::LazyLock::new(Default::default);
/// The gateway images pulled again this run ([`ensure_image`]).
static RENEWED: std::sync::LazyLock<Mutex<std::collections::HashSet<String>>> =
    std::sync::LazyLock::new(Default::default);
/// Seconds a gateway gets to bring its tunnel up.
const HEALTHY_TIMEOUT: Duration = Duration::from_secs(120);

/// Set where the gateway image answers names on the networks it is joined to. Its dnsmasq binds an
/// address as the kernel announces it, which can be before the address has the local route `bind`
/// asks for, and a refused one is not tried again until another address comes or goes.
pub const NONLOCAL_BIND: &str = "net.ipv4.ip_nonlocal_bind";

/// The gateway's healthcheck, `vpn/Dockerfile`'s, given on create since Podman ignores an OCI
/// image's.
fn healthcheck() -> Value {
    json!({
        "Test": ["CMD", "/usr/local/bin/sealskin-vpn", "health"],
        "Interval": 15_000_000_000_u64,
        "Timeout": 5_000_000_000_u64,
        "StartPeriod": 90_000_000_000_u64,
        "StartInterval": 1_000_000_000_u64,
        "Retries": 3,
    })
}
/// Seconds a gateway no session references is left alone, while a launch may still claim it.
pub(super) const ORPHAN_GRACE: f64 = 90.0;
/// How long an unhealthy gateway is left to come back by itself, as OpenVPN does once its server
/// answers, before it is started again.
const RECOVERY: Duration = Duration::from_secs(120);
/// The wait after a gateway is started again until the next time, twice as long each time.
const MEND_FIRST: Duration = Duration::from_secs(60);
/// The longest such wait, which is OpenVPN's own between two tries.
const MEND_MAX: Duration = Duration::from_secs(300);
/// What another node's gateway reports as: its sessions are known, its health is not.
const REMOTE_STATE: &str = "running";
/// Seconds a capped start waits for the others' answers.
const CAP_POLL: Duration = Duration::from_secs(3);
/// How long a count waits for the profile's lease another node holds.
const CAP_WAIT: Duration = Duration::from_secs(5);
/// How the server's container joins a gateway's network: Docker turns forwarding off on its
/// interface there as it joins, and again whenever the container starts. Podman ignores it.
pub const SERVER_ENDPOINT: (&str, &str) = (
    "com.docker.network.endpoint.sysctls",
    "net.ipv4.conf.IFNAME.forwarding=0",
);
/// What the server's container is held to once it is on the sessions' networks, on every engine:
/// it forwards nothing. A container inherits the host's `ip_forward` and would carry a session's
/// packets past the gateway.
pub const SERVER_RULES: &str = "add table inet sealskin_server; add chain inet sealskin_server forward { type filter hook forward priority 0; policy drop; }";

/// Gives the host the link `$2` on a session's macvlan network, off the network's own dummy link
/// `$1`, at the address `$3`, for a server that runs on the host to reach the session by. It
/// forwards nothing before it has an address, whatever `ip_forward` says, so it is no way past the
/// gateway. The kernel removes it with the dummy link, which the engine removes with the network.
const HOST_LINK: &str = r#"set -eu
ip link show "$2" >/dev/null 2>&1 && exit 0
ip link add link "$1" name "$2" type macvlan mode bridge
trap 'ip link del "$2"' EXIT
echo 0 > "/sysctl/ipv4/conf/$2/forwarding"
[ ! -d /sysctl/ipv6 ] || echo 1 > "/sysctl/ipv6/conf/$2/disable_ipv6"
ip addr add "$3" dev "$2"
ip link set "$2" up
trap - EXIT"#;

/// What this node holds of its gateways besides its sessions' records.
#[derive(Default)]
pub struct Gateways {
    locks: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    /// Launches that acquired a gateway and have not registered their session yet, by key.
    in_flight: Mutex<HashMap<String, usize>>,
    /// Endpoints of each profile whose gateways this node is starting, which its cap counts too.
    starting: Mutex<HashMap<String, BTreeSet<String>>>,
    /// The profile and the endpoint of each key in `in_flight`.
    launching: Mutex<HashMap<String, (String, String)>>,
    /// Whether the server's namespace holds [`SERVER_RULES`].
    server_held: AtomicBool,
    /// The gateways sessions use that are down, by key.
    mending: Mutex<HashMap<String, Mending>>,
}

/// A gateway that is down while sessions use it: when it is started again next, and how long it
/// is left after that.
struct Mending {
    due: Instant,
    wait: Duration,
}

impl Gateways {
    /// Whether a gateway in this state is to be started again now: at once where it exited, after
    /// [`RECOVERY`] where it is unhealthy, and later each time while it does not stay up.
    fn mend_now(&self, key: &str, status: &str, health: Option<&str>, now: Instant) -> bool {
        let mut mending = self.mending.lock().unwrap_or_else(PoisonError::into_inner);
        let left_for = match (status, health) {
            ("exited" | "dead", _) => Duration::ZERO,
            ("running", Some("unhealthy")) => RECOVERY,
            ("running", Some("healthy")) => {
                mending.remove(key);
                return false;
            }
            _ => return false,
        };
        let entry = mending.entry(key.to_owned()).or_insert(Mending {
            due: now + left_for,
            wait: MEND_FIRST,
        });
        let first = entry.wait == MEND_FIRST;
        if now < entry.due && !(first && left_for.is_zero()) {
            return false;
        }
        entry.due = now + entry.wait;
        entry.wait = (entry.wait * 2).min(MEND_MAX);
        true
    }

    pub(super) fn lock(&self, key: &str) -> Arc<tokio::sync::Mutex<()>> {
        self.locks
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .entry(key.to_owned())
            .or_default()
            .clone()
    }

    /// How many launches of this node hold a gateway for a session not registered yet.
    #[must_use]
    pub fn in_flight(&self, key: &str) -> usize {
        self.in_flight
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(key)
            .copied()
            .unwrap_or(0)
    }

    /// Let go of the hold [`acquire`] took for a launch: its session is registered, or it gave up.
    pub fn launched(&self, key: Option<&str>) {
        let Some(key) = key.filter(|key| !key.is_empty()) else {
            return;
        };
        let mut in_flight = self
            .in_flight
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let left = in_flight.get(key).copied().unwrap_or(0).saturating_sub(1);
        if left > 0 {
            in_flight.insert(key.to_owned(), left);
        } else {
            in_flight.remove(key);
            self.launching
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .remove(key);
        }
    }

    fn hold(&self, key: &str, profile: &str, endpoint: &str) {
        *self
            .in_flight
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .entry(key.to_owned())
            .or_default() += 1;
        self.launching
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(key.to_owned(), (profile.to_owned(), endpoint.to_owned()));
    }

    /// The profile and the endpoint of each gateway of this node that is starting under a cap or
    /// that a launch holds, as the node reports them to the others.
    #[must_use]
    pub fn held(&self) -> Vec<Value> {
        let mut pairs: BTreeSet<(String, String)> = self
            .starting
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .flat_map(|(profile, endpoints)| {
                endpoints
                    .iter()
                    .map(|endpoint| (profile.clone(), endpoint.clone()))
            })
            .collect();
        pairs.extend(
            self.launching
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .values()
                .cloned(),
        );
        pairs
            .into_iter()
            .map(|(profile, endpoint)| json!({ "profile": profile, "endpoint": endpoint }))
            .collect()
    }

    /// Count a gateway about to start against its profile's `max_tunnels`, until its [`acquire`]
    /// ends; `up` are the profile's gateways up across the deployment, and `node_name` this node's
    /// name they report.
    ///
    /// # Errors
    ///
    /// What the 409 says where the gateways up and starting reach the cap.
    pub fn reserve(
        &self,
        record: &Map<String, Value>,
        endpoint: &Map<String, Value>,
        up: &[Value],
        node_name: &str,
    ) -> Result<(), String> {
        let cap = record
            .get("max_tunnels")
            .and_then(Value::as_i64)
            .unwrap_or(0);
        let here: BTreeSet<&str> = up
            .iter()
            .filter(|tunnel| tunnel["node"] == node_name)
            .filter_map(|tunnel| tunnel["endpoint"].as_str())
            .collect();
        let mut starting = self.starting.lock().unwrap_or_else(PoisonError::into_inner);
        let starting = starting.entry(text(record, "id")).or_default();
        let held = up.len()
            + starting
                .iter()
                .filter(|endpoint| !here.contains(endpoint.as_str()))
                .count();
        if cap > 0 && i64::try_from(held).unwrap_or(i64::MAX) >= cap {
            return Err(format!(
                "'{}' already has {held} of its {cap} connections up across the deployment; pick an endpoint in use, or try later.",
                text(record, "name")
            ));
        }
        starting.insert(text(endpoint, "id"));
        Ok(())
    }

    fn done_starting(&self, profile: &str, endpoint: &str) {
        if let Some(endpoints) = self
            .starting
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get_mut(profile)
        {
            endpoints.remove(endpoint);
        }
    }
}

pub(super) fn text(map: &Map<String, Value>, name: &str) -> String {
    map.get(name)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned()
}

pub(crate) fn name_of(key: &str) -> String {
    format!("{NAME_PREFIX}{key}")
}

fn files_dir(app: &App, key: &str) -> PathBuf {
    Path::new(&app.settings.node_state_path)
        .join("vpn")
        .join(key)
}

fn host(app: &App) -> crate::running::Host {
    app.running
        .host
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .clone()
}

/// How many of the sessions in `sessions` leave through a gateway.
#[must_use]
pub fn sessions_using(sessions: &Map<String, Value>, key: &str) -> usize {
    sessions
        .values()
        .filter(|session| session["vpn"]["key"].as_str() == Some(key))
        .count()
}

/// How many sessions and launches in progress of this node a gateway carries.
pub(super) fn in_use(app: &App, key: &str) -> usize {
    let sessions = sessions_using(
        &app.sessions.read().unwrap_or_else(PoisonError::into_inner),
        key,
    );
    sessions + app.gateways.in_flight(key)
}

fn refused(status: StatusCode, detail: impl Into<String>) -> LaunchError {
    LaunchError::Refused(status, detail.into())
}

/// The labels of a gateway.
fn labels(app: &App, key: &str, profile_id: &str, endpoint_id: &str) -> Value {
    json!({
        MANAGED_LABEL: MANAGED_VALUE,
        INSTANCE_LABEL: host(app).instance_name,
        KEY_LABEL: key,
        PROFILE_LABEL: profile_id,
        ENDPOINT_LABEL: endpoint_id,
        LAYOUT_LABEL.0: LAYOUT_LABEL.1,
    })
}

/// The reference this node runs the gateway image by, pulled through its mirror where it is not
/// here.
async fn local_image(client: &Client, app: &App, step: &Step) -> Result<String, Failure> {
    let reference = crate::registries::mirror(&app.settings.vpn_image, &app.settings.image_mirrors);
    if image(client, &reference).await?.is_none() {
        step("image", &[("image", &reference)]);
    }
    ensure_image(client, &reference, &app.settings.registry_auth_path).await?;
    Ok(reference)
}

/// The inspection of the image `reference`; none where it is not here.
async fn image(client: &Client, reference: &str) -> Result<Option<Value>, Failure> {
    let path = format!("/images/{}/json", escaped(reference));
    match client.call(Method::GET, &path, None).await {
        Ok(found) => Ok(Some(found)),
        Err(failure) if failure.not_found() => Ok(None),
        Err(failure) => Err(failure),
    }
}

/// Whether the gateway image `found` says it runs as a router ([`MODES_LABEL`]).
fn routes(found: &Value) -> bool {
    found["Config"]["Labels"][MODES_LABEL]
        .as_str()
        .is_some_and(|modes| modes.split(' ').any(|mode| mode == "router"))
}

/// Whether the gateway image `reference` is here and says it runs as a router.
pub async fn holds_router(client: &Client, reference: &str) -> bool {
    matches!(image(client, reference).await, Ok(Some(found)) if routes(&found))
}

/// Have the gateway image `reference` here: pulled where it is missing, and once a run where the
/// one here does not say it runs as a router, which an earlier release's under the same tag does
/// not. One that cannot be pulled again is used as it is.
///
/// # Errors
///
/// The engine's refusals; a missing image that cannot be pulled.
pub async fn ensure_image(
    client: &Client,
    reference: &str,
    registry_auth_path: &str,
) -> Result<(), Failure> {
    let _held = PULL.lock().await;
    match image(client, reference).await? {
        None => crate::provider::pull(client, reference, registry_auth_path).await,
        Some(found) if routes(&found) => Ok(()),
        Some(_) => {
            let first = RENEWED
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .insert(reference.to_owned());
            if first
                && let Err(failure) =
                    crate::provider::pull(client, reference, registry_auth_path).await
            {
                log::warn!(
                    "The gateway image {reference} here may be an earlier release's, and a newer one could not be pulled ({failure}); using it as it is."
                );
            }
            Ok(())
        }
    }
}

/// A helper from the gateway image run to its end in a network namespace, with `NET_ADMIN` where
/// asked; what it printed.
async fn helper(
    client: &Client,
    app: &App,
    image: &str,
    command: &[&str],
    network_mode: &str,
    admin: bool,
) -> Result<String, Failure> {
    let mut options = Map::new();
    options.insert("image".into(), json!(image));
    options.insert("command".into(), json!(command));
    options.insert("network_mode".into(), json!(network_mode));
    if admin {
        options.insert("cap_add".into(), json!(["NET_ADMIN"]));
    }
    options.insert(
        "labels".into(),
        crate::provider::helpers::labels(HELPER_VALUE, &host(app).instance_name),
    );
    crate::provider::run_once(client, &options).await
}

fn ipv4(address: &str) -> bool {
    address.parse::<std::net::Ipv4Addr>().is_ok()
}

/// The addresses of the node this server runs on, for a mesh gateway to hold its sessions off: a
/// gateway sees only its own namespace's, and a packet a session sends to one of the node's never
/// leaves the node. They are read by running the gateway image in the node's own namespace; what
/// `node_address` names is added to them, and answered alone where that run fails.
async fn own_addresses(client: &Client, app: &App, step: &Step) -> Vec<String> {
    let mut found = BTreeSet::new();
    let read = async {
        let image = local_image(client, app, step).await?;
        helper(client, app, &image, &["addresses"], "host", false).await
    };
    match read.await {
        Ok(output) => {
            found.extend(
                output
                    .lines()
                    .map(str::trim)
                    .filter(|line| super::is_address(line))
                    .map(str::to_owned),
            );
        }
        Err(failure) => log::warn!(
            "Could not read this node's own addresses ({failure}), so a mesh profile that leaves by this node holds its sessions off the private ranges and {} alone. A service this node listens on at another address outside them is reachable from such a session.",
            if app.settings.node_address.is_empty() {
                "no address of its own"
            } else {
                &app.settings.node_address
            }
        ),
    }
    // `node_address` is the `host:port` other nodes reach this one on; a name says nothing here.
    let node = app.settings.node_address.as_str();
    let node_host = node.rsplit_once(':').map_or(node, |(host, _)| host);
    let node_host = node_host.trim_matches(|ch| ch == '[' || ch == ']');
    if super::is_address(node_host) {
        found.insert(node_host.to_owned());
    }
    found.into_iter().filter(|address| ipv4(address)).collect()
}

/// Write a gateway's rendered files under the node's state; the folder.
fn write_files(
    app: &App,
    key: &str,
    files: &indexmap::IndexMap<String, String>,
) -> std::io::Result<PathBuf> {
    use std::os::unix::fs::{DirBuilderExt as _, PermissionsExt as _};
    let folder = files_dir(app, key);
    if let Some(parent) = folder.parent() {
        std::fs::create_dir_all(parent)?;
    }
    match std::fs::DirBuilder::new().mode(0o700).create(&folder) {
        Err(error) if error.kind() != std::io::ErrorKind::AlreadyExists => return Err(error),
        _ => {}
    }
    std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o700))?;
    for (name, content) in files {
        let path = folder.join(name);
        std::fs::write(&path, content)?;
        // The gateway runs as root and the session's resolv.conf is read by its user.
        let mode = if name == "resolv.conf" { 0o644 } else { 0o600 };
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode))?;
    }
    Ok(folder)
}

/// Remove the resolver files of the sessions behind the gateway of `key` that ended; one a launch
/// in progress wrote is left, and any for [`ORPHAN_GRACE`].
fn prune_resolvers(app: &App, key: &str) {
    let sessions = app.sessions.read().unwrap_or_else(PoisonError::into_inner);
    let folder = files_dir(app, key).join("sessions");
    for entry in std::fs::read_dir(&folder).into_iter().flatten().flatten() {
        let path = entry.path();
        let young = entry
            .metadata()
            .and_then(|found| found.modified())
            .ok()
            .and_then(|at| at.elapsed().ok())
            .is_some_and(|age| age.as_secs_f64() < ORPHAN_GRACE);
        let ended = path
            .file_stem()
            .and_then(|stem| stem.to_str())
            .is_some_and(|session| {
                !sessions.contains_key(session) && !crate::provider::networks::is_launching(session)
            });
        if ended && !young {
            let _ = std::fs::remove_file(path);
        }
    }
}

/// The file a session mounts as its `/etc/resolv.conf`, naming its gateway.
fn resolv_path(app: &App, key: &str, session_id: &str) -> PathBuf {
    files_dir(app, key)
        .join("sessions")
        .join(format!("{session_id}.conf"))
}

fn status_of(container: &Value) -> &str {
    container["State"]["Status"].as_str().unwrap_or_default()
}

fn health_of(container: &Value) -> Option<&str> {
    container["State"]["Health"]["Status"]
        .as_str()
        .filter(|health| !health.is_empty())
}

/// Whether a running container of the gateway image passes its health check: as the engine found,
/// or, until one that looks late at a container that starts ([`Client::checks_starts`]) has, by the
/// same check run from here.
pub(crate) async fn is_healthy(client: &Client, container: &Value) -> bool {
    let health = health_of(container);
    if health == Some("starting") && !client.checks_starts() {
        // After the image's own start interval: at first a container started again still has what
        // its last run marked healthy, and a gateway's rules are not in.
        tokio::time::sleep(Duration::from_secs(1)).await;
        let id = container["Id"].as_str().unwrap_or_default();
        return crate::provider::run_in(client, id, &["sealskin-vpn", "health"])
            .await
            .unwrap_or(false);
    }
    health == Some("healthy")
}

/// A container or a network by name or id, none where the engine has none.
async fn inspect(client: &Client, kind: &str, name: &str) -> Result<Option<Value>, Failure> {
    let path = if kind == "containers" {
        format!("/containers/{}/json", escaped(name))
    } else {
        format!("/{kind}/{}", escaped(name))
    };
    match client.call(Method::GET, &path, None).await {
        Ok(found) => Ok(Some(found)),
        Err(failure) if failure.not_found() => Ok(None),
        Err(failure) => Err(failure),
    }
}

/// The drivers a gateway's network is tried with, in order: macvlan first on Docker. Podman hangs
/// a macvlan network off the host's own interface whatever `internal` says, so it has a bridge
/// alone.
async fn sessions_drivers(client: &Client) -> &'static [&'static str] {
    if !client.is_podman().await {
        &["macvlan", "bridge"]
    } else {
        &["bridge"]
    }
}

/// Load [`SERVER_RULES`] into the server's container, once for its namespace, from the gateway
/// image run in it; never on the host network, whose forwarding every other container needs.
async fn hold_server(client: &Client, app: &App, step: &Step) -> Result<(), Failure> {
    let host = host(app);
    if app.gateways.server_held.load(Ordering::SeqCst) || host.network.as_deref() == Some("host") {
        return Ok(());
    }
    let image = local_image(client, app, step).await?;
    helper(
        client,
        app,
        &image,
        &["nft", SERVER_RULES],
        &format!("container:{}", host.instance_name),
        true,
    )
    .await?;
    app.gateways.server_held.store(true, Ordering::SeqCst);
    Ok(())
}

/// What docker-py posts to join the server's container to a gateway's network with
/// [`SERVER_ENDPOINT`].
fn server_join(instance: &str) -> Value {
    json!({
        "Container": instance,
        "EndpointConfig": { "DriverOpts": { SERVER_ENDPOINT.0: SERVER_ENDPOINT.1 } },
    })
}

/// What makes a session's internal network of `driver` on `subnet` for its gateway.
fn network_body(name: &str, driver: &str, subnet: &str, labels: &Value) -> Value {
    json!({
        "Name": name,
        "Driver": driver,
        "IPAM": crate::provider::networks::ipam(subnet),
        "Labels": labels,
        "Internal": true,
    })
}

/// Join the server's own container to a gateway's network, so it reaches the sessions there;
/// whether the server is a container on it.
async fn connect_server(client: &Client, app: &App, network_id: &str) -> Result<bool, Failure> {
    let host = host(app);
    // A container on the host's network can join no other.
    if host.instance_name.is_empty() || host.network.as_deref() == Some("host") {
        return Ok(false);
    }
    let body = server_join(&host.instance_name);
    match client
        .call(
            Method::POST,
            &format!("/networks/{}/connect", escaped(network_id)),
            Some(&body),
        )
        .await
    {
        Ok(_) => Ok(true),
        Err(failure) if failure.not_found() => {
            log::info!(
                "The server is not a container here; it reaches {} through the host.",
                body["Container"].as_str().unwrap_or_default()
            );
            Ok(false)
        }
        Err(failure) if failure.message.to_lowercase().contains("already exists") => Ok(true),
        Err(failure) => Err(failure),
    }
}

/// Give the host its link on a session's macvlan network ([`HOST_LINK`]), at the network's first
/// address, by the gateway image run in the host's namespace.
async fn link_host(
    client: &Client,
    app: &App,
    network: &Value,
    subnet: &str,
    step: &Step,
) -> Result<(), Failure> {
    let id: String = network["Id"]
        .as_str()
        .unwrap_or_default()
        .chars()
        .take(12)
        .collect();
    let address = crate::provider::networks::host_address(subnet).unwrap_or_default();
    let mut options = Map::new();
    options.insert("image".into(), json!(local_image(client, app, step).await?));
    options.insert(
        "command".into(),
        json!([
            "sh",
            "-c",
            HOST_LINK,
            "sh",
            format!("dm-{id}"),
            format!("sv-{id}"),
            address
        ]),
    );
    options.insert("network_mode".into(), json!("host"));
    options.insert("cap_add".into(), json!(["NET_ADMIN"]));
    // A container's own `/proc/sys` is read-only, and the link's settings are there.
    options.insert(
        "volumes".into(),
        json!({ "/proc/sys/net": { "bind": "/sysctl", "mode": "rw" } }),
    );
    options.insert(
        "labels".into(),
        crate::provider::helpers::labels(HELPER_VALUE, &host(app).instance_name),
    );
    match crate::provider::run_once(client, &options).await {
        Ok(_) => Ok(()),
        // The helper's own failure has no status; it is a refusal the network is made again for.
        Err(failure) => Err(Failure {
            status: failure.status.or(Some(StatusCode::INTERNAL_SERVER_ERROR)),
            ..failure
        }),
    }
}

/// Join the gateway of `key` at `address`, and the server, to a session's network: the server's
/// container, or the host where the server runs on it. A bridge gives the host an address itself.
/// Whether the server is a container on it.
async fn wire(
    client: &Client,
    app: &App,
    key: &str,
    name: &str,
    (subnet, address): (&str, &str),
    step: &Step,
) -> Result<bool, Failure> {
    use crate::provider::networks::join;
    join(client, name, &name_of(key), Some(address), json!({})).await?;
    let joined = connect_server(client, app, name).await?;
    if !joined
        && let Some(network) = inspect(client, "networks", name).await?
        && network["Driver"] == "macvlan"
    {
        link_host(client, app, &network, subnet, step).await?;
    }
    Ok(joined)
}

/// Stop and remove a gateway, its network, and its files; a part already gone is not an error.
async fn teardown(client: &Client, app: &App, key: &str) -> Result<(), Failure> {
    let name = name_of(key);
    if let Some(container) = inspect(client, "containers", &name).await? {
        let id = escaped(container["Id"].as_str().unwrap_or_default());
        // Docker kills what it removes by force. Podman first asks it to stop and waits 10 s for
        // that, which the gateway's shell does not heed.
        let _ = client
            .call(Method::POST, &format!("/containers/{id}/kill"), None)
            .await;
        let path = format!(
            "/containers/{id}?{}",
            query(&[("v", "True"), ("link", "False"), ("force", "True")])
        );
        match client.call(Method::DELETE, &path, None).await {
            Err(failure) if !failure.not_found() => return Err(failure),
            _ => {}
        }
    }
    if let Some(network) = inspect(client, "networks", &name).await? {
        let id = escaped(network["Id"].as_str().unwrap_or_default());
        let disconnect = |container: String| {
            let path = format!("/networks/{id}/disconnect");
            async move {
                let body = json!({ "Container": container, "Force": true });
                // A container already gone from the network is what this asks for.
                let _ = client.call(Method::POST, &path, Some(&body)).await;
            }
        };
        let instance = host(app).instance_name;
        if !instance.is_empty() {
            disconnect(instance).await;
        }
        let mut members = Vec::new();
        let mut gone = false;
        for member in network["Containers"]
            .as_object()
            .into_iter()
            .flatten()
            .map(|(id, _)| id)
        {
            match inspect(client, "containers", member).await? {
                Some(container) => {
                    members.push(container["Id"].as_str().unwrap_or(member).to_owned())
                }
                None => {
                    gone = true;
                    break;
                }
            }
        }
        // docker-py's list of the network's containers fails whole on one that is gone, and the
        // network is left for the next pass.
        if !gone {
            for member in members {
                disconnect(member).await;
            }
            match client
                .call(Method::DELETE, &format!("/networks/{id}"), None)
                .await
            {
                Err(failure) if !failure.not_found() => return Err(failure),
                _ => {}
            }
        }
    }
    let _ = crate::fsutil::remove_tree(files_dir(app, key)).await;
    Ok(())
}

/// Why a container of the gateway image did not come up, of the last lines it printed: an error of
/// `nft`'s, else the last line before the entrypoint's own about the status it ends with, which
/// only names a line of the script. What follows that one is the next attempt's, of a container the
/// engine has started again.
pub(crate) fn reason_of(lines: &[String]) -> Option<&str> {
    let ended = |line: &str| line.contains("] failed with status ");
    let end = lines
        .iter()
        .rposition(|line| ended(line))
        .unwrap_or(lines.len());
    let told = || {
        lines[..end]
            .iter()
            .map(|line| line.trim())
            .filter(|line| !line.is_empty() && !ended(line))
    };
    told()
        .rfind(|line| line.contains(": Error: "))
        .or_else(|| told().next_back())
        .or_else(|| lines.last().map(String::as_str))
}

/// Wait until a gateway's health check passes.
///
/// # Errors
///
/// 502 where the tunnel does not come up in [`HEALTHY_TIMEOUT`], with the gateway's last words.
async fn wait_healthy(
    client: &Client,
    container_id: &str,
    record: &Map<String, Value>,
    endpoint: &Map<String, Value>,
    key: &str,
) -> Result<(), LaunchError> {
    let deadline = Instant::now() + HEALTHY_TIMEOUT;
    let id = escaped(container_id);
    while Instant::now() < deadline {
        let container = client
            .call(Method::GET, &format!("/containers/{id}/json"), None)
            .await?;
        if is_healthy(client, &container).await {
            return Ok(());
        }
        if matches!(status_of(&container), "exited" | "dead") {
            break;
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
    let path = format!(
        "/containers/{id}/logs?{}",
        query(&[
            ("stderr", "1"),
            ("stdout", "1"),
            ("timestamps", "0"),
            ("follow", "0"),
            ("tail", "10")
        ])
    );
    let logged = async {
        let bytes = client
            .raw(Method::GET, &path, None, Duration::from_secs(60))
            .await?;
        // docker-py asks whether the container has a TTY once the logs answer.
        client
            .call(Method::GET, &format!("/containers/{id}/json"), None)
            .await?;
        Ok::<_, Failure>(bytes)
    };
    let last: Vec<String> = match logged.await {
        Ok(bytes) => String::from_utf8_lossy(&docker::demux(&bytes, true, true))
            .trim()
            .lines()
            .map(str::to_owned)
            .collect(),
        Err(_) => Vec::new(),
    };
    let reason = reason_of(&last).unwrap_or("no answer from the gateway");
    let (name, label) = (text(record, "name"), text(endpoint, "label"));
    log::error!(
        "VPN gateway {} for '{name}' ({label}) did not come up: {}",
        name_of(key),
        last.join(" | ")
    );
    Err(refused(
        StatusCode::BAD_GATEWAY,
        format!("The VPN '{name}' ({label}) did not connect: {reason}"),
    ))
}

/// Whether the gateway of a profile and an endpoint is up: a running one is waited for, one that
/// stopped is brought back in place while sessions use it, and torn down otherwise. One an
/// earlier server started, whose sessions share its network, takes no new session while it has
/// any, and is torn down once it has none.
///
/// # Errors
///
/// 409 for a gateway of an earlier server with sessions; 502 when its tunnel does not come back;
/// the engine's refusals.
async fn running(
    client: &Client,
    app: &App,
    record: &Map<String, Value>,
    endpoint: &Map<String, Value>,
    key: &str,
) -> Result<bool, LaunchError> {
    let name = name_of(key);
    let Some(existing) = inspect(client, "containers", &name).await? else {
        return Ok(false);
    };
    let id = existing["Id"].as_str().unwrap_or_default().to_owned();
    let existing = client
        .call(
            Method::GET,
            &format!("/containers/{}/json", escaped(&id)),
            None,
        )
        .await?;
    if existing["Config"]["Labels"][LAYOUT_LABEL.0] != LAYOUT_LABEL.1 {
        if in_use(app, key) > 0 {
            return Err(refused(
                StatusCode::CONFLICT,
                format!(
                    "The VPN '{}' ({}) still carries sessions started before this server was updated; it takes new ones once they end.",
                    text(record, "name"),
                    text(endpoint, "label")
                ),
            ));
        }
        log::info!("The VPN gateway {name} predates this server; starting it again.");
        teardown(client, app, key).await?;
        return Ok(false);
    }
    let status = status_of(&existing);
    let health = health_of(&existing);
    if status == "running" && matches!(health, Some("healthy" | "starting")) {
        if health == Some("starting") {
            wait_healthy(client, &id, record, endpoint, key).await?;
        }
        return Ok(true);
    }
    if in_use(app, key) > 0 {
        // Sessions sit behind it; rebuilding it would cut them off, so it is brought back in place.
        log::info!(
            "The VPN gateway {name} is {}; starting it again for the sessions on it.",
            if status == "running" {
                health.unwrap_or("unhealthy")
            } else {
                status
            }
        );
        start_apart(client, &existing).await?;
        wait_healthy(client, &id, record, endpoint, key).await?;
        rejoin(client, app, key, &existing["Id"]).await?;
        return Ok(true);
    }
    log::info!("The VPN gateway {name} is {status}; starting it again.");
    teardown(client, app, key).await?;
    Ok(false)
}

/// Make a gateway on the server's network (the engine's default bridge for a server on the host or
/// on the host's network, whose namespace takes none of the gateway's settings)
/// and start it; its container.
async fn make(
    client: &Client,
    app: &App,
    image: &str,
    key: &str,
    labels: &Value,
) -> Result<String, Failure> {
    let name = name_of(key);
    let folder = files_dir(app, key);
    let mut options = Map::new();
    options.insert("image".into(), json!(image));
    options.insert("name".into(), json!(name));
    options.insert("labels".into(), labels.clone());
    // dnsmasq sends the sessions' queries bound to the tunnel, for which it wants NET_RAW; Docker
    // grants that to every container, Podman to none.
    options.insert("cap_add".into(), json!(["NET_ADMIN", "NET_RAW"]));
    options.insert("devices".into(), json!(["/dev/net/tun:/dev/net/tun"]));
    options.insert("healthcheck".into(), healthcheck());
    // Loose reverse-path filtering, whatever the host hands down: the gateway's own queries and
    // health check leave by the tunnel while its main table's default stays on the egress network,
    // so their replies fail a strict check. Its rules hold each session to its own network's
    // addresses instead.
    options.insert(
        "sysctls".into(),
        json!({
            "net.ipv4.ip_forward": "1",
            "net.ipv6.conf.all.disable_ipv6": "1",
            "net.ipv4.conf.all.rp_filter": "2",
            NONLOCAL_BIND: "1",
        }),
    );
    options.insert(
        "environment".into(),
        json!({ "SESSIONS_NET": app.settings.vpn_subnets }),
    );
    options.insert(
        "volumes".into(),
        json!({ host(app).translate(&folder.to_string_lossy()): { "bind": "/run/sealskin-vpn", "mode": "ro" } }),
    );
    options.insert(
        "restart_policy".into(),
        json!({ "Name": "on-failure", "MaximumRetryCount": 5 }),
    );
    options.insert(
        "network".into(),
        json!(
            host(app)
                .network
                .filter(|network| network != "host")
                .unwrap_or_else(|| "bridge".into())
        ),
    );
    let (_, body) = crate::provider::create_body(&options).map_err(|why| Failure {
        status: None,
        message: why,
    })?;
    let created = client
        .call(
            Method::POST,
            &format!("/containers/create?{}", query(&[("name", &name)])),
            Some(&body),
        )
        .await?;
    let container_id = created["Id"].as_str().unwrap_or_default().to_owned();
    client
        .call(
            Method::GET,
            &format!("/containers/{}/json", escaped(&container_id)),
            None,
        )
        .await?;
    client
        .call(
            Method::POST,
            &format!("/containers/{}/start", escaped(&container_id)),
            None,
        )
        .await?;
    Ok(container_id)
}

/// Start a gateway again off its sessions' networks. It forwards from the moment it exists, so on
/// them it would pass what the sessions send out by the server's network until its rules are in.
async fn start_apart(client: &Client, container: &Value) -> Result<(), Failure> {
    let id = container["Id"].as_str().unwrap_or_default();
    let names = container["NetworkSettings"]["Networks"]
        .as_object()
        .into_iter()
        .flatten()
        .map(|(name, _)| name)
        .filter(|name| crate::provider::networks::is_vpn(name));
    for name in names {
        let path = format!("/networks/{}/disconnect", escaped(name));
        let body = json!({ "Container": id, "Force": true });
        match client.call(Method::POST, &path, Some(&body)).await {
            Err(failure) if !failure.not_found() => return Err(failure),
            _ => {}
        }
    }
    let path = if status_of(container) == "running" {
        format!(
            "/containers/{}/restart?{}",
            escaped(id),
            query(&[("t", "5")])
        )
    } else {
        format!("/containers/{}/start", escaped(id))
    };
    client.call(Method::POST, &path, None).await.map(drop)
}

/// Put the gateway of `key` on the networks of its sessions it is not on.
async fn rejoin(client: &Client, app: &App, key: &str, id: &Value) -> Result<(), Failure> {
    use crate::provider::networks;
    let wanted: Vec<String> = app
        .sessions
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .iter()
        .filter(|(_, session)| session["vpn"]["key"] == key)
        .map(|(session_id, _)| networks::vpn_name(session_id, key))
        .collect();
    let id = id.as_str().unwrap_or_default();
    let container = inspect(client, "containers", id).await?.unwrap_or_default();
    let on = &container["NetworkSettings"]["Networks"];
    for name in wanted.iter().filter(|name| on.get(name.as_str()).is_none()) {
        let Some(network) = inspect(client, "networks", name).await? else {
            continue;
        };
        let Some(address) = networks::subnets(&network)
            .first()
            .and_then(|subnet| networks::infra_address(subnet))
        else {
            continue;
        };
        networks::join(client, name, id, Some(&address), json!({})).await?;
        log::info!("The VPN gateway {} is on {name} again.", name_of(key));
    }
    Ok(())
}

/// Have the engine not start the container `name` of the gateway image again by itself: a gateway
/// on its sessions' networks, where [`mend`] starts it off them, or the sessions' router or a
/// resolver with the engine itself ([`crate::provider::networks`]).
pub(crate) async fn leave_down(client: &Client, name: &str) {
    let path = format!("/containers/{}/update", escaped(name));
    let body = json!({ "RestartPolicy": { "Name": "no", "MaximumRetryCount": 0 } });
    if let Err(failure) = client.call(Method::POST, &path, Some(&body)).await {
        log::warn!("The engine may start {name} again by itself: {failure}");
    }
}

/// Put a session on a network of its own behind the gateway of `key`, made where it is missing:
/// the gateway joins it at [`crate::provider::networks::INFRA_HOST`] and the server's container
/// joins it with forwarding off, and the session's resolver file names the gateway. What the
/// launch wires the session with: the gateway's key, the network, the gateway's address on it,
/// and the engine host's path of the file the session mounts as its `/etc/resolv.conf`.
///
/// # Errors
///
/// 500 with no `/27` left in `vpn_subnets`; the engine's refusals.
pub async fn attach(
    client: &Client,
    app: &App,
    key: &str,
    session_id: &str,
    step: &Step,
) -> Result<Value, LaunchError> {
    use crate::provider::networks;
    let host = host(app);
    let name = networks::vpn_name(session_id, key);
    let mut labels = networks::labels(&host, session_id);
    labels.insert(KEY_LABEL.into(), json!(key));
    let labels = Value::Object(labels);
    let drivers = sessions_drivers(client).await;
    leave_down(client, &name_of(key)).await;
    let mut gateway_ip = String::new();
    let mut server_joined = false;
    for (index, driver) in drivers.iter().enumerate() {
        let wired = async {
            let subnet = networks::make(
                client,
                &name,
                &app.settings.vpn_subnets,
                "vpn_subnets",
                |subnet| network_body(&name, driver, subnet, &labels),
            )
            .await?;
            let address = networks::infra_address(&subnet).unwrap_or_default();
            let joined = wire(client, app, key, &name, (&subnet, &address), step).await?;
            Ok::<_, Failure>((address, joined))
        };
        match wired.await {
            Ok((address, joined)) => {
                gateway_ip = address;
                server_joined = joined;
                break;
            }
            Err(failure) => {
                let path = format!("/networks/{}", escaped(&name));
                for member in [name_of(key), host.instance_name.clone()] {
                    let body = json!({ "Container": member, "Force": true });
                    let _ = client
                        .call(Method::POST, &format!("{path}/disconnect"), Some(&body))
                        .await;
                }
                let _ = client.call(Method::DELETE, &path, None).await;
                if failure.status.is_none() || index + 1 == drivers.len() {
                    return Err(networks::refused(failure));
                }
                log::warn!(
                    "The VPN gateway {} could not serve a {driver} network ({failure}); its sessions get a bridge.",
                    name_of(key)
                );
            }
        }
    }
    if server_joined {
        hold_server(client, app, step).await?;
    }
    let path = resolv_path(app, key, session_id);
    // Off the runtime's threads: the directory may be on storage shared across hosts.
    let (file, resolver) = (path.clone(), format!("nameserver {gateway_ip}\n"));
    crate::fsutil::joined(tokio::task::spawn_blocking(move || {
        write_resolver(&file, &resolver)
    }))
    .await
    .map_err(|error| LaunchError::Failed(error.to_string()))?;
    Ok(json!({
        "key": key,
        "network": name,
        "gateway_ip": gateway_ip,
        "resolv_conf": host.translate(&path.to_string_lossy()),
    }))
}

/// Write a session's resolver file, its directory first.
fn write_resolver(path: &Path, resolver: &str) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt as _;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(path, resolver)?;
    // The session's user reads it.
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o644))
}

/// Start the gateway of a profile and an endpoint, and wait for its tunnel.
async fn start(
    client: &Client,
    app: &App,
    record: &Map<String, Value>,
    endpoint: &Map<String, Value>,
    key: &str,
    step: &Step,
) -> Result<(), LaunchError> {
    let name = name_of(key);
    let image = local_image(client, app, step).await?;
    step(
        "vpn",
        &[
            ("vpn", &text(record, "name")),
            ("endpoint", &text(endpoint, "label")),
        ],
    );
    // Reading the node's addresses starts a container, and only a mesh profile that leaves by this
    // node has anything to hold its sessions off; the other kinds send every address down a tunnel.
    let held =
        if MESH_KINDS.contains(&text(record, "kind").as_str()) && mesh_egress(record) == "direct" {
            own_addresses(client, app, step).await
        } else {
            Vec::new()
        };
    let mut files = render::render(
        record,
        endpoint,
        "",
        &held,
        &app.node_id,
        &app.settings.store_key,
    )
    .map_err(|unusable| refused(StatusCode::SERVICE_UNAVAILABLE, unusable.0))?;
    // Each session's names the gateway on its own network ([`attach`]).
    files.shift_remove("resolv.conf");
    write_files(app, key, &files).map_err(|error| LaunchError::Failed(error.to_string()))?;
    let labels = labels(app, key, &text(record, "id"), &text(endpoint, "id"));
    let up = async {
        let container_id = make(client, app, &image, key, &labels).await?;
        wait_healthy(client, &container_id, record, endpoint, key).await
    }
    .await;
    if let Err(error) = up {
        let _ = teardown(client, app, key).await;
        return Err(error);
    }
    log::info!(
        "VPN gateway {name} is up for '{}' ({}).",
        text(record, "name"),
        text(endpoint, "label")
    );
    Ok(())
}

/// The gateways of a profile up across the deployment: this node's as the engine shows them, the
/// others' as their sessions report them.
pub async fn tunnels(app: &App, record: &Map<String, Value>) -> Vec<Value> {
    if let Some(kube) = crate::backend::kube(app) {
        return match kube {
            Ok(kube) => super::hubs::tunnels(app, kube, record).await,
            Err(_) => Vec::new(),
        };
    }
    let profile_id = text(record, "id");
    let node_name = app.node_name.clone();
    let sessions = app
        .sessions
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .clone();
    let mut tunnels = Vec::new();
    let gateways = match docker::client().await {
        Ok(client) => running_gateways(&client, &host(app).instance_name)
            .await
            .unwrap_or_default(),
        Err(_) => Vec::new(),
    };
    for container in gateways {
        let labels = &container["Config"]["Labels"];
        let status = status_of(&container);
        if labels[PROFILE_LABEL].as_str() != Some(profile_id.as_str()) || status != "running" {
            continue;
        }
        let endpoint_id = labels[ENDPOINT_LABEL].as_str().unwrap_or_default();
        tunnels.push(json!({
            "endpoint": endpoint_id,
            "label": label_of(record, endpoint_id),
            "node": node_name,
            "sessions": sessions_using(&sessions, labels[KEY_LABEL].as_str().unwrap_or_default()),
            "state": health_of(&container).unwrap_or(status),
        }));
    }
    tunnels.extend(remote_tunnels(app, record));
    tunnels
}

pub(super) fn label_of(record: &Map<String, Value>, endpoint_id: &str) -> String {
    super::endpoint_of(record, endpoint_id)
        .and_then(|endpoint| {
            endpoint
                .get("label")
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
        .unwrap_or_else(|| "?".into())
}

/// The gateways of a profile the other nodes report: those of their sessions, and those they
/// hold for a launch. A gateway there that just lost its last session is not counted, and its
/// health is not known.
pub(super) fn remote_tunnels(app: &App, record: &Map<String, Value>) -> Vec<Value> {
    let reports = crate::cluster::members(app, None, false)
        .into_iter()
        .filter(|node_id| *node_id != app.cluster.node_id)
        .map(|node_id| {
            let status = crate::cluster::status_of(app, &node_id).unwrap_or(Value::Null);
            (node_id, status)
        });
    reported(record, reports)
}

/// The gateways of a profile in what other nodes report, by node: an endpoint their sessions
/// leave through, with how many do, or one they hold for a launch, with none yet.
fn reported(
    record: &Map<String, Value>,
    reports: impl Iterator<Item = (String, Value)>,
) -> Vec<Value> {
    let profile_id = text(record, "id");
    let mut found = Vec::new();
    for (node_id, status) in reports {
        let mut counts: BTreeMap<String, usize> = BTreeMap::new();
        for session in status["sessions"].as_array().into_iter().flatten() {
            let using = &session["vpn"];
            if using["profile"].as_str() == Some(profile_id.as_str())
                && let Some(endpoint) = using["endpoint"].as_str().filter(|id| !id.is_empty())
            {
                *counts.entry(endpoint.to_owned()).or_default() += 1;
            }
        }
        for gateway in status["vpn"].as_array().into_iter().flatten() {
            if gateway["profile"].as_str() == Some(profile_id.as_str())
                && let Some(endpoint) = gateway["endpoint"].as_str().filter(|id| !id.is_empty())
            {
                counts.entry(endpoint.to_owned()).or_default();
            }
        }
        let node = status["name"]
            .as_str()
            .filter(|name| !name.is_empty())
            .unwrap_or(&node_id)
            .to_owned();
        for (endpoint, sessions) in counts {
            found.push(json!({
                "endpoint": endpoint,
                "label": label_of(record, &endpoint),
                "node": node,
                "sessions": sessions,
                "state": REMOTE_STATE,
            }));
        }
    }
    found
}

/// Count a profile's gateways across the deployment and reserve the place of one about to start;
/// a profile with no cap is not counted. In a cluster the count is made under the profile's lease
/// and from what the other nodes say now, so that it has the gateways they are starting; without
/// the lease, or an answer, from what is known of them.
pub(crate) async fn claim(
    app: &Arc<App>,
    record: &Map<String, Value>,
    endpoint: &Map<String, Value>,
) -> Result<(), LaunchError> {
    if !truthy(record.get("max_tunnels")) {
        return Ok(());
    }
    let lock = app.gateways.lock(&format!("cap/{}", text(record, "id")));
    let _held = lock.lock().await;
    let mut lease = None;
    if app.cluster.is_clustered() {
        let taken = if crate::store::remote().is_some_and(|store| !store.reachable()) {
            Err((503, "the store is away".to_owned()))
        } else {
            crate::cluster::lease::take(app, "vpn", &text(record, "id"), CAP_WAIT).await
        };
        match taken {
            Ok(held) => lease = Some(held),
            Err((_, why)) => log::warn!(
                "Counting the connections of '{}' without its lease: {why}",
                text(record, "name")
            ),
        }
        crate::cluster::peer::refresh_peers(app, CAP_POLL, true).await;
    }
    let up = tunnels(app, record).await;
    let reserved = app
        .gateways
        .reserve(record, endpoint, &up, &app.node_name)
        .map_err(|why| refused(StatusCode::CONFLICT, why));
    if let Some(lease) = lease {
        lease.release().await;
    }
    reserved
}

/// A launch's hold on a gateway, which counts it in use until the launch registers its session or
/// ends otherwise: let go when dropped, so a launch whose request goes away mid-way leaves no
/// count behind.
pub struct Hold {
    app: Arc<App>,
    key: String,
    /// Keeps the session's network and resolver file until its container is on them.
    _launching: crate::provider::networks::Launching,
}

impl Drop for Hold {
    fn drop(&mut self) {
        self.app.gateways.launched(Some(&self.key));
    }
}

/// The endpoints a start under a cap reserved, given back however the start ends.
struct Starting<'a> {
    gateways: &'a Gateways,
    profile: &'a str,
    endpoint: &'a str,
}

impl Drop for Starting<'_> {
    fn drop(&mut self) {
        self.gateways.done_starting(self.profile, self.endpoint);
    }
}

/// The gateway a session needs, started where it is not running, and the session's own network
/// behind it ([`attach`]): its `key`, `network`, `gateway_ip`, and `resolv_conf`, the engine host's
/// path of the file the session mounts as its `/etc/resolv.conf`; on Kubernetes, the spoke `who`
/// (the session, and a room's application after a colon) joins the profile's hub with
/// ([`super::hubs::acquire`]). And the hold that counts it in use until the caller registers the
/// session and drops it.
///
/// # Errors
///
/// 409 at the profile's cap or for a gateway an earlier server started that still has sessions,
/// 502 when the tunnel does not come up, 503 when the profile's secrets cannot be read, 500 with
/// no `/27` left; the engine's refusal.
pub async fn acquire(
    app: &Arc<App>,
    record: &Map<String, Value>,
    endpoint: &Map<String, Value>,
    who: &str,
    step: &Step,
) -> Result<(Value, Hold), LaunchError> {
    let (profile_id, endpoint_id) = (text(record, "id"), text(endpoint, "id"));
    let key = render::key_for(&profile_id, &endpoint_id);
    let lock = app.gateways.lock(&key);
    let _held = lock.lock().await;
    let starting = Starting {
        gateways: &app.gateways,
        profile: &profile_id,
        endpoint: &endpoint_id,
    };
    let session_id = who.split(':').next().unwrap_or(who);
    let launching = crate::provider::networks::Launching::of(session_id);
    let found = async {
        if let Some(kube) = crate::backend::kube(app) {
            let kube = kube.map_err(LaunchError::Failed)?;
            return super::hubs::acquire(app, kube, record, endpoint, who, step).await;
        }
        let client = docker::client().await.map_err(LaunchError::Failed)?;
        if !running(&client, app, record, endpoint, &key).await? {
            claim(app, record, endpoint).await?;
            start(&client, app, record, endpoint, &key, step).await?;
        }
        attach(&client, app, &key, session_id, step).await
    }
    .await;
    drop(starting);
    let info = found?;
    // Held until the launch registers its session, so a release in between leaves the gateway up.
    app.gateways.hold(&key, &profile_id, &endpoint_id);
    Ok((
        info,
        Hold {
            app: Arc::clone(app),
            key,
            _launching: launching,
        },
    ))
}

/// Let go of what a session held: its spoke on Kubernetes, and the gateway once no session or
/// launch of this node uses it.
pub async fn release(app: &App, vpn: &Value) {
    let Some(key) = vpn["key"].as_str().filter(|key| !key.is_empty()) else {
        return;
    };
    let lock = app.gateways.lock(key);
    let _held = lock.lock().await;
    if let Some(kube) = crate::backend::kube(app) {
        match kube {
            Ok(kube) => super::hubs::release(app, kube, vpn).await,
            Err(error) => log::error!("Could not release the VPN hub of {key}: {error}"),
        }
        return;
    }
    if in_use(app, key) > 0 {
        return;
    }
    let stopped = match docker::client().await {
        Ok(client) => teardown(&client, app, key)
            .await
            .map_err(|failure| failure.to_string()),
        Err(error) => Err(error),
    };
    if let Err(error) = stopped {
        log::error!("Could not stop the VPN gateway {}: {error}", name_of(key));
    }
}

/// This node's gateway containers, inspected as docker-py's `containers.list(all=True)` returns
/// them.
async fn running_gateways(client: &Client, instance: &str) -> Result<Vec<Value>, Failure> {
    let filters = json!({ "label": [format!("{MANAGED_LABEL}={MANAGED_VALUE}"), format!("{INSTANCE_LABEL}={instance}")] });
    let path = format!(
        "/containers/json?{}",
        query(&[
            ("limit", "-1"),
            ("all", "1"),
            ("size", "0"),
            ("trunc_cmd", "0"),
            ("filters", &crate::audit::python_json(&filters)),
        ])
    );
    let listed = client.call(Method::GET, &path, None).await?;
    let mut found = Vec::new();
    for summary in listed.as_array().into_iter().flatten() {
        let id = escaped(summary["Id"].as_str().unwrap_or_default());
        found.push(
            client
                .call(Method::GET, &format!("/containers/{id}/json"), None)
                .await?,
        );
    }
    Ok(found)
}

/// Keep the gateways of this node in step with its sessions: one no session or launch references
/// is stopped once it has been there for [`ORPHAN_GRACE`]; one that is down is brought back
/// ([`mend`]); and the server is on the network the sessions of an earlier server's gateway share.
pub async fn reconcile(app: &Arc<App>) {
    if let Some(kube) = crate::backend::kube(app) {
        match kube {
            Ok(kube) => super::hubs::reconcile(app, kube).await,
            Err(error) => {
                crate::log_as!("app.vpn_kube", warn, "Could not list the VPN hubs: {error}")
            }
        }
        return;
    }
    let listed = match docker::client().await {
        Ok(client) => running_gateways(&client, &host(app).instance_name)
            .await
            .map(|gateways| (client, gateways))
            .map_err(|failure| failure.to_string()),
        Err(error) => Err(error),
    };
    let (client, gateways) = match listed {
        Ok(listed) => listed,
        Err(error) => {
            log::warn!("Could not list the VPN gateways: {error}");
            return;
        }
    };
    if !gateways.is_empty() && host(app).network.is_some() {
        // A server started again over its gateways' networks is on them in a namespace of its own.
        if let Err(failure) = hold_server(&client, app, &|_: &str, _: &[(&str, &str)]| {}).await {
            log::error!(
                "Could not hold the server's container to forwarding nothing beside its VPN gateways: {failure}"
            );
        }
    }
    let cutoff = crate::running::now() - ORPHAN_GRACE;
    for container in gateways {
        let Some(key) = container["Config"]["Labels"][KEY_LABEL]
            .as_str()
            .filter(|key| !key.is_empty())
        else {
            continue;
        };
        let name = container["Name"]
            .as_str()
            .unwrap_or_default()
            .trim_start_matches('/');
        prune_resolvers(app, key);
        if in_use(app, key) == 0 {
            app.gateways
                .mending
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .remove(key);
            let created = container["Created"]
                .as_str()
                .and_then(crate::provider::epoch)
                .unwrap_or(f64::MAX);
            if created < cutoff {
                log::info!("Stopping the VPN gateway {name}, which no session uses.");
                release(app, &json!({ "key": key })).await;
            }
            continue;
        }
        if container["Config"]["Labels"][LAYOUT_LABEL.0] != LAYOUT_LABEL.1
            && let Err(failure) = rejoin_earlier(&client, app, name).await
        {
            log::error!("Could not join the sessions of the VPN gateway {name} again: {failure}");
        }
    }
}

/// Put the server's container on the network `name` of a gateway an earlier server started, which
/// its sessions share: an update makes the server's container anew, off every network but its own.
async fn rejoin_earlier(client: &Client, app: &App, name: &str) -> Result<(), Failure> {
    let host = host(app);
    if !crate::provider::networks::server_is_container(&host) {
        return Ok(());
    }
    let Some(network) = inspect(client, "networks", name).await? else {
        return Ok(());
    };
    let on = network["Containers"]
        .as_object()
        .into_iter()
        .flatten()
        .any(|(_, member)| member["Name"] == host.instance_name.as_str());
    if !on && connect_server(client, app, name).await? {
        log::info!("Joined {name} again, whose sessions started before this server was updated.");
    }
    Ok(())
}

/// Bring back the gateways of this node that exited or stay unhealthy with sessions on them, in
/// place, with the files they were rendered from ([`Gateways::mend_now`]), and put a healthy one
/// on the networks of its sessions it is not on. Whether one is coming up, to be looked at again
/// soon.
pub async fn mend(app: &Arc<App>) -> bool {
    let used = app
        .sessions
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .values()
        .any(|session| session["vpn"]["key"].is_string());
    if !used || crate::backend::kube(app).is_some() {
        return false;
    }
    let Ok(client) = docker::client().await else {
        return false;
    };
    let mut coming = false;
    let gateways = running_gateways(&client, &host(app).instance_name)
        .await
        .unwrap_or_default();
    for container in gateways {
        let Some(key) = container["Config"]["Labels"][KEY_LABEL]
            .as_str()
            .filter(|key| !key.is_empty() && in_use(app, key) > 0)
        else {
            continue;
        };
        let lock = app.gateways.lock(key);
        // A launch that holds it brings the gateway up itself.
        let Ok(_turn) = lock.try_lock() else {
            continue;
        };
        let (name, health) = (name_of(key), health_of(&container));
        let status = status_of(&container);
        let mended = if app.gateways.mend_now(key, status, health, Instant::now()) {
            log::info!(
                "Starting the VPN gateway {name} again for the sessions on it: it is {}.",
                if status == "running" {
                    "unhealthy"
                } else {
                    status
                }
            );
            coming = true;
            start_apart(&client, &container).await
        } else if status == "running" && is_healthy(&client, &container).await {
            if container["HostConfig"]["RestartPolicy"]["Name"] == "on-failure" {
                leave_down(&client, &name).await;
            }
            rejoin(&client, app, key, &container["Id"]).await
        } else {
            coming |= status == "running" && health == Some("starting");
            Ok(())
        };
        if let Err(failure) = mended {
            log::error!("Could not bring back the VPN gateway {name}: {failure}");
        }
    }
    coming
}

#[cfg(test)]
mod tests;
