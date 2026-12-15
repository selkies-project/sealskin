// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Application keys: the bearer secrets the companion apps sign in with, and the root key, the
//! built-in administrator's, kept in `cluster/application_keys.yml` as the Python server's
//! `application_keys` keeps them.
//!
//! A key is `ssk_<id>_<secret>`, optionally followed by `@<host>`, the server it was issued by;
//! the record keeps the SHA-256 of `sealskin-key <secret>`, never the secret. The root key comes
//! from `SEALSKIN_ROOT_KEY`, kept under the id `env` and replaced when the setting changes, or is
//! made at the first start and written to `root_key_path` for the administrator to copy and
//! delete.

use std::io;
use std::path::PathBuf;

use aws_lc_rs::digest::{SHA256, digest};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde_json::{Map, Value, json};

use crate::{persistence, users};

/// What every key starts with.
pub const PREFIX: &str = "ssk_";
/// The id the key of `SEALSKIN_ROOT_KEY` is kept under, unless the key names its own.
pub const ENV_KEY_ID: &str = "env";
/// The name of that key.
pub const ENV_KEY_NAME: &str = "environment";
/// The file of the records, under `cluster_path`.
pub const YAML_NAME: &str = "application_keys.yml";

/// A key's id and secret, or none for text of another shape; the address after `@` is dropped.
#[must_use]
pub fn parse(key: &str) -> Option<(&str, &str)> {
    let key = key.trim().split('@').next().unwrap_or_default();
    let (id, secret) = key.strip_prefix(PREFIX)?.split_once('_')?;
    (!id.is_empty() && !secret.is_empty()).then_some((id, secret))
}

/// Whether a bearer is an application key by its shape.
#[must_use]
pub fn is_key(text: &str) -> bool {
    parse(text).is_some()
}

/// The hash the records keep of a key's secret.
#[must_use]
pub fn hash(secret: &str) -> String {
    digest(&SHA256, format!("sealskin-key {secret}").as_bytes())
        .as_ref()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn now() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0.0, |elapsed| elapsed.as_secs_f64())
}

fn random_hex(bytes: usize) -> String {
    let mut data = vec![0; bytes];
    aws_lc_rs::rand::fill(&mut data).expect("the system's random source");
    data.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// Python's `secrets.token_urlsafe(bytes)`.
#[must_use]
pub fn token_urlsafe(bytes: usize) -> String {
    let mut data = vec![0; bytes];
    aws_lc_rs::rand::fill(&mut data).expect("the system's random source");
    URL_SAFE_NO_PAD.encode(data)
}

/// The keys' records, by id, as last read.
#[derive(Debug)]
pub struct Keys {
    path: PathBuf,
    keys: Map<String, Value>,
}

impl Keys {
    /// The records of `cluster_path`.
    #[must_use]
    pub fn new(cluster_path: &std::path::Path) -> Self {
        Self {
            path: cluster_path.join(YAML_NAME),
            keys: Map::new(),
        }
    }

    /// Read the records again.
    ///
    /// # Errors
    ///
    /// A file that cannot be read, or is not YAML.
    pub fn load(&mut self) -> io::Result<()> {
        let data = persistence::read_yaml(&self.path)?;
        self.keys = data
            .get("keys")
            .and_then(Value::as_object)
            .map(|keys| {
                keys.iter()
                    .filter(|(_, record)| record.is_object())
                    .map(|(id, record)| (id.clone(), record.clone()))
                    .collect()
            })
            .unwrap_or_default();
        Ok(())
    }

    fn save(&self) -> io::Result<()> {
        persistence::write_yaml(&self.path, &json!({ "keys": self.keys }))
    }

    /// Apply a change to the records as the file holds them now, and write them back.
    fn mutate(&mut self, change: impl FnOnce(&mut Map<String, Value>)) -> io::Result<()> {
        self.load()?;
        change(&mut self.keys);
        self.save()
    }

    /// The records of the built-in administrator's keys.
    fn root_records(&self) -> Vec<(String, Value)> {
        self.keys
            .iter()
            .filter(|(_, record)| record.get("user").and_then(Value::as_str) == Some(users::ADMIN))
            .map(|(id, record)| (id.clone(), record.clone()))
            .collect()
    }

    /// A record by id.
    #[must_use]
    pub fn get(&self, id: &str) -> Option<&Value> {
        self.keys.get(id)
    }

    /// Take back every key of a user, as when the account goes; how many there were.
    ///
    /// # Errors
    ///
    /// The records cannot be read or written.
    pub fn revoke_all(&mut self, username: &str) -> io::Result<usize> {
        let mut count = 0;
        self.mutate(|keys| {
            let before = keys.len();
            keys.retain(|_, record| record.get("user").and_then(Value::as_str) != Some(username));
            count = before - keys.len();
        })?;
        Ok(count)
    }

    /// Make sure the built-in administrator has a key: the one `given` names (the setting
    /// `root_key`), else one made now, its text written to `root_key_path`.
    ///
    /// # Errors
    ///
    /// The records or the key file cannot be read or written.
    pub fn ensure_root_key(
        &mut self,
        given: &str,
        root_key_path: &std::path::Path,
    ) -> io::Result<()> {
        self.load()?;
        let given = given.trim();
        let record = |name: &str, hash: String| json!({"user": users::ADMIN, "name": name, "hash": hash, "created": now(), "expires": null, "last_used": null, "client": ""});
        let env_records: Vec<(String, Value)> = self
            .root_records()
            .into_iter()
            .filter(|(_, record)| record.get("name").and_then(Value::as_str) == Some(ENV_KEY_NAME))
            .collect();
        if !given.is_empty() {
            let (env_id, secret) = parse(given).unwrap_or((ENV_KEY_ID, given));
            let env_hash = hash(secret);
            if env_records.len() == 1
                && env_records[0].0 == env_id
                && env_records[0].1.get("hash").and_then(Value::as_str) == Some(env_hash.as_str())
            {
                return Ok(());
            }
            let env_id = env_id.to_owned();
            return self.mutate(|keys| {
                keys.retain(|_, record| {
                    !(record.get("user").and_then(Value::as_str) == Some(users::ADMIN)
                        && record.get("name").and_then(Value::as_str) == Some(ENV_KEY_NAME))
                });
                keys.insert(env_id, record(ENV_KEY_NAME, env_hash));
            });
        }
        if !env_records.is_empty() {
            self.mutate(|keys| {
                for (id, _) in &env_records {
                    keys.shift_remove(id);
                }
            })?;
        }
        if !self.root_records().is_empty() {
            return Ok(());
        }
        let id = random_hex(8);
        let secret = token_urlsafe(32);
        let made = record("first start", hash(&secret));
        self.mutate(|keys| {
            let has_root = keys
                .values()
                .any(|record| record.get("user").and_then(Value::as_str) == Some(users::ADMIN));
            if !has_root {
                keys.insert(id.clone(), made);
            }
        })?;
        if !self.keys.contains_key(&id) {
            return Ok(());
        }
        write_private(root_key_path, format!("{PREFIX}{id}_{secret}\n").as_bytes())?;
        log::warn!(
            "Generated the root key; sign in to the web app as '{}' with the content of {}, then delete that file.",
            users::ADMIN,
            root_key_path.display()
        );
        Ok(())
    }
}

/// Write a file only its owner reads, truncating one that is there.
///
/// # Errors
///
/// The file cannot be opened or written.
pub fn write_private(path: &std::path::Path, data: &[u8]) -> io::Result<()> {
    use std::io::Write as _;
    use std::os::unix::fs::OpenOptionsExt as _;
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(path)?;
    file.write_all(data)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_key_is_its_id_and_secret_with_the_address_dropped() {
        assert_eq!(
            parse(" ssk_e0ce01ca_Z4ab_X@host:8443 "),
            Some(("e0ce01ca", "Z4ab_X"))
        );
        for refused in [
            "",
            "ssk_",
            "ssk_id",
            "ssk__secret",
            "ssk_id_",
            "key_id_secret",
            "a.b.c",
        ] {
            assert_eq!(parse(refused), None, "{refused}");
        }
        assert_eq!(
            hash("secret"),
            "8d8a5a11f01817bc5b43f2b1103f41facddb79df5c250f2885a20e8b355d8114",
            "the Python server's hash"
        );
    }

    #[test]
    fn the_first_start_makes_a_root_key_and_the_setting_replaces_it() {
        let directory = tempfile::tempdir().expect("a directory");
        let root_key = directory.path().join("root_key");
        let mut keys = Keys::new(directory.path());
        keys.ensure_root_key("", &root_key).expect("made");
        let text = std::fs::read_to_string(&root_key).expect("the key file");
        let (id, secret) = parse(&text).expect("a key");
        assert_eq!(keys.get(id).expect("a record")["hash"], hash(secret));
        keys.ensure_root_key("", &root_key).expect("kept");
        assert_eq!(keys.root_records().len(), 1, "made once");
        keys.ensure_root_key("ssk_abc_given", &root_key)
            .expect("set");
        let ids: Vec<String> = keys.root_records().into_iter().map(|(id, _)| id).collect();
        assert_eq!(
            ids,
            [id.to_owned(), "abc".to_owned()],
            "the setting's key beside the first start's"
        );
        keys.ensure_root_key("", &root_key).expect("dropped");
        assert_eq!(
            keys.root_records().len(),
            1,
            "the setting's key goes with the setting"
        );
    }
}
