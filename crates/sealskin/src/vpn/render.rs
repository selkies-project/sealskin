// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! What a gateway of a profile and an endpoint is made of before it starts, as the Python server's
//! `vpn` makes it: its key (which names its container and network), the files it reads (the
//! sessions' `resolv.conf`, the tunnel's configuration, and an `env` file of shell assignments),
//! the name it joins a mesh under, and the free block of an address range a network takes (a
//! gateway's `/24` of `vpn_subnets`).

use indexmap::IndexMap;
use serde_json::{Map, Value};

use super::{MESH_KINDS, Unusable, is_address, mesh_egress, secret, truthy};
use crate::config_store::python_str;

/// The resolver a mesh gateway hands its sessions.
pub const MESH_RESOLVER: &str = "100.100.100.100";
/// The host of a gateway's `/24` the gateway holds.
pub const GATEWAY_HOST: u32 = 2;

/// The key of the gateway of a profile and an endpoint, which names its container and network.
#[must_use]
pub fn key_for(profile_id: &str, endpoint_id: &str) -> String {
    let digest = aws_lc_rs::digest::digest(
        &aws_lc_rs::digest::SHA256,
        format!("{profile_id}/{endpoint_id}").as_bytes(),
    );
    digest.as_ref()[..6]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn text(record: &Map<String, Value>, name: &str) -> String {
    record
        .get(name)
        .filter(|value| truthy(Some(value)))
        .map(python_str)
        .unwrap_or_default()
}

/// The name a gateway joins a mesh under: the profile's prefix, this node, and the gateway's key,
/// 63 characters at most.
#[must_use]
pub fn mesh_hostname(
    record: &Map<String, Value>,
    endpoint: &Map<String, Value>,
    node_id: &str,
) -> String {
    let prefix = match text(record, "mesh_prefix").trim() {
        "" => crate::server::node_id_for("sealskin"),
        named => crate::server::node_id_for(named),
    };
    // A node named after the server already carries the prefix; saying it twice helps nobody.
    let stem = if node_id == prefix || node_id.starts_with(&format!("{prefix}-")) {
        node_id.to_owned()
    } else {
        format!("{prefix}-{node_id}")
    };
    let key = key_for(&text(record, "id"), &text(endpoint, "id"));
    format!("{stem}-{}", &key[..6]).chars().take(63).collect()
}

/// Python's `shlex.quote`.
pub(crate) fn shell_quote(value: &str) -> String {
    if value.is_empty() {
        return "''".into();
    }
    let safe = value
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || b"_@%+=:,./-".contains(&byte));
    if safe {
        value.to_owned()
    } else {
        format!("'{}'", value.replace('\'', "'\"'\"'"))
    }
}

fn ipv4(address: &str) -> bool {
    is_address(address) && !address.contains(':')
}

/// The files a gateway reads for a profile and an endpoint, keyed by name, in the order the Python
/// server writes them; `node_addresses` are the node's own, which a mesh profile's `direct`
/// egress holds its sessions off (IPv4 alone, once each).
///
/// # Errors
///
/// The profile's secrets cannot be read.
pub fn render(
    record: &Map<String, Value>,
    endpoint: &Map<String, Value>,
    gateway_ip: &str,
    node_addresses: &[String],
    node_id: &str,
    store_key: &str,
) -> Result<IndexMap<String, String>, Unusable> {
    let secret = secret(record, store_key)?;
    let field =
        |map: &Map<String, Value>, name: &str| map.get(name).map(python_str).unwrap_or_default();
    let kind = field(record, "kind");
    let mut env: IndexMap<&str, String> = IndexMap::new();
    env.insert("KIND", kind.clone());
    env.insert("ENDPOINT_HOST", field(endpoint, "host"));
    env.insert("ENDPOINT_PORT", field(endpoint, "port"));
    env.insert("ENDPOINT_PROTO", field(endpoint, "proto"));
    for name in ["DNS_UPSTREAM", "WG_ADDRESS", "WG_MTU"] {
        env.insert(name, String::new());
    }
    let mut files = IndexMap::new();
    files.insert(
        "resolv.conf".to_owned(),
        format!("nameserver {gateway_ip}\n"),
    );
    let template = field(&secret, "template");
    if kind == "wireguard" {
        let interface: IndexMap<String, String> = template
            .lines()
            .filter_map(|line| line.split_once('='))
            .map(|(name, value)| (name.trim().to_owned(), value.trim().to_owned()))
            .collect();
        let get = |name: &str| interface.get(name).cloned().unwrap_or_default();
        env.insert("WG_ADDRESS", get("Address"));
        env.insert("WG_MTU", get("MTU"));
        let dns: Vec<&str> = interface
            .get("DNS")
            .map(String::as_str)
            .unwrap_or_default()
            .split(',')
            .map(str::trim)
            .filter(|server| !server.is_empty() && ipv4(server))
            .collect();
        env.insert("DNS_UPSTREAM", dns.join(" "));
        let endpoint_id = field(endpoint, "id");
        let mut peer = vec![format!("PublicKey = {}", field(endpoint, "public_key"))];
        if let Some(preshared) = secret
            .get("preshared_keys")
            .and_then(|keys| keys.get(&endpoint_id))
            .filter(|key| truthy(Some(key)))
        {
            peer.push(format!("PresharedKey = {}", python_str(preshared)));
        }
        let allowed = match text(endpoint, "allowed_ips") {
            allowed if allowed.is_empty() => "0.0.0.0/0".to_owned(),
            allowed => allowed,
        };
        peer.extend([
            format!(
                "Endpoint = {}:{}",
                field(endpoint, "host"),
                field(endpoint, "port")
            ),
            format!("AllowedIPs = {allowed}"),
            "PersistentKeepalive = 25".to_owned(),
        ]);
        let Some(private_key) = interface.get("PrivateKey") else {
            return Err(Unusable(
                "The VPN profile's template has no PrivateKey.".into(),
            ));
        };
        files.insert(
            "wg0.conf".into(),
            format!(
                "[Interface]\nPrivateKey = {private_key}\n\n[Peer]\n{}\n",
                peer.join("\n")
            ),
        );
    } else if MESH_KINDS.contains(&kind.as_str()) {
        env.insert("CONTROL_URL", text(record, "control_url"));
        env.insert("MESH_HOSTNAME", mesh_hostname(record, endpoint, node_id));
        env.insert("MESH_TAGS", text(record, "mesh_tags"));
        let direct = record
            .get("mesh_direct")
            .is_none_or(|direct| truthy(Some(direct)));
        env.insert("MESH_DIRECT", if direct { "1" } else { "0" }.into());
        env.insert("MESH_EGRESS", mesh_egress(record));
        env.insert("MESH_EXIT_NODE", text(record, "mesh_exit_node"));
        env.insert("MESH_RESOLVER", MESH_RESOLVER.into());
        let mut held: Vec<&str> = Vec::new();
        for address in node_addresses.iter().map(|address| address.trim()) {
            if ipv4(address) && !held.contains(&address) {
                held.push(address);
            }
        }
        env.insert("NODE_ADDRESSES", held.join(","));
        files.insert(
            "join.key".into(),
            format!("{}\n", field(&secret, "join_key")),
        );
    } else {
        files.insert("client.ovpn".into(), template.clone());
        let username = text(&secret, "username");
        if !username.is_empty() {
            files.insert(
                "auth.txt".into(),
                format!("{username}\n{}\n", field(&secret, "password")),
            );
        }
        let pushed: Vec<&str> = template
            .lines()
            .filter_map(|line| line.strip_prefix("dhcp-option DNS "))
            .filter_map(|rest| rest.split_whitespace().next())
            .filter(|server| is_address(server))
            .collect();
        env.insert("DNS_UPSTREAM", pushed.join(" "));
    }
    files.insert(
        "env".into(),
        env.iter()
            .map(|(name, value)| format!("{name}={}\n", shell_quote(value)))
            .collect(),
    );
    Ok(files)
}

/// The first `/24` of `pool` (`vpn_subnets`, host bits allowed) that no subnet in `used` overlaps.
///
/// # Errors
///
/// None is left, or the pool is no IPv4 network of `/24` or wider.
pub fn free_subnet(pool: &str, used: &[String]) -> Result<String, String> {
    free_block(pool, used, 24, "vpn_subnets")
}

/// The first `/bits` block of `pool` (the setting `name`, host bits allowed) that no subnet in
/// `used` overlaps.
///
/// # Errors
///
/// None is left, or the pool is no IPv4 network a `/bits` block fits in.
pub fn free_block(pool: &str, used: &[String], bits: u32, name: &str) -> Result<String, String> {
    let parse = |network: &str| -> Option<(u32, u32)> {
        let (address, prefix) = network
            .trim()
            .split_once('/')
            .unwrap_or((network.trim(), "32"));
        let address: std::net::Ipv4Addr = address.parse().ok()?;
        let prefix: u32 = prefix.parse().ok().filter(|prefix| *prefix <= 32)?;
        let mask = u32::MAX.checked_shl(32 - prefix).unwrap_or(0);
        Some((u32::from(address) & mask, prefix))
    };
    let (base, prefix) = parse(pool)
        .filter(|(_, prefix)| *prefix <= bits)
        .ok_or_else(|| format!("{name} ({pool}) is no IPv4 range a /{bits} fits in."))?;
    let taken: Vec<(u32, u32)> = used.iter().filter_map(|network| parse(network)).collect();
    let size = |prefix: u32| 1u64 << (32 - prefix);
    let block = size(bits);
    let overlaps = |start: u32, (other, other_prefix): (u32, u32)| {
        let (start, other) = (u64::from(start), u64::from(other));
        start < other + size(other_prefix) && other < start + block
    };
    (0..size(prefix) / block)
        .filter_map(|index| u32::try_from(u64::from(base) + index * block).ok())
        .find(|start| !taken.iter().any(|taken| overlaps(*start, *taken)))
        .map(|start| format!("{}/{bits}", std::net::Ipv4Addr::from(start)))
        .ok_or_else(|| format!("No free /{bits} is left in {name} ({pool})."))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn object(value: &Value) -> Map<String, Value> {
        value.as_object().cloned().expect("an object")
    }

    #[test]
    fn a_gateways_files_are_rendered_as_python_renders_them() {
        let cases: Value =
            serde_json::from_str(include_str!("../../tests/fixtures/vpn/render.json"))
                .expect("the fixture");
        for case in cases.as_array().expect("cases") {
            let addresses: Vec<String> = case["node_addresses"]
                .as_array()
                .expect("addresses")
                .iter()
                .map(python_str)
                .collect();
            let files = render(
                &object(&case["record"]),
                &object(&case["endpoint"]),
                case["gateway_ip"].as_str().expect("an address"),
                &addresses,
                "east-1",
                "",
            )
            .expect("rendered");
            let expected: Vec<(String, String)> = object(&case["files"])
                .into_iter()
                .map(|(name, content)| (name, python_str(&content)))
                .collect();
            let got: Vec<(String, String)> = files.into_iter().collect();
            assert_eq!(got, expected, "{}", case["record"]["id"]);
        }
    }

    #[test]
    fn a_gateways_key_and_mesh_name_are_pythons() {
        let cases: Value = serde_json::from_str(include_str!("../../tests/fixtures/vpn/keys.json"))
            .expect("the fixture");
        for case in cases.as_array().expect("cases") {
            let (record, endpoint) = (object(&case["record"]), object(&case["endpoint"]));
            assert_eq!(
                key_for(&text(&record, "id"), &text(&endpoint, "id")),
                case["key"].as_str().expect("a key")
            );
            assert_eq!(
                mesh_hostname(&record, &endpoint, case["node_id"].as_str().expect("an id")),
                case["hostname"].as_str().expect("a name"),
                "{case}"
            );
        }
    }

    #[test]
    fn a_gateways_subnet_is_the_first_free_one_python_picks() {
        let cases: Value =
            serde_json::from_str(include_str!("../../tests/fixtures/vpn/subnets.json"))
                .expect("the fixture");
        for case in cases.as_array().expect("cases") {
            let mut used: Vec<String> = case["used"]
                .as_array()
                .expect("used")
                .iter()
                .map(python_str)
                .collect();
            used.extend(["fd00:1::/64".to_owned(), "not a subnet".to_owned()]);
            let picked = free_block(
                case["pool"].as_str().expect("a pool"),
                &used,
                24,
                "vpn_subnets",
            );
            let expected = match &case["picked"] {
                Value::String(subnet) => Ok(subnet.clone()),
                error => Err(error["error"].as_str().expect("an error").to_owned()),
            };
            assert_eq!(picked, expected, "{case}");
        }
        assert_eq!(shell_quote("it's"), "'it'\"'\"'s'");
        assert_eq!(
            json!(shell_quote("a@b%c+d=e:f,g./h-_")),
            json!("a@b%c+d=e:f,g./h-_")
        );
    }
}
