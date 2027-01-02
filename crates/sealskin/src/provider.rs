// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The Docker provider: sessions as containers of the engine [`crate::docker`] reaches, as the
//! Python server's `providers/docker_provider.py` runs them through docker-py.
//!
//! A container is labelled as this server's (`app.kubernetes.io/managed-by: sealskin`, the
//! instance's name, the session's id), so the reconcile pass finds those no session references.
//! Every operation first takes the shared client, which fails with [`docker::UNREACHABLE`]
//! where no engine answers, as docker-py's does. A session's containers start on a network of
//! their own ([`networks`]).

pub mod helpers;
pub mod networks;

use std::collections::HashMap;
use std::path::Path;

use hyper::Method;
use serde_json::{Map, Value, json};

use crate::docker::{self, Client, escaped, query};

/// The label that marks an instance as this server's.
pub const MANAGED_BY_LABEL: &str = "app.kubernetes.io/managed-by";
/// The label that names the server an instance belongs to.
pub const INSTANCE_LABEL: &str = "app.kubernetes.io/instance";
/// The label that names an instance's session.
pub const SESSION_LABEL: &str = "sealskin.app/session";
/// The states of a container that has ended.
const ENDED_STATES: [&str; 3] = ["exited", "dead", "removing"];
/// Seconds an unreferenced instance may belong to a launch still in progress.
pub const ORPHAN_GRACE: f64 = 120.0;

/// `host:port`, an IPv6 address in brackets.
#[must_use]
pub fn host_port(ip: &str, port: &Value) -> String {
    let port = port
        .as_str()
        .map_or_else(|| port.to_string(), str::to_owned);
    if ip.contains(':') {
        format!("[{ip}]:{port}")
    } else {
        format!("{ip}:{port}")
    }
}

/// Why a provider operation failed: the engine's refusal, or the client's failure to reach it.
#[derive(Debug)]
pub enum Error {
    /// No engine answers.
    Unreachable(String),
    /// The engine refused.
    Engine(docker::Failure),
}

impl std::fmt::Display for Error {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unreachable(why) => formatter.write_str(why),
            Self::Engine(failure) => write!(formatter, "{failure}"),
        }
    }
}

impl From<docker::Failure> for Error {
    fn from(failure: docker::Failure) -> Self {
        Self::Engine(failure)
    }
}

async fn client() -> Result<Client, Error> {
    docker::client().await.map_err(Error::Unreachable)
}

/// A container's inspection, none where the engine knows no such container.
async fn inspect(client: &Client, instance_id: &str) -> Result<Option<Value>, Error> {
    match client
        .call(
            Method::GET,
            &format!("/containers/{}/json", escaped(instance_id)),
            None,
        )
        .await
    {
        Ok(found) => Ok(Some(found)),
        Err(failure) if failure.not_found() => Ok(None),
        Err(failure) => Err(failure.into()),
    }
}

fn status_of(container: &Value) -> &str {
    container["State"]["Status"].as_str().unwrap_or_default()
}

fn short_id(container: &Value) -> String {
    container["Id"]
        .as_str()
        .unwrap_or_default()
        .chars()
        .take(12)
        .collect()
}

/// Stop and remove an instance, killing and removing one that does not stop; a missing one is
/// not an error.
///
/// # Errors
///
/// No engine, or a container that could not be removed either.
pub async fn stop(instance_id: &str) -> Result<(), Error> {
    let client = client().await?;
    let stopped = async {
        let Some(container) = inspect(&client, instance_id).await? else {
            log::warn!("Attempted to stop container {instance_id}, but it was not found.");
            return Ok(());
        };
        let id = escaped(instance_id);
        if status_of(&container) == "running" {
            log::info!("Stopping container {}...", short_id(&container));
            client
                .raw(
                    Method::POST,
                    &format!("/containers/{id}/stop?t=5"),
                    None,
                    std::time::Duration::from_secs(65),
                )
                .await?;
            log::info!("Stopped container {}.", short_id(&container));
        } else {
            log::info!(
                "Container {} is not running, removing it.",
                short_id(&container)
            );
            match client
                .call(
                    Method::DELETE,
                    &format!(
                        "/containers/{id}?{}",
                        query(&[("v", "True"), ("link", "False"), ("force", "False")])
                    ),
                    None,
                )
                .await
            {
                Err(failure) if failure.status != Some(hyper::StatusCode::CONFLICT) => {
                    return Err(Error::Engine(failure));
                }
                _ => {}
            }
        }
        Ok::<(), Error>(())
    }
    .await;
    match stopped {
        Err(Error::Engine(failure)) if !failure.not_found() => {
            log::error!("Error stopping container {instance_id}: {failure}; removing it by force.");
            match client
                .call(
                    Method::DELETE,
                    &format!(
                        "/containers/{}?{}",
                        escaped(instance_id),
                        query(&[("v", "True"), ("link", "False"), ("force", "True")])
                    ),
                    None,
                )
                .await
            {
                Err(failure) if !failure.not_found() => Err(failure.into()),
                _ => Ok(()),
            }
        }
        Err(Error::Engine(_)) => {
            log::warn!("Attempted to stop container {instance_id}, but it was not found.");
            Ok(())
        }
        other => other,
    }
}

/// Whether an instance still exists and has not ended.
///
/// # Errors
///
/// No engine, or its refusal: never mistaken for an ended instance.
pub async fn is_running(instance_id: &str) -> Result<bool, Error> {
    let client = client().await?;
    Ok(inspect(&client, instance_id)
        .await?
        .is_some_and(|container| !ENDED_STATES.contains(&status_of(&container))))
}

/// The paths of the engine's host an instance has mounted; none for one that is gone.
///
/// # Errors
///
/// No engine, or its refusal.
pub async fn mounted(instance_id: &str) -> Result<Vec<String>, Error> {
    let client = client().await?;
    let container = inspect(&client, instance_id).await?.unwrap_or_default();
    Ok(container["Mounts"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|mount| mount["Source"].as_str().map(str::to_owned))
        .collect())
}

/// The containers this server labelled as `instance`'s, with when they were made, but for the
/// router and the resolvers, which are no session's and [`networks::reconcile`] removes, and for
/// those of a session whose launch is still under way, however long it takes.
///
/// # Errors
///
/// No engine, or its refusal.
pub async fn managed_instances(instance: &str) -> Result<HashMap<String, f64>, Error> {
    let client = client().await?;
    let filters = json!({ "label": [format!("{MANAGED_BY_LABEL}=sealskin"), format!("{INSTANCE_LABEL}={instance}")] });
    let listed = client
        .call(
            Method::GET,
            &format!(
                "/containers/json?{}",
                query(&[
                    ("limit", "-1"),
                    ("all", "1"),
                    ("size", "0"),
                    ("trunc_cmd", "0"),
                    ("filters", &crate::audit::python_json(&filters)),
                ])
            ),
            None,
        )
        .await?;
    let mut found = HashMap::new();
    for summary in listed.as_array().into_iter().flatten() {
        let Some(id) = summary["Id"].as_str() else {
            continue;
        };
        // docker-py's `list` inspects each container, whose `Created` is an RFC 3339 time.
        if let Some(container) = inspect(&client, id).await?
            && !networks::is_infrastructure(&container["Config"]["Labels"])
            && !container["Config"]["Labels"][SESSION_LABEL]
                .as_str()
                .is_some_and(networks::is_launching)
            && let Some(created) = container["Created"].as_str().and_then(epoch)
        {
            found.insert(id.to_owned(), created);
        }
    }
    Ok(found)
}

/// An RFC 3339 time, nanoseconds included, as seconds since the epoch.
#[must_use]
pub fn epoch(timestamp: &str) -> Option<f64> {
    let (date, time) = timestamp.split_once('T')?;
    let mut parts = date.splitn(3, '-').map(str::parse::<i64>);
    let (year, month, day) = (
        parts.next()?.ok()?,
        parts.next()?.ok()?,
        parts.next()?.ok()?,
    );
    let (clock, offset) = match time.find(['Z', '+', '-']) {
        Some(at) => time.split_at(at),
        None => (time, ""),
    };
    let mut fields = clock.splitn(3, ':');
    let hour: i64 = fields.next()?.parse().ok()?;
    let minute: i64 = fields.next()?.parse().ok()?;
    let seconds = fields.next()?;
    let (whole, fraction) = seconds.split_once('.').unwrap_or((seconds, ""));
    let whole: i64 = whole.parse().ok()?;
    // Python's `fromisoformat` takes microseconds: the rest is cut before it parses.
    let micros: String = fraction.chars().take(6).collect();
    let micros: f64 = if micros.is_empty() {
        0.0
    } else {
        format!("0.{micros}").parse().ok()?
    };
    let shift = match offset {
        "" | "Z" => 0,
        _ => {
            let sign = if offset.starts_with('-') { -1 } else { 1 };
            let (hours, minutes) = offset[1..].split_once(':')?;
            sign * (hours.parse::<i64>().ok()? * 3600 + minutes.parse::<i64>().ok()? * 60)
        }
    };
    let days = days_from_civil(year, month, day);
    #[expect(
        clippy::cast_precision_loss,
        reason = "seconds since the epoch fit a double"
    )]
    let seconds = (days * 86400 + hour * 3600 + minute * 60 + whole - shift) as f64;
    Some(seconds + micros)
}

/// Days from 1970-01-01 to a civil date (Howard Hinnant's `days_from_civil`).
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let year_of_era = year - era * 400;
    let day_of_year = (153 * (month + if month > 2 { -3 } else { 9 }) + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

/// The script that hands a running session an address, run by `bash -c` with the address as its
/// first argument (see the Python server's `base_provider.OPEN_URL_SCRIPT`).
pub const OPEN_URL_SCRIPT: &str = r#"url=$1
for desktop in labwc openbox; do
  from=$(pgrep -o -f "/\.config/$desktop/autostart\$") && break
  from=
done
[ -n "$from" ] || exit 3
owner=$(stat -c %u "/proc/$from")
group=$(stat -c %g "/proc/$from")
if [ "$(id -u)" != "$owner" ]; then
  if command -v setpriv >/dev/null; then
    exec setpriv --reuid "$owner" --regid "$group" --init-groups bash -c "$BASH_EXECUTION_STRING" "$0" "$url"
  elif command -v s6-applyuidgid >/dev/null; then
    exec s6-applyuidgid -u "$owner" -g "$group" bash -c "$BASH_EXECUTION_STRING" "$0" "$url"
  fi
  exit 5
fi
script=$(tr '\0' '\n' < "/proc/$from/cmdline" | tail -n 1)
while IFS= read -r -d '' pair; do export "$pair" 2>/dev/null; done < "/proc/$from/environ"
unset SEALSKIN_FILE
export SEALSKIN_URL="$url"
setsid bash "$script" >/dev/null 2>&1 &
"#;

/// Run a command in a container: whether it ends well.
///
/// # Errors
///
/// The engine's refusals, as of a container that does not run.
pub(crate) async fn run_in(
    client: &docker::Client,
    container: &str,
    command: &[&str],
) -> Result<bool, docker::Failure> {
    let created = client
        .call(
            Method::POST,
            &format!("/containers/{}/exec", escaped(container)),
            Some(&json!({
                "Container": container,
                "AttachStdin": false,
                "AttachStdout": true,
                "AttachStderr": true,
                "Tty": false,
                "Privileged": false,
                "User": "",
                "Cmd": command,
            })),
        )
        .await?;
    let exec_id = created["Id"].as_str().unwrap_or_default().to_owned();
    client
        .raw(
            Method::POST,
            &format!("/exec/{}/start", escaped(&exec_id)),
            Some(&json!({ "Tty": false, "Detach": false })),
            std::time::Duration::from_secs(60),
        )
        .await?;
    let done = client
        .call(
            Method::GET,
            &format!("/exec/{}/json", escaped(&exec_id)),
            None,
        )
        .await?;
    Ok(done["ExitCode"].as_i64() == Some(0))
}

/// Hand a session's container an address, which its application opens; whether it took it.
///
/// # Errors
///
/// No engine: docker-py's client raises before it asks.
pub async fn open_url(instance_id: &str, url: &str) -> Result<bool, Error> {
    let client = client().await?;
    let ran = async {
        client
            .call(
                Method::GET,
                &format!("/containers/{}/json", escaped(instance_id)),
                None,
            )
            .await?;
        let command = ["bash", "-c", OPEN_URL_SCRIPT, "sealskin-open", url];
        run_in(&client, instance_id, &command).await
    }
    .await;
    match ran {
        Ok(took) => Ok(took),
        Err(failure) => {
            log::warn!(
                "Could not hand {} an address: {failure}",
                instance_id.chars().take(12).collect::<String>()
            );
            Ok(false)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_port_brackets_ipv6() {
        assert_eq!(host_port("10.0.0.5", &json!(3000)), "10.0.0.5:3000");
        assert_eq!(
            host_port("fd00:10:244::b", &json!(3000)),
            "[fd00:10:244::b]:3000"
        );
    }

    #[test]
    fn the_container_s_published_ports_are_read_as_inspect_self_reads_them() {
        let settings = crate::settings::Settings::read(|_| None);
        let container =
            |ports: Value| json!({ "Name": "/sealskin", "NetworkSettings": { "Ports": ports } });
        assert_eq!(
            published_ports(
                &settings,
                &container(json!({
                    "8000/tcp": [{ "HostIp": "0.0.0.0", "HostPort": "9000" }, { "HostIp": "::", "HostPort": "9000" }],
                    "8443/tcp": [{ "HostIp": "0.0.0.0", "HostPort": "9443" }],
                }))
            ),
            (Some(9000), Some(9443))
        );
        // Exposed and not published, published on no port, or none at all.
        assert_eq!(
            published_ports(
                &settings,
                &container(json!({ "8000/tcp": null, "8443/tcp": [{ "HostPort": "" }] }))
            ),
            (None, None)
        );
        assert_eq!(
            published_ports(&settings, &container(json!({}))),
            (None, None)
        );
        assert_eq!(published_ports(&settings, &json!({})), (None, None));
    }

    #[test]
    fn bind_mounts_are_read_as_a_list_or_a_mapping() {
        assert_eq!(
            Value::Object(bind_volumes(Some(&json!([
                "/srv:/srv:ro",
                "/data:/mnt",
                "bad"
            ])))),
            json!({ "/srv": { "bind": "/srv", "mode": "ro" }, "/data": { "bind": "/mnt", "mode": "rw" } })
        );
        let mapping = json!({ "/a": { "bind": "/b", "mode": "rw" } });
        assert_eq!(Value::Object(bind_volumes(Some(&mapping))), mapping);
        assert!(bind_volumes(None).is_empty());
    }

    #[test]
    fn a_container_on_the_hosts_network_answers_at_the_hosts_address() {
        let host = json!({ "HostConfig": { "NetworkMode": "host" }, "NetworkSettings": { "Networks": {} } });
        assert_eq!(container_ip(&host, "10.0.0.1").as_deref(), Some("10.0.0.1"));
        let bridged = json!({ "NetworkSettings": { "Networks": { "other": { "IPAddress": "" }, "sealskin": { "IPAddress": "172.18.0.5" } } } });
        assert_eq!(
            container_ip(&bridged, "10.0.0.1").as_deref(),
            Some("172.18.0.5")
        );
        let none = json!({ "NetworkSettings": { "Networks": {} } });
        assert_eq!(container_ip(&none, "10.0.0.1"), None);
    }

    #[test]
    fn a_container_is_created_as_docker_py_creates_it() {
        let cases: Value =
            serde_json::from_str(include_str!("../tests/fixtures/docker/create.json"))
                .expect("the fixture");
        for case in cases.as_array().expect("cases") {
            let options = case["options"].as_object().expect("options");
            let (name, body) = create_body(options).expect("created");
            assert_eq!(json!(name), case["params"]["name"], "{options:?}");
            assert_eq!(body, case["body"], "{options:?}");
        }
        assert_eq!(parse_bytes(&json!("1.5g")), Ok(1_610_612_736));
        assert_eq!(parse_bytes(&json!("64MB")), Ok(67_108_864));
        assert_eq!(parse_bytes(&json!("100")), Ok(100));
        assert!(parse_bytes(&json!("1x")).is_err());
    }

    #[tokio::test]
    async fn an_image_pinned_by_its_digest_is_pulled_as_docker_py_asks_for_it() {
        let engine = Shared::default();
        let running = engine_stand(&engine).await;
        let client = client().await.expect("the stand-in");
        let digest = format!("sha256:{}", "a".repeat(64));
        for (reference, repository, tag) in [
            (
                format!("ghcr.io/a/b@{digest}"),
                "ghcr.io/a/b",
                digest.as_str(),
            ),
            (format!("ghcr.io/a/b:1@{digest}"), "ghcr.io/a/b:1", &digest),
            ("host:5000/a/b:1".to_owned(), "host:5000/a/b", "1"),
            ("host:5000/a/b".to_owned(), "host:5000/a/b", "latest"),
        ] {
            pull(&client, &reference, "").await.expect("pulled");
            let calls = std::mem::take(&mut running.held().calls);
            let asked = calls
                .iter()
                .find(|call| call.path == "/images/create")
                .expect("a pull");
            assert_eq!(
                asked.query,
                query(&[("tag", tag), ("fromImage", repository)]),
                "{reference}"
            );
        }
    }

    #[test]
    fn an_engine_time_is_read_as_python_reads_it() {
        assert_eq!(epoch("1970-01-01T00:00:01Z"), Some(1.0));
        assert_eq!(
            epoch("2023-11-14T22:13:20.123456789Z"),
            Some(1_700_000_000.123_456)
        );
        assert_eq!(epoch("2023-11-14T23:13:20+01:00"), Some(1_700_000_000.0));
        assert_eq!(epoch("nonsense"), None);
    }

    use crate::docker::stand_in::{self, Reply};
    use crate::kubernetes::tests::{Answer, Call, Stand};
    use std::sync::{Arc, Mutex};

    /// What an engine stand-in was asked and how it answers: the containers it made (their
    /// names and bodies), the calls that removed or stopped them, and the state of each.
    #[derive(Default)]
    struct Engine {
        /// Inspections of a router just made that find its health check still running.
        slow_router: usize,
        /// Refusals of the router's name, which a request without an answer holds, until the
        /// engine shows the container that one made.
        router_held: usize,
        /// The router ends as soon as it starts, and the engine starts it again.
        falling_router: bool,
        /// Looks at a falling router on an engine that takes long to start it, so that every other
        /// one finds it running.
        slow_falls: Option<u64>,
        /// The gateway image here is an earlier release's, until it is pulled again.
        old_image: bool,
        pulls: usize,
        podman: bool,
        host_network: bool,
        created: Vec<(String, Value)>,
        removed: Vec<String>,
        refuse_create: Option<String>,
        /// Refuse a container a link on a macvlan network, as an engine without macvlan does.
        no_macvlan: bool,
        /// What the next network, or the next container joining one, is refused with.
        network_refused: Option<&'static str>,
        join_refused: Option<&'static str>,
        /// Subnets the host's links hold, which no network of the engine's shows.
        on_host: Vec<&'static str>,
        /// The application's image is not here, and a pull of it ends once this has a permit.
        absent: Option<Arc<tokio::sync::Semaphore>>,
        named: Option<(String, String)>,
        stop_fails: bool,
        remove_fails: bool,
        archive_missing: bool,
        wait_hangs: bool,
        status: String,
        /// Where a created container answers HTTP, where the stand-in serves it.
        serve: Option<tokio::net::TcpSocket>,
        served: Vec<tokio::task::JoinHandle<()>>,
        /// The engine's networks by name, as an inspection shows them.
        networks: Map<String, Value>,
        /// The bodies of the networks made, the joins and the leaves, in order.
        made: Vec<Value>,
        joins: Vec<(String, Value)>,
        leaves: Vec<(String, Value)>,
        /// What the next start of the router is refused with.
        start_refused: Option<String>,
        /// What a helper prints as it fails.
        helpers_fail: Option<&'static str>,
        /// What the helpers print, `ok` unless it is said.
        helpers_print: Option<&'static str>,
        /// The node's router and the sessions' resolvers by name, as an inspection shows them.
        routers: Map<String, Value>,
        /// The restart policies given to one of them after it was made, in order.
        policies: Vec<(String, Value)>,
        /// The session the container `c1` was made for.
        session_of: String,
        /// When the sessions' containers, made at the start of 2026, were started.
        started: &'static str,
        /// The DNS servers they were made with.
        dns: Value,
    }

    /// The stand-in's answer to a call on its networks, none for a call elsewhere.
    fn network_answer(engine: &mut Engine, call: &stand_in::Call) -> Option<Reply> {
        let route = call.path.strip_prefix("/networks")?;
        let name = route.trim_start_matches('/');
        let (name, action) = name.split_once('/').unwrap_or((name, ""));
        let name = name.replace("%2F", "/");
        let body = call.body.clone().unwrap_or_default();
        Some(match (call.method.as_str(), name.as_str(), action) {
            ("GET", "", _) => Reply::Json(
                200,
                Value::Array(engine.networks.values().cloned().collect()),
            ),
            ("POST", "create", _) => {
                let made = body["Name"].as_str().unwrap_or_default().to_owned();
                if engine.networks.contains_key(&made) {
                    return Some(Reply::Json(
                        409,
                        json!({ "message": "network already exists" }),
                    ));
                }
                if let Some(why) = engine.network_refused.take() {
                    return Some(Reply::Json(500, json!({ "message": why })));
                }
                let subnet = body["IPAM"]["Config"][0]["Subnet"].as_str();
                if let Some(subnet) = subnet.filter(|subnet| engine.on_host.contains(subnet)) {
                    let why =
                        format!("subnet {subnet} is already used on the host or by another config");
                    return Some(Reply::Json(500, json!({ "message": why })));
                }
                engine.made.push(body.clone());
                let mut network = body.clone();
                network["Id"] = json!(format!("{made}-id"));
                network["Containers"] = json!({});
                network["Created"] = json!("2026-01-01T00:00:00Z");
                engine.networks.insert(made, network);
                Reply::Json(
                    201,
                    json!({ "Id": format!("{}-id", body["Name"].as_str().unwrap_or_default()) }),
                )
            }
            ("GET", name, "") => match engine.networks.get(name) {
                Some(network) => Reply::Json(200, network.clone()),
                None => Reply::Json(404, json!({ "message": "network not found" })),
            },
            ("POST", name, "connect") => {
                engine.joins.push((name.to_owned(), body.clone()));
                if let Some(why) = engine.join_refused.take() {
                    return Some(Reply::Json(500, json!({ "message": why })));
                }
                let member = body["Container"].as_str().unwrap_or_default().to_owned();
                match engine.networks.get_mut(name) {
                    Some(network) if network["Containers"].get(&member).is_some() => Reply::Json(
                        403,
                        json!({ "message": format!("endpoint with name {member} already exists in network {name}") }),
                    ),
                    Some(network) if engine.no_macvlan && network["Driver"] == "macvlan" => {
                        Reply::Json(
                            500,
                            json!({ "message": "failed to create the macvlan port: operation not supported" }),
                        )
                    }
                    Some(network) => {
                        let mut endpoint = json!({ "Name": member });
                        if let Some(address) =
                            body["EndpointConfig"]["IPAMConfig"]["IPv4Address"].as_str()
                        {
                            endpoint["IPv4Address"] = json!(format!("{address}/27"));
                        }
                        network["Containers"][&member] = endpoint;
                        Reply::Text(200, String::new())
                    }
                    None => Reply::Json(404, json!({ "message": "network not found" })),
                }
            }
            ("POST", name, "disconnect") => {
                engine.leaves.push((name.to_owned(), body.clone()));
                let member = body["Container"].as_str().unwrap_or_default();
                if let Some(Value::Object(members)) = engine
                    .networks
                    .get_mut(name)
                    .and_then(|network| network.get_mut("Containers"))
                {
                    members.shift_remove(member);
                }
                Reply::Text(200, String::new())
            }
            ("DELETE", name, "") => {
                engine.removed.push(format!("/networks/{name}"));
                match engine.networks.shift_remove(name) {
                    Some(_) => Reply::Text(204, String::new()),
                    None => Reply::Json(404, json!({ "message": "network not found" })),
                }
            }
            _ => return None,
        })
    }

    type Shared = Arc<Mutex<Engine>>;

    /// Answer every HTTP request on `listener` with 200, as a session's container does once up.
    fn answering(listener: tokio::net::TcpListener) -> tokio::task::JoinHandle<()> {
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                tokio::spawn(async move {
                    let mut request = [0u8; 4096];
                    let _ = stream.read(&mut request).await;
                    let _ = stream
                        .write_all(
                            b"HTTP/1.1 200 OK\r\ncontent-length: 0\r\nconnection: close\r\n\r\n",
                        )
                        .await;
                });
            }
        })
    }

    fn engine_answer(engine: &Shared, call: &stand_in::Call) -> Option<Reply> {
        let mut engine = engine.lock().expect("not poisoned");
        if let Some(reply) = network_answer(&mut engine, call) {
            return Some(reply);
        }
        let path = format!("{}?{}", call.path, call.query);
        let (route, query) = (call.path.as_str(), call.query.as_str());
        let mode = if engine.host_network {
            "host"
        } else {
            "sealskin"
        };
        let (started, dns) = (engine.started, engine.dns.clone());
        let container = |id: &str, status: &str, session: &str| {
            json!({
                "Id": format!("{id}0000000000"), "Created": "2026-01-01T00:00:00Z",
                "State": { "Status": status, "Running": status == "running", "StartedAt": started },
                "Config": { "Labels": { SESSION_LABEL: session }, "Tty": false },
                "HostConfig": { "NetworkMode": mode, "Dns": dns },
                "NetworkSettings": { "Networks": { "sealskin": { "IPAddress": "127.0.0.1" } } },
            })
        };
        Some(match (call.method.as_str(), route) {
            ("GET", "/version" | "/_ping") => return None,
            (_, route) if route.ends_with("/exec") || route.starts_with("/exec/") => return None,
            ("GET", "/images/img:latest/json") if engine.absent.is_some() && engine.pulls == 0 => {
                Reply::Json(404, json!({ "message": "No such image" }))
            }
            ("GET", route) if route.starts_with("/images/") => {
                let labels = if engine.old_image {
                    json!({})
                } else {
                    json!({ "sealskin.modes": "gateway router" })
                };
                Reply::Json(200, json!({ "Config": { "Labels": labels } }))
            }
            ("POST", "/images/create") => {
                engine.pulls += 1;
                engine
                    .absent
                    .clone()
                    .map_or_else(|| Reply::Text(200, String::new()), Reply::Held)
            }
            ("POST", "/containers/create") => {
                let name = query
                    .split('&')
                    .find_map(|pair| pair.strip_prefix("name="))
                    .unwrap_or_default()
                    .to_owned();
                let body = call.body.clone().unwrap_or_default();
                let mode = body["HostConfig"]["NetworkMode"]
                    .as_str()
                    .map(str::to_owned);
                engine.created.push((name.clone(), body.clone()));
                if name.starts_with("sealskin-router-") || name.starts_with("sealskin-resolver-") {
                    let served = mode.clone().unwrap_or_default();
                    let router = json!({
                        "Id": name, "Name": format!("/{name}"),
                        "State": { "Status": "running", "Running": true, "Health": { "Status": "healthy" } },
                        "Config": { "Image": body["Image"], "Labels": body["Labels"] },
                        "HostConfig": { "RestartPolicy": body["HostConfig"]["RestartPolicy"] },
                        "NetworkSettings": { "Networks": { served: { "IPAddress": "172.18.0.9" } } },
                    });
                    if engine.router_held > 0 {
                        engine.router_held -= 1;
                        if engine.router_held == 0 {
                            engine.routers.insert(name.clone(), router);
                        }
                        let message = format!(
                            "Conflict. The container name \"/{name}\" is already in use by container \"c3bc\"."
                        );
                        return Some(Reply::Json(409, json!({ "message": message })));
                    }
                    engine.routers.insert(name.clone(), router);
                    if let Some(network) = mode.and_then(|mode| engine.networks.get_mut(&mode)) {
                        network["Containers"][&name] = json!({ "Name": name });
                    }
                    return Some(Reply::Json(201, json!({ "Id": name })));
                }
                if let Some(message) = engine.refuse_create.clone() {
                    return Some(Reply::Json(500, json!({ "message": message })));
                }
                if name.is_empty() {
                    return Some(Reply::Json(201, json!({ "Id": "c1" })));
                }
                engine.session_of = body["Labels"][SESSION_LABEL]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned();
                if let Some(mode) = mode
                    .as_ref()
                    .filter(|mode| mode.starts_with(networks::NAME_PREFIX))
                    && !engine.networks.contains_key(mode)
                {
                    let message = format!("network {mode} not found");
                    return Some(Reply::Json(404, json!({ "message": message })));
                }
                if let Some(network) = mode.and_then(|mode| engine.networks.get_mut(&mode)) {
                    network["Containers"]["c1"] = json!({ "Name": name });
                }
                if let Some(socket) = engine.serve.take() {
                    let served = answering(socket.listen(64).expect("listening"));
                    engine.served.push(served);
                }
                Reply::Json(201, json!({ "Id": "c1" }))
            }
            ("GET", "/containers/json") => {
                let resolvers = query.contains("sealskin.resolver");
                let ended = query.contains("exited");
                let listed = engine
                    .routers
                    .iter()
                    .filter(|(name, _)| !resolvers || name.starts_with("sealskin-resolver-"))
                    .filter(|(_, router)| !ended || router["State"]["Status"] == "exited")
                    .map(|(name, router)| {
                        json!({ "Id": name, "Names": [format!("/{name}")], "State": router["State"]["Status"], "Labels": router["Config"]["Labels"] })
                    })
                    .collect();
                Reply::Json(200, Value::Array(listed))
            }
            ("GET", route) if route.starts_with("/containers/") && route.ends_with("/json") => {
                let id = route
                    .trim_start_matches("/containers/")
                    .trim_end_matches("/json");
                if let Some(mut router) = engine.routers.get(id).cloned() {
                    if engine.falling_router {
                        router["State"] = json!({ "Status": "restarting", "Running": true, "Restarting": true, "Health": { "Status": "unhealthy" } });
                    }
                    if let Some(looks) = &mut engine.slow_falls {
                        *looks += 1;
                        router["RestartCount"] = json!(*looks / 2);
                        if *looks % 2 == 1 {
                            router["State"] = json!({ "Status": "running", "Running": true, "Restarting": false, "Health": { "Status": "starting" } });
                        }
                    }
                    if engine.slow_router > 0 {
                        engine.slow_router -= 1;
                        router["State"]["Health"]["Status"] = json!("starting");
                    }
                    return Some(Reply::Json(200, router));
                }
                match &engine.named {
                    Some((status, session)) if id.starts_with("sealskin-") => {
                        Reply::Json(200, container("u1", status, session))
                    }
                    _ if id.starts_with("sealskin-") => {
                        Reply::Json(404, json!({ "message": "No such container" }))
                    }
                    _ => {
                        let status = if engine.status.is_empty() {
                            "running".to_owned()
                        } else {
                            engine.status.clone()
                        };
                        Reply::Json(200, container(id, &status, &engine.session_of))
                    }
                }
            }
            ("POST", route) if route.ends_with("/start") => {
                match engine
                    .start_refused
                    .take_if(|_| route.contains("sealskin-router-"))
                {
                    Some(why) => Reply::Json(500, json!({ "message": why })),
                    None => {
                        let id = route.split('/').nth(2).unwrap_or_default();
                        if let Some(router) = engine.routers.get_mut(id) {
                            router["State"] = json!({ "Status": "running", "Running": true, "Health": { "Status": "healthy" } });
                        }
                        Reply::Text(204, String::new())
                    }
                }
            }
            ("POST", route) if route.ends_with("/update") => {
                let id = route.split('/').nth(2).unwrap_or_default().to_owned();
                let policy = call.body.clone().unwrap_or_default()["RestartPolicy"].clone();
                engine.policies.push((id.clone(), policy["Name"].clone()));
                if let Some(router) = engine.routers.get_mut(&id) {
                    router["HostConfig"]["RestartPolicy"] = policy;
                }
                Reply::Json(200, json!({ "Warnings": null }))
            }
            ("POST", route) if route.ends_with("/stop") => {
                if engine.stop_fails {
                    Reply::Json(500, json!({ "message": "cannot stop container" }))
                } else {
                    Reply::Text(204, String::new())
                }
            }
            ("POST", route) if route.ends_with("/wait") => {
                if engine.wait_hangs {
                    Reply::Silence
                } else {
                    let code = i32::from(engine.helpers_fail.is_some());
                    Reply::Json(200, json!({ "StatusCode": code }))
                }
            }
            ("GET", route) if route.ends_with("/logs") => match engine.helpers_fail {
                Some(why) => Reply::Text(200, why.to_owned()),
                None => {
                    let printed = engine.helpers_print.unwrap_or("ok\n");
                    let length = char::from(u8::try_from(printed.len()).expect("a short line"));
                    Reply::Text(200, format!("\u{1}\0\0\0\0\0\0{length}{printed}"))
                }
            },
            ("GET", route) if route.ends_with("/archive") => {
                if engine.archive_missing {
                    Reply::Json(404, json!({ "message": "missing" }))
                } else {
                    Reply::Text(200, "tardata".to_owned())
                }
            }
            ("DELETE", route) => {
                engine.removed.push(path);
                let name = route.trim_start_matches("/containers/");
                if engine.routers.shift_remove(name).is_some() {
                    for network in engine.networks.values_mut() {
                        if let Some(Value::Object(members)) = network.get_mut("Containers") {
                            members.shift_remove(name);
                        }
                    }
                }
                if engine.remove_fails && query.contains("force=True") {
                    Reply::Json(500, json!({ "message": "cannot remove container" }))
                } else {
                    Reply::Text(204, String::new())
                }
            }
            _ => Reply::Json(
                404,
                json!({ "message": format!("unexpected {} {path}", call.method) }),
            ),
        })
    }

    /// The engine stand-in answering from `engine`.
    async fn engine_stand(engine: &Shared) -> stand_in::Running {
        let held = Arc::clone(engine);
        let podman = engine.lock().expect("not poisoned").podman;
        stand_in::start(stand_in::Engine {
            podman,
            on_call: Some(Box::new(move |call| engine_answer(&held, call))),
            ..stand_in::Engine::default()
        })
        .await
    }

    /// A loopback port for a session to answer at, and the socket that keeps it from every other
    /// test until the session's container is made, which can be seconds later. It does not listen
    /// before that, so the port refuses connections as a free one does.
    fn kept_port() -> (u16, tokio::net::TcpSocket) {
        let socket = tokio::net::TcpSocket::new_v4().expect("a socket");
        let any = std::net::SocketAddr::from(([127, 0, 0, 1], 0));
        socket.bind(any).expect("a port");
        let port = socket.local_addr().expect("an address").port();
        (port, socket)
    }

    /// A loopback port nothing listens on, as it seems at the moment.
    fn free_port() -> u16 {
        std::net::TcpListener::bind("127.0.0.1:0")
            .and_then(|listener| listener.local_addr())
            .expect("a port")
            .port()
    }

    fn spec(port: u16, overrides: Value, gpu: Option<Value>) -> crate::launch::LaunchSpec {
        crate::launch::LaunchSpec {
            env: Map::new(),
            volumes: Map::new(),
            gpu_config: gpu,
            app_config: json!({ "provider_config": { "image": "img:latest", "port": port, "docker_overrides": overrides } })
                .as_object()
                .cloned()
                .unwrap_or_default(),
            launch_context: Value::Null,
            limits: Map::new(),
        }
    }

    fn host() -> crate::running::Host {
        crate::running::Host {
            path_prefix_map: Vec::new(),
            network: None,
            address: "127.0.0.1".into(),
            instance_name: "sealskin".into(),
        }
    }

    fn quiet(_: &str, _: &[(&str, &str)]) {}

    /// Launch `spec` for `session_id` on `network`.
    async fn launched(
        session_id: &str,
        spec: &crate::launch::LaunchSpec,
        network: Option<&str>,
    ) -> Result<Instance, LaunchError> {
        launch(Launch {
            session_id,
            spec,
            network: network.map(str::to_owned),
            room: None,
            host: host(),
            image_mirrors: "",
            registry_auth_path: "",
            step: &quiet,
            vpn: None,
            router: networks::Router {
                image: "sealskin-vpn:test",
                registry_auth_path: "",
                pool: "",
            },
        })
        .await
    }

    const SESSION: &str = "0123abcd-4567-89ef-0123-456789abcdef";

    /// A server in a container on the network `sealskin`.
    fn container_host() -> crate::running::Host {
        crate::running::Host {
            network: Some("sealskin".into()),
            address: "172.18.0.1".into(),
            ..host()
        }
    }

    const ROUTER_IMAGE: &str = "sealskin-vpn:test";
    const ROUTER: &str = "sealskin-router-sealskin";

    fn router(pool: &str) -> networks::Router<'_> {
        networks::Router {
            image: ROUTER_IMAGE,
            registry_auth_path: "",
            pool,
        }
    }

    /// Launch `spec` for `session_id` from `host`, with sessions' networks carved from `subnets`.
    async fn launched_from(
        session_id: &str,
        spec: &crate::launch::LaunchSpec,
        host: crate::running::Host,
        subnets: &str,
    ) -> Result<Instance, LaunchError> {
        launch(Launch {
            session_id,
            spec,
            network: host.network.clone(),
            room: None,
            host,
            image_mirrors: "",
            registry_auth_path: "",
            step: &quiet,
            vpn: None,
            router: router(subnets),
        })
        .await
    }

    fn servers_network(engine: &Shared) {
        engine.lock().expect("not poisoned").networks.insert(
            "sealskin".into(),
            json!({ "Name": "sealskin", "IPAM": { "Config": [{ "Subnet": "172.18.0.0/16" }] }, "Containers": {} }),
        );
    }

    /// The bodies of the containers made of `kind`: the session's, the router, or helpers.
    fn made_of(engine: &Engine, kind: &str) -> Vec<Value> {
        engine
            .created
            .iter()
            .filter(|(name, _)| match kind {
                "router" => name.starts_with("sealskin-router-"),
                "resolver" => name.starts_with("sealskin-resolver-"),
                "helper" => name.is_empty(),
                _ => {
                    name.starts_with("sealskin-")
                        && !name.starts_with("sealskin-router-")
                        && !name.starts_with("sealskin-resolver-")
                }
            })
            .map(|(_, body)| body.clone())
            .collect()
    }

    #[tokio::test]
    async fn a_session_starts_on_a_network_of_its_own_routed_to_the_servers() {
        let engine = Shared::default();
        servers_network(&engine);
        let _engine = engine_stand(&engine).await;
        let own = networks::name_of(SESSION);
        async {
            for _ in 0..2 {
                let (port, socket) = kept_port();
                engine.lock().expect("not poisoned").serve = Some(socket);
                launched_from(
                    SESSION,
                    &spec(port, json!({}), None),
                    container_host(),
                    "10.232.0.0/16",
                )
                .await
                .map_err(|_| "refused")
                .expect("launched");
            }
        }
        .await;
        let engine = engine.lock().expect("not poisoned");
        assert_eq!(
            engine.made.len(),
            1,
            "a room's second container takes the same network"
        );
        let made = &engine.made[0];
        assert_eq!(made["Name"], own.as_str());
        assert_eq!(
            made["Internal"], true,
            "no route out but through the router"
        );
        assert_eq!(
            made["Driver"], "macvlan",
            "a container server on Docker gets macvlan"
        );
        assert_eq!(
            made["IPAM"]["Config"][0],
            json!({ "Subnet": "10.232.0.0/27", "IPRange": "10.232.0.16/28" })
        );
        let routers = made_of(&engine, "router");
        assert_eq!(routers.len(), 1, "one router for the node");
        let router = &routers[0];
        assert_eq!(router["Image"], ROUTER_IMAGE);
        assert_eq!(router["Cmd"], json!(["router"]));
        assert_eq!(router["HostConfig"]["NetworkMode"], "sealskin");
        assert_eq!(
            router["HostConfig"]["CapAdd"],
            json!(["NET_ADMIN", "NET_RAW"])
        );
        assert_eq!(
            router["HostConfig"]["Sysctls"],
            json!({ "net.ipv4.ip_forward": "1", "net.ipv4.ip_nonlocal_bind": "1" }),
            "it answers names on every network it is joined to"
        );
        assert_eq!(
            router["HostConfig"]["RestartPolicy"]["Name"],
            "unless-stopped"
        );
        assert_eq!(
            engine.policies,
            [(ROUTER.to_owned(), json!("no"))],
            "once it is up, the engine starts it no more beside the server's container"
        );
        assert!(
            router["Env"]
                .as_array()
                .expect("a list")
                .contains(&json!("SESSIONS_NET=10.232.0.0/16"))
        );
        let joined: Vec<(&str, &Value)> = engine
            .joins
            .iter()
            .map(|(network, body)| (network.as_str(), body))
            .collect();
        assert_eq!(joined[0].0, own.as_str());
        assert_eq!(joined[0].1["Container"], ROUTER);
        assert_eq!(
            joined[0].1["EndpointConfig"]["IPAMConfig"]["IPv4Address"],
            "10.232.0.2"
        );
        assert_eq!(joined[1].1["Container"], "sealskin");
        assert!(
            joined[1].1["EndpointConfig"].get("GwPriority").is_none(),
            "an internal network hands out no gateway"
        );
        for session in made_of(&engine, "session") {
            assert_eq!(session["HostConfig"]["NetworkMode"], own.as_str());
            assert_eq!(session["HostConfig"]["Dns"], json!(["10.232.0.2"]));
            assert!(
                session["HostConfig"].get("CapDrop").is_none(),
                "nothing is taken from it"
            );
        }
        let helpers: Vec<Value> = made_of(&engine, "helper")
            .into_iter()
            .filter(|helper| helper["Cmd"][0] == "route")
            .collect();
        assert_eq!(helpers.len(), 2, "each container of the session is routed");
        assert_eq!(
            helpers[0]["Cmd"],
            json!(["route", "10.232.0.2"]),
            "the router is the session's default route"
        );
        assert_eq!(helpers[0]["HostConfig"]["NetworkMode"], "container:c1");
        assert_eq!(helpers[0]["HostConfig"]["CapAdd"], json!(["NET_ADMIN"]));
        assert!(
            engine.networks["sealskin"]["Containers"]
                .get("c1")
                .is_none()
        );
    }

    #[test]
    fn only_a_resolv_conf_of_the_engines_own_is_written() {
        let engines = "nameserver 127.0.0.11\noptions ndots:0\n";
        let own = "/var/lib/docker/containers/99524f/resolv.conf";
        // Where the session's file is mounted from, what it holds -> and after the helper ran.
        for (mounted, file, after) in [
            (own, engines, "nameserver 10.232.0.2\noptions ndots:0\n"),
            (own, "nameserver 9.9.9.9\n", "nameserver 9.9.9.9\n"),
            ("/etc/resolv.conf", engines, engines),
        ] {
            let directory = tempfile::tempdir().expect("a directory");
            let path = directory.path().join("resolv.conf");
            std::fs::write(&path, file).expect("written");
            let mounts = directory.path().join("mountinfo");
            let mount = format!(
                "2790 2782 8:3 {mounted} {} rw - ext4 /dev/sda3 rw\n",
                path.display()
            );
            std::fs::write(&mounts, mount).expect("written");
            let script = ROUTE_AND_NAMES
                .replace("ip route", "true")
                .replace("/proc/self/mountinfo", &mounts.to_string_lossy())
                .replace("/etc/resolv.conf", &path.to_string_lossy());
            let ran = std::process::Command::new("sh")
                .args(["-c", &script, "sh", "10.232.0.2", "10.232.0.2"])
                .status()
                .expect("a shell");
            assert!(ran.success(), "{file:?}");
            assert_eq!(std::fs::read_to_string(&path).expect("read"), after);
        }
    }

    #[tokio::test]
    async fn a_session_asks_its_resolver_itself_where_the_engines_asks_no_server() {
        let itself =
            |via: &str, resolver: &str| json!(["sh", "-c", ROUTE_AND_NAMES, "sh", via, resolver]);
        // The engine's version, the template's options -> what is run in the session's namespace.
        for (release, options, ran) in [
            ("29.10.2", json!({}), json!(["route", "10.232.0.2"])),
            ("25.0.5", json!({}), itself("10.232.0.2", "10.232.0.2")),
            (
                "25.0.5",
                json!({ "dns": ["9.9.9.9"] }),
                itself("10.232.0.2", "10.232.0.3"),
            ),
        ] {
            let engine = Shared::default();
            servers_network(&engine);
            let (port, socket) = kept_port();
            engine.lock().expect("not poisoned").serve = Some(socket);
            let running = engine_stand(&engine).await;
            running.held().release = release;
            let spec = spec(port, options, None);
            launched_from(SESSION, &spec, container_host(), "10.232.0.0/16")
                .await
                .map_err(|_| "refused")
                .expect("launched");
            let helpers: Vec<Value> = made_of(&engine.lock().expect("not poisoned"), "helper")
                .into_iter()
                .filter(|helper| helper["HostConfig"]["NetworkMode"] == "container:c1")
                .map(|helper| helper["Cmd"].clone())
                .collect();
            assert_eq!(helpers, [ran], "{release}");
        }
    }

    #[tokio::test]
    async fn an_engine_that_ignores_the_endpoints_sysctls_has_the_server_held_by_rules() {
        let engine = Shared::default();
        servers_network(&engine);
        // The stand-in speaks the API 1.45, Docker 26.1's.
        let _engine = engine_stand(&engine).await;
        launched_twice(&engine, "10.248.0.0/16").await;
        let engine = engine.lock().expect("not poisoned");
        let held: Vec<Value> = made_of(&engine, "helper")
            .into_iter()
            .filter(|helper| helper["Cmd"][0] == "nft")
            .collect();
        assert_eq!(held.len(), 1, "once for the server's namespace");
        assert_eq!(
            held[0]["Cmd"],
            json!(["nft", crate::vpn::gateways::SERVER_RULES])
        );
        assert_eq!(held[0]["HostConfig"]["NetworkMode"], "container:sealskin");
        assert_eq!(held[0]["HostConfig"]["CapAdd"], json!(["NET_ADMIN"]));
    }

    #[tokio::test]
    async fn a_templates_dns_servers_answer_through_a_resolver_of_the_sessions_own() {
        let engine = Shared::default();
        servers_network(&engine);
        let _engine = engine_stand(&engine).await;
        let resolver = networks::resolver_name(SESSION, &["9.9.9.9".to_owned()]);
        async {
            for _ in 0..2 {
                let (port, socket) = kept_port();
                engine.lock().expect("not poisoned").serve = Some(socket);
                launched_from(
                    SESSION,
                    &spec(port, json!({ "dns": ["9.9.9.9"] }), None),
                    container_host(),
                    "10.232.0.0/16",
                )
                .await
                .map_err(|_| "refused")
                .expect("launched");
            }
        }
        .await;
        {
            let engine = engine.lock().expect("not poisoned");
            let made = made_of(&engine, "resolver");
            assert_eq!(made.len(), 1, "a room's second container asks the same one");
            assert_eq!(made[0]["Cmd"], json!(["resolver"]));
            assert_eq!(
                made[0]["HostConfig"]["Dns"],
                json!(["9.9.9.9"]),
                "the template's servers answer the rest"
            );
            assert_eq!(
                made[0]["HostConfig"]["NetworkMode"], "sealskin",
                "on the server's network, for its names"
            );
            assert!(made[0]["HostConfig"].get("CapAdd").is_none());
            assert_eq!(
                made[0]["HostConfig"]["Sysctls"],
                json!({ "net.ipv4.ip_nonlocal_bind": "1" })
            );
            let joined = engine
                .joins
                .iter()
                .find(|(_, body)| body["Container"] == resolver.as_str())
                .expect("joined");
            assert_eq!(
                joined.1["EndpointConfig"]["IPAMConfig"]["IPv4Address"],
                "10.232.0.3"
            );
            for session in made_of(&engine, "session") {
                assert_eq!(session["HostConfig"]["Dns"], json!(["10.232.0.3"]));
            }
        }
        engine.lock().expect("not poisoned").status = "exited".into();
        async {
            let client = client().await.expect("the stand-in");
            networks::release(&client, &container_host(), SESSION)
                .await
                .expect("released");
        }
        .await;
        let engine = engine.lock().expect("not poisoned");
        assert!(
            engine.routers.get(&resolver).is_none(),
            "the resolver goes with the session's network"
        );
    }

    #[tokio::test]
    async fn a_templates_network_the_hosts_and_an_empty_range_keep_their_network() {
        let engine = Shared::default();
        servers_network(&engine);
        let _engine = engine_stand(&engine).await;
        async {
            for (overrides, subnets, host) in [
                (
                    json!({ "network": "custom" }),
                    "10.232.0.0/16",
                    container_host(),
                ),
                (json!({}), "", container_host()),
            ] {
                let (port, socket) = kept_port();
                engine.lock().expect("not poisoned").serve = Some(socket);
                launched_from(SESSION, &spec(port, overrides, None), host, subnets)
                    .await
                    .map_err(|_| "refused")
                    .expect("launched");
            }
            let (port, socket) = kept_port();
            engine.lock().expect("not poisoned").serve = Some(socket);
            engine.lock().expect("not poisoned").host_network = true;
            let on_host = crate::running::Host {
                network: Some("host".into()),
                ..host()
            };
            launched_from(
                SESSION,
                &spec(port, json!({}), None),
                on_host,
                "10.232.0.0/16",
            )
            .await
            .map_err(|_| "refused")
            .expect("launched");
        }
        .await;
        let engine = engine.lock().expect("not poisoned");
        assert!(engine.made.is_empty());
        assert!(made_of(&engine, "router").is_empty());
        let modes: Vec<Value> = made_of(&engine, "session")
            .iter()
            .map(|body| body["HostConfig"]["NetworkMode"].clone())
            .collect();
        assert_eq!(modes, [json!("custom"), json!("sealskin"), json!("host")]);
    }

    #[tokio::test]
    async fn a_server_on_the_host_keeps_its_sessions_on_its_network() {
        let engine = Shared::default();
        let _engine = engine_stand(&engine).await;
        async {
            let (port, socket) = kept_port();
            engine.lock().expect("not poisoned").serve = Some(socket);
            // host(): the server runs on the host, not in a container.
            launched_from(
                SESSION,
                &spec(port, json!({}), None),
                host(),
                "10.232.0.0/16",
            )
            .await
            .map_err(|_| "refused")
            .expect("launched");
        }
        .await;
        let engine = engine.lock().expect("not poisoned");
        assert!(
            engine.made.is_empty() && made_of(&engine, "router").is_empty(),
            "a host server makes no session network and no router"
        );
        assert!(
            made_of(&engine, "helper").is_empty(),
            "nothing is routed; the session stays on the server's network"
        );
    }

    /// Launch the session `SESSION` twice on `engine`, with `pool`.
    async fn launched_twice(engine: &Shared, pool: &str) {
        for _ in 0..2 {
            let (port, socket) = kept_port();
            engine.lock().expect("not poisoned").serve = Some(socket);
            launched_from(
                SESSION,
                &spec(port, json!({}), None),
                container_host(),
                pool,
            )
            .await
            .map_err(|_| "refused")
            .expect("launched");
        }
    }

    #[tokio::test]
    async fn on_podman_sessions_keep_the_servers_network_as_before() {
        let engine = Shared::default();
        servers_network(&engine);
        engine.lock().expect("not poisoned").podman = true;
        let _engine = engine_stand(&engine).await;
        let client = docker::client().await.expect("the stand-in");
        let pool = router("10.243.0.0/16");
        networks::reconcile(&client, &container_host(), &pool, crate::running::now())
            .await
            .expect("reconciled");
        launched_twice(&engine, "10.243.0.0/16").await;
        let engine = engine.lock().expect("not poisoned");
        assert!(
            engine.made.is_empty() && made_of(&engine, "router").is_empty(),
            "no session network and no router"
        );
        for session in made_of(&engine, "session") {
            assert_eq!(session["HostConfig"]["NetworkMode"], "sealskin");
        }
        assert!(made_of(&engine, "helper").is_empty(), "nothing is routed");
    }

    #[tokio::test]
    async fn a_session_network_steps_past_the_subnets_the_host_holds() {
        let engine = Shared::default();
        engine.lock().expect("not poisoned").on_host = vec!["10.246.0.0/27", "10.246.0.32/27"];
        let _engine = engine_stand(&engine).await;
        let client = docker::client().await.expect("the stand-in");
        let make = async |name: &str, pool: &str| {
            let body = |subnet: &str| json!({ "Name": name, "IPAM": networks::ipam(subnet) });
            networks::make(&client, name, pool, "vpn_subnets", body).await
        };
        let made = make("sealskin-session-a", "10.246.0.0/24").await;
        assert_eq!(made.expect("made"), "10.246.0.64/27");
        let refused = make("sealskin-session-b", "10.246.0.0/26").await;
        let why = refused.expect_err("nothing is left").message;
        assert!(why.contains("already used on the host"), "{why}");
    }

    #[tokio::test]
    async fn an_engine_without_macvlan_keeps_sessions_on_the_servers_network() {
        let engine = Shared::default();
        servers_network(&engine);
        engine.lock().expect("not poisoned").no_macvlan = true;
        let _engine = engine_stand(&engine).await;
        launched_twice(&engine, "10.244.0.0/16").await;
        let engine = engine.lock().expect("not poisoned");
        assert_eq!(
            engine.made.len(),
            1,
            "a macvlan network is tried once, never a bridge, and not again"
        );
        assert_eq!(engine.made[0]["Driver"], "macvlan");
        assert!(
            !engine.networks.contains_key(&networks::name_of(SESSION)),
            "the refused network is removed"
        );
        for session in made_of(&engine, "session") {
            assert_eq!(session["HostConfig"]["NetworkMode"], "sealskin");
        }
        assert!(
            made_of(&engine, "helper")
                .iter()
                .all(|helper| helper["Cmd"][0] != "route"),
            "the sessions are not routed"
        );
    }

    #[tokio::test]
    async fn an_engine_that_cannot_make_the_dummy_link_keeps_sessions_on_the_servers_network() {
        let engine = Shared::default();
        servers_network(&engine);
        // The kernel's answer for a link of the kind `dummy` it does not have, as Docker passes it on.
        engine.lock().expect("not poisoned").network_refused = Some("operation not supported");
        let _engine = engine_stand(&engine).await;
        launched_twice(&engine, "10.245.0.0/16").await;
        let engine = engine.lock().expect("not poisoned");
        assert!(engine.made.is_empty(), "tried once");
        let sessions = made_of(&engine, "session");
        assert_eq!(sessions.len(), 2);
        for session in sessions {
            assert_eq!(session["HostConfig"]["NetworkMode"], "sealskin");
        }
    }

    #[tokio::test]
    async fn a_network_that_fails_once_takes_no_later_session_off_a_network_of_its_own() {
        const BUSY: &str = "failed to create the macvlan port: device or resource busy";
        let engine = Shared::default();
        servers_network(&engine);
        engine.lock().expect("not poisoned").join_refused = Some(BUSY);
        let _engine = engine_stand(&engine).await;
        let (port, socket) = kept_port();
        let pool = "10.246.0.0/16";
        engine.lock().expect("not poisoned").serve = Some(socket);
        let spec = spec(port, json!({}), None);
        match launched_from(SESSION, &spec, container_host(), pool).await {
            Err(LaunchError::Refused(_, why)) => assert_eq!(why, BUSY),
            _ => panic!("a launch without its network goes on beside the others' sessions"),
        }
        assert!(made_of(&engine.lock().expect("not poisoned"), "session").is_empty());
        launched_from(SESSION, &spec, container_host(), pool)
            .await
            .map_err(|_| "refused")
            .expect("launched");
        let engine = engine.lock().expect("not poisoned");
        assert_eq!(
            made_of(&engine, "session")[0]["HostConfig"]["NetworkMode"],
            networks::name_of(SESSION).as_str()
        );
    }

    #[tokio::test]
    async fn a_launch_that_fails_removes_the_network_it_made() {
        let engine = Shared::default();
        servers_network(&engine);
        engine.lock().expect("not poisoned").refuse_create = Some("no".into());
        let _engine = engine_stand(&engine).await;
        let failed = async {
            launched_from(
                SESSION,
                &spec(free_port(), json!({}), None),
                container_host(),
                "10.232.0.0/16",
            )
            .await
        }
        .await;
        assert!(failed.is_err());
        let engine = engine.lock().expect("not poisoned");
        assert_eq!(engine.made.len(), 1);
        assert!(!engine.networks.contains_key(&networks::name_of(SESSION)));
    }

    #[tokio::test]
    async fn a_sessions_networks_go_with_its_last_running_container() {
        let engine = Shared::default();
        let own = networks::name_of(SESSION);
        let vpn = networks::vpn_name(SESSION, "5290d3bca48e");
        {
            let mut engine = engine.lock().expect("not poisoned");
            engine.session_of = SESSION.into();
            for name in [&own, &vpn] {
                engine.networks.insert(
                    name.clone(),
                    json!({ "Name": name, "Containers": { "c1": { "Name": "sealskin-0123abcd-aaaaaa" }, "sealskin": { "Name": "sealskin" } } }),
                );
            }
            engine.networks.insert(
                networks::name_of("someone-else"),
                json!({ "Name": networks::name_of("someone-else"), "Containers": {} }),
            );
        }
        let _engine = engine_stand(&engine).await;
        async {
            let client = client().await.expect("the stand-in");
            networks::release(&client, &container_host(), SESSION)
                .await
                .expect("released");
            assert_eq!(
                engine.lock().expect("not poisoned").networks.len(),
                3,
                "a room's container still runs"
            );
            engine.lock().expect("not poisoned").status = "exited".into();
            networks::release(&client, &container_host(), SESSION)
                .await
                .expect("released");
        }
        .await;
        let engine = engine.lock().expect("not poisoned");
        let left: Vec<&String> = engine.networks.keys().collect();
        assert_eq!(left, [&networks::name_of("someone-else")]);
        assert!(
            engine
                .leaves
                .iter()
                .any(|(_, body)| body["Container"] == "c1")
        );
    }

    #[tokio::test]
    async fn reconcile_joins_the_server_and_the_router_again_and_removes_what_nothing_uses() {
        let engine = Shared::default();
        servers_network(&engine);
        let created = epoch("2026-01-01T00:00:00Z").expect("a time");
        {
            let mut engine = engine.lock().expect("not poisoned");
            engine.session_of = "live".into();
            for (name, members, at) in [
                (
                    networks::name_of("live"),
                    json!({ "c1": { "Name": "sealskin-live" } }),
                    "2026-01-01T00:00:00Z",
                ),
                (
                    networks::vpn_name("live", "k"),
                    json!({ "c1": { "Name": "sealskin-live" } }),
                    "2026-01-01T00:00:00Z",
                ),
                (networks::name_of("gone"), json!({}), "2026-01-01T00:00:00Z"),
                (networks::name_of("new"), json!({}), "2026-01-01T00:03:10Z"),
                ("other".to_owned(), json!({}), "2026-01-01T00:00:00Z"),
            ] {
                engine.networks.insert(
                    name.clone(),
                    json!({
                        "Name": name, "Containers": members, "Created": at,
                        "IPAM": { "Config": [{ "Subnet": "10.232.0.32/27" }] },
                    }),
                );
            }
        }
        let _engine = engine_stand(&engine).await;
        async {
            let client = client().await.expect("the stand-in");
            networks::reconcile(
                &client,
                &container_host(),
                &router("10.232.0.0/16"),
                created + 200.0,
            )
            .await
            .expect("reconciled");
        }
        .await;
        let engine = engine.lock().expect("not poisoned");
        let left: Vec<&String> = engine
            .networks
            .keys()
            .filter(|name| *name != "sealskin")
            .collect();
        assert_eq!(
            left,
            [
                &networks::name_of("live"),
                &networks::vpn_name("live", "k"),
                &networks::name_of("new"),
                &"other".to_owned()
            ]
        );
        let joins: Vec<(&str, &Value)> = engine
            .joins
            .iter()
            .map(|(network, body)| (network.as_str(), &body["Container"]))
            .collect();
        assert_eq!(
            joins,
            [
                (networks::name_of("live").as_str(), &json!("sealskin")),
                (networks::name_of("live").as_str(), &json!(ROUTER)),
                (networks::vpn_name("live", "k").as_str(), &json!("sealskin")),
            ],
            "a VPN session's network gets no router"
        );
        assert_eq!(
            engine.joins[1].1["EndpointConfig"]["IPAMConfig"]["IPv4Address"],
            "10.232.0.34"
        );
    }

    #[tokio::test]
    async fn the_router_goes_with_the_last_network_and_is_made_anew_from_a_new_image() {
        let engine = Shared::default();
        servers_network(&engine);
        {
            let mut engine = engine.lock().expect("not poisoned");
            engine.routers.insert(
                ROUTER.into(),
                json!({ "Id": ROUTER, "State": { "Running": true, "Health": { "Status": "healthy" } }, "Config": { "Image": "sealskin-vpn:old" } }),
            );
            engine.session_of = "live".into();
            engine.networks.insert(
                networks::name_of("live"),
                json!({ "Name": networks::name_of("live"), "Containers": { "c1": { "Name": "sealskin-live" }, ROUTER: { "Name": ROUTER }, "sealskin": { "Name": "sealskin" } },
                        "Created": "2026-01-01T00:00:00Z", "IPAM": { "Config": [{ "Subnet": "10.232.0.0/27" }] } }),
            );
        }
        let _engine = engine_stand(&engine).await;
        async {
            let client = client().await.expect("the stand-in");
            let now = epoch("2026-01-01T01:00:00Z").expect("a time");
            networks::reconcile(&client, &container_host(), &router("10.232.0.0/16"), now)
                .await
                .expect("reconciled");
            {
                let engine = engine.lock().expect("not poisoned");
                assert_eq!(
                    engine.routers[ROUTER]["Config"]["Image"], ROUTER_IMAGE,
                    "made anew"
                );
                assert_eq!(engine.joins[0].1["Container"], ROUTER, "and joined again");
            }
            engine.lock().expect("not poisoned").status = "exited".into();
            networks::reconcile(&client, &container_host(), &router("10.232.0.0/16"), now)
                .await
                .expect("reconciled");
        }
        .await;
        let engine = engine.lock().expect("not poisoned");
        assert!(engine.routers.is_empty(), "no session is left to route");
        assert!(!engine.networks.contains_key(&networks::name_of("live")));
    }

    #[tokio::test]
    async fn a_router_that_stopped_is_taken_off_a_network_that_goes_and_made_anew_where_it_was_not()
    {
        let engine = Shared::default();
        servers_network(&engine);
        let stopped = json!({ "Id": ROUTER, "State": { "Running": false, "Status": "exited" }, "Config": { "Image": ROUTER_IMAGE } });
        {
            let mut engine = engine.lock().expect("not poisoned");
            engine.routers.insert(ROUTER.into(), stopped);
            engine.session_of = "live".into();
            for (session, member) in [("live", "sealskin-live"), ("ended", "sealskin")] {
                let name = networks::name_of(session);
                engine.networks.insert(
                    name.clone(),
                    json!({ "Name": name, "Containers": { "c1": { "Name": member } }, "Created": "2026-01-01T00:00:00Z", "IPAM": { "Config": [{ "Subnet": "10.232.0.0/27" }] } }),
                );
            }
            // As Docker refuses one whose network went while it was down.
            engine.start_refused =
                Some("failed to set up container networking: network 1f not found".into());
        }
        let _engine = engine_stand(&engine).await;
        let client = client().await.expect("the stand-in");
        networks::release(&client, &container_host(), "ended")
            .await
            .expect("released");
        assert!(
            engine
                .lock()
                .expect("not poisoned")
                .leaves
                .iter()
                .any(|(name, body)| *name == networks::name_of("ended")
                    && body["Container"] == ROUTER)
        );
        let now = epoch("2026-01-01T01:00:00Z").expect("a time");
        networks::reconcile(&client, &container_host(), &router("10.232.0.0/16"), now)
            .await
            .expect("reconciled");
        let engine = engine.lock().expect("not poisoned");
        assert_eq!(engine.routers[ROUTER]["State"]["Running"], true);
        assert!(
            engine
                .joins
                .iter()
                .any(|(_, body)| body["Container"] == ROUTER)
        );
    }

    #[tokio::test]
    async fn a_router_and_a_resolver_that_ended_are_started_again() {
        let engine = Shared::default();
        servers_network(&engine);
        let (port, socket) = kept_port();
        engine.lock().expect("not poisoned").serve = Some(socket);
        let _engine = engine_stand(&engine).await;
        let client = client().await.expect("the stand-in");
        let (host, pool) = (container_host(), router("10.232.0.0/16"));
        let spec = spec(port, json!({ "dns": ["9.9.9.9"] }), None);
        let _launched = launched_from(SESSION, &spec, container_host(), pool.pool)
            .await
            .map_err(|_| "refused")
            .expect("launched");
        let resolver = networks::resolver_name(SESSION, &["9.9.9.9".to_owned()]);
        let made = [ROUTER.to_owned(), resolver];
        assert_eq!(
            engine.lock().expect("not poisoned").policies,
            made.clone().map(|name| (name, json!("no"))),
            "the engine starts neither again"
        );
        assert!(!networks::ended(&client, &host, &pool).await);
        {
            let mut engine = engine.lock().expect("not poisoned");
            for name in &made {
                engine.routers[name]["State"] = json!({ "Status": "exited", "Running": false });
                // An inspection of a network shows the containers that run.
                if let Value::Object(members) =
                    &mut engine.networks[&networks::name_of(SESSION)]["Containers"]
                {
                    members.shift_remove(name);
                }
            }
        }
        assert!(networks::ended(&client, &host, &pool).await);
        networks::reconcile(&client, &host, &pool, crate::running::now())
            .await
            .expect("reconciled");
        assert!(!networks::ended(&client, &host, &pool).await);
        let engine = engine.lock().expect("not poisoned");
        for name in &made {
            assert_eq!(engine.routers[name]["State"]["Running"], true, "{name}");
        }
        assert_eq!(
            made_of(&engine, "router").len(),
            1,
            "started, not made anew"
        );
        assert_eq!(made_of(&engine, "resolver").len(), 1);
    }

    #[tokio::test]
    async fn the_router_and_the_resolvers_are_no_instances_of_a_session() {
        let engine = Shared::default();
        servers_network(&engine);
        let (port, socket) = kept_port();
        engine.lock().expect("not poisoned").serve = Some(socket);
        let mut spec = spec(port, json!({}), None);
        spec.app_config["provider_config"]["docker_overrides"] = json!({ "dns": ["9.9.9.9"] });
        let running = engine_stand(&engine).await;
        let session = "0a11ab1e-4567-89ef-0123-456789abcdef";
        let launched = launched_from(session, &spec, container_host(), "10.232.0.0/16")
            .await
            .map_err(|_| "refused")
            .expect("launched");
        drop(running);
        // The containers the launch made, listed and inspected with the labels it gave them.
        let made: Vec<(String, Value)> = {
            let engine = engine.lock().expect("not poisoned");
            engine
                .created
                .iter()
                .filter(|(name, _)| !name.is_empty())
                .cloned()
                .collect()
        };
        assert_eq!(made.len(), 3, "a session, its resolver, and the router");
        let _engine = stand_in::start(stand_in::Engine {
            on_call: Some(Box::new(move |call| {
                if call.path == "/containers/json" {
                    let ids: Vec<Value> = made.iter().map(|(id, _)| json!({ "Id": id })).collect();
                    return Some(Reply::Json(200, Value::Array(ids)));
                }
                let id = call.path.strip_prefix("/containers/")?.strip_suffix("/json")?;
                let (_, body) = made.iter().find(|(name, _)| name == id)?;
                Some(Reply::Json(
                    200,
                    json!({ "Id": id, "Created": "2026-01-01T00:00:00Z", "Config": { "Labels": body["Labels"] } }),
                ))
            })),
            ..stand_in::Engine::default()
        })
        .await;
        let owned = managed_instances("sealskin").await.expect("listed");
        assert!(owned.is_empty(), "its launch is under way: {owned:?}");
        drop(launched);
        let owned = managed_instances("sealskin").await.expect("listed");
        assert_eq!(owned.len(), 1, "the session's alone: {owned:?}");
    }

    #[tokio::test]
    async fn a_router_the_engine_still_makes_for_an_earlier_launch_is_waited_for() {
        let engine = Shared::default();
        servers_network(&engine);
        let (port, socket) = kept_port();
        {
            let mut engine = engine.lock().expect("not poisoned");
            engine.router_held = 2;
            engine.serve = Some(socket);
        }
        let _engine = engine_stand(&engine).await;
        let spec = spec(port, json!({}), None);
        let launched = launched_from(SESSION, &spec, container_host(), "10.232.0.0/16").await;
        if let Err(LaunchError::Refused(_, why) | LaunchError::Failed(why)) = &launched {
            panic!("{why}");
        }
        let engine = engine.lock().expect("not poisoned");
        assert_eq!(engine.routers.len(), 1);
        assert!(!engine.removed.iter().any(|path| path.contains("router")));
    }

    #[tokio::test]
    async fn a_router_is_checked_from_here_where_the_engine_looks_late() {
        // The engine's API, its answers that call the router starting -> the checks run from here.
        for (api, starting, checks) in [("1.43", 1000, 2), ("1.44", 2, 0)] {
            let engine = Shared::default();
            servers_network(&engine);
            let (port, socket) = kept_port();
            {
                let mut engine = engine.lock().expect("not poisoned");
                engine.slow_router = starting;
                engine.serve = Some(socket);
            }
            let running = engine_stand(&engine).await;
            running.held().api = api;
            running.held().failing_commands = 1;
            let spec = spec(port, json!({}), None);
            let launched = launched_from(SESSION, &spec, container_host(), "10.232.0.0/16").await;
            if let Err(LaunchError::Refused(_, why) | LaunchError::Failed(why)) = &launched {
                panic!("{api}: {why}");
            }
            let checked = running.held().commands.clone();
            assert_eq!(
                checked,
                vec![json!(["sealskin-vpn", "health"]); checks],
                "{api}"
            );
        }
    }

    #[tokio::test]
    async fn a_reconcile_leaves_the_router_a_launch_waits_for() {
        let engine = Shared::default();
        servers_network(&engine);
        let (port, socket) = kept_port();
        {
            let mut engine = engine.lock().expect("not poisoned");
            engine.slow_router = 2;
            engine.serve = Some(socket);
        }
        let _engine = engine_stand(&engine).await;
        let made = || !engine.lock().expect("not poisoned").routers.is_empty();
        let pass = async {
            while !made() {
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
            let client = client().await.expect("the stand-in");
            let pool = router("10.232.0.0/16");
            networks::reconcile(&client, &container_host(), &pool, crate::running::now()).await
        };
        let spec = spec(port, json!({}), None);
        let launch = launched_from(SESSION, &spec, container_host(), "10.232.0.0/16");
        let (launched, reconciled) = tokio::join!(launch, pass);
        reconciled.expect("reconciled");
        if let Err(LaunchError::Refused(_, why)) = &launched {
            panic!("{why}");
        }
        assert!(launched.is_ok());
        assert!(made(), "the session's router stays");
    }

    #[tokio::test]
    async fn a_reconcile_leaves_the_network_of_a_launch_whose_image_is_still_pulled() {
        let engine = Shared::default();
        servers_network(&engine);
        let (port, socket) = kept_port();
        let gate = Arc::new(tokio::sync::Semaphore::new(0));
        {
            let mut engine = engine.lock().expect("not poisoned");
            engine.absent = Some(Arc::clone(&gate));
            engine.serve = Some(socket);
        }
        let _engine = engine_stand(&engine).await;
        let pass = async {
            while engine.lock().expect("not poisoned").pulls == 0 {
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
            let client = client().await.expect("the stand-in");
            // The stand-in's networks are made at the start of 2026: ten minutes into the pull.
            let now = epoch("2026-01-01T00:10:00Z").expect("a time");
            let done =
                networks::reconcile(&client, &container_host(), &router("10.232.0.0/16"), now)
                    .await;
            gate.add_permits(1);
            done
        };
        let spec = spec(port, json!({}), None);
        let session = "7e57abcd-4567-89ef-0123-456789abcdef";
        let launch = launched_from(session, &spec, container_host(), "10.232.0.0/16");
        let (launched, reconciled) = tokio::join!(launch, pass);
        reconciled.expect("reconciled");
        if let Err(LaunchError::Refused(_, why) | LaunchError::Failed(why)) = &launched {
            panic!("{why}");
        }
        assert!(networks::is_launching(session), "until it is recorded");
        drop(launched);
        assert!(!networks::is_launching(session), "done");
    }

    #[tokio::test]
    async fn a_gateway_image_from_before_the_router_is_pulled_again_once() {
        let engine = Shared::default();
        servers_network(&engine);
        engine.lock().expect("not poisoned").old_image = true;
        let _engine = engine_stand(&engine).await;
        let client = client().await.expect("the stand-in");
        let pool = networks::Router {
            image: "sealskin-vpn:earlier",
            registry_auth_path: "",
            pool: "10.232.0.0/16",
        };
        networks::reconcile(&client, &container_host(), &pool, 0.0)
            .await
            .expect("reconciled");
        assert!(
            host_routes(&engine.lock().expect("not poisoned")).is_empty(),
            "an image without the router is not asked to remove its route"
        );
        for _ in 0..2 {
            crate::vpn::gateways::ensure_image(&client, pool.image, "")
                .await
                .expect("used as it is");
        }
        assert_eq!(engine.lock().expect("not poisoned").pulls, 1);
    }

    #[tokio::test]
    async fn a_launch_says_that_the_gateway_image_is_an_earlier_releases() {
        let engine = Shared::default();
        servers_network(&engine);
        {
            let mut engine = engine.lock().expect("not poisoned");
            engine.old_image = true;
            engine.falling_router = true;
        }
        let _engine = engine_stand(&engine).await;
        let spec = spec(free_port(), json!({}), None);
        // The second finds the router there, which the engine calls running.
        for _ in 0..2 {
            match launched_from(SESSION, &spec, container_host(), "10.247.0.0/16").await {
                Err(LaunchError::Refused(_, why)) => assert!(
                    why.contains(ROUTER_IMAGE) && why.contains("an earlier release's"),
                    "{why}"
                ),
                Err(LaunchError::Failed(why)) => panic!("{why}"),
                Ok(_) => panic!("a session without a router started"),
            }
        }
        let engine = engine.lock().expect("not poisoned");
        assert!(engine.made.is_empty() && made_of(&engine, "session").is_empty());
    }

    #[tokio::test]
    async fn a_router_that_falls_on_a_slow_engine_is_not_waited_for_to_the_end() {
        // Whether the image has no router, what it prints -> what the launch is told.
        for (old_image, printed, told) in [
            (true, None, "an earlier release's"),
            (
                false,
                Some("netlink: Error: cache initialization failed: Invalid argument"),
                "this host's kernel has no nftables",
            ),
        ] {
            let engine = Shared::default();
            servers_network(&engine);
            {
                let mut engine = engine.lock().expect("not poisoned");
                engine.old_image = old_image;
                engine.helpers_fail = printed;
                engine.falling_router = true;
                engine.slow_falls = Some(0);
            }
            let _engine = engine_stand(&engine).await;
            let spec = spec(free_port(), json!({}), None);
            let asked = std::time::Instant::now();
            match launched_from(SESSION, &spec, container_host(), "10.248.0.0/16").await {
                Err(LaunchError::Refused(_, why)) => assert!(why.contains(told), "{why}"),
                Err(LaunchError::Failed(why)) => panic!("{why}"),
                Ok(_) => panic!("a session without a router started"),
            }
            assert!(asked.elapsed().as_secs() < 15, "{:?}", asked.elapsed());
        }
    }

    /// The `hostroute` helpers run, by their command.
    fn host_routes(engine: &Engine) -> Vec<Value> {
        made_of(engine, "helper")
            .into_iter()
            .filter(|helper| helper["Cmd"][0] == "hostroute")
            .inspect(|helper| {
                assert_eq!(helper["HostConfig"]["NetworkMode"], "host");
                assert_eq!(helper["HostConfig"]["CapAdd"], json!(["NET_ADMIN"]));
                assert_eq!(helper["Image"], ROUTER_IMAGE);
                assert_eq!(helper["Labels"][INSTANCE_LABEL], "sealskin");
            })
            .map(|helper| helper["Cmd"].clone())
            .collect()
    }

    #[tokio::test]
    async fn the_host_routes_the_sessions_range_through_the_router_until_it_goes() {
        let engine = Shared::default();
        servers_network(&engine);
        {
            let mut engine = engine.lock().expect("not poisoned");
            engine.session_of = "live".into();
            engine.networks.insert(
                networks::name_of("live"),
                json!({ "Name": networks::name_of("live"), "Containers": { "c1": { "Name": "sealskin-live" }, "sealskin": { "Name": "sealskin" } },
                        "Created": "2026-01-01T00:00:00Z", "IPAM": { "Config": [{ "Subnet": "10.240.0.0/27" }] } }),
            );
        }
        let _engine = engine_stand(&engine).await;
        async {
            let client = client().await.expect("the stand-in");
            let now = epoch("2026-01-01T01:00:00Z").expect("a time");
            let pool = router("10.240.0.0/16");
            for _ in 0..2 {
                networks::reconcile(&client, &container_host(), &pool, now)
                    .await
                    .expect("reconciled");
            }
            assert_eq!(
                host_routes(&engine.lock().expect("not poisoned")),
                [json!(["hostroute", "add", "10.240.0.0/16", "172.18.0.9"])],
                "set once, through the router's address on the server's network"
            );
            engine.lock().expect("not poisoned").status = "exited".into();
            networks::reconcile(&client, &container_host(), &pool, now)
                .await
                .expect("reconciled");
            // A server that starts after a crash finds no router, and takes a route it left away.
            networks::reconcile(&client, &container_host(), &router("10.241.0.0/16"), now)
                .await
                .expect("reconciled");
        }
        .await;
        let engine = engine.lock().expect("not poisoned");
        assert!(engine.routers.is_empty());
        assert_eq!(
            host_routes(&engine),
            [
                json!(["hostroute", "add", "10.240.0.0/16", "172.18.0.9"]),
                json!(["hostroute", "del", "10.240.0.0/16", "172.18.0.9"]),
                json!(["hostroute", "del", "10.241.0.0/16", "172.18.0.0/16"]),
            ],
            "the route goes with the router"
        );
    }

    #[tokio::test]
    async fn the_hosts_route_goes_with_the_router_where_the_range_was_taken_out() {
        let engine = Shared::default();
        servers_network(&engine);
        {
            let mut engine = engine.lock().expect("not poisoned");
            engine.session_of = "live".into();
            engine.networks.insert(
                networks::name_of("live"),
                json!({ "Name": networks::name_of("live"), "Containers": { "c1": { "Name": "sealskin-live" }, "sealskin": { "Name": "sealskin" } },
                        "Created": "2026-01-01T00:00:00Z", "IPAM": { "Config": [{ "Subnet": "10.227.0.0/27" }] } }),
            );
        }
        let _engine = engine_stand(&engine).await;
        let client = client().await.expect("the stand-in");
        let now = epoch("2026-01-01T01:00:00Z").expect("a time");
        let reconcile = async |range: &str| {
            networks::reconcile(&client, &container_host(), &router(range), now)
                .await
                .expect("reconciled");
        };
        let dropped = || -> Vec<Value> {
            made_of(&engine.lock().expect("not poisoned"), "helper")
                .into_iter()
                .filter(|helper| helper["Cmd"][0] == "sh")
                .collect()
        };
        reconcile("10.227.0.0/16").await;
        reconcile("").await;
        assert!(dropped().is_empty(), "its session still runs");
        {
            let mut engine = engine.lock().expect("not poisoned");
            engine.status = "exited".into();
            engine.helpers_fail = Some("no route today");
        }
        reconcile("").await;
        assert_eq!(dropped().len(), 1);
        assert!(
            !engine.lock().expect("not poisoned").routers.is_empty(),
            "the router's address tells the route until it is gone"
        );
        {
            let mut engine = engine.lock().expect("not poisoned");
            engine.helpers_fail = None;
            engine.helpers_print = Some("10.227.0.0/16\n");
        }
        for _ in 0..2 {
            reconcile("").await;
        }
        let dropped = dropped();
        assert_eq!(dropped.len(), 2, "not once the router is gone");
        assert_eq!(dropped[1]["Cmd"][4], "172.18.0.9");
        assert_eq!(dropped[1]["HostConfig"]["NetworkMode"], "host");
        assert_eq!(dropped[1]["HostConfig"]["CapAdd"], json!(["NET_ADMIN"]));
        assert!(engine.lock().expect("not poisoned").routers.is_empty());
    }

    #[tokio::test]
    async fn a_launch_says_why_its_image_could_not_be_pulled() {
        let why = "no matching manifest for linux/arm64/v8 in the manifest list entries";
        let _engine = stand_in::start(stand_in::Engine {
            on_call: Some(Box::new(move |call| {
                (call.path.starts_with("/images/"))
                    .then(|| Reply::Json(404, json!({ "message": why })))
            })),
            ..stand_in::Engine::default()
        })
        .await;
        let spec = spec(free_port(), json!({}), None);
        let Err(LaunchError::Refused(status, told)) =
            launched_from(SESSION, &spec, host(), "").await
        else {
            panic!("not told");
        };
        assert_eq!(status, hyper::StatusCode::BAD_GATEWAY);
        assert_eq!(
            told,
            format!("The image img:latest could not be pulled: {why}")
        );
    }

    #[tokio::test]
    async fn a_link_taken_down_under_a_session_is_raised_again() {
        let engine = Shared::default();
        servers_network(&engine);
        {
            let mut engine = engine.lock().expect("not poisoned");
            engine.session_of = "live".into();
            for (session, id, container) in [
                ("live", "0123456789abcdef", "c1"),
                ("fine", "fedcba9876543210", "c2"),
            ] {
                engine.networks.insert(
                    networks::name_of(session),
                    json!({ "Name": networks::name_of(session), "Id": id, "Driver": "macvlan",
                            "Containers": { container: { "Name": format!("sealskin-{session}") }, "sealskin": { "Name": "sealskin" } },
                            "Created": "2026-01-01T00:00:00Z", "IPAM": { "Config": [{ "Subnet": "10.228.0.0/27" }] } }),
                );
            }
        }
        let _engine = engine_stand(&engine).await;
        let client = client().await.expect("the stand-in");
        let (host, pool) = (container_host(), router("10.228.0.0/16"));
        let now = epoch("2026-01-01T01:00:00Z").expect("a time");
        // A full queue leaves a connection without an answer, as a link that is down does; a port
        // nobody listens on refuses it, as that of an application still starting.
        let socket = tokio::net::TcpSocket::new_v4().expect("a socket");
        socket
            .bind("127.0.0.1:0".parse().expect("an address"))
            .expect("a port");
        let listener = socket.listen(0).expect("listening");
        let silent = listener.local_addr().expect("an address");
        let _queued = tokio::net::TcpStream::connect(silent)
            .await
            .expect("the one it holds");
        let refusing = std::net::SocketAddr::from(([127, 0, 0, 1], free_port()));
        let sessions = || vec![("live".to_owned(), silent), ("fine".to_owned(), refusing)];
        let looks = || -> Vec<Value> {
            made_of(&engine.lock().expect("not poisoned"), "helper")
                .into_iter()
                .filter(|helper| helper["Cmd"][0] == "sh")
                .collect()
        };
        // The links a look raises, pass after pass -> the looks so far. The link goes down again
        // before the session answered; then it is up, and the session silent for another reason.
        let link = "dm-0123456789ab\n";
        for (pass, (raised, looked)) in [(link, 1), (link, 2), ("", 3), ("", 3)]
            .into_iter()
            .enumerate()
        {
            engine.lock().expect("not poisoned").helpers_print = Some(raised);
            networks::raise_links(&client, &host, &pool, sessions())
                .await
                .expect("looked at");
            networks::reconcile(&client, &host, &pool, now)
                .await
                .expect("reconciled");
            assert_eq!(looks().len(), looked, "after pass {pass}");
        }
        let raised = looks();
        assert_eq!(raised[0]["HostConfig"]["NetworkMode"], "host");
        assert_eq!(raised[0]["HostConfig"]["CapAdd"], json!(["NET_ADMIN"]));
        assert_eq!(raised[0]["Cmd"][4], "dm-0123456789ab");
        assert_eq!(raised[0]["Cmd"].as_array().map(Vec::len), Some(5));
    }

    #[tokio::test]
    async fn a_launch_raises_the_link_taken_down_while_the_session_starts() {
        let engine = Shared::default();
        servers_network(&engine);
        engine.lock().expect("not poisoned").helpers_print = Some("");
        let _engine = engine_stand(&engine).await;
        // A full queue leaves a connection without an answer, as a link that is down does.
        let (port, socket) = kept_port();
        let listener = socket.listen(0).expect("listening");
        let silent = listener.local_addr().expect("an address");
        let _queued = tokio::net::TcpStream::connect(silent)
            .await
            .expect("the one it holds");
        let raised = async {
            loop {
                let helpers = made_of(&engine.lock().expect("not poisoned"), "helper");
                if let Some(look) = helpers.into_iter().find(|helper| helper["Cmd"][0] == "sh") {
                    return look;
                }
                tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            }
        };
        let spec = spec(port, json!({}), None);
        let look = tokio::select! {
            _ = launched_from(SESSION, &spec, container_host(), "10.232.0.0/16") => None,
            look = raised => Some(look),
        };
        let look = look.expect("its link is looked at before the launch gives up");
        assert_eq!(look["HostConfig"]["NetworkMode"], "host");
        assert_eq!(look["Cmd"][4], "dm-sealskin-ses");
    }

    #[tokio::test]
    async fn a_route_the_engine_may_not_set_is_left_out() {
        // What the helper says -> how often three passes ask it.
        for (range, why, asked) in [
            (
                "10.231.0.0/16",
                "RTNETLINK answers: Operation not permitted",
                1,
            ),
            ("10.230.0.0/16", "the host already routes it otherwise", 3),
        ] {
            let engine = Shared::default();
            servers_network(&engine);
            {
                let mut engine = engine.lock().expect("not poisoned");
                engine.helpers_fail = Some(why);
                engine.session_of = "live".into();
                engine.networks.insert(
                    networks::name_of("live"),
                    json!({ "Name": networks::name_of("live"), "Containers": { "c1": { "Name": "sealskin-live" }, "sealskin": { "Name": "sealskin" } },
                            "Created": "2026-01-01T00:00:00Z", "IPAM": { "Config": [{ "Subnet": range.replace("/16", "/27") }] } }),
                );
            }
            let _engine = engine_stand(&engine).await;
            let client = client().await.expect("the stand-in");
            let now = epoch("2026-01-01T01:00:00Z").expect("a time");
            for _ in 0..3 {
                networks::reconcile(&client, &container_host(), &router(range), now)
                    .await
                    .expect("reconciled");
            }
            let routes = host_routes(&engine.lock().expect("not poisoned"));
            assert_eq!(routes.len(), asked, "{why}: {routes:?}");
        }
    }

    #[tokio::test]
    async fn docker_session_containers_are_named_after_the_session() {
        let engine = Shared::default();
        let _engine = engine_stand(&engine).await;
        async {
            for _ in 0..2 {
                let (port, socket) = kept_port();
                engine.lock().expect("not poisoned").serve = Some(socket);
                launched(SESSION, &spec(port, json!({}), None), None)
                    .await
                    .map_err(|_| "refused")
                    .expect("launched");
            }
        }
        .await;
        let names: Vec<String> = engine
            .lock()
            .expect("not poisoned")
            .created
            .iter()
            .map(|(name, _)| name.clone())
            .collect();
        let pattern = regex::Regex::new("^sealskin-0123abcd-[0-9a-f]{6}$").expect("a pattern");
        assert!(names.iter().all(|name| pattern.is_match(name)), "{names:?}");
        assert_ne!(names[0], names[1]);
    }

    #[tokio::test]
    async fn a_session_started_again_is_routed_again() {
        let route = json!(["route", "10.232.0.2"]);
        let names =
            |resolver: &str| json!(["sh", "-c", ROUTE_AND_NAMES, "sh", "10.232.0.2", resolver]);
        // A session behind the router with two applications of a room, one behind a VPN gateway,
        // and one with a resolver of its own on an engine that asks none.
        for (network, members, release, dns, wanted) in [
            (
                networks::name_of("live"),
                &["c1", "c2"][..],
                "",
                json!([]),
                route.clone(),
            ),
            (
                networks::vpn_name("live", "key"),
                &["c3"][..],
                "",
                json!([]),
                route,
            ),
            (
                networks::name_of("live"),
                &["c4"][..],
                "25.0.5",
                json!(["10.232.0.3"]),
                names("10.232.0.3"),
            ),
        ] {
            let engine = Shared::default();
            servers_network(&engine);
            {
                let mut engine = engine.lock().expect("not poisoned");
                engine.session_of = "live".into();
                engine.dns = dns;
                let mut on = json!({ "sealskin": { "Name": "sealskin" } });
                for id in members {
                    on[id] = json!({ "Name": format!("sealskin-live-{id}") });
                }
                engine.networks.insert(
                    network.clone(),
                    json!({ "Name": network, "Containers": on, "Created": "2026-01-01T00:00:00Z",
                            "IPAM": { "Config": [{ "Subnet": "10.232.0.0/27" }] } }),
                );
            }
            let running = engine_stand(&engine).await;
            running.held().release = release;
            let client = client().await.expect("the stand-in");
            // When the containers were started -> how often they are routed, all passes together.
            for (started, routed) in [
                ("2026-01-01T00:00:01Z", 0),
                ("2026-01-01T00:20:00Z", 1),
                ("2026-01-01T00:20:00Z", 1),
                ("2026-01-01T00:40:00Z", 2),
            ] {
                engine.lock().expect("not poisoned").started = started;
                let now = epoch("2026-01-01T01:00:00Z").expect("a time");
                networks::reconcile(&client, &container_host(), &router("10.232.0.0/16"), now)
                    .await
                    .expect("reconciled");
                let helpers = made_of(&engine.lock().expect("not poisoned"), "helper");
                for id in members {
                    let within = format!("container:{id}0000000000");
                    let set: Vec<&Value> = helpers
                        .iter()
                        .filter(|helper| helper["HostConfig"]["NetworkMode"] == within.as_str())
                        .map(|helper| &helper["Cmd"])
                        .collect();
                    assert_eq!(set, vec![&wanted; routed], "{id} started at {started}");
                }
            }
        }
    }

    #[tokio::test]
    async fn a_session_on_the_hosts_network_is_reached_at_the_hosts_address() {
        let engine = Shared::default();
        let _engine = engine_stand(&engine).await;
        async {
            engine.lock().expect("not poisoned").host_network = true;
            let (port, socket) = kept_port();
            engine.lock().expect("not poisoned").serve = Some(socket);
            let host_mode = spec(port, json!({ "network_mode": "host" }), None);
            let instance = launched(SESSION, &host_mode, Some("sealskin"))
                .await
                .map_err(|_| "refused")
                .expect("launched");
            assert_eq!(
                (instance.ip.as_str(), instance.port.clone()),
                ("127.0.0.1", json!(port))
            );
            let body = engine.lock().expect("not poisoned").created[0].1.clone();
            assert_eq!(body["HostConfig"]["NetworkMode"], "host");
            assert!(body.get("NetworkingConfig").is_none());
            // Its port taken on the host: refused, and no container made.
            let taken = std::net::TcpListener::bind("127.0.0.1:0").expect("a port");
            let taken_port = taken.local_addr().expect("an address").port();
            let refused = launched(
                SESSION,
                &spec(taken_port, json!({ "network_mode": "host" }), None),
                Some("sealskin"),
            )
            .await;
            assert!(matches!(
                refused,
                Err(LaunchError::Refused(status, _)) if status == hyper::StatusCode::CONFLICT
            ));
            assert_eq!(engine.lock().expect("not poisoned").created.len(), 1);
            drop(taken);
            engine.lock().expect("not poisoned").host_network = false;
            let (port, socket) = kept_port();
            engine.lock().expect("not poisoned").serve = Some(socket);
            launched(SESSION, &spec(port, json!({}), None), Some("sealskin"))
                .await
                .map_err(|_| "refused")
                .expect("launched");
            let body = engine.lock().expect("not poisoned").created[1].1.clone();
            assert_eq!(body["HostConfig"]["NetworkMode"], "sealskin");
        }
        .await;
    }

    #[tokio::test]
    async fn launches_on_the_hosts_network_take_its_port_one_at_a_time() {
        let engine = Shared::default();
        let _engine = engine_stand(&engine).await;
        engine.lock().expect("not poisoned").host_network = true;
        async {
            for (overrides, network) in [
                (json!({ "network_mode": "host" }), "sealskin"),
                (json!({}), "host"),
            ] {
                let (port, socket) = kept_port();
                engine.lock().expect("not poisoned").serve = Some(socket);
                let both = spec(port, overrides, None);
                let (first, second) = tokio::join!(
                    launched(SESSION, &both, Some(network)),
                    launched("4567abcd-4567-89ef-0123-456789abcdef", &both, Some(network)),
                );
                let first = first.map_err(|_| "refused").expect("launched");
                assert_eq!(
                    (first.ip.as_str(), first.port.clone()),
                    ("127.0.0.1", json!(port))
                );
                assert!(matches!(
                    second,
                    Err(LaunchError::Refused(status, _)) if status == hyper::StatusCode::CONFLICT
                ));
                for served in engine.lock().expect("not poisoned").served.drain(..) {
                    served.abort();
                }
            }
        }
        .await;
        assert_eq!(engine.lock().expect("not poisoned").created.len(), 2);
    }

    #[tokio::test]
    async fn an_nvidia_session_asks_podman_for_its_gpu_as_a_cdi_device() {
        let gpu = json!({ "type": "nvidia", "index": 1, "device": "/dev/dri/renderD129" });
        let body_of = |engine: &Shared| {
            engine
                .lock()
                .expect("not poisoned")
                .created
                .last()
                .map(|(_, body)| body.clone())
                .unwrap_or_default()
        };
        let docker_engine = Shared::default();
        let _engine = engine_stand(&docker_engine).await;
        async {
            let (port, socket) = kept_port();
            docker_engine.lock().expect("not poisoned").serve = Some(socket);
            launched(SESSION, &spec(port, json!({}), Some(gpu.clone())), None)
                .await
                .map_err(|_| "refused")
                .expect("launched");
        }
        .await;
        let docker_run = body_of(&docker_engine);
        assert_eq!(docker_run["HostConfig"]["Runtime"], "nvidia");
        assert_eq!(
            docker_run["HostConfig"]["DeviceRequests"][0]["DeviceIDs"],
            json!(["1"])
        );
        assert!(
            docker_run["HostConfig"]["Devices"]
                .as_array()
                .into_iter()
                .flatten()
                .any(|device| device["PathOnHost"] == "/dev/nvidia-modeset")
        );
        let podman = Arc::new(Mutex::new(Engine {
            podman: true,
            ..Engine::default()
        }));
        let _engine = engine_stand(&podman).await;
        async {
            let (port, socket) = kept_port();
            podman.lock().expect("not poisoned").serve = Some(socket);
            launched(SESSION, &spec(port, json!({}), Some(gpu.clone())), None)
                .await
                .map_err(|_| "refused")
                .expect("launched");
            let podman_run = body_of(&podman);
            assert!(podman_run["HostConfig"].get("Runtime").is_none());
            assert!(podman_run["HostConfig"].get("Devices").is_none());
            let request = &podman_run["HostConfig"]["DeviceRequests"][0];
            assert_eq!(
                (&request["Driver"], &request["DeviceIDs"]),
                (&json!("cdi"), &json!(["nvidia.com/gpu=1"]))
            );
            // Podman leaves the container it created before the start failed, and it goes with the launch.
            {
                let mut held = podman.lock().expect("not poisoned");
                held.refuse_create = Some(
                    "setting up CDI devices: unresolvable CDI devices nvidia.com/gpu=1".into(),
                );
                held.named = Some(("created".into(), SESSION.into()));
            }
            match launched(
                SESSION,
                &spec(free_port(), json!({}), Some(gpu.clone())),
                None,
            )
            .await
            {
                Err(LaunchError::Refused(_, detail)) => {
                    assert!(detail.contains("nvidia-ctk cdi generate"), "{detail}");
                }
                _ => panic!("refused"),
            }
            let removed = podman.lock().expect("not poisoned").removed.clone();
            assert!(
                removed.len() == 1
                    && removed[0].starts_with("/containers/u10000000000?")
                    && removed[0].contains("v=True"),
                "{removed:?}"
            );
            // A launch that fails on a name another session's container holds leaves that
            // container, running or not, as it does one of this session's that started after all.
            podman.lock().expect("not poisoned").removed.clear();
            for (status, session) in [
                ("running", "fedcba98-7654-3210-fedc-ba9876543210"),
                ("created", "fedcba98-7654-3210-fedc-ba9876543210"),
                ("running", SESSION),
            ] {
                podman.lock().expect("not poisoned").named = Some((status.into(), session.into()));
                assert!(
                    launched(
                        SESSION,
                        &spec(free_port(), json!({}), Some(gpu.clone())),
                        None
                    )
                    .await
                    .is_err()
                );
            }
            assert!(podman.lock().expect("not poisoned").removed.is_empty());
        }
        .await;
    }

    #[tokio::test]
    async fn the_engine_is_podman_when_its_version_names_a_podman_component() {
        let reach = || async { docker::client().await.expect("the stand-in") };
        let docker_engine = engine_stand(&Shared::default()).await;
        assert!(!reach().await.is_podman().await);
        drop(docker_engine);
        let podman = Arc::new(Mutex::new(Engine {
            podman: true,
            ..Engine::default()
        }));
        let _podman = engine_stand(&podman).await;
        assert!(reach().await.is_podman().await);
        // An engine that does not answer is taken for Docker, and asked again next time.
        let asked = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counted = Arc::clone(&asked);
        let _flaky = stand_in::start(stand_in::Engine {
            podman: true,
            on_call: Some(Box::new(move |call| {
                if call.path != "/version" {
                    return None;
                }
                // The client asks the version as it connects, then once for each question.
                let nth = counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                (nth == 1).then(|| Reply::Json(500, json!({ "message": "unreachable" })))
            })),
            ..stand_in::Engine::default()
        })
        .await;
        let client = reach().await;
        assert!(!client.is_podman().await);
        assert!(client.is_podman().await);
    }

    #[tokio::test]
    async fn podman_without_the_endpoint_leaves_the_digest_to_the_registry() {
        use axum::http::StatusCode;
        // One image, for the credential of the node's file alone.
        let registry = axum::Router::new().fallback(async |request: axum::extract::Request| {
            let signed_in = request
                .headers()
                .get("authorization")
                .is_some_and(|sent| sent == "Basic dTpw");
            match (signed_in, request.uri().path()) {
                (false, _) => (
                    StatusCode::UNAUTHORIZED,
                    [("www-authenticate", "Basic realm=\"r\"")],
                ),
                (true, "/v2/x/y/manifests/latest") => {
                    (StatusCode::OK, [("docker-content-digest", "sha256:new")])
                }
                _ => (StatusCode::NOT_FOUND, [("content-type", "text/plain")]),
            }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("a port");
        let host = listener.local_addr().expect("an address").to_string();
        tokio::spawn(async move { axum::serve(listener, registry).await });
        let directory = tempfile::tempdir().expect("a directory");
        let auths = directory.path().join("config.json");
        let held = json!({ "auths": { &host: { "username": "u", "password": "p" } } });
        std::fs::write(&auths, held.to_string()).expect("the credentials");
        for (podman, tag, digest) in [
            (true, "latest", Some("sha256:new")),
            (true, "gone", None),
            // Docker has the endpoint: a 404 of its is the image's.
            (false, "latest", None),
        ] {
            let _engine = stand_in::start(stand_in::Engine {
                podman,
                on_call: Some(Box::new(|call| {
                    call.path
                        .starts_with("/distribution/")
                        .then(|| Reply::Text(404, "Not Found\n".into()))
                })),
                ..stand_in::Engine::default()
            })
            .await;
            let image = format!("{host}/x/y:{tag}");
            let found = remote_image_digest(&image, "", auths.to_str().expect("a path"))
                .await
                .expect("an engine");
            assert_eq!(found.as_deref(), digest, "Podman: {podman}, {tag}");
        }
    }

    #[tokio::test]
    async fn a_container_that_does_not_stop_is_removed_by_force_or_its_session_keeps_it() {
        let engine = Arc::new(Mutex::new(Engine {
            stop_fails: true,
            ..Engine::default()
        }));
        let _engine = engine_stand(&engine).await;
        async {
            stop("c1").await.expect("removed by force");
            let removed = engine.lock().expect("not poisoned").removed.clone();
            assert_eq!(removed.len(), 1);
            assert!(removed[0].contains("v=True") && removed[0].contains("force=True"));
            engine.lock().expect("not poisoned").remove_fails = true;
            assert!(stop("c1").await.is_err());
        }
        .await;
    }

    #[tokio::test]
    async fn docker_provider_removes_anonymous_volumes_with_throwaway_and_stopped_containers() {
        let engine = Arc::new(Mutex::new(Engine {
            status: "exited".into(),
            ..Engine::default()
        }));
        let _engine = engine_stand(&engine).await;
        let client = docker::client().await.expect("the stand-in");
        async {
            assert_eq!(
                export_web_client("img:latest", "/usr/share/selkies", "", "sealskin").await,
                Ok(b"tardata".to_vec())
            );
            engine.lock().expect("not poisoned").archive_missing = true;
            assert!(
                export_web_client("img:latest", "/missing", "", "sealskin")
                    .await
                    .is_err()
            );
            let run = |timeout: u64| {
                run_script(
                    &client,
                    ("img:latest", "echo ok"),
                    None,
                    "sealskin",
                    std::time::Duration::from_secs(timeout),
                )
            };
            assert_eq!(run(30).await, Ok((0, "ok\n".to_owned())));
            engine.lock().expect("not poisoned").wait_hangs = true;
            assert!(run(1).await.is_err());
            stop("c1").await.expect("removed");
        }
        .await;
        let removed = engine.lock().expect("not poisoned").removed.clone();
        let flags: Vec<(bool, bool)> = removed
            .iter()
            .map(|call| (call.contains("force=True"), call.contains("v=True")))
            .collect();
        assert_eq!(
            flags,
            [
                (true, true),
                (true, true),
                (true, true),
                (true, true),
                (false, true)
            ],
            "{removed:?}"
        );
    }

    #[tokio::test]
    async fn a_start_page_without_an_end_is_not_read_into_memory() {
        let (port, most) = crate::fetch::tests::endless().await;
        let port_value = json!(port);
        let env = Map::new();
        // Neither comes to an end within the test: such a page is asked for again until the launch
        // gives up.
        let page = wait_until_ready(
            || async { Ok(Some("127.0.0.1".to_owned())) },
            &port_value,
            &env,
            None,
            "s",
            &quiet,
        );
        let base = format!("http://127.0.0.1:{port}/");
        let stream = wait_for_stream("s", &base, &[]);
        let waited = std::time::Duration::from_secs(5);
        let (page, stream) = tokio::join!(
            tokio::time::timeout(waited, page),
            tokio::time::timeout(waited, stream)
        );
        assert!(page.is_err() && stream.is_err(), "no answer counts");
        let taken = most.load(std::sync::atomic::Ordering::Relaxed);
        assert!(
            taken < READY_BYTES + crate::fetch::tests::UNREAD,
            "{taken} bytes were taken"
        );
    }

    #[tokio::test]
    async fn a_session_is_ready_once_its_stream_route_answers() {
        let env = json!({ "SUBFOLDER": "/sess/" })
            .as_object()
            .cloned()
            .unwrap_or_default();
        // The page answers a few seconds before Selkies' server takes the stream route, which answers 404 till then.
        let container = |answers: Vec<u16>| {
            let queue = Mutex::new(answers);
            Stand::start(Arc::new(move |call: &Call| {
                if call.target == "/sess/" {
                    return Answer::Text(200, "<html>".into());
                }
                let mut queue = queue.lock().expect("not poisoned");
                let status = if queue.len() > 1 {
                    queue.remove(0)
                } else {
                    queue[0]
                };
                Answer::Text(status, String::new())
            }))
        };
        let port_of = |stand: &Stand| -> u16 {
            stand
                .base
                .rsplit(':')
                .next()
                .and_then(|port| port.parse().ok())
                .expect("a port")
        };
        let ready = |port: u16| {
            let env = env.clone();
            async move {
                wait_until_ready(
                    || async { Ok(Some("127.0.0.1".to_owned())) },
                    &json!(port),
                    &env,
                    None,
                    "s",
                    &quiet,
                )
                .await
                .map_err(|_| "refused")
            }
        };
        for (answers, stream_asks) in [(vec![404, 404, 204], 3), (vec![404, 409], 2)] {
            let stand = container(answers.clone()).await;
            assert_eq!(ready(port_of(&stand)).await, Ok("127.0.0.1".to_owned()));
            let asked = stand
                .calls()
                .iter()
                .filter(|(call, _)| call.target == "/sess/api/websockets")
                .count();
            assert_eq!(asked, stream_asks, "{answers:?}");
        }
        // An image that never takes the route still opens, after the grace.
        let stand = container(vec![404]).await;
        let started = std::time::Instant::now();
        assert_eq!(ready(port_of(&stand)).await, Ok("127.0.0.1".to_owned()));
        let waited = started.elapsed().as_secs_f64();
        #[expect(clippy::cast_precision_loss, reason = "a few seconds")]
        let grace = STREAM_GRACE_SECONDS as f64;
        assert!((grace..grace + 2.0).contains(&waited), "{waited}");
    }

    /// The engine stand-in knowing the containers `known` by name, and a client of it.
    async fn knowing(known: &Arc<Mutex<Map<String, Value>>>) -> (stand_in::Running, Client) {
        let held = Arc::clone(known);
        let running = stand_in::start(stand_in::Engine {
            on_call: Some(Box::new(move |call| {
                let name = call
                    .path
                    .strip_prefix("/containers/")
                    .and_then(|rest| rest.strip_suffix("/json"))?;
                Some(match held.lock().expect("not poisoned").get(name) {
                    Some(container) => Reply::Json(200, container.clone()),
                    None => Reply::Json(
                        404,
                        json!({ "message": format!("No such container: {name}") }),
                    ),
                })
            })),
            ..stand_in::Engine::default()
        })
        .await;
        let client = docker::client().await.expect("the stand-in");
        (running, client)
    }

    fn container(name: &str, hostname: &str, id: &str, status: &str) -> Value {
        json!({
            "Name": format!("/{name}"), "Id": id, "State": { "Status": status },
            "Config": { "Hostname": hostname }, "Mounts": [],
        })
    }

    fn here() -> String {
        std::fs::read_to_string("/proc/sys/kernel/hostname")
            .unwrap_or_default()
            .trim()
            .to_owned()
    }

    fn own(id: &str, marked: bool) -> Own {
        Own {
            hostname: here(),
            id: id.into(),
            marked,
        }
    }

    fn settings(node_name: &str) -> crate::settings::Settings {
        let node_name = node_name.to_owned();
        crate::settings::Settings::read(move |name| {
            (name == "node_name").then(|| node_name.clone())
        })
    }

    #[tokio::test]
    async fn a_server_takes_only_the_container_with_its_own_host_name_for_itself() {
        let known = Arc::new(Mutex::new(Map::new()));
        let (_stand, client) = knowing(&known).await;
        let mut other = container("sealskin", "another-host", &"f".repeat(64), "running");
        other["Mounts"] = json!([{ "Source": "/host", "Destination": "/config" }]);
        known
            .lock()
            .expect("not poisoned")
            .insert("sealskin".into(), other.clone());
        let (host, _) = inspect_self_as(&settings(""), Ok(client.clone()), &own("", true))
            .await
            .expect("inspected");
        assert_eq!(host.instance_name, here());
        assert!(host.path_prefix_map.is_empty());
        other["Config"]["Hostname"] = json!(here());
        known
            .lock()
            .expect("not poisoned")
            .insert("sealskin".into(), other);
        let (host, _) = inspect_self_as(&settings(""), Ok(client), &own("", true))
            .await
            .expect("inspected");
        assert_eq!(host.instance_name, "sealskin");
        assert_eq!(
            host.path_prefix_map,
            [("/config".to_owned(), "/host".to_owned())]
        );
    }

    #[tokio::test]
    async fn a_server_on_no_network_says_its_sessions_will_be_out_of_reach() {
        crate::logging::captured::start();
        let known = Arc::new(Mutex::new(Map::new()));
        let (_stand, client) = knowing(&known).await;
        let warned = || {
            crate::logging::captured::containing("on no network")
                .iter()
                .filter(|line| line.contains("'pasta'"))
                .count()
        };
        let before = warned();
        for (networks, out_of_reach) in [
            (json!({ "sealskin": { "IPAddress": "10.89.0.2" } }), false),
            (Value::Null, true),
        ] {
            let mut found = container("sealskin", &here(), &"f".repeat(64), "running");
            found["HostConfig"] = json!({ "NetworkMode": "pasta" });
            found["NetworkSettings"] = json!({ "Networks": networks });
            known.lock().expect("not poisoned").insert(here(), found);
            inspect_self_as(
                &settings(""),
                Ok(client.clone()),
                &own(&"f".repeat(64), true),
            )
            .await
            .expect("inspected");
            assert_eq!(warned() > before, out_of_reach);
        }
    }

    #[tokio::test]
    async fn a_server_takes_its_own_network_over_a_gateways_left_from_before() {
        let known = Arc::new(Mutex::new(Map::new()));
        let (_stand, client) = knowing(&known).await;
        let mut found = container("sealskin", &here(), &"f".repeat(64), "running");
        found["NetworkSettings"] = json!({ "Networks": {
            "sealskin-vpn-433c02a0e64c": { "Gateway": "10.230.0.1" },
            "sealskin_default": { "Gateway": "172.18.0.1" },
        } });
        known.lock().expect("not poisoned").insert(here(), found);
        let (host, _) = inspect_self_as(&settings(""), Ok(client), &own(&"f".repeat(64), true))
            .await
            .expect("inspected");
        assert_eq!(
            (host.network.as_deref(), host.address.as_str()),
            (Some("sealskin_default"), "172.18.0.1")
        );
    }

    #[test]
    fn a_server_finds_its_container_id_in_docker_and_podman_mounts() {
        let (docker_id, podman_id) = ("d".repeat(64), "e".repeat(64));
        assert_eq!(
            own_id_in(&format!(
                "1 2 0:1 /var/lib/docker/containers/{docker_id}/hostname /etc/hostname rw - ext4 /dev/sda rw\n"
            )),
            docker_id
        );
        assert_eq!(
            own_id_in(&format!(
                "1 2 0:1 / / rw - overlay overlay rw,lowerdir=/home/deck/.local/share/containers/storage/overlay/l/X\n\
                 3 2 0:2 /containers/overlay-containers/{podman_id}/userdata/hostname /etc/hostname rw - tmpfs tmpfs rw\n"
            )),
            podman_id
        );
        assert_eq!(own_id_in("1 2 0:1 / / rw - ext4 /dev/sda rw\n"), "");
    }

    #[tokio::test]
    async fn a_server_does_not_start_under_a_name_another_container_runs_under() {
        let known = Arc::new(Mutex::new(Map::new()));
        let (_stand, client) = knowing(&known).await;
        let (a, b, c) = ("a".repeat(64), "b".repeat(64), "c".repeat(64));
        let inspected = |node_name: &str, own: Own| {
            let client = client.clone();
            let settings = settings(node_name);
            async move { inspect_self_as(&settings, Ok(client), &own).await }
        };
        let only = |name: &str, found: Value| {
            let mut known = known.lock().expect("not poisoned");
            known.clear();
            known.insert(name.into(), found);
        };
        // In a container that shares its host name with another one: the other is not this process.
        only("sealskin", container("sealskin", &here(), &b, "running"));
        assert!(inspected("", own(&a, true)).await.is_err());
        only("sealskin", container("sealskin", &here(), &a, "running"));
        assert_eq!(
            inspected("", own(&a, true))
                .await
                .expect("itself")
                .0
                .instance_name,
            "sealskin"
        );
        // In a Podman container whose mounts do not show its id, and which has no `/.dockerenv`.
        assert!(inspected("", own("", true)).await.is_ok());
        // On a host whose name a running container carries.
        assert!(inspected("", own("", false)).await.is_err());
        only("sealskin", container("sealskin", &here(), &a, "exited"));
        assert!(inspected("", own("", false)).await.is_ok());
        // A name set for this server that a running container already goes by.
        only(
            "render-1",
            container("render-1", "elsewhere", &c, "running"),
        );
        assert!(inspected("render-1", own("", false)).await.is_err());
        only(
            "sealskin",
            container("sealskin", "elsewhere", &c, "running"),
        );
        assert_eq!(
            inspected("render-1", own("", false))
                .await
                .expect("on a host")
                .0
                .instance_name,
            here()
        );
    }
}

/// docker-py's `parse_bytes`: a size such as `1g` or `512m`, or a count of bytes.
///
/// # Errors
///
/// A size without a unit it knows.
pub fn parse_bytes(value: &Value) -> Result<i64, String> {
    if let Some(number) = value.as_i64() {
        return Ok(number);
    }
    if let Some(number) = value.as_f64() {
        #[expect(
            clippy::cast_possible_truncation,
            reason = "docker-py passes the float on"
        )]
        return Ok(number as i64);
    }
    let mut text = value.as_str().unwrap_or_default().to_owned();
    if text.is_empty() {
        return Ok(0);
    }
    let chars: Vec<char> = text.chars().collect();
    if chars.len() >= 2
        && chars[chars.len() - 2].is_alphabetic()
        && chars[chars.len() - 1].is_alphabetic()
        && matches!(chars[chars.len() - 1], 'b' | 'B')
    {
        text.pop();
    }
    let suffix = text.chars().last().unwrap_or('b').to_ascii_lowercase();
    let (digits, unit) = if suffix.is_ascii_digit() {
        (text.as_str(), 1_i64)
    } else {
        let unit = match suffix {
            'b' => 1,
            'k' => 1024,
            'm' => 1024 * 1024,
            'g' => 1024 * 1024 * 1024,
            _ => {
                return Err(format!(
                    "The specified value for memory ({text}) should specify the units. The postfix should be one of the `b` `k` `m` `g` characters"
                ));
            }
        };
        (&text[..text.len() - suffix.len_utf8()], unit)
    };
    let number: f64 = digits.trim().parse().map_err(|_| {
        format!("Failed converting the string value for memory ({digits}) to an integer.")
    })?;
    #[expect(
        clippy::cast_precision_loss,
        clippy::cast_possible_truncation,
        reason = "docker-py's int(float * unit)"
    )]
    Ok((number * unit as f64) as i64)
}

/// The Engine API's create request for docker-py's `containers.run` options: the `name` it
/// takes in the query and the body, as docker-py's `create_container` writes them.
///
/// # Errors
///
/// An option docker-py refuses.
pub fn create_body(options: &Map<String, Value>) -> Result<(Option<String>, Value), String> {
    let mut host = Map::new();
    let mut body = Map::new();
    let get = |name: &str| options.get(name).filter(|value| !value.is_null());
    let texts = |value: &Value| -> Vec<String> {
        value
            .as_array()
            .into_iter()
            .flatten()
            .map(|item| {
                item.as_str()
                    .map_or_else(|| item.to_string(), str::to_owned)
            })
            .collect()
    };
    if crate::users::truthy(get("remove")) {
        host.insert("AutoRemove".into(), json!(true));
    }
    if let Some(volumes) = get("volumes")
        .and_then(Value::as_object)
        .filter(|volumes| !volumes.is_empty())
    {
        let mut binds = Vec::new();
        let mut targets = Map::new();
        for (source, bind) in volumes {
            let (target, mode) = match bind {
                Value::Object(bind) => (
                    bind.get("bind")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_owned(),
                    bind.get("mode")
                        .and_then(Value::as_str)
                        .unwrap_or("rw")
                        .to_owned(),
                ),
                other => (
                    other.as_str().unwrap_or_default().to_owned(),
                    "rw".to_owned(),
                ),
            };
            binds.push(json!(format!("{source}:{target}:{mode}")));
            targets.insert(target, json!({}));
        }
        host.insert("Binds".into(), Value::Array(binds));
        body.insert("Volumes".into(), Value::Object(targets));
    }
    for (option, field) in [
        ("cap_add", "CapAdd"),
        ("cap_drop", "CapDrop"),
        ("security_opt", "SecurityOpt"),
        ("dns", "Dns"),
        ("group_add", "GroupAdd"),
    ] {
        if let Some(value) =
            get(option).filter(|value| value.as_array().is_some_and(|items| !items.is_empty()))
        {
            host.insert(
                field.into(),
                Value::Array(texts(value).into_iter().map(Value::String).collect()),
            );
        }
    }
    if let Some(value) = get("cpu_shares") {
        host.insert("CpuShares".into(), value.clone());
    }
    if let Some(requests) = get("device_requests")
        .and_then(Value::as_array)
        .filter(|requests| !requests.is_empty())
    {
        let requests: Vec<Value> = requests
            .iter()
            .map(|request| {
                json!({
                    "Driver": request.get("Driver").cloned().unwrap_or(json!("")),
                    "Count": request.get("Count").cloned().unwrap_or(json!(0)),
                    "DeviceIDs": request.get("DeviceIDs").cloned().unwrap_or(json!([])),
                    "Capabilities": request.get("Capabilities").cloned().unwrap_or(json!([])),
                    "Options": request.get("Options").cloned().unwrap_or(json!({})),
                })
            })
            .collect();
        host.insert("DeviceRequests".into(), Value::Array(requests));
    }
    if let Some(devices) = get("devices")
        .and_then(Value::as_array)
        .filter(|devices| !devices.is_empty())
    {
        let parsed: Vec<Value> = devices
            .iter()
            .map(|device| match device {
                Value::String(text) => {
                    let parts: Vec<&str> = text.split(':').collect();
                    json!({
                        "PathOnHost": parts[0],
                        "PathInContainer": parts.get(1).unwrap_or(&parts[0]),
                        "CgroupPermissions": parts.get(2).unwrap_or(&"rwm"),
                    })
                }
                other => other.clone(),
            })
            .collect();
        host.insert("Devices".into(), Value::Array(parsed));
    }
    if let Some(hosts) = get("extra_hosts")
        .and_then(Value::as_object)
        .filter(|hosts| !hosts.is_empty())
    {
        let mut pairs: Vec<(&String, &Value)> = hosts.iter().collect();
        pairs.sort_by(|a, b| a.0.cmp(b.0));
        let listed: Vec<Value> = pairs
            .into_iter()
            .map(|(name, address)| {
                json!(format!(
                    "{name}:{}",
                    address
                        .as_str()
                        .map_or_else(|| address.to_string(), str::to_owned)
                ))
            })
            .collect();
        host.insert("ExtraHosts".into(), Value::Array(listed));
    }
    if let Some(mode) = get("ipc_mode") {
        host.insert("IpcMode".into(), mode.clone());
    }
    if let Some(memory) = get("mem_limit") {
        host.insert("Memory".into(), json!(parse_bytes(memory)?));
    }
    if let Some(cpus) = get("nano_cpus") {
        host.insert("NanoCpus".into(), cpus.clone());
    }
    match (get("network_mode"), get("network")) {
        (Some(mode), _) => {
            host.insert("NetworkMode".into(), mode.clone());
        }
        (None, Some(network)) => {
            host.insert("NetworkMode".into(), network.clone());
            let name = network.as_str().unwrap_or_default();
            // docker-py drops a networking config that does not name the network.
            let config = get("networking_config")
                .and_then(Value::as_object)
                .filter(|config| config.contains_key(name))
                .map_or_else(
                    || json!({ name: null }),
                    |config| json!({ "EndpointsConfig": config }),
                );
            body.insert("NetworkingConfig".into(), config);
        }
        (None, None) => {
            host.insert("NetworkMode".into(), json!("default"));
        }
    }
    if let Some(mode) = get("pid_mode") {
        host.insert("PidMode".into(), mode.clone());
    }
    if crate::users::truthy(get("privileged")) {
        host.insert("Privileged".into(), json!(true));
    }
    if let Some(policy) = get("restart_policy") {
        host.insert("RestartPolicy".into(), policy.clone());
    }
    if let Some(runtime) = get("runtime") {
        host.insert("Runtime".into(), runtime.clone());
    }
    if let Some(size) = get("shm_size") {
        host.insert("ShmSize".into(), json!(parse_bytes(size)?));
    }
    if let Some(sysctls) = get("sysctls")
        .and_then(Value::as_object)
        .filter(|sysctls| !sysctls.is_empty())
    {
        host.insert("Sysctls".into(), Value::Object(sysctls.clone()));
    }
    if let Some(tmpfs) = get("tmpfs")
        .and_then(Value::as_object)
        .filter(|tmpfs| !tmpfs.is_empty())
    {
        host.insert("Tmpfs".into(), Value::Object(tmpfs.clone()));
    }
    if let Some(ulimits) = get("ulimits")
        .and_then(Value::as_array)
        .filter(|ulimits| !ulimits.is_empty())
    {
        host.insert("Ulimits".into(), Value::Array(ulimits.clone()));
    }
    let attached = !crate::users::truthy(get("detach"));
    body.insert("AttachStderr".into(), json!(attached));
    body.insert("AttachStdin".into(), json!(false));
    body.insert("AttachStdout".into(), json!(attached));
    if let Some(entrypoint) = get("entrypoint") {
        body.insert("Entrypoint".into(), entrypoint.clone());
    }
    if let Some(command) = get("command") {
        body.insert("Cmd".into(), command.clone());
    }
    if let Some(environment) = get("environment")
        .and_then(Value::as_object)
        .filter(|environment| !environment.is_empty())
    {
        let listed: Vec<Value> = environment
            .iter()
            .map(|(name, value)| match value {
                Value::Null => json!(name),
                Value::String(text) => json!(format!("{name}={text}")),
                other => json!(format!("{name}={}", crate::launch::python_str(other))),
            })
            .collect();
        body.insert("Env".into(), Value::Array(listed));
    }
    body.insert("HostConfig".into(), Value::Object(host));
    if let Some(check) = get("healthcheck") {
        body.insert("Healthcheck".into(), healthcheck(check));
    }
    body.insert("Image".into(), get("image").cloned().unwrap_or(Value::Null));
    if let Some(labels) = get("labels") {
        body.insert("Labels".into(), labels.clone());
    }
    body.insert(
        "NetworkDisabled".into(),
        json!(crate::users::truthy(get("network_disabled"))),
    );
    body.insert("OpenStdin".into(), json!(false));
    body.insert("StdinOnce".into(), json!(false));
    body.insert("Tty".into(), json!(false));
    let name = get("name").and_then(Value::as_str).map(str::to_owned);
    Ok((name, Value::Object(body)))
}

/// docker-py's `Healthcheck` of a `healthcheck` option: every field, in either casing, and a
/// test given as text run by the shell.
fn healthcheck(check: &Value) -> Value {
    let Some(fields) = check.as_object().filter(|fields| !fields.is_empty()) else {
        return check.clone();
    };
    let field = |snake: &str, engine: &str| {
        fields
            .get(snake)
            .or_else(|| fields.get(engine))
            .cloned()
            .unwrap_or(Value::Null)
    };
    let test = match field("test", "Test") {
        Value::String(command) => json!(["CMD-SHELL", command]),
        test => test,
    };
    json!({
        "Test": test,
        "Interval": field("interval", "Interval"),
        "Timeout": field("timeout", "Timeout"),
        "Retries": field("retries", "Retries"),
        "StartPeriod": field("start_period", "StartPeriod"),
    })
}

/// Why a launch failed: a refusal the client is told as it is, or a failure it is told is an
/// internal error.
#[derive(Debug)]
pub enum LaunchError {
    /// An `HTTPException` of the provider's.
    Refused(hyper::StatusCode, String),
    /// Anything else: the engine's refusal, or no engine.
    Failed(String),
}

impl From<Error> for LaunchError {
    fn from(error: Error) -> Self {
        Self::Failed(error.to_string())
    }
}

impl From<docker::Failure> for LaunchError {
    fn from(failure: docker::Failure) -> Self {
        Self::Failed(failure.to_string())
    }
}

/// Notes a stage a launch reached, with what it shows of it.
pub type Step = dyn Fn(&str, &[(&str, &str)]) + Send + Sync;

/// Where a launched instance answers.
#[derive(Clone, Debug)]
pub struct Instance {
    /// The container's id.
    pub instance_id: String,
    /// Its address.
    pub ip: String,
    /// The port its web endpoint serves.
    pub port: Value,
    /// The launch it is of, until its session is recorded: no pass takes it for a leftover.
    pub launching: Option<networks::Launching>,
    /// The CPU and memory limits, too low for a desktop, that the cluster gave it unasked.
    pub low_limits: Option<Value>,
}

/// A room's control plane, seeded with its first tokens once the instance answers.
pub struct Room {
    /// The token the control plane takes from this server.
    pub master_token: String,
    /// The token table it starts with.
    pub initial_tokens: Value,
}

/// What a launch takes besides its spec.
pub struct Launch<'a> {
    /// The session.
    pub session_id: &'a str,
    /// The environment, volumes, GPU, and application.
    pub spec: &'a crate::launch::LaunchSpec,
    /// The network the instance joins.
    pub network: Option<String>,
    /// The room, for a collaboration session.
    pub room: Option<Room>,
    /// The engine's view of the server.
    pub host: crate::running::Host,
    /// `image_mirrors`.
    pub image_mirrors: &'a str,
    /// `registry_auth_path`.
    pub registry_auth_path: &'a str,
    /// Notes a stage the launch reached.
    pub step: &'a Step,
    /// The VPN gateway the instance leaves through.
    pub vpn: Option<Gateway<'a>>,
    /// What the session's own network and the node's router are made from; an empty pool keeps
    /// sessions on the server's network.
    pub router: networks::Router<'a>,
}

/// The VPN gateway an instance leaves through, as [`crate::vpn::gateways::acquire`] wires it.
pub struct Gateway<'a> {
    /// The engine host's path of the file the instance mounts as its `/etc/resolv.conf`.
    pub resolv_conf: &'a str,
    /// The gateway's address, which becomes the instance's default route.
    pub gateway_ip: &'a str,
    /// The gateway image as this node pulls it, which the helper that sets the route runs.
    pub image: String,
}

/// Seconds an instance's web endpoint gets to answer once it runs.
const READY_SECONDS: u64 = 60;
/// The most of its page read meanwhile: whatever runs in the container answers.
const READY_BYTES: usize = 16 * 1024 * 1024;
/// Seconds the stream route may still answer 404 once the page answers.
const STREAM_GRACE_SECONDS: u64 = 15;

/// The labels that mark an instance as this server's.
fn instance_labels(instance_name: &str, session_id: &str) -> Map<String, Value> {
    let mut labels = Map::new();
    labels.insert(MANAGED_BY_LABEL.into(), json!("sealskin"));
    labels.insert(INSTANCE_LABEL.into(), json!(instance_name));
    labels.insert(SESSION_LABEL.into(), json!(session_id));
    labels
}

/// Docker bind mounts, a `volumes` dict or `host:path[:mode]` list, as a dict.
fn bind_volumes(mounts: Option<&Value>) -> Map<String, Value> {
    match mounts {
        Some(Value::Object(mounts)) => mounts.clone(),
        Some(Value::Array(mounts)) => {
            let mut found = Map::new();
            for mount in mounts {
                let text = crate::launch::python_str(mount);
                let (host, rest) = text.split_once(':').unwrap_or((&text, ""));
                let (bind, mode) = rest.split_once(':').unwrap_or((rest, ""));
                if !host.is_empty() && !bind.is_empty() {
                    let mode = if mode.is_empty() { "rw" } else { mode };
                    found.insert(host.to_owned(), json!({ "bind": bind, "mode": mode }));
                }
            }
            found
        }
        _ => Map::new(),
    }
}

/// Whether something accepts a TCP connection within a second.
async fn answers(host: &str, port: &Value) -> bool {
    let address = host_port(host, port);
    matches!(
        tokio::time::timeout(
            std::time::Duration::from_secs(1),
            tokio::net::TcpStream::connect(address)
        )
        .await,
        Ok(Ok(_))
    )
}

static HOST_PORT_LOCKS: std::sync::LazyLock<
    std::sync::Mutex<HashMap<String, std::sync::Arc<tokio::sync::Mutex<()>>>>,
> = std::sync::LazyLock::new(Default::default);

/// Run the application's container and wait until it answers HTTP; a session on the host's
/// network serves its port on the host, so launches on one port run one at a time and one whose
/// port answers already is refused.
///
/// # Errors
///
/// 409 for a port taken on the host; the engine's refusals as `Docker error: ...` (500); 504 for
/// an instance that never answers; no engine.
pub async fn launch(launch: Launch<'_>) -> Result<Instance, LaunchError> {
    let launching = networks::Launching::of(launch.session_id);
    let mut instance = launch_wired(launch).await?;
    instance.launching = Some(launching);
    Ok(instance)
}

/// [`launch`], its session's network made first where it gets one of its own.
async fn launch_wired(mut launch: Launch<'_>) -> Result<Instance, LaunchError> {
    let config = &launch.spec.app_config["provider_config"];
    let overrides = config["docker_overrides"]
        .as_object()
        .cloned()
        .unwrap_or_default();
    let chosen = overrides
        .get("network_mode")
        .filter(|mode| crate::users::truthy(Some(mode)))
        .or_else(|| overrides.get("network"))
        .and_then(Value::as_str)
        .map(str::to_owned);
    // A template's own network, a VPN gateway's, and the host's are kept as they are.
    let mut routed = None;
    if chosen.is_none() && launch.vpn.is_none() && launch.network.as_deref() != Some("host") {
        let client = client().await?;
        let servers: Vec<String> = overrides
            .get("dns")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .map(crate::launch::python_str)
            .collect();
        if let Some(own) = networks::ensure(
            &client,
            &launch.host,
            launch.session_id,
            &servers,
            &launch.router,
        )
        .await?
        {
            launch.network = Some(own.network.clone());
            routed = Some(own);
        }
    }
    if chosen.is_none()
        && launch
            .network
            .as_deref()
            .is_some_and(|network| network.starts_with(networks::NAME_PREFIX))
    {
        let (host, session_id) = (launch.host.clone(), launch.session_id.to_owned());
        let launched = run(launch, routed).await;
        if launched.is_err() {
            let released = async {
                networks::release(&client().await?, &host, &session_id)
                    .await
                    .map_err(Error::from)
            };
            if let Err(error) = released.await {
                log::error!("[{session_id}] Could not remove the session's network: {error}");
            }
        }
        return launched;
    }
    let network = chosen.or_else(|| launch.network.clone());
    if network.as_deref() != Some("host") {
        return run(launch, None).await;
    }
    let port = config["port"].clone();
    let lock = HOST_PORT_LOCKS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .entry(port.to_string())
        .or_default()
        .clone();
    let _turn = lock.lock().await;
    if answers(&launch.host.address, &port).await {
        return Err(LaunchError::Refused(
            hyper::StatusCode::CONFLICT,
            format!(
                "Port {} is already in use on this host. Another session on the host's network may be using it.",
                crate::launch::python_str(&port)
            ),
        ));
    }
    run(launch, None).await
}

/// An image reference's repository, and its tag or, where one pins it, its digest, as docker-py's
/// `parse_repository_tag` takes it apart; `latest` where it names neither.
fn repository_and_tag(reference: &str) -> (&str, &str) {
    if let Some(pinned) = reference.rsplit_once('@') {
        return pinned;
    }
    match reference.rsplit_once(':') {
        Some((repository, tag)) if !tag.contains('/') => (repository, tag),
        _ => (reference, "latest"),
    }
}

/// Pull an image through its mirror with the node's credential for it.
///
/// # Errors
///
/// The engine's refusal.
pub async fn pull(
    client: &Client,
    reference: &str,
    registry_auth_path: &str,
) -> Result<(), docker::Failure> {
    log::info!("Pulling latest image for '{reference}'...");
    let (repository, tag) = repository_and_tag(reference);
    let headers = registry_auth(repository, registry_auth_path).await?;
    let pulled = client
        .raw_with(
            Method::POST,
            &format!(
                "/images/create?{}",
                query(&[("tag", tag), ("fromImage", repository)])
            ),
            None,
            &headers,
            std::time::Duration::from_secs(3600),
        )
        .await
        .and(Ok(()));
    let image = if tag.starts_with("sha256:") {
        format!("{repository}@{tag}")
    } else {
        format!("{repository}:{tag}")
    };
    let pulled = match pulled {
        Ok(()) => client
            .call(
                Method::GET,
                &format!("/images/{}/json", escaped(&image)),
                None,
            )
            .await
            .map(|_| ()),
        Err(failure) => Err(failure),
    };
    match &pulled {
        Ok(()) => log::info!("Successfully pulled '{reference}'."),
        Err(failure) => log::error!("Failed to pull image '{reference}': {failure}"),
    }
    pulled
}

/// The address a container answers at; the host's on the host's network.
fn container_ip(container: &Value, host_address: &str) -> Option<String> {
    if container["HostConfig"]["NetworkMode"] == "host" {
        return Some(host_address.to_owned());
    }
    let networks = container["NetworkSettings"]["Networks"].as_object()?;
    if networks.is_empty() {
        return None;
    }
    if let Some(bridge) = networks.get("bridge") {
        return bridge["IPAddress"].as_str().map(str::to_owned);
    }
    networks
        .values()
        .find_map(|network| network["IPAddress"].as_str().filter(|ip| !ip.is_empty()))
        .map(str::to_owned)
}

/// [`launch`] once its network is settled, `routed` where it is the session's own.
async fn run(launch: Launch<'_>, routed: Option<networks::Own>) -> Result<Instance, LaunchError> {
    let Launch {
        session_id,
        spec,
        network,
        room,
        host,
        image_mirrors,
        registry_auth_path,
        step,
        vpn,
        router,
    } = launch;
    let config = &spec.app_config["provider_config"];
    let image =
        crate::registries::mirror(config["image"].as_str().unwrap_or_default(), image_mirrors);
    let client = client().await?;
    match client
        .call(
            Method::GET,
            &format!("/images/{}/json", escaped(&image)),
            None,
        )
        .await
    {
        Ok(_) => {}
        Err(failure) if failure.not_found() => {
            log::info!("[{session_id}] Image '{image}' not found locally, pulling...");
            step("image", &[("image", &image)]);
            pull(&client, &image, registry_auth_path)
                .await
                .map_err(|failure| {
                    LaunchError::Refused(
                        hyper::StatusCode::BAD_GATEWAY,
                        format!("The image {image} could not be pulled: {}", failure.message),
                    )
                })?;
        }
        Err(failure) => return Err(failure.into()),
    }
    let mut overrides = config["docker_overrides"]
        .as_object()
        .cloned()
        .unwrap_or_default();
    let bind_mounts = bind_volumes(overrides.shift_remove("volumes").as_ref());
    let suffix: [u8; 3] = aws_lc_rs::rand::generate(&aws_lc_rs::rand::SystemRandom::new())
        .expect("the system's random source")
        .expose();
    let mut options = Map::new();
    options.insert("image".into(), json!(image));
    options.insert(
        "name".into(),
        json!(format!(
            "sealskin-{}-{}",
            session_id.chars().take(8).collect::<String>(),
            suffix
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect::<String>()
        )),
    );
    options.insert("detach".into(), json!(true));
    options.insert("shm_size".into(), json!("1g"));
    options.insert("environment".into(), Value::Object(spec.env.clone()));
    options.insert("devices".into(), json!([]));
    options.insert("remove".into(), json!(true));
    options.insert("network".into(), json!(network));
    for (key, value) in overrides {
        options.insert(key, value);
    }
    // The server network's names resolve at the router, or at the session's resolver, which asks
    // the template's servers the rest.
    if let Some(own) = &routed {
        options.insert("dns".into(), json!([own.resolver]));
    }
    if options
        .get("network_mode")
        .is_some_and(|mode| crate::users::truthy(Some(mode)))
    {
        options.shift_remove("network");
    }
    let mut labels = options
        .get("labels")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    labels.extend(instance_labels(&host.instance_name, session_id));
    options.insert("labels".into(), Value::Object(labels));
    let mut volumes = Map::new();
    for (path, bind) in &spec.volumes {
        volumes.insert(host.translate(path), bind.clone());
    }
    volumes.extend(bind_mounts);
    if let Some(vpn) = &vpn {
        volumes.insert(
            vpn.resolv_conf.to_owned(),
            json!({ "bind": "/etc/resolv.conf", "mode": "ro" }),
        );
    }
    options.insert("volumes".into(), Value::Object(volumes));
    let mut devices: Vec<Value> = options["devices"].as_array().cloned().unwrap_or_default();
    let mut modeset = false;
    if let Some(gpu) = &spec.gpu_config {
        let kind = gpu["type"].as_str().unwrap_or_default();
        let index = gpu["index"].clone();
        let by_cdi = kind == "nvidia"
            && matches!(
                client.nvidia_by().await,
                Ok(Some(crate::docker::NvidiaBy::Cdi))
            );
        if by_cdi {
            // Podman, and Docker without the runtime, give no GPU for the runtime and an index.
            options.insert(
                "device_requests".into(),
                json!([{ "Driver": "cdi", "DeviceIDs": [format!("nvidia.com/gpu={}", crate::launch::python_str(&index))] }]),
            );
            log::info!(
                "[{session_id}] Configuring container with Nvidia GPU index {index} through CDI"
            );
        } else if kind == "nvidia" {
            options.insert("runtime".into(), json!("nvidia"));
            options.insert(
                "device_requests".into(),
                json!([{ "DeviceIDs": [crate::launch::python_str(&index)], "Capabilities": [["compute", "video", "graphics", "utility", "gpu", "display"]] }]),
            );
            devices.push(json!("/dev/nvidia-modeset:/dev/nvidia-modeset"));
            modeset = true;
            log::info!("[{session_id}] Configuring container with Nvidia GPU index {index}");
        } else if kind == "dri3" {
            let device = gpu["device"].as_str().unwrap_or_default();
            devices.push(json!(format!("{device}:{device}")));
            log::info!("[{session_id}] Configuring container with DRI3 device {device}");
        }
    }
    options.insert("devices".into(), Value::Array(devices));
    step("starting", &[]);
    let name = options["name"].as_str().unwrap_or_default().to_owned();
    let mut started = run_container(&client, &options).await;
    if modeset
        && let Err(failure) = &started
        && failure.status.is_some()
        && failure
            .message
            .to_lowercase()
            .contains("/dev/nvidia-modeset")
        && failure
            .message
            .to_lowercase()
            .contains("no such file or directory")
    {
        if let Some(Value::Array(devices)) = options.get_mut("devices") {
            devices.retain(|device| device != "/dev/nvidia-modeset:/dev/nvidia-modeset");
        }
        started = run_container(&client, &options).await;
    }
    let container_id = match started {
        Ok(id) => id,
        Err(failure) if failure.status.is_none() => return Err(failure.into()),
        Err(failure) => {
            if failure.not_found() && failure.message.contains("image") {
                log::error!("[{session_id}] Image '{image}' not found after pull attempt.");
                return Err(LaunchError::Refused(
                    hyper::StatusCode::INTERNAL_SERVER_ERROR,
                    format!("Application image '{image}' not found on host."),
                ));
            }
            log::error!("[{session_id}] Docker API error on launch: {failure}");
            remove_unstarted(&client, &name, session_id).await;
            let lowered = failure.message.to_lowercase();
            let detail = if lowered.contains("unresolvable cdi devices") {
                "No CDI spec on this host names the NVIDIA GPU. Generate one with `nvidia-ctk cdi generate --output=/etc/cdi/nvidia.yaml`.".to_owned()
            } else if failure.message.contains("could not select device driver")
                || failure.message.contains("nvidia-container-runtime")
            {
                "Nvidia runtime error on host. Is nvidia-container-toolkit installed and configured?".to_owned()
            } else {
                format!("Docker error: {}", failure.message)
            };
            return Err(LaunchError::Refused(
                hyper::StatusCode::INTERNAL_SERVER_ERROR,
                detail,
            ));
        }
    };
    log::info!(
        "[{session_id}] Launched container {} from image {image}.",
        container_id.chars().take(12).collect::<String>()
    );
    if let Some(vpn) = &vpn
        && let Err(failure) = route_through(&client, &container_id, vpn, &host.instance_name).await
    {
        if let Err(error) = stop(&container_id).await {
            log::error!(
                "[{session_id}] Could not remove the instance left without a route: {error}"
            );
        }
        log::error!(
            "[{session_id}] Could not route the container through the VPN gateway: {failure}"
        );
        return Err(LaunchError::Refused(
            hyper::StatusCode::INTERNAL_SERVER_ERROR,
            "The session could not be routed through the VPN gateway.".into(),
        ));
    }
    if let Some(vpn) = &vpn {
        log::info!(
            "[{session_id}] Routed the container through the VPN gateway at {}.",
            vpn.gateway_ip
        );
    }
    if let Some(own) = routed.as_ref()
        && let Err(failure) = route_to(
            &client,
            &container_id,
            router.image,
            own,
            &host.instance_name,
        )
        .await
    {
        if let Err(error) = stop(&container_id).await {
            log::error!(
                "[{session_id}] Could not remove the instance left without a route: {error}"
            );
        }
        log::error!(
            "[{session_id}] Could not route the container through the node's router: {failure}"
        );
        return Err(LaunchError::Refused(
            hyper::StatusCode::INTERNAL_SERVER_ERROR,
            "The session could not be routed through the node's router.".into(),
        ));
    }
    let port = config["port"].clone();
    let asked = std::sync::atomic::AtomicU32::new(0);
    let current_ip = || async {
        let container = client
            .call(
                Method::GET,
                &format!("/containers/{}/json", escaped(&container_id)),
                None,
            )
            .await
            .map_err(|failure| failure.to_string())?;
        let ip = container_ip(&container, &host.address).filter(|ip| !ip.is_empty());
        // The passes look at the links of sessions that are ready: every third try looks at that of
        // one that does not get there.
        if asked.fetch_add(1, std::sync::atomic::Ordering::Relaxed) % 3 == 2
            && let Some(address) = ip
                .as_deref()
                .and_then(|ip| host_port(ip, &port).parse().ok())
            && let Err(failure) =
                networks::raise_link_of(&client, &host, &router, session_id, address).await
        {
            log::warn!("[{session_id}] Could not look at the link of its network: {failure}");
        }
        Ok(ip)
    };
    let ready = wait_until_ready(
        current_ip,
        &port,
        &spec.env,
        room.as_ref(),
        session_id,
        step,
    )
    .await;
    match ready {
        Ok(ip) => Ok(Instance {
            instance_id: container_id,
            ip,
            port,
            launching: None,
            low_limits: None,
        }),
        Err(refused) => {
            if let Err(error) = stop(&container_id).await {
                log::error!(
                    "[{session_id}] Could not remove the instance that never answered: {error}"
                );
            }
            Err(refused)
        }
    }
}

/// The `X-Registry-Auth` a pull or a registry lookup of `reference` sends
/// ([`crate::registries::pull_header`]).
async fn registry_auth(
    reference: &str,
    registry_auth_path: &str,
) -> Result<Vec<(&'static str, String)>, docker::Failure> {
    let (reference, path) = (reference.to_owned(), registry_auth_path.to_owned());
    let header =
        tokio::task::spawn_blocking(move || crate::registries::pull_header(&reference, &path))
            .await
            .map_err(|error| error.to_string())
            .and_then(|found| found)
            .map_err(|message| docker::Failure {
                status: None,
                message,
            })?;
    Ok(header
        .map(|header| vec![("X-Registry-Auth", header)])
        .unwrap_or_default())
}

/// docker-py's `containers.run(detach=True)`: create, pulling the image first where the engine
/// has none (with the SDK's own credentials alone), inspect, start; the container's id.
async fn run_container(
    client: &Client,
    options: &Map<String, Value>,
) -> Result<String, docker::Failure> {
    let (name, body) = create_body(options).map_err(|why| docker::Failure {
        status: None,
        message: why,
    })?;
    let path = name.map_or_else(
        || "/containers/create".to_owned(),
        |name| format!("/containers/create?{}", query(&[("name", &name)])),
    );
    let created = match client.call(Method::POST, &path, Some(&body)).await {
        Err(failure) if failure.not_found() => {
            let image = options["image"].as_str().unwrap_or_default();
            pull(client, image, "").await?;
            client.call(Method::POST, &path, Some(&body)).await?
        }
        other => other?,
    };
    let id = created["Id"].as_str().unwrap_or_default().to_owned();
    client
        .call(
            Method::GET,
            &format!("/containers/{}/json", escaped(&id)),
            None,
        )
        .await?;
    client
        .call(
            Method::POST,
            &format!("/containers/{}/start", escaped(&id)),
            None,
        )
        .await?;
    Ok(id)
}

/// What the Bakery's throwaway containers are labeled with.
pub const BAKERY_VALUE: &str = "sealskin-bakery";

/// The Python provider's `run_once`: `script` run by `/bin/sh -c` in a detached container of
/// `image` (docker-py's `containers.run(detach=True)`: created, pulling the image with the SDK's own
/// credentials where the engine has none, inspected, started) on `network`, waited on for `timeout`, its standard output read,
/// and removed by force whatever happened; the exit code and what it printed.
///
/// # Errors
///
/// `Docker could not run '<image>': <why>` where the engine refused or did not answer in time.
pub async fn run_script(
    client: &Client,
    (image, script): (&str, &str),
    network: Option<&str>,
    instance: &str,
    timeout: std::time::Duration,
) -> Result<(i64, String), String> {
    let failed = |why: &dyn std::fmt::Display| format!("Docker could not run '{image}': {why}");
    let mut options = Map::new();
    options.insert("image".into(), json!(image));
    options.insert("entrypoint".into(), json!(["/bin/sh", "-c"]));
    options.insert("command".into(), json!([script]));
    options.insert("detach".into(), json!(true));
    options.insert("network".into(), json!(network));
    options.insert("labels".into(), helpers::labels(BAKERY_VALUE, instance));
    let (_, body) = create_body(&options).map_err(|why| failed(&why))?;
    let created = match client
        .call(Method::POST, "/containers/create", Some(&body))
        .await
    {
        Err(failure) if failure.not_found() => {
            pull(client, image, "")
                .await
                .map_err(|failure| failed(&failure))?;
            client
                .call(Method::POST, "/containers/create", Some(&body))
                .await
        }
        other => other,
    }
    .map_err(|failure| failed(&failure))?;
    let _working = helpers::Working::on(created["Id"].as_str().unwrap_or_default());
    let id = escaped(created["Id"].as_str().unwrap_or_default());
    let ran = async {
        client
            .call(Method::GET, &format!("/containers/{id}/json"), None)
            .await?;
        client
            .call(Method::POST, &format!("/containers/{id}/start"), None)
            .await?;
        let waited = client
            .raw(
                Method::POST,
                &format!("/containers/{id}/wait"),
                None,
                timeout,
            )
            .await?;
        let code = serde_json::from_slice::<Value>(&waited)
            .ok()
            .and_then(|waited| waited["StatusCode"].as_i64())
            .unwrap_or(1);
        let path = format!(
            "/containers/{id}/logs?{}",
            query(&[
                ("stderr", "0"),
                ("stdout", "1"),
                ("timestamps", "0"),
                ("follow", "0"),
                ("tail", "all"),
            ])
        );
        let logs = client
            .raw(Method::GET, &path, None, std::time::Duration::from_secs(60))
            .await?;
        let container = client
            .call(Method::GET, &format!("/containers/{id}/json"), None)
            .await?;
        let out = if container["Config"]["Tty"].as_bool() == Some(true) {
            logs.to_vec()
        } else {
            docker::demux(&logs, true, false)
        };
        Ok::<_, docker::Failure>((code, String::from_utf8_lossy(&out).into_owned()))
    }
    .await;
    if let Err(failure) = client
        .call(
            Method::DELETE,
            &format!(
                "/containers/{id}?{}",
                query(&[("v", "True"), ("link", "False"), ("force", "True")])
            ),
            None,
        )
        .await
    {
        log::warn!("Could not remove the throwaway container of '{image}': {failure}");
    }
    ran.map_err(|failure| failed(&failure))
}

/// Point a container's default route at its VPN gateway: the gateway image run in the container's
/// network namespace with `NET_ADMIN`, which the container itself never gets; the route outlives
/// the helper.
async fn route_through(
    client: &Client,
    container_id: &str,
    vpn: &Gateway<'_>,
    instance: &str,
) -> Result<String, docker::Failure> {
    let mut options = Map::new();
    options.insert("image".into(), json!(vpn.image));
    options.insert("command".into(), json!(["route", vpn.gateway_ip]));
    options.insert(
        "network_mode".into(),
        json!(format!("container:{container_id}")),
    );
    options.insert("cap_add".into(), json!(["NET_ADMIN"]));
    options.insert(
        "labels".into(),
        helpers::labels(crate::vpn::gateways::HELPER_VALUE, instance),
    );
    run_once(client, &options).await
}

/// Points the default route at `$1`, and the names at `$2` in the `/etc/resolv.conf` the engine made
/// for the container whose network namespace this runs in, which it shares with it. A file of the
/// host's that the container mounts there is shared as well, writable, and left as it is, though it
/// may name the engine's resolver where the host is a container itself: only the engine's own is
/// mounted from its `containers/<id>/`.
const ROUTE_AND_NAMES: &str = r#"set -e
ip route replace default via "$1"
grep -q '/containers/[0-9a-f]*/resolv.conf /etc/resolv.conf ' /proc/self/mountinfo || exit 0
grep -q '^nameserver 127\.0\.0\.11' /etc/resolv.conf || exit 0
names=$(sed "s/^nameserver .*/nameserver $2/" /etc/resolv.conf)
echo "$names" > /etc/resolv.conf"#;

/// Point a session container's default route at the node's router, and its names at its resolver
/// where the engine's would not ask that one ([`Client::asks_named_servers`]), from the gateway
/// image run in the container's namespace as [`route_through`] does for a VPN gateway.
async fn route_to(
    client: &Client,
    container_id: &str,
    image: &str,
    own: &networks::Own,
    instance: &str,
) -> Result<String, docker::Failure> {
    let command = if client.asks_named_servers() {
        json!(["route", own.via])
    } else {
        json!(["sh", "-c", ROUTE_AND_NAMES, "sh", own.via, own.resolver])
    };
    let mut options = Map::new();
    options.insert("image".into(), json!(image));
    options.insert("command".into(), command);
    options.insert(
        "network_mode".into(),
        json!(format!("container:{container_id}")),
    );
    options.insert("cap_add".into(), json!(["NET_ADMIN"]));
    options.insert(
        "labels".into(),
        helpers::labels(crate::vpn::gateways::HELPER_VALUE, instance),
    );
    run_once(client, &options).await
}

/// A container run to its end: created (its image pulled first where the engine has none, with the
/// SDK's own credentials alone), started, waited for, read, and removed; what it printed on its
/// standard output. Its log is a file whatever the engine's default, and is read once it ended:
/// Podman's default, the journal, may not hold the last lines yet, and following it may never end
/// where the container ends at that moment.
///
/// # Errors
///
/// The engine's refusal, or the container's own failure with what it printed on standard error.
pub async fn run_once(
    client: &Client,
    options: &Map<String, Value>,
) -> Result<String, docker::Failure> {
    let (_, mut body) = create_body(options).map_err(|why| docker::Failure {
        status: None,
        message: why,
    })?;
    body["HostConfig"]["LogConfig"] = json!({ "Type": "json-file" });
    let created = match client
        .call(Method::POST, "/containers/create", Some(&body))
        .await
    {
        Err(failure) if failure.not_found() => {
            let image = options["image"].as_str().unwrap_or_default();
            pull(client, image, "").await?;
            client
                .call(Method::POST, "/containers/create", Some(&body))
                .await?
        }
        other => other?,
    };
    let _working = helpers::Working::on(created["Id"].as_str().unwrap_or_default());
    let id = escaped(created["Id"].as_str().unwrap_or_default());
    client
        .call(Method::POST, &format!("/containers/{id}/start"), None)
        .await?;
    let waited = client
        .raw(
            Method::POST,
            &format!("/containers/{id}/wait"),
            None,
            std::time::Duration::from_secs(300),
        )
        .await?;
    let waited: Value = serde_json::from_slice(&waited).map_err(|why| docker::Failure {
        status: None,
        message: why.to_string(),
    })?;
    let logs = async |stdout: &str, stderr: &str| {
        let path = format!(
            "/containers/{id}/logs?{}",
            query(&[
                ("stderr", stderr),
                ("stdout", stdout),
                ("timestamps", "0"),
                ("follow", "0"),
                ("tail", "all"),
            ])
        );
        client
            .raw(Method::GET, &path, None, std::time::Duration::from_secs(60))
            .await
    };
    let out = docker::demux(&logs("1", "0").await?, true, false);
    let code = waited["StatusCode"].as_i64().unwrap_or(1);
    let err = if code == 0 {
        Vec::new()
    } else {
        docker::demux(&logs("0", "1").await?, false, true)
    };
    client
        .call(
            Method::DELETE,
            &format!(
                "/containers/{id}?{}",
                query(&[("v", "False"), ("link", "False"), ("force", "False")])
            ),
            None,
        )
        .await?;
    if code != 0 {
        return Err(docker::Failure {
            status: None,
            message: format!(
                "Command '{}' in image '{}' returned non-zero exit status {code}: {}",
                crate::launch::python_str(&options["command"]),
                options["image"].as_str().unwrap_or_default(),
                String::from_utf8_lossy(&err).trim_end()
            ),
        });
    }
    Ok(String::from_utf8_lossy(&out).into_owned())
}

/// `path` of an image as the engine's archive of it, from a container of the image that never
/// starts (docker-py's `containers.create`, then `get_archive`), labelled as an instance of this
/// server so a leaked one goes with the orphans, and removed after.
///
/// # Errors
///
/// No engine, an image it cannot make a container of, or no such directory in it.
pub async fn export_web_client(
    image: &str,
    path: &str,
    image_mirrors: &str,
    instance_name: &str,
) -> Result<Vec<u8>, String> {
    let other = |why: &dyn std::fmt::Display| {
        format!("Docker could not export '{path}' from '{image}': {why}")
    };
    let client = client().await.map_err(|error| other(&error))?;
    let mut labels = Map::new();
    labels.insert(MANAGED_BY_LABEL.into(), json!("sealskin"));
    labels.insert(INSTANCE_LABEL.into(), json!(instance_name));
    labels.insert("app.kubernetes.io/component".into(), json!("web-export"));
    let mut options = Map::new();
    options.insert(
        "image".into(),
        json!(crate::registries::mirror(image, image_mirrors)),
    );
    options.insert("entrypoint".into(), json!(["true"]));
    options.insert("network_disabled".into(), json!(true));
    options.insert("labels".into(), Value::Object(labels));
    let (_, body) = create_body(&options).map_err(|why| other(&why))?;
    let exported = async {
        let created = client
            .call(Method::POST, "/containers/create", Some(&body))
            .await?;
        let id = escaped(created["Id"].as_str().unwrap_or_default());
        let archive = async {
            client
                .call(Method::GET, &format!("/containers/{id}/json"), None)
                .await?;
            client
                .raw(
                    Method::GET,
                    &format!("/containers/{id}/archive?{}", query(&[("path", path)])),
                    None,
                    std::time::Duration::from_secs(60),
                )
                .await
        }
        .await;
        if let Err(failure) = client
            .call(
                Method::DELETE,
                &format!(
                    "/containers/{id}?{}",
                    query(&[("v", "True"), ("link", "False"), ("force", "True")])
                ),
                None,
            )
            .await
        {
            log::warn!("Could not remove the export container of '{image}': {failure}");
        }
        archive
    }
    .await;
    match exported {
        Ok(bytes) => Ok(bytes.to_vec()),
        Err(failure) if failure.not_found() => Err(format!(
            "'{path}' is not in image '{image}': {}",
            failure.message
        )),
        Err(failure) => Err(other(&failure)),
    }
}

/// Remove the container a launch created under `name` and could not start, where it never ran
/// and carries the session's label.
async fn remove_unstarted(client: &Client, name: &str, session_id: &str) {
    let Ok(container) = client
        .call(
            Method::GET,
            &format!("/containers/{}/json", escaped(name)),
            None,
        )
        .await
    else {
        return;
    };
    if status_of(&container) != "created"
        || container["Config"]["Labels"][SESSION_LABEL] != session_id
    {
        return;
    }
    let id = container["Id"].as_str().unwrap_or_default();
    if let Err(failure) = client
        .call(
            Method::DELETE,
            &format!(
                "/containers/{}?{}",
                escaped(id),
                query(&[("v", "True"), ("link", "False"), ("force", "False")])
            ),
            None,
        )
        .await
    {
        log::warn!("Could not remove the unstarted container '{name}': {failure}");
    }
}

/// `POST` a JSON document to a plain HTTP address, through the environment's proxy for it as
/// httpx posts one; its status.
pub(crate) async fn post_json(
    url: &str,
    headers: &[(&str, String)],
    body: &Value,
    timeout: std::time::Duration,
) -> Result<u16, String> {
    let exchange = async {
        let mut request = hyper::Request::builder()
            .method(Method::POST)
            .uri(url)
            .header("content-type", "application/json");
        for (name, value) in headers {
            request = request.header(*name, value);
        }
        let request = request
            .body(http_body_util::Full::new(axum::body::Bytes::from(
                body.to_string(),
            )))
            .map_err(|error| error.to_string())?;
        let answer = crate::fetch::send_env(request).await?;
        Ok(answer.status().as_u16())
    };
    tokio::time::timeout(timeout, exchange)
        .await
        .map_err(|_| "timed out".to_owned())?
}

/// Poll the instance's web endpoint until it answers, then let its stream route come up, or seed
/// a room's tokens; the instance's address. `current_ip` tells where the instance answers now,
/// none while it has no address, and fails where the backend cannot be asked.
///
/// # Errors
///
/// 504 for an instance that never answers.
pub(crate) async fn wait_until_ready<F, Fut>(
    mut current_ip: F,
    port: &Value,
    env: &Map<String, Value>,
    room: Option<&Room>,
    session_id: &str,
    step: &Step,
) -> Result<String, LaunchError>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Result<Option<String>, String>>,
{
    use base64::Engine as _;
    step("waiting", &[]);
    let text = |name: &str| env.get(name).and_then(Value::as_str);
    let auth = match (text("CUSTOM_USER"), text("PASSWORD")) {
        (Some(user), Some(password)) => Some(format!(
            "Basic {}",
            base64::engine::general_purpose::STANDARD.encode(format!("{user}:{password}"))
        )),
        _ => None,
    };
    let auth_header: Vec<(&str, String)> = auth
        .iter()
        .map(|auth| ("Authorization", auth.clone()))
        .collect();
    let subfolder = text("SUBFOLDER").unwrap_or("/");
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(READY_SECONDS);
    let mut passed = false;
    while tokio::time::Instant::now() < deadline {
        let ip = match current_ip().await {
            Ok(ip) => ip,
            Err(failure) => {
                crate::log_as!(
                    "app.providers.base_provider",
                    warn,
                    "[{session_id}] Error during readiness check: {failure}"
                );
                tokio::time::sleep(std::time::Duration::from_secs(2)).await;
                continue;
            }
        };
        let Some(ip) = ip else {
            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
            continue;
        };
        let address = host_port(&ip, port);
        if !passed {
            let url = format!("http://{address}{subfolder}");
            match crate::fetch::get(
                &url,
                true,
                std::time::Duration::from_secs(2),
                "",
                &auth_header,
                Some(READY_BYTES),
            )
            .await
            {
                Ok(answer) if answer.status == 200 => {
                    crate::log_as!(
                        "app.providers.base_provider",
                        info,
                        "[{session_id}] Basic health check passed for {url}"
                    );
                    passed = true;
                    if room.is_none() {
                        wait_for_stream(session_id, &url, &auth_header).await;
                        return Ok(ip);
                    }
                }
                Ok(_) => {
                    tokio::time::sleep(std::time::Duration::from_secs(2)).await;
                    continue;
                }
                Err(_) => crate::log_as!(
                    "app.providers.base_provider",
                    debug,
                    "[{session_id}] Health check pending..."
                ),
            }
        }
        if passed && let Some(room) = room {
            crate::log_as!(
                "app.providers.base_provider",
                info,
                "[{session_id}] Performing collaboration health check..."
            );
            let mut stacked = vec![(
                "Selkies-Authorization",
                format!("Bearer {}", room.master_token),
            )];
            stacked.extend(auth_header.iter().cloned());
            let targets = [
                (
                    format!(
                        "http://{address}{}/api/tokens",
                        subfolder.trim_end_matches('/')
                    ),
                    stacked,
                ),
                (
                    format!("http://{}/tokens", host_port(&ip, &json!(8083))),
                    vec![("Authorization", format!("Bearer {}", room.master_token))],
                ),
            ];
            for (url, headers) in &targets {
                match post_json(
                    url,
                    headers,
                    &room.initial_tokens,
                    std::time::Duration::from_secs(5),
                )
                .await
                {
                    Ok(200) => {
                        crate::log_as!(
                            "app.providers.base_provider",
                            info,
                            "[{session_id}] Collaboration health check passed. Initial tokens set."
                        );
                        return Ok(ip);
                    }
                    Ok(status) => crate::log_as!(
                        "app.providers.base_provider",
                        warn,
                        "[{session_id}] Collaboration health check failed with status {status} at {url}"
                    ),
                    Err(error) => crate::log_as!(
                        "app.providers.base_provider",
                        debug,
                        "[{session_id}] Collaboration control plane not reachable at {url}: {error}"
                    ),
                }
            }
            crate::log_as!(
                "app.providers.base_provider",
                warn,
                "[{session_id}] Collaboration health check failed on all endpoints."
            );
        }
        tokio::time::sleep(std::time::Duration::from_secs(2)).await;
    }
    crate::log_as!(
        "app.providers.base_provider",
        error,
        "[{session_id}] Instance failed to become ready in time."
    );
    Err(LaunchError::Refused(
        hyper::StatusCode::GATEWAY_TIMEOUT,
        "Container failed to become ready in time.".into(),
    ))
}

/// Wait until the session's stream route answers anything but 404, as its page already does.
async fn wait_for_stream(session_id: &str, base_url: &str, auth_header: &[(&str, String)]) {
    let deadline =
        tokio::time::Instant::now() + std::time::Duration::from_secs(STREAM_GRACE_SECONDS);
    let url = format!("{}/api/websockets", base_url.trim_end_matches('/'));
    while tokio::time::Instant::now() < deadline {
        if let Ok(answer) = crate::fetch::get(
            &url,
            false,
            std::time::Duration::from_secs(2),
            "",
            auth_header,
            Some(READY_BYTES),
        )
        .await
            && answer.status != 404
        {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    }
    crate::log_as!(
        "app.providers.base_provider",
        warn,
        "[{session_id}] The stream route still answers 404; opening the session as it is."
    );
}

/// The id, short id, and digests of a local image, none where the engine has no such image.
///
/// # Errors
///
/// No engine: docker-py's client raises before it asks.
pub async fn local_image_info(image: &str, image_mirrors: &str) -> Result<Option<Value>, Error> {
    let client = client().await?;
    let reference = crate::registries::mirror(image, image_mirrors);
    match client
        .call(
            Method::GET,
            &format!("/images/{}/json", escaped(&reference)),
            None,
        )
        .await
    {
        Ok(found) => {
            let id = found["Id"].as_str().unwrap_or_default().to_owned();
            let short: String = if id.starts_with("sha256:") {
                id.chars().take(19).collect()
            } else {
                id.chars().take(12).collect()
            };
            Ok(Some(json!({
                "id": id,
                "short_id": short.rsplit(':').next().unwrap_or_default(),
                "digests": found["RepoDigests"].as_array().cloned().unwrap_or_default(),
            })))
        }
        Err(failure) if failure.not_found() => Ok(None),
        Err(failure) if failure.status.is_none() => Err(failure.into()),
        Err(failure) => {
            log::error!("Docker API error getting local image info for '{image}': {failure}");
            Ok(None)
        }
    }
}

/// The digest the registry serves for an image now, none where it cannot be told.
///
/// # Errors
///
/// No engine.
pub async fn remote_image_digest(
    image: &str,
    image_mirrors: &str,
    registry_auth_path: &str,
) -> Result<Option<String>, Error> {
    let client = client().await?;
    let reference = crate::registries::mirror(image, image_mirrors);
    let headers = match registry_auth(&reference, registry_auth_path).await {
        Ok(headers) => headers,
        Err(failure) => {
            log::error!("Docker API error inspecting remote image '{image}': {failure}");
            return Ok(None);
        }
    };
    let answered = client
        .raw_with(
            Method::GET,
            &format!("/distribution/{}/json", escaped(&reference)),
            None,
            &headers,
            std::time::Duration::from_secs(60),
        )
        .await;
    match answered {
        Ok(bytes) => Ok(serde_json::from_slice::<Value>(&bytes)
            .ok()
            .and_then(|found| found["Descriptor"]["digest"].as_str().map(str::to_owned))),
        // Podman before 6.2 has no such endpoint, and its 404 says nothing about the image.
        Err(failure) if failure.not_found() && client.is_podman().await => {
            let auths = crate::registries::registry_auths(HashMap::new(), registry_auth_path);
            Ok(crate::registries::distribution::digest(&reference, &auths)
                .await
                .map_err(|error| {
                    log::warn!("Could not resolve the digest of image '{image}': {error}");
                })
                .ok())
        }
        Err(failure) if failure.not_found() => {
            log::warn!("Image '{image}' not found in remote registry.");
            Ok(None)
        }
        Err(failure) if failure.status.is_none() => {
            log::error!("Docker error inspecting remote image '{image}': {failure}");
            Ok(None)
        }
        Err(failure) => {
            log::error!("Docker API error inspecting remote image '{image}': {failure}");
            Ok(None)
        }
    }
}

/// The prefix of the VPN gateways' networks, which are no way out for the server.
const VPN_NETWORK_PREFIX: &str = "sealskin-vpn-";
/// The files Docker and Podman place at a container's root.
const CONTAINER_MARKERS: [&str; 2] = ["/.dockerenv", "/run/.containerenv"];

/// The id of the container this process runs in, as its mounts show it; empty on a host.
fn own_id_in(mounts: &str) -> String {
    let pattern = regex::Regex::new(r"/(?:overlay-)?containers/([0-9a-f]{64})/").ok();
    pattern
        .and_then(|pattern| pattern.captures(mounts).map(|found| found[1].to_owned()))
        .unwrap_or_default()
}

/// What tells this process's container apart: its host name, its id where its mounts show it,
/// and whether an engine's marker file is in it.
struct Own {
    hostname: String,
    id: String,
    marked: bool,
}

impl Own {
    async fn here() -> Self {
        tokio::task::spawn_blocking(|| {
            let hostname = std::fs::read_to_string("/proc/sys/kernel/hostname").unwrap_or_default();
            let mounts = std::fs::read_to_string("/proc/self/mountinfo").unwrap_or_default();
            Self {
                hostname: hostname.trim().to_owned(),
                id: own_id_in(&mounts),
                marked: CONTAINER_MARKERS
                    .iter()
                    .any(|marker| Path::new(marker).exists()),
            }
        })
        .await
        .unwrap_or(Self {
            hostname: String::new(),
            id: String::new(),
            marked: false,
        })
    }
}

fn taken(name: &str) -> String {
    format!(
        "Docker runs another container, '{name}', under this server's name. A server's name is its identity: its sessions, its records, and its place in a cluster go by it. Stop that container, or give this server a name of its own (its container's name and host name, or SEALSKIN_NODE_NAME)."
    )
}

fn name_of(container: &Value) -> String {
    container["Name"]
        .as_str()
        .unwrap_or_default()
        .trim_start_matches('/')
        .to_owned()
}

/// The server's own container: the one whose host name is this process's, by that name or
/// `sealskin`; none on a host.
async fn own_container(
    client: &Client,
    node_name: &str,
    own: &Own,
) -> Result<Option<Value>, Result<String, Error>> {
    let hostname = own.hostname.as_str();
    for candidate in [hostname, "sealskin"] {
        let Some(found) = inspect(client, candidate).await.map_err(Err)? else {
            continue;
        };
        let id = found["Id"].as_str().unwrap_or_default();
        if found["Config"]["Hostname"] == hostname || id.starts_with(hostname) {
            let running = status_of(&found) == "running";
            if (!own.id.is_empty() && id != own.id) || (own.id.is_empty() && !own.marked && running)
            {
                return Err(Ok(taken(&name_of(&found))));
            }
            return Ok(Some(found));
        }
    }
    if !node_name.is_empty()
        && let Some(named) = inspect(client, node_name).await.map_err(Err)?
        && status_of(&named) == "running"
        && named["Id"].as_str() != Some(own.id.as_str())
    {
        return Err(Ok(taken(&name_of(&named))));
    }
    Ok(None)
}

/// The host's ports the server's container publishes its API and session ports on, logged as
/// `inspect_self` logs them.
fn published_ports(
    settings: &crate::settings::Settings,
    container: &Value,
) -> (Option<i64>, Option<i64>) {
    let ports = container["NetworkSettings"]["Ports"]
        .as_object()
        .filter(|ports| !ports.is_empty());
    let Some(ports) = ports else {
        crate::log_as!(
            "app.docker_utils",
            info,
            "Container '{}' has no port mappings to inspect.",
            name_of(container)
        );
        return (None, None);
    };
    let published = |internal: i64, what: &str| {
        let host_port = ports
            .get(&format!("{internal}/tcp"))?
            .get(0)?
            .get("HostPort")?
            .as_str()
            .filter(|port| !port.is_empty())?
            .parse::<i64>()
            .ok()?;
        crate::log_as!(
            "app.docker_utils",
            info,
            "Discovered external {what} port mapping: {internal} -> {host_port}"
        );
        Some(host_port)
    };
    (
        published(settings.api_port, "API"),
        published(settings.session_port, "Session"),
    )
}

/// What the engine shows of the server's own container: its mounts, network, and name, as
/// `inspect_self_container` reads them; the host's defaults on a host.
///
/// # Errors
///
/// Another container runs under this server's name, which stops the start.
pub async fn inspect_self(
    settings: &crate::settings::Settings,
) -> Result<(crate::running::Host, (Option<i64>, Option<i64>)), String> {
    if !Path::new("/var/run/docker.sock").exists() {
        crate::log_as!(
            "app.docker_utils",
            info,
            "Docker socket not found. Assuming running on host."
        );
        return Ok((crate::running::Host::on_host(), (None, None)));
    }
    inspect_self_as(settings, client().await, &Own::here().await).await
}

/// The name of the server's own container in Docker, none on a host or where the engine does not
/// say; the node's name where `node_name` sets none.
pub async fn own_container_name(settings: &crate::settings::Settings) -> String {
    if !Path::new("/var/run/docker.sock").exists() {
        return String::new();
    }
    let Ok(client) = client().await else {
        return String::new();
    };
    match own_container(&client, &settings.node_name, &Own::here().await).await {
        Ok(Some(container)) => name_of(&container),
        // A name another container runs under stops the start in `inspect_self`.
        _ => String::new(),
    }
}

/// [`inspect_self`] with the engine's client and this process as `own` tells it.
async fn inspect_self_as(
    settings: &crate::settings::Settings,
    client: Result<Client, Error>,
    own: &Own,
) -> Result<(crate::running::Host, (Option<i64>, Option<i64>)), String> {
    let node_name = settings.node_name.as_str();
    let mut host = crate::running::Host::on_host();
    host.instance_name.clone_from(&own.hostname);
    let found = match client {
        Ok(client) => own_container(&client, node_name, own).await,
        Err(error) => Err(Err(error)),
    };
    let container = match found {
        Ok(Some(container)) => container,
        Ok(None) => {
            crate::log_as!(
                "app.docker_utils",
                warn,
                "Could not find this server's own container by host name '{}' or the name 'sealskin'. Path remapping will be disabled.",
                host.instance_name
            );
            return Ok((host, (None, None)));
        }
        Err(Ok(taken)) => {
            crate::log_as!("app.docker_utils", error, "{taken}");
            return Err(taken);
        }
        Err(Err(error)) => {
            crate::log_as!(
                "app.docker_utils",
                warn,
                "Could not inspect self in Docker. Path mapping disabled. Error: {error}"
            );
            return Ok((host, (None, None)));
        }
    };
    host.instance_name = name_of(&container);
    crate::log_as!(
        "app.docker_utils",
        info,
        "Found self-container '{}'. Inspecting mounts.",
        host.instance_name
    );
    for mount in container["Mounts"].as_array().into_iter().flatten() {
        if let (Some(source), Some(destination)) =
            (mount["Source"].as_str(), mount["Destination"].as_str())
            && !source.is_empty()
            && !destination.is_empty()
        {
            match host
                .path_prefix_map
                .iter_mut()
                .find(|(prefix, _)| prefix == destination)
            {
                Some(kept) => source.clone_into(&mut kept.1),
                None => host
                    .path_prefix_map
                    .push((destination.to_owned(), source.to_owned())),
            }
        }
    }
    if host.path_prefix_map.is_empty() {
        crate::log_as!(
            "app.docker_utils",
            warn,
            "Could not find any usable mount points on the current container."
        );
    } else {
        let prefixes: Vec<String> = host
            .path_prefix_map
            .iter()
            .map(|(prefix, host)| {
                format!(
                    "{}: {}",
                    crate::users::python_repr(prefix),
                    crate::users::python_repr(host)
                )
            })
            .collect();
        crate::log_as!(
            "app.docker_utils",
            info,
            "Detected container mount prefixes: {{{}}}",
            prefixes.join(", ")
        );
    }
    let networks = container["NetworkSettings"]["Networks"].as_object();
    let first = networks.into_iter().flatten().find(|(name, _)| {
        !name.starts_with(VPN_NETWORK_PREFIX) && !name.starts_with(networks::NAME_PREFIX)
    });
    match first {
        Some((name, network)) => {
            host.network = Some(name.clone());
            if let Some(gateway) = network["Gateway"]
                .as_str()
                .filter(|gateway| !gateway.is_empty())
            {
                gateway.clone_into(&mut host.address);
            }
            crate::log_as!(
                "app.docker_utils",
                info,
                "Discovered self-container network: {name}"
            );
        }
        None => crate::log_as!(
            "app.docker_utils",
            error,
            "This server's container is on no network (network mode '{}'), so it cannot reach the sessions it starts. Run it on a network of its own, such as one made with `podman network create sealskin` and joined with `--network sealskin`.",
            container["HostConfig"]["NetworkMode"]
                .as_str()
                .unwrap_or_default()
        ),
    }
    let ports = published_ports(settings, &container);
    Ok((host, ports))
}
