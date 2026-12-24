// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Where a node keeps the shared records, as the Python server's `cluster.init` and
//! `cluster.join` settle it before anything is read: on the node it joined with a code
//! (`join.yml` in its own state), on the node `join_url` names, joining it now with `join_code`,
//! or in the bucket `store_url` names; none for its own files.
//!
//! The join code never crosses the wire: each side proves it holds it over the record it sends,
//! so the first contact needs no trusted certificate.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use serde_json::{Map, Value, json};

use super::{certificates::Certificates, join_key, now, peer, proof};
use crate::persistence;
use crate::settings::Settings;
use crate::store::{Mirrored, PeerStore, Remote};

/// The store the node `keeper` describes keeps, trusted from now on: its certificate is added to
/// the trust bundle, which the peer listener reads.
fn keeper_store(
    settings: &Settings,
    node_id: &str,
    keeper: &Map<String, Value>,
    certificates: &Certificates,
) -> Result<Mirrored, String> {
    let certificate = keeper
        .get("peer_cert")
        .and_then(Value::as_str)
        .unwrap_or_default();
    certificates.write_trust(&[certificates.trusted(), certificate.to_owned()]);
    let key = crate::keys::ServerKey::load(Path::new(&settings.server_private_key_path))
        .map_err(|error| error.to_string())?;
    let store = PeerStore::new(Arc::new(key), node_id, keeper);
    Ok(Mirrored::new(Remote::Peer(store), settings.clone()))
}

/// Ask the cluster `join_url` names to admit this node, whose record is `record`, with
/// `join_code`: the record of the node that keeps the shared records.
fn join(settings: &Settings, record: &Map<String, Value>) -> Result<Map<String, Value>, String> {
    let Some((code_id, secret)) = settings.join_code.split_once('.') else {
        return Err("SEALSKIN_JOIN_CODE is not a join code.".into());
    };
    let key = join_key(secret);
    let record = Value::Object(record.clone());
    let body = json!({ "code_id": code_id, "record": record, "proof": proof(&key, &record) });
    let address = settings.join_url.clone();
    let sent = serde_json::to_vec(&body).map_err(|error| error.to_string())?;
    let answer = crate::store::blocking(async move {
        peer::post_unverified(&address, "/peer/join", sent, Duration::from_secs(20)).await
    })
    .map_err(|error| format!("Could not reach {} to join: {error}", settings.join_url))?;
    if answer.status.as_u16() != 200 {
        let text: String = String::from_utf8_lossy(&answer.body)
            .chars()
            .take(200)
            .collect();
        return Err(format!(
            "{} refused the join: {} {text}",
            settings.join_url,
            answer.status.as_u16()
        ));
    }
    let body: Value = serde_json::from_slice(&answer.body).unwrap_or_default();
    let keeper = body
        .get("store_node")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let given = body
        .get("proof")
        .map(crate::yaml::python_str)
        .unwrap_or_default();
    let expected = proof(&key, &Value::Object(keeper.clone()));
    if aws_lc_rs::constant_time::verify_slices_are_equal(given.as_bytes(), expected.as_bytes())
        .is_err()
    {
        return Err("The answer to the join does not prove the join code; refusing it.".into());
    }
    let joined = Path::new(&settings.node_state_path).join("join.yml");
    persistence::write_yaml(
        &joined,
        &json!({ "store_node": keeper, "joined_at": now() }),
    )
    .map_err(|error| error.to_string())?;
    log::info!(
        "Joined the cluster through {}; the shared records are kept on node '{}'.",
        settings.join_url,
        keeper
            .get("name")
            .map(crate::yaml::python_str)
            .unwrap_or_default()
    );
    Ok(keeper)
}

/// The store this node keeps the shared records in, joining the cluster `join_url` names where
/// it has not joined one yet; none for its own files.
///
/// # Errors
///
/// A join refused or not proven, or a `store_url` that names no usable store.
pub fn store_for(
    settings: &Settings,
    (node_id, node_name): (&str, &str),
    public_key: &str,
    certificates: &Certificates,
) -> Result<Option<Mirrored>, String> {
    let joined = Path::new(&settings.node_state_path).join("join.yml");
    // Taken for none, a joined node would start on records of its own.
    let kept = persistence::read_yaml(&joined)
        .map_err(|error| format!("{}: {error}", joined.display()))?;
    if let Some(keeper) = kept.get("store_node").and_then(Value::as_object) {
        return keeper_store(settings, node_id, keeper, certificates).map(Some);
    }
    if !crate::users::truthy(Some(&kept))
        && !settings.join_url.is_empty()
        && !settings.join_code.is_empty()
    {
        let record = super::record_of(settings, (node_id, node_name), public_key, certificates);
        let keeper = join(settings, &record)?;
        return keeper_store(settings, node_id, &keeper, certificates).map(Some);
    }
    crate::store::from_url(settings)
}
