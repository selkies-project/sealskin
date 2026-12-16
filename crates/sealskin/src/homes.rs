// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Where each user's home directories are: `cluster/homes/<username>.yml`, a home's name to the
//! id of the node that holds it, as the Python server's `cluster` records them. A user's homes are
//! those in their storage on this node and those the record places on any node.

use std::io;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value};

use crate::{persistence, users};

fn file(cluster: &Path, username: &str) -> Option<PathBuf> {
    users::is_plain_name(username).then(|| cluster.join("homes").join(format!("{username}.yml")))
}

/// A user's record: each home's node.
#[must_use]
pub fn record(cluster: &Path, username: &str) -> Map<String, Value> {
    file(cluster, username)
        .and_then(|path| persistence::read_yaml(&path).ok())
        .and_then(|document| match document {
            Value::Object(record) => Some(record),
            _ => None,
        })
        .unwrap_or_default()
}

/// The node a record places a user's home on, if any.
#[must_use]
pub fn node_of_home(cluster: &Path, username: &str, home: &str) -> Option<String> {
    record(cluster, username).get(home).map(|node| match node {
        Value::String(text) => text.clone(),
        other => other.to_string(),
    })
}

/// A user's home directories on every node, sorted.
#[must_use]
pub fn homes_of(storage: &Path, cluster: &Path, username: &str) -> Vec<String> {
    let mut homes = users::home_dirs(storage, username);
    homes.extend(record(cluster, username).keys().cloned());
    homes.sort();
    homes.dedup();
    homes
}

/// Record where a home directory is, or forget it with no node.
///
/// # Errors
///
/// The record could not be written.
pub fn record_home(
    cluster: &Path,
    username: &str,
    home: &str,
    node: Option<&str>,
) -> io::Result<()> {
    let Some(path) = file(cluster, username) else {
        return Ok(());
    };
    for _attempt in 0..3 {
        let current = record(cluster, username);
        let mut updated: Map<String, Value> = current
            .iter()
            .filter(|(name, _)| *name != home)
            .map(|(name, node)| (name.clone(), node.clone()))
            .collect();
        if let Some(node) = node {
            updated.insert(home.to_owned(), Value::String(node.to_owned()));
        }
        if updated == current {
            return Ok(());
        }
        // As the record was read: another node's home written since is not removed with it.
        let written = if updated.is_empty() {
            persistence::remove_as_read(&path)
        } else {
            persistence::write_yaml(&path, &Value::Object(updated))
        };
        match written {
            Err(error) if error.to_string() == crate::store::CONFLICT => {}
            other => return other,
        }
    }
    Ok(())
}

/// Forget a deleted user's home directory records.
pub fn forget_user(cluster: &Path, username: &str) {
    if let Some(path) = file(cluster, username)
        && let Err(error) = persistence::remove(&path)
    {
        crate::log_as!(
            "app.cluster",
            warn,
            "Could not remove the home directory records of '{username}': {error}"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_home_is_recorded_listed_and_forgotten() {
        let root = tempfile::tempdir().expect("a directory");
        let (storage, cluster) = (root.path().join("storage"), root.path().join("cluster"));
        std::fs::create_dir_all(storage.join("alice/work")).expect("a home");
        record_home(&cluster, "alice", "lab", Some("east")).expect("recorded");
        record_home(&cluster, "alice", "work", Some("here")).expect("recorded");
        assert_eq!(homes_of(&storage, &cluster, "alice"), ["lab", "work"]);
        assert_eq!(
            node_of_home(&cluster, "alice", "lab").as_deref(),
            Some("east")
        );
        record_home(&cluster, "alice", "lab", None).expect("forgotten");
        record_home(&cluster, "alice", "work", None).expect("forgotten");
        assert!(
            !cluster.join("homes/alice.yml").exists(),
            "an empty record is removed"
        );
        record_home(&cluster, "alice", "work", Some("here")).expect("recorded");
        forget_user(&cluster, "alice");
        assert_eq!(homes_of(&storage, &cluster, "alice"), ["work"]);
        assert_eq!(homes_of(&storage, &cluster, "../x"), Vec::<String>::new());
    }

    #[test]
    fn record_files_stay_inside_the_cluster_records() {
        let root = tempfile::tempdir().expect("a directory");
        assert_eq!(
            file(root.path(), "alice"),
            Some(root.path().join("homes/alice.yml"))
        );
        assert_eq!(file(root.path(), "../../escape"), None);
    }
}
