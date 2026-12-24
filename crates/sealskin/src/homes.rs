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

/// What the name of a home directory's copy starts with while another node sends it.
pub const ARRIVING: &str = ".incoming-";
/// What the name of a home directory's copy starts with once another node holds the home.
pub const LEAVING: &str = ".leaving-";
/// What the name of the file starts with that marks a home directory as arrived by a move, until
/// the records name this node as its holder.
pub const ARRIVED: &str = ".arrived-";

/// Take the mark of an arrival off a home directory.
pub fn unmark(storage: &Path, username: &str, home: &str) {
    if users::is_plain_name(username) && users::is_plain_name(home) {
        let _ = std::fs::remove_file(storage.join(username).join(format!("{ARRIVED}{home}")));
    }
}

/// Take the marks of their arrival off the homes of a user the records place on the node `here`.
pub fn settle(storage: &Path, cluster: &Path, username: &str, here: &str) {
    for (home, node) in record(cluster, username) {
        if node.as_str() == Some(here) {
            unmark(storage, username, &home);
        }
    }
}

/// Remove the copies of home directories that a stop left halfway through a move, and settle the
/// others, at a start.
pub fn clear_moves(storage: &Path, cluster: &Path, here: &str) {
    let halfway = |name: &String| name.starts_with(ARRIVING) || name.starts_with(LEAVING);
    for username in users::dir_names(storage) {
        settle(storage, cluster, &username, here);
        let own = storage.join(&username);
        for name in users::dir_names(&own).into_iter().filter(halfway) {
            match crate::fsutil::remove_dir_all(&own.join(&name)) {
                Ok(()) => log::info!("Removed '{name}', which a move cut short left behind."),
                Err(error) => log::warn!("Could not remove '{name}', left by a move: {error}"),
            }
        }
    }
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
