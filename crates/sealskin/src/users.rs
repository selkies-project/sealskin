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

use std::collections::BTreeSet;
use std::io;
use std::path::{Path, PathBuf};

use indexmap::IndexMap;

use serde_json::{Map, Value, json};

use crate::form::{Field, Kind};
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
/// Seconds before a web sign-in's end within which its record on the user is renewed.
pub const WEB_SIGN_IN_RENEW_SECONDS: f64 = 600.0;
/// Keys of a user record the server writes and an administrator's edit keeps.
pub const RECORD_KEYS: [&str; 4] = ["auth", "provider_groups", "approved", "web_sign_in"];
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

/// What kind of value a setting holds, by name.
fn setting_kind(name: &str) -> Kind {
    match name {
        "group" | "allowance_period" | "proot_catalog" | "collaboration_profile" => Kind::Text,
        "groups"
        | "pools"
        | "pools_denied"
        | "application_key_clients"
        | "provider_groups"
        | "sso_groups" => Kind::Texts,
        "storage_limit" | "session_limit" | "session_memory_mb" => Kind::Int,
        name if LIMITS.contains(&name) => Kind::Float,
        _ => Kind::Bool,
    }
}

const PERIOD: &str = "^(day|week|month)$";

/// The fields of the Python server's `UserSettings`: a user's own settings, and the form of
/// those a request runs under.
#[must_use]
pub fn user_settings_fields() -> Vec<Field> {
    let mut defaults = default_user_settings();
    defaults.insert("provider_groups".into(), json!([]));
    defaults.insert("approved".into(), json!(true));
    SETTING_NAMES
        .iter()
        .map(|&name| match defaults.get(name) {
            Some(Value::Null) | None => Field::optional(name, setting_kind(name)),
            Some(default) if name == "allowance_period" => {
                Field::with_default(name, Kind::Text, default.clone()).matching(PERIOD)
            }
            Some(default) => Field::with_default(name, setting_kind(name), default.clone()),
        })
        .collect()
}

/// The fields of the Python server's `GroupSettings`: what a group sets, `None` for what it
/// leaves to others.
#[must_use]
pub fn group_settings_fields() -> Vec<Field> {
    SETTING_NAMES
        .iter()
        .copied()
        .filter(|name| !matches!(*name, "group" | "groups" | "provider_groups" | "approved"))
        .chain(["sso_groups"])
        .map(|name| match name {
            "pools" | "pools_denied" | "sso_groups" => {
                Field::with_default(name, Kind::Texts, json!([]))
            }
            "allowance_period" => Field::optional(name, Kind::Text).matching(PERIOD),
            name => Field::optional(name, setting_kind(name)),
        })
        .collect()
}

/// Every setting of a user, in the order of [`default_user_settings`], then what the server keeps.
const SETTING_NAMES: [&str; 35] = [
    "active",
    "group",
    "groups",
    "admin",
    "persistent_storage",
    "public_sharing",
    "harden_container",
    "harden_openbox",
    "edit_templates",
    "gpu",
    "gpu_share",
    "home_migration",
    "storage_limit",
    "session_limit",
    "session_cpus",
    "session_memory_mb",
    "session_hours",
    "session_idle_minutes",
    "allowance_hours",
    "allowance_period",
    "pools",
    "pools_denied",
    "proot_catalog",
    "collaboration_profile",
    "vpn",
    "application_keys",
    "application_key_clients",
    "application_key_days",
    "application_key_dormant_hours",
    "application_key_follow_sign_in",
    "dashboard_customize",
    "dashboard_links",
    "dashboard_feeds",
    "provider_groups",
    "approved",
];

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

/// The groups a provider names as a record keeps them: sorted, once each, with no leading slash.
fn listed_groups(named: &[String]) -> Vec<String> {
    let mut listed: Vec<String> = named
        .iter()
        .filter(|group| !group.trim().is_empty())
        .map(|group| group.trim().trim_start_matches('/').to_owned())
        .collect();
    listed.sort();
    listed.dedup();
    listed
}

/// The provider's groups on a user's record, sorted.
fn kept_groups(settings: &Map<String, Value>) -> Vec<String> {
    let mut kept: Vec<String> = items(settings.get("provider_groups"))
        .iter()
        .map(text_of)
        .collect();
    kept.sort();
    kept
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
///
/// A reload keeps the place of a name it read before and puts a new one last, as the Python
/// server's `dict.update` does, so a listing shows users in the order they came until a restart
/// sorts them.
#[derive(Clone, Debug, Default)]
pub struct Directory {
    users: IndexMap<String, User>,
    /// Group names to their settings.
    groups: Map<String, Value>,
    /// `sso_admin_group`, its leading `/` dropped.
    admin_group: String,
    /// `keys_base_path`.
    keys: PathBuf,
    /// `groups_base_path`.
    groups_path: PathBuf,
}

/// Whether the account is inactive, by `effective`, the user's settings with the groups that count.
/// It binds an administrator whom a provider's group or a group's `admin` made one, or nothing here
/// would end the rights of somebody who left. The built-in administrator, those of `keys/admins`,
/// and users whose own `admin` switch is on are never inactive.
#[must_use]
pub fn switched_off(user: &User, effective: &Map<String, Value>) -> bool {
    let own = user
        .settings
        .as_ref()
        .is_some_and(|settings| truthy(settings.get("admin")));
    !(user.is_admin || (own && truthy(effective.get("admin"))) || truthy(effective.get("active")))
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
        let mut directory = Self {
            admin_group: admin_group.trim().trim_start_matches('/').to_owned(),
            keys: keys.to_path_buf(),
            groups_path: groups.to_path_buf(),
            ..Self::default()
        };
        directory.reload()?;
        Ok(directory)
    }

    /// Read the files again (see [`Directory::load`]).
    ///
    /// # Errors
    ///
    /// A file that exists and cannot be read.
    pub fn reload(&mut self) -> io::Result<()> {
        log::info!("Reloading users, admins, and groups...");
        let (keys, groups) = (self.keys.as_path(), self.groups_path.as_path());
        let mut users = IndexMap::new();
        let admins = keys.join("admins");
        for username in persistence::list_names(&admins) {
            let key = match persistence::read_bytes(&admins.join(&username)) {
                Ok(key) => key.unwrap_or_default(),
                Err(error) => {
                    log::error!("Failed to load admin '{username}': {error}");
                    continue;
                }
            };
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
            let data = match persistence::read_bytes(&files.join(&username)) {
                Ok(Some(data)) => data,
                Ok(None) => continue,
                Err(error) => {
                    log::error!(
                        "Failed to parse user file {}: {error}",
                        files.join(&username).display()
                    );
                    continue;
                }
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
                Err(error) => {
                    let path = files.join(&username);
                    log::error!("Failed to parse user file {}: {error}", path.display());
                    persistence::note_unread(&path);
                }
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
        self.users.retain(|name, _| users.contains_key(name));
        self.users.extend(users);
        self.groups
            .retain(|name, _| group_settings.contains_key(name));
        self.groups.extend(group_settings);
        log::info!(
            "Loaded {} user(s) and {} group(s).",
            self.users.len(),
            self.groups.len()
        );
        Ok(())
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

    /// Whether a user may no longer use what runs in their name: deleted, or inactive.
    #[must_use]
    pub fn shut_out(&self, username: &str) -> bool {
        self.get(username)
            .is_none_or(|user| switched_off(&user, &self.effective_settings(username, None)))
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

/// Names a user's storage may not take: the server's own directories beside them start so.
pub const RESERVED_NAME_PREFIX: &str = "sealskin_";
/// The longest name a user may have.
pub const MAX_NAME_LENGTH: usize = 128;
/// The directory beside a user's homes that holds the files every session of theirs shares.
pub const SHARED_FILES_DIR: &str = "_sealskin_shared_files";

/// Why a change to the users or their storage was not made: refused as asked (the Python
/// server's `ValueError`, whose words the API passes on), or failed.
#[derive(Debug)]
pub enum Refused {
    /// The change is not one to make.
    Invalid(String),
    /// A file could not be read or written.
    Failed(io::Error),
}

/// What [`Directory::ensure_user`] found.
#[derive(Debug, PartialEq, Eq)]
pub enum Ensured {
    /// A user there was, bound now where it was not.
    Known,
    /// A user made at its first sign-in, `held` where it waits for an administrator, with the
    /// provider's groups as the record keeps them.
    Created { held: bool, groups: Vec<String> },
    /// No such user, and sign-ins create none: why.
    NoAccount(String),
}

impl From<io::Error> for Refused {
    fn from(error: io::Error) -> Self {
        Self::Failed(error)
    }
}

fn invalid<T>(why: impl Into<String>) -> Result<T, Refused> {
    Err(Refused::Invalid(why.into()))
}

/// Whether text is a name a file may take: letters, digits, `_`, and `-`.
#[must_use]
pub fn is_plain_name(text: &str) -> bool {
    !text.is_empty()
        && text
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
}

/// Whether a name is one of the server's own directories under `storage_path`.
#[must_use]
pub fn reserved_name(username: &str) -> bool {
    username.to_lowercase().starts_with(RESERVED_NAME_PREFIX)
}

/// Refuse a name that is not filesystem safe or that the server keeps for itself.
///
/// # Errors
///
/// [`Refused::Invalid`] saying which.
pub fn validate_name(username: &str) -> Result<(), Refused> {
    if !is_plain_name(username) || username.chars().count() > MAX_NAME_LENGTH {
        return invalid("Invalid username. Use only letters, numbers, underscore, or hyphen.");
    }
    if reserved_name(username) {
        return invalid(format!(
            "Usernames starting with '{RESERVED_NAME_PREFIX}' are reserved."
        ));
    }
    Ok(())
}

/// The last component of a path, as Python's `os.path.basename` takes it.
fn basename(name: &str) -> &str {
    name.rsplit('/').next().unwrap_or(name)
}

/// A user's storage directory, none for a name that would leave `storage_path`.
fn storage_of(storage: &Path, username: &str) -> Option<PathBuf> {
    (!username.is_empty() && !username.contains('/') && username != "." && username != "..")
        .then(|| storage.join(username))
}

/// Remove the storage this node holds for a user, home directories included.
///
/// # Errors
///
/// The directory could not be removed.
pub fn delete_storage(storage: &Path, username: &str) -> io::Result<()> {
    let Some(path) = storage_of(storage, basename(username)) else {
        return Ok(());
    };
    if path.is_dir() {
        crate::fsutil::remove_dir_all(&path)?;
        log::info!("Deleted storage for '{username}'.");
    }
    Ok(())
}

/// A user's home directories on this node: the directories in their storage, sorted, but for the
/// hidden ones, whose names no home can have: a copy on its way in or out.
#[must_use]
pub fn home_dirs(storage: &Path, username: &str) -> Vec<String> {
    let Some(path) =
        storage_of(storage, username).filter(|path| !reserved_name(username) && path.is_dir())
    else {
        return Vec::new();
    };
    if let Err(error) = std::fs::read_dir(&path) {
        log::error!("Error listing home directories for {username}: {error}");
        return Vec::new();
    }
    let mut names = dir_names(&path);
    names.retain(|name| !name.starts_with('.'));
    names.sort();
    names
}

/// The names of the directories in `path`, links followed; none where it cannot be read.
#[must_use]
pub fn dir_names(path: &Path) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(path) else {
        return Vec::new();
    };
    entries
        .filter_map(Result::ok)
        .filter(|entry| std::fs::metadata(entry.path()).is_ok_and(|metadata| metadata.is_dir()))
        .filter_map(|entry| entry.file_name().into_string().ok())
        .collect()
}

/// Make the directory of a user's shared files where no session has yet, as a session's start does.
pub fn make_shared_files(storage: &Path, username: &str) {
    let Some(path) = storage_of(storage, username).filter(|_| !reserved_name(username)) else {
        return;
    };
    let mut builder = std::fs::DirBuilder::new();
    std::os::unix::fs::DirBuilderExt::mode(builder.recursive(true), 0o755);
    if let Err(error) = builder.create(path.join(SHARED_FILES_DIR)) {
        log::error!("Failed to create the shared files directory for {username}: {error}");
    }
}

/// Make a home directory for a user, with the `Desktop/files` a session's file manager opens.
///
/// # Errors
///
/// [`Refused::Invalid`] for a name no directory may take or one that exists.
pub fn create_home_dir(storage: &Path, username: &str, home: &str) -> Result<(), Refused> {
    if !is_plain_name(home) {
        return invalid(
            "Invalid home directory name. Use only letters, numbers, underscore, or hyphen.",
        );
    }
    let Some(path) = storage_of(storage, username).map(|path| path.join(home)) else {
        return invalid("Path escapes base directory.");
    };
    if path.exists() {
        return invalid(format!(
            "Home directory '{home}' already exists for user '{username}'."
        ));
    }
    let mut builder = std::fs::DirBuilder::new();
    std::os::unix::fs::DirBuilderExt::mode(builder.recursive(true), 0o755);
    builder
        .create(path.join("Desktop/files"))
        .inspect_err(|error| {
            log::error!("Failed to create home directory for {username}: {error}")
        })?;
    log::info!("Created home directory '{home}' for user '{username}'.");
    Ok(())
}

/// Delete one of a user's home directories.
///
/// # Errors
///
/// [`Refused::Invalid`] for a name no directory may take or one that is not there.
pub fn delete_home_dir(storage: &Path, username: &str, home: &str) -> Result<(), Refused> {
    if !is_plain_name(home) {
        return invalid("Invalid home directory name.");
    }
    let path = storage_of(storage, basename(username)).map(|path| path.join(basename(home)));
    let Some(path) = path.filter(|path| path.is_dir()) else {
        return invalid(format!(
            "Home directory '{home}' not found for user '{username}'."
        ));
    };
    crate::fsutil::remove_dir_all(&path).inspect_err(|error| {
        log::error!("Failed to delete home directory for {username}: {error}")
    })?;
    log::info!("Deleted home directory '{home}' for user '{username}'.");
    Ok(())
}

impl Directory {
    /// The administrators, in the order they came.
    pub fn admins(&self) -> impl Iterator<Item = &User> {
        self.users.values().filter(|user| user.is_admin)
    }

    /// The users who are no administrators of `keys/admins`, in the order they came.
    pub fn plain_users(&self) -> impl Iterator<Item = &User> {
        self.users.values().filter(|user| !user.is_admin)
    }

    /// The groups and their settings, in the order they came.
    #[must_use]
    pub const fn groups(&self) -> &Map<String, Value> {
        &self.groups
    }

    /// Whether a user signs in as an administrator: one of `keys/admins`, or a user whose last
    /// sign-in named `sso_admin_group` or placed them in a group that sets `admin`, while the
    /// account is active.
    #[must_use]
    pub fn administers(&self, username: &str) -> bool {
        let Some(user) = self.users.get(username) else {
            return false;
        };
        if user.is_admin {
            return true;
        }
        let empty = Map::new();
        let stored = user.settings.as_ref().unwrap_or(&empty);
        let effective = self.effective_settings(username, None);
        !switched_off(user, &effective)
            && (self.in_admin_group(items(stored.get("provider_groups")))
                || truthy(effective.get("admin")))
    }

    fn user_file(&self, username: &str) -> PathBuf {
        self.keys.join("users").join(basename(username))
    }

    fn admin_file(&self, username: &str) -> PathBuf {
        self.keys.join("admins").join(basename(username))
    }

    /// A new key pair for a user who brings no key: the private half, and the public.
    fn key_pair(public_key: Option<&str>) -> Result<(Option<String>, String), Refused> {
        if let Some(public) = public_key {
            return Ok((None, public.to_owned()));
        }
        let (private, public) = crate::keys::generate(aws_lc_rs::rsa::KeySize::Rsa2048)
            .map_err(|error| Refused::Failed(io::Error::other(error.to_string())))?;
        Ok((Some(private), public))
    }

    /// Make a user with a key of theirs, or one made now whose private half is returned.
    ///
    /// # Errors
    ///
    /// [`Refused::Invalid`] for a name no user may take or one that is taken.
    pub fn create_user(
        &mut self,
        username: &str,
        public_key: Option<&str>,
        settings: &Map<String, Value>,
    ) -> Result<Option<String>, Refused> {
        validate_name(username)?;
        if self.users.contains_key(username) || username == ADMIN {
            return invalid(format!("User '{username}' already exists."));
        }
        let (private, public) = Self::key_pair(public_key)?;
        self.write_user_file(username, &public, settings)?;
        self.reload()?;
        Ok(private)
    }

    /// Make an administrator, as [`Directory::create_user`] makes a user.
    ///
    /// # Errors
    ///
    /// [`Refused::Invalid`] for a name no user may take or one that is taken.
    pub fn create_admin(
        &mut self,
        username: &str,
        public_key: Option<&str>,
    ) -> Result<Option<String>, Refused> {
        validate_name(username)?;
        if self.users.contains_key(username) || username == ADMIN {
            return invalid(format!("User or admin '{username}' already exists."));
        }
        let (private, public) = Self::key_pair(public_key.filter(|key| !key.is_empty()))?;
        persistence::write_bytes(&self.admin_file(username), public.trim().as_bytes())?;
        self.reload()?;
        Ok(private)
    }

    fn write_user_file(
        &self,
        username: &str,
        public_key: &str,
        settings: &Map<String, Value>,
    ) -> io::Result<()> {
        let path = self.user_file(username);
        persistence::write_bytes(&path, render_user_file(public_key, settings).as_bytes())?;
        log::info!("Wrote user file for '{username}' at {}", path.display());
        Ok(())
    }

    /// Delete an administrator and their storage.
    ///
    /// # Errors
    ///
    /// [`Refused::Invalid`] for the built-in administrator or one there is not.
    pub fn delete_admin(&mut self, username: &str, storage: &Path) -> Result<(), Refused> {
        if username == ADMIN {
            return invalid(format!(
                "The built-in administrator '{ADMIN}' cannot be deleted."
            ));
        }
        if !self.get(username).is_some_and(|user| user.is_admin) {
            return invalid(format!("Admin '{username}' not found."));
        }
        delete_storage(storage, username)?;
        persistence::remove(&self.admin_file(username))?;
        self.reload()?;
        log::info!("Deleted admin '{username}'.");
        Ok(())
    }

    /// Delete a user and their storage.
    ///
    /// # Errors
    ///
    /// [`Refused::Invalid`] for an administrator or a user there is not.
    pub fn delete_user(&mut self, username: &str, storage: &Path) -> Result<(), Refused> {
        let Some(user) = self.get(username) else {
            return invalid(format!("User '{username}' not found."));
        };
        if user.is_admin {
            return invalid("Cannot delete an admin user.");
        }
        delete_storage(storage, username)?;
        persistence::remove(&self.user_file(username))?;
        self.reload()?;
        log::info!("Deleted user '{username}'.");
        Ok(())
    }

    /// Replace a user's settings, keeping what the server records on the user.
    ///
    /// # Errors
    ///
    /// [`Refused::Invalid`] for an administrator or a user there is not.
    pub fn update_user_settings(
        &mut self,
        username: &str,
        settings: &Map<String, Value>,
    ) -> Result<(), Refused> {
        let Some(user) = self.get(username) else {
            return invalid(format!("User '{username}' not found."));
        };
        if user.is_admin {
            return invalid("Cannot update settings for an admin user.");
        }
        let mut merged = settings.clone();
        for (key, value) in user.settings.iter().flatten() {
            if RECORD_KEYS.contains(&key.as_str()) {
                merged.insert(key.clone(), value.clone());
            }
        }
        self.write_user_file(username, &user.public_key, &merged)?;
        self.reload()?;
        Ok(())
    }

    /// Whether a sign-in that names these groups would write the user's record: a user it creates,
    /// or groups other than those kept.
    #[must_use]
    pub fn sign_in_writes(&self, username: &str, provider_groups: &[String]) -> bool {
        self.users
            .get(username)
            .and_then(|user| user.settings.as_ref())
            .is_none_or(|settings| kept_groups(settings) != listed_groups(provider_groups))
    }

    /// The user a sign-in through `via` vouches for, the record created or bound where needed:
    /// the first sign-in through each protocol binds the user to the provider's `subject`, and the
    /// groups the provider named are kept on the record. A user created while `hold` is on waits
    /// for an administrator (see [`Directory::held`]).
    ///
    /// # Errors
    ///
    /// [`Refused::Invalid`] for a name SealSkin cannot use, a key-file administrator's, or a user
    /// bound to another subject.
    pub fn ensure_user(
        &mut self,
        username: &str,
        via: &str,
        subject: &str,
        provider_groups: &[String],
        create: bool,
        hold: bool,
    ) -> Result<Ensured, Refused> {
        validate_name(username)?;
        if username == ADMIN {
            return invalid(
                "The built-in administrator signs in with the root key or its key file alone.",
            );
        }
        let user = self.users.get(username).cloned();
        if user.as_ref().is_some_and(|user| user.is_admin) {
            return invalid(format!("'{username}' is a key-file administrator."));
        }
        if user.is_none() && !create {
            return Ok(Ensured::NoAccount(format!(
                "No user '{username}' exists and sign-ins create none."
            )));
        }
        let mut current = user
            .as_ref()
            .and_then(|user| user.settings.clone())
            .unwrap_or_else(default_user_settings);
        if user.is_none() && hold {
            current.insert("approved".into(), Value::Bool(false));
        }
        let bound = current
            .get("auth")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        if !subject.is_empty()
            && bound
                .get(via)
                .is_some_and(|bound| bound.as_str() != Some(subject))
        {
            return invalid(format!(
                "'{username}' is bound to another account of the provider."
            ));
        }
        let listed = listed_groups(provider_groups);
        let mut wanted = bound.clone();
        if !subject.is_empty() {
            wanted.insert(via.to_owned(), json!(subject));
        }
        let kept = kept_groups(&current);
        if user.is_some() && wanted == bound && listed == kept {
            return Ok(Ensured::Known);
        }
        current.insert("auth".into(), Value::Object(wanted));
        current.insert("provider_groups".into(), json!(listed));
        let key = user.as_ref().map(|user| user.public_key.clone());
        self.write_user_file(username, key.as_deref().unwrap_or_default(), &current)?;
        self.reload()?;
        if user.is_some() {
            return Ok(Ensured::Known);
        }
        log::info!("Created user '{username}' at its first sign-in through {via}.");
        let groups: Vec<Value> = provider_groups.iter().map(|group| json!(group)).collect();
        let held = self.held(username, Some(&groups));
        if held {
            log::info!("'{username}' is held until an administrator places the user in a group.");
        }
        Ok(Ensured::Created {
            held,
            groups: listed,
        })
    }

    /// Let a held user in, placed in `groups` beside those the record names.
    ///
    /// # Errors
    ///
    /// [`Refused::Invalid`] for a user or a group there is not.
    pub fn approve(&mut self, username: &str, groups: &[String]) -> Result<User, Refused> {
        let Some(user) = self.users.get(username).cloned() else {
            return invalid(format!("User '{username}' not found."));
        };
        let unknown: Vec<String> = groups
            .iter()
            .filter(|group| !self.groups.contains_key(group.as_str()))
            .map(|group| python_repr(group))
            .collect();
        if !unknown.is_empty() {
            return invalid(format!("No group named {}.", unknown.join(", ")));
        }
        let mut current = user.settings.clone().unwrap_or_default();
        let named = groups_named(&current);
        let mut placed = named.clone();
        placed.extend(
            groups
                .iter()
                .filter(|group| !named.contains(group))
                .cloned(),
        );
        current.insert("groups".into(), json!(placed));
        if current.get("approved") != Some(&Value::Bool(true)) || placed != named {
            current.insert("approved".into(), Value::Bool(true));
            self.write_user_file(username, &user.public_key, &current)?;
            self.reload()?;
        }
        self.users
            .get(username)
            .cloned()
            .ok_or_else(|| Refused::Invalid(format!("User '{username}' not found.")))
    }

    /// Keep the groups a provider names for a user between two sign-ins, which the application keys
    /// and the dashboard go by. Administrators of `keys/admins` have none.
    ///
    /// # Errors
    ///
    /// The user file cannot be written.
    pub fn note_provider_groups(
        &mut self,
        username: &str,
        provider_groups: &[String],
    ) -> io::Result<()> {
        let Some(user) = self.users.get(username).filter(|user| !user.is_admin) else {
            return Ok(());
        };
        let mut settings = user.settings.clone().unwrap_or_default();
        let listed = listed_groups(provider_groups);
        if kept_groups(&settings) == listed {
            return Ok(());
        }
        settings.insert("provider_groups".into(), json!(listed));
        let public_key = user.public_key.clone();
        self.write_user_file(username, &public_key, &settings)?;
        if let Some(user) = self.users.get_mut(username) {
            user.settings = Some(settings);
        }
        Ok(())
    }

    /// Record that a user is signed in on the web until `until`, as the application keys'
    /// dormancy rules read it: a fresh sign-in (`renew`), or one found where the last had ended,
    /// sets `at` to now; one that goes on moves `until` once it is within
    /// [`WEB_SIGN_IN_RENEW_SECONDS`] of ending. The built-in administrator and administrators of
    /// `keys/admins` have no record and are passed over.
    ///
    /// # Errors
    ///
    /// The user file cannot be written.
    pub fn note_web_sign_in(&mut self, username: &str, until: f64, renew: bool) -> io::Result<()> {
        let Some(user) = self.users.get(username).filter(|user| !user.is_admin) else {
            return Ok(());
        };
        if username == ADMIN {
            return Ok(());
        }
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0.0, |elapsed| elapsed.as_secs_f64());
        let stamp = user
            .settings
            .as_ref()
            .and_then(|settings| settings.get("web_sign_in"))
            .and_then(Value::as_object);
        let held_until = stamp.map_or(0.0, |stamp| stamp_number(stamp.get("until")));
        let at = if renew || stamp.is_none() || held_until <= now {
            now
        } else if until > held_until && held_until - now < WEB_SIGN_IN_RENEW_SECONDS {
            stamp.map_or(now, |stamp| stamp_number(stamp.get("at")))
        } else {
            return Ok(());
        };
        let mut settings = user.settings.clone().unwrap_or_default();
        settings.insert("web_sign_in".into(), json!({ "at": at, "until": until }));
        let public_key = user.public_key.clone();
        self.write_user_file(username, &public_key, &settings)?;
        if let Some(user) = self.users.get_mut(username) {
            user.settings = Some(settings);
        }
        Ok(())
    }

    /// Record that the identity provider ended a user's web sign-in, which puts keys that follow
    /// it to sleep.
    ///
    /// # Errors
    ///
    /// The user file cannot be written.
    pub fn end_web_sign_in(&mut self, username: &str) -> io::Result<()> {
        let Some(user) = self.users.get(username) else {
            return Ok(());
        };
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0.0, |elapsed| elapsed.as_secs_f64());
        let stamp = user
            .settings
            .as_ref()
            .and_then(|settings| settings.get("web_sign_in"))
            .and_then(Value::as_object)
            .cloned();
        let Some(stamp) = stamp.filter(|stamp| stamp_number(stamp.get("until")) > now) else {
            return Ok(());
        };
        let mut settings = user.settings.clone().unwrap_or_default();
        settings.insert(
            "web_sign_in".into(),
            json!({ "at": stamp.get("at").cloned().unwrap_or(Value::Null), "until": now }),
        );
        let public_key = user.public_key.clone();
        self.write_user_file(username, &public_key, &settings)?;
        if let Some(user) = self.users.get_mut(username) {
            user.settings = Some(settings);
        }
        Ok(())
    }

    /// Make or replace a group's file with the settings it sets, those left `None` out.
    ///
    /// # Errors
    ///
    /// [`Refused::Invalid`] for a name of [`RESERVED_GROUP_NAMES`].
    pub fn write_group(
        &mut self,
        name: &str,
        settings: &Map<String, Value>,
    ) -> Result<(), Refused> {
        if RESERVED_GROUP_NAMES.contains(&name) {
            return invalid(format!("'{name}' is not a group a file can hold."));
        }
        let set: Map<String, Value> = settings
            .iter()
            .filter(|(_, value)| !value.is_null())
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect();
        persistence::write_yaml(&self.groups_path.join(basename(name)), &Value::Object(set))?;
        log::info!("Wrote group file for '{name}'.");
        self.reload()?;
        Ok(())
    }

    /// Delete a group.
    ///
    /// # Errors
    ///
    /// [`Refused::Invalid`] for [`DEFAULT_GROUP`] or a group there is not.
    pub fn delete_group(&mut self, name: &str) -> Result<(), Refused> {
        if name == DEFAULT_GROUP {
            return invalid(format!("'{DEFAULT_GROUP}' is built in."));
        }
        if !self.groups.contains_key(name) {
            return invalid(format!("Group '{name}' not found."));
        }
        persistence::remove(&self.groups_path.join(name))?;
        self.reload()?;
        log::info!("Deleted group '{name}'.");
        Ok(())
    }
}

/// Text as Python's `repr` writes a `str`: in single quotes, or double where it holds a single
/// one and no double.
#[must_use]
pub fn python_repr(text: &str) -> String {
    let quote = if text.contains('\'') && !text.contains('"') {
        '"'
    } else {
        '\''
    };
    let mut written = String::from(quote);
    for ch in text.chars() {
        match ch {
            '\\' => written.push_str("\\\\"),
            '\n' => written.push_str("\\n"),
            '\r' => written.push_str("\\r"),
            '\t' => written.push_str("\\t"),
            ch if ch == quote => {
                written.push('\\');
                written.push(ch);
            }
            ch if u32::from(ch) < 0x20 || u32::from(ch) == 0x7f => {
                written.push_str(&format!("\\x{:02x}", u32::from(ch)));
            }
            ch => written.push(ch),
        }
    }
    written.push(quote);
    written
}

/// A stamp's time, as Python's `float(value or 0)` reads it.
fn stamp_number(value: Option<&Value>) -> f64 {
    value.and_then(Value::as_f64).unwrap_or(0.0)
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
