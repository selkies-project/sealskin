// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! One Docker network per session, so no two sessions share a segment.
//!
//! A session's containers (a room's every application among them) start on an internal network of
//! their own, a `/27` of `session_subnets` with no route out of its own: a macvlan one on a dummy
//! link, as the VPN gateway's networks are, so a session's routed packets cross no host bridge
//! whose `br_netfilter` would hand them to Docker's cross-network drop, and the host holds no
//! address there, so its route to the range through the router is the one the server network's
//! containers reach the sessions by. A session holding root and
//! raw sockets then sees its own traffic alone, and an ARP or NDP reply it forges is heard by no
//! one but the server's and the router's interfaces on that network, which route no other
//! session's address through it. The server joins with forwarding off on its interface there
//! ([`crate::vpn::gateways::SERVER_ENDPOINT`], or its whole namespace held to it where the engine
//! ignores that, [`hold_server`]) to reach the session, and an internal network hands
//! out no default route, so the server's own stays where it was. Sessions get their own networks
//! only where all of that holds ([`layout`]): the server is a container on Docker and the engine
//! makes macvlan networks. Elsewhere (a server on the host, which cannot join an internal network
//! to reach them; Podman, or an engine without macvlan, whose session bridges the host would route
//! to itself, so the server network's containers would no longer reach the sessions) its sessions
//! share its network as before, not isolated from one another, which the log warns of once.
//!
//! What a session reached on the server's network it still reaches, and the internet too, through
//! the node's router ([`router_name`]), the gateway image run as `router` on the server's network
//! and at [`INFRA_HOST`] of every session's: the session's default route is the router, which
//! forwards its traffic out to the server's network and beyond, masqueraded, and nothing from one
//! session's network to another's. The session's names go to the router, by Docker's resolver or,
//! where that asks no server for it ([`Client::asks_named_servers`]), from the session itself. It
//! answers them as Docker does on the server's network, an address of another session refused, and
//! its relay carries UDP broadcast and multicast between the session's network and the server's. A
//! session whose template names DNS servers of its own asks a resolver of its own instead
//! ([`resolver_name`]), the gateway image run as `resolver` with those servers on the server's
//! network and the session's, which answers as Docker's resolver answers a container with them
//! there. A session on a VPN profile has an internal network of its own in `vpn_subnets` instead,
//! which its gateway joins at the same host.
//!
//! The networks go with the session's last running container; [`reconcile`] joins the server and
//! the router again after either was made anew, and removes the networks no running session
//! container uses, the router with the last of them. The engine starts neither the router nor a
//! resolver again once it is up: started with the engine itself, beside the server's container, one
//! could be given the address a compose file fixes for the server, whose start then fails for good.
//! The same pass starts one that ended, and runs as soon as one did ([`ended`]).

use std::sync::LazyLock;
use std::sync::atomic::{AtomicBool, Ordering};

use hyper::{Method, StatusCode};

use serde_json::{Map, Value, json};

use super::{INSTANCE_LABEL, LaunchError, MANAGED_BY_LABEL, SESSION_LABEL};
use crate::docker::{Client, Failure, escaped, query};
use crate::running::Host;
use crate::vpn::gateways::NONLOCAL_BIND;

/// The start of the name of every session's network.
pub const NAME_PREFIX: &str = "sealskin-session-";
/// What follows the session in the name of its network for a VPN profile.
const VPN_MARK: &str = "-vpn-";
/// The start of the name of a node's router.
const ROUTER_PREFIX: &str = "sealskin-router-";
/// The label that marks a node's router.
const ROUTER_LABEL: &str = "sealskin.router";
/// The start of the name of a session's resolver.
const RESOLVER_PREFIX: &str = "sealskin-resolver-";
/// The label that marks a session's resolver.
const RESOLVER_LABEL: &str = "sealskin.resolver";
/// The size of a session's network.
pub const BITS: u32 = 27;
/// The host of a session's network the router or the VPN gateway takes; the engine hands out the
/// upper half alone, so it stays free for one made anew.
pub const INFRA_HOST: u32 = 2;
/// Seconds a network with no running container may still belong to a launch in progress.
const GRACE_SECONDS: f64 = super::ORPHAN_GRACE;
/// Seconds within which a launch starts the container it made: one started later was started again.
/// Where the engine takes longer than that, the route is set twice, which changes nothing.
const LAUNCHED_SECONDS: f64 = 2.0;
/// Subnets tried for a network where the engine refuses one after another as taken.
const SUBNET_TRIES: u32 = 32;
/// Tries at removing a network whose containers are still being removed.
const REMOVE_TRIES: u32 = 10;
/// Seconds the router gets to be ready.
const ROUTER_SECONDS: u64 = 30;
/// Looks in a row that find the engine about to start it again, which end the wait: it fails as
/// soon as it starts.
const ROUTER_FALLS: u32 = 5;
/// Starts of it by the engine during the wait, which end it as well: an engine that takes seconds
/// to start a container is seldom found between two of them.
const ROUTER_RESTARTS: u64 = 3;

/// Held while a subnet is picked and its network made, so two launches never pick the same.
static PICK: LazyLock<tokio::sync::Mutex<()>> = LazyLock::new(Default::default);
/// Held while the router is made or started.
static ROUTER: LazyLock<tokio::sync::Mutex<()>> = LazyLock::new(Default::default);
/// Held for reading while a launch wires its session, from the router's start to the network it
/// joins, and for writing while [`reconcile`] removes the router: neither sees the other halfway.
static WIRING: LazyLock<tokio::sync::RwLock<()>> = LazyLock::new(Default::default);
/// Set once sessions were found to share the server's network, so it is warned of once.
static SHARED_LOGGED: AtomicBool = AtomicBool::new(false);
/// The `session_subnets` whose engine refused a macvlan network, so later sessions share the
/// server's network without trying again.
static NO_MACVLAN: LazyLock<std::sync::Mutex<std::collections::HashSet<String>>> =
    LazyLock::new(Default::default);
/// The host's route to each `session_subnets` as this server last set it: absent until the first
/// pass, then the router's address on the server's network it points at, or none where it was
/// removed.
static HOST_ROUTE: LazyLock<tokio::sync::Mutex<std::collections::HashMap<String, Option<String>>>> =
    LazyLock::new(Default::default);
/// The `session_subnets` the engine may not route on the host's network, as rootless Docker may not
/// where its own network namespace is apart from it: their route is left out.
static NO_HOST_ROUTE: LazyLock<std::sync::Mutex<std::collections::HashSet<String>>> =
    LazyLock::new(Default::default);

/// The start of a session's container [`route_again`] set the route for, by the container's id.
static ROUTED_AGAIN: LazyLock<tokio::sync::Mutex<std::collections::HashMap<String, Value>>> =
    LazyLock::new(Default::default);

/// The sessions that are silent though none of their links was down when [`raise_links`] looked:
/// not again until they answer.
static LOOKED_AT: LazyLock<std::sync::Mutex<std::collections::HashSet<String>>> =
    LazyLock::new(Default::default);

/// The sessions a launch is under way for, by how many: their networks wait for a container, for
/// as long as its image takes to arrive.
static LAUNCHING: LazyLock<std::sync::Mutex<std::collections::HashMap<String, usize>>> =
    LazyLock::new(Default::default);

fn launching() -> std::sync::MutexGuard<'static, std::collections::HashMap<String, usize>> {
    LAUNCHING
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// A launch of a session's container under way, until dropped: no pass takes the container, the
/// networks or the resolver file made for it for leftovers.
#[derive(Debug)]
pub struct Launching(String);

impl Clone for Launching {
    fn clone(&self) -> Self {
        Self::of(&self.0)
    }
}

impl Launching {
    /// The launch of a container for `session_id`.
    #[must_use]
    pub fn of(session_id: &str) -> Self {
        *launching().entry(session_id.to_owned()).or_default() += 1;
        Self(session_id.to_owned())
    }
}

impl Drop for Launching {
    fn drop(&mut self) {
        let mut launching = launching();
        if let Some(count) = launching.get_mut(&self.0) {
            *count -= 1;
            if *count == 0 {
                launching.remove(&self.0);
            }
        }
    }
}

/// Whether a launch is under way for `session_id`.
#[must_use]
pub fn is_launching(session_id: &str) -> bool {
    launching().contains_key(session_id)
}

/// The session a network's name holds.
fn session_of(name: &str) -> &str {
    let rest = name.strip_prefix(NAME_PREFIX).unwrap_or(name);
    rest.split_once(VPN_MARK)
        .map_or(rest, |(session, _)| session)
}

/// The `session_subnets` whose engine ignores [`crate::vpn::gateways::SERVER_ENDPOINT`] and whose
/// server's container holds [`crate::vpn::gateways::SERVER_RULES`] instead.
static SERVER_HELD: LazyLock<tokio::sync::Mutex<std::collections::HashSet<String>>> =
    LazyLock::new(Default::default);

/// Whether a container's labels mark it as a node's router or a session's resolver.
#[must_use]
pub fn is_infrastructure(labels: &Value) -> bool {
    [ROUTER_LABEL, RESOLVER_LABEL]
        .iter()
        .any(|label| labels.get(label).is_some())
}

/// The name of a session's network.
#[must_use]
pub fn name_of(session_id: &str) -> String {
    format!("{NAME_PREFIX}{session_id}")
}

/// The name of a session's network for the VPN gateway of `key`.
#[must_use]
pub fn vpn_name(session_id: &str, key: &str) -> String {
    format!("{NAME_PREFIX}{session_id}{VPN_MARK}{key}")
}

/// Whether `name` is of a session's network behind a VPN gateway.
#[must_use]
pub fn is_vpn(name: &str) -> bool {
    name.starts_with(NAME_PREFIX) && name.contains(VPN_MARK)
}

/// The name of a node's router.
#[must_use]
pub fn router_name(host: &Host) -> String {
    format!("{ROUTER_PREFIX}{}", host.instance_name)
}

/// The name of a session's resolver for the DNS servers `servers` (a room's applications may name
/// different ones).
#[must_use]
pub fn resolver_name(session_id: &str, servers: &[String]) -> String {
    // FNV-1a: a short, stable mark of the servers, no secret.
    let mark = servers
        .join(",")
        .bytes()
        .fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| {
            (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
        });
    format!("{RESOLVER_PREFIX}{session_id}-{:08x}", mark >> 32)
}

/// The session a resolver's name holds.
fn resolver_session(name: &str) -> Option<&str> {
    name.strip_prefix(RESOLVER_PREFIX)?
        .rsplit_once('-')
        .map(|(session, _)| session)
}

/// Whether the server runs in a container on a network of its own, which joins the sessions'.
#[must_use]
pub fn server_is_container(host: &Host) -> bool {
    host.network
        .as_deref()
        .is_some_and(|network| network != "host")
}

/// The server's own network, which the router sits on and forwards the sessions out through.
fn served_network(host: &Host) -> String {
    host.network.clone().unwrap_or_else(|| "bridge".into())
}

/// What `session_subnets` says for no range: the word, or nothing, which a container whose init is
/// s6 (the `LinuxServer` image) never hands the server, as it drops a variable set empty.
pub const NO_RANGE: &str = "none";

/// The range of `session_subnets`, empty where it names none.
#[must_use]
pub fn pool_of(setting: &str) -> &str {
    let range = setting.trim();
    if range.eq_ignore_ascii_case(NO_RANGE) {
        ""
    } else {
        range
    }
}

/// Where a node's sessions run, by what it has: on networks of their own (macvlan, the router, the
/// host's route) only where `session_subnets` is set, the server is a container, the engine is
/// Docker and has not refused a macvlan network; else on the server's network, for the reason
/// given, as before, so nothing a container there reached in a session is lost.
///
/// # Errors
///
/// Why the sessions share the server's network.
pub fn layout(
    pool: &str,
    server_in_container: bool,
    podman: bool,
    no_macvlan: bool,
) -> Result<(), &'static str> {
    if pool_of(pool).is_empty() {
        Err("SEALSKIN_SESSION_SUBNETS names no range")
    } else if !server_in_container {
        Err(
            "this server runs on the host, not in a container, and cannot join a session's internal network",
        )
    } else if podman {
        Err(
            "the engine is Podman, whose session networks would be bridges the host routes to itself, cutting the server network's other containers off the sessions",
        )
    } else if no_macvlan {
        Err(
            "the engine made no macvlan network, and on bridges the host routes to itself the server network's other containers would not reach the sessions",
        )
    } else {
        Ok(())
    }
}

/// Say once that the sessions share the server's network: a warning with the reason where networks
/// of their own were asked for, else how to ask for them.
fn shared(asked: bool, why: &str) {
    if SHARED_LOGGED.swap(true, Ordering::SeqCst) {
        return;
    }
    if asked {
        log::warn!(
            "Sessions share the server's network and are not isolated from one another: {why}."
        );
    } else {
        log::info!(
            "Sessions run on the server's network, the default. On Docker, SEALSKIN_SESSION_SUBNETS gives each a network of its own."
        );
    }
}

/// Whether this node's sessions get networks of their own ([`layout`]); said once where not.
pub async fn isolated(client: &Client, host: &Host, router: &Router<'_>) -> bool {
    let podman = server_is_container(host) && client.is_podman().await;
    match layout(
        router.pool,
        server_is_container(host),
        podman,
        NO_MACVLAN
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .contains(router.pool),
    ) {
        Ok(()) => true,
        Err(why) => {
            shared(!pool_of(router.pool).is_empty(), why);
            false
        }
    }
}

fn ipv4(subnet: &str) -> Option<(u32, u32)> {
    let (address, prefix) = subnet.split_once('/')?;
    let address: std::net::Ipv4Addr = address.parse().ok()?;
    Some((u32::from(address), prefix.parse().ok()?))
}

/// The address of [`INFRA_HOST`] on `subnet`.
#[must_use]
pub fn infra_address(subnet: &str) -> Option<String> {
    let (base, _) = ipv4(subnet)?;
    Some(std::net::Ipv4Addr::from(base + INFRA_HOST).to_string())
}

/// The first address of a session's network with its prefix, for the host itself.
#[must_use]
pub fn host_address(subnet: &str) -> Option<String> {
    let (base, prefix) = ipv4(subnet)?;
    Some(format!("{}/{prefix}", std::net::Ipv4Addr::from(base + 1)))
}

/// A network's addresses on `subnet`, those the engine hands out the upper half of it.
#[must_use]
pub fn ipam(subnet: &str) -> Value {
    let (base, prefix) = ipv4(subnet).unwrap_or((0, BITS));
    let half = prefix + 1;
    let upper = base + (1 << (32 - half));
    json!({
        "Driver": "default",
        "Config": [{ "Subnet": subnet, "IPRange": format!("{}/{half}", std::net::Ipv4Addr::from(upper)) }],
    })
}

/// The labels of a session's network.
#[must_use]
pub fn labels(host: &Host, session_id: &str) -> Map<String, Value> {
    let mut labels = Map::new();
    labels.insert(MANAGED_BY_LABEL.into(), json!("sealskin"));
    labels.insert(INSTANCE_LABEL.into(), json!(host.instance_name));
    labels.insert(SESSION_LABEL.into(), json!(session_id));
    labels
}

/// What makes a session's own internal network of `driver` on `subnet`.
fn network_body(name: &str, subnet: &str, host: &Host, session_id: &str, driver: &str) -> Value {
    json!({
        "Name": name,
        "Driver": driver,
        "IPAM": ipam(subnet),
        "Labels": labels(host, session_id),
        "Internal": true,
    })
}

/// What joins the server's container to a session's network: forwarding off on its interface
/// there, so it reaches the session but forwards nothing between two sessions' networks.
fn server_join(instance: &str) -> Value {
    let (option, value) = crate::vpn::gateways::SERVER_ENDPOINT;
    json!({
        "Container": instance,
        "EndpointConfig": { "DriverOpts": { option: value } },
    })
}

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

/// The IPv4 subnets of a network as an inspection shows them.
pub fn subnets(network: &Value) -> Vec<String> {
    network["IPAM"]["Config"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|config| config["Subnet"].as_str())
        .filter(|subnet| ipv4(subnet).is_some())
        .map(str::to_owned)
        .collect()
}

/// Every subnet the engine's networks hold.
async fn used_subnets(client: &Client) -> Result<Vec<String>, Failure> {
    let path = format!("/networks?{}", query(&[("filters", "{}")]));
    let networks = client.call(Method::GET, &path, None).await?;
    Ok(networks
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|network| {
            network["IPAM"]["Config"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|config| config["Subnet"].as_str().map(str::to_owned))
        })
        .collect())
}

/// A session's network `name`, made on the first free `/27` of `pool` (the setting `setting`) by
/// the body `body` gives for a subnet where it is missing; its subnet.
///
/// # Errors
///
/// No `/27` left in the pool; the engine's refusals.
pub async fn make(
    client: &Client,
    name: &str,
    pool: &str,
    setting: &str,
    body: impl Fn(&str) -> Value,
) -> Result<String, Failure> {
    let _pick = PICK.lock().await;
    if let Some(found) = inspect(client, "networks", name).await? {
        return Ok(subnets(&found).into_iter().next().unwrap_or_default());
    }
    let mut used = used_subnets(client).await?;
    let mut refused: Option<Failure> = None;
    for _ in 0..SUBNET_TRIES {
        let subnet = crate::vpn::render::free_block(pool, &used, BITS, setting).map_err(|why| {
            refused.take().unwrap_or(Failure {
                status: None,
                message: why,
            })
        })?;
        match client
            .call(Method::POST, "/networks/create", Some(&body(&subnet)))
            .await
        {
            Ok(_) => return Ok(subnet),
            Err(failure) if is_taken(&failure) => {
                refused = Some(failure);
                used.push(subnet);
            }
            Err(failure) => return Err(failure),
        }
    }
    Err(refused.unwrap_or(Failure {
        status: None,
        message: format!("No network could be made in {setting} ({pool})."),
    }))
}

/// Whether the engine refused a network for its subnet, which something its networks do not show
/// holds: Podman looks at the host's links too (another user's Podman, or a bridge one left
/// behind), and another server may have taken it since they were listed.
fn is_taken(failure: &Failure) -> bool {
    let message = failure.message.to_lowercase();
    failure.status.is_some()
        && (message.contains("already used on the host") || message.contains("pool overlaps"))
}

/// Whether the engine refused a network or a link on one because it, or its kernel, has no macvlan
/// or none of the dummy links its internal macvlan networks hang off; any other refusal is one
/// network's, though Docker names macvlan in it as well ("failed to create the macvlan port: ").
#[must_use]
pub fn lacks_macvlan(failure: &Failure) -> bool {
    let message = failure.message.to_lowercase();
    failure.status.is_some()
        && (message.contains("not supported") || message.contains("plugin \"macvlan\""))
}

/// What a launch is refused with where its network fails.
#[must_use]
pub fn refused(failure: Failure) -> LaunchError {
    LaunchError::Refused(StatusCode::INTERNAL_SERVER_ERROR, failure.message)
}

/// Join `container` to `network`, at `address` where one is given, with what `endpoint` adds;
/// whether it joined now rather than being on it already.
///
/// # Errors
///
/// The engine's refusals.
pub async fn join(
    client: &Client,
    network: &str,
    container: &str,
    address: Option<&str>,
    endpoint: Value,
) -> Result<bool, Failure> {
    let mut config = endpoint;
    if let Some(address) = address {
        config["IPAMConfig"] = json!({ "IPv4Address": address });
    }
    let body = json!({ "Container": container, "EndpointConfig": config });
    let path = format!("/networks/{}/connect", escaped(network));
    match client.call(Method::POST, &path, Some(&body)).await {
        Ok(_) => Ok(true),
        Err(failure) if failure.message.to_lowercase().contains("already exists") => Ok(false),
        Err(failure) => Err(failure),
    }
}

async fn join_server(client: &Client, host: &Host, network: &str) -> Result<bool, Failure> {
    let body = server_join(&host.instance_name);
    join(
        client,
        network,
        &host.instance_name,
        None,
        body["EndpointConfig"].clone(),
    )
    .await
}

/// Hold the server's container to forwarding nothing where the engine does not turn forwarding off
/// on its interface on a session's network ([`Client::sets_endpoint_sysctls`]): it inherits the
/// host's `ip_forward`, and is on every session's network, so a session that sends a frame for
/// another's address to it would have it carried there. The rules are loaded once for its
/// namespace, from the gateway image run in it.
async fn hold_server(client: &Client, host: &Host, router: &Router<'_>) -> Result<(), Failure> {
    if client.sets_endpoint_sysctls() || !server_is_container(host) {
        return Ok(());
    }
    let mut held = SERVER_HELD.lock().await;
    if held.contains(router.pool) {
        return Ok(());
    }
    let mut options = Map::new();
    options.insert("image".into(), json!(router.image));
    options.insert(
        "command".into(),
        json!(["nft", crate::vpn::gateways::SERVER_RULES]),
    );
    options.insert(
        "network_mode".into(),
        json!(format!("container:{}", host.instance_name)),
    );
    options.insert("cap_add".into(), json!(["NET_ADMIN"]));
    options.insert(
        "labels".into(),
        super::helpers::labels(crate::vpn::gateways::HELPER_VALUE, &host.instance_name),
    );
    super::run_once(client, &options).await?;
    held.insert(router.pool.to_owned());
    Ok(())
}

async fn disconnect(client: &Client, network: &str, container: &str) {
    let path = format!("/networks/{}/disconnect", escaped(network));
    let body = json!({ "Container": container, "Force": true });
    // A container already gone from the network is what this asks for.
    let _ = client.call(Method::POST, &path, Some(&body)).await;
}

/// What the router is made from: its image, the credential its pull takes, and the sessions'
/// range it forwards from.
pub struct Router<'a> {
    /// The gateway image as this node pulls it.
    pub image: &'a str,
    /// `registry_auth_path`.
    pub registry_auth_path: &'a str,
    /// The range of `session_subnets` ([`pool_of`]).
    pub pool: &'a str,
}

/// What a session on its own network is wired with: the network, the router's address on it (the
/// session's default route), and the address the session asks its names of.
#[derive(Debug, PartialEq, Eq)]
pub struct Own {
    /// The session's network.
    pub network: String,
    /// The router's address on it, which is the session's default route.
    pub via: String,
    /// The router's address, or the session's resolver's where its template names DNS servers.
    pub resolver: String,
}

/// The node's router, made or started where it is not running. Its relay opens packet sockets, so
/// it holds `NET_RAW` besides `NET_ADMIN`.
async fn ensure_router(client: &Client, host: &Host, router: &Router<'_>) -> Result<(), Failure> {
    let _held = ROUTER.lock().await;
    let mut more = Map::new();
    more.insert("cap_add".into(), json!(["NET_ADMIN", "NET_RAW"]));
    more.insert(
        "sysctls".into(),
        json!({ "net.ipv4.ip_forward": "1", NONLOCAL_BIND: "1" }),
    );
    let name = router_name(host);
    infrastructure(client, host, router, &name, "router", ROUTER_LABEL, more).await
}

/// Whether the engine is starting a container that ended again, which it calls running.
fn is_restarting(container: &Value) -> bool {
    container["State"]["Restarting"] == true
}

/// Wait until the container `id` (`name`), run from the gateway image `image`, passes its health
/// check.
async fn up(client: &Client, id: &str, name: &str, image: &str) -> Result<(), Failure> {
    let mut falls = 0;
    let mut before = None;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(ROUTER_SECONDS);
    while std::time::Instant::now() < deadline {
        let found = inspect(client, "containers", id).await?.unwrap_or_default();
        let restarts = found["RestartCount"].as_u64().unwrap_or_default();
        let restarts = restarts.saturating_sub(*before.get_or_insert(restarts));
        falls = if is_restarting(&found) { falls + 1 } else { 0 };
        if falls == 0 && crate::vpn::gateways::is_healthy(client, &found).await {
            return Ok(());
        }
        if falls == ROUTER_FALLS
            || restarts >= ROUTER_RESTARTS
            || found["State"]["Running"] == false && found.get("State").is_some()
        {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
    }
    let why = if crate::vpn::gateways::holds_router(client, image).await {
        let why = reason(client, id).await;
        // What `nft` says of a kernel that takes no rules names no cause.
        if why.contains(": Error: ") {
            format!(
                "this host's kernel has no nftables, or lacks a part of it the router needs ({why})"
            )
        } else {
            why
        }
    } else {
        format!(
            "the gateway image {image} here is an earlier release's, which has no router; pull this release's"
        )
    };
    Err(Failure {
        status: None,
        message: format!(
            "{name} did not come up: {why}. Sessions on networks of their own need it; SEALSKIN_SESSION_SUBNETS={NO_RANGE} keeps them on the server's network, not isolated from one another."
        ),
    })
}

/// Why a container of the gateway image did not come up, as it printed.
async fn reason(client: &Client, id: &str) -> String {
    let path = format!(
        "/containers/{}/logs?{}",
        escaped(id),
        query(&[("stderr", "1"), ("stdout", "1"), ("tail", "10")])
    );
    let printed = client
        .raw(Method::GET, &path, None, std::time::Duration::from_secs(10))
        .await
        .unwrap_or_default();
    let lines: Vec<String> = String::from_utf8_lossy(&crate::docker::demux(&printed, true, true))
        .lines()
        .map(str::to_owned)
        .collect();
    crate::vpn::gateways::reason_of(&lines)
        .unwrap_or("it says nothing of why")
        .trim_end_matches('.')
        .to_owned()
}

/// Start a container that stopped: its id; none where it was removed instead, since the engine
/// starts none that was on a session's network removed meanwhile.
async fn start_again(
    client: &Client,
    name: &str,
    found: &Value,
) -> Result<Option<String>, Failure> {
    let id = found["Id"].as_str().unwrap_or_default().to_owned();
    let path = format!("/containers/{}/start", escaped(&id));
    match client.call(Method::POST, &path, None).await {
        Ok(_) => Ok(Some(id)),
        Err(failure)
            if failure.message.contains("network") && failure.message.contains("not found") =>
        {
            log::info!("Making {name} anew: {failure}");
            remove_container(client, name).await?;
            Ok(None)
        }
        Err(failure) => Err(failure),
    }
}

/// A container of the gateway image running `mode` on the server's network, labelled `label`,
/// with `more` options: started where it stopped, made where it is missing, and waited for, as is
/// one that is coming up already. Once it is up the engine leaves it down
/// ([`crate::vpn::gateways::leave_down`]).
async fn infrastructure(
    client: &Client,
    host: &Host,
    router: &Router<'_>,
    name: &str,
    mode: &str,
    label: &str,
    more: Map<String, Value>,
) -> Result<(), Failure> {
    let stopped = match inspect(client, "containers", name).await? {
        Some(found) if found["State"]["Running"] == true => {
            if is_restarting(&found) || found["State"]["Health"]["Status"] == "starting" {
                up(client, name, name, router.image).await?;
            }
            if found["HostConfig"]["RestartPolicy"]["Name"] != "no" {
                crate::vpn::gateways::leave_down(client, name).await;
            }
            return Ok(());
        }
        Some(found) => start_again(client, name, &found).await?,
        None => None,
    };
    let id = match stopped {
        Some(id) => id,
        None => {
            crate::vpn::gateways::ensure_image(client, router.image, router.registry_auth_path)
                .await
                .map_err(|failure| Failure {
                    message: format!(
                        "The gateway image {}, which runs the router of the sessions' own networks, could not be pulled: {}",
                        router.image, failure.message
                    ),
                    ..failure
                })?;
            let mut options = more;
            options.insert("image".into(), json!(router.image));
            options.insert("name".into(), json!(name));
            options.insert("command".into(), json!([mode]));
            options.insert("detach".into(), json!(true));
            let mut labels = labels(host, "");
            labels.shift_remove(SESSION_LABEL);
            labels.insert(label.into(), json!(mode));
            options.insert("labels".into(), Value::Object(labels));
            options.insert("environment".into(), json!({ "SESSIONS_NET": router.pool }));
            options.insert("network".into(), json!(served_network(host)));
            options.insert("restart_policy".into(), json!({ "Name": "unless-stopped" }));
            made_once(client, name, &options).await?
        }
    };
    up(client, &id, name, router.image).await?;
    crate::vpn::gateways::leave_down(client, name).await;
    Ok(())
}

/// Make and start the container `name`, or take the one the engine is still making for a request
/// it left unanswered (one that took longer than a call may, or a server that ended meanwhile): it
/// refuses the name, and shows no container of it, until that one is made or given up.
async fn made_once(
    client: &Client,
    name: &str,
    options: &Map<String, Value>,
) -> Result<String, Failure> {
    for _ in 0..ROUTER_SECONDS {
        match super::run_container(client, options).await {
            Err(failure)
                if failure.status == Some(StatusCode::CONFLICT)
                    && failure.message.contains("already in use") => {}
            other => return other,
        }
        if let Some(found) = inspect(client, "containers", name).await?
            && let Some(id) = start_again(client, name, &found).await?
        {
            return Ok(id);
        }
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
    }
    Err(Failure {
        status: None,
        message: format!(
            "Docker is still making {name} for an earlier launch; try again in a minute."
        ),
    })
}

/// The address of the session's resolver for `servers` on its network `network`, made and joined
/// there where it is missing, at the first free host below the engine's range.
async fn ensure_resolver(
    client: &Client,
    host: &Host,
    router: &Router<'_>,
    session_id: &str,
    network: &str,
    servers: &[String],
) -> Result<String, Failure> {
    let name = resolver_name(session_id, servers);
    let found = inspect(client, "networks", network)
        .await?
        .unwrap_or_default();
    let members: Vec<(&str, &str)> = found["Containers"]
        .as_object()
        .into_iter()
        .flatten()
        .map(|(_, endpoint)| {
            let address = endpoint["IPv4Address"].as_str().unwrap_or_default();
            (
                endpoint["Name"].as_str().unwrap_or_default(),
                address.split('/').next().unwrap_or_default(),
            )
        })
        .collect();
    if let Some((_, address)) = members.iter().find(|(member, _)| *member == name) {
        return Ok((*address).to_owned());
    }
    let mut more = Map::new();
    more.insert("dns".into(), json!(servers));
    more.insert("sysctls".into(), json!({ NONLOCAL_BIND: "1" }));
    infrastructure(
        client,
        host,
        router,
        &name,
        "resolver",
        RESOLVER_LABEL,
        more,
    )
    .await?;
    let subnet = subnets(&found).into_iter().next().unwrap_or_default();
    let (base, prefix) = ipv4(&subnet).unwrap_or((0, BITS));
    let fixed = 1u32 << (32 - prefix - 1);
    let address = (INFRA_HOST + 1..fixed)
        .map(|host| std::net::Ipv4Addr::from(base + host).to_string())
        .find(|candidate| !members.iter().any(|(_, used)| used == candidate))
        .ok_or_else(|| Failure {
            status: None,
            message: format!("{network} has no address left for {name}."),
        })?;
    join(client, network, &name, Some(&address), json!({})).await?;
    Ok(address)
}

/// The session's own internal network, made where it is missing and joined by the router (its
/// default route), the session's resolver where its template names DNS servers (`servers`), and
/// the server; none where the pool is empty or the server runs on the host, where sessions keep
/// to the server's network.
///
/// # Errors
///
/// 500 where `session_subnets` has no `/27` left, or the router does not come up; the engine's
/// refusals.
pub async fn ensure(
    client: &Client,
    host: &Host,
    session_id: &str,
    servers: &[String],
    router: &Router<'_>,
) -> Result<Option<Own>, LaunchError> {
    if !isolated(client, host, router).await {
        return Ok(None);
    }
    let _wiring = WIRING.read().await;
    ensure_router(client, host, router).await.map_err(refused)?;
    let name = name_of(session_id);
    // Docker makes the dummy link a macvlan network hangs off as it makes the network, and the
    // macvlan link itself as a container joins it: a kernel without either refuses there.
    let wired = async {
        let subnet = make(client, &name, router.pool, "session_subnets", |subnet| {
            network_body(&name, subnet, host, session_id, "macvlan")
        })
        .await?;
        let via = infra_address(&subnet).unwrap_or_default();
        join(client, &name, &router_name(host), Some(&via), json!({})).await?;
        hold_server(client, host, router).await?;
        join_server(client, host, &name).await?;
        sync_host_route(client, host, router).await;
        let resolver = if servers.is_empty() {
            via.clone()
        } else {
            ensure_resolver(client, host, router, session_id, &name, servers).await?
        };
        Ok(Own {
            network: name.clone(),
            via,
            resolver,
        })
    }
    .await;
    match wired {
        Ok(own) => Ok(Some(own)),
        Err(failure) => {
            let _ = release_network(client, host, &name).await;
            if lacks_macvlan(&failure) {
                Ok(no_macvlan(&name, router.pool, &failure))
            } else {
                // Never a reason to put this session, and every later one, beside the others.
                Err(refused(failure))
            }
        }
    }
}

/// The engine refused the macvlan network `name` (`failure`): this and later sessions of `pool`
/// share the server's network.
fn no_macvlan(name: &str, pool: &str, failure: &Failure) -> Option<Own> {
    log::warn!("The session network {name} could not be made a macvlan network ({failure}).");
    NO_MACVLAN
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .insert(pool.to_owned());
    shared(
        true,
        layout("x", true, false, true).err().unwrap_or_default(),
    );
    None
}

/// The running containers of a session on a network, several in a room, as an inspection shows
/// them: the infrastructure on it (the server, the router, a VPN gateway), which carries no
/// session's label, aside.
async fn running_on(client: &Client, host: &Host, network: &Value) -> Result<Vec<Value>, Failure> {
    let router = router_name(host);
    let mut running = Vec::new();
    for (id, endpoint) in network["Containers"].as_object().into_iter().flatten() {
        let name = endpoint["Name"].as_str().unwrap_or_default();
        if name == host.instance_name
            || name == router
            || name.starts_with(RESOLVER_PREFIX)
            || name.starts_with(crate::vpn::gateways::NAME_PREFIX)
        {
            continue;
        }
        if let Some(container) = inspect(client, "containers", id).await?
            && container["State"]["Running"] == true
            && container["Config"]["Labels"][SESSION_LABEL]
                .as_str()
                .is_some_and(|session| !session.is_empty())
        {
            running.push(container);
        }
    }
    Ok(running)
}

/// Set a session container's default route again, to the router or to its VPN gateway, whichever
/// its network holds, where it was started again since the launch set it: the container came back
/// with its network namespace made anew, and the engine gives it no route on an internal network.
async fn route_again(
    client: &Client,
    host: &Host,
    router: &Router<'_>,
    network: &Value,
    container: &Value,
) {
    let at = |time: &Value| time.as_str().and_then(super::epoch).unwrap_or_default();
    let started = &container["State"]["StartedAt"];
    let launched = at(started) - at(&container["Created"]) < LAUNCHED_SECONDS;
    let id = container["Id"].as_str().unwrap_or_default();
    let mut routed = ROUTED_AGAIN.lock().await;
    if launched || routed.get(id) == Some(started) {
        return;
    }
    let infrastructure = subnets(network).first().and_then(|net| infra_address(net));
    let via = infrastructure.unwrap_or_default();
    let name = container["Name"].as_str().unwrap_or(id);
    // The launch named the session's resolver to the engine. One behind a VPN mounts a file that
    // names its gateway, which the helper leaves as it is.
    let resolver = container["HostConfig"]["Dns"][0].as_str().unwrap_or(&via);
    let own = Own {
        network: network["Name"].as_str().unwrap_or_default().to_owned(),
        via: via.clone(),
        resolver: resolver.to_owned(),
    };
    match super::route_to(client, id, router.image, &own, &host.instance_name).await {
        Ok(_) => {
            log::info!("Routed {name} through {via} again, which was started again.");
            routed.insert(id.to_owned(), started.clone());
        }
        Err(failure) => {
            log::warn!("Could not route {name} again, which was started again: {failure}")
        }
    }
}

/// Remove a session's network once none of its containers runs: everything on it is taken off
/// first, and a removal the engine is still finishing is waited for.
async fn release_network(client: &Client, host: &Host, name: &str) -> Result<(), Failure> {
    for _ in 0..REMOVE_TRIES {
        let Some(network) = inspect(client, "networks", name).await? else {
            return Ok(());
        };
        if !running_on(client, host, &network).await?.is_empty() {
            return Ok(());
        }
        for (id, endpoint) in network["Containers"].as_object().into_iter().flatten() {
            if endpoint["Name"]
                .as_str()
                .is_some_and(|member| member.starts_with(RESOLVER_PREFIX))
            {
                remove_container(client, id).await?;
            } else {
                disconnect(client, name, id).await;
            }
        }
        // A router or gateway that stopped is on the network unlisted, and the engine would start
        // it no more once the network is gone.
        let carrier = name.split_once(VPN_MARK).map_or_else(
            || router_name(host),
            |(_, key)| crate::vpn::gateways::name_of(key),
        );
        let listed = network["Containers"]
            .as_object()
            .into_iter()
            .flatten()
            .any(|(_, endpoint)| endpoint["Name"] == carrier.as_str());
        if !listed {
            disconnect(client, name, &carrier).await;
        }
        if server_is_container(host) {
            disconnect(client, name, &host.instance_name).await;
        }
        match client
            .call(
                Method::DELETE,
                &format!("/networks/{}", escaped(name)),
                None,
            )
            .await
        {
            Ok(_) => return Ok(()),
            Err(failure) if failure.not_found() => return Ok(()),
            Err(_) => tokio::time::sleep(std::time::Duration::from_millis(300)).await,
        }
    }
    log::warn!("{name} is still in use; the next reconcile removes it.");
    Ok(())
}

/// This server's session networks, all of a session's where one is named.
async fn listed(
    client: &Client,
    host: &Host,
    session_id: Option<&str>,
) -> Result<Vec<String>, Failure> {
    let mut wanted = vec![
        format!("{INSTANCE_LABEL}={}", host.instance_name),
        format!("{MANAGED_BY_LABEL}=sealskin"),
    ];
    if let Some(session_id) = session_id {
        wanted.push(format!("{SESSION_LABEL}={session_id}"));
    }
    let filters = crate::audit::python_dumps(&json!({ "label": wanted }), false);
    let path = format!("/networks?{}", query(&[("filters", &filters)]));
    let found = client.call(Method::GET, &path, None).await?;
    Ok(found
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|network| network["Name"].as_str())
        .filter(|name| {
            name.starts_with(NAME_PREFIX)
                && session_id.is_none_or(|session_id| {
                    name.strip_prefix(NAME_PREFIX).is_some_and(|rest| {
                        rest == session_id || rest.starts_with(&format!("{session_id}{VPN_MARK}"))
                    })
                })
        })
        .map(str::to_owned)
        .collect())
}

/// Remove a session's networks once none of its containers runs, as in a room that keeps others.
///
/// # Errors
///
/// The engine's refusals.
pub async fn release(client: &Client, host: &Host, session_id: &str) -> Result<(), Failure> {
    for name in listed(client, host, Some(session_id)).await? {
        release_network(client, host, &name).await?;
    }
    Ok(())
}

/// This server's session networks: the server and the router join those a running session uses
/// again (after either was made anew, the router after an update of its image or once it ended),
/// and those none uses are removed once past a launch's grace, leftovers of a server that stopped
/// first included, but for those a launch of this server still waits to use; the router goes with
/// the last of them. A resolver that ended is started again, and goes with its session's network.
///
/// A session's container that was started again gets its route again ([`route_again`]).
///
/// # Errors
///
/// The engine's refusals.
pub async fn reconcile(
    client: &Client,
    host: &Host,
    router: &Router<'_>,
    now: f64,
) -> Result<(), Failure> {
    // At startup too: a node whose sessions share the server's network says so before any starts.
    let _ = isolated(client, host, router).await;
    let name = router_name(host);
    if let Some(found) = inspect(client, "containers", &name).await?
        && found["Config"]["Image"].as_str() != Some(router.image)
    {
        let _wiring = WIRING.write().await;
        // The one made anew may have another address, and no range is left to set its route by.
        drop_host_routes(client, host, router).await;
        log::info!("Making the router {name} anew from {}.", router.image);
        remove_container(client, &name).await?;
    }
    let mut kept = 0;
    for network_name in listed(client, host, None).await? {
        let Some(network) = inspect(client, "networks", &network_name).await? else {
            continue;
        };
        let members: Vec<&str> = network["Containers"]
            .as_object()
            .into_iter()
            .flatten()
            .filter_map(|(_, endpoint)| endpoint["Name"].as_str())
            .collect();
        let running = running_on(client, host, &network).await?;
        if !running.is_empty() {
            kept += 1;
            if let Err(failure) = hold_server(client, host, router).await {
                log::error!(
                    "Could not hold the server's container to forwarding nothing between the sessions' networks: {failure}"
                );
            }
            if server_is_container(host) && !members.contains(&host.instance_name.as_str()) {
                join_server(client, host, &network_name).await?;
                log::info!("Joined {network_name} again, whose session still runs.");
            }
            if !network_name.contains(VPN_MARK) && !members.contains(&name.as_str()) {
                ensure_router(client, host, router).await?;
                let via = subnets(&network)
                    .first()
                    .and_then(|subnet| infra_address(subnet));
                join(client, &network_name, &name, via.as_deref(), json!({})).await?;
                log::info!("The router joined {network_name} again.");
            }
            for container in &running {
                route_again(client, host, router, &network, container).await;
            }
            continue;
        }
        let created = network["Created"]
            .as_str()
            .and_then(super::epoch)
            .unwrap_or(0.0);
        if now - created >= GRACE_SECONDS && !is_launching(session_of(&network_name)) {
            log::info!("Removing {network_name}, which no running session uses.");
            release_network(client, host, &network_name).await?;
        } else {
            kept += 1;
        }
    }
    let filters = crate::audit::python_dumps(
        &json!({ "label": [format!("{RESOLVER_LABEL}=resolver"), format!("{INSTANCE_LABEL}={}", host.instance_name)] }),
        false,
    );
    let path = format!(
        "/containers/json?{}",
        query(&[("all", "1"), ("filters", &filters)])
    );
    for found in client
        .call(Method::GET, &path, None)
        .await?
        .as_array()
        .into_iter()
        .flatten()
    {
        let resolver = found["Names"][0]
            .as_str()
            .unwrap_or_default()
            .trim_start_matches('/');
        let Some(session_id) = resolver_session(resolver) else {
            continue;
        };
        if inspect(client, "networks", &name_of(session_id))
            .await?
            .is_none()
        {
            log::info!("Removing {resolver}, whose session's network is gone.");
            remove_container(client, resolver).await?;
        } else if found["State"] == "exited"
            && start_again(client, resolver, found).await?.is_some()
        {
            log::info!("Started {resolver} again, which had ended.");
        }
    }
    if kept == 0 {
        // A launch may have made its network since the look above.
        let _wiring = WIRING.write().await;
        if listed(client, host, None).await?.is_empty()
            && inspect(client, "containers", &name).await?.is_some()
            && drop_host_routes(client, host, router).await
        {
            log::info!("Removing the router {name}, which no session uses.");
            remove_container(client, &name).await?;
        }
    }
    sync_host_route(client, host, router).await;
    Ok(())
}

/// Whether this server's router or a session's resolver ended, which the engine leaves down until
/// [`reconcile`] starts it again. There is neither where the sessions share the server's network.
pub async fn ended(client: &Client, host: &Host, router: &Router<'_>) -> bool {
    if !isolated(client, host, router).await {
        return false;
    }
    let filters = crate::audit::python_dumps(
        &json!({
            "label": [format!("{INSTANCE_LABEL}={}", host.instance_name), format!("{MANAGED_BY_LABEL}=sealskin")],
            "status": ["exited"],
        }),
        false,
    );
    let path = format!(
        "/containers/json?{}",
        query(&[("all", "1"), ("filters", &filters)])
    );
    let listed = client.call(Method::GET, &path, None).await;
    listed.is_ok_and(|listed| {
        listed
            .as_array()
            .into_iter()
            .flatten()
            .any(|found| is_infrastructure(&found["Labels"]))
    })
}

/// Seconds a session gets to answer a connection, well over what a container on this host takes.
const ANSWER_SECONDS: u64 = 3;

/// Raises the links named to it that are down, and prints those.
const RAISE_LINKS: &str = r#"for link; do
  if [ -z "$(ip link show dev "$link" up)" ]; then ip link set dev "$link" up && echo "$link"; fi
done"#;

/// Whether anything answers at `address`, a refusal included: a link that is down is silent.
async fn answers(address: std::net::SocketAddr) -> bool {
    let connecting = tokio::net::TcpStream::connect(address);
    let limit = std::time::Duration::from_secs(ANSWER_SECONDS);
    match tokio::time::timeout(limit, connecting).await {
        Ok(Ok(_)) => true,
        Ok(Err(error)) => error.kind() == std::io::ErrorKind::ConnectionRefused,
        Err(_) => false,
    }
}

/// Raise the host's links under the networks of those of `sessions` (each with its address) that
/// no longer answer. Docker hangs an internal macvlan network off a dummy link on the host,
/// `dm-` and the start of the network's id, and a program that takes down the links it does not
/// know, as TrueNAS does when its network settings are saved, cuts the session off the server and
/// the router. Neither sees that from its own end, where the links read up.
///
/// # Errors
///
/// The engine's refusals.
pub async fn raise_links(
    client: &Client,
    host: &Host,
    router: &Router<'_>,
    sessions: Vec<(String, std::net::SocketAddr)>,
) -> Result<(), Failure> {
    if !server_is_container(host) || client.is_podman().await {
        return Ok(());
    }
    let mut asked = tokio::task::JoinSet::new();
    for (session_id, address) in sessions {
        asked.spawn(async move { (!answers(address).await).then_some(session_id) });
    }
    let silent: std::collections::HashSet<String> =
        asked.join_all().await.into_iter().flatten().collect();
    let cut_off: Vec<String> = {
        let mut looked_at = LOOKED_AT
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let new = silent.difference(&looked_at).cloned().collect();
        *looked_at = silent;
        new
    };
    raise(client, host, router, &cut_off).await
}

/// [`raise_links`] for a session that is not ready yet, which the passes do not ask: something may
/// have taken its link down while it started.
///
/// # Errors
///
/// The engine's refusals.
pub async fn raise_link_of(
    client: &Client,
    host: &Host,
    router: &Router<'_>,
    session_id: &str,
    address: std::net::SocketAddr,
) -> Result<(), Failure> {
    if !server_is_container(host) || client.is_podman().await || answers(address).await {
        return Ok(());
    }
    raise(client, host, router, &[session_id.to_owned()]).await
}

/// Raise the links under the networks of the sessions `cut_off` that are down.
async fn raise(
    client: &Client,
    host: &Host,
    router: &Router<'_>,
    cut_off: &[String],
) -> Result<(), Failure> {
    let mut links = Vec::new();
    for session_id in cut_off {
        for name in listed(client, host, Some(session_id)).await? {
            let network = inspect(client, "networks", &name)
                .await?
                .unwrap_or_default();
            if network["Driver"] == "macvlan"
                && let Some(id) = network["Id"].as_str().and_then(|id| id.get(..12))
            {
                links.push(format!("dm-{id}"));
            }
        }
    }
    if links.is_empty() {
        return Ok(());
    }
    let mut command = vec![
        "sh".to_owned(),
        "-c".into(),
        RAISE_LINKS.into(),
        "sh".into(),
    ];
    command.extend(links);
    let mut options = Map::new();
    options.insert("image".into(), json!(router.image));
    options.insert("command".into(), json!(command));
    options.insert("network_mode".into(), json!("host"));
    options.insert("cap_add".into(), json!(["NET_ADMIN"]));
    options.insert(
        "labels".into(),
        super::helpers::labels(crate::vpn::gateways::HELPER_VALUE, &host.instance_name),
    );
    let raised = super::run_once(client, &options).await?;
    let raised: Vec<&str> = raised.split_whitespace().collect();
    if !raised.is_empty() {
        log::warn!(
            "Something on the host took down links of the sessions' networks, which cut the sessions on them off; they are up again: {}.",
            raised.join(", ")
        );
        // What took them down may have taken the host's route as well: the pass sets it again.
        HOST_ROUTE.lock().await.remove(router.pool);
        // It may take them down again before the next pass, which therefore looks once more.
        LOOKED_AT
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clear();
    }
    Ok(())
}

/// The router's address on the server's network, where it runs.
async fn router_address(client: &Client, host: &Host) -> Result<Option<String>, Failure> {
    let Some(found) = inspect(client, "containers", &router_name(host)).await? else {
        return Ok(None);
    };
    if found["State"]["Running"] != true {
        return Ok(None);
    }
    Ok(
        found["NetworkSettings"]["Networks"][served_network(host)]["IPAddress"]
            .as_str()
            .filter(|address| !address.is_empty())
            .map(str::to_owned),
    )
}

/// Removes the routes the gateway image set on the host through the address named to it, and prints
/// their ranges.
const DROP_ROUTES: &str = r#"ip -4 route show proto 246 via "$1" | while read -r range rest; do
  ip route del "$range" via "$1" proto 246 && echo "$range"
done"#;

/// Remove the host's routes through this server's router where `session_subnets` names no range any
/// more, but a server that had one left the router to its sessions: whether the router may go. The
/// routes are told by the router's address, which no other server's have while it holds it, so it
/// stays for the next pass where they could not be removed.
async fn drop_host_routes(client: &Client, host: &Host, router: &Router<'_>) -> bool {
    if !router.pool.is_empty() || !server_is_container(host) || client.is_podman().await {
        return true;
    }
    let dropped = async {
        let Some(address) = router_address(client, host).await? else {
            return Ok(String::new());
        };
        let mut options = Map::new();
        options.insert("image".into(), json!(router.image));
        options.insert(
            "command".into(),
            json!(["sh", "-c", DROP_ROUTES, "sh", address]),
        );
        options.insert("network_mode".into(), json!("host"));
        options.insert("cap_add".into(), json!(["NET_ADMIN"]));
        options.insert(
            "labels".into(),
            super::helpers::labels(crate::vpn::gateways::HELPER_VALUE, &host.instance_name),
        );
        super::run_once(client, &options).await
    };
    match dropped.await {
        Ok(ranges) => {
            for range in ranges.split_whitespace() {
                log::info!("The host's route to {range} is removed.");
            }
            true
        }
        Err(failure) => {
            log::warn!(
                "Could not remove the host's route through the router ({failure}); the next pass tries again."
            );
            false
        }
    }
}

/// Point the host's route to `session_subnets` at the router, or remove it where no router runs,
/// as the gateway image's `hostroute` run on the host's network does: a container of the server's
/// network sends to a session by its gateway, the host, which hands it to the router there, as it
/// reached the session on the network they shared. The first pass after a start sets it either
/// way, so a route a crashed server left goes with its router; one the image cannot be had for to
/// remove it with is left for the next pass. A failure is logged, and the next pass tries again,
/// but for an engine that may set none ([`NO_HOST_ROUTE`]); the sessions work without it, but for
/// the server network's containers reaching them.
async fn sync_host_route(client: &Client, host: &Host, router: &Router<'_>) {
    // No session of Podman's ever had a network of its own to route to.
    if !server_is_container(host) || router.pool.is_empty() || client.is_podman().await {
        return;
    }
    let left_out = || {
        NO_HOST_ROUTE
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    };
    if left_out().contains(router.pool) {
        return;
    }
    let want = match router_address(client, host).await {
        Ok(want) => want,
        Err(failure) => {
            log::warn!("Could not read the router's address: {failure}");
            return;
        }
    };
    let mut set = HOST_ROUTE.lock().await;
    if set.get(router.pool) == Some(&want) {
        return;
    }
    let command = match &want {
        Some(via) => json!(["hostroute", "add", router.pool, via]),
        None => {
            // An image from before the router was never run as one, so it left no route.
            if !crate::vpn::gateways::holds_router(client, router.image).await {
                return;
            }
            let mut command = vec!["hostroute".to_owned(), "del".into(), router.pool.to_owned()];
            // The one set, or one a server that ended left, through its network: another server's
            // range may be the same.
            if let Some(Some(via)) = set.get(router.pool) {
                command.push(via.clone());
            } else {
                let network = inspect(client, "networks", &served_network(host))
                    .await
                    .ok()
                    .flatten()
                    .unwrap_or_default();
                command.extend(subnets(&network));
            }
            json!(command)
        }
    };
    let mut options = Map::new();
    options.insert("image".into(), json!(router.image));
    options.insert("command".into(), command);
    options.insert("network_mode".into(), json!("host"));
    options.insert("cap_add".into(), json!(["NET_ADMIN"]));
    options.insert(
        "labels".into(),
        super::helpers::labels(crate::vpn::gateways::HELPER_VALUE, &host.instance_name),
    );
    match super::run_once(client, &options).await {
        Ok(_) => {
            match &want {
                Some(via) => log::info!(
                    "The host routes {} through the router at {via}.",
                    router.pool
                ),
                None => log::info!("The host's route to {} is removed.", router.pool),
            }
            set.insert(router.pool.to_owned(), want);
        }
        Err(failure) if failure.message.contains("Operation not permitted") => {
            log::warn!(
                "This engine may not set the host's route to {}, which is left out ({failure}): the server network's containers do not reach the sessions. Rootless Docker may with DOCKERD_ROOTLESS_ROOTLESSKIT_DETACH_NETNS=false in its environment.",
                router.pool
            );
            left_out().insert(router.pool.to_owned());
        }
        Err(failure) => log::warn!(
            "Could not set the host's route to {} ({failure}); the server network's containers do not reach the sessions until it is.",
            router.pool
        ),
    }
}

async fn remove_container(client: &Client, name: &str) -> Result<(), Failure> {
    let path = format!(
        "/containers/{}?{}",
        escaped(name),
        query(&[("v", "True"), ("link", "False"), ("force", "True")])
    );
    match client.call(Method::DELETE, &path, None).await {
        Err(failure) if !failure.not_found() => Err(failure),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn host() -> Host {
        Host {
            path_prefix_map: Vec::new(),
            network: Some("sealskin_default".into()),
            address: "172.18.0.1".into(),
            instance_name: "sealskin".into(),
        }
    }

    #[test]
    fn a_session_network_is_a_labelled_internal_bridge_or_macvlan_kept_for_the_router() {
        let body = network_body(&name_of("s-1"), "10.232.0.32/27", &host(), "s-1", "macvlan");
        assert_eq!(body["Name"], "sealskin-session-s-1");
        assert_eq!(body["Driver"], "macvlan");
        assert_eq!(
            body["Internal"], true,
            "no route out but through the router"
        );
        assert_eq!(
            body["IPAM"]["Config"][0],
            json!({ "Subnet": "10.232.0.32/27", "IPRange": "10.232.0.48/28" })
        );
        assert_eq!(
            infra_address("10.232.0.32/27").as_deref(),
            Some("10.232.0.34")
        );
        assert_eq!(body["Labels"][INSTANCE_LABEL], "sealskin");
        assert_eq!(body["Labels"][SESSION_LABEL], "s-1");
        assert_eq!(
            network_body(&name_of("s-1"), "10.232.0.32/27", &host(), "s-1", "bridge")["Driver"],
            "bridge"
        );
        let join = server_join("sealskin");
        assert!(join["EndpointConfig"].get("GwPriority").is_none());
        assert_eq!(
            join["EndpointConfig"]["DriverOpts"]["com.docker.network.endpoint.sysctls"],
            "net.ipv4.conf.IFNAME.forwarding=0"
        );
        assert_eq!(router_name(&host()), "sealskin-router-sealskin");
        let servers = ["9.9.9.9".to_owned()];
        let resolver = resolver_name("s-1", &servers);
        assert!(resolver.starts_with("sealskin-resolver-s-1-"));
        assert_eq!(resolver.len(), "sealskin-resolver-s-1-".len() + 8);
        assert_ne!(
            resolver,
            resolver_name("s-1", &["1.1.1.1".to_owned()]),
            "a room's other servers get their own"
        );
        assert_eq!(resolver_session(&resolver), Some("s-1"));
        assert_eq!(
            vpn_name("s-1", "5290d3bca48e"),
            "sealskin-session-s-1-vpn-5290d3bca48e"
        );
    }

    #[test]
    fn sessions_take_consecutive_slash_27s_past_those_in_use() {
        let used = vec!["10.232.0.0/27".to_owned(), "172.18.0.0/16".to_owned()];
        assert_eq!(
            crate::vpn::render::free_block("10.232.0.0/16", &used, BITS, "session_subnets"),
            Ok("10.232.0.32/27".to_owned())
        );
        let full: Vec<String> = vec!["10.232.0.0/16".to_owned()];
        assert_eq!(
            crate::vpn::render::free_block("10.232.0.0/16", &full, BITS, "session_subnets"),
            Err("No free /27 is left in session_subnets (10.232.0.0/16).".to_owned())
        );
    }

    #[test]
    fn sessions_are_isolated_only_where_macvlan_the_router_and_the_host_route_all_are() {
        // (pool, server in a container, Podman, macvlan refused) -> isolated
        for (pool, container, podman, refused, isolated) in [
            ("10.232.0.0/16", true, false, false, true),
            ("", true, false, false, false),
            ("none", true, false, false, false),
            (" None ", true, false, false, false),
            ("10.232.0.0/16", false, false, false, false),
            ("10.232.0.0/16", true, true, false, false),
            ("10.232.0.0/16", true, false, true, false),
            ("10.232.0.0/16", false, true, true, false),
        ] {
            let chosen = layout(pool, container, podman, refused);
            assert_eq!(
                chosen.is_ok(),
                isolated,
                "{pool:?} container {container} podman {podman} macvlan refused {refused}: {chosen:?}"
            );
        }
        assert!(
            layout("10.232.0.0/16", true, true, false)
                .unwrap_err()
                .contains("Podman")
        );
        assert!(
            layout("10.232.0.0/16", true, false, true)
                .unwrap_err()
                .contains("macvlan")
        );
    }

    #[test]
    fn only_a_server_in_a_container_gives_its_sessions_networks_of_their_own() {
        let on_host = Host {
            network: None,
            ..host()
        };
        assert!(!server_is_container(&on_host));
        assert!(server_is_container(&host()));
        assert_eq!(served_network(&host()), "sealskin_default");
    }
}
