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

use std::collections::HashMap;
use std::io;
use std::path::PathBuf;

use aws_lc_rs::digest::{SHA256, digest};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde_json::{Map, Value, json};

use crate::users::{self, Directory};
use crate::{audit, persistence};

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

pub(crate) fn random_hex(bytes: usize) -> String {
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

/// The header a companion app names itself in, with a value of [`users::APP_KEY_CLIENTS`].
pub const CLIENT_HEADER: &str = "x-sealskin-app";
/// Wrong keys an address may send in a minute.
pub const TRIES: usize = 5;
/// Seconds between two writes of a key's last use.
pub const TOUCH_SECONDS: f64 = 600.0;
/// How often a change to the records is tried where other nodes write them meanwhile.
const WRITE_TRIES: u32 = 5;
/// The most addresses whose wrong keys are counted at once.
const MAX_FAILURE_SOURCES: usize = 10_000;

/// A key that signs nobody in: `code` is what the client is told, `detail` what the log gets.
#[derive(Debug)]
pub struct KeyRefused {
    /// `locked`, `refused`, `notRoot`, `unknown`, `expired`, `disabled`, `client`, `dormant`, or
    /// `days`.
    pub code: &'static str,
    /// What went wrong.
    pub detail: String,
}

fn refused<T>(code: &'static str, detail: impl Into<String>) -> Result<T, KeyRefused> {
    Err(KeyRefused {
        code,
        detail: detail.into(),
    })
}

/// The keys' records, by id, as last read, and the wrong keys counted per address.
#[derive(Debug)]
pub struct Keys {
    path: PathBuf,
    keys: Map<String, Value>,
    failures: HashMap<String, Vec<f64>>,
    node_state: String,
}

/// When a user last signed in on the web and until when, as their record keeps it.
fn web_sign_in_of(directory: &Directory, username: &str) -> Option<Map<String, Value>> {
    directory
        .get(username)?
        .settings?
        .get("web_sign_in")?
        .as_object()
        .cloned()
}

fn number(value: Option<&Value>) -> f64 {
    value.and_then(Value::as_f64).unwrap_or(0.0)
}

/// Whether a user's keys sleep under the dormancy rules, given their last web sign-in.
fn dormant(directory: &Directory, username: &str, now: f64) -> bool {
    if username == users::ADMIN {
        return false;
    }
    let effective = directory.effective_settings(username, None);
    let follow = users::truthy(effective.get("application_key_follow_sign_in"));
    let hours = effective
        .get("application_key_dormant_hours")
        .filter(|hours| !hours.is_boolean())
        .and_then(Value::as_f64)
        .filter(|hours| *hours >= 0.0);
    if !follow && hours.is_none() {
        return false;
    }
    let Some(stamp) = web_sign_in_of(directory, username) else {
        return true;
    };
    if follow && number(stamp.get("until")) <= now {
        return true;
    }
    hours.is_some_and(|hours| now - number(stamp.get("at")) > hours * 3600.0)
}

/// A key's record as its user and the dashboard see it, with its `state`.
#[must_use]
pub fn view(directory: &Directory, id: &str, record: &Value) -> Value {
    let now = now();
    let expires = record.get("expires").cloned().unwrap_or(Value::Null);
    let state = if users::truthy(Some(&expires)) && number(Some(&expires)) <= now {
        "expired"
    } else if dormant(
        directory,
        record
            .get("user")
            .and_then(Value::as_str)
            .unwrap_or_default(),
        now,
    ) {
        "dormant"
    } else {
        "active"
    };
    let or = |name: &str, default: Value| {
        record
            .get(name)
            .filter(|value| users::truthy(Some(value)))
            .cloned()
            .unwrap_or(default)
    };
    json!({
        "id": id,
        "name": or("name", json!("")),
        "created": or("created", json!(0)),
        "expires": expires,
        "last_used": record.get("last_used").cloned().unwrap_or(Value::Null),
        "client": or("client", json!("")),
        "state": state,
    })
}

/// What the settings let a user do with keys, as the web app's keys section reads it.
#[must_use]
pub fn policy(directory: &Directory, username: &str) -> Value {
    let effective = directory.effective_settings(username, None);
    json!({
        "allowed": effective.get("application_keys").is_none_or(|allowed| users::truthy(Some(allowed))),
        "clients": effective.get("application_key_clients").filter(|clients| users::truthy(Some(clients))).cloned().unwrap_or(json!([])),
        "max_days": effective.get("application_key_days").cloned().unwrap_or(json!(-1)),
        "dormant_hours": effective.get("application_key_dormant_hours").cloned().unwrap_or(json!(-1)),
        "follow_sign_in": users::truthy(effective.get("application_key_follow_sign_in")),
        "web_sign_in": web_sign_in_of(directory, username),
    })
}

/// Whether the key a root sign-in was made with is still the administrator's, unchanged and
/// unexpired, as the records file holds it now.
///
/// # Errors
///
/// The records cannot be read.
pub fn signs_in_web(
    cluster_path: &std::path::Path,
    key_id: &str,
    key_hash: &str,
) -> io::Result<bool> {
    let data = persistence::read_yaml(&cluster_path.join(YAML_NAME))?;
    let Some(record) = data
        .get("keys")
        .and_then(|keys| keys.get(key_id))
        .filter(|_| !key_id.is_empty())
    else {
        return Ok(false);
    };
    if record.get("user").and_then(Value::as_str) != Some(users::ADMIN) || key_hash.is_empty() {
        return Ok(false);
    }
    let kept = record
        .get("hash")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if aws_lc_rs::constant_time::verify_slices_are_equal(key_hash.as_bytes(), kept.as_bytes())
        .is_err()
    {
        return Ok(false);
    }
    let expires = record.get("expires");
    Ok(!(users::truthy(expires) && number(expires) <= now()))
}

fn same(given: &str, kept: Option<&Value>) -> bool {
    let kept = kept.and_then(Value::as_str).unwrap_or_default();
    aws_lc_rs::constant_time::verify_slices_are_equal(given.as_bytes(), kept.as_bytes()).is_ok()
}

impl Keys {
    /// The records of `cluster_path`; events go to the audit log under `node_state_path`.
    #[must_use]
    pub fn new(cluster_path: &std::path::Path, node_state_path: &str) -> Self {
        Self {
            path: cluster_path.join(YAML_NAME),
            keys: Map::new(),
            failures: HashMap::new(),
            node_state: node_state_path.to_owned(),
        }
    }

    fn audit(&self, event: &str, user: &str, fields: &[(&str, Value)]) {
        audit::record(&self.node_state, event, user, fields);
    }

    /// The keys of a user, newest first, as [`view`] shows them.
    #[must_use]
    pub fn list_for(&self, directory: &Directory, username: &str) -> Vec<Value> {
        let mut mine: Vec<(&String, &Value)> = self
            .keys
            .iter()
            .filter(|(_, record)| record.get("user").and_then(Value::as_str) == Some(username))
            .collect();
        mine.sort_by(|a, b| number(b.1.get("created")).total_cmp(&number(a.1.get("created"))));
        mine.into_iter()
            .map(|(id, record)| view(directory, id, record))
            .collect()
    }

    /// Make a key for a user and return its text, shown once, with the record's view.
    ///
    /// # Errors
    ///
    /// `disabled` where the settings deny the user keys, `days` for a lifetime over the longest
    /// they allow; or the records cannot be written.
    pub fn create(
        &mut self,
        directory: &Directory,
        username: &str,
        name: &str,
        days: Option<f64>,
        by: &str,
    ) -> Result<Result<(String, Value), KeyRefused>, io::Error> {
        let effective = directory.effective_settings(username, None);
        if effective
            .get("application_keys")
            .is_some_and(|allowed| !users::truthy(Some(allowed)))
        {
            return Ok(refused(
                "disabled",
                format!("'{username}' may not use application keys"),
            ));
        }
        if days.is_some_and(|days| days <= 0.0) {
            return Ok(refused("days", "a key lives at least part of a day"));
        }
        let mut days = days;
        let longest = effective
            .get("application_key_days")
            .and_then(Value::as_f64);
        if let Some(longest) = longest.filter(|longest| *longest >= 0.0)
            && days.is_none_or(|days| days > longest)
        {
            if days.is_some() {
                let shown = effective
                    .get("application_key_days")
                    .map(python_number)
                    .unwrap_or_default();
                return Ok(refused(
                    "days",
                    format!("a key of '{username}' lives {shown} days at most"),
                ));
            }
            days = Some(longest);
        }
        let id = random_hex(8);
        let secret = token_urlsafe(32);
        let now = now();
        let words: Vec<&str> = name.split_whitespace().collect();
        let name: String = words.join(" ").chars().take(60).collect();
        let name = if name.is_empty() {
            "Application key".to_owned()
        } else {
            name
        };
        let record = json!({
            "user": username,
            "name": name,
            "hash": hash(&secret),
            "created": now,
            "expires": days.filter(|days| *days >= 0.0).map(|days| now + days * 86_400.0),
            "last_used": null,
            "client": "",
        });
        self.mutate(|keys| {
            keys.insert(id.clone(), record.clone());
        })?;
        self.audit(
            "app_key_created",
            username,
            &[("key", json!(id)), ("name", json!(name)), ("by", json!(by))],
        );
        log::info!(
            "'{}' made the application key '{name}' ({id}).",
            if by.is_empty() { username } else { by }
        );
        Ok(Ok((
            format!("{PREFIX}{id}_{secret}"),
            view(directory, &id, &record),
        )))
    }

    /// Take a key back; with `username`, only one of that user's. Whether one was there.
    ///
    /// # Errors
    ///
    /// The records cannot be read or written.
    pub fn revoke(&mut self, key_id: &str, username: Option<&str>, by: &str) -> io::Result<bool> {
        let mut gone = None;
        self.mutate(|keys| {
            let owner = keys
                .get(key_id)
                .and_then(|record| record.get("user"))
                .and_then(Value::as_str);
            if owner.is_some() && username.is_none_or(|username| owner == Some(username)) {
                gone = keys.shift_remove(key_id);
            }
        })?;
        let Some(record) = gone else {
            return Ok(false);
        };
        self.audit(
            "app_key_revoked",
            record
                .get("user")
                .and_then(Value::as_str)
                .unwrap_or_default(),
            &[
                ("key", json!(key_id)),
                ("name", record.get("name").cloned().unwrap_or(Value::Null)),
                ("by", json!(by)),
            ],
        );
        Ok(true)
    }

    /// Record a key's use, at most once in [`TOUCH_SECONDS`] unless the client changed.
    fn touch(&mut self, key_id: &str, client: &str) {
        let now = now();
        if let Some(record) = self.keys.get(key_id)
            && record.get("client").and_then(Value::as_str) == Some(client)
            && now - number(record.get("last_used")) < TOUCH_SECONDS
        {
            return;
        }
        let stamped = self.mutate(|keys| {
            if let Some(Value::Object(record)) = keys.get_mut(key_id) {
                record.insert("last_used".into(), json!(now));
                record.insert("client".into(), json!(client));
            }
        });
        if let Err(error) = stamped {
            log::debug!("Could not record the use of key {key_id}: {error}");
        }
    }

    fn count_failure(&mut self, address: &str) {
        let now = now();
        self.failures.retain(|_, stamps| {
            stamps.retain(|stamp| now - stamp < 60.0);
            !stamps.is_empty()
        });
        if self.failures.len() < MAX_FAILURE_SOURCES {
            self.failures
                .entry(address.to_owned())
                .or_default()
                .push(now);
        }
    }

    /// Whether an address sent too many wrong keys within the last minute.
    #[must_use]
    pub fn locked_out(&self, address: &str) -> bool {
        let now = now();
        self.failures.get(address).is_some_and(|stamps| {
            stamps.iter().filter(|stamp| now - **stamp < 60.0).count() >= TRIES
        })
    }

    /// The built-in administrator's key whose hash is that of `key` whole.
    fn root_key_matching(&self, key: &str) -> Option<String> {
        let whole = hash(key);
        let mut found = None;
        for (id, record) in self.root_records() {
            if same(&whole, record.get("hash")) {
                found = Some(id);
            }
        }
        found
    }

    /// The record of the key a companion app presents, by id, or its refusal.
    ///
    /// A key of the `ssk_` shape is looked up by its id; any other text is tried whole against
    /// the administrator's keys, wrong ones counted per address as at the web sign-in.
    pub fn authenticate(
        &mut self,
        directory: &Directory,
        key: &str,
        client: &str,
        address: &str,
    ) -> Result<(String, Value), KeyRefused> {
        let id = if let Some((id, secret)) = parse(key) {
            let record = self.keys.get(id);
            if !record.is_some_and(|record| same(&hash(secret), record.get("hash"))) {
                return refused("unknown", format!("no key {id}"));
            }
            id.to_owned()
        } else {
            if self.locked_out(address) {
                return refused("locked", "too many wrong keys; try again in a minute");
            }
            let Some(id) = self.root_key_matching(key.trim()) else {
                self.count_failure(address);
                return refused("unknown", "not an application key");
            };
            id
        };
        let record = self.keys.get(&id).cloned().unwrap_or(Value::Null);
        let now = now();
        if users::truthy(record.get("expires")) && number(record.get("expires")) <= now {
            return refused("expired", format!("key {id} expired"));
        }
        let username = record
            .get("user")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let effective = directory.effective_settings(username, None);
        if effective
            .get("application_keys")
            .is_some_and(|allowed| !users::truthy(Some(allowed)))
        {
            return refused(
                "disabled",
                format!("'{username}' may not use application keys"),
            );
        }
        let named = client.trim().to_lowercase();
        let client = if users::APP_KEY_CLIENTS.contains(&named.as_str()) {
            named.as_str()
        } else {
            "other"
        };
        let allowed = effective
            .get("application_key_clients")
            .and_then(Value::as_array)
            .is_some_and(|clients| clients.iter().any(|item| item.as_str() == Some(client)));
        if !allowed {
            return refused(
                "client",
                format!("'{username}' may not use application keys from {client}"),
            );
        }
        if dormant(directory, username, now) {
            return refused(
                "dormant",
                format!("the keys of '{username}' wait for a web sign-in"),
            );
        }
        self.touch(&id, client);
        Ok((id, record))
    }

    /// Log a refused key.
    pub fn refuse(&self, key: &str, client: &str, address: &str, code: &str) {
        let id = parse(key).map_or("", |(id, _)| id);
        self.audit(
            "sign_in_refused",
            "",
            &[
                ("via", json!("app_key")),
                ("key", json!(id)),
                ("client", json!(client)),
                ("address", json!(address)),
                ("reason", json!(code)),
            ],
        );
    }

    /// The identity of the web sign-in a root key starts, or the key's refusal.
    ///
    /// # Errors
    ///
    /// The records cannot be read.
    pub fn web_sign_in(
        &mut self,
        key: &str,
        address: &str,
    ) -> io::Result<Result<Map<String, Value>, KeyRefused>> {
        let key = key.trim();
        if self.locked_out(address) {
            return Ok(refused(
                "locked",
                "too many wrong keys; try again in a minute",
            ));
        }
        self.load()?;
        let by_id = parse(key).and_then(|(id, secret)| {
            self.keys
                .get(id)
                .filter(|record| same(&hash(secret), record.get("hash")))
                .map(|_| id.to_owned())
        });
        let Some(id) = by_id.or_else(|| self.root_key_matching(key)) else {
            self.count_failure(address);
            self.audit(
                "sign_in_refused",
                users::ADMIN,
                &[("via", json!("root")), ("address", json!(address))],
            );
            return Ok(refused("refused", "the key is nobody's"));
        };
        let record = self.keys.get(&id).cloned().unwrap_or(Value::Null);
        if record.get("user").and_then(Value::as_str) != Some(users::ADMIN) {
            return Ok(refused(
                "notRoot",
                "only the built-in administrator's keys sign in to the web app",
            ));
        }
        if users::truthy(record.get("expires")) && number(record.get("expires")) <= now() {
            return Ok(refused("expired", format!("key {id} expired")));
        }
        self.touch(&id, "web");
        let Value::Object(identity) = json!({
            "username": users::ADMIN,
            "admin": true,
            "groups": [],
            "subject": "root",
            "via": "root",
            "expires": null,
            "key": id,
            "key_hash": record.get("hash").cloned().unwrap_or(Value::Null),
        }) else {
            unreachable!("an object literal")
        };
        Ok(Ok(identity))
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

    /// Apply a change to the records as the file holds them now, and write them back; again where
    /// another node wrote them in between, as it does with each use of a key, up to
    /// [`WRITE_TRIES`] in all.
    fn mutate(&mut self, mut change: impl FnMut(&mut Map<String, Value>)) -> io::Result<()> {
        let mut tries = 1;
        loop {
            self.load()?;
            change(&mut self.keys);
            match self.save() {
                Err(error)
                    if tries < WRITE_TRIES && error.to_string() == crate::store::CONFLICT =>
                {
                    tries += 1;
                    // Nodes that ran into each other once do not wait equally long.
                    let mut wait = [0];
                    let _ = aws_lc_rs::rand::fill(&mut wait);
                    std::thread::sleep(std::time::Duration::from_millis(
                        5 + u64::from(wait[0]) / 8,
                    ));
                }
                saved => return saved,
            }
        }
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
                keys.insert(env_id.clone(), record(ENV_KEY_NAME, env_hash.clone()));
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
        let added = self.mutate(|keys| {
            let has_root = keys
                .values()
                .any(|record| record.get("user").and_then(Value::as_str) == Some(users::ADMIN));
            if !has_root {
                keys.insert(id.clone(), made.clone());
            }
        });
        if let Err(error) = added {
            log::info!("The root key was set elsewhere: {error}");
            return Ok(());
        }
        if !self.keys.contains_key(&id) {
            return Ok(());
        }
        match write_private(root_key_path, format!("{PREFIX}{id}_{secret}\n").as_bytes()) {
            Ok(()) => log::warn!(
                "Generated the root key; sign in to the web app as '{}' with the content of {}, then delete that file.",
                users::ADMIN,
                root_key_path.display()
            ),
            Err(error) => log::error!(
                "Could not write the root key to {}: {error}",
                root_key_path.display()
            ),
        }
        Ok(())
    }
}

/// A number as Python's `str()` writes it: a whole float with its `.0`.
fn python_number(value: &Value) -> String {
    match value.as_f64() {
        Some(number) if value.is_f64() && number.fract() == 0.0 => format!("{number:.1}"),
        _ => value.to_string(),
    }
}

/// Write a file only its owner reads, whatever permissions one that is there had.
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
    // Best effort: a filesystem without modes takes the file all the same.
    let _ = file.set_permissions(std::os::unix::fs::PermissionsExt::from_mode(0o600));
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
    fn a_private_file_is_the_owners_alone_where_it_was_not_before() {
        use std::os::unix::fs::PermissionsExt as _;
        let directory = tempfile::tempdir().expect("a directory");
        let path = directory.path().join("Caddyfile");
        std::fs::write(&path, "of an older release").expect("written");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).expect("chmod");
        write_private(&path, b"secret").expect("written");
        let mode = std::fs::metadata(&path)
            .expect("there")
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
        assert_eq!(std::fs::read(&path).expect("read"), b"secret");
    }

    #[test]
    fn the_first_start_makes_a_root_key_and_the_setting_replaces_it() {
        let directory = tempfile::tempdir().expect("a directory");
        let root_key = directory.path().join("root_key");
        let mut keys = Keys::new(directory.path(), &directory.path().to_string_lossy());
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
