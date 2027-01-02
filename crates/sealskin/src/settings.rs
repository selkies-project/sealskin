// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The server's settings, each read from `SEALSKIN_<NAME>` (the name upper-cased) over its default.
//!
//! The settings are declared once, here, each with the doc comment the Settings Reference
//! (docs/content/settings.md) shows of it: `the_settings_reference_is_the_tables` fails where the
//! page and [`DEFINITIONS`] differ. The table is the Python server's `SETTING_DEFINITIONS`, which
//! the page was rendered from until then. A value is parsed as the Python server parsed it: a flag
//! is set by `true`, `1`, or `yes` in any case and cleared by anything else, a number is an integer
//! in Python's `int()` syntax, and one that does not parse leaves the default with an error logged.
//!
//! Two defaults are paths into the source tree, the built UI and the template schema:
//! [`Default::Here`] resolves them beside the executable where a package put them there (`ui/`,
//! `template_schema.yml`), else under the repository this binary was built from.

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
    /// What it does, the lines of its doc comment, as the Settings Reference shows it.
    pub help: &'static [&'static str],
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
    ($($(#[doc = $help:literal])* $name:ident: $kind:ident = $default:expr;)*) => {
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
            $(Definition {
                name: stringify!($name),
                kind: setting_kind!($kind),
                default: Default::$kind($default),
                help: &[$($help),*],
            },)*
        ];

        impl Settings {
            /// Read every setting through `lookup`, which gives the value of a setting's
            /// environment variable by the setting's name, or none.
            pub fn read(lookup: impl Fn(&str) -> Option<String>) -> Self {
                let lookup = |name: &str| lookup(name);
                let mut read = Self { $($name: setting_value!(lookup, $name, $kind, $default),)* };
                // Whoever names where sessions open has the names, and asks for them.
                if lookup("session_isolation").is_none() {
                    read.session_isolation =
                        !read.session_domain.trim().is_empty() || read.session_host().is_some();
                }
                read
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
    /// Logging level (e.g., DEBUG, INFO, WARNING).
    log_level: Str = "INFO";
    /// Port for the main API server.
    api_port: Int = 8000;
    /// Port for the session proxy server.
    session_port: Int = 8443;
    /// Backend that runs sessions: `docker`, `kubernetes`, or `auto`, which picks Kubernetes when
    /// the server runs in a Kubernetes pod and Docker otherwise.
    default_provider: Str = "auto";
    /// URL for the YAML file defining default available applications.
    app_resource_path: Str = "https://raw.githubusercontent.com/linuxserver/sealskin-apps/refs/heads/master/apps.yml";
    /// Path to the YAML file for installed application configurations.
    installed_apps_path: Str = "/config/.config/sealskin/installed_apps.yml";
    /// Path to the YAML file defining available app stores.
    app_stores_path: Str = "/config/.config/sealskin/app_stores.yml";
    /// Path to the directory for user-defined application templates.
    app_templates_path: Str = "/config/.config/sealskin/app_templates";
    /// Path to the directory for default application templates.
    default_app_templates_path: Str = "app/default_templates";
    /// Directory for temporary file uploads (one sub-directory per user).
    upload_dir: Str = "/storage/sealskin_uploads";
    /// Start of the name of a session's cookie; `_` and the session id follow.
    session_cookie_name: Str = "sealskin_session_token";
    /// Path to cache autostart scripts.
    autostart_cache_path: Str = "/config/.config/sealskin/autostart_cache";
    /// Path to cache app store YAML files.
    app_store_cache_path: Str = "/config/.config/sealskin/app_stores_cache";
    /// Path to the YAML file of the browser policies, shared by the nodes of a cluster.
    browser_policies_path: Str = "/config/.config/sealskin/browser_policies.yml";
    /// Directory this node writes the policy files of every browser policy in, one folder per
    /// policy, mounted read-only into the sessions of the applications assigned to it.
    browser_policy_files_path: Str = "/storage/sealskin_browser_policies";
    /// Path to the YAML file of the collaboration profiles, shared by the nodes of a cluster.
    collaboration_profiles_path: Str = "/config/.config/sealskin/collaboration_profiles.yml";
    /// Path to the YAML file of the PRoot Apps catalogs, shared by the nodes of a cluster.
    proot_catalogs_path: Str = "/config/.config/sealskin/proot_catalogs.yml";
    /// Directory this node keeps the content of every PRoot Apps catalog in, one folder per
    /// catalog, mounted read-only into the sessions of the users assigned to it.
    proot_apps_path: Str = "/storage/sealskin_proot_apps";
    /// The PRoot Apps remote the catalog editor opens with: the GitHub `owner/repo` of a proot-apps
    /// repository, whose apps are tags of `ghcr.io/<owner>/<repo>`, or the base URL under which
    /// `metadata/metadata.yml` is served and the registry its apps are tags of, separated by a
    /// space (`https://git.example/raw/it/proot-apps/main registry.example/it/proot-apps`).
    /// Catalogs name its apps by their short names, which sessions on a catalog resolve through
    /// `PA_DEFAULT_REPO`; the apps of any other remote are named by their image.
    proot_apps_remote: Str = "linuxserver/proot-apps";
    /// Directory of the Bakery's recipes (`library.yml`, and `recipes.yml` for older nodes) and the
    /// files they copy into images, shared by the nodes of a cluster.
    bakery_path: Str = "/config/.config/sealskin/bakery";
    /// Seconds a Bakery build may print nothing before the node gives it up.
    bakery_build_idle_seconds: Int = 900;
    /// Versions of each Bakery recipe kept, the last saved included; a recipe is reverted to any of
    /// them.
    bakery_recipe_versions: Int = 10;
    /// On Kubernetes, YAML of the pod overlay (`metadata` and `spec`) under every session pod, laid
    /// over the namespace's `<deployment>-session` PodTemplate: node placement, runtime and
    /// priority class, and the `app` container's resources and security context. The Kubernetes
    /// page lists the fields an overlay takes.
    kubernetes_session_overlay: Str = "";
    /// On Kubernetes, YAML list of the GPU options sessions may pick, each a `name`, the GPU's
    /// kernel `driver` (`nvidia`, `amdgpu`, `i915`, `xe`, ...), and a `template`, the pod overlay
    /// that gives the session that GPU; offered beside the PodTemplates labelled
    /// `sealskin.app/gpu`.
    kubernetes_gpu_options: Str = "";
    /// Path to the YAML file of the VPN profiles, shared by the nodes of a cluster.
    vpn_profiles_path: Str = "/config/.config/sealskin/vpn_profiles.yml";
    /// Image of the VPN gateway a node starts beside the sessions that chose a VPN profile, of the
    /// router of the sessions' own networks, and of the helper that points a session's default
    /// route at either.
    vpn_image: Str = "ghcr.io/selkies-project/sealskin-vpn:latest";
    /// On Kubernetes, the network a VPN hub and the sessions' spokes take their addresses from, the
    /// hub at `.1`; change it when it collides with a network the cluster reaches.
    vpn_hub_subnet: Str = "10.231.0.0/16";
    /// On Kubernetes, the networks a session pod and a VPN hub keep reaching directly beside the
    /// tunnel: the cluster's pod and Service ranges, and whatever else on the private ranges a
    /// session must reach without the VPN. Comma separated.
    vpn_local_cidrs: Str = "10.0.0.0/8,172.16.0.0/12,192.168.0.0/16";
    /// Address range the internal networks of the sessions on a VPN profile are carved from, one
    /// `/27` per session behind its gateway; change it when it collides with a network the host
    /// reaches.
    vpn_subnets: Str = "10.230.0.0/16";
    /// On Docker, address range to carve a network of its own from for each session, one `/27` per
    /// session, `10.232.0.0/16` for one: no two sessions share a network then, and each reaches the
    /// server's through the node's router, which runs the image of `vpn_image` and which the host
    /// routes the range to for the server network's containers. Take a range no network the host
    /// reaches uses. `none` runs every session on the server's network, not isolated from the
    /// others, and so do a server on the host, Podman, and an engine without macvlan.
    session_subnets: Str = "none";
    /// Once every `auto_update_interval_seconds`, pull the images of the applications that ask for
    /// it, refresh the app stores and autostart scripts, update the PRoot Apps catalogs that ask
    /// for it, and remove dangling images and unused web clients. Off, none of it happens by
    /// itself.
    auto_update_apps: Bool = true;
    /// How often to check for app image updates (in seconds).
    auto_update_interval_seconds: Int = 3600;
    /// Mirror per upstream registry every image is pulled through, as `upstream=mirror` pairs
    /// separated by commas: `lscr.io=registry.example/lscr,docker.io=registry.example/hub` pulls
    /// `lscr.io/linuxserver/firefox` as `registry.example/lscr/linuxserver/firefox`. Records keep
    /// the upstream name.
    image_mirrors: Str = "";
    /// Docker `config.json` whose `auths` sign this node in to registries: for session and gateway
    /// images, digest checks, and the packages of PRoot Apps catalogs. Read at every use. Leave
    /// `credsStore` and `credHelpers` out of it: the image has no credential helper. On Kubernetes
    /// the session template's pull secrets add to it.
    registry_auth_path: Str = "/config/.docker/config.json";
    /// netrc file whose machines sign this node in to the hosts of app stores, autostart scripts,
    /// logos, and the metadata and icons of PRoot Apps catalogs, with basic authentication. Read at
    /// every use.
    netrc_path: Str = "/config/.netrc";
    /// User ID sessions run as. Set it to the container's `PUID` where that is not 1000; the server
    /// does not take it from there.
    puid: Int = 1000;
    /// Group ID sessions run as. Set it to the container's `PGID` where that is not 1000; the server
    /// does not take it from there.
    pgid: Int = 1000;
    /// Base directory for admin and user public keys.
    keys_base_path: Str = "/config/.config/sealskin/keys";
    /// Base directory for group definition files.
    groups_base_path: Str = "/config/.config/sealskin/groups";
    /// Base directory for user home directories.
    storage_path: Str = "/storage";
    /// Directory for storing custom-uploaded application icons.
    app_icons_path: Str = "/storage/sealskin_app_icons";
    /// Directory of the brand the web app wears: `branding.yml` and the logo and wallpaper an
    /// administrator uploads. Shared by every node of a cluster.
    branding_path: Str = "/config/.config/sealskin/branding";
    /// Directory of the dashboards an administrator lays out (`boards.yml`) and the widget library
    /// they draw on (`widgets.yml`). Shared by every node of a cluster.
    dashboards_path: Str = "/config/.config/sealskin/dashboards";
    /// Directory of the credentials dashboard widgets use, one file per secret: a widget that says
    /// `{{secret.NAME}}` is given the content of the file `NAME`, or of the environment variable
    /// `SEALSKIN_WIDGET_SECRET_NAME`. Each node keeps its own; the shared store holds none.
    widget_secrets_path: Str = "/config/.config/sealskin/widget_secrets";
    /// Comma-separated URL schemes a dashboard link may have besides `http` and `https`, each
    /// handed to the application the user's device opens it with. `javascript`, `data`, `file`, and
    /// the other schemes a browser runs inside the page are refused whatever is listed.
    dashboard_link_schemes: Str = "mailto,tel,ssh,sftp,rdp,vnc";
    /// Forecast endpoint of the Open-Meteo API the weather widget reads, for a deployment that
    /// hosts its own.
    weather_url: Str = "https://api.open-meteo.com/v1/forecast";
    /// Chart endpoint the stocks widget reads, `{symbol}` standing for the ticker; it answers in
    /// the shape of Yahoo Finance's chart API.
    stocks_url: Str = "https://query1.finance.yahoo.com/v8/finance/chart/{symbol}";
    /// Search endpoint of the Open-Meteo geocoding API the weather widget's form looks places up
    /// with.
    geocoding_url: Str = "https://geocoding-api.open-meteo.com/v1/search";
    /// Base directory for meta-app home directory templates.
    home_templates_path: Str = "/storage/sealskin_home_templates";
    /// Mount point for home directories inside the container.
    container_config_path: Str = "/config";
    /// Path to the server private key PEM file.
    server_private_key_path: Str = "/config/ssl/server_key.pem";
    /// Path to the proxy SSL private key file.
    proxy_key_path: Str = "/config/ssl/proxy_key.pem";
    /// Path to the proxy SSL certificate file.
    proxy_cert_path: Str = "/config/ssl/proxy_cert.pem";
    /// Directory for storing publicly shared files.
    public_storage_path: Str = "/storage/sealskin_public";
    /// Path to the YAML file for public share metadata.
    public_shares_metadata_path: Str = "/config/.config/sealskin/public_shares.yml";
    /// How often to run the cleanup job for expired shares (in seconds).
    share_cleanup_interval_seconds: Int = 600;
    /// Path to the YAML file for session persistence.
    sessions_db_path: Str = "/config/.config/sealskin/sessions.yml";
    /// Path to the generated Caddyfile for the proxy.
    caddyfile_path: Str = "/config/.config/sealskin/Caddyfile";
    /// Directory holding the built web UI served under /ui.
    ui_path: Here = "client/dist/ui";
    /// YAML file describing the environment variables editable in app templates.
    template_schema_path: Here = "crates/sealskin/assets/template_schema.yml";
    /// Idle lifetime of an E2EE session key before it is discarded.
    crypto_session_ttl_seconds: Int = 86400;
    /// Path to the YAML file of this node's web sign-ins, through an identity provider or with the
    /// root key.
    sso_keys_path: Str = "/config/.config/sealskin/sso_keys.yml";
    /// Issuer URL of an OpenID Connect provider the web app offers sign-in with; empty offers none.
    oidc_issuer: Str = "";
    /// Client ID of SealSkin at the OpenID Connect provider.
    oidc_client_id: Str = "";
    /// Client secret of SealSkin at the OpenID Connect provider; empty for a public client.
    oidc_client_secret: Str = "";
    /// Scopes requested from the OpenID Connect provider.
    oidc_scopes: Str = "openid profile email";
    /// Ask the OpenID Connect provider for consent at every sign-in, without which some providers
    /// (VoidAuth) ignore the `offline_access` scope and give no refresh token.
    oidc_consent: Bool = false;
    /// Metadata URL of a SAML identity provider the web app offers sign-in with; empty offers none.
    saml_metadata_url: Str = "";
    /// Claim (OpenID Connect) or attribute (SAML, by its `Name` or `FriendlyName`) naming the
    /// SealSkin user; empty takes `preferred_username`, or the SAML attribute `username`, else the
    /// SAML NameID.
    sso_username_claim: Str = "";
    /// Claim or attribute listing the user's groups at the identity provider.
    sso_groups_claim: Str = "groups";
    /// SAML attribute naming the SealSkin user, by its `Name` or `FriendlyName`, where OpenID
    /// Connect is set up beside SAML and names its claim otherwise; empty takes
    /// `sso_username_claim`.
    saml_username_attribute: Str = "";
    /// SAML attribute listing the user's groups; empty takes `sso_groups_claim`.
    saml_groups_attribute: Str = "";
    /// Identity provider group whose members sign in as administrators; empty makes none.
    sso_admin_group: Str = "";
    /// Longest an identity provider sign-in lasts; one the provider ends sooner ends then.
    sso_max_age_seconds: Int = 43200;
    /// Where the objects the nodes of a cluster share are kept: `file` for this server's own files,
    /// or `s3://<bucket>/<prefix>?endpoint=<url>&region=<region>` for a bucket of an S3-compatible
    /// service.
    store_url: Str = "file";
    /// Access key id for an S3 store.
    store_access_key: Str = "";
    /// Secret access key for an S3 store.
    store_secret_key: Str = "";
    /// Secret every node of a cluster holds, under which the users' shared files are encrypted on
    /// their way to a remote store, each user under a key of their own. Any long random string, the
    /// same on every node; empty sends the files as they are.
    store_key: Str = "";
    /// How often a node looks for objects another node changed in a remote store.
    store_poll_seconds: Int = 15;
    /// Directory of the cluster's shared records (nodes, pools, sign-in settings, home locations).
    cluster_path: Str = "/config/.config/sealskin/cluster";
    /// Directory of this node's own state: its peer certificates and keys, its join record, the
    /// audit log, the web clients taken out of images, and the state of its copies and builds.
    node_state_path: Str = "/config/.config/sealskin/node";
    /// Name of this node, which is its identity in the cluster: its records are kept under it, and
    /// a node started again with an empty configuration directory but the same name and storage is
    /// the same node. Empty takes the container's name in Docker, else the host name.
    node_name: Str = "";
    /// Comma-separated roles of this node: `frontend` signs users in and proxies their sessions,
    /// `runtime` runs sessions.
    node_roles: Str = "frontend,runtime";
    /// Pool this node joins when it first registers; an administrator can move it later.
    node_pool: Str = "default";
    /// `host:port` other nodes reach this node's peer listener on; empty takes the host of
    /// `HOST_URL` and `peer_port`.
    node_address: Str = "";
    /// Most sessions this node runs at once; 0 sets no limit.
    node_max_sessions: Int = 0;
    /// Most GPU sessions this node runs at once; 0 sets no limit.
    node_gpu_slots: Int = 0;
    /// Comma-separated GPUs this node offers sessions, by device (`/dev/dri/renderD129`, or on
    /// Kubernetes the option's name); empty offers every GPU it finds.
    node_gpus: Str = "";
    /// Kind of GPU, `nvidia` or `dri3`, that a session asking for any GPU of this node gets while
    /// one is free; empty takes the GPU with the fewest sessions of either kind.
    node_gpu_prefer: Str = "";
    /// Port of the listener other nodes of the cluster reach this one on.
    peer_port: Int = 8444;
    /// How often a node asks every other node for its sessions and load.
    peer_poll_seconds: Int = 10;
    /// `host:port` of the peer listener of a node of the cluster to join; with `join_code`, the
    /// node asks to join at start and keeps the cluster's records on that node.
    join_url: Str = "";
    /// Join code an administrator of the cluster issued for this node.
    join_code: Str = "";
    /// Accept the key-file clients (browser extension and mobile app configuration files) and their
    /// encrypted API; they reach this node alone, never the rest of a cluster. Off, the dashboard
    /// makes sign-in-only users and no administrators. Also written for the whole cluster under
    /// Sign In.
    legacy_auth: Bool = true;
    /// URL browsers reach the web app on, `https://sealskin.example.com`; empty takes `HOST_URL`
    /// and the session port. Set it behind a reverse proxy.
    public_url: Str = "";
    /// Domain whose every subdomain reaches this node, `apps.example.com`: with
    /// `session_isolation`, a session of a signed-in web user opens on `<session id>.<domain>`,
    /// apart from the web app. Needs wildcard DNS and a certificate for `*.<domain>`; empty takes
    /// the host of `public_url`.
    session_domain: Str = "";
    /// One host name that reaches this node besides the web app's, `sessions.example.com`: with
    /// `session_isolation`, a session of a signed-in web user opens at `/<session id>/` on it
    /// instead of on a name of its own, so one more DNS record and an ordinary certificate do in
    /// place of the wildcards. Sessions stay apart from the web app and its sign-in, but share
    /// this name's browser storage with each other, so this node serves the application's web
    /// client itself, as with isolation off. Takes the place of `session_domain`.
    session_host: Str = "";
    /// Serve each session of a signed-in web user on an origin of its own, `<session
    /// id>.<session_domain>`, apart from the web app and the other sessions, which needs wildcard
    /// DNS and a certificate for every such name, or on the one name of `session_host`, which
    /// does not; a session that cannot reach its name does not open.
    /// Off serves sessions at `/<session id>/` on the web app's origin, where this node serves the
    /// application's web client itself and the container answers its API alone: the script of that
    /// client, which the image's publisher wrote, then runs with the viewer's sign-in to the web
    /// app. Where this is not set at all, a `session_domain` or a `session_host` turns it on.
    session_isolation: Bool = false;
    /// Directory of an application image holding the Selkies web client, one dashboard per
    /// subdirectory as the linuxserver images keep them, which this node exports once per image and
    /// serves to browsers in place of the container's own copy.
    web_client_path: Str = "/usr/share/selkies";
    /// Comma-separated addresses or networks of the reverse proxies in front of this node, whose
    /// forwarded client address and sign-in headers are believed.
    trusted_proxies: Str = "";
    /// Header a trusted proxy names the signed-in user in, `Remote-User`; empty takes no sign-in
    /// from a proxy.
    proxy_auth_user_header: Str = "";
    /// Header a trusted proxy lists the user's groups in, `Remote-Groups`, separated by commas or
    /// by `|`; empty takes no groups from a proxy. Name only a header the proxy sets.
    proxy_auth_groups_header: Str = "";
    /// Believe the proxy's sign-in header although this node cannot check, by reaching its own
    /// `public_url` or a trusted proxy's address, that the proxy removes the header a visitor
    /// sends. Leave it off wherever the check can run.
    proxy_auth_unchecked: Bool = false;
    /// URL the web app opens to sign out a user a proxy signed in, as the proxy's or its identity
    /// provider's logout page; empty leaves signing out to the proxy.
    proxy_auth_logout_url: Str = "";
    /// Port of a plain HTTP listener for a reverse proxy that terminates TLS, serving what the
    /// session port does; 0 opens none. It answers the addresses in `trusted_proxies` alone, and
    /// only requests they say arrived over HTTPS.
    http_port: Int = 0;
    /// Application key the built-in administrator `admin` signs in to the web app with, kept as
    /// their key named `environment`; empty generates one at first start and writes it to
    /// `root_key_path`.
    root_key: Str = "";
    /// File the generated root application key is written to, for the administrator to copy and
    /// delete.
    root_key_path: Str = "/config/root_key";
    /// Longest a reverse proxy's sign-in lasts unused; a sign-in with the root key lasts until it
    /// is signed out.
    web_session_seconds: Int = 43200;
    /// Accept the root key, the built-in administrator's, on this node's web sign-in. Turn it off
    /// once administrators sign in through an identity provider; a node restarted with it on takes
    /// the key again.
    root_sign_in: Bool = true;
    /// Identity provider, `oidc` or `saml`, the web app sends a signed-out browser to at once
    /// instead of showing its sign-in page; `#root` on the web app's address shows the page anyway.
    auto_sign_in: Str = "";
    /// Make the identity provider ask for credentials at every sign-in instead of reusing its
    /// session.
    sso_force_login: Bool = false;
    /// Create a user at the first sign-in an identity provider or a proxy vouches for.
    sso_create_users: Bool = true;
    /// Hold a user a sign-in creates, who may do nothing here, until an administrator places them
    /// in a group or approves them; a user the provider puts in a group is never held. Off, new
    /// users are let in at once; those already held stay held until approved.
    sso_hold_new_users: Bool = true;
    /// How often a node adds the session time it ran to the cluster's usage records.
    usage_flush_seconds: Int = 300;
    /// Keep every user's shared files in the object store so each node a session starts on has
    /// them: `on`, `off`, or `auto`, which syncs once the cluster has a second node.
    files_sync: Str = "auto";
    /// Directory a `file` store keeps the users' shared files in.
    shared_files_path: Str = "/storage/sealskin_shared_store";
    /// Reload YAML configuration files automatically when they change on disk.
    watch_config_files: Bool = true;
}

impl Settings {
    /// The name `session_host` gives sessions, in lower case: none where it is unset, is no host
    /// name, or is the web app's own, which would put sessions back beside its sign-in.
    #[must_use]
    pub fn session_host(&self) -> Option<String> {
        let host = self.session_host.trim().to_ascii_lowercase();
        let labels = host.split('.').all(|label| {
            !label.is_empty()
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        });
        let public = crate::server::public_url(self).to_ascii_lowercase();
        let web_app = public.split_once("://").map_or(&*public, |(_, rest)| rest);
        let web_app = web_app.split(['/', ':']).next().unwrap_or_default();
        (labels && host != web_app).then_some(host)
    }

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

    #[test]
    fn what_needs_more_than_the_server_is_off_until_it_is_asked_for() {
        let read = |set: &[(&str, &str)]| {
            Settings::read(|name| {
                set.iter()
                    .find(|(known, _)| *known == name)
                    .map(|(_, value)| (*value).to_owned())
            })
        };
        let plain = read(&[("public_url", "https://sealskin.example.com")]);
        assert_eq!(
            crate::provider::networks::pool_of(&plain.session_subnets),
            ""
        );
        assert!(!plain.session_isolation);
        let domain = ("session_domain", "apps.example.com");
        let host = ("session_host", "sessions.example.com");
        assert!(read(&[domain]).session_isolation);
        assert!(read(&[host]).session_isolation);
        assert!(!read(&[domain, ("session_isolation", "false")]).session_isolation);
        assert!(read(&[("session_isolation", "true")]).session_isolation);
        assert!(!read(&[("session_domain", " ")]).session_isolation);
    }

    #[test]
    fn the_name_sessions_share_is_a_host_name_apart_from_the_web_apps() {
        let host = |host: &str| {
            Settings::read(|name| match name {
                "session_host" => Some(host.to_owned()),
                "public_url" => Some("https://SealSkin.example.com:8443/".to_owned()),
                _ => None,
            })
            .session_host()
        };
        assert_eq!(
            host(" Sessions.example.com "),
            Some("sessions.example.com".to_owned())
        );
        for refused in [
            "",
            "sealskin.example.com",
            "*.example.com",
            "sessions.example.com:8443",
            "https://sessions.example.com",
            "sessions..example.com",
            "a b",
            "x)|.*",
        ] {
            assert_eq!(host(refused), None, "{refused:?}");
        }
    }

    /// The Settings Reference page's opening, above the table.
    const REFERENCE_HEAD: &str = "---
title: Settings Reference
description: Every environment variable the SealSkin server reads, with its default.
full: true
---

<!-- Generated from crates/sealskin/src/settings.rs by its test the_settings_reference_is_the_tables (npm run generate:settings in docs/). Do not edit by hand. -->

Every setting is read once at start-up from an environment variable named
`SEALSKIN_<NAME>`. Booleans accept `true`, `1`, or `yes` (anything else is
false); an unparsable integer falls back to the default with an error in the
log. When the server runs in the
[linuxserver/sealskin](https://github.com/linuxserver/docker-sealskin)
container the defaults already point at the `/config` and `/storage` volumes,
so most installations set none of these.

A few variables have no prefix. `HOST_URL` is the address clients reach the
server on, with a port where it is not the published one
(`sealskin.example.com:443`): it goes into `/config/admin.json` at the first
start, and stands in wherever `SEALSKIN_PUBLIC_URL` or `SEALSKIN_NODE_ADDRESS`
is empty. `TZ` is the time zone of sessions whose client names none.
`HTTP_PROXY`, `HTTPS_PROXY`, `ALL_PROXY`, `NO_PROXY`, `SSL_CERT_FILE`, and
`SSL_CERT_DIR` hold for what the server fetches
([Registries and proxies](registries.md#proxies-and-private-certificate-authorities)).
`DOCKER_CONFIG` names another folder for the `config.json` whose credentials a
[Bakery](administration.md#bakery) build is given. See
[Configuration](configuration.md) for the files these paths refer to.

| Variable | Type | Default | Description |
| --- | --- | --- | --- |
";

    /// The Settings Reference (docs/content/settings.md) as the table renders it.
    fn settings_reference() -> String {
        let mut page = String::from(REFERENCE_HEAD);
        for definition in DEFINITIONS {
            let kind = match definition.kind {
                Kind::Str => "str",
                Kind::Int => "int",
                Kind::Bool => "bool",
            };
            let default = match definition.default {
                Default::Here(relative) => {
                    let name = relative.rsplit('/').next().unwrap_or(relative);
                    format!("`{name}` beside the executable, else `<repo>/{relative}`")
                }
                Default::Str("") => "_(empty)_".to_owned(),
                Default::Str(text) => format!("`{text}`"),
                Default::Int(number) => format!("`{number}`"),
                Default::Bool(flag) => format!("`{flag}`"),
            };
            let help: Vec<&str> = definition.help.iter().map(|line| line.trim()).collect();
            page.push_str(&format!(
                "| `SEALSKIN_{}` | `{kind}` | {default} | {} |\n",
                definition.name.to_uppercase(),
                help.join(" ").replace('|', "\\|")
            ));
        }
        page
    }

    /// docs/content/settings.md is the table's; `SEALSKIN_WRITE_SETTINGS_REFERENCE=1` writes it.
    #[test]
    fn the_settings_reference_is_the_tables() {
        let path = repository().join("docs/content/settings.md");
        let page = settings_reference();
        if std::env::var_os("SEALSKIN_WRITE_SETTINGS_REFERENCE").is_some() {
            std::fs::write(&path, &page).expect("written");
        }
        assert!(
            std::fs::read_to_string(&path).unwrap_or_default() == page,
            "docs/content/settings.md is out of date: run this test with \
             SEALSKIN_WRITE_SETTINGS_REFERENCE=1"
        );
    }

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

    /// What the Python server's `AppSettings` took from each environment of `environments`
    /// (setting name to raw value), and what its `apply_overrides` laid over a bare environment
    /// from each of `written`: the value of every setting each one names, as recorded from it
    /// with these cases.
    fn python_reads(
        environments: &[Vec<(&str, &str)>],
        written: &[serde_json::Value],
    ) -> serde_json::Value {
        let recorded: serde_json::Value =
            serde_json::from_str(include_str!("../tests/fixtures/settings/reads.json"))
                .expect("JSON");
        let cases = serde_json::json!({ "env": environments, "written": written });
        assert_eq!(
            recorded["cases"], cases,
            "the cases the answers were recorded for"
        );
        recorded["answers"].clone()
    }

    #[test]
    fn every_value_is_read_as_the_python_server_read_it() {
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
            Path::new(&here(
                Some(folder.path()),
                "crates/sealskin/assets/template_schema.yml"
            )),
            folder.path().join("template_schema.yml")
        );
        assert!(
            here(None, "crates/sealskin/assets/template_schema.yml")
                .ends_with("crates/sealskin/assets/template_schema.yml")
        );
    }
}
