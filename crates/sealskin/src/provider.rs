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

use hyper::Method;
use serde_json::{Value, json};

use crate::docker::{self, Client, escaped};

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
                .call(Method::DELETE, &format!("/containers/{id}?v=True"), None)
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
                    &format!("/containers/{}?v=True&force=True", escaped(instance_id)),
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
                "/containers/json?all=1&filters={}",
                escaped(&filters.to_string())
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
