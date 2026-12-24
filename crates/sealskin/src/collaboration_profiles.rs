// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Collaboration profiles: what the rooms of users and groups may do, as the Python server's
//! `collaboration_profiles` keeps them.
//!
//! A profile switches the features of a collaboration room on or off, says how the stream is
//! sized, and caps how many people may be in the room. The profiles are one shared record,
//! `collaboration_profiles.yml`, read at start into memory, records that do not validate left
//! out.
//!
//! A user's rooms run under the profiles their groups name or, where no group names one, the
//! user's own. Where several apply, each feature takes its most restrictive value ([`merge`]): it
//! is on only where every profile has it on, the stream is the controller's where any profile
//! says so, and the smallest limit wins. A room always takes one kind of invite: where the
//! profiles together turn both off, read-only invites stay on. A user under no profile gets
//! [`default_rules`], every feature on.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::RwLock;

use serde_json::{Map, Value, json};

use crate::form::{self, Field, Kind};
use crate::persistence;
use crate::users::Directory;

/// The features a profile switches on or off.
pub const FEATURES: [&str; 9] = [
    "chat",
    "webcams",
    "microphones",
    "app_switcher",
    "gamepads",
    "input_handoff",
    "participant_invites",
    "readonly_invites",
    "participants_share",
];

const MODEL: &str = "CollaborationProfile";
const ONE_INVITE: &str = "A collaboration profile keeps participant or read-only invites on.";

/// The fields of the Python server's `CollaborationProfile`, in its order.
#[must_use]
pub fn fields() -> Vec<Field> {
    let mut fields = vec![
        Field::required("id", Kind::Text).matching(r"^[A-Za-z0-9_-]{1,64}$"),
        Field::required("name", Kind::Text).length(1, 80),
    ];
    fields.extend(
        FEATURES
            .iter()
            .map(|feature| Field::with_default(feature, Kind::Bool, json!(true))),
    );
    fields.push(
        Field::with_default("resolution", Kind::Text, json!("follow"))
            .one_of(&["follow", "controller"]),
    );
    fields.push(Field::with_default("max_viewers", Kind::Int, json!(-1)).above(-2.0, 1000.0));
    fields
}

/// A profile as the model takes it, or pydantic's account of why not.
///
/// # Errors
///
/// A field the model refuses, or both kinds of invite off.
pub fn validate(body: &Map<String, Value>) -> Result<Map<String, Value>, String> {
    let profile = form::validate(MODEL, &fields(), body)?;
    if profile["participant_invites"] != json!(true) && profile["readonly_invites"] != json!(true) {
        return Err(form::model_error(MODEL, ONE_INVITE, body).to_string());
    }
    Ok(profile)
}

/// The rules of a room no profile governs: every feature on, the stream following, no limit.
#[must_use]
pub fn default_rules() -> Map<String, Value> {
    let mut rules: Map<String, Value> = FEATURES
        .iter()
        .map(|feature| ((*feature).to_owned(), json!(true)))
        .collect();
    rules.insert("resolution".into(), json!("follow"));
    rules.insert("max_viewers".into(), json!(-1));
    rules
}

/// The rules of a room under every one of `profiles`, each feature at its most restrictive.
#[must_use]
pub fn merge<'a>(profiles: impl IntoIterator<Item = &'a Map<String, Value>>) -> Map<String, Value> {
    let mut rules = default_rules();
    for profile in profiles {
        for feature in FEATURES {
            let on = rules[feature] == json!(true) && profile[feature] == json!(true);
            rules.insert(feature.into(), json!(on));
        }
        if profile["resolution"] == "controller" {
            rules.insert("resolution".into(), json!("controller"));
        }
        let limit = profile["max_viewers"].as_i64().unwrap_or(-1);
        if limit >= 0 {
            let current = rules["max_viewers"].as_i64().unwrap_or(-1);
            let least = if current < 0 {
                limit
            } else {
                current.min(limit)
            };
            rules.insert("max_viewers".into(), json!(least));
        }
    }
    if rules["participant_invites"] != json!(true) && rules["readonly_invites"] != json!(true) {
        rules.insert("readonly_invites".into(), json!(true));
    }
    rules
}

/// Why a profile was not kept or removed.
#[derive(Debug)]
pub enum Refused {
    /// Another profile has its name, or users and groups still name it.
    Invalid(String),
    /// No profile has the id.
    Missing,
    /// The record could not be written; nothing changed.
    Failed(io::Error),
}

/// The users and groups that name a profile, each sorted.
#[must_use]
pub fn used_by(directory: &Directory, profile_id: &str) -> (Vec<String>, Vec<String>) {
    let names = |settings: Option<&Map<String, Value>>| {
        settings
            .and_then(|settings| settings.get("collaboration_profile"))
            .and_then(Value::as_str)
            == Some(profile_id)
    };
    let mut users: Vec<String> = directory
        .admins()
        .chain(directory.plain_users())
        .filter(|user| names(user.settings.as_ref()))
        .map(|user| user.username.clone())
        .collect();
    users.sort();
    let mut groups: Vec<String> = directory
        .groups()
        .iter()
        .filter(|(_, settings)| names(settings.as_object()))
        .map(|(name, _)| name.clone())
        .collect();
    groups.sort();
    (users, groups)
}

/// Python's `str.casefold` where it differs from lowering: the letters that fold to two.
#[must_use]
pub fn casefold(text: &str) -> String {
    text.chars()
        .flat_map(char::to_lowercase)
        .fold(String::new(), |mut folded, ch| {
            match ch {
                'ß' => folded.push_str("ss"),
                'ς' => folded.push('σ'),
                other => folded.push(other),
            }
            folded
        })
}

/// The profiles kept, by id, in the record's order.
#[derive(Debug)]
pub struct Profiles {
    path: PathBuf,
    kept: RwLock<Map<String, Value>>,
}

impl Profiles {
    /// The record at `path`, each entry that validates.
    ///
    /// # Errors
    ///
    /// The record exists and cannot be read.
    pub fn load(path: &Path) -> std::io::Result<Self> {
        let records = persistence::read_yaml(path)?;
        let mut kept = Map::new();
        for record in records.as_array().into_iter().flatten() {
            let Some(record) = record.as_object() else {
                log::warn!(
                    "Skipping a collaboration profile record that does not validate: not a mapping"
                );
                persistence::note_unread(path);
                continue;
            };
            match validate(record) {
                Ok(profile) => {
                    let id = profile["id"].as_str().unwrap_or_default().to_owned();
                    kept.insert(id, Value::Object(profile));
                }
                Err(why) => {
                    log::warn!(
                        "Skipping a collaboration profile record that does not validate: {why}"
                    );
                    persistence::note_unread(path);
                }
            }
        }
        Ok(Self {
            path: path.to_path_buf(),
            kept: RwLock::new(kept),
        })
    }

    fn read(&self) -> std::sync::RwLockReadGuard<'_, Map<String, Value>> {
        self.kept
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn write(&self) -> std::sync::RwLockWriteGuard<'_, Map<String, Value>> {
        self.kept
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Every profile, in the record's order.
    #[must_use]
    pub fn all(&self) -> Vec<Map<String, Value>> {
        self.read()
            .values()
            .filter_map(|profile| profile.as_object().cloned())
            .collect()
    }

    /// Whether a profile of the id is kept.
    #[must_use]
    pub fn contains(&self, profile_id: &str) -> bool {
        self.read().contains_key(profile_id)
    }

    /// The `id` and `name` of every profile, sorted by name in any case, as the user and group
    /// settings pick one.
    #[must_use]
    pub fn names(&self) -> Vec<Value> {
        let mut names: Vec<(String, Value)> = self
            .read()
            .values()
            .map(|profile| {
                let name = profile["name"].as_str().unwrap_or_default();
                (
                    name.to_lowercase(),
                    json!({ "id": profile["id"], "name": name }),
                )
            })
            .collect();
        names.sort_by(|a, b| a.0.cmp(&b.0));
        names.into_iter().map(|(_, named)| named).collect()
    }

    fn save(&self, kept: &Map<String, Value>) -> io::Result<()> {
        let records: Vec<Value> = kept.values().cloned().collect();
        persistence::write_yaml(&self.path, &Value::Array(records))
    }

    /// Keep a profile, new or changed; rooms started from then on run under it.
    ///
    /// # Errors
    ///
    /// Another profile has its name, or the record could not be written.
    pub fn put(&self, profile: Map<String, Value>) -> Result<Map<String, Value>, Refused> {
        let id = profile["id"].as_str().unwrap_or_default().to_owned();
        let name = profile["name"].as_str().unwrap_or_default().to_owned();
        let mut kept = self.write();
        let taken = kept.iter().any(|(other, record)| {
            *other != id && casefold(record["name"].as_str().unwrap_or_default()) == casefold(&name)
        });
        if taken {
            return Err(Refused::Invalid(format!(
                "Another collaboration profile is named '{name}'."
            )));
        }
        let mut changed = kept.clone();
        changed.insert(id, Value::Object(profile.clone()));
        self.save(&changed).map_err(Refused::Failed)?;
        *kept = changed;
        Ok(profile)
    }

    /// Remove a profile no user or group names.
    ///
    /// # Errors
    ///
    /// No such profile, users or groups name it, or the record could not be written.
    pub fn delete(&self, directory: &Directory, profile_id: &str) -> Result<(), Refused> {
        let mut kept = self.write();
        if !kept.contains_key(profile_id) {
            return Err(Refused::Missing);
        }
        let (users, groups) = used_by(directory, profile_id);
        if !users.is_empty() || !groups.is_empty() {
            let named: Vec<String> = groups.into_iter().chain(users).collect();
            return Err(Refused::Invalid(format!(
                "The profile is in use by {}; choose another profile for them first.",
                named.join(", ")
            )));
        }
        let mut left = kept.clone();
        left.shift_remove(profile_id);
        self.save(&left).map_err(Refused::Failed)?;
        *kept = left;
        Ok(())
    }

    /// The rules a user's rooms run under, from their effective settings.
    ///
    /// # Errors
    ///
    /// A profile the settings name is no longer kept.
    pub fn rules_for(&self, effective: &Map<String, Value>) -> Result<Map<String, Value>, String> {
        let kept = self.read();
        let named: Vec<&str> = effective
            .get("collaboration_profiles")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect();
        let profiles: Option<Vec<&Map<String, Value>>> = named
            .iter()
            .map(|id| kept.get(*id).and_then(Value::as_object))
            .collect();
        profiles.map(merge).ok_or_else(|| {
            "A collaboration profile assigned to this account no longer exists; ask an administrator."
                .to_owned()
        })
    }
}

impl Profiles {
    /// Read the record again, as another node or an administrator left it; one that cannot be
    /// read leaves the profiles held.
    ///
    /// # Errors
    ///
    /// The record exists and cannot be read.
    pub fn reload(&self) -> std::io::Result<()> {
        let fresh = Self::load(&self.path)?;
        *self
            .kept
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = fresh
            .kept
            .into_inner()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn profile(extra: &Value) -> Result<Map<String, Value>, String> {
        let mut body = Map::new();
        body.insert("id".into(), json!("p"));
        body.insert("name".into(), json!("p"));
        if let Some(extra) = extra.as_object() {
            body.extend(extra.clone());
        }
        validate(&body)
    }

    fn ok(extra: &Value) -> Map<String, Value> {
        profile(extra).expect("a profile")
    }

    #[test]
    fn several_profiles_bind_each_feature_at_its_most_restrictive() {
        let profiles = [
            ok(&json!({ "chat": false, "max_viewers": 8 })),
            ok(&json!({ "gamepads": false, "resolution": "controller", "max_viewers": 3 })),
            ok(&json!({ "max_viewers": -1 })),
        ];
        let rules = merge(&profiles);
        assert_eq!(rules["chat"], json!(false));
        assert_eq!(rules["gamepads"], json!(false));
        assert_eq!(rules["webcams"], json!(true));
        assert_eq!(rules["resolution"], json!("controller"));
        assert_eq!(rules["max_viewers"], json!(3));
        assert_eq!(merge([]), default_rules());
    }

    #[test]
    fn a_room_keeps_one_kind_of_invite() {
        assert!(
            profile(&json!({ "participant_invites": false, "readonly_invites": false })).is_err()
        );
        let profiles = [
            ok(&json!({ "participant_invites": false })),
            ok(&json!({ "readonly_invites": false })),
        ];
        let rules = merge(&profiles);
        assert_eq!(rules["participant_invites"], json!(false));
        assert_eq!(rules["readonly_invites"], json!(true));
    }

    #[test]
    fn a_profile_is_held_to_its_model() {
        assert!(profile(&json!({ "resolution": "native" })).is_err());
        assert!(profile(&json!({ "max_viewers": 1001 })).is_err());
        assert!(profile(&json!({ "max_viewers": -2 })).is_err());
        assert!(profile(&json!({ "name": "" })).is_err());
        assert!(profile(&json!({ "id": "a/b" })).is_err());
        let taken = ok(&json!({ "chat": "off", "max_viewers": "4", "unknown": 1 }));
        assert_eq!(taken["chat"], json!(false));
        assert_eq!(taken["max_viewers"], json!(4));
        assert!(!taken.contains_key("unknown"));
    }

    #[test]
    fn a_room_is_not_started_under_a_profile_no_longer_kept() {
        let directory = tempfile::tempdir().expect("a directory");
        let profiles = Profiles::load(&directory.path().join("profiles.yml")).expect("readable");
        let mut effective = Map::new();
        effective.insert("collaboration_profiles".into(), json!(["gone"]));
        assert!(profiles.rules_for(&effective).is_err());
        assert_eq!(profiles.rules_for(&Map::new()), Ok(default_rules()));
    }

    #[test]
    fn a_record_that_cannot_be_read_again_leaves_the_profiles_held() {
        let directory = tempfile::tempdir().expect("a directory");
        let path = directory.path().join("profiles.yml");
        std::fs::write(&path, "- id: a\n  name: A\n").expect("written");
        let profiles = Profiles::load(&path).expect("readable");
        std::fs::write(&path, "- id: a\n  name: [\n").expect("written");
        assert!(profiles.reload().is_err());
        assert!(Profiles::load(&path).is_err(), "a start refuses it");
        assert_eq!(profiles.names(), [json!({ "id": "a", "name": "A" })]);
    }

    #[test]
    fn names_are_compared_folded() {
        assert_eq!(casefold("Straße"), casefold("STRASSE"));
        assert_eq!(casefold("ΣΟΦΟΣ"), casefold("σοφος"));
    }

    #[test]
    fn the_record_keeps_what_validates_and_a_refused_write_changes_nothing() {
        let directory = tempfile::tempdir().expect("a directory");
        let path = directory.path().join("profiles.yml");
        std::fs::write(
            &path,
            "- id: a\n  name: A\n- id: b\n- x\n- id: c\n  name: C\n  readonly_invites: false\n  participant_invites: false\n",
        )
        .expect("written");
        let profiles = Profiles::load(&path).expect("readable");
        assert_eq!(profiles.names(), [json!({ "id": "a", "name": "A" })]);
        let second = ok(&json!({ "id": "b", "name": "a" }));
        assert!(matches!(profiles.put(second), Err(Refused::Invalid(_))));
        let renamed = ok(&json!({ "id": "a", "name": "Z" }));
        assert!(profiles.put(renamed).is_ok());
        assert_eq!(
            persistence::read_yaml(&path).expect("read")[0]["name"],
            json!("Z")
        );
    }
}
