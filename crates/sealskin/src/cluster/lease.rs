// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Cluster-wide leases, as the Python server's `cluster.lease` holds them.
//!
//! On one node a lease is a lock in memory. In a cluster it is also an object in the store
//! (`cluster/leases/<kind>/<name>.yml`), written only where absent, which the other nodes wait on;
//! one a node took and never gave back is taken over once it expired. While held, it is renewed
//! every third of its time, so a long hold is not taken for abandoned, and it is given back by
//! writing it expired on the condition that it is still the one taken: a conditional write is
//! atomic on every store, where a conditional delete may be a look and then a delete.

use std::sync::{Arc, PoisonError};
use std::time::Duration;

use serde_json::json;
use tokio::sync::{Mutex as AsyncMutex, OwnedMutexGuard, oneshot};

use super::{Unplaced, now};
use crate::server::App;
use crate::store::{self, Failed};

/// Seconds a lease outlives the node that took it and did not give it back.
pub const LEASE_SECONDS: f64 = 120.0;

/// The object a lease is kept in.
#[must_use]
pub fn key_of(kind: &str, name: &str) -> String {
    format!("cluster/leases/{kind}/{name}.yml")
}

fn written(app: &App, expires: &serde_json::Value) -> Vec<u8> {
    crate::yaml::dump(
        &json!({ "node": app.cluster.node_id, "expires": expires }),
        true,
    )
    .into_bytes()
}

/// Write the lease for this node and return its tag, taking over one that expired.
///
/// # Errors
///
/// [`Failed::Conflict`] while another node holds it.
pub fn take_object(app: &App, key: &str, seconds: f64) -> Result<String, Failed> {
    let body = written(app, &json!(now() + seconds));
    match store::put(app, key, &body, None, true) {
        Err(Failed::Conflict) => {}
        other => return other,
    }
    let Some((data, tag)) = store::get(app, key)? else {
        return Err(Failed::Conflict);
    };
    let held = crate::yaml::parse(&String::from_utf8_lossy(&data)).unwrap_or_default();
    let expires = held
        .get("expires")
        .filter(|expires| crate::users::truthy(Some(expires)))
        .and_then(|expires| {
            expires
                .as_f64()
                .or_else(|| expires.as_str()?.trim().parse().ok())
        })
        .unwrap_or(0.0);
    if expires > now() {
        return Err(Failed::Conflict);
    }
    store::put(app, key, &body, Some(&tag), false)
}

/// A lease this node holds, given back by [`Held::release`], or when dropped.
pub struct Held {
    app: Arc<App>,
    key: String,
    /// The object's tag as this node last wrote it, where the store keeps the lease.
    tag: Option<Arc<std::sync::Mutex<String>>>,
    stop: Option<oneshot::Sender<()>>,
    renewing: Option<tokio::task::JoinHandle<()>>,
    _turn: OwnedMutexGuard<()>,
}

/// Hold the cluster-wide lease `kind`/`name`, waiting up to `wait` for another holder.
///
/// # Errors
///
/// 409 where it is held for longer than `wait`; 503 or 500 where the store fails.
pub async fn take(
    app: &Arc<App>,
    kind: &str,
    name: &str,
    wait: Duration,
) -> Result<Held, Unplaced> {
    take_for(app, kind, name, wait, LEASE_SECONDS).await
}

/// [`take`], for a lease that lasts `seconds`.
///
/// # Errors
///
/// As [`take`].
pub async fn take_for(
    app: &Arc<App>,
    kind: &str,
    name: &str,
    wait: Duration,
    seconds: f64,
) -> Result<Held, Unplaced> {
    let key = key_of(kind, name);
    let lock = app
        .running
        .leases
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .entry(key.clone())
        .or_insert_with(|| Arc::new(AsyncMutex::new(())))
        .clone();
    let turn = lock.lock_owned().await;
    let mut held = Held {
        app: Arc::clone(app),
        key: key.clone(),
        tag: None,
        stop: None,
        renewing: None,
        _turn: turn,
    };
    if !app.cluster.is_clustered() {
        return Ok(held);
    }
    let deadline = tokio::time::Instant::now() + wait;
    let tag = loop {
        let (app, key) = (Arc::clone(app), key.clone());
        let taken = tokio::task::spawn_blocking(move || take_object(&app, &key, seconds))
            .await
            .unwrap_or_else(|error| Err(Failed::Io(std::io::Error::other(error))));
        match taken {
            Ok(tag) => break tag,
            Err(Failed::Conflict) if tokio::time::Instant::now() < deadline => {
                tokio::time::sleep(Duration::from_millis(500)).await;
            }
            Err(Failed::Conflict) => {
                return Err((
                    409,
                    "Another of your launches is in progress on another node. Try again in a moment."
                        .into(),
                ));
            }
            Err(Failed::Io(error)) => return Err((500, error.to_string())),
        }
    };
    let tag = Arc::new(std::sync::Mutex::new(tag));
    let (stop, mut stopped) = oneshot::channel();
    let renewing = {
        let (app, key, tag) = (Arc::clone(app), key, Arc::clone(&tag));
        tokio::spawn(async move {
            let every = Duration::from_secs_f64(seconds / 3.0);
            while tokio::time::timeout(every, &mut stopped).await.is_err() {
                let current = tag.lock().unwrap_or_else(PoisonError::into_inner).clone();
                let (held_app, held_key) = (Arc::clone(&app), key.clone());
                let renewed = tokio::task::spawn_blocking(move || {
                    let body = written(&held_app, &json!(now() + seconds));
                    store::put(&held_app, &held_key, &body, Some(&current), false)
                })
                .await
                .unwrap_or_else(|error| Err(Failed::Io(std::io::Error::other(error))));
                match renewed {
                    Ok(renewed) => *tag.lock().unwrap_or_else(PoisonError::into_inner) = renewed,
                    Err(Failed::Conflict) => {
                        log::warn!("The lease {key} was taken over by another node.");
                        return;
                    }
                    Err(Failed::Io(error)) => {
                        log::warn!("Could not renew the lease {key}: {error}");
                    }
                }
            }
        })
    };
    held.tag = Some(tag);
    held.stop = Some(stop);
    held.renewing = Some(renewing);
    Ok(held)
}

impl Held {
    /// Give the lease back: stop renewing it and write it expired where it is still this node's.
    pub async fn release(mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        if let Some(renewing) = self.renewing.take() {
            let _ = renewing.await;
        }
        if let Some(give_back) = self.give_back() {
            let _ = tokio::task::spawn_blocking(give_back).await;
        }
    }

    fn give_back(&mut self) -> Option<impl FnOnce() + Send + 'static> {
        let tag = self.tag.take()?;
        let (app, key) = (Arc::clone(&self.app), self.key.clone());
        Some(move || {
            let tag = tag.lock().unwrap_or_else(PoisonError::into_inner).clone();
            let body = written(&app, &json!(0));
            if let Err(error) = store::put(&app, &key, &body, Some(&tag), false) {
                let reason = match error {
                    Failed::Conflict => "it was taken over".to_owned(),
                    Failed::Io(error) => error.to_string(),
                };
                log::warn!("Could not give back the lease {key}: {reason}");
            }
        })
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        if let Some(give_back) = self.give_back() {
            if tokio::runtime::Handle::try_current().is_ok() {
                drop(tokio::task::spawn_blocking(give_back));
            } else {
                give_back();
            }
        }
    }
}
