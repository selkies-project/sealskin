// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The server's settings, each read from `SEALSKIN_<NAME>` (the name upper-cased) over its default.
//!
//! The settings are declared once, in `SETTING_DEFINITIONS` of `server/app/settings.py`, which the
//! settings reference is rendered from; [`DEFINITIONS`] is the same table, and
//! `the_table_is_the_python_servers` fails on any setting the two disagree on, by name, type, or
//! default. A value is parsed as the Python server parses it: a flag is set by `true`, `1`, or
//! `yes` in any case and cleared by anything else, a number is an integer in Python's `int()`
//! syntax, and one that does not parse leaves the default with an error logged.
//!
//! Two defaults are paths into the source tree, the built UI and the template schema, which the
//! Python server resolves beside its package; [`Default::Here`] resolves them beside the executable
//! where a package put them there (`ui/`, `template_schema.yml`), else under the repository this
//! binary was built from.

use std::path::{Path, PathBuf};

/// A setting's type, as `SETTING_DEFINITIONS` names it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// `str`.
    Str,
    /// `int`.
    Int,
    /// `bool`.
    Bool,
}

/// A setting's default.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Default {
    /// Text.
    Str(&'static str),
    /// An integer.
    Int(i64),
    /// A flag.
    Bool(bool),
    /// A path of the repository this binary was built from, relative to its root, or its last
    /// component beside the executable where that exists.
    Here(&'static str),
}

/// One setting of the table.
#[derive(Clone, Copy, Debug)]
pub struct Definition {
    /// Its name: `SEALSKIN_` and the name upper-cased is its environment variable.
    pub name: &'static str,
    /// Its type.
    pub kind: Kind,
    /// Its value where the environment sets none.
    pub default: Default,
}

/// The root of the repository this binary was built from.
fn repository() -> &'static Path {
    Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../.."))
}

/// A [`Default::Here`] path: its last component in `packaged` where that exists, else under the
/// repository.
fn here(packaged: Option<&Path>, relative: &str) -> String {
    let name = relative.rsplit('/').next().unwrap_or(relative);
    packaged
        .map(|folder| folder.join(name))
        .filter(|beside| beside.exists())
        .unwrap_or_else(|| repository().join(relative))
        .to_string_lossy()
        .into_owned()
}

/// The folder of the running executable, where a package puts what [`Default::Here`] names.
fn packaged() -> Option<PathBuf> {
    Some(std::env::current_exe().ok()?.parent()?.to_path_buf())
}

/// The first code point of each run of ten decimal digits (Unicode 16.0's `Nd`), which Python's
/// `int()` reads as `0` to `9`.
const DIGIT_RUNS: [u32; 76] = [
    0x30, 0x660, 0x6F0, 0x7C0, 0x966, 0x9E6, 0xA66, 0xAE6, 0xB66, 0xBE6, 0xC66, 0xCE6, 0xD66,
    0xDE6, 0xE50, 0xED0, 0xF20, 0x1040, 0x1090, 0x17E0, 0x1810, 0x1946, 0x19D0, 0x1A80, 0x1A90,
    0x1B50, 0x1BB0, 0x1C40, 0x1C50, 0xA620, 0xA8D0, 0xA900, 0xA9D0, 0xA9F0, 0xAA50, 0xABF0, 0xFF10,
    0x104A0, 0x10D30, 0x10D40, 0x11066, 0x110F0, 0x11136, 0x111D0, 0x112F0, 0x11450, 0x114D0,
    0x11650, 0x116C0, 0x116D0, 0x116DA, 0x11730, 0x118E0, 0x11950, 0x11BF0, 0x11C50, 0x11D50,
    0x11DA0, 0x11F50, 0x16130, 0x16A60, 0x16AC0, 0x16B50, 0x16D70, 0x1CCF0, 0x1D7CE, 0x1D7D8,
    0x1D7E2, 0x1D7EC, 0x1D7F6, 0x1E140, 0x1E2F0, 0x1E4F0, 0x1E5F1, 0x1E950, 0x1FBF0,
];

/// Parse an integer as Python's `int()` does: surrounding whitespace, a sign, `_` between
/// digits, and the decimal digits of any script are allowed.
#[must_use]
pub fn parse_int(raw: &str) -> Option<i64> {
    let text = raw.trim();
    let (sign, digits) = match text.chars().next() {
        Some(sign @ ('-' | '+')) => (Some(sign), &text[1..]),
        _ => (None, text),
    };
    if digits.is_empty()
        || digits.starts_with('_')
        || digits.ends_with('_')
        || digits.contains("__")
    {
        return None;
    }
    let mut ascii: String = sign.into_iter().collect();
    for ch in digits.chars().filter(|ch| *ch != '_') {
        let code = u32::from(ch);
        let run = DIGIT_RUNS
            .iter()
            .rfind(|start| **start <= code)
            .filter(|start| code - **start < 10)?;
        ascii.push(char::from_digit(code - run, 10)?);
    }
    ascii.parse().ok()
}

/// Parse a flag as the Python server does: `true`, `1`, or `yes` in any case, and nothing else.
#[must_use]
pub fn parse_bool(raw: &str) -> bool {
    matches!(raw.to_lowercase().as_str(), "true" | "1" | "yes")
}

/// The Rust type a [`Kind`] is held in.
macro_rules! setting_type {
    (Str) => {
        String
    };
    (Here) => {
        String
    };
    (Int) => {
        i64
    };
    (Bool) => {
        bool
    };
}

/// The [`Kind`] a table entry declares.
macro_rules! setting_kind {
    (Str) => {
        Kind::Str
    };
    (Here) => {
        Kind::Str
    };
    (Int) => {
        Kind::Int
    };
    (Bool) => {
        Kind::Bool
    };
}

/// A setting's value from the environment, else its default.
macro_rules! setting_value {
    ($lookup:ident, $name:ident, Str, $default:expr) => {
        $lookup(stringify!($name)).unwrap_or_else(|| String::from($default))
    };
    ($lookup:ident, $name:ident, Here, $default:expr) => {
        $lookup(stringify!($name)).unwrap_or_else(|| here(packaged().as_deref(), $default))
    };
    ($lookup:ident, $name:ident, Int, $default:expr) => {
        match $lookup(stringify!($name)) {
            None => $default,
            Some(raw) => parse_int(&raw).unwrap_or_else(|| {
                crate::log_as!(
                    "root",
                    error,
                    "Could not parse setting '{}' with value '{raw}'. Using default. Error: invalid literal for int() with base 10: {}",
                    stringify!($name),
                    crate::users::python_repr(&raw)
                );
                $default
            }),
        }
    };
    ($lookup:ident, $name:ident, Bool, $default:expr) => {
        $lookup(stringify!($name)).map_or($default, |raw| parse_bool(&raw))
    };
}

/// The table: the [`Settings`] struct with a field per setting, and [`DEFINITIONS`].
macro_rules! settings_table {
    ($($name:ident: $kind:ident = $default:expr;)*) => {
        /// Every setting, as the environment and the defaults give them.
        #[derive(Clone, Debug)]
        pub struct Settings {
            $(
                #[doc = concat!("`SEALSKIN_", stringify!($name), "`.")]
                pub $name: setting_type!($kind),
            )*
        }

        /// Every setting of the table, in its order.
        pub const DEFINITIONS: &[Definition] = &[
            $(Definition { name: stringify!($name), kind: setting_kind!($kind), default: Default::$kind($default) },)*
        ];

        impl Settings {
            /// Read every setting through `lookup`, which gives the value of a setting's
            /// environment variable by the setting's name, or none.
            pub fn read(lookup: impl Fn(&str) -> Option<String>) -> Self {
                let lookup = |name: &str| lookup(name);
                Self { $($name: setting_value!(lookup, $name, $kind, $default),)* }
            }

            /// A setting's value by name, as JSON.
            #[must_use]
            pub fn value(&self, name: &str) -> Option<serde_json::Value> {
                match name {
                    $(stringify!($name) => Some(serde_json::Value::from(self.$name.clone())),)*
                    _ => None,
                }
            }

            /// Set a setting by name to a value of its type; false for one of another type.
            fn assign(&mut self, name: &str, value: serde_json::Value) -> bool {
                match name {
                    $(stringify!($name) => serde_json::from_value(value).map(|held| self.$name = held).is_ok(),)*
                    _ => false,
                }
            }
        }
    };
}

settings_table! {
    log_level: Str = "INFO";
    api_port: Int = 8000;
    session_port: Int = 8443;
    default_provider: Str = "auto";
    app_resource_path: Str = "https://raw.githubusercontent.com/linuxserver/sealskin-apps/refs/heads/master/apps.yml";
    installed_apps_path: Str = "/config/.config/sealskin/installed_apps.yml";
    app_stores_path: Str = "/config/.config/sealskin/app_stores.yml";
    app_templates_path: Str = "/config/.config/sealskin/app_templates";
    default_app_templates_path: Str = "app/default_templates";
    upload_dir: Str = "/storage/sealskin_uploads";
    session_cookie_name: Str = "sealskin_session_token";
    autostart_cache_path: Str = "/config/.config/sealskin/autostart_cache";
    app_store_cache_path: Str = "/config/.config/sealskin/app_stores_cache";
    browser_policies_path: Str = "/config/.config/sealskin/browser_policies.yml";
    browser_policy_files_path: Str = "/storage/sealskin_browser_policies";
    collaboration_profiles_path: Str = "/config/.config/sealskin/collaboration_profiles.yml";
    proot_catalogs_path: Str = "/config/.config/sealskin/proot_catalogs.yml";
    proot_apps_path: Str = "/storage/sealskin_proot_apps";
    proot_apps_remote: Str = "linuxserver/proot-apps";
    bakery_path: Str = "/config/.config/sealskin/bakery";
    bakery_build_idle_seconds: Int = 900;
    bakery_recipe_versions: Int = 10;
    kubernetes_session_overlay: Str = "";
    kubernetes_gpu_options: Str = "";
    vpn_profiles_path: Str = "/config/.config/sealskin/vpn_profiles.yml";
    vpn_image: Str = "ghcr.io/selkies-project/sealskin-vpn:latest";
    vpn_hub_subnet: Str = "10.231.0.0/16";
    vpn_local_cidrs: Str = "10.0.0.0/8,172.16.0.0/12,192.168.0.0/16";
    vpn_subnets: Str = "10.230.0.0/16";
    auto_update_apps: Bool = true;
    auto_update_interval_seconds: Int = 3600;
    image_mirrors: Str = "";
    registry_auth_path: Str = "/config/.docker/config.json";
    netrc_path: Str = "/config/.netrc";
    puid: Int = 1000;
    pgid: Int = 1000;
    keys_base_path: Str = "/config/.config/sealskin/keys";
    groups_base_path: Str = "/config/.config/sealskin/groups";
    storage_path: Str = "/storage";
    app_icons_path: Str = "/storage/sealskin_app_icons";
    branding_path: Str = "/config/.config/sealskin/branding";
    dashboards_path: Str = "/config/.config/sealskin/dashboards";
    widget_secrets_path: Str = "/config/.config/sealskin/widget_secrets";
    dashboard_link_schemes: Str = "mailto,tel,ssh,sftp,rdp,vnc";
    weather_url: Str = "https://api.open-meteo.com/v1/forecast";
    stocks_url: Str = "https://query1.finance.yahoo.com/v8/finance/chart/{symbol}";
    geocoding_url: Str = "https://geocoding-api.open-meteo.com/v1/search";
    home_templates_path: Str = "/storage/sealskin_home_templates";
    container_config_path: Str = "/config";
    server_private_key_path: Str = "/config/ssl/server_key.pem";
    proxy_key_path: Str = "/config/ssl/proxy_key.pem";
    proxy_cert_path: Str = "/config/ssl/proxy_cert.pem";
    public_storage_path: Str = "/storage/sealskin_public";
    public_shares_metadata_path: Str = "/config/.config/sealskin/public_shares.yml";
    share_cleanup_interval_seconds: Int = 600;
    sessions_db_path: Str = "/config/.config/sealskin/sessions.yml";
    caddyfile_path: Str = "/config/.config/sealskin/Caddyfile";
    ui_path: Here = "client/dist/ui";
    template_schema_path: Here = "server/app/template_schema.yml";
    crypto_session_ttl_seconds: Int = 86400;
    sso_keys_path: Str = "/config/.config/sealskin/sso_keys.yml";
    oidc_issuer: Str = "";
    oidc_client_id: Str = "";
    oidc_client_secret: Str = "";
    oidc_scopes: Str = "openid profile email";
    saml_metadata_url: Str = "";
    sso_username_claim: Str = "";
    sso_groups_claim: Str = "groups";
    saml_username_attribute: Str = "";
    saml_groups_attribute: Str = "";
    sso_admin_group: Str = "";
    sso_max_age_seconds: Int = 43200;
    store_url: Str = "file";
    store_access_key: Str = "";
    store_secret_key: Str = "";
    store_key: Str = "";
    store_poll_seconds: Int = 15;
    cluster_path: Str = "/config/.config/sealskin/cluster";
    node_state_path: Str = "/config/.config/sealskin/node";
    node_name: Str = "";
    node_roles: Str = "frontend,runtime";
    node_pool: Str = "default";
    node_address: Str = "";
    node_max_sessions: Int = 0;
    node_gpu_slots: Int = 0;
    node_gpus: Str = "";
    node_gpu_prefer: Str = "";
    peer_port: Int = 8444;
    peer_poll_seconds: Int = 10;
    join_url: Str = "";
    join_code: Str = "";
    legacy_auth: Bool = true;
    public_url: Str = "";
    session_domain: Str = "";
    session_isolation: Bool = true;
    web_client_path: Str = "/usr/share/selkies";
    trusted_proxies: Str = "";
    proxy_auth_user_header: Str = "";
    proxy_auth_groups_header: Str = "";
    proxy_auth_unchecked: Bool = false;
    proxy_auth_logout_url: Str = "";
    http_port: Int = 0;
    root_key: Str = "";
    root_key_path: Str = "/config/root_key";
    web_session_seconds: Int = 43200;
    root_sign_in: Bool = true;
    auto_sign_in: Str = "";
    sso_force_login: Bool = false;
    sso_create_users: Bool = true;
    sso_hold_new_users: Bool = true;
    usage_flush_seconds: Int = 300;
    files_sync: Str = "auto";
    shared_files_path: Str = "/storage/sealskin_shared_store";
    watch_config_files: Bool = true;
}

impl Settings {
    /// Read every setting from this process's environment.
    #[must_use]
    pub fn from_env() -> Self {
        Self::read(|name| {
            std::env::var_os(format!("SEALSKIN_{}", name.to_uppercase()))
                .map(|value| value.to_string_lossy().into_owned())
        })
    }

    /// These settings with the cluster's written ones laid over them, as `apply_overrides` lays
    /// them: only [`CLUSTER_SETTINGS`], each coerced to its type, one written empty or not at all
    /// left as it is here.
    #[must_use]
    pub fn overlaid(&self, written: &serde_json::Map<String, serde_json::Value>) -> Self {
        use serde_json::Value;
        let mut overlaid = self.clone();
        for name in CLUSTER_SETTINGS {
            let Some(value) = written.get(*name) else {
                continue;
            };
            if value.is_null() || value.as_str() == Some("") {
                continue;
            }
            let kind = DEFINITIONS
                .iter()
                .find(|definition| definition.name == *name)
                .map(|definition| definition.kind);
            let coerced = match kind {
                Some(Kind::Bool) => Value::Bool(match value {
                    Value::Bool(flag) => *flag,
                    other => matches!(
                        crate::yaml::python_str(other).to_lowercase().as_str(),
                        "true" | "1" | "yes"
                    ),
                }),
                Some(Kind::Int) => match value {
                    Value::Bool(flag) => Value::from(i64::from(*flag)),
                    Value::Number(number) => number
                        .as_i64()
                        .or_else(|| number.as_f64().map(|float| float.trunc() as i64))
                        .map_or(Value::Null, Value::from),
                    Value::String(text) => parse_int(text).map_or(Value::Null, Value::from),
                    _ => Value::Null,
                },
                _ => Value::String(crate::yaml::python_str(value)),
            };
            // A number that does not read keeps the value held here, as `int()` failing does.
            if !coerced.is_null() {
                overlaid.assign(name, coerced);
            }
        }
        overlaid
    }
}

/// The settings that are secrets: never shown back.
pub const SECRET_SETTINGS: &[&str] = &["oidc_client_secret"];

/// The settings an administrator may also write for the whole cluster, in `cluster/settings.yml`,
/// where they take precedence over each node's environment.
pub const CLUSTER_SETTINGS: &[&str] = &[
    "oidc_issuer",
    "oidc_client_id",
    "oidc_client_secret",
    "oidc_scopes",
    "saml_metadata_url",
    "saml_username_attribute",
    "saml_groups_attribute",
    "sso_username_claim",
    "sso_groups_claim",
    "sso_admin_group",
    "sso_max_age_seconds",
    "sso_force_login",
    "sso_create_users",
    "sso_hold_new_users",
    "proxy_auth_user_header",
    "proxy_auth_groups_header",
    "proxy_auth_logout_url",
    "web_session_seconds",
    "auto_sign_in",
    "files_sync",
    "legacy_auth",
    "kubernetes_session_overlay",
    "kubernetes_gpu_options",
];

/// The settings a running server reads: the environment's with the cluster's written ones laid
/// over them, swapped whole when the cluster's change. A swap keeps the settings it replaces,
/// which readers may hold, once per distinct set of cluster values: a set written again is the
/// one kept before, so the settings kept grow with what administrators wrote, not how often.
pub struct Live {
    environment: Settings,
    current: std::sync::RwLock<&'static Settings>,
    kept: std::sync::Mutex<Vec<&'static Settings>>,
}

impl Live {
    /// The environment's settings with the cluster's written ones over them.
    #[must_use]
    pub fn new(
        environment: Settings,
        written: &serde_json::Map<String, serde_json::Value>,
    ) -> Self {
        let current: &'static Settings = Box::leak(Box::new(environment.overlaid(written)));
        Self {
            environment,
            current: std::sync::RwLock::new(current),
            kept: std::sync::Mutex::new(vec![current]),
        }
    }

    /// Lay the cluster's written settings over the environment's anew.
    pub fn apply_overrides(&self, written: &serde_json::Map<String, serde_json::Value>) {
        let overlaid = self.environment.overlaid(written);
        let same = |settings: &Settings| {
            CLUSTER_SETTINGS
                .iter()
                .all(|name| overlaid.value(name) == settings.value(name))
        };
        let mut current = self
            .current
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if same(&current) {
            return;
        }
        let mut kept = self
            .kept
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *current = match kept.iter().find(|settings| same(settings)) {
            Some(settings) => *settings,
            None => {
                let settings: &'static Settings = Box::leak(Box::new(overlaid));
                kept.push(settings);
                settings
            }
        };
    }
}

impl std::ops::Deref for Live {
    type Target = Settings;

    fn deref(&self) -> &Settings {
        *self
            .current
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::process::Command;

    #[test]
    fn cluster_settings_written_again_reuse_the_settings_kept_for_them() {
        let live = Live::new(Settings::read(|_| None), &serde_json::Map::new());
        let session_hours = |hours: i64| {
            let mut written = serde_json::Map::new();
            written.insert(
                "web_session_seconds".into(),
                serde_json::json!(hours * 3600),
            );
            written
        };
        for _ in 0..50 {
            live.apply_overrides(&session_hours(1));
            live.apply_overrides(&session_hours(2));
            live.apply_overrides(&serde_json::Map::new());
        }
        assert_eq!(live.kept.lock().unwrap().len(), 3);
        live.apply_overrides(&session_hours(2));
        assert_eq!(live.web_session_seconds, 7200);
    }

    /// The Python server's table as `name type default` JSON, read by the Python of this machine.
    fn python_table() -> serde_json::Value {
        let script = "import json\nfrom app.settings import SETTING_DEFINITIONS as D\n\
            print(json.dumps([[d['name'], d['type'], d.get('default')] for d in D]))";
        let output = Command::new(
            std::env::var("SEALSKIN_TEST_PYTHON").unwrap_or_else(|_| "python3".into()),
        )
        .args([
            "-I",
            "-c",
            &format!("import sys; sys.path.insert(0, '.')\n{script}"),
        ])
        .current_dir(repository().join("server"))
        .output()
        .expect("python3 runs");
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        serde_json::from_slice(&output.stdout).expect("the table is JSON")
    }

    #[test]
    fn the_table_is_the_python_servers() {
        let python = python_table();
        let rows = python.as_array().expect("a list");
        let names: Vec<&str> = rows
            .iter()
            .map(|row| row[0].as_str().expect("a name"))
            .collect();
        let ours: Vec<&str> = DEFINITIONS
            .iter()
            .map(|definition| definition.name)
            .collect();
        assert_eq!(ours, names, "the settings, in order");
        for (row, definition) in rows.iter().zip(DEFINITIONS) {
            let kind = match definition.kind {
                Kind::Str => "str",
                Kind::Int => "int",
                Kind::Bool => "bool",
            };
            assert_eq!(row[1], kind, "the type of {}", definition.name);
            let default = match definition.default {
                Default::Str(text) => serde_json::Value::from(text),
                Default::Int(number) => serde_json::Value::from(number),
                Default::Bool(flag) => serde_json::Value::from(flag),
                // Beside the package in Python, under the repository here: the file is the same one.
                Default::Here(relative) => {
                    let python = row[2].as_str().expect("a path");
                    assert!(
                        python.ends_with(relative.rsplit('/').next().unwrap_or(relative)),
                        "{python}"
                    );
                    continue;
                }
            };
            assert_eq!(row[2], default, "the default of {}", definition.name);
        }
    }

    /// What the Python server's `AppSettings` takes from each environment of `environments`
    /// (setting name to raw value), and what its `apply_overrides` lays over a bare environment
    /// from each of `written`: the value of every setting each one names.
    fn python_reads(
        environments: &[Vec<(&str, &str)>],
        written: &[serde_json::Value],
    ) -> serde_json::Value {
        let script = "import json, logging, os, sys\nlogging.disable()\n\
            from app.settings import AppSettings\n\
            cases = json.load(sys.stdin)\nout = {'env': [], 'written': []}\n\
            for env in cases['env']:\n\
            \x20   for name, raw in env:\n\
            \x20       os.environ['SEALSKIN_' + name.upper()] = raw\n\
            \x20   taken = AppSettings()\n\
            \x20   out['env'].append({name: getattr(taken, name) for name, _ in env})\n\
            \x20   for name, _ in env:\n\
            \x20       del os.environ['SEALSKIN_' + name.upper()]\n\
            for values in cases['written']:\n\
            \x20   taken = AppSettings()\n\
            \x20   taken.apply_overrides(values)\n\
            \x20   out['written'].append({name: getattr(taken, name) for name in values})\n\
            print(json.dumps(out))";
        let mut child = Command::new(
            std::env::var("SEALSKIN_TEST_PYTHON").unwrap_or_else(|_| "python3".into()),
        )
        .args([
            "-I",
            "-c",
            &format!("import sys; sys.path.insert(0, '.')\n{script}"),
        ])
        .env_clear()
        .current_dir(repository().join("server"))
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("python3 runs");
        let cases = serde_json::json!({ "env": environments, "written": written });
        std::io::Write::write_all(
            &mut child.stdin.take().expect("stdin"),
            cases.to_string().as_bytes(),
        )
        .expect("the cases are written");
        let output = child.wait_with_output().expect("python3 ends");
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        serde_json::from_slice(&output.stdout).expect("JSON")
    }

    #[test]
    fn every_value_is_read_as_the_python_server_reads_it() {
        let numbers = [
            "42",
            " 42 ",
            "\t42\n",
            "+42",
            "-42",
            "0042",
            "1_000",
            "-0",
            "",
            " ",
            "0x10",
            "1.5",
            "ten",
            "1__0",
            "_1",
            "1_",
            "- 5",
            "+",
            "9223372036854775807",
            "-9223372036854775808",
            "\u{a0}7\u{3000}",
            "\u{663}\u{660}",
            "\u{ff18}0",
            "1_\u{966}",
            "\u{1c}7",
        ];
        let flags = [
            "true", "True", "TRUE", "1", "yes", "Yes", "YES", "on", "false", "0", "no", "",
            " true", "true ", "2", "y", "t", "\u{130}",
        ];
        let texts = ["", " x ", "a,b", "\u{e9}"];
        let mut environments: Vec<Vec<(&str, &str)>> = Vec::new();
        for raw in numbers {
            environments.push(vec![("api_port", raw), ("node_max_sessions", raw)]);
        }
        for raw in flags {
            environments.push(vec![("legacy_auth", raw), ("sso_force_login", raw)]);
        }
        for raw in texts {
            environments.push(vec![("node_name", raw), ("log_level", raw)]);
        }
        let written: Vec<serde_json::Value> = [
            serde_json::json!(5),
            serde_json::json!(-5),
            serde_json::json!(3.7),
            serde_json::json!(-3.7),
            serde_json::json!(true),
            serde_json::json!(false),
            serde_json::json!("5"),
            serde_json::json!(" 5 "),
            serde_json::json!("1_0"),
            serde_json::json!("x"),
            serde_json::json!("yes"),
            serde_json::json!("True"),
            serde_json::json!("1.0"),
            serde_json::json!(""),
            serde_json::json!(null),
            serde_json::json!(1.0),
            serde_json::json!(2),
            serde_json::json!(["a"]),
            serde_json::json!({"a": 1}),
        ]
        .into_iter()
        .map(|value| {
            serde_json::json!({
                "web_session_seconds": value,
                "sso_force_login": value,
                "sso_create_users": value,
                "oidc_scopes": value,
                "auto_sign_in": value,
            })
        })
        .collect();
        let python = python_reads(&environments, &written);
        for (environment, expected) in environments
            .iter()
            .zip(python["env"].as_array().expect("env"))
        {
            let settings = Settings::read(|name| {
                environment
                    .iter()
                    .find(|(set, _)| *set == name)
                    .map(|(_, raw)| (*raw).to_owned())
            });
            for (name, raw) in environment {
                assert_eq!(
                    settings.value(name).as_ref(),
                    expected.get(*name),
                    "{name}={raw:?}"
                );
            }
        }
        let bare = Settings::read(|_| None);
        for (values, expected) in written
            .iter()
            .zip(python["written"].as_array().expect("written"))
        {
            let overlaid = bare.overlaid(values.as_object().expect("a map"));
            for name in values.as_object().expect("a map").keys() {
                assert_eq!(
                    overlaid.value(name).as_ref(),
                    expected.get(name),
                    "{name} written as {values}"
                );
            }
        }
    }

    #[test]
    fn a_number_is_read_as_python_reads_one() {
        assert_eq!(parse_int(" 42 "), Some(42));
        assert_eq!(parse_int("+7"), Some(7));
        assert_eq!(parse_int("-3"), Some(-3));
        assert_eq!(parse_int("1_000"), Some(1000));
        for refused in ["", "-", "1__0", "_1", "1_", "0x10", "1.5", "ten"] {
            assert_eq!(parse_int(refused), None, "{refused}");
        }
    }

    #[test]
    fn a_flag_is_set_by_true_one_or_yes_alone() {
        for set in ["true", "TRUE", "1", "Yes"] {
            assert!(parse_bool(set), "{set}");
        }
        for cleared in ["", "on", "false", " true", "2"] {
            assert!(!parse_bool(cleared), "{cleared}");
        }
    }

    #[test]
    fn the_environment_sets_a_setting_over_its_default() {
        let environment: HashMap<&str, &str> = HashMap::from([
            ("api_port", "9000"),
            ("legacy_auth", "no"),
            ("node_name", "east"),
            ("peer_port", "x"),
        ]);
        let settings =
            Settings::read(|name| environment.get(name).map(|value| (*value).to_owned()));
        assert_eq!(settings.api_port, 9000);
        assert!(!settings.legacy_auth);
        assert_eq!(settings.node_name, "east");
        assert_eq!(
            settings.peer_port, 8444,
            "a number that does not parse leaves the default"
        );
        assert_eq!(settings.session_port, 8443);
        assert!(settings.ui_path.ends_with("client/dist/ui"));
    }

    #[test]
    fn a_packaged_ui_and_schema_beside_the_executable_are_taken_first() {
        let folder = tempfile::tempdir().expect("a folder");
        assert!(here(Some(folder.path()), "client/dist/ui").ends_with("client/dist/ui"));
        std::fs::create_dir(folder.path().join("ui")).expect("ui");
        std::fs::write(folder.path().join("template_schema.yml"), "{}").expect("schema");
        assert_eq!(
            Path::new(&here(Some(folder.path()), "client/dist/ui")),
            folder.path().join("ui")
        );
        assert_eq!(
            Path::new(&here(Some(folder.path()), "server/app/template_schema.yml")),
            folder.path().join("template_schema.yml")
        );
        assert!(
            here(None, "server/app/template_schema.yml")
                .ends_with("server/app/template_schema.yml")
        );
    }
}
