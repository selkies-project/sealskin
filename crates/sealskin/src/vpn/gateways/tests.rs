// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

#![expect(clippy::unwrap_used, reason = "tests")]

use super::*;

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
fn the_requests_of_a_gateways_network_are_docker_pys() {
    let fixture: Value =
        serde_json::from_str(include_str!("../../../tests/fixtures/docker/networks.json")).unwrap();
    let labels = json!({ "sealskin.managed-by": "sealskin-vpn", "app.kubernetes.io/instance": "node", "sealskin.vpn": "5290d3bca48e" });
    for (index, driver) in ["macvlan", "bridge"].into_iter().enumerate() {
        assert_eq!(
            network_body(
                "sealskin-vpn-5290d3bca48e",
                driver,
                "10.230.0.0/24",
                &labels
            ),
            fixture[index]["body"]
        );
    }
    assert_eq!(
        json!({ "Container": "0123abcd", "EndpointConfig": {} }),
        fixture[2]["body"]
    );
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
            "Retries": flag("retries").parse::<u64>().unwrap(),
        })
    );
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

#[test]
fn a_capped_start_waits_for_no_other_gateway() {
    let gateways = Gateways::default();
    let (record, first, second) = capped(2);
    assert_eq!(gateways.reserve(&record, &first, &[], "alpha"), Ok(()));
    assert_eq!(gateways.reserve(&record, &second, &[], "alpha"), Ok(()));
    assert_eq!(gateways.held().len(), 2);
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

#[test]
fn the_cap_counts_a_gateway_another_node_holds_for_a_launch() {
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
