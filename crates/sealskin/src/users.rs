// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Users, administrators, and groups, kept in the files the Python server's `user_manager` keeps
//! them in, and the settings a user's requests run under.
//!
//! - `keys/admins/<username>`: the administrator's public key PEM.
//! - `keys/users/<username>`: a `--- Settings ---` YAML block followed by a `--- Public Key ---`
//!   PEM block, empty for a user who signs in only through an identity provider. Its YAML is
//!   PyYAML's without `allow_unicode`, so anything beyond ASCII is escaped.
//! - `groups/<name>`: YAML settings its members get.
//!
//! A user in no group is judged by [`DEFAULT_GROUP`], which has no file. In groups, each setting
//! is taken from the groups that set it ([`Directory::effective_settings`]): a switch takes its
//! restricting value when any group gives it that ([`SWITCHES`]), a limit the smallest any group
//! sets ([`LIMITS`]), the pools are those any group allows less those any denies, and the
//! companion apps a key may come from those every group that names any allows. A user a sign-in
//! created held carries `approved: false` and waits ([`Directory::held`]) until placed in a group.
//! The built-in administrator [`ADMIN`] needs no file: the root key signs them in, and the key
//! file the first start writes is the same account's.

use std::collections::{BTreeSet, HashMap};
use std::io;
use std::path::Path;

use serde_json::{Map, Value, json};

use crate::{persistence, yaml};

/// The built-in administrator.
pub const ADMIN: &str = "admin";
/// The group of a user in none, which has no file.
pub const DEFAULT_GROUP: &str = "default";
/// Names no group file may take.
pub const RESERVED_GROUP_NAMES: [&str; 3] = [DEFAULT_GROUP, "all", "none"];
/// The companion apps an application key may come from.
pub const APP_KEY_CLIENTS: [&str; 5] = ["chrome", "firefox", "android", "ios", "other"];
/// Switches and the value of each that restricts: where groups disagree, that value wins.
pub const SWITCHES: [(&str, bool); 16] = [
    ("active", false),
    ("admin", false),
    ("persistent_storage", false),
    ("public_sharing", false),
    ("edit_templates", false),
    ("gpu", false),
    ("gpu_share", false),
    ("home_migration", false),
    ("vpn", false),
    ("harden_container", true),
    ("harden_openbox", true),
    ("application_keys", false),
    ("application_key_follow_sign_in", true),
    ("dashboard_customize", false),
    ("dashboard_links", false),
    ("dashboard_feeds", false),
];
/// Limits, where a negative value sets none and the smallest any group sets wins.
pub const LIMITS: [&str; 9] = [
    "storage_limit",
    "session_limit",
    "session_cpus",
    "session_memory_mb",
    "session_hours",
    "session_idle_minutes",
    "allowance_hours",
    "application_key_days",
    "application_key_dormant_hours",
];
/// The settings of the application keys, which bind administrators too.
pub const APP_KEY_SETTINGS: [&str; 5] = [
    "application_keys",
    "application_key_clients",
    "application_key_days",
    "application_key_dormant_hours",
    "application_key_follow_sign_in",
];

/// The settings of a user whose record sets none, in the order every answer lists them.
#[must_use]
pub fn default_user_settings() -> Map<String, Value> {
    let Value::Object(defaults) = json!({
        "active": true,
        "group": DEFAULT_GROUP,
        "groups": [],
        "admin": false,
        "persistent_storage": true,
        "public_sharing": false,
        "harden_container": false,
        "harden_openbox": false,
        "edit_templates": false,
        "gpu": true,
        "gpu_share": true,
        "home_migration": true,
        "storage_limit": -1,
        "session_limit": -1,
        "session_cpus": -1,
        "session_memory_mb": -1,
        "session_hours": -1,
        "session_idle_minutes": -1,
        "allowance_hours": -1,
        "allowance_period": "month",
        "pools": [],
        "pools_denied": [],
        "proot_catalog": null,
        "collaboration_profile": null,
        "vpn": true,
        "application_keys": true,
        "application_key_clients": APP_KEY_CLIENTS,
        "application_key_days": -1,
        "application_key_dormant_hours": -1,
        "application_key_follow_sign_in": false,
        "dashboard_customize": true,
        "dashboard_links": true,
        "dashboard_feeds": true,
    }) else {
        unreachable!("an object literal")
    };
    defaults
}

/// Whether Python takes a value for true.
#[must_use]
pub fn truthy(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::Bool(flag)) => *flag,
        Some(Value::Number(number)) => number.as_f64().is_some_and(|number| number != 0.0),
        Some(Value::String(text)) => !text.is_empty(),
        Some(Value::Array(items)) => !items.is_empty(),
        Some(Value::Object(map)) => !map.is_empty(),
    }
}

/// A value as Python's `str()` writes it, for the names lists hold.
fn text_of(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Bool(true) => "True".into(),
        Value::Bool(false) => "False".into(),
        Value::Null => "None".into(),
        other => other.to_string(),
    }
}

/// The items of a list setting; nothing for anything else.
fn items(value: Option<&Value>) -> &[Value] {
    value.and_then(Value::as_array).map_or(&[], Vec::as_slice)
}

/// A group name an identity provider gives, as the groups are matched on: trimmed, its leading
/// `/` of a group path dropped.
fn provider_name(value: &Value) -> String {
    text_of(value).trim().trim_start_matches('/').to_owned()
}

/// The groups a settings block names, the single `group` of older files first.
#[must_use]
pub fn groups_named(settings: &Map<String, Value>) -> Vec<String> {
    let mut names: Vec<String> = items(settings.get("groups"))
        .iter()
        .filter(|group| truthy(Some(group)))
        .map(text_of)
        .filter(|name| !RESERVED_GROUP_NAMES.contains(&name.as_str()))
        .collect();
    if let Some(single) = settings.get("group").filter(|single| truthy(Some(single))) {
        let single = text_of(single);
        if !RESERVED_GROUP_NAMES.contains(&single.as_str()) && !names.contains(&single) {
            names.insert(0, single);
        }
    }
    names
}

/// Read a user file: its settings over the defaults, and its public key, empty for none.
///
/// # Errors
///
/// A settings block that is not a YAML mapping.
pub fn parse_user_file(text: &str) -> Result<(Map<String, Value>, String), yaml::Error> {
    let (settings, key) = text.split_once("--- Public Key ---").unwrap_or((text, ""));
    let settings = settings.replacen("--- Settings ---", "", 1);
    let mut merged = default_user_settings();
    match yaml::parse(settings.trim())? {
        Value::Object(own) => merged.extend(own),
        Value::Null => {}
        _ => return Err(yaml::Error::new("the settings are no mapping")),
    }
    let groups = groups_named(&merged);
    let group = groups
        .first()
        .map_or(DEFAULT_GROUP.to_owned(), Clone::clone);
    merged.insert("groups".into(), json!(groups));
    merged.insert("group".into(), Value::String(group));
    Ok((merged, key.trim().to_owned()))
}

/// Write a user file as the Python server writes one.
#[must_use]
pub fn render_user_file(public_key: &str, settings: &Map<String, Value>) -> String {
    let mut stored = settings.clone();
    let groups = groups_named(&stored);
    let group = groups
        .first()
        .map_or(DEFAULT_GROUP.to_owned(), Clone::clone);
    stored.insert("groups".into(), json!(groups));
    stored.insert("group".into(), Value::String(group));
    let settings = yaml::dump(&Value::Object(stored), false);
    format!(
        "--- Settings ---\n{}\n--- Public Key ---\n{}\n",
        settings.trim(),
        public_key.trim()
    )
}

/// A user the files hold.
#[derive(Clone, Debug)]
pub struct User {
    /// The name.
    pub username: String,
    /// The public key PEM a key-file client's tokens are checked with; empty for none.
    pub public_key: String,
    /// An administrator of `keys/admins`.
    pub is_admin: bool,
    /// The user file's settings over the defaults; none for an administrator.
    pub settings: Option<Map<String, Value>>,
}

/// Every user and group, as last read.
#[derive(Clone, Debug, Default)]
pub struct Directory {
    users: HashMap<String, User>,
    /// Group names to their settings, in the order of their files.
    groups: Map<String, Value>,
    /// `sso_admin_group`, its leading `/` dropped.
    admin_group: String,
}

impl Directory {
    /// Read the users, administrators, and groups.
    ///
    /// An administrator file with no key and a user file that does not parse are passed over
    /// with an error logged, as the Python server passes them over.
    ///
    /// # Errors
    ///
    /// A file that exists and cannot be read.
    pub fn load(keys: &Path, groups: &Path, admin_group: &str) -> io::Result<Self> {
        let mut users = HashMap::new();
        let admins = keys.join("admins");
        for username in persistence::list_names(&admins) {
            let key = persistence::read_bytes(&admins.join(&username))?.unwrap_or_default();
            let key = String::from_utf8_lossy(&key).trim().to_owned();
            if !key.is_empty() {
                users.insert(
                    username.clone(),
                    User {
                        username,
                        public_key: key,
                        is_admin: true,
                        settings: None,
                    },
                );
            }
        }
        let files = keys.join("users");
        for username in persistence::list_names(&files) {
            if users.contains_key(&username) || username == ADMIN {
                continue;
            }
            let Some(data) = persistence::read_bytes(&files.join(&username))? else {
                continue;
            };
            match parse_user_file(&String::from_utf8_lossy(&data)) {
                Ok((settings, key)) => {
                    users.insert(
                        username.clone(),
                        User {
                            username,
                            public_key: key,
                            is_admin: false,
                            settings: Some(settings),
                        },
                    );
                }
                Err(error) => log::error!(
                    "Failed to parse user file {}: {error}",
                    files.join(&username).display()
                ),
            }
        }
        let mut group_settings = Map::new();
        for name in persistence::list_names(groups) {
            match persistence::read_yaml(&groups.join(&name)) {
                Ok(settings @ Value::Object(_)) => {
                    group_settings.insert(name, settings);
                }
                Ok(_) => {}
                Err(error) => log::error!("Failed to load group {name}: {error}"),
            }
        }
        Ok(Self {
            users,
            groups: group_settings,
            admin_group: admin_group.trim().trim_start_matches('/').to_owned(),
        })
    }

    /// A user by name. [`ADMIN`] has one with or without a file: the public key of the key file
    /// the first start wrote, where it exists.
    #[must_use]
    pub fn get(&self, username: &str) -> Option<User> {
        if username == ADMIN {
            let key = self
                .users
                .get(ADMIN)
                .map(|user| user.public_key.clone())
                .unwrap_or_default();
            return Some(User {
                username: ADMIN.into(),
                public_key: key,
                is_admin: true,
                settings: None,
            });
        }
        self.users.get(username).cloned()
    }

    fn stored(&self, username: &str) -> Option<&Map<String, Value>> {
        self.users
            .get(username)
            .and_then(|user| user.settings.as_ref())
    }

    /// The groups a user is in: those the user file names that exist, then those whose name or
    /// `sso_groups` the provider's groups name. `None` takes the groups of the last sign-in.
    #[must_use]
    pub fn groups_of(&self, username: &str, provider_groups: Option<&[Value]>) -> Vec<String> {
        let empty = Map::new();
        let stored = self.stored(username).unwrap_or(&empty);
        let provider_groups =
            provider_groups.unwrap_or_else(|| items(stored.get("provider_groups")));
        let mut names: Vec<String> = groups_named(stored)
            .into_iter()
            .filter(|name| self.groups.contains_key(name))
            .collect();
        let brought: BTreeSet<String> = provider_groups
            .iter()
            .filter(|group| !text_of(group).trim().is_empty())
            .map(provider_name)
            .collect();
        for (name, group) in &self.groups {
            let mapped = items(group.get("sso_groups"))
                .iter()
                .map(provider_name)
                .any(|mapped| brought.contains(&mapped));
            if !names.contains(name) && (brought.contains(name) || mapped) {
                names.push(name.clone());
            }
        }
        names
    }

    /// Whether the groups a provider named include `sso_admin_group`.
    #[must_use]
    pub fn in_admin_group(&self, provider_groups: &[Value]) -> bool {
        !self.admin_group.is_empty()
            && provider_groups
                .iter()
                .any(|group| provider_name(group) == self.admin_group)
    }

    /// Whether a user waits for an administrator: created held, in no group, not approved.
    #[must_use]
    pub fn held(&self, username: &str, provider_groups: Option<&[Value]>) -> bool {
        let Some(user) = self.users.get(username) else {
            return false;
        };
        if user.is_admin {
            return false;
        }
        let empty = Map::new();
        let stored = user.settings.as_ref().unwrap_or(&empty);
        if stored.get("approved") != Some(&Value::Bool(false)) || truthy(stored.get("admin")) {
            return false;
        }
        let provider_groups =
            provider_groups.unwrap_or_else(|| items(stored.get("provider_groups")));
        !self.in_admin_group(provider_groups)
            && self.groups_of(username, Some(provider_groups)).is_empty()
    }

    /// The settings a user's sessions and requests run under (see the module's account).
    /// Administrators get the defaults, short of their PRoot Apps catalog, collaboration
    /// profiles, and application key settings, which bind them too.
    #[must_use]
    pub fn effective_settings(
        &self,
        username: &str,
        provider_groups: Option<&[Value]>,
    ) -> Map<String, Value> {
        let Some(user) = self.get(username) else {
            return default_user_settings();
        };
        let mut base = default_user_settings();
        if let Some(own) = &user.settings {
            base.extend(own.clone());
        }
        let names = self.groups_of(username, provider_groups);
        let members: Vec<&Map<String, Value>> = names
            .iter()
            .filter_map(|name| self.groups.get(name).and_then(Value::as_object))
            .collect();
        // A catalog is a choice, not a limit: the user's own, else the first group's that makes one.
        let catalog = base
            .get("proot_catalog")
            .filter(|catalog| truthy(Some(catalog)))
            .or_else(|| {
                members.iter().find_map(|group| {
                    group
                        .get("proot_catalog")
                        .filter(|catalog| truthy(Some(catalog)))
                })
            })
            .cloned()
            .unwrap_or(Value::Null);
        // Profiles bind like switches: the groups' together where any names one, else the user's own.
        let named: Vec<Value> = members
            .iter()
            .filter_map(|group| {
                group
                    .get("collaboration_profile")
                    .filter(|profile| truthy(Some(profile)))
                    .cloned()
            })
            .collect();
        let profiles = if !named.is_empty() {
            named
        } else if truthy(base.get("collaboration_profile")) {
            base.get("collaboration_profile")
                .cloned()
                .into_iter()
                .collect()
        } else {
            Vec::new()
        };
        let mut effective = base.clone();
        let default_names = vec![DEFAULT_GROUP.to_owned()];
        effective.insert(
            "groups".into(),
            json!(if names.is_empty() {
                &default_names
            } else {
                &names
            }),
        );
        effective.insert(
            "group".into(),
            json!(names.first().map_or(DEFAULT_GROUP, String::as_str)),
        );
        effective.insert("proot_catalog".into(), catalog.clone());
        effective.insert(
            "collaboration_profiles".into(),
            Value::Array(profiles.clone()),
        );
        for (key, restricting) in SWITCHES {
            let chosen: Vec<bool> = members
                .iter()
                .filter_map(|group| group.get(key).filter(|value| !value.is_null()))
                .map(|value| truthy(Some(value)))
                .collect();
            if !chosen.is_empty() {
                effective.insert(
                    key.into(),
                    Value::Bool(if chosen.contains(&restricting) {
                        restricting
                    } else {
                        !restricting
                    }),
                );
            }
        }
        for key in LIMITS {
            let chosen: Vec<(&Value, f64)> = members
                .iter()
                .filter_map(|group| group.get(key))
                .filter_map(|value| number(value).map(|n| (value, n)))
                .filter(|(_, n)| *n >= 0.0)
                .collect();
            // Python's `min` keeps the first of equals.
            let Some(&(least, amount)) =
                chosen
                    .iter()
                    .fold(None, |least: Option<&(&Value, f64)>, item| match least {
                        Some(found) if found.1 <= item.1 => Some(found),
                        _ => Some(item),
                    })
            else {
                continue;
            };
            effective.insert(key.into(), least.clone());
            if key == "allowance_hours" {
                let period = members
                    .iter()
                    .find(|group| group.get(key).and_then(number) == Some(amount))
                    .and_then(|group| {
                        group
                            .get("allowance_period")
                            .filter(|period| truthy(Some(period)))
                    })
                    .or_else(|| base.get("allowance_period"))
                    .cloned()
                    .unwrap_or(Value::Null);
                effective.insert("allowance_period".into(), period);
            }
        }
        // The apps a key may come from: the user's own list, narrowed by every group that sets one.
        let mut clients: BTreeSet<String> = items(base.get("application_key_clients"))
            .iter()
            .map(text_of)
            .collect();
        for group in &members {
            if let Some(Value::Array(allowed)) = group.get("application_key_clients") {
                let allowed: BTreeSet<String> = allowed.iter().map(text_of).collect();
                clients.retain(|client| allowed.contains(client));
            }
        }
        effective.insert("application_key_clients".into(), json!(clients));
        if user.is_admin {
            let mut admin = default_user_settings();
            admin.insert("admin".into(), Value::Bool(true));
            admin.insert("proot_catalog".into(), catalog);
            admin.insert("collaboration_profiles".into(), Value::Array(profiles));
            for key in APP_KEY_SETTINGS {
                admin.insert(
                    key.into(),
                    effective.get(key).cloned().unwrap_or(Value::Null),
                );
            }
            return admin;
        }
        let allowed: BTreeSet<String> = members
            .iter()
            .flat_map(|group| items(group.get("pools")))
            .chain(items(base.get("pools")))
            .map(text_of)
            .collect();
        let denied: BTreeSet<String> = members
            .iter()
            .flat_map(|group| items(group.get("pools_denied")))
            .chain(items(base.get("pools_denied")))
            .map(text_of)
            .collect();
        effective.insert("pools".into(), json!(allowed));
        effective.insert("pools_denied".into(), json!(denied));
        effective
    }
}

/// A number as Python's `isinstance(value, int | float)` takes one, a flag included.
fn number(value: &Value) -> Option<f64> {
    match value {
        Value::Number(number) => number.as_f64(),
        Value::Bool(flag) => Some(f64::from(u8::from(*flag))),
        _ => None,
    }
}

#[cfg(test)]
mod tests;
