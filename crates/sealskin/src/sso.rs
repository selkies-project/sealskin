// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Web sign-ins, as the Python server's `sso` keeps them: a random token the browser holds in the
//! [`SESSION_COOKIE`] cookie names a record here, kept under the SHA-256 of the token in
//! `sso_keys_path` (written 0600), with the user, how they signed in, the groups a provider named,
//! and when it ends.
//!
//! The built-in administrator signs in with one of their application keys, the root key: such a
//! sign-in has no end of its own and lasts until it is signed out, the key it was made with is
//! revoked, replaced, or expires (checked against the records every [`CHECK_SECONDS`]), the node's
//! `root_sign_in` is off, or it goes unused as long as a browser keeps its cookie. Its token is
//! replaced at most once a day ([`SignIns::renew_root`]); the old one answers until the new one
//! is first used and [`RENEWED_GRACE_SECONDS`] after.
//!
//! A provider's sign-in (OpenID Connect, SAML) is taken while it lasts. An OpenID Connect one with
//! a refresh token is refreshed with the provider when its last check is older than
//! [`CHECK_SECONDS`] ([`SignIns::refresh_due`], then [`SignIns::refreshed`]): a refusal ends it, an
//! unreachable provider does not. While its browser is away, an application key of its user has it
//! refreshed once the provider's last answer is older than [`KEY_CHECK_SECONDS`]
//! ([`SignIns::key_check_due`]), which never lengthens it.

use std::io;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value, json};

use crate::{application_keys, audit, persistence};

pub mod oidc;
pub mod provider;
pub mod saml;
pub mod xmldsig;

/// The cookie of a web sign-in.
pub const SESSION_COOKIE: &str = "__Host-sealskin";
/// How long a root sign-in's cookie lives, and how long the sign-in may go unused.
pub const ROOT_COOKIE_SECONDS: f64 = 400.0 * 86_400.0;
/// How often a root sign-in's token is replaced, at most.
pub const ROOT_RENEW_SECONDS: f64 = 86_400.0;
/// How long a replaced token answers after its successor's first use.
pub const RENEWED_GRACE_SECONDS: f64 = 60.0;
/// How often a sign-in is checked against what it rests on.
pub const CHECK_SECONDS: f64 = 60.0;
/// How old a provider's last answer about a user may be before an application key of theirs asks
/// for another: shorter than the half hour many providers let an unused refresh token last, and a
/// fifteenth of what an open web app asks.
pub const KEY_CHECK_SECONDS: f64 = 900.0;

fn now() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0.0, |elapsed| elapsed.as_secs_f64())
}

fn number(value: Option<&Value>) -> f64 {
    value.and_then(Value::as_f64).unwrap_or(0.0)
}

/// The id a sign-in is kept under: the hash of its token.
#[must_use]
pub fn session_id(token: &str) -> String {
    aws_lc_rs::digest::digest(&aws_lc_rs::digest::SHA256, token.as_bytes())
        .as_ref()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// Whether a sign-in's end has passed: a root sign-in's once its cookie would have, or its
/// replaced token's grace is over.
fn lapsed(record: &Value, now: f64) -> bool {
    match record.get("expires") {
        Some(Value::Null) => {
            let retires = record.get("retires").filter(|retires| !retires.is_null());
            if retires.is_some_and(|retires| number(Some(retires)) <= now) {
                return true;
            }
            now - number(record.get("checked")) > ROOT_COOKIE_SECONDS
        }
        expires => number(expires) <= now,
    }
}

/// The record's field with when the provider last answered for the sign-in.
const ANSWERED: &str = "answered";

/// When the provider last answered for a sign-in: at a refresh, or as it began.
fn answered(record: &Value) -> f64 {
    number(record.get(ANSWERED).or_else(|| record.get("created")))
}

/// Whether a sign-in is `username`'s.
fn is_of(record: &Value, username: &str) -> bool {
    record.get("username").and_then(Value::as_str) == Some(username)
}

/// Whether a sign-in is by OpenID Connect, lasts, and holds a refresh token.
fn refreshable(record: &Value, now: f64) -> bool {
    record.get("via").and_then(Value::as_str) == Some("oidc")
        && crate::users::truthy(record.get("refresh_token"))
        && !lapsed(record, now)
}

/// The record's field with the reason last logged for groups that could not be read again.
const UNREAD: &str = "oidc_groups_unread";

/// Keep why a sign-in's groups could not be read; whether that is another reason than the last, so
/// that a provider that never names them is logged once and not at every check.
fn newly_unread(record: &mut Map<String, Value>, why: &str) -> bool {
    record.insert(UNREAD.into(), json!(why)) != Some(json!(why))
}

/// What a sign-in's token names now.
#[derive(Debug)]
pub enum Current {
    /// The sign-in, while it lasts.
    Signed(Map<String, Value>),
    /// None, or one that ended.
    Ended,
}

/// This node's web sign-ins.
#[derive(Debug)]
pub struct SignIns {
    path: PathBuf,
    cluster: PathBuf,
    node_state: String,
    keys: Map<String, Value>,
}

impl SignIns {
    /// Read this node's sign-ins, dropping those that ended.
    #[must_use]
    pub fn load(path: &Path, cluster_path: &Path, node_state_path: &str) -> Self {
        let data = persistence::read_yaml(path).unwrap_or_else(|error| {
            log::error!("Could not read the web sign-ins: {error}");
            Value::Null
        });
        let now = now();
        let keys: Map<String, Value> = data
            .get("keys")
            .and_then(Value::as_object)
            .into_iter()
            .flatten()
            .filter(|(_, record)| record.is_object() && !lapsed(record, now))
            .map(|(id, record)| (id.clone(), record.clone()))
            .collect();
        if !keys.is_empty() {
            log::info!("Loaded {} web sign-in(s).", keys.len());
        }
        Self {
            path: path.to_path_buf(),
            cluster: cluster_path.to_path_buf(),
            node_state: node_state_path.to_owned(),
            keys,
        }
    }

    fn save(&self) -> io::Result<()> {
        persistence::write_yaml(&self.path, &json!({ "keys": self.keys }))?;
        // The file holds sign-ins: its owner's alone, whatever it had before.
        let _ = std::fs::set_permissions(
            &self.path,
            std::os::unix::fs::PermissionsExt::from_mode(0o600),
        );
        Ok(())
    }

    /// Start a sign-in for an identity and return the token the browser keeps.
    ///
    /// # Errors
    ///
    /// The sign-ins cannot be written.
    pub fn open_session(&mut self, identity: &Map<String, Value>) -> io::Result<String> {
        let token = application_keys::token_urlsafe(32);
        let now = now();
        self.keys.retain(|_, record| !lapsed(record, now));
        let mut record = identity.clone();
        record.insert("created".into(), json!(now));
        record.insert("checked".into(), json!(now));
        self.keys.insert(session_id(&token), Value::Object(record));
        self.save()?;
        let username = identity
            .get("username")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let via = identity.get("via").cloned().unwrap_or(Value::Null);
        let admin = identity
            .get("admin")
            .filter(|admin| admin.as_bool() == Some(true));
        audit::record(
            &self.node_state,
            "sign_in",
            username,
            &[
                ("via", via.clone()),
                ("admin", admin.cloned().unwrap_or(Value::Null)),
            ],
        );
        log::info!(
            "'{username}' signed in through {}{}.",
            via.as_str().unwrap_or_default(),
            if admin.is_some() {
                " as an administrator"
            } else {
                ""
            }
        );
        Ok(token)
    }

    /// The sign-in kept under `kid` while it lasts (see the module's account).
    pub fn current(&mut self, kid: &str, root_sign_in: bool) -> Current {
        let now = now();
        let Some(record) = self.keys.get(kid).cloned() else {
            return Current::Ended;
        };
        let via = record
            .get("via")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        if lapsed(&record, now) || (via == "root" && !root_sign_in) {
            self.revoke(kid);
            return Current::Ended;
        }
        let Value::Object(mut record) = record else {
            return Current::Ended;
        };
        if via == "root" {
            let replaces = record
                .get("replaces")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            if let Some(Value::Object(replaced)) = self.keys.get_mut(&replaces)
                && replaced.get("successor").and_then(Value::as_str) == Some(kid)
                && replaced.get("retires").is_none_or(Value::is_null)
            {
                replaced.insert("retires".into(), json!(now + RENEWED_GRACE_SECONDS));
                self.save_or_log();
            }
            if now - number(record.get("checked")) < CHECK_SECONDS {
                return Current::Signed(record);
            }
            record.insert("checked".into(), json!(now));
            self.keys
                .insert(kid.to_owned(), Value::Object(record.clone()));
            let text = |name: &str| {
                record
                    .get(name)
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned()
            };
            match application_keys::signs_in_web(&self.cluster, &text("key"), &text("key_hash")) {
                Ok(true) => {}
                Ok(false) => {
                    self.revoke(kid);
                    return Current::Ended;
                }
                Err(error) => {
                    log::warn!("Could not check the key of a root sign-in: {error}");
                    return Current::Signed(record);
                }
            }
            self.save_or_log();
            return Current::Signed(record);
        }
        Current::Signed(record)
    }

    /// The OpenID Connect sign-in kept under `kid`, where it lasts, holds a refresh token, and was
    /// last checked [`CHECK_SECONDS`] ago or more.
    #[must_use]
    pub fn refresh_due(&self, kid: &str) -> Option<Map<String, Value>> {
        let record = self.keys.get(kid)?;
        let now = now();
        let due = refreshable(record, now) && now - number(record.get("checked")) >= CHECK_SECONDS;
        due.then(|| record.as_object().cloned())?
    }

    /// The sign-in to refresh for an application key of `username`: of those that last and hold a
    /// refresh token, the one the provider answered for last, where that was [`KEY_CHECK_SECONDS`]
    /// ago or more. One the provider did not answer for is due again after [`CHECK_SECONDS`].
    #[must_use]
    pub fn key_check_due(&self, username: &str) -> Option<String> {
        let now = now();
        let (kid, record) = self
            .keys
            .iter()
            .filter(|(_, record)| is_of(record, username) && refreshable(record, now))
            .max_by(|(_, one), (_, other)| answered(one).total_cmp(&answered(other)))?;
        let due = now - answered(record) >= KEY_CHECK_SECONDS
            && now - number(record.get("checked")) >= CHECK_SECONDS;
        due.then(|| kid.clone())
    }

    /// Whether a sign-in of `username` lasts on this node.
    #[must_use]
    pub fn lasts_for(&self, username: &str) -> bool {
        let now = now();
        self.keys
            .values()
            .any(|record| is_of(record, username) && !lapsed(record, now))
    }

    /// Take what a refresh of the sign-in kept under `kid` came to, where it still lasts: an end
    /// the provider gave revokes it; otherwise it is checked now, with the refresh token, groups,
    /// and end the provider gave, `admin` where the groups it names now grant administration.
    /// One refreshed `for_key`, with its browser away, ends no later than it did. Whether it goes
    /// on.
    pub fn refreshed(
        &mut self,
        kid: &str,
        outcome: oidc::Refreshed,
        admin: bool,
        max_age: f64,
        for_key: bool,
    ) -> bool {
        let Some(Value::Object(record)) = self.keys.get_mut(kid) else {
            return false;
        };
        let username = record
            .get("username")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        if let Some(why) = outcome.ended {
            log::info!(
                "The identity provider ended the sign-in of '{username}': {}",
                crate::users::python_repr(&why)
            );
            self.revoke(kid);
            return false;
        }
        if let Some(token) = outcome.refresh_token {
            record.insert("refresh_token".into(), token);
        }
        let now = now();
        record.insert("checked".into(), json!(now));
        if let Some(groups) = outcome.groups {
            record.insert("groups".into(), json!(groups));
            record.insert("admin".into(), json!(admin));
            record.shift_remove(UNREAD);
        }
        if outcome.userinfo_groups {
            record.insert(oidc::USERINFO_GROUPS.into(), json!(true));
        }
        if let Some(why) = outcome.unread
            && newly_unread(record, &why)
        {
            log::warn!(
                "Could not read the groups of '{username}' again: {}",
                crate::users::python_repr(&why)
            );
        }
        if let Some(seconds) = outcome.expires_in {
            let created = number(record.get("created"));
            let mut expires = (now + seconds).min(created + max_age);
            if for_key {
                expires = expires.min(number(record.get("expires")));
            }
            record.insert("expires".into(), json!(expires));
        }
        if outcome.failed.is_none() {
            record.insert(ANSWERED.into(), json!(now));
        }
        if let Some(why) = outcome.failed {
            log::warn!(
                "Could not check the sign-in of '{username}' with the identity provider: {}",
                crate::users::python_repr(&why)
            );
        }
        self.save_or_log();
        true
    }

    fn save_or_log(&self) {
        if let Err(error) = self.save() {
            log::warn!("Could not write the web sign-ins: {error}");
        }
    }

    /// Give the root sign-in kept under `kid` a new token when one is due, and return it.
    ///
    /// # Errors
    ///
    /// The sign-ins cannot be written.
    pub fn renew_root(&mut self, kid: &str) -> io::Result<Option<String>> {
        let now = now();
        let Some(Value::Object(record)) = self.keys.get(kid).cloned() else {
            return Ok(None);
        };
        if record.get("via").and_then(Value::as_str) != Some("root")
            || record
                .get("retires")
                .is_some_and(|retires| !retires.is_null())
        {
            return Ok(None);
        }
        let renewed = record
            .get("renewed")
            .filter(|renewed| crate::users::truthy(Some(renewed)))
            .or_else(|| record.get("created"));
        if now - number(renewed) < ROOT_RENEW_SECONDS {
            return Ok(None);
        }
        if let Some(successor) = record.get("successor").and_then(Value::as_str) {
            self.keys.shift_remove(successor);
        }
        let token = application_keys::token_urlsafe(32);
        let successor = session_id(&token);
        let mut kept: Map<String, Value> = record
            .iter()
            .filter(|(name, _)| !matches!(name.as_str(), "replaces" | "successor"))
            .map(|(name, value)| (name.clone(), value.clone()))
            .collect();
        kept.insert("renewed".into(), json!(now));
        kept.insert("replaces".into(), json!(kid));
        self.keys.insert(successor.clone(), Value::Object(kept));
        if let Some(Value::Object(old)) = self.keys.get_mut(kid) {
            old.insert("renewed".into(), json!(now));
            old.insert("successor".into(), json!(successor));
        }
        self.save()?;
        Ok(Some(token))
    }

    /// The records, by id, for a test to age.
    #[cfg(test)]
    pub fn keys_mut(&mut self) -> &mut Map<String, Value> {
        &mut self.keys
    }

    /// End the sign-in kept under `kid`.
    pub fn revoke(&mut self, kid: &str) {
        if self.keys.shift_remove(kid).is_some() {
            self.save_or_log();
        }
    }

    /// End the sign-in kept under `kid` as its user signs out, with the token a renewal linked to
    /// it.
    pub fn end_sign_in(&mut self, kid: &str) {
        let linked: Vec<String> = ["replaces", "successor"]
            .iter()
            .filter_map(|name| {
                self.keys
                    .get(kid)
                    .and_then(|record| record.get(*name))
                    .and_then(Value::as_str)
                    .map(str::to_owned)
            })
            .collect();
        for other in linked {
            self.keys.shift_remove(&other);
        }
        self.revoke(kid);
    }

    /// End the sign-ins `ends` picks: the users whose sign-ins ended.
    pub fn end_where(&mut self, ends: impl Fn(&Value) -> bool) -> Vec<String> {
        let mut ended = Vec::new();
        self.keys.retain(|_, record| {
            let ending = ends(record);
            if ending {
                ended.push(
                    record
                        .get("username")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_owned(),
                );
            }
            !ending
        });
        if !ended.is_empty() {
            self.save_or_log();
        }
        ended
    }

    /// End this node's root sign-ins made with an application key, as when it is revoked.
    pub fn end_sign_ins_with_key(&mut self, key_id: &str) {
        self.end_where(|record| {
            record.get("via").and_then(Value::as_str) == Some("root")
                && record.get("key").and_then(Value::as_str) == Some(key_id)
        });
    }

    /// End every sign-in of a user on this node, as when the account goes.
    pub fn end_sign_ins_of(&mut self, username: &str) {
        self.end_where(|record| is_of(record, username));
    }
}

/// Which sign-ins the settings configure, and the provider a signed-out browser goes to at once.
#[must_use]
pub fn enabled(settings: &crate::settings::Settings) -> Value {
    let oidc = !settings.oidc_issuer.is_empty() && !settings.oidc_client_id.is_empty();
    let saml = !settings.saml_metadata_url.is_empty();
    let auto = settings.auto_sign_in.trim().to_lowercase();
    let auto = match auto.as_str() {
        "oidc" if oidc => "oidc",
        "saml" if saml => "saml",
        _ => "",
    };
    json!({
        "oidc": oidc,
        "saml": saml,
        "proxy": !settings.proxy_auth_user_header.is_empty(),
        "root": settings.root_sign_in,
        "key": settings.legacy_auth,
        "auto": auto,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn identity() -> Map<String, Value> {
        let Value::Object(identity) = json!({
            "username": "admin", "admin": true, "groups": [], "subject": "root", "via": "root",
            "expires": null, "key": "k1", "key_hash": "h1",
        }) else {
            unreachable!("an object literal")
        };
        identity
    }

    #[test]
    fn a_root_sign_in_lasts_while_its_key_does_and_ends_when_signed_out() {
        let state = tempfile::tempdir().expect("a directory");
        let path = state.path().join("sso_keys.yml");
        persistence::write_yaml(
            &state.path().join(application_keys::YAML_NAME),
            &json!({"keys": {"k1": {"user": "admin", "hash": "h1", "expires": null}}}),
        )
        .expect("written");
        let node = state.path().to_string_lossy().into_owned();
        let mut sign_ins = SignIns::load(&path, state.path(), &node);
        let token = sign_ins.open_session(&identity()).expect("opened");
        let kid = session_id(&token);
        assert!(matches!(sign_ins.current(&kid, true), Current::Signed(_)));
        assert!(
            matches!(
                SignIns::load(&path, state.path(), &node).current(&kid, true),
                Current::Signed(_)
            ),
            "kept over a restart"
        );
        assert!(
            matches!(sign_ins.current(&kid, false), Current::Ended),
            "root_sign_in off ends it"
        );
        let token = sign_ins.open_session(&identity()).expect("opened");
        let kid = session_id(&token);
        // A check due finds the key replaced.
        if let Some(Value::Object(record)) = sign_ins.keys.get_mut(&kid) {
            record.insert("checked".into(), json!(0.0));
            record.insert("key_hash".into(), json!("another"));
        }
        assert!(matches!(sign_ins.current(&kid, true), Current::Ended));
        let token = sign_ins.open_session(&identity()).expect("opened");
        sign_ins.end_sign_in(&session_id(&token));
        assert!(matches!(
            sign_ins.current(&session_id(&token), true),
            Current::Ended
        ));
        assert_eq!(
            std::fs::metadata(&path)
                .map(|meta| std::os::unix::fs::PermissionsExt::mode(&meta.permissions()) & 0o777)
                .ok(),
            Some(0o600)
        );
    }

    #[test]
    fn why_groups_were_not_read_is_new_once_for_each_reason() {
        let mut record = Map::new();
        let new = ["no claim", "no claim", "no answer", "no answer"]
            .map(|why| newly_unread(&mut record, why));
        assert_eq!(new, [true, false, true, false]);
    }

    #[test]
    fn a_renewed_token_retires_the_old_one_after_its_first_use() {
        let state = tempfile::tempdir().expect("a directory");
        persistence::write_yaml(
            &state.path().join(application_keys::YAML_NAME),
            &json!({"keys": {"k1": {"user": "admin", "hash": "h1", "expires": null}}}),
        )
        .expect("written");
        let node = state.path().to_string_lossy().into_owned();
        let mut sign_ins = SignIns::load(&state.path().join("sso.yml"), state.path(), &node);
        let old = session_id(&sign_ins.open_session(&identity()).expect("opened"));
        assert_eq!(
            sign_ins.renew_root(&old).expect("written"),
            None,
            "not due yet"
        );
        if let Some(Value::Object(record)) = sign_ins.keys.get_mut(&old) {
            record.insert("created".into(), json!(now() - ROOT_RENEW_SECONDS - 1.0));
        }
        let new = session_id(
            &sign_ins
                .renew_root(&old)
                .expect("written")
                .expect("renewed"),
        );
        assert!(
            matches!(sign_ins.current(&old, true), Current::Signed(_)),
            "the old token still answers"
        );
        assert!(matches!(sign_ins.current(&new, true), Current::Signed(_)));
        assert!(
            number(sign_ins.keys[&old].get("retires")) > now(),
            "its grace started"
        );
        sign_ins.end_sign_in(&new);
        assert!(sign_ins.keys.is_empty(), "signing out ends both");
    }
}
