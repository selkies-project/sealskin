// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The containers the server runs for one short job, a route set on the host or a script of the
//! Bakery's, and those a killed server left behind.
//!
//! The server that runs one removes it when the job is done. One killed in between, or whose
//! engine failed it, leaves a container that was never started, has ended, or, where the job
//! hangs, runs on. [`reap`] removes those, told apart from the ones this process still waits for
//! ([`Working`]) and from other servers' on the same engine, by the instance label every one of
//! them carries. One made before they carried it is nobody's and stays.

use std::collections::HashSet;
use std::sync::{LazyLock, Mutex, MutexGuard, PoisonError};

use hyper::Method;
use serde_json::{Value, json};

use super::{BAKERY_VALUE, INSTANCE_LABEL, MANAGED_BY_LABEL};
use crate::docker::{Client, Failure, escaped, query};
use crate::vpn::gateways::HELPER_VALUE;

/// Seconds a container nobody waits for is left alone: one is made before its id is known here.
const GRACE: f64 = 60.0;
/// Seconds after which one that still runs has outlived its job, twice what any is given.
const OUTLIVED: f64 = 600.0;

/// The containers this process made and waits for.
static WORKING: LazyLock<Mutex<HashSet<String>>> = LazyLock::new(Mutex::default);

fn working() -> MutexGuard<'static, HashSet<String>> {
    WORKING.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A container held as at work until dropped.
pub(super) struct Working(String);

impl Working {
    pub fn on(id: &str) -> Self {
        working().insert(id.to_owned());
        Self(id.to_owned())
    }
}

impl Drop for Working {
    fn drop(&mut self) {
        working().remove(&self.0);
    }
}

/// Wait until no container this process waits for is left, for `most` at the longest: a server
/// that stops in between would leave one behind for its next start to remove.
pub async fn settled(most: std::time::Duration) {
    let empty = async {
        while !working().is_empty() {
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
    };
    if tokio::time::timeout(most, empty).await.is_err() {
        log::warn!("Stopping while a helper container still runs; the next start removes it.");
    }
}

/// The labels of a container for one job: its kind, [`HELPER_VALUE`] or [`BAKERY_VALUE`], and the
/// server it belongs to.
#[must_use]
pub fn labels(kind: &str, instance: &str) -> Value {
    json!({ MANAGED_BY_LABEL: kind, INSTANCE_LABEL: instance })
}

/// Whether a container of this server's, as the engine lists it, is left over at `now`.
fn is_left_over(listed: &Value, now: f64) -> bool {
    let kind = listed["Labels"][MANAGED_BY_LABEL].as_str();
    if !matches!(kind, Some(HELPER_VALUE | BAKERY_VALUE)) {
        return false;
    }
    let Some(created) = listed["Created"].as_f64() else {
        return false;
    };
    let age = now - created;
    match listed["State"].as_str() {
        Some("created" | "exited" | "dead") => age >= GRACE,
        Some("running" | "paused") => age >= OUTLIVED,
        _ => false,
    }
}

/// Remove the containers for one job that this server, or one before it of the same name, left
/// behind.
///
/// # Errors
///
/// The engine's refusal to list them; one it does not remove is logged and left to the next pass.
pub async fn reap(client: &Client, instance: &str, now: f64) -> Result<(), Failure> {
    let filters = json!({ "label": [format!("{INSTANCE_LABEL}={instance}")] });
    let path = format!(
        "/containers/json?{}",
        query(&[
            ("all", "1"),
            ("filters", &crate::audit::python_json(&filters))
        ])
    );
    let listed = client.call(Method::GET, &path, None).await?;
    for container in listed.as_array().into_iter().flatten() {
        let Some(id) = container["Id"].as_str() else {
            continue;
        };
        if working().contains(id) || !is_left_over(container, now) {
            continue;
        }
        let job = container["Command"].as_str().unwrap_or_default();
        log::info!("Removing the helper container {id} ({job}), which a server left behind.");
        let path = format!(
            "/containers/{}?{}",
            escaped(id),
            query(&[("v", "True"), ("link", "False"), ("force", "True")])
        );
        match client.call(Method::DELETE, &path, None).await {
            Err(failure) if !failure.not_found() => {
                log::warn!("Could not remove the helper container {id}: {failure}");
            }
            _ => {}
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::docker::stand_in::{self, Engine, Reply};

    const NOW: f64 = 10_000.0;

    fn listed(id: &str, kind: &str, state: &str, age: f64) -> Value {
        json!({
            "Id": id, "State": state, "Created": NOW - age, "Command": "hostroute del 10.240.0.0/16",
            "Labels": labels(kind, "sealskin"),
        })
    }

    #[tokio::test]
    async fn what_a_killed_server_left_is_removed_and_nothing_at_work() {
        let session = "sealskin";
        let containers = json!([
            listed("never-started", HELPER_VALUE, "created", 61.0),
            listed("ended", HELPER_VALUE, "exited", 61.0),
            listed("bakery-ended", BAKERY_VALUE, "exited", 61.0),
            listed("hangs", BAKERY_VALUE, "running", 601.0),
            listed("just-made", HELPER_VALUE, "created", 5.0),
            listed("at-work", HELPER_VALUE, "running", 599.0),
            listed("waited-for", BAKERY_VALUE, "exited", 900.0),
            listed("going", HELPER_VALUE, "removing", 900.0),
            listed("a-session", session, "exited", 900.0),
        ]);
        let engine = stand_in::start(Engine {
            on_call: Some(Box::new(move |call| {
                match (call.method.as_str(), call.path.as_str()) {
                    ("GET", "/containers/json") => Some(Reply::Json(200, containers.clone())),
                    ("DELETE", "/containers/ended") => {
                        Some(Reply::Json(500, json!({ "message": "busy" })))
                    }
                    ("DELETE", _) => Some(Reply::Text(204, String::new())),
                    _ => None,
                }
            })),
            ..Engine::default()
        })
        .await;
        let client = crate::docker::client().await.expect("the stand-in");
        let waited = Working::on("waited-for");
        let removed = |engine: &stand_in::Running| -> Vec<String> {
            let calls = std::mem::take(&mut engine.held().calls);
            let listing = calls
                .iter()
                .find(|call| call.path == "/containers/json")
                .expect("listed");
            let filter = percent_encoding::percent_decode_str(&listing.query)
                .decode_utf8_lossy()
                .into_owned();
            assert!(
                filter.contains(&format!("{INSTANCE_LABEL}=sealskin")),
                "only this server's: {filter}"
            );
            calls
                .iter()
                .filter(|call| call.method == "DELETE")
                .map(|call| call.path.trim_start_matches("/containers/").to_owned())
                .collect()
        };
        reap(&client, "sealskin", NOW).await.expect("listed");
        assert_eq!(
            removed(&engine),
            ["never-started", "ended", "bakery-ended", "hangs"],
            "one the engine does not remove does not keep the others"
        );
        drop(waited);
        reap(&client, "sealskin", NOW).await.expect("listed");
        assert!(removed(&engine).contains(&"waited-for".to_owned()));
    }

    #[tokio::test]
    async fn a_stop_waits_for_the_helpers_at_work_but_not_for_good() {
        let moment = std::time::Duration::from_millis(200);
        let held = Working::on("a-stop-waits");
        let begun = std::time::Instant::now();
        settled(moment).await;
        assert!(begun.elapsed() >= moment, "one was still at work");
        drop(held);
        assert!(!working().contains("a-stop-waits"));
    }

    #[tokio::test]
    async fn a_helpers_log_is_a_file_of_its_own_and_read_once_it_ended() {
        let engine = stand_in::start(Engine {
            on_call: Some(Box::new(|call| {
                match (call.method.as_str(), call.path.as_str()) {
                    ("POST", "/containers/create") => {
                        Some(Reply::Json(201, json!({ "Id": "asked" })))
                    }
                    ("POST", "/containers/asked/start") => Some(Reply::Text(204, String::new())),
                    ("POST", "/containers/asked/wait") => {
                        Some(Reply::Json(200, json!({ "StatusCode": 0 })))
                    }
                    // Podman never ends an answer that follows a log its container just ended.
                    ("GET", "/containers/asked/logs") if call.query.contains("follow=1") => {
                        Some(Reply::Silence)
                    }
                    ("GET", "/containers/asked/logs") => {
                        Some(Reply::Text(200, "\u{1}\0\0\0\0\0\0\u{3}ok\n".to_owned()))
                    }
                    ("DELETE", _) => Some(Reply::Text(204, String::new())),
                    _ => None,
                }
            })),
            ..Engine::default()
        })
        .await;
        let client = crate::docker::client().await.expect("the stand-in");
        let options = json!({ "image": "vpn", "command": ["addresses"] });
        let run = super::super::run_once(&client, options.as_object().expect("options"));
        let printed = tokio::time::timeout(std::time::Duration::from_secs(5), run)
            .await
            .expect("it ends")
            .expect("it ran");
        assert_eq!(printed, "ok\n");
        let held = engine.held();
        let at = |path: &str| held.calls.iter().position(|call| call.path.ends_with(path));
        assert!(at("/wait") < at("/logs"));
        let made = held
            .calls
            .iter()
            .find(|call| call.path == "/containers/create");
        let body = made.and_then(|call| call.body.clone()).expect("made");
        assert_eq!(body["HostConfig"]["LogConfig"]["Type"], "json-file");
    }

    #[tokio::test]
    async fn a_helper_is_at_work_until_the_run_that_made_it_ends() {
        let engine = stand_in::start(Engine {
            on_call: Some(Box::new(|call| {
                match (call.method.as_str(), call.path.as_str()) {
                    ("POST", "/containers/create") => {
                        Some(Reply::Json(201, json!({ "Id": "route" })))
                    }
                    ("GET", "/containers/json") => Some(Reply::Json(
                        200,
                        json!([listed("route", HELPER_VALUE, "created", 900.0)]),
                    )),
                    ("GET", "/containers/route/json") => Some(Reply::Json(200, json!({}))),
                    // The server is killed here, after the engine made the container.
                    ("POST", "/containers/route/start") => Some(Reply::Silence),
                    ("DELETE", _) => Some(Reply::Text(204, String::new())),
                    _ => None,
                }
            })),
            ..Engine::default()
        })
        .await;
        let client = crate::docker::client().await.expect("the stand-in");
        let asked = |path: &str| engine.held().calls.iter().any(|call| call.path == path);
        let options = json!({ "image": "vpn", "command": ["hostroute", "del", "10.240.0.0/16"], "labels": labels(HELPER_VALUE, "sealskin") });
        let run = super::super::run_once(&client, options.as_object().expect("options"));
        let passes = async {
            while !asked("/containers/route/start") {
                tokio::task::yield_now().await;
            }
            reap(&client, "sealskin", NOW).await.expect("listed");
        };
        tokio::select! {
            _ = run => panic!("it never started"),
            () = passes => {}
        }
        assert!(!asked("/containers/route"), "it was still being started");
        reap(&client, "sealskin", NOW).await.expect("listed");
        assert!(asked("/containers/route"));
    }
}
