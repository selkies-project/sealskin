// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The Docker provider: sessions as containers of the engine [`crate::docker`] reaches, as the
//! Python server's `providers/docker_provider.py` runs them through docker-py.
//!
//! A container is labelled as this server's (`app.kubernetes.io/managed-by: sealskin`, the
//! instance's name, the session's id), so the reconcile pass finds those no session references.
//! Every operation first takes the shared client, which fails with [`docker::UNREACHABLE`]
//! where no engine answers, as docker-py's does.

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

/// The containers this server labelled as `instance`'s, with when they were made.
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
        let created = client
            .call(
                Method::POST,
                &format!("/containers/{}/exec", escaped(instance_id)),
                Some(&json!({
                    "Container": instance_id,
                    "AttachStdin": false,
                    "AttachStdout": true,
                    "AttachStderr": true,
                    "Tty": false,
                    "Privileged": false,
                    "User": "",
                    "Cmd": ["bash", "-c", OPEN_URL_SCRIPT, "sealskin-open", url],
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
        Ok::<_, docker::Failure>(done["ExitCode"].as_i64() == Some(0))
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
    let config = &launch.spec.app_config["provider_config"];
    let overrides = config["docker_overrides"]
        .as_object()
        .cloned()
        .unwrap_or_default();
    let network = overrides
        .get("network_mode")
        .filter(|mode| crate::users::truthy(Some(mode)))
        .or_else(|| overrides.get("network"))
        .and_then(Value::as_str)
        .map(str::to_owned)
        .or_else(|| launch.network.clone());
    if network.as_deref() != Some("host") {
        return run(launch).await;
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
    run(launch).await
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
    let (repository, tag) = match reference.rsplit_once(':') {
        Some((repository, tag)) if !tag.contains('/') => (repository, tag),
        _ => (reference, "latest"),
    };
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

/// Whether the engine is Podman, which serves Docker's API with GPUs of its own.
pub(crate) async fn engine_is_podman(client: &Client) -> bool {
    static PODMAN: tokio::sync::OnceCell<bool> = tokio::sync::OnceCell::const_new();
    *PODMAN
        .get_or_init(|| async {
            client
                .call(Method::GET, "/version", None)
                .await
                .ok()
                .and_then(|version| version["Components"].as_array().cloned())
                .is_some_and(|components| {
                    components.iter().any(|component| {
                        component["Name"]
                            .as_str()
                            .is_some_and(|name| name.to_lowercase().contains("podman"))
                    })
                })
        })
        .await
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

async fn run(launch: Launch<'_>) -> Result<Instance, LaunchError> {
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
            pull(&client, &image, registry_auth_path).await?;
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
        if kind == "nvidia" && engine_is_podman(&client).await {
            // Podman gives no GPU for the runtime and an index; its GPUs are CDI devices.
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
            log::error!("[{session_id}] Docker API error on launch: {failure}");
            if failure.not_found() && failure.message.contains("image") {
                return Err(LaunchError::Refused(
                    hyper::StatusCode::INTERNAL_SERVER_ERROR,
                    format!("Application image '{image}' not found on host."),
                ));
            }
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
        && let Err(failure) = route_through(&client, &container_id, vpn).await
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
    let port = config["port"].clone();
    let current_ip = || async {
        client
            .call(
                Method::GET,
                &format!("/containers/{}/json", escaped(&container_id)),
                None,
            )
            .await
            .map(|container| container_ip(&container, &host.address).filter(|ip| !ip.is_empty()))
            .map_err(|failure| failure.to_string())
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
    timeout: std::time::Duration,
) -> Result<(i64, String), String> {
    let failed = |why: &dyn std::fmt::Display| format!("Docker could not run '{image}': {why}");
    let mut options = Map::new();
    options.insert("image".into(), json!(image));
    options.insert("entrypoint".into(), json!(["/bin/sh", "-c"]));
    options.insert("command".into(), json!([script]));
    options.insert("detach".into(), json!(true));
    options.insert("network".into(), json!(network));
    options.insert("labels".into(), json!({ MANAGED_BY_LABEL: BAKERY_VALUE }));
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
        json!({ MANAGED_BY_LABEL: crate::vpn::gateways::HELPER_VALUE }),
    );
    run_once(client, &options).await
}

/// docker-py's `containers.run(remove=True)` waited on: create (pulling the image first where the
/// engine has none, with the SDK's own credentials alone), inspect, start, its standard output followed to the end, the exit waited
/// for, its standard error read where it failed, and removed; what it printed.
///
/// # Errors
///
/// The engine's refusal, or the container's own failure with what it printed on standard error.
pub async fn run_once(
    client: &Client,
    options: &Map<String, Value>,
) -> Result<String, docker::Failure> {
    let (_, body) = create_body(options).map_err(|why| docker::Failure {
        status: None,
        message: why,
    })?;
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
    let id = escaped(created["Id"].as_str().unwrap_or_default());
    let container = client
        .call(Method::GET, &format!("/containers/{id}/json"), None)
        .await?;
    client
        .call(Method::POST, &format!("/containers/{id}/start"), None)
        .await?;
    let logged = matches!(
        container["HostConfig"]["LogConfig"]["Type"].as_str(),
        Some("json-file" | "journald")
    );
    let logs = |stdout: &'static str, stderr: &'static str, follow: &'static str| {
        let path = format!(
            "/containers/{id}/logs?{}",
            query(&[
                ("stderr", stderr),
                ("stdout", stdout),
                ("timestamps", "0"),
                ("follow", follow),
                ("tail", "all"),
            ])
        );
        let inspected = format!("/containers/{id}/json");
        async move {
            let bytes = client
                .raw(
                    Method::GET,
                    &path,
                    None,
                    std::time::Duration::from_secs(300),
                )
                .await?;
            // docker-py asks whether the container has a TTY once the logs answer.
            client.call(Method::GET, &inspected, None).await?;
            Ok::<_, docker::Failure>(bytes)
        }
    };
    let out = if logged {
        docker::demux(&logs("1", "0", "1").await?, true, false)
    } else {
        Vec::new()
    };
    let waited = client
        .call(Method::POST, &format!("/containers/{id}/wait"), None)
        .await?;
    let code = waited["StatusCode"].as_i64().unwrap_or(1);
    let err = if code == 0 {
        Vec::new()
    } else {
        docker::demux(&logs("0", "1", "0").await?, false, true)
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

/// `POST` a JSON document to a plain HTTP address; its status.
pub(crate) async fn post_json(
    url: &str,
    headers: &[(&str, String)],
    body: &Value,
    timeout: std::time::Duration,
) -> Result<u16, String> {
    let parsed = url::Url::parse(url).map_err(|error| error.to_string())?;
    let address = format!(
        "{}:{}",
        parsed.host_str().unwrap_or_default(),
        parsed.port_or_known_default().unwrap_or(80)
    );
    let target = match parsed.query() {
        Some(query) => format!("{}?{query}", parsed.path()),
        None => parsed.path().to_owned(),
    };
    let exchange = async {
        let stream = tokio::net::TcpStream::connect(&address)
            .await
            .map_err(|error| error.to_string())?;
        let (mut sender, connection) =
            hyper::client::conn::http1::handshake(hyper_util::rt::TokioIo::new(stream))
                .await
                .map_err(|error| error.to_string())?;
        tokio::spawn(connection);
        let mut request = hyper::Request::builder()
            .method(Method::POST)
            .uri(target)
            .header("host", &address)
            .header("content-type", "application/json");
        for (name, value) in headers {
            request = request.header(*name, value);
        }
        let request = request
            .body(http_body_util::Full::new(axum::body::Bytes::from(
                body.to_string(),
            )))
            .map_err(|error| error.to_string())?;
        let answer = sender
            .send_request(request)
            .await
            .map_err(|error| error.to_string())?;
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
                log::warn!("[{session_id}] Error during readiness check: {failure}");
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
                None,
            )
            .await
            {
                Ok(answer) if answer.status == 200 => {
                    log::info!("[{session_id}] Basic health check passed for {url}");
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
                Err(_) => log::debug!("[{session_id}] Health check pending..."),
            }
        }
        if passed && let Some(room) = room {
            log::info!("[{session_id}] Performing collaboration health check...");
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
                        log::info!(
                            "[{session_id}] Collaboration health check passed. Initial tokens set."
                        );
                        return Ok(ip);
                    }
                    Ok(status) => log::warn!(
                        "[{session_id}] Collaboration health check failed with status {status} at {url}"
                    ),
                    Err(error) => log::debug!(
                        "[{session_id}] Collaboration control plane not reachable at {url}: {error}"
                    ),
                }
            }
            log::warn!("[{session_id}] Collaboration health check failed on all endpoints.");
        }
        tokio::time::sleep(std::time::Duration::from_secs(2)).await;
    }
    log::error!("[{session_id}] Instance failed to become ready in time.");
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
            None,
        )
        .await
            && answer.status != 404
        {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    }
    log::warn!("[{session_id}] The stream route still answers 404; opening the session as it is.");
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
        Err(failure) if failure.not_found() => {
            log::warn!("Image '{image}' not found in remote registry.");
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
        log::info!(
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
        log::info!("Discovered external {what} port mapping: {internal} -> {host_port}");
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
        log::info!("Docker socket not found. Assuming running on host.");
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
            log::warn!(
                "Could not find this server's own container by host name '{}' or the name 'sealskin'. Path remapping will be disabled.",
                host.instance_name
            );
            return Ok((host, (None, None)));
        }
        Err(Ok(taken)) => {
            log::error!("{taken}");
            return Err(taken);
        }
        Err(Err(error)) => {
            log::warn!("Could not inspect self in Docker. Path mapping disabled. Error: {error}");
            return Ok((host, (None, None)));
        }
    };
    host.instance_name = name_of(&container);
    log::info!(
        "Found self-container '{}'. Inspecting mounts.",
        host.instance_name
    );
    for mount in container["Mounts"].as_array().into_iter().flatten() {
        if let (Some(source), Some(destination)) =
            (mount["Source"].as_str(), mount["Destination"].as_str())
            && !source.is_empty()
            && !destination.is_empty()
        {
            host.path_prefix_map
                .retain(|(prefix, _)| prefix != destination);
            host.path_prefix_map
                .push((destination.to_owned(), source.to_owned()));
        }
    }
    if host.path_prefix_map.is_empty() {
        log::warn!("Could not find any usable mount points on the current container.");
    }
    let networks = container["NetworkSettings"]["Networks"].as_object();
    let first = networks
        .into_iter()
        .flatten()
        .find(|(name, _)| !name.starts_with(VPN_NETWORK_PREFIX));
    match first {
        Some((name, network)) => {
            host.network = Some(name.clone());
            if let Some(gateway) = network["Gateway"]
                .as_str()
                .filter(|gateway| !gateway.is_empty())
            {
                gateway.clone_into(&mut host.address);
            }
            log::info!("Discovered self-container network: {name}");
        }
        None => log::error!(
            "This server's container is on no network (network mode '{}'), so it cannot reach the sessions it starts. Run it on a network of its own, such as one made with `podman network create sealskin` and joined with `--network sealskin`.",
            container["HostConfig"]["NetworkMode"]
                .as_str()
                .unwrap_or_default()
        ),
    }
    let ports = published_ports(settings, &container);
    Ok((host, ports))
}
