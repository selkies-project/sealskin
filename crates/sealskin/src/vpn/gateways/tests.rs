// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

#![expect(clippy::unwrap_used, reason = "tests")]

use std::path::Path;

use super::*;
use crate::cluster::peer::tests::{answer_polls, polls};
use crate::docker::stand_in::{self, Engine, Running};

mod fleet;
use fleet::Fleet;

fn capped(cap: i64) -> (Map<String, Value>, Map<String, Value>, Map<String, Value>) {
    let record = json!({
        "id": "nord", "name": "Nord", "kind": "openvpn", "max_tunnels": cap,
        "endpoints": [{ "id": "one", "label": "One" }, { "id": "two", "label": "Two" }],
    });
    let record = record.as_object().unwrap().clone();
    let endpoint = |index: usize| record["endpoints"][index].as_object().unwrap().clone();
    let (first, second) = (endpoint(0), endpoint(1));
    (record, first, second)
}

#[test]
fn the_requests_of_a_sessions_network_behind_a_gateway() {
    let fixture: Value =
        serde_json::from_str(include_str!("../../../tests/fixtures/docker/networks.json")).unwrap();
    let labels = json!({ "app.kubernetes.io/instance": "node", "sealskin.app/session": "s", "sealskin.vpn": "5290d3bca48e" });
    for driver in ["macvlan", "bridge"] {
        assert_eq!(
            network_body(
                "sealskin-session-s-vpn-5290d3bca48e",
                driver,
                "10.230.0.32/27",
                &labels
            ),
            json!({
                "Name": "sealskin-session-s-vpn-5290d3bca48e",
                "Driver": driver,
                "IPAM": { "Driver": "default", "Config": [{ "Subnet": "10.230.0.32/27", "IPRange": "10.230.0.48/28" }] },
                "Labels": labels,
                "Internal": true,
            })
        );
    }
    assert_eq!(server_join("sealskin"), fixture[3]["body"]);
    assert_eq!(
        json!({ "Container": "sealskin", "Force": true }),
        fixture[4]["body"]
    );
}

#[test]
fn the_gateways_healthcheck_is_the_one_its_dockerfile_declares() {
    let line = include_str!("../../../../../vpn/Dockerfile")
        .lines()
        .find_map(|line| line.strip_prefix("HEALTHCHECK "))
        .unwrap();
    let (flags, command) = line.split_once(" CMD ").unwrap();
    let flag = |name: &str| {
        flags
            .split_whitespace()
            .find_map(|flag| flag.strip_prefix(&format!("--{name}=")))
            .unwrap()
    };
    let seconds = |name: &str| {
        flag(name)
            .strip_suffix('s')
            .unwrap()
            .parse::<u64>()
            .unwrap()
            * 1_000_000_000
    };
    let mut test = vec![json!("CMD")];
    test.extend(serde_json::from_str::<Vec<Value>>(command).unwrap());
    assert_eq!(
        healthcheck(),
        json!({
            "Test": test,
            "Interval": seconds("interval"),
            "Timeout": seconds("timeout"),
            "StartPeriod": seconds("start-period"),
            "StartInterval": seconds("start-interval"),
            "Retries": flag("retries").parse::<u64>().unwrap(),
        })
    );
}

#[test]
fn a_gateway_that_stops_is_reported_by_its_reason_and_not_by_its_exit() {
    let lines = |text: &str| text.lines().map(str::to_owned).collect::<Vec<_>>();
    // What the entrypoint prints on a name it cannot resolve, as a kernel without nf_tables refuses
    // its rules, and once Docker has started it again after a sign-in the provider refused.
    for (printed, reason) in [
        (
            "[sealskin-vpn] cannot resolve vpn.example.com\n[sealskin-vpn] failed with status 1 at line 377",
            Some("[sealskin-vpn] cannot resolve vpn.example.com"),
        ),
        (
            "/dev/stdin:1:1-32: Error: Could not process rule: Operation not supported\ntable inet sealskin_router\n^^^^^^^^\n[sealskin-vpn] failed with status 1 at line 199",
            Some("/dev/stdin:1:1-32: Error: Could not process rule: Operation not supported"),
        ),
        (
            "SIGTERM[soft,auth-failure] received, process exiting\n[sealskin-vpn] failed with status 1 at line 726\n[sealskin-vpn] endpoint vpn.example.com via eth0\nDEPRECATED OPTION: --persist-key option ignored.",
            Some("SIGTERM[soft,auth-failure] received, process exiting"),
        ),
        (
            "[sealskin-vpn] failed with status 2 at line 9",
            Some("[sealskin-vpn] failed with status 2 at line 9"),
        ),
        ("", None),
    ] {
        assert_eq!(reason_of(&lines(printed)), reason, "{printed}");
    }
}

#[test]
fn the_profile_cap_is_atomic_across_endpoints() {
    let gateways = Gateways::default();
    let (record, first, second) = capped(1);
    assert_eq!(gateways.reserve(&record, &first, &[], "alpha"), Ok(()));
    assert_eq!(
        gateways.reserve(&record, &second, &[], "alpha"),
        Err("'Nord' already has 1 of its 1 connections up across the deployment; pick an endpoint in use, or try later.".into())
    );
    assert_eq!(
        gateways.held(),
        vec![json!({ "profile": "nord", "endpoint": "one" })]
    );
    gateways.done_starting("nord", "one");
    assert!(gateways.held().is_empty());
    assert_eq!(gateways.reserve(&record, &second, &[], "alpha"), Ok(()));
}

#[tokio::test]
async fn a_capped_start_waits_for_no_other_gateway() {
    let gateways = Gateways::default();
    let (record, first, second) = capped(2);
    assert_eq!(gateways.reserve(&record, &first, &[], "alpha"), Ok(()));
    assert_eq!(gateways.reserve(&record, &second, &[], "alpha"), Ok(()));
    assert_eq!(gateways.held().len(), 2);

    // A start whose tunnel is slow to come up holds back no start of another endpoint.
    let dir = tempfile::tempdir().unwrap();
    let (app, running) = on_docker(dir.path(), &[]).await;
    let record = wireguard("capped", 2);
    let (first, second) = (endpoint(&record, 0), endpoint(&record, 1));
    let slow = name_of(&render::key_for("capped", "one"));
    fleet(&running, |fleet| fleet.slow.push(slow.clone()));
    let starting = {
        let (app, record, first) = (Arc::clone(&app), record.clone(), first.clone());
        tokio::spawn(async move { acquire(&app, &record, &first, "one", &no_step).await })
    };
    until(|| {
        fleet(&running, |fleet| {
            fleet
                .containers
                .get(&slow)
                .is_some_and(|gateway| gateway.health == "starting")
        })
    })
    .await;
    let (_, other) = tokio::time::timeout(
        Duration::from_secs(3),
        acquire(&app, &record, &second, "two", &no_step),
    )
    .await
    .expect("not held back")
    .unwrap();
    fleet(&running, |fleet| {
        fleet.containers.get_mut(&slow).unwrap().health = "healthy".into();
    });
    let (_, one) = starting.await.unwrap().unwrap();
    assert_eq!(fleet(&running, |fleet| fleet.gateways().len()), 2);
    drop((one, other));
    assert!(app.gateways.held().is_empty());
}

#[test]
fn a_gateway_up_here_and_starting_is_counted_once() {
    let gateways = Gateways::default();
    let (record, first, second) = capped(2);
    assert_eq!(gateways.reserve(&record, &first, &[], "alpha"), Ok(()));
    let up = [
        json!({ "endpoint": "one", "label": "One", "node": "alpha", "sessions": 0, "state": "starting" }),
    ];
    assert_eq!(gateways.reserve(&record, &second, &up, "alpha"), Ok(()));
    let elsewhere = [
        json!({ "endpoint": "one", "label": "One", "node": "bravo", "sessions": 1, "state": "running" }),
    ];
    assert!(
        gateways
            .reserve(&record, &second, &elsewhere, "alpha")
            .is_err()
    );
}

#[test]
fn connections_are_counted_across_the_deployment() {
    let (record, _, _) = capped(0);
    let reports = vec![
        (
            "n97".to_owned(),
            json!({ "name": "n97", "sessions": [
                { "vpn": { "profile": "nord", "endpoint": "two" } },
                { "vpn": { "profile": "nord", "endpoint": "two" } },
                { "vpn": null },
            ] }),
        ),
        (
            "n98".to_owned(),
            json!({ "name": "n98", "sessions": [
                { "vpn": { "profile": "nord", "endpoint": "one" } },
                { "vpn": { "profile": "other", "endpoint": "one" } },
            ] }),
        ),
        ("n99".to_owned(), Value::Null),
    ];
    let seen: Vec<(Value, Value, Value, Value)> = reported(&record, reports.into_iter())
        .into_iter()
        .map(|tunnel| {
            (
                tunnel["node"].clone(),
                tunnel["endpoint"].clone(),
                tunnel["sessions"].clone(),
                tunnel["state"].clone(),
            )
        })
        .collect();
    assert_eq!(
        seen,
        vec![
            (json!("n97"), json!("two"), json!(2), json!("running")),
            (json!("n98"), json!("one"), json!(1), json!("running")),
        ]
    );
}

#[tokio::test]
async fn the_cap_counts_a_gateway_another_node_holds_for_a_launch() {
    let gateways = Gateways::default();
    let (record, _, second) = capped(1);
    let reports = vec![(
        "n2".to_owned(),
        json!({ "name": "bravo", "sessions": [], "vpn": [{ "profile": "nord", "endpoint": "one" }] }),
    )];
    let up = reported(&record, reports.into_iter());
    assert_eq!(
        up,
        vec![
            json!({ "endpoint": "one", "label": "One", "node": "bravo", "sessions": 0, "state": "running" })
        ]
    );
    let refused = gateways
        .reserve(&record, &second, &up, "alpha")
        .unwrap_err();
    assert!(refused.contains("1 of its 1 connections"), "{refused}");
    assert!(gateways.held().is_empty());

    // What another node says of the gateway it holds, while its tunnel comes up or once it is
    // up and its launch has yet to register, refuses a start here over the cap.
    for phase in ["starting", "launching"] {
        let dir = tempfile::tempdir().unwrap();
        let (app, running) = on_docker(dir.path(), &[]).await;
        let record = wireguard("capped", 1);
        let (first, second) = (endpoint(&record, 0), endpoint(&record, 1));
        let name = name_of(&render::key_for("capped", "one"));
        let (hold, (node_id, status)) = if phase == "starting" {
            fleet(&running, |fleet| fleet.slow.push(name.clone()));
            let start = {
                let (app, record, first) = (Arc::clone(&app), record.clone(), first.clone());
                tokio::spawn(async move { acquire(&app, &record, &first, "one", &no_step).await })
            };
            until(|| {
                fleet(&running, |fleet| {
                    fleet
                        .containers
                        .get(&name)
                        .is_some_and(|gateway| gateway.health == "starting")
                })
            })
            .await;
            let peer = as_peer(&app);
            fleet(&running, |fleet| {
                fleet.containers.get_mut(&name).unwrap().health = "healthy".into();
            });
            (start.await.unwrap().unwrap().1, peer)
        } else {
            let (_, hold) = acquire(&app, &record, &first, "one", &no_step)
                .await
                .unwrap();
            (hold, as_peer(&app))
        };
        drop(hold);
        fleet(&running, |fleet| {
            fleet.containers.remove(&name);
            fleet.networks.remove(&name);
        });
        answer(&app, &node_id, status);
        let Err(LaunchError::Refused(code, detail)) =
            acquire(&app, &record, &second, "two", &no_step).await
        else {
            panic!("{phase}: started over the cap");
        };
        assert_eq!(code, StatusCode::CONFLICT, "{phase}");
        assert!(
            detail.contains("1 of its 1 connections"),
            "{phase}: {detail}"
        );
        assert!(
            fleet(&running, |fleet| fleet.gateways().is_empty()),
            "{phase}"
        );
        assert!(app.gateways.held().is_empty(), "{phase}");
    }
}

#[test]
fn a_launch_in_progress_holds_the_gateway_until_it_registers_or_gives_up() {
    let gateways = Gateways::default();
    gateways.hold("k1", "nord", "one");
    gateways.hold("k1", "nord", "one");
    assert_eq!(gateways.in_flight("k1"), 2);
    assert_eq!(
        gateways.held(),
        vec![json!({ "profile": "nord", "endpoint": "one" })]
    );
    gateways.launched(Some("k1"));
    assert_eq!(gateways.in_flight("k1"), 1);
    assert_eq!(gateways.held().len(), 1);
    gateways.launched(Some("k1"));
    gateways.launched(None);
    assert_eq!(gateways.in_flight("k1"), 0);
    assert!(gateways.held().is_empty());
    gateways.launched(Some("k1"));
    assert_eq!(gateways.in_flight("k1"), 0);
}

#[test]
fn a_sessions_count_goes_by_its_gateways_key() {
    let sessions = json!({
        "a": { "vpn": { "key": "k1" } },
        "b": { "vpn": { "key": "k1" } },
        "c": { "vpn": null },
        "d": {},
    });
    assert_eq!(sessions_using(sessions.as_object().unwrap(), "k1"), 2);
    assert_eq!(sessions_using(sessions.as_object().unwrap(), "k2"), 0);
}

const IMAGE: &str = "ghcr.io/selkies-project/sealskin-vpn:latest";

fn no_step(_: &str, _: &[(&str, &str)]) {}

/// A WireGuard profile of two endpoints, `one` and `two`, capped at `cap` (none at 0).
fn wireguard(id: &str, cap: i64) -> Map<String, Value> {
    json!({
        "id": id, "name": id, "kind": "wireguard", "max_tunnels": cap,
        "secret": { "template": "[Interface]\nPrivateKey = cGVlci1wcml2YXRlLWtleS1wZWVyLXByaXZhdGUta2V5MQ=\nAddress = 10.64.0.5/32\nDNS = 10.64.0.1\n" },
        "endpoints": [
            { "id": "one", "label": "One", "host": "1.1.1.1", "port": 51820, "proto": "udp", "public_key": "cDE=" },
            { "id": "two", "label": "Two", "host": "2.2.2.2", "port": 51820, "proto": "udp", "public_key": "cDI=" },
        ],
    })
    .as_object()
    .unwrap()
    .clone()
}

fn endpoint(record: &Map<String, Value>, at: usize) -> Map<String, Value> {
    record["endpoints"][at].as_object().unwrap().clone()
}

/// A node on Docker, and its stand-in engine holding the gateway image and a bridge on the first
/// `/24` of the pool.
async fn on_docker(dir: &Path, own: &[(&str, &str)]) -> (Arc<App>, Docker) {
    let own: Vec<(&str, &str)> = [("default_provider", "docker")]
        .into_iter()
        .chain(own.iter().copied())
        .collect();
    let app = crate::api::tests::start_with(dir, &own);
    let mut fleet = Fleet::default();
    fleet.network("bridge", "10.230.0.0/24");
    let fleet = Arc::new(Mutex::new(fleet));
    let engine = Engine {
        images: [(IMAGE.to_owned(), "sha256:gateway".to_owned())].into(),
        on_call: Some(fleet::on_call(&fleet)),
        ..Engine::default()
    };
    let running = stand_in::start(engine).await;
    (app, Docker { running, fleet })
}

/// A stand-in engine, and the containers and networks it answers for.
struct Docker {
    running: Running,
    fleet: Arc<Mutex<Fleet>>,
}

fn fleet<T>(docker: &Docker, look: impl FnOnce(&mut Fleet) -> T) -> T {
    look(&mut docker.fleet.lock().unwrap())
}

async fn until(done: impl Fn() -> bool) {
    for _ in 0..100 {
        if done() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("not done in 5 seconds");
}

/// The gateway of `record`'s first endpoint, already there: the endpoint, its key, and its name.
fn gateway_of(
    running: &Docker,
    record: &Map<String, Value>,
    status: &str,
    health: &str,
    created: &str,
) -> (Map<String, Value>, String, String) {
    let endpoint = endpoint(record, 0);
    let key = render::key_for(&text(record, "id"), &text(&endpoint, "id"));
    let name = name_of(&key);
    fleet(running, |fleet| {
        fleet.gateway(&name, status, health, created)
    });
    (endpoint, key, name)
}

/// Make the server the container `sealskin` on `network` (none: on the host), of Docker or
/// Podman.
fn server_on(app: &App, running: &Docker, network: Option<&str>, podman: bool) {
    {
        let mut host = app.running.host.write().unwrap();
        host.network = network.map(str::to_owned);
        host.instance_name = "sealskin".into();
    }
    running.running.held().podman = podman;
    fleet(running, |fleet| {
        fleet.podman = podman;
        fleet.network("sealskin", "172.18.0.0/16");
        if network.is_some() {
            fleet.container("sealskin");
        }
    });
}

/// The helpers run that gave the host a link on a session's network.
fn links(running: &Docker) -> Vec<Value> {
    fleet(running, |fleet| {
        fleet
            .ran
            .iter()
            .filter(|run| run["Cmd"][2] == HOST_LINK)
            .cloned()
            .collect()
    })
}

/// The first address of a session's network, with its prefix.
fn first_address(subnet: &str) -> String {
    crate::provider::networks::host_address(subnet).unwrap()
}

/// The helpers run that held the server's container to forwarding nothing: their namespace,
/// capabilities, and labels.
fn held(running: &Docker) -> Vec<Value> {
    fleet(running, |fleet| {
        fleet
            .ran
            .iter()
            .filter(|run| run["Cmd"] == json!(["nft", SERVER_RULES]))
            .map(|run| {
                json!({
                    "network_mode": run["HostConfig"]["NetworkMode"],
                    "cap_add": run["HostConfig"]["CapAdd"],
                    "labels": run["Labels"],
                })
            })
            .collect()
    })
}

/// Another approved node, `bravo`, at an address nothing answers on.
fn other_node(app: &App) -> String {
    let node_id = "bravo-node".to_owned();
    let record = json!({
        "id": node_id, "name": "bravo", "address": "127.0.0.1:9", "roles": ["runtime"],
        "approved": true, "pool": "default", "public_key": "", "peer_cert": "",
    });
    crate::persistence::write_yaml(&app.cluster.node_file(&node_id).unwrap(), &record).unwrap();
    crate::cluster::apply_registry(app);
    node_id
}

/// Approve this node, so that it polls the others.
fn approve_self(app: &App) {
    let mut own = app.cluster.node(&app.node_id).unwrap_or_default();
    own.insert("id".into(), json!(app.node_id));
    own.insert("name".into(), json!(app.node_name));
    own.insert("public_key".into(), json!(app.key.public_pem()));
    own.insert("approved".into(), json!(true));
    crate::persistence::write_yaml(
        &app.cluster.node_file(&app.node_id).unwrap(),
        &Value::Object(own),
    )
    .unwrap();
    crate::cluster::apply_registry(app);
}

/// What this node says of itself made the status of another node, `bravo`: its id and that
/// status.
fn as_peer(app: &App) -> (String, Value) {
    let mut status = crate::cluster::local_status(app);
    approve_self(app);
    let node_id = other_node(app);
    status["id"] = json!(node_id);
    status["name"] = json!("bravo");
    (node_id, status)
}

/// Have `node_id`, last heard of before it had any gateway, answer its next poll with `status`.
fn answer(app: &App, node_id: &str, status: Value) {
    let stale = json!({ "id": node_id, "name": "bravo", "roles": ["runtime"], "sessions": [] });
    app.cluster.peers().insert(
        node_id.into(),
        crate::cluster::Peer {
            seen: 1.0,
            missed: 0,
            status: Some(stale),
            error: String::new(),
        },
    );
    answer_polls([(node_id.to_owned(), status)].into());
}

#[tokio::test]
async fn the_nodes_addresses_are_read_in_its_own_namespace_and_keep_the_address_it_is_reached_on() {
    let dir = tempfile::tempdir().unwrap();
    let (app, running) = on_docker(dir.path(), &[("node_address", "198.51.100.7:8444")]).await;
    fleet(&running, |fleet| {
        fleet.addresses = "198.51.100.7\n10.52.3.146\n".into();
    });
    let client = docker::client().await.unwrap();
    assert_eq!(
        own_addresses(&client, &app, &no_step).await,
        ["10.52.3.146", "198.51.100.7"]
    );
    // Only the node's own namespace holds its addresses, so that is where the image is run.
    let (run, removed) = fleet(&running, |fleet| {
        (fleet.ran.last().unwrap().clone(), fleet.removed.len())
    });
    assert_eq!(run["Cmd"], json!(["addresses"]));
    assert_eq!(run["HostConfig"]["NetworkMode"], "host");
    assert_eq!(run["Image"], IMAGE);
    assert_eq!(removed, 1);
    // A run that cannot be made leaves the address the node is reached on.
    fleet(&running, |fleet| fleet.refuse_runs = true);
    assert_eq!(
        own_addresses(&client, &app, &no_step).await,
        ["198.51.100.7"]
    );
    drop(running);

    // And a node reached by a name alone has nothing to add to what the run found.
    let dir = tempfile::tempdir().unwrap();
    let (app, running) = on_docker(dir.path(), &[("node_address", "node.example.com:8444")]).await;
    fleet(&running, |fleet| fleet.addresses = "198.51.100.7\n".into());
    let client = docker::client().await.unwrap();
    assert_eq!(
        own_addresses(&client, &app, &no_step).await,
        ["198.51.100.7"]
    );
}

#[tokio::test]
async fn a_launch_in_progress_holds_the_gateway_against_a_release() {
    let dir = tempfile::tempdir().unwrap();
    let (app, running) = on_docker(dir.path(), &[]).await;
    let record = wireguard("mullvad", 0);
    let (endpoint, key, name) = gateway_of(
        &running,
        &record,
        "running",
        "healthy",
        "2026-10-14T00:00:00Z",
    );
    let (got, hold) = acquire(&app, &record, &endpoint, "launching", &no_step)
        .await
        .unwrap();
    assert_eq!(got["key"], key.as_str());
    assert_eq!((app.gateways.in_flight(&key), in_use(&app, &key)), (1, 1));
    // Another session of the endpoint ends while the launch has not registered its session yet.
    release(&app, &json!({ "key": key })).await;
    let there = |running: &Docker| fleet(running, |fleet| fleet.containers.contains_key(&name));
    assert!(there(&running));
    drop(hold);
    assert_eq!(app.gateways.in_flight(&key), 0);
    release(&app, &json!({ "key": key })).await;
    assert!(!there(&running));
}

#[tokio::test]
async fn a_gateway_nobody_uses_is_killed_and_not_asked_to_stop() {
    let dir = tempfile::tempdir().unwrap();
    let (app, running) = on_docker(dir.path(), &[]).await;
    let record = wireguard("mullvad", 0);
    let (_, key, _) = gateway_of(
        &running,
        &record,
        "running",
        "healthy",
        "2026-10-14T00:00:00Z",
    );
    release(&app, &json!({ "key": key })).await;
    assert_eq!(
        fleet(&running, |fleet| fleet.removed[0].actions.clone()),
        ["kill", "remove"]
    );
}

#[tokio::test]
async fn reconcile_leaves_a_gateway_a_launch_holds() {
    let dir = tempfile::tempdir().unwrap();
    let (app, running) = on_docker(dir.path(), &[]).await;
    let record = wireguard("mullvad", 0);
    let (endpoint, _, name) = gateway_of(
        &running,
        &record,
        "running",
        "healthy",
        "2020-01-01T00:00:00Z",
    );
    let (_, hold) = acquire(&app, &record, &endpoint, "launching", &no_step)
        .await
        .unwrap();
    reconcile(&app).await;
    assert!(fleet(&running, |fleet| fleet
        .containers
        .contains_key(&name)));
    drop(hold);
    reconcile(&app).await;
    assert!(!fleet(&running, |fleet| fleet
        .containers
        .contains_key(&name)));
}

#[tokio::test]
async fn a_gateway_with_sessions_is_brought_back_in_place() {
    let dir = tempfile::tempdir().unwrap();
    let (app, running) = on_docker(dir.path(), &[]).await;
    let record = wireguard("mullvad", 0);
    let (endpoint, key, name) = gateway_of(
        &running,
        &record,
        "exited",
        "unhealthy",
        "2026-10-14T00:00:00Z",
    );
    app.sessions
        .write()
        .unwrap()
        .insert("s".into(), json!({ "vpn": { "key": key } }));
    let id = fleet(&running, |fleet| fleet.containers[&name].id.clone());
    let (got, hold) = acquire(&app, &record, &endpoint, "another", &no_step)
        .await
        .unwrap();
    fleet(&running, |fleet| {
        assert_eq!(fleet.containers[&name].actions, ["start"]);
        assert_eq!(fleet.containers[&name].id, id);
    });
    let own = crate::provider::networks::vpn_name("another", &key);
    assert_eq!(
        (got["gateway_ip"].as_str(), got["network"].as_str()),
        (Some("10.230.1.2"), Some(own.as_str()))
    );
    drop(hold);

    fleet(&running, |fleet| {
        let gateway = fleet.containers.get_mut(&name).unwrap();
        gateway.health = "unhealthy".into();
        gateway.actions.clear();
    });
    acquire(&app, &record, &endpoint, "third", &no_step)
        .await
        .unwrap();
    fleet(&running, |fleet| {
        assert_eq!(fleet.containers[&name].actions, ["restart"]);
        assert_eq!(fleet.containers[&name].id, id);
    });
}

#[tokio::test]
async fn a_gateway_that_stays_down_is_started_again_later_each_time() {
    let gateways = Gateways::default();
    let start = Instant::now();
    let at = |seconds| start + Duration::from_secs(seconds);
    let mends = |status, health, seconds| gateways.mend_now("k", status, Some(health), at(seconds));
    // Left to recover by itself first, and forgotten once it did.
    assert!(!mends("running", "unhealthy", 0));
    assert!(!mends("running", "unhealthy", 119));
    assert!(!mends("running", "healthy", 121));
    assert!(!mends("running", "unhealthy", 122));
    // One that exits is started at once, whatever its health was before.
    assert!(!gateways.mend_now("other", "running", Some("unhealthy"), at(0)));
    assert!(gateways.mend_now("other", "exited", Some("unhealthy"), at(1)));
    assert!(mends("running", "unhealthy", 242));
    assert!(!mends("running", "starting", 260));
    assert!(!mends("exited", "unhealthy", 301));
    assert!(mends("exited", "unhealthy", 302));
    assert!(!mends("exited", "unhealthy", 421));
    assert!(mends("exited", "unhealthy", 422));
    assert!(mends("exited", "unhealthy", 662));
    assert!(mends("exited", "unhealthy", 962));
    assert!(
        !mends("exited", "unhealthy", 1261),
        "never more than five minutes"
    );
    assert!(mends("exited", "unhealthy", 1262));

    let dir = tempfile::tempdir().unwrap();
    let (app, running) = on_docker(dir.path(), &[]).await;
    let record = wireguard("mullvad", 0);
    let (_, key, name) = gateway_of(
        &running,
        &record,
        "running",
        "unhealthy",
        "2026-10-14T00:00:00Z",
    );
    app.sessions
        .write()
        .unwrap()
        .insert("s".into(), json!({ "vpn": { "key": key } }));
    let actions = || fleet(&running, |fleet| fleet.containers[&name].actions.clone());
    mend(&app).await;
    assert!(actions().is_empty());
    app.gateways
        .mending
        .lock()
        .unwrap()
        .get_mut(&key)
        .unwrap()
        .due = Instant::now();
    let held = app.gateways.lock(&key);
    let turn = held.lock().await;
    mend(&app).await;
    assert!(actions().is_empty(), "a launch is bringing it up");
    drop(turn);
    mend(&app).await;
    mend(&app).await;
    assert_eq!(actions(), ["restart"]);
}

#[tokio::test]
async fn a_gateway_is_started_again_off_its_sessions_networks_and_put_back_once_healthy() {
    let dir = tempfile::tempdir().unwrap();
    let (app, running) = on_docker(dir.path(), &[]).await;
    let record = wireguard("mullvad", 0);
    let (_, key, name) = gateway_of(
        &running,
        &record,
        "running",
        "healthy",
        "2026-10-14T00:00:00Z",
    );
    let client = docker::client().await.unwrap();
    let step = |_: &str, _: &[(&str, &str)]| {};
    let vpn = attach(&client, &app, &key, "s", &step).await.unwrap();
    let network = vpn["network"].as_str().unwrap().to_owned();
    app.sessions
        .write()
        .unwrap()
        .insert("s".into(), json!({ "vpn": { "key": key } }));
    fleet(&running, |fleet| {
        let (updated, body) = &fleet.updates[0];
        assert_eq!(
            (updated, &body["RestartPolicy"]["Name"]),
            (&name, &json!("no"))
        );
        fleet.slow.push(name.clone());
        fleet.containers.get_mut(&name).unwrap().status = "exited".into();
    });
    let on = || {
        fleet(&running, |fleet| {
            let gateway = &fleet.containers[&name];
            (gateway.started_on.clone(), gateway.networks.clone())
        })
    };
    let address = on().1[&network].clone();
    mend(&app).await;
    let (started_on, networks) = on();
    assert!(!started_on.contains(&network), "{started_on:?}");
    assert!(!networks.contains_key(&network));
    mend(&app).await;
    assert!(!on().1.contains_key(&network), "its rules may not be in");
    fleet(&running, |fleet| {
        fleet.containers.get_mut(&name).unwrap().health = "healthy".into();
    });
    mend(&app).await;
    assert_eq!(on().1[&network], address);
    assert_eq!(
        fleet(&running, |fleet| fleet.containers[&name].actions.clone()),
        ["start"]
    );
}

#[tokio::test]
async fn a_gateway_is_checked_from_here_where_the_engine_looks_late() {
    let dir = tempfile::tempdir().unwrap();
    let (app, running) = on_docker(dir.path(), &[]).await;
    running.running.held().api = "1.43";
    let record = wireguard("mullvad", 0);
    let (endpoint, key, name) = gateway_of(
        &running,
        &record,
        "running",
        "starting",
        "2026-10-14T00:00:00Z",
    );
    let (vpn, _hold) = acquire(&app, &record, &endpoint, "s", &no_step)
        .await
        .unwrap();
    let network = vpn["network"].as_str().unwrap().to_owned();
    app.sessions
        .write()
        .unwrap()
        .insert("s".into(), json!({ "vpn": { "key": key } }));
    let on = || {
        fleet(&running, |fleet| {
            fleet.containers[&name].networks.contains_key(&network)
        })
    };
    // One that ended is put back on its sessions' networks as soon as its rules are in.
    fleet(&running, |fleet| {
        fleet.slow.push(name.clone());
        fleet.containers.get_mut(&name).unwrap().status = "exited".into();
    });
    mend(&app).await;
    assert!(!on());
    mend(&app).await;
    assert!(on());
}

#[tokio::test]
async fn a_gateway_nobody_uses_is_rebuilt() {
    let dir = tempfile::tempdir().unwrap();
    let (app, running) = on_docker(dir.path(), &[]).await;
    let record = wireguard("mullvad", 0);
    let (endpoint, _, name) = gateway_of(
        &running,
        &record,
        "exited",
        "unhealthy",
        "2026-10-14T00:00:00Z",
    );
    let old = fleet(&running, |fleet| fleet.containers[&name].id.clone());
    let (got, _hold) = acquire(&app, &record, &endpoint, "first", &no_step)
        .await
        .unwrap();
    fleet(&running, |fleet| {
        let removed: Vec<_> = fleet.removed.iter().filter(|gone| gone.id == old).collect();
        assert_eq!(removed[0].actions, ["kill", "remove"]);
        assert_ne!(fleet.containers[&name].id, old);
        assert_eq!(fleet.containers[&name].actions, ["start"]);
    });
    assert_eq!(got["gateway_ip"], "10.230.1.2");
}

#[tokio::test]
async fn the_sessions_network_crosses_no_host_bridge_where_the_server_joins_it() {
    assert_eq!(
        SERVER_ENDPOINT,
        (
            "com.docker.network.endpoint.sysctls",
            "net.ipv4.conf.IFNAME.forwarding=0"
        )
    );
    for (server_network, podman, driver) in [
        (Some("sealskin"), false, "macvlan"),
        (Some("sealskin"), true, "bridge"),
        (None, false, "macvlan"),
        (Some("host"), false, "macvlan"),
        (None, true, "bridge"),
    ] {
        let case = format!("{server_network:?} podman {podman}");
        let dir = tempfile::tempdir().unwrap();
        let (app, running) = on_docker(dir.path(), &[]).await;
        server_on(&app, &running, server_network, podman);
        let record = wireguard("mullvad", 0);
        let (got, hold) = acquire(&app, &record, &endpoint(&record, 0), "first", &no_step)
            .await
            .unwrap();
        let network_name = got["network"].as_str().unwrap().to_owned();
        let gateway = name_of(got["key"].as_str().unwrap());
        let network = fleet(&running, |fleet| fleet.networks[&network_name].clone());
        assert_eq!(
            network.joined[&gateway],
            json!({ "IPAMConfig": { "IPv4Address": got["gateway_ip"] } }),
            "{case}"
        );
        // Its own traffic leaves by the tunnel while its main table's default stays on the egress
        // network, which a strict reverse-path check a host hands down would refuse the replies of.
        assert_eq!(
            fleet(&running, |fleet| {
                fleet.containers[&gateway].made["HostConfig"]["Sysctls"]
                ["net.ipv4.conf.all.rp_filter"]
                .clone()
            }),
            "2",
            "{case}"
        );
        assert_eq!(
            fleet(&running, |fleet| {
                fleet.containers[&gateway].made["HostConfig"]["Sysctls"]
                ["net.ipv4.ip_nonlocal_bind"]
                .clone()
            }),
            "1",
            "{case}: it answers names on every network it is joined to"
        );
        // Docker hangs an internal macvlan network off a dummy link of its own only when it is given no parent.
        assert_eq!(network.made["Driver"], driver, "{case}");
        assert_eq!(network.made["Internal"], true, "{case}");
        assert!(network.made.get("Options").is_none(), "{case}");
        let held_now = held(&running);
        assert_eq!(
            fleet(&running, |fleet| {
                fleet.containers[&gateway].made["HostConfig"]["CapAdd"].clone()
            }),
            json!(["NET_ADMIN", "NET_RAW"]),
            "{case}"
        );
        let on_host = server_network.is_none_or(|network| network == "host");
        let links = links(&running);
        if on_host && !podman {
            let id: String = network.id.chars().take(12).collect();
            let run = &links[0];
            assert_eq!(links.len(), 1, "{case}");
            assert_eq!(
                run["Cmd"].as_array().unwrap()[4..],
                [
                    json!(format!("dm-{id}")),
                    json!(format!("sv-{id}")),
                    json!(first_address(&network.subnet))
                ],
                "{case}"
            );
            assert_eq!(run["HostConfig"]["NetworkMode"], "host", "{case}");
            assert_eq!(run["HostConfig"]["CapAdd"], json!(["NET_ADMIN"]), "{case}");
            assert!(run["HostConfig"].get("Privileged").is_none(), "{case}");
        } else {
            assert!(links.is_empty(), "{case}");
        }
        if !on_host {
            assert_eq!(
                network.joined["sealskin"],
                json!({ "DriverOpts": { SERVER_ENDPOINT.0: SERVER_ENDPOINT.1 } }),
                "{case}"
            );
            assert!(
                fleet(&running, |fleet| fleet.networks["sealskin"]
                    .joined
                    .contains_key(&gateway)),
                "the gateway leaves by the server's network: {case}"
            );
            assert_eq!(
                held_now,
                [
                    json!({ "network_mode": "container:sealskin", "cap_add": ["NET_ADMIN"], "labels": crate::provider::helpers::labels(HELPER_VALUE, "sealskin") })
                ],
                "{case}"
            );
            assert!(
                fleet(&running, |fleet| fleet
                    .removed
                    .iter()
                    .any(|gone| gone.command == json!(["nft", SERVER_RULES]))),
                "{case}"
            );
        } else {
            assert!(held_now.is_empty(), "{case}");
            assert!(!network.joined.contains_key("sealskin"), "{case}");
            assert_eq!(
                fleet(&running, |fleet| {
                    fleet.containers[&gateway].made["HostConfig"]["NetworkMode"].clone()
                }),
                "bridge",
                "the host's namespace takes none of the gateway's settings: {case}"
            );
        }
        drop(hold);
        // The server's namespace is held once, however many gateways it joins.
        let other = wireguard("proton", 0);
        acquire(&app, &other, &endpoint(&other, 0), "second", &no_step)
            .await
            .unwrap();
        assert_eq!(held(&running), held_now, "{case}");
    }
}

#[tokio::test]
async fn a_gateway_falls_back_to_a_bridge_where_macvlan_is_refused() {
    crate::logging::captured::start();
    let dir = tempfile::tempdir().unwrap();
    let (app, running) = on_docker(dir.path(), &[]).await;
    server_on(&app, &running, Some("sealskin"), false);
    let record = wireguard("fallback", 0);
    fleet(&running, |fleet| fleet.dummy_refused = true);
    let (got, _dummyless) = acquire(&app, &record, &endpoint(&record, 0), "zero", &no_step)
        .await
        .unwrap();
    fleet(&running, |fleet| {
        let network = got["network"].as_str().unwrap();
        assert_eq!(fleet.networks[network].made["Driver"], "bridge");
        fleet.dummy_refused = false;
        fleet.macvlan_refused = true;
    });
    let (got, _hold) = acquire(&app, &record, &endpoint(&record, 0), "first", &no_step)
        .await
        .unwrap();
    let network = got["network"].as_str().unwrap();
    let gateway = name_of(got["key"].as_str().unwrap());
    fleet(&running, |fleet| {
        assert_eq!(fleet.networks[network].made["Driver"], "bridge");
        assert_eq!(fleet.containers[&gateway].status, "running");
        assert_eq!(
            fleet.containers[&gateway].networks[network],
            got["gateway_ip"].as_str().unwrap()
        );
    });
    assert!(
        !crate::logging::captured::containing(&format!(
            "{gateway} could not serve a macvlan network"
        ))
        .is_empty()
    );
}

#[tokio::test]
async fn a_server_on_the_host_gets_a_bridge_where_the_host_takes_no_link() {
    let dir = tempfile::tempdir().unwrap();
    let (app, running) = on_docker(dir.path(), &[]).await;
    server_on(&app, &running, None, false);
    fleet(&running, |fleet| fleet.link_refused = true);
    let record = wireguard("linkless", 0);
    let (got, _hold) = acquire(&app, &record, &endpoint(&record, 0), "first", &no_step)
        .await
        .unwrap();
    let network = got["network"].as_str().unwrap();
    let gateway = name_of(got["key"].as_str().unwrap());
    assert_eq!(links(&running).len(), 1);
    fleet(&running, |fleet| {
        assert_eq!(fleet.networks[network].made["Driver"], "bridge");
        assert!(fleet.networks[network].joined.contains_key(&gateway));
    });
}

#[tokio::test]
async fn the_sessions_of_one_gateway_share_no_network() {
    let dir = tempfile::tempdir().unwrap();
    let (app, running) = on_docker(dir.path(), &[]).await;
    server_on(&app, &running, Some("sealskin"), false);
    let record = wireguard("mullvad", 0);
    let first_endpoint = endpoint(&record, 0);
    let (first, _a) = acquire(&app, &record, &first_endpoint, "alice", &no_step)
        .await
        .unwrap();
    let (second, bob) = acquire(&app, &record, &first_endpoint, "bob:app-2", &no_step)
        .await
        .unwrap();
    let key = first["key"].as_str().unwrap();
    assert_eq!(second["key"], key, "one gateway");
    let gateway = name_of(key);
    fleet(&running, |fleet| {
        assert_eq!(fleet.gateways(), std::slice::from_ref(&gateway));
        let made = fleet.containers[&gateway].clone();
        assert_eq!(made.labels[LAYOUT_LABEL.0], LAYOUT_LABEL.1);
        assert!(
            made.networks.contains_key("sealskin"),
            "it leaves by the server's network alone"
        );
    });
    let networks = [
        first["network"].as_str().unwrap(),
        second["network"].as_str().unwrap(),
    ];
    assert_eq!(
        networks,
        [
            crate::provider::networks::vpn_name("alice", key).as_str(),
            crate::provider::networks::vpn_name("bob", key).as_str(),
        ]
    );
    assert_eq!(
        (first["gateway_ip"].as_str(), second["gateway_ip"].as_str()),
        (Some("10.230.1.2"), Some("10.230.1.34")),
        "a /27 each"
    );
    for (session, got) in [("alice", &first), ("bob", &second)] {
        assert_eq!(
            std::fs::read_to_string(resolv_path(&app, key, session)).unwrap(),
            format!("nameserver {}\n", got["gateway_ip"].as_str().unwrap())
        );
    }
    app.sessions
        .write()
        .unwrap()
        .insert("alice".into(), json!({ "vpn": { "key": key } }));
    reconcile(&app).await;
    assert!(
        resolv_path(&app, key, "bob").exists(),
        "a launch in progress keeps its file"
    );
    let old = std::time::SystemTime::now() - Duration::from_secs(600);
    for session in ["alice", "bob"] {
        std::fs::File::options()
            .write(true)
            .open(resolv_path(&app, key, session))
            .unwrap()
            .set_modified(old)
            .unwrap();
    }
    reconcile(&app).await;
    assert!(
        resolv_path(&app, key, "bob").exists(),
        "however long its image takes to arrive"
    );
    drop(bob);
    reconcile(&app).await;
    assert!(resolv_path(&app, key, "alice").exists());
    assert!(
        !resolv_path(&app, key, "bob").exists(),
        "an ended session's file goes"
    );
}

#[tokio::test]
async fn a_gateway_an_earlier_server_started_takes_no_new_session_while_it_has_any() {
    let dir = tempfile::tempdir().unwrap();
    let (app, running) = on_docker(dir.path(), &[]).await;
    let record = wireguard("mullvad", 0);
    let endpoint = endpoint(&record, 0);
    let key = render::key_for(&text(&record, "id"), &text(&endpoint, "id"));
    let name = name_of(&key);
    fleet(&running, |fleet| {
        fleet.earlier_gateway(&name, "2026-10-14T00:00:00Z")
    });
    app.sessions
        .write()
        .unwrap()
        .insert("s".into(), json!({ "vpn": { "key": key } }));
    let refused = acquire(&app, &record, &endpoint, "new", &no_step).await;
    assert!(
        matches!(refused, Err(LaunchError::Refused(status, _)) if status == StatusCode::CONFLICT)
    );
    app.sessions.write().unwrap().clear();
    let (got, _hold) = acquire(&app, &record, &endpoint, "new", &no_step)
        .await
        .unwrap();
    assert_eq!(
        got["network"],
        crate::provider::networks::vpn_name("new", &key).as_str()
    );
    fleet(&running, |fleet| {
        assert!(
            !fleet.networks.contains_key(&name),
            "the shared network is gone"
        );
        assert_eq!(
            fleet.containers[&name].labels[LAYOUT_LABEL.0],
            LAYOUT_LABEL.1
        );
    });
}

#[tokio::test]
async fn an_updated_server_joins_the_network_an_earlier_ones_vpn_sessions_share() {
    let dir = tempfile::tempdir().unwrap();
    let (app, running) = on_docker(dir.path(), &[]).await;
    server_on(&app, &running, Some("sealskin"), false);
    let key = render::key_for("mullvad", "one");
    let name = name_of(&key);
    fleet(&running, |fleet| {
        fleet.earlier_gateway(&name, "2026-10-14T00:00:00Z")
    });
    app.sessions
        .write()
        .unwrap()
        .insert("s".into(), json!({ "vpn": { "key": key } }));
    reconcile(&app).await;
    fleet(&running, |fleet| {
        assert_eq!(
            fleet.networks[&name].joined.get("sealskin"),
            Some(&server_join("sealskin")["EndpointConfig"]),
            "with forwarding off there"
        );
        assert!(fleet.containers.contains_key(&name));
    });
}

#[tokio::test]
async fn a_server_started_again_beside_its_gateways_is_held_again() {
    let dir = tempfile::tempdir().unwrap();
    let (app, running) = on_docker(dir.path(), &[]).await;
    server_on(&app, &running, Some("sealskin"), false);
    gateway_of(
        &running,
        &wireguard("mullvad", 0),
        "running",
        "healthy",
        "2026-10-14T00:00:00Z",
    );
    reconcile(&app).await;
    reconcile(&app).await;
    assert_eq!(held(&running).len(), 1);
    // A node with no gateway has nothing the server is on to hold it for.
    fleet(&running, |fleet| {
        fleet
            .containers
            .retain(|name, _| !name.starts_with(NAME_PREFIX))
    });
    app.gateways.server_held.store(false, Ordering::SeqCst);
    reconcile(&app).await;
    assert_eq!(held(&running).len(), 1);
}

#[tokio::test]
async fn a_server_on_the_host_network_never_holds_the_host_to_forwarding_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let (app, running) = on_docker(dir.path(), &[]).await;
    server_on(&app, &running, Some("host"), false);
    gateway_of(
        &running,
        &wireguard("mullvad", 0),
        "running",
        "healthy",
        "2026-10-14T00:00:00Z",
    );
    reconcile(&app).await;
    assert!(held(&running).is_empty());
}

#[tokio::test]
async fn profile_cap_is_atomic_across_endpoints() {
    let dir = tempfile::tempdir().unwrap();
    let (app, running) = on_docker(dir.path(), &[]).await;
    let record = wireguard("capped", 1);
    other_node(&app);
    answer_polls(HashMap::new());
    let (first, second) = (endpoint(&record, 0), endpoint(&record, 1));
    let results = [
        acquire(&app, &record, &first, "contender", &no_step),
        acquire(&app, &record, &second, "contender", &no_step),
    ];
    let results = futures_util::future::join_all(results).await;
    assert_eq!(results.iter().filter(|result| result.is_ok()).count(), 1);
    let refused: Vec<StatusCode> = results
        .iter()
        .filter_map(|result| match result {
            Err(LaunchError::Refused(code, _)) => Some(*code),
            _ => None,
        })
        .collect();
    assert_eq!(refused, [StatusCode::CONFLICT]);
    assert_eq!(fleet(&running, |fleet| fleet.gateways().len()), 1);
    assert_eq!(tunnels(&app, &record).await.len(), 1);
}

#[tokio::test]
async fn a_capped_start_goes_on_without_the_store_or_a_peer_that_reports_gateways() {
    crate::logging::captured::start();
    let dir = tempfile::tempdir().unwrap();
    let (app, _running) = on_docker(dir.path(), &[]).await;
    let record = wireguard("unleased", 1);
    approve_self(&app);
    let node_id = other_node(&app);
    answer(
        &app,
        &node_id,
        json!({ "id": node_id, "name": "bravo", "roles": ["runtime"], "sessions": [] }),
    );
    // The store refuses the lease: where it would be is a file.
    let leases = Path::new(&app.settings.cluster_path).join("leases");
    std::fs::create_dir_all(&leases).unwrap();
    std::fs::write(leases.join("vpn"), "").unwrap();
    acquire(&app, &record, &endpoint(&record, 0), "one", &no_step)
        .await
        .unwrap();
    assert!(
        !crate::logging::captured::containing(
            "Counting the connections of 'unleased' without its lease"
        )
        .is_empty()
    );
    assert_eq!(polls(), [node_id]);
}

#[tokio::test]
async fn only_a_capped_start_in_a_cluster_asks_the_others() {
    for (cap, clustered) in [(0, true), (1, false)] {
        let dir = tempfile::tempdir().unwrap();
        let (app, _running) = on_docker(dir.path(), &[]).await;
        let record = wireguard("asked", cap);
        if clustered {
            approve_self(&app);
            let node_id = other_node(&app);
            answer(&app, &node_id, json!({ "id": node_id, "sessions": [] }));
        } else {
            answer_polls(HashMap::new());
        }
        acquire(&app, &record, &endpoint(&record, 0), "one", &no_step)
            .await
            .unwrap();
        assert!(polls().is_empty(), "cap {cap}");
        assert!(app.running.leases.lock().unwrap().is_empty(), "cap {cap}");
    }
}
