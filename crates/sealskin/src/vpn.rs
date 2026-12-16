// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! VPN profiles, as the Python server's `vpn` keeps them.
//!
//! A profile is what an administrator imported from a provider's config files: a template (an
//! OpenVPN client config without its `remote` lines, or a WireGuard `[Interface]`), the
//! credentials the template asks for, and an endpoint list with one entry per server the files
//! named. A bundle of a provider's files is one template and a long endpoint list where the files
//! differ in the server alone; files whose template differs become profiles of their own. A mesh
//! profile (Tailscale, or a self-hosted Headscale) is a coordination plane's address and a key,
//! its one endpoint the plane.
//!
//! The record is shared (`vpn_profiles_path`): every node reads the name, the endpoints, which of
//! them are published, the connection cap, and who may use the profile. The template, the
//! OpenVPN username and password, the WireGuard preshared keys, and a mesh's join key are the
//! profile's secrets: with a store key they are sealed under the cluster key
//! ([`crate::filecrypt::wrap`]), and without one kept as they are.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::{RwLock, RwLockReadGuard, RwLockWriteGuard};

use regex::Regex;
use serde_json::{Map, Value, json};

use crate::{filecrypt, fsutil, persistence};

pub mod gateways;
pub mod hubs;
pub mod kube;
pub mod render;
pub mod urls;

/// The kinds of profile.
pub const KINDS: [&str; 3] = ["wireguard", "openvpn", "tailscale"];
/// Kinds that join a coordination plane rather than dial one server.
pub const MESH_KINDS: [&str; 1] = ["tailscale"];
/// How a mesh profile's sessions leave what the mesh does not answer for.
pub const MESH_EGRESS_MODES: [&str; 3] = ["direct", "mesh", "exit"];
/// The largest upload an import reads.
pub const MAX_BUNDLE_BYTES: u64 = 64 * 1024 * 1024;
const MAX_FILE_BYTES: u64 = 1024 * 1024;
const MAX_FILES: usize = 20_000;
const CONFIG_SUFFIXES: [&str; 2] = [".ovpn", ".conf"];
/// OpenVPN options the template does without: the server picks the endpoint, and Windows-only ones.
const OVPN_DROPPED: [&str; 7] = [
    "remote",
    "proto",
    "port",
    "remote-random",
    "block-outside-dns",
    "windows-driver",
    "nobind",
];
/// OpenVPN options that run a program or open a control channel in the gateway, which runs as
/// root; dropped at import.
const OVPN_SCRIPTS: [&str; 27] = [
    "up",
    "down",
    "up-restart",
    "down-pre",
    "route-up",
    "route-pre-down",
    "ipchange",
    "tls-verify",
    "tls-export-cert",
    "auth-user-pass-verify",
    "client-connect",
    "client-disconnect",
    "learn-address",
    "plugin",
    "script-security",
    "dns-updown",
    "management",
    "management-client",
    "iproute",
    "config",
    "cd",
    "chroot",
    "log",
    "log-append",
    "status",
    "writepid",
    "echo",
];
/// The inline blocks OpenVPN reads; any other tag is refused, since what follows it would be kept
/// unread.
const OVPN_INLINE: [&str; 15] = [
    "ca",
    "cert",
    "key",
    "extra-certs",
    "dh",
    "secret",
    "tls-auth",
    "tls-crypt",
    "tls-crypt-v2",
    "crl-verify",
    "connection",
    "peer-fingerprint",
    "verify-hash",
    "auth-user-pass",
    "http-proxy-user-pass",
];
/// OpenVPN options that name a file, each read into the inline block of its name.
const OVPN_FILES: [&str; 7] = [
    "ca",
    "cert",
    "key",
    "tls-auth",
    "tls-crypt",
    "tls-crypt-v2",
    "crl-verify",
];
const OVPN_BINARY: [&str; 1] = ["pkcs12"];
/// WireGuard interface keys the template keeps; the gateway sets the routes and the rest.
const WG_INTERFACE: [&str; 4] = ["PrivateKey", "Address", "DNS", "MTU"];

/// A record or edit the server refuses, in the words of the Python server's `ValueError`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refused(pub String);

fn refused<T>(why: impl Into<String>) -> Result<T, Refused> {
    Err(Refused(why.into()))
}

/// Python's `str.isspace` for one character.
fn is_space(ch: char) -> bool {
    ch.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&ch)
}

/// Python's `str.strip()`.
fn strip(text: &str) -> &str {
    text.trim_matches(is_space)
}

/// Python's `str.split()`.
fn split(text: &str) -> Vec<&str> {
    text.split(is_space)
        .filter(|part| !part.is_empty())
        .collect()
}

/// The first `count` characters, as Python's `text[:count]`.
fn head(text: &str, count: usize) -> String {
    text.chars().take(count).collect()
}

fn hex_id() -> String {
    crate::catalog::random_uuid().replace('-', "")[..12].to_owned()
}

fn digits(text: &str) -> bool {
    !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit())
}

/// A whole number of ASCII digits, past `i64` held at its end, which no port is.
fn number(text: &str) -> i64 {
    text.parse::<i64>().unwrap_or(i64::MAX)
}

/// Python's `repr` of text, shortened as pydantic shows an input.
fn input_repr(text: &str) -> String {
    let quoted = if text.contains('\'') && !text.contains('"') {
        format!("\"{text}\"")
    } else {
        format!("'{}'", text.replace('\\', "\\\\").replace('\'', "\\'"))
    };
    let chars: Vec<char> = quoted.chars().collect();
    if chars.len() > 50 {
        let start: String = chars[..25].iter().collect();
        let end: String = chars[chars.len() - 24..].iter().collect();
        format!("{start}...{end}")
    } else {
        quoted
    }
}

/// An endpoint as the Python server's `VpnEndpoint` model takes it, `has_preshared_key` with it
/// where `flag` is given; pydantic's account of the fields it refuses otherwise.
///
/// # Errors
///
/// A host or label out of its length, a port outside 1-65535.
pub fn endpoint_model(
    id: &str,
    endpoint: &Endpoint,
    flag: Option<bool>,
) -> Result<Map<String, Value>, Refused> {
    let Endpoint {
        label,
        host,
        port,
        proto,
        public_key,
        allowed_ips,
        ..
    } = endpoint;
    let port = *port;
    let mut errors = Vec::new();
    let mut length = |name: &str, text: &str, most: usize| {
        let count = text.chars().count();
        let (why, kind) = if count < 1 {
            (
                "String should have at least 1 character".to_owned(),
                "string_too_short",
            )
        } else if count > most {
            (
                format!("String should have at most {most} characters"),
                "string_too_long",
            )
        } else {
            return;
        };
        errors.push(format!(
            "{name}\n  {why} [type={kind}, input_value={}, input_type=str]\n    For further information visit https://errors.pydantic.dev/2.14/v/{kind}",
            input_repr(text)
        ));
    };
    length("label", label, 120);
    length("host", host, 253);
    let bound = if port < 1 {
        Some(("greater than or equal to 1", "greater_than_equal"))
    } else if port > 65_535 {
        Some(("less than or equal to 65535", "less_than_equal"))
    } else {
        None
    };
    if let Some((why, kind)) = bound {
        errors.push(format!(
            "port\n  Input should be {why} [type={kind}, input_value={port}, input_type=int]\n    For further information visit https://errors.pydantic.dev/2.14/v/{kind}"
        ));
    }
    if !errors.is_empty() {
        let plural = if errors.len() == 1 { "" } else { "s" };
        return refused(format!(
            "{} validation error{plural} for VpnEndpoint\n{}",
            errors.len(),
            errors.join("\n")
        ));
    }
    let mut endpoint = json!({
        "id": id,
        "label": label,
        "host": host,
        "port": port,
        "proto": proto,
        "public_key": public_key,
        "allowed_ips": allowed_ips,
    });
    if let (Some(flag), Some(endpoint)) = (flag, endpoint.as_object_mut()) {
        endpoint.insert("has_preshared_key".into(), json!(flag));
    }
    let Value::Object(endpoint) = endpoint else {
        unreachable!("an object literal")
    };
    Ok(endpoint)
}

// --- The secrets ----------------------------------------------------------------

/// A profile whose secrets this node cannot read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unusable(pub String);

/// Keep a profile's secrets in its record, sealed when the cluster has a store key.
pub fn store_secret(record: &mut Map<String, Value>, secret: &Map<String, Value>, store_key: &str) {
    record.shift_remove("secret");
    record.shift_remove("sealed");
    if filecrypt::enabled(store_key) {
        let sealed = filecrypt::wrap(
            store_key,
            crate::audit::python_dumps(&Value::Object(secret.clone()), false).as_bytes(),
        );
        record.insert("sealed".into(), Value::Object(sealed));
    } else {
        record.insert("secret".into(), Value::Object(secret.clone()));
    }
}

/// A profile's secrets.
///
/// # Errors
///
/// Sealed under another store key, damaged, or missing what the kind needs.
pub fn secret(
    record: &Map<String, Value>,
    store_key: &str,
) -> Result<Map<String, Value>, Unusable> {
    if let Some(Value::Object(sealed)) = record.get("sealed") {
        let opened =
            filecrypt::unwrap(store_key, sealed, "The VPN profile's secret").map_err(Unusable)?;
        return match serde_json::from_slice(&opened) {
            Ok(Value::Object(secret)) => Ok(secret),
            _ => Err(Unusable("The VPN profile's secret is damaged.".into())),
        };
    }
    let mesh = MESH_KINDS.contains(
        &record
            .get("kind")
            .and_then(Value::as_str)
            .unwrap_or_default(),
    );
    let needed = if mesh { "join_key" } else { "template" };
    match record.get("secret") {
        Some(Value::Object(secret)) if truthy(secret.get(needed)) => Ok(secret.clone()),
        _ if mesh => Err(Unusable("The VPN profile has no join key.".into())),
        _ => Err(Unusable("The VPN profile has no template.".into())),
    }
}

/// Python's truth of a value.
fn truthy(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::Bool(flag)) => *flag,
        Some(Value::Number(number)) => number.as_f64().is_some_and(|number| number != 0.0),
        Some(Value::String(text)) => !text.is_empty(),
        Some(Value::Array(items)) => !items.is_empty(),
        Some(Value::Object(map)) => !map.is_empty(),
    }
}

/// Whether this node can read a profile's secrets.
#[must_use]
pub fn readable(record: &Map<String, Value>, store_key: &str) -> bool {
    secret(record, store_key).is_ok()
}

fn endpoints(record: &Map<String, Value>) -> Vec<Map<String, Value>> {
    record
        .get("endpoints")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|endpoint| endpoint.as_object().cloned())
        .collect()
}

fn id_of(endpoint: &Map<String, Value>) -> &str {
    endpoint
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or_default()
}

/// An endpoint of a profile by id.
#[must_use]
pub fn endpoint_of(record: &Map<String, Value>, endpoint_id: &str) -> Option<Map<String, Value>> {
    endpoints(record)
        .into_iter()
        .find(|endpoint| id_of(endpoint) == endpoint_id)
}

/// The endpoints a profile offers users, in order: the published ones, else the first.
#[must_use]
pub fn offered(record: &Map<String, Value>) -> Vec<Map<String, Value>> {
    let all = endpoints(record);
    let chosen: Vec<Map<String, Value>> = texts(record.get("published"))
        .iter()
        .filter_map(|id| all.iter().find(|endpoint| id_of(endpoint) == id).cloned())
        .collect();
    if chosen.is_empty() {
        all.into_iter().take(1).collect()
    } else {
        chosen
    }
}

fn texts(value: Option<&Value>) -> Vec<String> {
    value
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|item| item.as_str().map(str::to_owned))
        .collect()
}

/// Whether a user may pick a profile: the record's `users` and `groups` lists, `all` for
/// everyone.
#[must_use]
pub fn can_access(record: &Map<String, Value>, username: &str, groups: &[String]) -> bool {
    let listed = |name: &str| match record.get(name) {
        None | Some(Value::Null) => vec!["all".to_owned()],
        value => texts(value),
    };
    let (users, allowed) = (listed("users"), listed("groups"));
    if users.iter().any(|user| user == "all" || user == username)
        || allowed.iter().any(|group| group == "all")
    {
        return true;
    }
    groups.iter().any(|group| allowed.contains(group))
}

/// A user's groups as the VPN checks read them: the record's, else the effective settings'.
#[must_use]
pub fn groups_of(groups: &[String], effective: &Map<String, Value>) -> Vec<String> {
    if groups.is_empty() {
        texts(effective.get("groups"))
    } else {
        groups.to_vec()
    }
}

/// The profiles the launcher offers a user, by name, each with the endpoints it offers
/// (`VpnChoice`); none where VPNs are closed to the user.
#[must_use]
pub fn choices_for(
    kept: &Map<String, Value>,
    username: &str,
    groups: &[String],
    effective: &Map<String, Value>,
) -> Vec<Value> {
    if !truthy(effective.get("vpn")) {
        return Vec::new();
    }
    let mut choices: Vec<Value> = kept
        .values()
        .filter_map(Value::as_object)
        .filter(|record| can_access(record, username, groups))
        .map(|record| {
            let endpoints: Vec<Value> = offered(record)
                .iter()
                .map(|endpoint| json!({ "id": endpoint["id"], "label": endpoint["label"] }))
                .collect();
            json!({ "id": record["id"], "name": record["name"], "kind": record["kind"], "endpoints": endpoints })
        })
        .collect();
    choices.sort_by_key(|choice| choice["name"].as_str().unwrap_or_default().to_lowercase());
    choices
}

/// A profile and one of its endpoints.
pub type Chosen = (Map<String, Value>, Map<String, Value>);

/// A launch's VPN choice resolved to a profile and an endpoint, as `vpn.choose` refuses it: 403
/// where VPNs or the profile are closed to the user, 404 for a profile or endpoint not offered,
/// 503 where this node cannot read the profile.
///
/// # Errors
///
/// The status and what the Python server says.
pub fn choose(
    kept: &Map<String, Value>,
    profile_id: &str,
    endpoint_id: Option<&str>,
    user: Option<(&str, bool, &[String])>,
    effective: &Map<String, Value>,
    store_key: &str,
) -> Result<Chosen, (u16, &'static str)> {
    if !truthy(effective.get("vpn")) {
        return Err((403, "VPNs are not open to this account."));
    }
    let Some(record) = kept.get(profile_id).and_then(Value::as_object) else {
        return Err((404, "That VPN profile is gone."));
    };
    if let Some((username, false, groups)) = user
        && !can_access(record, username, groups)
    {
        return Err((403, "That VPN profile is not open to this account."));
    }
    let offered = offered(record);
    let endpoint = match endpoint_id.filter(|id| !id.is_empty()) {
        Some(id) => offered.into_iter().find(|endpoint| id_of(endpoint) == id),
        None => offered.into_iter().next(),
    };
    let Some(endpoint) = endpoint else {
        return Err((404, "That VPN endpoint is not offered."));
    };
    if !readable(record, store_key) {
        return Err((
            503,
            "This node cannot read the VPN profile's secrets; its store key differs.",
        ));
    }
    Ok((record.clone(), endpoint))
}

/// How a mesh profile's sessions leave what the mesh does not answer for; a profile that names a
/// peer and nothing else leaves by it.
#[must_use]
pub fn mesh_egress(record: &Map<String, Value>) -> String {
    let mode = record
        .get("mesh_egress")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if MESH_EGRESS_MODES.contains(&mode) {
        mode.to_owned()
    } else if truthy(record.get("mesh_exit_node")) {
        "exit".into()
    } else {
        "direct".into()
    }
}

/// Python's `str(value)` of a record's field, empty for none.
fn text_of(record: &Map<String, Value>, name: &str) -> String {
    match record.get(name) {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(text)) => text.clone(),
        Some(Value::Bool(false)) => String::new(),
        Some(other) if !truthy(Some(other)) => String::new(),
        Some(other) => other.to_string(),
    }
}

/// A profile as the dashboard shows it (`VpnProfileView`), with the gateways up for it.
#[must_use]
pub fn view(record: &Map<String, Value>, tunnels: Vec<Value>, store_key: &str) -> Value {
    let (has_credentials, keys) = secret(record, store_key).map_or((false, Map::new()), |secret| {
        (
            truthy(secret.get("username")),
            secret
                .get("preshared_keys")
                .and_then(Value::as_object)
                .cloned()
                .unwrap_or_default(),
        )
    });
    let shown: Vec<Value> = endpoints(record)
        .into_iter()
        .map(|endpoint| {
            let text = |name: &str, default: &str| {
                endpoint
                    .get(name)
                    .and_then(Value::as_str)
                    .unwrap_or(default)
                    .to_owned()
            };
            json!({
                "id": text("id", ""),
                "label": text("label", ""),
                "host": text("host", ""),
                "port": endpoint.get("port").cloned().unwrap_or(Value::Null),
                "proto": text("proto", "udp"),
                "public_key": text("public_key", ""),
                "allowed_ips": text("allowed_ips", "0.0.0.0/0"),
                "has_preshared_key": keys.contains_key(id_of(&endpoint)),
            })
        })
        .collect();
    let listed = |name: &str| {
        let items = texts(record.get(name));
        if items.is_empty() {
            vec!["all".to_owned()]
        } else {
            items
        }
    };
    let created = record.get("created").and_then(Value::as_f64).unwrap_or(0.0);
    json!({
        "id": record.get("id").cloned().unwrap_or(Value::Null),
        "name": record.get("name").cloned().unwrap_or(Value::Null),
        "kind": record.get("kind").cloned().unwrap_or(Value::Null),
        "endpoints": shown,
        "control_url": text_of(record, "control_url"),
        "mesh_direct": truthy(record.get("mesh_direct")),
        "mesh_egress": mesh_egress(record),
        "mesh_exit_node": text_of(record, "mesh_exit_node"),
        "published": texts(record.get("published")),
        "max_tunnels": record.get("max_tunnels").and_then(Value::as_i64).unwrap_or(0),
        "users": listed("users"),
        "groups": listed("groups"),
        "has_credentials": has_credentials,
        "needs_credentials": truthy(record.get("needs_credentials")),
        "tunnels": tunnels,
        "created": serde_json::Number::from_f64(created).map_or(Value::Null, Value::Number),
    })
}

// --- Importing provider bundles -------------------------------------------------

/// A template and its endpoints, as one or more config files describe them.
#[derive(Debug, Clone)]
pub struct Parsed {
    /// `wireguard` or `openvpn`.
    pub kind: &'static str,
    /// The config without what names a server.
    pub template: String,
    /// The servers: `host`, `port`, `proto`, `label`, and for WireGuard `public_key`,
    /// `preshared_key`, `allowed_ips`.
    pub endpoints: Vec<Endpoint>,
    /// Whether the OpenVPN template asks for a username and password.
    pub needs_credentials: bool,
    /// The files the group came from.
    pub files: Vec<String>,
}

/// A server a config names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Endpoint {
    /// Its host name or address.
    pub host: String,
    /// Its port.
    pub port: i64,
    /// `udp` or `tcp`.
    pub proto: String,
    /// The WireGuard peer's public key.
    pub public_key: String,
    /// The WireGuard peer's preshared key.
    pub preshared_key: String,
    /// The WireGuard peer's allowed addresses.
    pub allowed_ips: String,
    /// What users see.
    pub label: String,
}

impl Endpoint {
    fn key(&self) -> (&str, i64, &str, &str) {
        (&self.host, self.port, &self.proto, &self.public_key)
    }
}

fn is_address(host: &str) -> bool {
    host.parse::<std::net::IpAddr>().is_ok()
}

/// An OpenVPN option value without the quotes it may carry.
fn unquote(value: &str) -> &str {
    let value = strip(value);
    let mut chars = value.chars();
    match (chars.next(), chars.next_back()) {
        (Some(first), Some(last)) if first == last && (first == '"' || first == '\'') => {
            &value[1..value.len() - 1]
        }
        _ => value,
    }
}

fn dirname(path: &str) -> &str {
    let cut = path.rfind('/').map_or(0, |slash| slash + 1);
    let head = &path[..cut];
    let trimmed = head.trim_end_matches('/');
    if trimmed.is_empty() { head } else { trimmed }
}

fn join(folder: &str, name: &str) -> String {
    if name.starts_with('/') || folder.is_empty() {
        name.to_owned()
    } else if folder.ends_with('/') {
        format!("{folder}{name}")
    } else {
        format!("{folder}/{name}")
    }
}

/// A support file a config names, looked for beside the config, then anywhere in the bundle by
/// name.
fn find_file<'a>(files: &'a [(String, Vec<u8>)], name: &str, near: &str) -> Option<&'a [u8]> {
    let name = unquote(name);
    let by_path = |wanted: &str| {
        files
            .iter()
            .find(|(path, _)| path == wanted)
            .map(|(_, content)| content.as_slice())
    };
    for candidate in [
        fsutil::normpath(&join(dirname(near), name)),
        name.to_owned(),
        fsutil::basename(name).to_owned(),
    ] {
        if let Some(found) = by_path(&candidate) {
            return Some(found);
        }
    }
    let base = fsutil::basename(name);
    let mut matches = files
        .iter()
        .filter(|(path, _)| fsutil::basename(path) == base);
    match (matches.next(), matches.next()) {
        (Some((_, content)), None) => Some(content.as_slice()),
        _ => None,
    }
}

/// An option's name as OpenVPN reads it: without the quotes and the leading dashes it allows.
fn option_name(path: &str, token: &str) -> Result<String, Refused> {
    let name = token.trim_matches(|ch| ch == '"' || ch == '\'');
    let name = name.strip_prefix("--").unwrap_or(name);
    if name.is_empty()
        || !name
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
    {
        return refused(format!(
            "'{path}' has an option the gateway cannot read: '{}'.",
            head(token, 40)
        ));
    }
    Ok(name.to_owned())
}

fn proto(value: &str) -> String {
    if unquote(value).to_lowercase().starts_with("tcp") {
        "tcp".into()
    } else {
        "udp".into()
    }
}

fn setenv_name(name: &str) -> bool {
    static NAME: std::sync::LazyLock<Regex> = std::sync::LazyLock::new(|| {
        #[expect(clippy::expect_used, reason = "a literal pattern")]
        Regex::new(r"^[A-Z][A-Z0-9_]*$").expect("a pattern")
    });
    // Python's `(?!LD_|BASH_|PATH$|ENV$|IFS$|HOME$|SHELL$)`: the loader's and the shell's names.
    NAME.is_match(name)
        && !name.starts_with("LD_")
        && !name.starts_with("BASH_")
        && !["PATH", "ENV", "IFS", "HOME", "SHELL"].contains(&name)
}

/// One OpenVPN config reduced to a template and its remotes.
///
/// # Errors
///
/// A config that names a file the bundle lacks, or one the gateway cannot use.
#[expect(
    clippy::too_many_lines,
    reason = "one pass over the config, as OpenVPN reads it"
)]
pub fn parse_openvpn(
    path: &str,
    text: &str,
    files: &[(String, Vec<u8>)],
) -> Result<Parsed, Refused> {
    let mut kept: Vec<String> = Vec::new();
    let mut remotes: Vec<(String, Option<i64>, Option<String>)> = Vec::new();
    let (mut default_port, mut default_proto) = (None, None);
    let mut needs_credentials = false;
    let mut inline: Option<String> = None;
    let mut dropped: Vec<String> = Vec::new();
    for raw in crate::widgets::documents::split_lines(text) {
        let line = raw.trim_end_matches(is_space);
        if let Some(block) = &inline {
            // OpenVPN ends a block at a line that starts with the closing tag, whatever follows it.
            if strip(line).starts_with("</") {
                if strip(line) != format!("</{block}>") {
                    return refused(format!(
                        "'{path}' has a malformed end of its <{block}> block."
                    ));
                }
                inline = None;
                kept.push(strip(line).to_owned());
            } else {
                kept.push(line.to_owned());
            }
            continue;
        }
        let stripped = strip(line);
        if stripped.is_empty() || stripped.starts_with('#') || stripped.starts_with(';') {
            continue;
        }
        if let Some(tag) = stripped
            .strip_prefix('<')
            .and_then(|rest| rest.strip_suffix('>'))
            .filter(|tag| {
                !tag.is_empty()
                    && tag.bytes().all(|byte| {
                        byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-'
                    })
            })
        {
            if !OVPN_INLINE.contains(&tag) {
                return refused(format!(
                    "'{path}' has a <{tag}> block, which the gateway does not read."
                ));
            }
            inline = Some(tag.to_owned());
            kept.push(stripped.to_owned());
            continue;
        }
        let mut parts: Vec<String> = split(stripped).into_iter().map(str::to_owned).collect();
        parts[0] = option_name(path, &parts[0])?;
        // `setenv opt <option>` is the option itself, made optional.
        while parts.len() > 2 && parts[0] == "setenv" && parts[1] == "opt" {
            let mut rest = vec![option_name(path, &parts[2])?];
            rest.extend(parts.drain(3..));
            parts = rest;
        }
        let option = parts[0].clone();
        let args = &parts[1..];
        if option == "setenv" && !args.first().is_some_and(|name| setenv_name(name)) {
            dropped.push(option);
            continue;
        }
        if option == "remote" {
            let Some(host) = args.first() else {
                return refused(format!("'{path}' has a 'remote' line without a host."));
            };
            let port = args
                .get(1)
                .filter(|port| digits(port))
                .map(|port| number(port));
            let protocol = args.get(2).map(|value| proto(value));
            remotes.push((unquote(host).to_owned(), port, protocol));
            continue;
        }
        if option == "port" && args.first().is_some_and(|port| digits(port)) {
            default_port = Some(number(&args[0]));
            continue;
        }
        if option == "proto" && !args.is_empty() {
            default_proto = Some(proto(&args[0]));
            continue;
        }
        if OVPN_DROPPED.contains(&option.as_str()) {
            continue;
        }
        if OVPN_SCRIPTS.contains(&option.as_str()) {
            dropped.push(option);
            continue;
        }
        if OVPN_BINARY.contains(&option.as_str()) {
            return refused(format!(
                "'{path}' uses '{option}', which the gateway does not support; export a config with inline certificates."
            ));
        }
        if option == "auth-user-pass" {
            needs_credentials = true;
            kept.push("auth-user-pass".into());
            continue;
        }
        if OVPN_FILES.contains(&option.as_str()) && !args.is_empty() {
            let Some(content) = find_file(files, &args[0], path) else {
                return refused(format!(
                    "'{path}' refers to '{}', which is not in the upload.",
                    unquote(&args[0])
                ));
            };
            let Ok(body) = std::str::from_utf8(content) else {
                return refused(format!("'{}' is not a text file.", unquote(&args[0])));
            };
            let body = strip(body);
            let lines = crate::widgets::documents::split_lines(body);
            if lines.iter().any(|entry| strip(entry).starts_with('<')) {
                return refused(format!(
                    "'{}' is not a certificate or key file.",
                    unquote(&args[0])
                ));
            }
            kept.push(format!("<{option}>"));
            kept.extend(lines.iter().map(|line| (*line).to_owned()));
            kept.push(format!("</{option}>"));
            if option == "tls-auth"
                && args
                    .get(1)
                    .is_some_and(|direction| direction == "0" || direction == "1")
            {
                kept.push(format!("key-direction {}", args[1]));
            }
            continue;
        }
        kept.push(parts.join(" "));
    }
    if let Some(block) = inline {
        return refused(format!("'{path}' has an unterminated <{block}> block."));
    }
    if !dropped.is_empty() {
        let mut once: Vec<String> = Vec::new();
        for option in dropped {
            if !once.contains(&option) {
                once.push(option);
            }
        }
        log::warn!(
            "'{path}': dropped {}, which the gateway does not run.",
            once.join(", ")
        );
    }
    if remotes.is_empty() {
        return refused(format!("'{path}' names no server (no 'remote' line)."));
    }
    let mut found: Vec<Endpoint> = Vec::new();
    for (host, port, protocol) in remotes {
        let endpoint = Endpoint {
            host,
            port: port.or(default_port).unwrap_or(1194),
            proto: protocol
                .or_else(|| default_proto.clone())
                .unwrap_or_else(|| "udp".into()),
            public_key: String::new(),
            preshared_key: String::new(),
            allowed_ips: String::new(),
            label: String::new(),
        };
        if !found.iter().any(|seen| {
            (&seen.host, seen.port, &seen.proto) == (&endpoint.host, endpoint.port, &endpoint.proto)
        }) {
            found.push(endpoint);
        }
    }
    Ok(Parsed {
        kind: "openvpn",
        template: format!("{}\n", kept.join("\n")),
        endpoints: found,
        needs_credentials,
        files: vec![path.to_owned()],
    })
}

/// One WireGuard config reduced to its interface and its peers.
///
/// # Errors
///
/// A config without a private key, an address, or a peer with an endpoint.
pub fn parse_wireguard(path: &str, text: &str) -> Result<Parsed, Refused> {
    let mut sections: Vec<(String, Vec<(String, String)>)> = Vec::new();
    for raw in crate::widgets::documents::split_lines(text) {
        let line = strip(raw.split('#').next().unwrap_or_default());
        if line.is_empty() {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') && line.len() >= 2 {
            sections.push((strip(&line[1..line.len() - 1]).to_lowercase(), Vec::new()));
            continue;
        }
        let (Some(section), Some((key, value))) = (sections.last_mut(), line.split_once('='))
        else {
            return refused(format!("'{path}' is not a WireGuard config."));
        };
        let (key, value) = (strip(key).to_owned(), strip(value).to_owned());
        match section.1.iter_mut().find(|(known, _)| *known == key) {
            Some(entry) => entry.1 = value,
            None => section.1.push((key, value)),
        }
    }
    let get = |body: &[(String, String)], key: &str| {
        body.iter()
            .find(|(known, _)| known == key)
            .map(|(_, value)| value.clone())
            .unwrap_or_default()
    };
    let interfaces: Vec<&Vec<(String, String)>> = sections
        .iter()
        .filter(|(name, _)| name == "interface")
        .map(|(_, body)| body)
        .collect();
    if interfaces.len() != 1 {
        return refused(format!("'{path}' needs exactly one [Interface] section."));
    }
    let interface = interfaces[0];
    if get(interface, "PrivateKey").is_empty() || get(interface, "Address").is_empty() {
        return refused(format!(
            "'{path}' needs a PrivateKey and an Address in its [Interface]."
        ));
    }
    let template: String = WG_INTERFACE
        .iter()
        .filter(|key| !get(interface, key).is_empty())
        .map(|key| format!("{key} = {}\n", get(interface, key)))
        .collect();
    let mut found = Vec::new();
    for (_, peer) in sections.iter().filter(|(name, _)| name == "peer") {
        let (public_key, address) = (get(peer, "PublicKey"), get(peer, "Endpoint"));
        if public_key.is_empty() || address.is_empty() {
            return refused(format!(
                "'{path}' has a [Peer] without a PublicKey or an Endpoint."
            ));
        }
        let (host, port) = address.rsplit_once(':').unwrap_or(("", &address));
        let host = host.trim_matches(|ch| ch == '[' || ch == ']');
        if host.is_empty() || !digits(port) {
            return refused(format!("'{path}' has an Endpoint that is not host:port."));
        }
        let allowed = get(peer, "AllowedIPs");
        found.push(Endpoint {
            host: host.to_owned(),
            port: number(port),
            proto: "udp".into(),
            public_key,
            preshared_key: get(peer, "PresharedKey"),
            allowed_ips: if allowed.is_empty() {
                "0.0.0.0/0".into()
            } else {
                allowed
            },
            label: String::new(),
        });
    }
    if found.is_empty() {
        return refused(format!("'{path}' has no [Peer]."));
    }
    Ok(Parsed {
        kind: "wireguard",
        template,
        endpoints: found,
        needs_credentials: false,
        files: vec![path.to_owned()],
    })
}

/// Python's `zipfile.is_zipfile`: an end of central directory record at the end, or in the
/// last 64 KiB with a whole record after it.
fn is_zipfile(data: &[u8]) -> bool {
    const END: &[u8] = b"PK\x05\x06";
    if data.len() < 22 {
        return false;
    }
    if data[data.len() - 22..].starts_with(END) && data.ends_with(b"\0\0") {
        return true;
    }
    let from = data.len().saturating_sub((1 << 16) + 22);
    data[from..]
        .windows(4)
        .rposition(|window| window == END)
        .is_some_and(|at| from + at + 22 <= data.len())
}

/// The files of an upload: an archive's members, or the one file. A bzip2 member, which the zip
/// reader is built without, goes through the bzip2 decoder web client exports use, its CRC checked
/// as `zipfile` checks it.
///
/// # Errors
///
/// An upload too large; an archive with too many files, or that cannot be read
/// ([`EditRefused::Broken`], where Python's `zipfile` raises).
fn bundle_files(filename: &str, data: &[u8]) -> Result<Vec<(String, Vec<u8>)>, EditRefused> {
    if data.len() as u64 > MAX_BUNDLE_BYTES {
        return Err(Refused("The upload is larger than 64 MiB.".into()).into());
    }
    if !is_zipfile(data) {
        return Ok(vec![(filename.to_owned(), data.to_vec())]);
    }
    let broken = |error: zip::result::ZipError| EditRefused::Broken(error.to_string());
    let mut archive = zip::ZipArchive::new(io::Cursor::new(data)).map_err(broken)?;
    let mut members = Vec::new();
    for index in 0..archive.len() {
        let member = archive.by_index_raw(index).map_err(broken)?;
        let name = member.name().map_err(broken)?.replace('\\', "/");
        if !member.name().map_err(broken)?.ends_with('/') {
            members.push((index, name, member.size()));
        }
    }
    if members.len() > MAX_FILES {
        return Err(Refused(format!("The archive holds more than {MAX_FILES} files.")).into());
    }
    let mut files: Vec<(String, Vec<u8>)> = Vec::new();
    for (index, name, size) in members {
        if name.starts_with("__MACOSX/")
            || fsutil::basename(&name).starts_with('.')
            || size > MAX_FILE_BYTES
        {
            continue;
        }
        let mut content = Vec::new();
        let raw = archive.by_index_raw(index).map_err(broken)?;
        // One byte past the declared size, so the reader reaches its end (and the zip reader
        // checks the CRC).
        let read = if raw.compression() == zip::CompressionMethod::BZIP2 {
            let crc = raw.crc32();
            let decoder = bzip2_rs::DecoderReader::new(raw);
            io::Read::read_to_end(
                &mut io::Read::take(decoder, size.saturating_add(1)),
                &mut content,
            )
            .and_then(|_| {
                if crate::pillow::crc32(&[&content]) == crc {
                    Ok(0)
                } else {
                    Err(io::Error::other(format!("Bad CRC-32 for file '{name}'")))
                }
            })
        } else {
            drop(raw);
            let member = archive.by_index(index).map_err(broken)?;
            io::Read::read_to_end(
                &mut io::Read::take(member, size.saturating_add(1)),
                &mut content,
            )
        };
        read.map_err(|error| EditRefused::Broken(error.to_string()))?;
        if content.len() as u64 > size {
            return Err(EditRefused::Broken(format!(
                "'{name}' holds more than it declares"
            )));
        }
        match files.iter_mut().find(|(known, _)| *known == name) {
            Some(entry) => entry.1 = content,
            None => files.push((name, content)),
        }
    }
    Ok(files)
}

/// An upload reduced to its templates, each with the endpoints of the files that share it, in the
/// order their first file came.
///
/// # Errors
///
/// Nothing in the upload is a config, or a config cannot be used.
pub fn parse_bundle(filename: &str, data: &[u8]) -> Result<Vec<Parsed>, EditRefused> {
    static WIREGUARD: std::sync::LazyLock<Regex> = std::sync::LazyLock::new(|| {
        #[expect(clippy::expect_used, reason = "a literal pattern")]
        Regex::new(r"(?mi)^\s*\[Interface\]").expect("a pattern")
    });
    let files = bundle_files(filename, data)?;
    let mut configs: Vec<&str> = files
        .iter()
        .map(|(name, _)| name.as_str())
        .filter(|name| {
            let lowered = name.to_lowercase();
            CONFIG_SUFFIXES
                .iter()
                .any(|suffix| lowered.ends_with(suffix))
        })
        .collect();
    configs.sort_unstable();
    if configs.is_empty() {
        return Err(Refused(
            "Nothing in the upload is an OpenVPN (.ovpn) or WireGuard (.conf) config.".into(),
        )
        .into());
    }
    let mut groups: Vec<Parsed> = Vec::new();
    for path in configs {
        let content = files
            .iter()
            .find(|(name, _)| name == path)
            .map(|(_, content)| content.as_slice())
            .unwrap_or_default();
        let content = content.strip_prefix(b"\xef\xbb\xbf").unwrap_or(content);
        let Ok(text) = std::str::from_utf8(content) else {
            return Err(Refused(format!("'{path}' is not a text file.")).into());
        };
        let parsed = if WIREGUARD.is_match(text) {
            parse_wireguard(path, text)?
        } else {
            parse_openvpn(path, text, &files)?
        };
        match groups
            .iter_mut()
            .find(|group| group.kind == parsed.kind && group.template == parsed.template)
        {
            Some(group) => {
                group.files.push(path.to_owned());
                let known: Vec<(String, i64, String, String)> = group
                    .endpoints
                    .iter()
                    .map(|endpoint| {
                        let (host, port, proto, key) = endpoint.key();
                        (host.to_owned(), port, proto.to_owned(), key.to_owned())
                    })
                    .collect();
                group
                    .endpoints
                    .extend(parsed.endpoints.into_iter().filter(|endpoint| {
                        let (host, port, proto, key) = endpoint.key();
                        !known.iter().any(|seen| {
                            (seen.0.as_str(), seen.1, seen.2.as_str(), seen.3.as_str())
                                == (host, port, proto, key)
                        })
                    }));
            }
            None => groups.push(parsed),
        }
    }
    for group in &mut groups {
        label(group);
    }
    Ok(groups)
}

/// The labels of a group's endpoints: the host, the file's name for an address, a port where
/// hosts repeat.
fn label(group: &mut Parsed) {
    let stems: Vec<String> = group
        .files
        .iter()
        .map(|file| fsutil::splitext(fsutil::basename(file)).0.to_owned())
        .collect();
    let same = group.endpoints.len() == stems.len();
    for (index, endpoint) in group.endpoints.iter_mut().enumerate() {
        endpoint.label = if is_address(&endpoint.host) && same {
            stems[index].clone()
        } else {
            endpoint.host.clone()
        };
    }
    let labels: Vec<String> = group
        .endpoints
        .iter()
        .map(|endpoint| endpoint.label.clone())
        .collect();
    for endpoint in &mut group.endpoints {
        if labels
            .iter()
            .filter(|label| **label == endpoint.label)
            .count()
            > 1
        {
            endpoint.label = format!("{}:{}/{}", endpoint.label, endpoint.port, endpoint.proto);
        }
    }
}

/// What sets a group apart from the others of its upload, for its name.
fn tag(index: usize, groups: &[Parsed]) -> String {
    if groups.len() == 1 {
        return String::new();
    }
    let protos = |group: &Parsed| {
        let mut protos: Vec<String> = group
            .endpoints
            .iter()
            .map(|endpoint| endpoint.proto.clone())
            .collect();
        protos.sort();
        protos.dedup();
        protos
    };
    let own = protos(&groups[index]);
    if own.len() == 1
        && groups
            .iter()
            .enumerate()
            .any(|(other, group)| other != index && protos(group) != own)
    {
        return own[0].to_uppercase();
    }
    let first = &groups[index].files[0];
    let folder = fsutil::basename(dirname(first));
    if folder.is_empty() {
        fsutil::splitext(fsutil::basename(first)).0.to_owned()
    } else {
        folder.to_owned()
    }
}

fn kept_endpoint(
    endpoint: &Endpoint,
    flag: Option<bool>,
) -> Result<(String, Map<String, Value>), Refused> {
    let id = hex_id();
    let allowed = if endpoint.allowed_ips.is_empty() {
        "0.0.0.0/0"
    } else {
        &endpoint.allowed_ips
    };
    let shown = Endpoint {
        label: head(&endpoint.label, 120),
        allowed_ips: allowed.to_owned(),
        ..endpoint.clone()
    };
    let kept = endpoint_model(&id, &shown, flag)?;
    Ok((id, kept))
}

/// What an import is given beside the upload.
#[derive(Debug, Clone, Default)]
pub struct Import {
    /// The profile's name; several templates make `<name> <tag>` each.
    pub name: String,
    /// The OpenVPN username, where the template asks for one.
    pub username: String,
    /// The OpenVPN password.
    pub password: String,
    /// Usernames the profiles are open to.
    pub users: Vec<String>,
    /// Groups the profiles are open to.
    pub groups: Vec<String>,
    /// The kind every config must be; none takes what they are.
    pub kind: Option<String>,
}

/// Show a kind as the dashboard names it.
fn kind_name(kind: &str) -> String {
    kind.replace("wireguard", "WireGuard")
        .replace("openvpn", "OpenVPN")
}

// --- The shared record --------------------------------------------------------

/// The profiles, as the shared record keeps them.
#[derive(Debug)]
pub struct Profiles {
    path: PathBuf,
    kept: RwLock<Map<String, Value>>,
}

impl Profiles {
    /// The record at `path`, each profile of a known kind.
    ///
    /// # Errors
    ///
    /// The record exists and cannot be read.
    pub fn load(path: &Path) -> std::io::Result<Self> {
        let document = persistence::read_yaml(path)?;
        let mut kept = Map::new();
        if let Some(profiles) = document.get("profiles").and_then(Value::as_object) {
            for (id, record) in profiles {
                let known = record
                    .get("kind")
                    .and_then(Value::as_str)
                    .is_some_and(|kind| KINDS.contains(&kind));
                if record.is_object() && known {
                    kept.insert(id.clone(), record.clone());
                }
            }
        }
        Ok(Self {
            path: path.to_path_buf(),
            kept: RwLock::new(kept),
        })
    }

    /// The profiles, by id, in the record's order.
    pub fn read(&self) -> RwLockReadGuard<'_, Map<String, Value>> {
        self.kept
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// The profiles, to change and then [`Profiles::save`].
    pub fn write(&self) -> RwLockWriteGuard<'_, Map<String, Value>> {
        self.kept
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Write the profiles to the shared record.
    ///
    /// # Errors
    ///
    /// The record could not be written.
    pub fn save(&self, kept: &Map<String, Value>) -> io::Result<()> {
        persistence::write_yaml(&self.path, &json!({ "profiles": kept }))
    }
}

/// Make profiles of an upload and add them to `kept`; the caller saves.
///
/// # Errors
///
/// The upload cannot be imported, a config is not of the kind asked, or a template needs
/// credentials not given.
pub fn import_profiles(
    kept: &mut Map<String, Value>,
    import: &Import,
    filename: &str,
    data: &[u8],
    store_key: &str,
) -> Result<Vec<Map<String, Value>>, EditRefused> {
    let parsed = parse_bundle(filename, data)?;
    if let Some(kind) = &import.kind
        && let Some(other) = parsed.iter().find(|group| group.kind != kind)
    {
        let found = if other.kind == "wireguard" {
            "a WireGuard config"
        } else {
            "an OpenVPN config"
        };
        return Err(EditRefused::Refused(Refused(format!(
            "'{}' is {found}; pick that type, or upload a {} config.",
            other.files[0],
            kind_name(kind)
        ))));
    }
    if parsed.iter().any(|group| group.needs_credentials) && import.username.is_empty() {
        return Err(Refused(
            "The config asks for a username and password; give the provider's service credentials."
                .into(),
        )
        .into());
    }
    let mut records = Vec::new();
    let now = crate::running::now();
    for (index, group) in parsed.iter().enumerate() {
        let tag = tag(index, &parsed);
        let mut endpoints = Vec::new();
        let mut preshared = Map::new();
        for endpoint in &group.endpoints {
            let (id, kept_endpoint) = kept_endpoint(endpoint, Some(false))?;
            if !endpoint.preshared_key.is_empty() {
                preshared.insert(id, json!(endpoint.preshared_key));
            }
            endpoints.push(Value::Object(kept_endpoint));
        }
        let name = head(strip(&format!("{} {tag}", import.name)), 80);
        let Value::Object(mut record) = json!({
            "id": hex_id(),
            "name": name,
            "kind": group.kind,
            "endpoints": endpoints,
            "published": [],
            "max_tunnels": 0,
            "users": import.users,
            "groups": import.groups,
            "needs_credentials": group.needs_credentials,
            "created": now,
            "revision": 1,
        }) else {
            unreachable!("an object literal")
        };
        let mut secret = Map::new();
        secret.insert("template".into(), json!(group.template));
        secret.insert("preshared_keys".into(), Value::Object(preshared));
        if group.kind == "openvpn" && !import.username.is_empty() {
            secret.insert("username".into(), json!(import.username));
            secret.insert("password".into(), json!(import.password));
        }
        store_secret(&mut record, &secret, store_key);
        let id = record["id"].as_str().unwrap_or_default().to_owned();
        kept.insert(id, Value::Object(record.clone()));
        records.push(record);
    }
    Ok(records)
}

/// What a mesh profile is made of.
#[derive(Debug, Clone, Default)]
pub struct Mesh {
    /// The profile's name.
    pub name: String,
    /// The coordination plane, as an `http` or `https` URL.
    pub control_url: String,
    /// The pre-authentication key a gateway joins with.
    pub join_key: String,
    /// What every gateway's name on the mesh starts with.
    pub hostname: String,
    /// Tags to advertise, comma separated.
    pub tags: String,
    /// Whether the client may hold direct paths to peers.
    pub direct: bool,
    /// How the sessions leave what the mesh does not answer for.
    pub egress: String,
    /// The peer an egress of `exit` leaves by.
    pub exit_node: String,
    /// Usernames the profile is open to.
    pub users: Vec<String>,
    /// Groups the profile is open to.
    pub groups: Vec<String>,
    /// Which mesh.
    pub kind: String,
}

/// Make a profile that joins a coordination plane and add it to `kept`; the caller saves.
///
/// # Errors
///
/// A kind that is no mesh, an address that is no `http` or `https` URL, a missing key, or a way
/// out the sessions cannot take.
pub fn import_mesh(
    kept: &mut Map<String, Value>,
    mesh: &Mesh,
    store_key: &str,
) -> Result<Map<String, Value>, Refused> {
    if !MESH_KINDS.contains(&mesh.kind.as_str()) {
        return refused(format!("'{}' is not a mesh type.", mesh.kind));
    }
    if !MESH_EGRESS_MODES.contains(&mesh.egress.as_str()) {
        return refused(format!("'{}' is no way out of a mesh.", mesh.egress));
    }
    if mesh.egress == "exit" && strip(&mesh.exit_node).is_empty() {
        return refused(
            "Name the peer the sessions leave by, or let them leave by this node instead.",
        );
    }
    let parts = urls::urlsplit(strip(&mesh.control_url)).map_err(Refused)?;
    let port = parts
        .port()
        .map_err(|_| Refused("The coordination plane's address has no usable port.".into()))?;
    let hostname = parts.hostname();
    if !["http", "https"].contains(&parts.scheme.as_str()) || hostname.is_empty() {
        return refused(
            "Give the coordination plane as a URL, such as 'https://controlplane.tailscale.com'.",
        );
    }
    if strip(&mesh.join_key).is_empty() {
        return refused(
            "Give a pre-authentication key the gateway joins the coordination plane with.",
        );
    }
    let default_port = if parts.scheme == "https" { 443 } else { 80 };
    let plane = Endpoint {
        label: head(&hostname, 120),
        host: hostname.clone(),
        port: port
            .filter(|port| *port != 0)
            .map_or(default_port, i64::from),
        proto: "tcp".into(),
        public_key: String::new(),
        preshared_key: String::new(),
        allowed_ips: "0.0.0.0/0".into(),
    };
    let endpoint = endpoint_model(&hex_id(), &plane, Some(false))?;
    let Value::Object(mut record) = json!({
        "id": hex_id(),
        "name": head(strip(&mesh.name), 80),
        "kind": mesh.kind,
        "control_url": parts.geturl(),
        "mesh_prefix": head(strip(&mesh.hostname), 40),
        "mesh_tags": strip(&mesh.tags),
        "mesh_direct": mesh.direct,
        "mesh_egress": mesh.egress,
        "mesh_exit_node": head(strip(&mesh.exit_node), 120),
        "endpoints": [endpoint],
        "published": [endpoint["id"]],
        "max_tunnels": 0,
        "users": mesh.users,
        "groups": mesh.groups,
        "needs_credentials": false,
        "created": crate::running::now(),
        "revision": 1,
    }) else {
        unreachable!("an object literal")
    };
    let mut secret = Map::new();
    secret.insert("join_key".into(), json!(strip(&mesh.join_key)));
    store_secret(&mut record, &secret, store_key);
    let id = record["id"].as_str().unwrap_or_default().to_owned();
    kept.insert(id, Value::Object(record.clone()));
    Ok(record)
}

fn bump(record: &mut Map<String, Value>) {
    let revision = record.get("revision").and_then(Value::as_i64).unwrap_or(0);
    record.insert("revision".into(), json!(revision + 1));
}

/// Why an edit was not applied: a refusal, or secrets this node cannot read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EditRefused {
    /// What the edit asked for cannot be.
    Refused(Refused),
    /// An endpoint the editor sent that the model refuses, in pydantic's words.
    Invalid(String),
    /// The profile's secrets cannot be read here.
    Unusable(Unusable),
    /// An archive Python's `zipfile` raises on, which the Python server answers with a plain 500.
    Broken(String),
}

impl From<Refused> for EditRefused {
    fn from(refused: Refused) -> Self {
        Self::Refused(refused)
    }
}

impl From<Unusable> for EditRefused {
    fn from(unusable: Unusable) -> Self {
        Self::Unusable(unusable)
    }
}

/// Apply an administrator's changes, the fields of `VpnProfileUpdate` the body gave, to a record
/// in the order the Python server does, so a refusal leaves what came before it changed; the
/// caller saves.
///
/// # Errors
///
/// A published endpoint the profile lacks, an endpoint without what its kind needs, a way out the
/// sessions cannot take, or secrets this node cannot read.
pub fn update_profile(
    record: &mut Map<String, Value>,
    changes: &Map<String, Value>,
    store_key: &str,
) -> Result<(), EditRefused> {
    let given = |name: &str| changes.get(name).filter(|value| !value.is_null());
    let renamed = match given("endpoints").and_then(Value::as_array) {
        Some(edits) => apply_endpoints(record, edits, store_key)?,
        None => Map::new(),
    };
    let ids: Vec<String> = endpoints(record)
        .iter()
        .map(|endpoint| id_of(endpoint).to_owned())
        .collect();
    if let Some(published) = given("published") {
        let wanted: Vec<String> = texts(Some(published))
            .into_iter()
            .map(|id| {
                renamed
                    .get(&id)
                    .and_then(Value::as_str)
                    .map_or(id, str::to_owned)
            })
            .collect();
        if let Some(unknown) = wanted.iter().find(|id| !ids.contains(id)) {
            return Err(Refused(format!("Unknown endpoint: {unknown}")).into());
        }
        let mut once: Vec<String> = Vec::new();
        for id in wanted {
            if !once.contains(&id) {
                once.push(id);
            }
        }
        record.insert("published".into(), json!(once));
    }
    for key in ["name", "max_tunnels", "users", "groups"] {
        if let Some(value) = given(key) {
            record.insert(key.into(), value.clone());
        }
    }
    if let Some(labels) = given("labels").and_then(Value::as_object) {
        for (endpoint_id, label) in labels {
            let label = strip(label.as_str().unwrap_or_default());
            if label.is_empty() {
                continue;
            }
            let Some(list) = record.get_mut("endpoints").and_then(Value::as_array_mut) else {
                continue;
            };
            if let Some(endpoint) = list
                .iter_mut()
                .filter_map(Value::as_object_mut)
                .find(|endpoint| id_of(endpoint) == endpoint_id)
            {
                endpoint.insert("label".into(), json!(head(label, 120)));
            }
        }
    }
    if let Some(username) = given("username") {
        let mut kept = secret(record, store_key)?;
        kept.insert("username".into(), username.clone());
        let password = given("password")
            .filter(|password| truthy(Some(password)))
            .cloned()
            .unwrap_or_else(|| json!(""));
        kept.insert("password".into(), password);
        store_secret(record, &kept, store_key);
    }
    if given("egress").is_some() || given("exit_node").is_some() {
        let egress = given("egress")
            .and_then(Value::as_str)
            .filter(|egress| !egress.is_empty())
            .map_or_else(|| mesh_egress(record), str::to_owned);
        if !MESH_EGRESS_MODES.contains(&egress.as_str()) {
            return Err(Refused(format!("'{egress}' is no way out of a mesh.")).into());
        }
        let peer = match given("exit_node") {
            Some(peer) => peer.as_str().unwrap_or_default().to_owned(),
            None => text_of(record, "mesh_exit_node"),
        };
        if egress == "exit" && strip(&peer).is_empty() {
            return Err(Refused(
                "Name the peer the sessions leave by, or let them leave by this node instead."
                    .into(),
            )
            .into());
        }
        record.insert("mesh_egress".into(), json!(egress));
        record.insert("mesh_exit_node".into(), json!(head(strip(&peer), 120)));
    }
    if let Some(join_key) = given("join_key") {
        let mut kept = secret(record, store_key)?;
        kept.insert(
            "join_key".into(),
            json!(strip(join_key.as_str().unwrap_or_default())),
        );
        store_secret(record, &kept, store_key);
    }
    bump(record);
    Ok(())
}

/// Replace a profile's endpoints with the list as edited, keeping ids, keys, and the publish
/// order: the id the record gave each new endpoint, keyed by the one the editor used for it.
fn apply_endpoints(
    record: &mut Map<String, Value>,
    edits: &[Value],
    store_key: &str,
) -> Result<Map<String, Value>, EditRefused> {
    let mut kept_secret = secret(record, store_key)?;
    let mut keys = kept_secret
        .get("preshared_keys")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let known: Vec<String> = endpoints(record)
        .iter()
        .map(|endpoint| id_of(endpoint).to_owned())
        .collect();
    let wireguard = record.get("kind").and_then(Value::as_str) == Some("wireguard");
    let mut renamed = Map::new();
    let mut list = Vec::new();
    for edit in edits {
        let Some(edit) = edit.as_object() else {
            continue;
        };
        let text = |name: &str| edit.get(name).and_then(Value::as_str).unwrap_or_default();
        let asked = text("id");
        let endpoint_id = if known.iter().any(|id| id == asked) {
            asked.to_owned()
        } else {
            hex_id()
        };
        if !asked.is_empty() && !known.iter().any(|id| id == asked) {
            renamed.insert(asked.to_owned(), json!(endpoint_id));
        }
        let port = edit.get("port").and_then(Value::as_i64).unwrap_or_default();
        if wireguard && text("public_key").is_empty() {
            return Err(Refused(format!(
                "The endpoint {}:{port} needs the server's public key.",
                text("host")
            ))
            .into());
        }
        let label = head(strip(text("label")), 120);
        let label = if label.is_empty() {
            text("host").to_owned()
        } else {
            label
        };
        let proto = if wireguard || text("proto").is_empty() {
            "udp"
        } else {
            text("proto")
        };
        let allowed = strip(if text("allowed_ips").is_empty() {
            "0.0.0.0/0"
        } else {
            text("allowed_ips")
        });
        let edited = Endpoint {
            label,
            host: strip(text("host")).to_owned(),
            port,
            proto: proto.to_owned(),
            public_key: strip(text("public_key")).to_owned(),
            preshared_key: String::new(),
            allowed_ips: allowed.to_owned(),
        };
        let endpoint = endpoint_model(&endpoint_id, &edited, None)
            .map_err(|Refused(why)| EditRefused::Invalid(why))?;
        list.push(Value::Object(endpoint));
        if let Some(preshared) = edit.get("preshared_key").and_then(Value::as_str) {
            if strip(preshared).is_empty() {
                keys.shift_remove(&endpoint_id);
            } else {
                keys.insert(endpoint_id, json!(strip(preshared)));
            }
        }
    }
    let ids: Vec<String> = list
        .iter()
        .filter_map(|endpoint| {
            endpoint
                .get("id")
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
        .collect();
    record.insert("endpoints".into(), Value::Array(list));
    let published: Vec<String> = texts(record.get("published"))
        .into_iter()
        .filter(|id| ids.contains(id))
        .collect();
    record.insert("published".into(), json!(published));
    keys.retain(|id, _| ids.contains(id));
    kept_secret.insert("preshared_keys".into(), Value::Object(keys));
    store_secret(record, &kept_secret, store_key);
    Ok(renamed)
}

/// Add the endpoints of an upload to a profile; how many were new.
///
/// # Errors
///
/// The upload cannot be parsed, holds a config of another kind, or the secrets cannot be read.
pub fn add_endpoints(
    record: &mut Map<String, Value>,
    filename: &str,
    data: &[u8],
    store_key: &str,
) -> Result<usize, EditRefused> {
    let parsed = parse_bundle(filename, data)?;
    let kind = record
        .get("kind")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    if let Some(other) = parsed.iter().find(|group| group.kind != kind) {
        let named = if kind == "wireguard" {
            "a WireGuard"
        } else {
            "an OpenVPN"
        };
        return Err(Refused(format!("'{}' is not {named} config.", other.files[0])).into());
    }
    let mut kept_secret = secret(record, store_key)?;
    let mut keys = kept_secret
        .get("preshared_keys")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let mut known: Vec<(String, i64, String, String)> = endpoints(record)
        .iter()
        .map(|endpoint| {
            let text = |name: &str| {
                endpoint
                    .get(name)
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned()
            };
            (
                text("host"),
                endpoint
                    .get("port")
                    .and_then(Value::as_i64)
                    .unwrap_or_default(),
                text("proto"),
                text("public_key"),
            )
        })
        .collect();
    let mut added = 0;
    for group in &parsed {
        for endpoint in &group.endpoints {
            let entry = (
                endpoint.host.clone(),
                endpoint.port,
                endpoint.proto.clone(),
                endpoint.public_key.clone(),
            );
            if known.contains(&entry) {
                continue;
            }
            known.push(entry);
            let (id, kept_endpoint) = kept_endpoint(endpoint, None)?;
            if !endpoint.preshared_key.is_empty() {
                keys.insert(id, json!(endpoint.preshared_key));
            }
            match record.get_mut("endpoints").and_then(Value::as_array_mut) {
                Some(list) => list.push(Value::Object(kept_endpoint)),
                None => {
                    record.insert("endpoints".into(), json!([kept_endpoint]));
                }
            }
            added += 1;
        }
    }
    kept_secret.insert("preshared_keys".into(), Value::Object(keys));
    store_secret(record, &kept_secret, store_key);
    bump(record);
    Ok(added)
}

impl Profiles {
    /// Read the record again, as another node or an administrator left it; one that cannot be
    /// read leaves the profiles held.
    ///
    /// # Errors
    ///
    /// The record exists and cannot be read.
    pub fn reload(&self) -> std::io::Result<()> {
        let fresh = Self::load(&self.path)?;
        *self
            .kept
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = fresh
            .kept
            .into_inner()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        Ok(())
    }
}

#[cfg(test)]
mod tests;
