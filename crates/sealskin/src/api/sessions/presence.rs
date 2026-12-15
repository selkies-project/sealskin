// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Whether anyone has a session open, for the limit that ends one left alone, as the Python
//! server's `presence` tells it.
//!
//! A session's Selkies lists the pages connected to it at `/<session id>/api/sessions`, asked with
//! the credentials a thumbnail is asked with. Every container of the session is asked, so a room
//! counts whichever application its pages are on, viewers included.
//!
//! [`watch`] keeps, for each session it is given, the last time a page was connected. A session
//! it sees for the first time counts as connected then, so a restart of the server starts every
//! clock again; a container that does not answer, or whose Selkies has no such list, counts as
//! connected too, so a session is ended only on a container's own word that nobody is there.

use std::collections::HashMap;
use std::sync::{LazyLock, Mutex, PoisonError};
use std::time::Duration;

use serde_json::{Map, Value};

use super::super::Shared;
use crate::provider::host_port;

/// How long a container is given to answer.
const TIMEOUT: Duration = Duration::from_secs(4);

/// Session id to the last time a page was connected to it.
static SEEN: LazyLock<Mutex<HashMap<String, f64>>> = LazyLock::new(Mutex::default);

/// How many pages a container has connected; none where it does not say.
async fn pages(session_id: &str, session: &Map<String, Value>, container: &Value) -> Option<usize> {
    let ip = container
        .get("ip")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let port = container.get("port").cloned().unwrap_or(Value::Null);
    let (headers, query) = super::own::credentials(session);
    let url = format!(
        "http://{}/{session_id}/api/sessions{query}",
        host_port(ip, &port)
    );
    let answer = match crate::fetch::get(&url, false, TIMEOUT, "", &headers, None).await {
        Ok(answer) if answer.status == 200 => answer,
        Ok(_) => return None,
        Err(error) => {
            log::debug!("[{session_id}] No list of connected pages: {error}");
            return None;
        }
    };
    let listed: Value = serde_json::from_slice(&answer.body).ok()?;
    listed.get("sessions")?.as_array().map(Vec::len)
}

/// Whether a page is connected to a session, or one of its containers could not say.
async fn connected(session_id: &str, session: &Map<String, Value>) -> bool {
    let reachable = |container: &&Value| {
        container
            .get("ip")
            .is_some_and(|ip| crate::users::truthy(Some(ip)))
            && container
                .get("port")
                .is_some_and(|port| crate::users::truthy(Some(port)))
    };
    let mut containers: Vec<&Value> = session
        .get("container_registry")
        .and_then(Value::as_object)
        .into_iter()
        .flat_map(Map::values)
        .filter(reachable)
        .collect();
    let whole = Value::Object(session.clone());
    if containers.is_empty() && reachable(&&whole) {
        containers.push(&whole);
    }
    let counts = futures_util::future::join_all(
        containers
            .iter()
            .map(|container| pages(session_id, session, container)),
    )
    .await;
    counts.is_empty()
        || counts
            .iter()
            .any(|count| count.is_none_or(|count| count > 0))
}

/// Ask the given sessions of this node who is connected, and forget every other session.
pub(in crate::api) async fn watch(app: &Shared, session_ids: &[String]) {
    let now = crate::running::now();
    let watched: Vec<(String, Map<String, Value>)> = {
        let sessions = app.sessions.read().unwrap_or_else(PoisonError::into_inner);
        session_ids
            .iter()
            .filter_map(|session_id| match sessions.get(session_id) {
                Some(Value::Object(data)) => Some((session_id.clone(), data.clone())),
                _ => None,
            })
            .collect()
    };
    {
        let mut seen = SEEN.lock().unwrap_or_else(PoisonError::into_inner);
        seen.retain(|session_id, _| watched.iter().any(|(id, _)| id == session_id));
        for (session_id, _) in &watched {
            seen.entry(session_id.clone()).or_insert(now);
        }
    }
    let answers = futures_util::future::join_all(
        watched
            .iter()
            .map(|(session_id, data)| connected(session_id, data)),
    )
    .await;
    let mut seen = SEEN.lock().unwrap_or_else(PoisonError::into_inner);
    for ((session_id, _), answer) in watched.iter().zip(answers) {
        if answer {
            seen.insert(session_id.clone(), crate::running::now());
        }
    }
}

/// How long a watched session has had no page connected; 0 for one not watched.
pub(in crate::api) fn alone_seconds(session_id: &str) -> f64 {
    SEEN.lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get(session_id)
        .map_or(0.0, |seen| (crate::running::now() - seen).max(0.0))
}

#[cfg(test)]
pub(in crate::api) fn seen_at(session_id: &str, at: f64) {
    SEEN.lock()
        .unwrap_or_else(PoisonError::into_inner)
        .insert(session_id.to_owned(), at);
}
