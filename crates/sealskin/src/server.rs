// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! What the server holds while it runs, and its start, as the Python server's `main` and the
//! start of its API's lifespan make them.
//!
//! A start reads the server's key (and ends where there is none, so a broken volume mount is
//! noticed), makes the directories the server keeps its state in, writes the Caddyfile from
//! `assets/Caddyfile.tpl` with a proxy secret made anew, starts `caddy run` in a process group
//! of its own, reads the users and the recorded sessions, writes the key file of the built-in
//! administrator where no administrator has one (`admin.json`, three levels above the keys
//! directory), and makes the root key where there is none. The server listens for the API on
//! `api_port` once all of that is done.
//!
//! This node runs no sessions yet: there is no provider, cluster, or peer listener behind it, so
//! it answers as a node of its own whose backend offers no VPN and whose sessions are the ones it
//! recorded.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};

use serde_json::{Map, Value, json};

use crate::application_keys::{self, Keys};
use crate::branding::Brand;
use crate::catalog::Catalog;
use crate::config_store::Templates;
use crate::e2ee::{Handshakes, Sessions};
use crate::keys::ServerKey;
use crate::persistence;
use crate::settings::Settings;
use crate::sso::SignIns;
use crate::storage_usage::StorageUsage;
use crate::users::{self, Directory};

/// The Caddyfile template the Python server writes its Caddyfile from.
pub(crate) const CADDYFILE_TEMPLATE: &str = include_str!("../assets/Caddyfile.tpl");

/// The plain HTTP listener of `http_port`, for a reverse proxy that terminates TLS; the Python
/// server's `HTTP_SITE`.
const HTTP_SITE: &str = r#"http://:{port} {
        @stranger not remote_ip {networks}
        handle @stranger {
                respond "This port serves the reverse proxies in SEALSKIN_TRUSTED_PROXIES alone, and {remote_host} is not one." 403
        }
        @clear {
                header X-Forwarded-Proto http
                header X-Forwarded-Proto ws
        }
        handle @clear {
                redir {public}{uri} 308
        }
        @secure {
                header X-Forwarded-Proto https
                header X-Forwarded-Proto wss
        }
        handle @secure {
                import entrance
        }
        handle {
                respond "The reverse proxy must send X-Forwarded-Proto: https with what it received over HTTPS." 403
        }
}
"#;

/// What the entrance answers on the name of `session_host`: the sessions and their rooms, whose
/// pages load the UI's assets, and the probe the shells send before opening a session there. The
/// web app's API, and with it the sign-in, is not on that name.
const SESSION_HOST_ROUTES: &str = r#"@session_host_other {
                header_regexp Host (?i)^{host}(:[0-9]+)?$
                not path_regexp ^/(?:(?:ws/)?room/)?[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}(/.*)?$
                not path /ui/*
        }
        handle @session_host_other {
                handle /sealskin-origin {
                        respond "sealskin"
                }
                handle {
                        respond 404
                }
        }
"#;

/// The routes of the name sessions share, where `session_host` gives one.
pub(crate) fn session_host_routes(host: Option<&str>) -> String {
    host.map_or_else(String::new, |host| {
        SESSION_HOST_ROUTES.replace("{host}", &host.replace('.', "\\."))
    })
}

/// A GPU sessions may request, as the provider offers it.
#[derive(Clone, Debug, serde::Serialize)]
pub struct Gpu {
    /// Its render node.
    pub device: String,
    /// Its kernel driver.
    pub driver: String,
    /// Its model, where the node names it.
    pub model: Option<String>,
    /// The number NVIDIA's runtime gives it: its place among all of the node's NVIDIA GPUs, those
    /// the node keeps from sessions too.
    pub index: Option<usize>,
    /// What a launch takes of a GPU offered on Kubernetes (its option, PodTemplate, or resource
    /// and node selector), as the provider offers it.
    #[serde(skip)]
    pub offered: Option<Map<String, Value>>,
}

impl Gpu {
    /// The kind of GPU a session asks for by `auto:<kind>`: `nvidia` for NVIDIA's driver, `dri3`
    /// for any other.
    #[must_use]
    pub fn kind(&self) -> &'static str {
        if self.driver == "nvidia" {
            "nvidia"
        } else {
            "dri3"
        }
    }
}

/// Everything the server holds while it runs.
pub struct App {
    /// The settings, the cluster's written ones laid over the environment's.
    pub settings: crate::settings::Live,
    /// The server's RSA key.
    pub key: ServerKey,
    /// The version 2 handshakes waiting for their exchange.
    pub handshakes: Handshakes,
    /// The crypto sessions.
    pub crypto: Sessions,
    /// The users and groups.
    pub users: RwLock<Directory>,
    /// The application keys.
    pub keys: Mutex<Keys>,
    /// The secret the proxy marks the requests it passes on with.
    pub proxy_secret: String,
    /// This node's id.
    pub node_id: String,
    /// This node's name.
    pub node_name: String,
    /// The sessions recorded, by id.
    pub sessions: RwLock<Map<String, Value>>,
    /// The GPUs this node offers, which a Kubernetes provider reads again as they change.
    pub gpus: RwLock<Vec<Gpu>>,
    /// Why GPUs of this node are kept from sessions; empty where none are.
    pub gpu_note: RwLock<String>,
    /// The client of the namespace sessions run in, on Kubernetes.
    pub kube: std::sync::OnceLock<crate::kubernetes::Kube>,
    /// The CPU's model, from `/proc/cpuinfo`.
    pub cpu_model: Option<String>,
    /// The version of this tree.
    pub version: &'static str,
    /// What each user's storage holds.
    pub storage_usage: Arc<StorageUsage>,
    /// The web sign-ins.
    pub sign_ins: Mutex<SignIns>,
    /// The brand the web app wears.
    pub brand: RwLock<Brand>,
    /// The application templates.
    pub templates: RwLock<Templates>,
    /// The app stores, their catalogs, and the installed applications.
    pub catalog: tokio::sync::RwLock<Catalog>,
    /// The collaboration profiles.
    pub collaboration_profiles: crate::collaboration_profiles::Profiles,
    /// The browser policies.
    pub browser_policies: crate::browser_policies::Policies,
    /// The PRoot Apps catalogs.
    pub proot: crate::prootapps::Proot,
    /// The dashboards and the widget library.
    pub dashboards: crate::dashboards::Dashboards,
    /// Launches, uploads, deletions, and public shares.
    pub running: crate::running::Running,
    /// The VPN profiles.
    pub vpn: crate::vpn::Profiles,
    /// What this node holds of its VPN gateways besides its sessions' records.
    pub gateways: crate::vpn::gateways::Gateways,
    /// What this node bakes: its builds and what it read of the images.
    pub bakes: crate::bakery::builds::Bakes,
    /// The Bakery's recipes.
    pub bakery: crate::bakery::Recipes,
    /// The identity providers' flows and what they published.
    pub sso_flows: crate::sso::provider::Flows,
    /// The cluster as this node knows it.
    pub cluster: crate::cluster::Cluster,
    /// This node's files as the cluster's shared store.
    pub files: crate::store::FileStore,
    /// The usage records allowances are spent from, and this node's own time.
    pub usage: crate::quota::Usage,
    /// What this node knows of the reverse proxy whose header signs users in.
    pub proxy_check: crate::api::proxy_auth::Check,
    /// The collaboration rooms with a socket open.
    pub rooms: crate::collaboration::Rooms,
}

impl std::fmt::Debug for App {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("App")
            .field("node_id", &self.node_id)
            .finish_non_exhaustive()
    }
}

/// The version of the server, the one `VERSION` file of the repository.
pub const VERSION: &str = include_str!("../../../VERSION");

/// Why the server could not start.
#[derive(Debug)]
pub struct StartError(pub String);

impl std::fmt::Display for StartError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for StartError {}

fn failed(what: &str) -> impl Fn(std::io::Error) -> StartError + '_ {
    move |error| StartError(format!("{what}: {error}"))
}

/// A node's id: its name lowered, anything but letters, digits, `_`, and `-` as `-`, at most 63.
#[must_use]
pub fn node_id_for(name: &str) -> String {
    let mut cleaned = String::new();
    let mut in_run = false;
    for ch in name.trim().to_lowercase().chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' || ch == '-' {
            cleaned.push(ch);
            in_run = false;
        } else if !in_run {
            // A run of other characters is one `-`, as `re.sub` with `+` makes it.
            cleaned.push('-');
            in_run = true;
        }
    }
    let cleaned: String = cleaned.trim_matches('-').chars().take(63).collect();
    if cleaned.is_empty() {
        "node".into()
    } else {
        cleaned
    }
}

/// `HOST_URL` split into the address clients use and the port it names, if any, as Python's
/// `urlsplit` reads a port: after a bracketed IPv6 address or a name, digits up to 65535, none for
/// a bare IPv6 address.
#[must_use]
pub fn external_address() -> (String, Option<u16>) {
    split_host_url(&std::env::var("HOST_URL").unwrap_or_else(|_| "HOST_URL".into()))
}

fn split_host_url(host_url: &str) -> (String, Option<u16>) {
    let after_host = host_url.rfind(']').map_or(0, |end| end + 1);
    let port = match host_url[after_host..].split_once(':') {
        Some((_, port)) if host_url.starts_with('[') || !host_url[..after_host].contains(':') => {
            port
        }
        _ => return (host_url.to_owned(), None),
    };
    if host_url[after_host..].matches(':').count() != 1
        || port.is_empty()
        || !port.bytes().all(|byte| byte.is_ascii_digit())
    {
        return (host_url.to_owned(), None);
    }
    match port.parse::<u16>() {
        Ok(port) if port > 0 => (
            host_url[..host_url.rfind(':').unwrap_or(host_url.len())].to_owned(),
            Some(port),
        ),
        _ => (host_url.to_owned(), None),
    }
}

/// The host's ports the server's container publishes its API and session ports on, as
/// `inspect_self` found them; none outside a container or without a mapping.
static DISCOVERED_PORTS: std::sync::Mutex<(Option<i64>, Option<i64>)> =
    std::sync::Mutex::new((None, None));

/// The admin key file this start wrote, to be written again once the published ports are known.
static ADMIN_KEY_FILE: std::sync::Mutex<Option<(PathBuf, serde_json::Value)>> =
    std::sync::Mutex::new(None);

/// The API and session ports clients reach this node on, as the Python server's
/// `set_external_ports` records them: `HOST_URL`'s port for both, else the ports the container
/// publishes, else the settings'.
#[must_use]
pub fn external_ports(settings: &Settings) -> (i64, i64) {
    if let (_, Some(port)) = external_address() {
        return (i64::from(port), i64::from(port));
    }
    let (api, session) = *DISCOVERED_PORTS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    (
        api.unwrap_or(settings.api_port),
        session.unwrap_or(settings.session_port),
    )
}

/// Record the ports the server's container publishes, and write this start's admin key file
/// again with them.
pub fn set_discovered_ports(settings: &Settings, api: Option<i64>, session: Option<i64>) {
    *DISCOVERED_PORTS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = (api, session);
    let written = ADMIN_KEY_FILE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    let Some((path, mut config)) = written else {
        return;
    };
    let (api_port, session_port) = external_ports(settings);
    if config["api_port"] == api_port && config["session_port"] == session_port {
        return;
    }
    config["api_port"] = api_port.into();
    config["session_port"] = session_port.into();
    match serde_json::to_string_pretty(&config) {
        Ok(text) => {
            if let Err(error) = persistence::write_bytes(&path, text.as_bytes()) {
                crate::log_as!(
                    "app.user_manager",
                    error,
                    "Failed to write admin config: {error}"
                );
            }
        }
        Err(error) => crate::log_as!(
            "app.user_manager",
            error,
            "Failed to write admin config: {error}"
        ),
    }
}

/// File of `node_state_path` naming the Caddy this server started, by its PID and start time.
const CADDY_RECORD: &str = "caddy.pid";

/// When a process started, in the kernel's ticks since boot, which with its PID names it alone;
/// none where it is gone.
fn process_start(pid: u32) -> Option<u64> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // The command's name, in parentheses, may hold spaces and parentheses of its own.
    let (_, fields) = stat.rsplit_once(')')?;
    fields.split_whitespace().nth(19)?.parse().ok()
}

/// Keep the PID and start time of the Caddy just started for the next start to find.
fn record_caddy(record: &Path, pid: u32) {
    let Some(started) = process_start(pid) else {
        return;
    };
    let written = record
        .parent()
        .map_or(Ok(()), std::fs::create_dir_all)
        .and_then(|()| std::fs::write(record, format!("{pid} {started}\n")));
    if let Err(error) = written {
        log::warn!("Could not write {}: {error}", record.display());
    }
}

/// Kill the Caddy a killed server left running: it shares the ports with the next one and marks
/// its requests with a secret the new server refuses. A PID that is another process's by now has
/// another start time and is let be.
fn end_left_caddy(record: &Path) {
    let Ok(text) = std::fs::read_to_string(record) else {
        return;
    };
    let mut fields = text.split_whitespace();
    let (Some(pid), Some(started)) = (
        fields.next().and_then(|pid| pid.parse::<u32>().ok()),
        fields
            .next()
            .and_then(|started| started.parse::<u64>().ok()),
    ) else {
        return;
    };
    if process_start(pid) != Some(started) {
        return;
    }
    let Some(group) = i32::try_from(pid).ok().filter(|pid| *pid > 1) else {
        return;
    };
    log::warn!("Ending the Caddy an earlier start of this server left (PID: {pid}).");
    if let Err(error) = nix::sys::signal::killpg(
        nix::unistd::Pid::from_raw(group),
        nix::sys::signal::Signal::SIGKILL,
    ) {
        log::error!("Could not end it, and requests it takes will be refused: {error}");
    }
}

/// The URL browsers reach this node's web app on.
#[must_use]
pub fn public_url(settings: &Settings) -> String {
    if !settings.public_url.is_empty() {
        return settings.public_url.trim_end_matches('/').to_owned();
    }
    let (host, _) = external_address();
    let (_, port) = external_ports(settings);
    if port == 443 {
        format!("https://{host}")
    } else {
        format!("https://{host}:{port}")
    }
}

fn trusted_networks(settings: &Settings) -> Vec<&str> {
    settings
        .trusted_proxies
        .split(',')
        .map(str::trim)
        .filter(|network| !network.is_empty())
        .collect()
}

/// The Caddyfile, from the template and this node's settings.
#[must_use]
pub fn caddyfile(settings: &Settings, proxy_secret: &str, pq_tls: &str) -> String {
    let networks = trusted_networks(settings).join(" ");
    let mut options = Vec::new();
    if !networks.is_empty() {
        // Strict: the address is the last one a trusted proxy did not add, never one the visitor wrote.
        options.push(format!("trusted_proxies static {networks}"));
        options.push("trusted_proxies_strict".to_owned());
    }
    // HTTP/3's `Alt-Svc` names Caddy's own port, which behind a reverse proxy or a remapped port is
    // another service's.
    let own_port =
        networks.is_empty() && public_port(&public_url(settings)) == settings.session_port;
    if !own_port {
        options.push("protocols h1 h2".to_owned());
    }
    let trusted = if options.is_empty() {
        String::new()
    } else {
        let lines: String = options
            .iter()
            .map(|line| format!("                {line}\n"))
            .collect();
        format!("        servers {{\n{lines}        }}")
    };
    let http_site = if settings.http_port != 0 && !networks.is_empty() {
        HTTP_SITE
            .replace("{port}", &settings.http_port.to_string())
            .replace("{networks}", &networks)
            .replace("{public}", &public_url(settings))
    } else {
        if settings.http_port != 0 {
            crate::log_as!(
                "app.main",
                error,
                "SEALSKIN_HTTP_PORT is set but SEALSKIN_TRUSTED_PROXIES names no reverse proxy: the HTTP listener stays closed."
            );
        }
        String::new()
    };
    let session_host = settings.session_host();
    if session_host.is_none() && !settings.session_host.trim().is_empty() {
        crate::log_as!(
            "app.main",
            error,
            "SEALSKIN_SESSION_HOST is no host name, or is the web app's own: sessions do not open on it."
        );
    }
    let state = Path::new(&settings.node_state_path);
    let path = |name: &str| state.join(name).to_string_lossy().into_owned();
    let mut text = CADDYFILE_TEMPLATE.to_owned();
    for (placeholder, value) in [
        ("{{API_PORT}}", settings.api_port.to_string()),
        ("{{SESSION_PORT}}", settings.session_port.to_string()),
        ("{{PEER_PORT}}", settings.peer_port.to_string()),
        ("{{PROXY_CERT_PATH}}", settings.proxy_cert_path.clone()),
        ("{{PROXY_KEY_PATH}}", settings.proxy_key_path.clone()),
        ("{{PEER_PQ_TLS}}", pq_tls.to_owned()),
        ("{{PEER_CERT_PATH}}", path("peer_cert.pem")),
        ("{{PEER_KEY_PATH}}", path("peer_key.pem")),
        ("{{PEER_TRUST_PATH}}", path("peer_trust.pem")),
        ("{{PROXY_SECRET}}", proxy_secret.to_owned()),
        ("{{TRUSTED_PROXIES}}", trusted),
        ("{{HTTP_SITE}}", http_site),
        (
            "{{SESSION_HOST_ROUTES}}",
            session_host_routes(session_host.as_deref()),
        ),
    ] {
        text = text.replace(placeholder, &value);
    }
    text
}

/// The port of a URL, 443 where it names none.
fn public_port(url: &str) -> i64 {
    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
    let authority = rest.split('/').next().unwrap_or_default();
    authority
        .rsplit_once(':')
        .and_then(|(_, port)| port.parse().ok())
        .unwrap_or(443)
}

/// The render nodes under `/sys/class/drm` this node offers: those `node_gpus` names, where it
/// names any.
fn scan_gpus(node_gpus: &str) -> Vec<Gpu> {
    offered_gpus(render_nodes(), node_gpus)
}

/// The GPUs of `found` that `node_gpus` names, all of them where it names none.
fn offered_gpus(found: Vec<Gpu>, node_gpus: &str) -> Vec<Gpu> {
    let named: Vec<&str> = node_gpus
        .split(',')
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .collect();
    found
        .into_iter()
        .filter(|gpu| named.is_empty() || named.contains(&gpu.device.as_str()))
        .collect()
}

/// The render nodes under `/sys/class/drm`, in their order.
#[must_use]
pub fn render_nodes() -> Vec<Gpu> {
    let root = Path::new("/sys/class/drm");
    let Ok(entries) = std::fs::read_dir(root) else {
        crate::log_as!(
            "app.docker_utils",
            info,
            "No DRM devices found. No GPUs will be available."
        );
        return Vec::new();
    };
    let mut devices: Vec<(u32, String)> = entries
        .filter_map(Result::ok)
        .filter_map(|entry| entry.file_name().into_string().ok())
        .filter_map(|name| {
            name.strip_prefix("renderD")
                .and_then(|number| number.parse().ok())
                .map(|number| (number, name.clone()))
        })
        .collect();
    devices.sort();
    let found = devices
        .into_iter()
        .filter_map(|(_, name)| {
            let driver = std::fs::canonicalize(root.join(&name).join("device/driver")).ok()?;
            let driver = driver.file_name()?.to_string_lossy().into_owned();
            let model = gpu_model(
                &root.join(&name).join("device"),
                &driver,
                Path::new(NVIDIA_GPUS_DIR),
                &PCI_IDS_PATHS.map(Path::new),
            );
            Some(Gpu {
                device: format!("/dev/dri/{name}"),
                driver,
                model,
                index: None,
                offered: None,
            })
        })
        .collect();
    numbered(found)
}

/// NVIDIA's GPUs of `found` with their index, in the order they are found.
fn numbered(mut found: Vec<Gpu>) -> Vec<Gpu> {
    let nvidia = found.iter_mut().filter(|gpu| gpu.driver == "nvidia");
    for (index, gpu) in nvidia.enumerate() {
        gpu.index = Some(index);
    }
    found
}

/// Why a node with NVIDIA GPUs offers none of them.
const NO_NVIDIA: &str = "NVIDIA GPUs are not offered to sessions: Docker has neither the `nvidia` runtime nor a CDI device for them (Docker lists those from 28.2 on). Install the NVIDIA Container Toolkit, register it with Docker, and start Docker and this server again.";

/// What the NVIDIA driver's kernel module says of its version; none in the tests, which may run on a
/// host that has one.
const NVIDIA_VERSION: &str = if cfg!(test) {
    ""
} else {
    "/proc/driver/nvidia/version"
};

/// The oldest NVIDIA driver sessions are made for.
const NVIDIA_OLDEST: u32 = 580;

/// What to say of a node's NVIDIA driver, by what its kernel module says of itself, where it is
/// older than [`NVIDIA_OLDEST`].
fn old_nvidia(module: &str) -> Option<String> {
    let line = module
        .lines()
        .find(|line| line.starts_with("NVRM version:"))?;
    let version = line.split_whitespace().find(|word| {
        word.contains('.') && word.starts_with(|first: char| first.is_ascii_digit())
    })?;
    let major: u32 = version.split('.').next()?.parse().ok()?;
    (major < NVIDIA_OLDEST).then(|| {
        format!(
            "This node's NVIDIA driver is {version}, and sessions need {NVIDIA_OLDEST} or newer: they are offered its GPUs, but may render or encode in software."
        )
    })
}

/// The `nvidia-drm` kernel module's `modeset` parameter, which root alone reads; none in the tests.
const NVIDIA_MODESET: &str = if cfg!(test) {
    ""
} else {
    "/sys/module/nvidia_drm/parameters/modeset"
};

/// What to say of a node whose NVIDIA driver runs without modesetting.
const NO_MODESET: &str = "This node's NVIDIA driver was started without `nvidia-drm.modeset=1`: sessions are offered its GPUs and encode on them, but render in software. Set that kernel parameter and restart the host.";

/// Whether the NVIDIA driver runs without modesetting, by its parameter at `path`: the server's
/// own user cannot read it in the server's container, `own`, where a command runs as root. No where
/// neither tells.
async fn without_modeset(client: &crate::docker::Client, own: &str, path: &str) -> bool {
    match std::fs::read_to_string(path) {
        Ok(modeset) => modeset.trim() == "N",
        Err(error) if own.is_empty() || error.kind() == std::io::ErrorKind::NotFound => false,
        Err(_) => crate::provider::run_in(client, own, &["grep", "-qx", "N", path])
            .await
            .unwrap_or(false),
    }
}

/// Where distributions keep the PCI ID database that names a GPU by its vendor and device numbers.
const PCI_IDS_PATHS: [&str; 3] = [
    "/usr/share/hwdata/pci.ids",
    "/usr/share/misc/pci.ids",
    "/usr/share/pci.ids",
];
/// The NVIDIA driver's directory of its GPUs, one per PCI address, each naming its model.
const NVIDIA_GPUS_DIR: &str = "/proc/driver/nvidia/gpus";

/// The model of the GPU behind a DRM device's sysfs directory, as `gpu_model` names it: the
/// NVIDIA driver's own name, else the vendor and model the PCI ID database gives its numbers;
/// none where nothing on the node names it.
fn gpu_model(device_dir: &Path, driver: &str, nvidia: &Path, pci_ids: &[&Path]) -> Option<String> {
    if driver == "nvidia" {
        let model = std::fs::canonicalize(device_dir)
            .ok()
            .and_then(|real| {
                std::fs::read_to_string(nvidia.join(real.file_name()?).join("information")).ok()
            })
            .and_then(|information| {
                information.lines().find_map(|line| {
                    line.strip_prefix("Model:")
                        .map(|model| model.trim().to_owned())
                })
            })
            .unwrap_or_default();
        if !model.is_empty() {
            return Some(if model.to_uppercase().starts_with("NVIDIA") {
                model
            } else {
                format!("NVIDIA {model}")
            });
        }
    }
    let number = |name: &str| {
        std::fs::read_to_string(device_dir.join(name)).map(|number| {
            let number = number.trim().to_lowercase();
            number
                .strip_prefix("0x")
                .map_or_else(|| number.clone(), str::to_owned)
        })
    };
    let (vendor, device) = (number("vendor").ok()?, number("device").ok()?);
    let path = pci_ids.iter().find(|path| path.is_file())?;
    pci_name(
        &String::from_utf8_lossy(&std::fs::read(path).ok()?),
        &vendor,
        &device,
    )
}

/// The vendor and model the PCI ID database gives a device, such as `Intel HD Graphics 630`: the
/// product name a bracket holds beside a chip's codename, the short name of a common vendor.
fn pci_name(ids: &str, vendor: &str, device: &str) -> Option<String> {
    let mut vendor_name: Option<String> = None;
    for line in ids.split_inclusive('\n') {
        // Comments sit inside a vendor's block as well as between blocks.
        if line.starts_with('#') || line.trim().is_empty() {
            continue;
        }
        let Some(name) = &vendor_name else {
            if line.get(..4).is_some_and(|id| id.to_lowercase() == vendor)
                && line.get(4..6) == Some("  ")
            {
                vendor_name = Some(match vendor {
                    "8086" => "Intel".to_owned(),
                    "1002" => "AMD".to_owned(),
                    "10de" => "NVIDIA".to_owned(),
                    _ => line.get(6..).unwrap_or_default().trim().to_owned(),
                });
            }
            continue;
        };
        if !line.starts_with('\t') {
            break;
        }
        if line.get(1..5).is_some_and(|id| id.to_lowercase() == device)
            && line.get(5..7) == Some("  ")
        {
            let model = line.get(7..).unwrap_or_default().trim();
            let product = model
                .split_once('[')
                .and_then(|(_, rest)| rest.split_once(']'))
                .map(|(product, _)| product)
                .filter(|product| !product.is_empty());
            return Some(format!("{name} {}", product.unwrap_or(model)));
        }
    }
    None
}

fn cpu_model() -> Option<String> {
    let info = std::fs::read_to_string("/proc/cpuinfo")
        .inspect_err(|error| {
            crate::log_as!(
                "app.docker_utils",
                warn,
                "Could not read CPU model from /proc/cpuinfo: {error}"
            );
        })
        .ok()?;
    let model = info
        .lines()
        .find(|line| line.contains("model name"))
        .and_then(|line| line.split_once(':'))
        .map(|(_, model)| model.trim().to_owned())?;
    crate::log_as!("app.docker_utils", info, "Detected CPU Model: {model}");
    Some(model)
}

/// Whether an executable file of `name` is on the `PATH`, as `shutil.which` finds one.
fn on_path(name: &str) -> bool {
    use std::os::unix::ffi::OsStrExt as _;
    let path = std::env::var_os("PATH").unwrap_or_else(|| "/bin:/usr/bin".into());
    path.as_bytes().split(|byte| *byte == b':').any(|folder| {
        let folder = if folder.is_empty() { b"." } else { folder };
        let candidate = Path::new(std::ffi::OsStr::from_bytes(folder)).join(name);
        candidate.is_file()
            && nix::unistd::access(&candidate, nix::unistd::AccessFlags::X_OK).is_ok()
    })
}

/// Make a directory and its parents, the last with `mode`.
fn make_directory(path: &Path, mode: u32) -> std::io::Result<()> {
    use std::os::unix::fs::DirBuilderExt as _;
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(mode)
        .create(path)
}

/// Write the key file of the built-in administrator where no administrator has one and key-file
/// clients are taken: a key pair made now, its public half under `keys/admins/admin`, and the
/// private half in `admin.json` for the operator to import into a client and then delete.
fn write_admin_key_file(settings: &Settings, server_public_pem: &str) -> Result<(), StartError> {
    let keys = Path::new(&settings.keys_base_path);
    let admins = keys.join("admins");
    if !settings.legacy_auth || !persistence::list_names(&admins).is_empty() {
        return Ok(());
    }
    crate::log_as!(
        "app.user_manager",
        warn,
        "No administrator has a key file. Writing one for '{}'.",
        users::ADMIN
    );
    let (private, public) = crate::keys::generate(aws_lc_rs::rsa::KeySize::Rsa4096)
        .map_err(|error| StartError(error.to_string()))?;
    persistence::write_bytes(&admins.join(users::ADMIN), public.as_bytes())
        .map_err(failed("the administrator's key"))?;
    let path = normalize(&keys.join("../../../admin.json"));
    let (address, _) = external_address();
    let (api_port, session_port) = external_ports(settings);
    let config = json!({
        "server_endpoint": address,
        "api_port": api_port,
        "session_port": session_port,
        "username": users::ADMIN,
        "private_key": private,
        "server_public_key": server_public_pem,
        "e2ee": crate::e2ee::VERSION,
    });
    let text =
        serde_json::to_string_pretty(&config).map_err(|error| StartError(error.to_string()))?;
    match persistence::write_bytes(&path, text.as_bytes()) {
        Ok(()) => {
            crate::log_as!(
                "app.user_manager",
                info,
                "Generated default admin config at {}",
                path.display()
            );
            *ADMIN_KEY_FILE
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = Some((path, config));
        }
        Err(error) => crate::log_as!(
            "app.user_manager",
            error,
            "Failed to write admin config: {error}"
        ),
    }
    Ok(())
}

/// A path with its `.` and `..` resolved by name, as Python's `abspath` resolves them.
fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            std::path::Component::ParentDir => {
                out.pop();
            }
            std::path::Component::CurDir => {}
            other => out.push(other),
        }
    }
    out
}

/// The name of the server's own container in Docker, as the start found it.
static CONTAINER_NAME: std::sync::OnceLock<String> = std::sync::OnceLock::new();

/// Name this node after its container where `node_name` names it nothing: a container's host
/// name is its short id, new each time it is made again, while its name stays. Called once,
/// before the server's state is read.
pub fn set_container_name(name: String) {
    let _ = CONTAINER_NAME.set(name);
}

/// This node's name: `node_name`, else its container's, else the host's.
fn node_name_of(settings: &Settings) -> String {
    let host = || {
        let host = std::fs::read_to_string("/proc/sys/kernel/hostname").unwrap_or_default();
        host.trim().to_owned()
    };
    node_name_from(
        &settings.node_name,
        CONTAINER_NAME.get().map_or("", String::as_str),
        host,
    )
}

fn node_name_from(node_name: &str, container: &str, host: impl FnOnce() -> String) -> String {
    if !node_name.is_empty() {
        node_name.to_owned()
    } else if !container.is_empty() {
        container.to_owned()
    } else {
        host()
    }
}

impl App {
    /// Settle where the shared records are kept, before anything is read, as the Python server's
    /// lifespan does first: on the node this one joined with a code, joining it now where
    /// `join_url` names one, or in the bucket `store_url` names, which is proven to honor
    /// conditional writes; nothing for this node's own files.
    ///
    /// # Errors
    ///
    /// A join refused or not proven, a `store_url` that names no usable store, or a bucket that
    /// takes a write its condition should have refused.
    pub fn open_store(settings: &Settings) -> Result<(), StartError> {
        let joined = Path::new(&settings.node_state_path).join("join.yml");
        let joining = !settings.join_url.is_empty() && !settings.join_code.is_empty();
        let bucket = !settings.store_url.is_empty() && settings.store_url != "file";
        if !joined.exists() && !joining && !bucket {
            return Ok(());
        }
        make_directory(Path::new(&settings.node_state_path), 0o700)
            .map_err(failed(&settings.node_state_path))?;
        let key = ServerKey::load(Path::new(&settings.server_private_key_path))
            .map_err(|error| StartError(error.to_string()))?;
        let node_name = node_name_of(settings);
        let node_id = node_id_for(&node_name);
        let certificates =
            crate::cluster::certificates::Certificates::init(Path::new(&settings.node_state_path));
        let remote = crate::cluster::join::store_for(
            settings,
            (&node_id, &node_name),
            &key.public_pem(),
            &certificates,
        )
        .map_err(StartError)?;
        let Some(remote) = remote else {
            return Ok(());
        };
        crate::store::install(Some(remote));
        match crate::store::verify() {
            Ok(()) => {}
            Err(crate::store::Failed::Unavailable(reason)) => {
                log::error!("{reason} Its conditional writes are checked when it answers.");
            }
            Err(other) => return Err(StartError(other.to_string())),
        }
        if settings.store_key.is_empty() {
            log::warn!(
                "SEALSKIN_STORE_KEY is not set: the users' shared files go to the store as they are."
            );
        }
        Ok(())
    }

    /// Start the server's state: everything but the listener and the proxy.
    ///
    /// # Errors
    ///
    /// The server's key is missing or unreadable, or a record cannot be read or written.
    pub fn start(settings: Settings) -> Result<Arc<Self>, StartError> {
        let key =
            ServerKey::load(Path::new(&settings.server_private_key_path)).map_err(|error| {
                StartError(format!(
                    "Key file not found or unreadable: {} ({error}). Exiting.",
                    settings.server_private_key_path
                ))
            })?;
        let storage = Path::new(&settings.storage_path);
        for (path, mode) in [
            (PathBuf::from(&settings.upload_dir), 0o700),
            (PathBuf::from(&settings.app_icons_path), 0o700),
            (PathBuf::from(&settings.autostart_cache_path), 0o700),
            (PathBuf::from(&settings.app_store_cache_path), 0o700),
            (storage.to_path_buf(), 0o755),
            (PathBuf::from(&settings.home_templates_path), 0o700),
            (storage.join("sealskin_ephemeral"), 0o700),
            (PathBuf::from(&settings.public_storage_path), 0o700),
            (PathBuf::from(&settings.node_state_path), 0o700),
            (PathBuf::from(&settings.cluster_path), 0o700),
        ] {
            make_directory(&path, mode).map_err(failed(&path.to_string_lossy()))?;
        }
        let node_name = node_name_of(&settings);
        let node_id = node_id_for(&node_name);
        let cluster = crate::cluster::Cluster::new(node_id.clone(), &settings);
        log::info!(
            "Node {node_id} ('{node_name}'), roles: {}. Shared records: {}.",
            crate::cluster::roles(&settings).join(", "),
            crate::store::describe()["kind"].as_str().unwrap_or("file")
        );
        crate::api::warn_if_cert_expiring(&settings.proxy_cert_path);
        let keys_base = Path::new(&settings.keys_base_path);
        for directory in [
            keys_base.join("admins"),
            keys_base.join("users"),
            PathBuf::from(&settings.groups_base_path),
        ] {
            make_directory(&directory, 0o755).map_err(failed(&directory.to_string_lossy()))?;
        }
        write_admin_key_file(&settings, &key.public_pem())?;
        let written = crate::cluster::settings_overrides(
            Path::new(&settings.cluster_path),
            &settings.store_key,
        )
        .map_err(failed("the cluster's settings"))?;
        let directory = Directory::load(
            keys_base,
            Path::new(&settings.groups_base_path),
            &settings.overlaid(&written).sso_admin_group,
        )
        .map_err(failed("the users"))?;
        let mut keys = Keys::new(Path::new(&settings.cluster_path), &settings.node_state_path);
        match keys.ensure_root_key(&settings.root_key, Path::new(&settings.root_key_path)) {
            Err(error) if crate::store::is_unavailable(&error.to_string()) => log::error!(
                "{error} Starting on this node's copy of the shared records; nothing can be changed until it answers."
            ),
            other => other.map_err(failed("the root key"))?,
        }
        let sessions_path = Path::new(&settings.sessions_db_path);
        let sessions = if sessions_path.exists() {
            match persistence::read_yaml(sessions_path) {
                Ok(loaded) => {
                    crate::log_as!(
                        "app.config_store",
                        info,
                        "Loaded {} session(s) from disk.",
                        loaded.as_object().map_or(0, Map::len)
                    );
                    match loaded {
                        Value::Object(sessions) => sessions,
                        _ => Map::new(),
                    }
                }
                Err(error) => {
                    crate::log_as!(
                        "app.config_store",
                        error,
                        "Failed to load sessions from disk: {error}"
                    );
                    Map::new()
                }
            }
        } else {
            crate::log_as!(
                "app.config_store",
                info,
                "Session persistence file not found. Starting with an empty session database."
            );
            Map::new()
        };
        if std::env::var_os("SEALSKIN_SESSION_ISOLATION").is_none()
            && let Some(told) = left_on_their_names(&sessions, settings.session_isolation)
        {
            log::info!("{told}");
        }
        let running = crate::running::Running::default();
        *running
            .host
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = crate::running::Host::on_host();
        running.load_shares(Path::new(&settings.public_shares_metadata_path));
        let gpus = scan_gpus(&settings.node_gpus);
        let app = Arc::new(Self {
            node_id,
            node_name,
            key,
            handshakes: Handshakes::default(),
            crypto: Sessions::default(),
            users: RwLock::new(directory),
            keys: Mutex::new(keys),
            proxy_secret: application_keys::token_urlsafe(32),
            sessions: RwLock::new(sessions),
            gpus: RwLock::new(gpus),
            gpu_note: RwLock::default(),
            kube: std::sync::OnceLock::new(),
            cpu_model: cpu_model(),
            version: VERSION.trim(),
            sign_ins: Mutex::new(SignIns::load(
                Path::new(&settings.sso_keys_path),
                Path::new(&settings.cluster_path),
                &settings.node_state_path,
            )),
            brand: RwLock::new(Brand::load(Path::new(&settings.branding_path))),
            catalog: tokio::sync::RwLock::new(Catalog::load(&settings)),
            templates: RwLock::new(Templates::load(
                Path::new(&settings.app_templates_path),
                Path::new(&settings.default_app_templates_path),
            )),
            collaboration_profiles: crate::collaboration_profiles::Profiles::load(Path::new(
                &settings.collaboration_profiles_path,
            ))
            .map_err(failed(&settings.collaboration_profiles_path))?,
            browser_policies: crate::browser_policies::Policies::load(
                Path::new(&settings.browser_policies_path),
                Path::new(&settings.browser_policy_files_path),
            )
            .map_err(failed(&settings.browser_policies_path))?,
            proot: crate::prootapps::Proot::load(&settings)
                .map_err(failed(&settings.proot_catalogs_path))?,
            dashboards: crate::dashboards::Dashboards::new(
                Path::new(&settings.dashboards_path),
                &settings.dashboard_link_schemes,
            ),
            running,
            vpn: crate::vpn::Profiles::load(Path::new(&settings.vpn_profiles_path))
                .map_err(failed(&settings.vpn_profiles_path))?,
            gateways: crate::vpn::gateways::Gateways::default(),
            bakes: crate::bakery::builds::Bakes::default(),
            sso_flows: crate::sso::provider::Flows::default(),
            bakery: crate::bakery::Recipes::load(
                Path::new(&settings.bakery_path),
                Path::new(&settings.node_state_path),
            )
            .map_err(failed(&settings.bakery_path))?,
            storage_usage: Arc::new(StorageUsage::new(
                storage,
                Path::new(&settings.node_state_path),
            )),
            cluster,
            files: crate::store::FileStore::default(),
            usage: crate::quota::Usage::default(),
            proxy_check: crate::api::proxy_auth::Check::default(),
            rooms: crate::collaboration::Rooms::default(),
            settings: crate::settings::Live::new(settings, &written),
        });
        crate::cluster::register_self(&app);
        crate::cluster::apply_registry(&app);
        crate::cluster::adopt_local_homes(&app);
        // On a thread of its own: a large copy takes long to remove.
        let started = Arc::clone(&app);
        std::thread::spawn(move || {
            let settings = &started.settings;
            crate::homes::clear_moves(
                Path::new(&settings.storage_path),
                Path::new(&settings.cluster_path),
                &started.node_id,
            );
        });
        app.usage
            .load(Path::new(&app.settings.cluster_path), &app.node_id);
        if !app.cluster.is_approved(None) {
            log::warn!(
                "This node is not an approved member of the cluster yet: an administrator approves node {} in the dashboard.",
                app.node_id
            );
        }
        Ok(app)
    }

    /// Write the Caddyfile and start Caddy on it, in a process group of its own, once the one a
    /// killed server left is ended; none where there is no `caddy` on the `PATH` or the Caddyfile
    /// cannot be written.
    #[must_use]
    pub fn run_caddy(&self) -> Option<tokio::process::Child> {
        if !on_path("caddy") {
            crate::log_as!(
                "app.main",
                error,
                "'caddy' executable not found in PATH. Please install Caddy and ensure it's in your system's PATH. See https://caddyserver.com/docs/install"
            );
            return None;
        }
        let path = Path::new(&self.settings.caddyfile_path);
        let text = caddyfile(
            &self.settings,
            &self.proxy_secret,
            &self.cluster.certificates.pq_tls_line(),
        );
        let written = path
            .parent()
            .map_or(Ok(()), std::fs::create_dir_all)
            .and_then(|()| application_keys::write_private(path, text.as_bytes()));
        if let Err(error) = written {
            crate::log_as!("app.main", error, "Failed to generate Caddyfile: {error}");
            return None;
        }
        crate::log_as!("app.main", info, "Caddyfile written to {}", path.display());
        crate::log_as!(
            "app.main",
            info,
            "Starting Caddy with command: caddy run --config {} --adapter caddyfile",
            self.settings.caddyfile_path
        );
        let record = Path::new(&self.settings.node_state_path).join(CADDY_RECORD);
        end_left_caddy(&record);
        let mut command = tokio::process::Command::new("caddy");
        command
            .args([
                "run",
                "--config",
                &self.settings.caddyfile_path,
                "--adapter",
                "caddyfile",
            ])
            .process_group(0)
            .kill_on_drop(false);
        match command.spawn() {
            Ok(child) => {
                crate::log_as!(
                    "app.main",
                    info,
                    "Caddy process started with PID: {}",
                    child.id().unwrap_or_default()
                );
                if let Some(pid) = child.id() {
                    record_caddy(&record, pid);
                }
                *self
                    .cluster
                    .proxy
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) = child.id();
                Some(child)
            }
            Err(error) => {
                crate::log_as!("app.main", error, "Failed to start Caddy: {error}");
                None
            }
        }
    }

    /// What the Python server's start does past its state before it listens: the GPUs sessions
    /// may request on Kubernetes, the stores' catalogs and autostart scripts fetched, the
    /// installed applications read and resolved, and their images asked after, which a Docker
    /// provider with no engine cannot answer; a node that runs no sessions asks for neither GPUs
    /// nor images. Where an earlier start has cached a catalog, this one goes by what is cached and
    /// the stores are asked once it listens: with no way out, each would be waited for in vain.
    ///
    /// # Returns
    ///
    /// Whether it went by cached catalogs, which leaves their refresh to the caller.
    ///
    /// # Errors
    ///
    /// Installed applications whose images no engine answers for, or a GPU scan the API server
    /// did not answer.
    pub async fn prepare(&self) -> Result<bool, StartError> {
        let runs_sessions = crate::cluster::runs_sessions(&self.settings);
        if runs_sessions {
            self.find_gpus().await?;
        } else {
            self.gpus
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clear();
        }
        let cached = self.catalog.write().await.load_cached();
        if !cached {
            log::info!("Populating app store cache...");
            crate::catalog::refresh_store_caches(&self.catalog).await;
            log::info!("Performing initial population of autostart script cache...");
            crate::catalog::refresh_autostart_caches(&self.catalog).await;
        }
        let mut catalog = self.catalog.write().await;
        catalog.load_installed();
        self.bakery
            .reload(&catalog)
            .map_err(failed(&self.settings.bakery_path))?;
        if !runs_sessions {
            return Ok(cached);
        }
        log::info!("Populating initial image metadata cache...");
        let mut images: Vec<String> = catalog
            .apps()
            .filter_map(|app| app["provider_config"]["image"].as_str().map(str::to_owned))
            .collect();
        images.sort();
        images.dedup();
        for image in images {
            match crate::backend::local_image_info(self, &image).await {
                Ok(info) => self.running.record_image(&image, info.as_ref()),
                Err(error) => return Err(StartError(error)),
            }
        }
        log::info!("Image metadata cache populated.");
        Ok(cached)
    }

    /// Find the GPUs sessions may request, and warn of settings that leave others offered.
    async fn find_gpus(&self) -> Result<(), StartError> {
        if let Some(kube) = crate::backend::kube(self) {
            crate::kubernetes::gpus::detect(self, kube.map_err(StartError)?)
                .await
                .map_err(|error| StartError(error.to_string()))?;
        } else {
            let gpus = crate::api::available_gpus(self);
            crate::log_as!(
                "app.providers.docker_provider",
                info,
                "Detected {} GPU(s): {}",
                gpus.len(),
                crate::config_store::python_str(&Value::Array(gpus))
            );
        }
        self.check_gpu_settings();
        if crate::backend::kube(self).is_none() {
            self.withhold_gpus().await;
        }
        Ok(())
    }

    /// Keep NVIDIA GPUs the engine cannot give a container from sessions, and say why; an engine
    /// that does not answer now is taken to have them. Of a driver without modesetting or too old
    /// for sessions it is said alone, since some of what they do still works on it.
    async fn withhold_gpus(&self) {
        let nvidia = |gpu: &Gpu| gpu.driver == "nvidia";
        let gpus = || {
            self.gpus
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
        };
        if !gpus().iter().any(nvidia) {
            return;
        }
        let Ok(client) = crate::docker::client().await else {
            return;
        };
        if matches!(client.nvidia_by().await, Ok(None)) {
            gpus().retain(|gpu| !nvidia(gpu));
            self.note_gpus(NO_NVIDIA);
        } else if without_modeset(
            &client,
            CONTAINER_NAME.get().map_or("", String::as_str),
            NVIDIA_MODESET,
        )
        .await
        {
            self.note_gpus(NO_MODESET);
        } else if let Some(old) =
            old_nvidia(&std::fs::read_to_string(NVIDIA_VERSION).unwrap_or_default())
        {
            self.note_gpus(&old);
        }
    }

    /// Say `note` of this node's GPUs, in the log and beside them in the dashboard.
    fn note_gpus(&self, note: &str) {
        crate::log_as!("app.launch", warn, "{note}");
        note.clone_into(
            &mut self
                .gpu_note
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        );
    }

    /// Warn of GPU settings that leave the node offering other GPUs than they mean to, as
    /// `check_gpu_settings` does once the GPUs are found: a `node_gpu_prefer` that names no kind,
    /// and devices `node_gpus` names that no GPU of this node is.
    fn check_gpu_settings(&self) {
        for warning in self.gpu_setting_warnings() {
            crate::log_as!("app.launch", warn, "{warning}");
        }
    }

    /// What [`App::check_gpu_settings`] warns of.
    fn gpu_setting_warnings(&self) -> Vec<String> {
        let mut warnings = Vec::new();
        let prefer = self.settings.node_gpu_prefer.trim();
        let kinds = crate::launch::GPU_KINDS.map(|(id, _)| id);
        if !prefer.is_empty() && !kinds.contains(&prefer.to_lowercase().as_str()) {
            warnings.push(format!(
                "SEALSKIN_NODE_GPU_PREFER is '{}', which is not a kind of GPU ({}): no kind is preferred.",
                self.settings.node_gpu_prefer,
                kinds.join(" or ")
            ));
        }
        let offered: Vec<String> = self
            .gpus
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .map(|gpu| {
                gpu.offered
                    .as_ref()
                    .and_then(|offered| offered.get("device"))
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or(&gpu.device)
                    .to_owned()
            })
            .collect();
        let mut unknown: Vec<&str> = self
            .settings
            .node_gpus
            .split(',')
            .map(str::trim)
            .filter(|name| !name.is_empty() && !offered.iter().any(|device| device == name))
            .collect();
        unknown.sort_unstable();
        unknown.dedup();
        if !unknown.is_empty() {
            let mut offered = offered.clone();
            offered.sort();
            offered.dedup();
            warnings.push(format!(
                "SEALSKIN_NODE_GPUS names {}, which no GPU of this node is; it offers {}. A device is named by its path, such as `/dev/dri/renderD128`, or on Kubernetes by its option's name.",
                unknown.join(", "),
                if offered.is_empty() {
                    "no GPU".to_owned()
                } else {
                    offered.join(", ")
                }
            ));
        }
        warnings
    }

    /// What the engine shows of the server's own container, which a Docker provider maps its
    /// sessions' paths and network by; on Kubernetes, the server's own pod, whose volumes and
    /// owner its session pods take.
    ///
    /// # Errors
    ///
    /// Another container runs under this server's name, or the server's pod cannot be read.
    pub async fn inspect_self(&self) -> Result<(), StartError> {
        if let Some(kube) = crate::backend::kube(self) {
            let kube = kube.map_err(StartError)?;
            return crate::kubernetes::sessions::inspect_self(self, kube)
                .await
                .map_err(StartError);
        }
        let (host, (api, session)) = crate::provider::inspect_self(&self.settings)
            .await
            .map_err(StartError)?;
        set_discovered_ports(&self.settings, api, session);
        // The start wrote this node's record before the published ports were known.
        crate::cluster::register_self(self);
        *self
            .running
            .host
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = host;
        Ok(())
    }

    /// Whether a request came through this node's own proxy, which marks it with the secret.
    #[must_use]
    pub fn via_proxy(&self, secret: Option<&str>) -> bool {
        secret.is_some_and(|secret| {
            aws_lc_rs::constant_time::verify_slices_are_equal(
                secret.as_bytes(),
                self.proxy_secret.as_bytes(),
            )
            .is_ok()
        })
    }
}

/// What the log says at the start where sessions run on names of their own, but new ones open on the
/// web app's by the default.
fn left_on_their_names(sessions: &Map<String, Value>, isolation: bool) -> Option<String> {
    let left = sessions
        .values()
        .filter(|session| crate::users::truthy(session.get("own_origin")))
        .count();
    (left > 0 && !isolation).then(|| {
        format!(
            "{left} session(s) stay on names of their own; new ones open on the web app's name, the default. SEALSKIN_SESSION_ISOLATION=true opens them on names of their own again."
        )
    })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    #[test]
    fn sessions_left_on_their_names_are_told_of_where_new_ones_have_none() {
        let sessions = |own: &[Value]| -> Map<String, Value> {
            own.iter()
                .enumerate()
                .map(|(i, own)| (i.to_string(), json!({ "own_origin": own })))
                .collect()
        };
        let left = sessions(&[json!(true), json!(false), Value::Null, json!(true)]);
        let told = left_on_their_names(&left, false).expect("told");
        assert!(
            told.starts_with("2 session(s)") && told.contains("SEALSKIN_SESSION_ISOLATION=true")
        );
        assert_eq!(left_on_their_names(&left, true), None);
        assert_eq!(left_on_their_names(&sessions(&[json!(false)]), false), None);
    }

    #[test]
    fn a_gpu_is_named_by_its_driver_or_the_pci_id_database() {
        let dir = tempfile::tempdir().expect("a directory");
        let ids = dir.path().join("pci.ids");
        std::fs::write(
            &ids,
            "# pci.ids\n10de  NVIDIA Corporation\n\t13f9  GM206GLM [Quadro M2200]\n\t\t10de 1234  Sub\n1234  Some Vendor Inc.\n# inside\n\tabcd  Plain Model\n8086  Intel Corporation\n\t5912  HD Graphics 630\n",
        )
        .expect("written");
        let device = |name: &str, vendor: &str, number: &str| {
            let device = dir.path().join(name);
            std::fs::create_dir_all(&device).expect("a device");
            std::fs::write(device.join("vendor"), format!("{vendor}\n")).expect("written");
            std::fs::write(device.join("device"), format!("{number}\n")).expect("written");
            device
        };
        let nvidia = dir.path().join("nvidia");
        let named =
            |device: &Path, driver: &str, ids: &[&Path]| gpu_model(device, driver, &nvidia, ids);
        assert_eq!(
            named(&device("i915", "0x8086", "0x5912"), "i915", &[&ids]).as_deref(),
            Some("Intel HD Graphics 630")
        );
        assert_eq!(
            named(
                &device("quadro", "0x10DE", "0x13f9"),
                "nouveau",
                &[Path::new("/nonexistent"), &ids]
            )
            .as_deref(),
            Some("NVIDIA Quadro M2200")
        );
        assert_eq!(
            named(&device("other", "0x1234", "0xabcd"), "x", &[&ids]).as_deref(),
            Some("Some Vendor Inc. Plain Model")
        );
        assert_eq!(
            named(&device("unknown", "0x1234", "0x0001"), "x", &[&ids]),
            None
        );
        assert_eq!(
            named(&device("none", "0x8086", "0x5912"), "i915", &[]),
            None
        );
        // The NVIDIA driver names its own GPUs, by the device's PCI address.
        let card = device("0000:01:00.0", "0x10de", "0x13f9");
        std::fs::create_dir_all(nvidia.join("0000:01:00.0")).expect("a GPU");
        std::fs::write(
            nvidia.join("0000:01:00.0/information"),
            "Model: \t\t Tesla K80\nIRQ:   33\n",
        )
        .expect("written");
        assert_eq!(
            named(&card, "nvidia", &[]).as_deref(),
            Some("NVIDIA Tesla K80")
        );
        std::fs::write(
            nvidia.join("0000:01:00.0/information"),
            "Model: NVIDIA L40S\n",
        )
        .expect("written");
        assert_eq!(named(&card, "nvidia", &[]).as_deref(), Some("NVIDIA L40S"));
    }

    #[test]
    fn the_external_address_splits_a_port_off_host_url() {
        for (host_url, expected) in [
            ("sealskin.example.com", ("sealskin.example.com", None)),
            (
                "sealskin.example.com:443",
                ("sealskin.example.com", Some(443)),
            ),
            ("[2001:db8::1]:8443", ("[2001:db8::1]", Some(8443))),
            ("2001:db8::1", ("2001:db8::1", None)),
            ("host:0", ("host:0", None)),
            ("host:99999", ("host:99999", None)),
        ] {
            assert_eq!(
                split_host_url(host_url),
                (expected.0.to_owned(), expected.1),
                "{host_url}"
            );
        }
    }

    #[test]
    fn a_node_id_is_its_name_cleaned() {
        assert_eq!(node_id_for(" East Node.1 "), "east-node-1");
        assert_eq!(node_id_for("a..b"), "a-b");
        assert_eq!(node_id_for("--x--"), "x");
        assert_eq!(node_id_for("..."), "node");
        assert_eq!(node_id_for(&"n".repeat(80)).len(), 63);
    }

    #[test]
    fn the_proxy_leaves_the_groups_to_caddys_defaults() {
        // A `curves` list replaces Caddy's defaults, which put the hybrid group first, wherever
        // it is written.
        let listed = |text: &str| {
            text.lines().any(|line| {
                let line = line.trim_start();
                let rest = line.strip_prefix("tls_").unwrap_or(line);
                rest.strip_prefix("curves").is_some_and(|after| {
                    !after.starts_with(|c: char| c.is_alphanumeric() || c == '_')
                })
            })
        };
        assert!(!listed(CADDYFILE_TEMPLATE));
        assert!(!listed(&caddyfile(&Settings::read(|_| None), "s3cret", "")));
    }

    #[test]
    fn a_caddy_left_running_is_ended_and_a_pid_used_again_is_not() {
        use std::os::unix::process::{CommandExt as _, ExitStatusExt as _};
        let dir = tempfile::tempdir().unwrap();
        let record = dir.path().join("node").join(CADDY_RECORD);
        end_left_caddy(&record);
        let mut left = std::process::Command::new("sleep")
            .arg("60")
            .process_group(0)
            .spawn()
            .unwrap();
        record_caddy(&record, left.id());
        let kept = std::fs::read_to_string(&record).unwrap();
        std::fs::write(&record, format!("{} 1\n", left.id())).unwrap();
        end_left_caddy(&record);
        assert!(left.try_wait().unwrap().is_none());
        std::fs::write(&record, kept).unwrap();
        end_left_caddy(&record);
        assert_eq!(left.wait().unwrap().signal(), Some(9));
        end_left_caddy(&record);
    }

    #[test]
    fn the_caddyfile_carries_the_secret_and_the_ports() {
        let mut settings = Settings::read(|_| None);
        settings.api_port = 9100;
        let text = caddyfile(&settings, "s3cret", "");
        assert!(text.contains("request_header X-SealSkin-Secret \"s3cret\""));
        assert!(text.contains("reverse_proxy 127.0.0.1:9100"));
        assert!(!text.contains("{{"), "every placeholder is filled");
        assert!(
            !text.contains("protocols h1 h2"),
            "browsers reach the session port under its own number"
        );
        settings.public_url = "https://sealskin.example/".into();
        assert!(
            caddyfile(&settings, "s3cret", "").contains("protocols h1 h2"),
            "behind another port, no HTTP/3"
        );
    }

    /// The body of the named Caddyfile snippet.
    fn block<'a>(text: &'a str, name: &str) -> &'a str {
        let rest = text
            .split_once(&format!("({name}) {{"))
            .expect("the snippet")
            .1;
        rest.split_once("\n}\n").map_or(rest, |(body, _)| body)
    }

    /// The body of the site the Caddyfile serves at `address`.
    fn site<'a>(text: &'a str, address: &str) -> &'a str {
        let rest = text
            .split_once(&format!("\n{address} {{\n"))
            .expect("the site")
            .1;
        rest.split_once("\n}\n").map_or(rest, |(body, _)| body)
    }

    /// Assert that a Caddyfile block answers every path under `prefix` with 403 before its
    /// catch-all, and routes none of it elsewhere.
    fn assert_refused(block: &str, prefix: &str, place: &str) {
        let lines: Vec<&str> = block
            .lines()
            .filter(|line| !line.trim_start().starts_with('#'))
            .collect();
        let opening = format!("handle {prefix}/* {{");
        let at = lines
            .iter()
            .position(|line| line.trim_start_matches(' ') == opening)
            .unwrap_or_else(|| panic!("{place} does not refuse {prefix}/* to clients."));
        let indent = &lines[at][..lines[at].len() - opening.len()];
        assert_eq!(
            (lines[at + 1].trim_start_matches(' '), lines[at + 2]),
            ("respond \"Forbidden\" 403", format!("{indent}}}").as_str()),
            "{place} does not refuse {prefix}/* to clients."
        );
        // The catch-all at the refusal's own level; Caddy also tries a single path matcher first.
        let catch_all = format!("{indent}handle {{");
        assert!(
            lines[at..].iter().any(|line| *line == catch_all),
            "{place} refuses {prefix}/* after its catch-all."
        );
        // A longer path under the prefix would be tried before the refusal.
        let others: Vec<&str> = lines
            .iter()
            .filter(|line| line.contains(&format!("{prefix}/")))
            .map(|line| line.trim())
            .collect();
        assert_eq!(
            others,
            [opening.as_str()],
            "{place} routes paths under {prefix}/"
        );
    }

    /// Assert that the client listeners refuse every prefix in `proxy_only` and `peer_only`, and
    /// the peer listener those in `proxy_only`: the routes only the proxy, or only the nodes, call.
    pub(crate) fn assert_the_proxy_refuses(proxy_only: &[&str], peer_only: &[&str]) {
        let text = CADDYFILE_TEMPLATE;
        let entrance = block(text, "entrance");
        for prefix in proxy_only.iter().chain(peer_only) {
            assert_refused(entrance, prefix, "The entrance");
        }
        // Clients reach the API through the entrance alone, on every listener but the peer one.
        assert!(
            text.contains("{{HTTP_SITE}}")
                && HTTP_SITE.contains("import entrance")
                && !HTTP_SITE.contains("reverse_proxy")
        );
        let sites: Vec<&str> = regex::Regex::new(r"(?m)^([^\s(].*) \{$")
            .expect("a pattern")
            .captures_iter(text)
            .map(|found| found.get(1).expect("an address").as_str())
            .collect();
        let peer_sites: Vec<&str> = sites
            .iter()
            .copied()
            .filter(|address| {
                site(text, address).contains("request_header X-SealSkin-Listener \"peer\"")
            })
            .collect();
        assert_eq!(peer_sites.len(), 1, "{sites:?}");
        for address in sites.iter().filter(|address| **address != peer_sites[0]) {
            let body = site(text, address);
            assert!(
                body.contains("import entrance")
                    && !body.contains("reverse_proxy")
                    && !body.contains("import session_routes"),
                "{address}"
            );
        }
        // The peer listener stamps the proxy's mark too, and passes the nodes' routes on.
        for prefix in proxy_only {
            assert_refused(site(text, peer_sites[0]), prefix, "The peer listener");
        }
    }

    #[test]
    fn the_container_gets_no_cookie_but_the_token_cookie_of_its_own_client() {
        let container = block(CADDYFILE_TEMPLATE, "to_container");
        let found = regex::Regex::new(r#"header_up Cookie "([^"]+)" "\$1""#)
            .expect("a pattern")
            .captures(container)
            .unwrap_or_else(|| panic!("{container}"));
        // Caddy's `header_up` replaces with Go's regexp, whose syntax this crate's shares.
        let keep = regex::Regex::new(&found[1]).expect("the template's pattern");
        let kept = |cookies: &str| keep.replace_all(cookies, "$1").into_owned();
        let sid = "3487533d-0e2d-47e1-a1a9-9620aee90512";
        // The sign-in cookie and a proxy's own stay with the node; Selkies' `selkies_token` goes on as it was sent.
        assert_eq!(kept("__Host-sealskin=abc; authentik_session=def"), "");
        assert_eq!(
            kept(&format!(
                "sealskin_session_token_{sid}=tok; collab_token_{sid}=c"
            )),
            ""
        );
        assert_eq!(
            kept("__Host-sealskin=abc; selkies_token=t%3D1; collab_token_x=c"),
            "selkies_token=t%3D1"
        );
        assert_eq!(kept("selkies_token=t; a=1"), "selkies_token=t");
        assert_eq!(
            kept("xselkies_token=no; selkies_token=yes"),
            "selkies_token=yes"
        );
        // The node that runs a session resolves it from its cookies itself, so the peer gets them all.
        assert!(!block(CADDYFILE_TEMPLATE, "to_peer").contains("Cookie"));
    }

    #[test]
    fn the_served_session_pages_are_framed_by_this_origin_and_the_shells_alone() {
        let routes = block(CADDYFILE_TEMPLATE, "session_routes");
        let served = routes.split_once("handle @served {").expect("served").1;
        let files: Vec<&str> = served.split("file_server").collect();
        assert_eq!(files.len(), 3);
        for handle in &files[..2] {
            let policy = handle.rsplit_once("header {").expect("a header").1;
            assert!(
                policy.contains("Content-Security-Policy \"frame-ancestors 'self' ")
                    && policy.contains("defer"),
                "{handle}"
            );
        }
    }

    #[test]
    fn the_apps_own_name_passes_the_preflight_of_another_origin() {
        let entrance = block(CADDYFILE_TEMPLATE, "entrance");
        let allowed = regex::Regex::new(r#"Access-Control-Allow-Headers "([^"]+)""#)
            .expect("a pattern")
            .captures(entrance)
            .expect("the allowed headers");
        assert!(
            allowed[1]
                .split(',')
                .any(|name| name.trim() == "X-SealSkin-App")
        );
    }

    #[test]
    fn the_http_listener_opens_only_for_trusted_proxies() {
        let mut settings = Settings::read(|_| None);
        settings.http_port = 8080;
        settings.trusted_proxies = String::new();
        assert!(!caddyfile(&settings, "s3cret", "").contains("http://:8080"));
        settings.trusted_proxies = "10.0.0.5".into();
        settings.public_url = "https://sealskin.example".into();
        let site = caddyfile(&settings, "s3cret", "");
        assert!(site.contains("http://:8080"));
        assert!(
            site.contains("not remote_ip 10.0.0.5")
                && site.contains("redir https://sealskin.example{uri} 308")
        );
        settings.http_port = 0;
        assert!(!caddyfile(&settings, "s3cret", "").contains("http://:"));
    }

    #[test]
    fn a_gpu_is_named_by_its_model_where_the_node_can_name_it() {
        let tmp = tempfile::tempdir().expect("a directory");
        let tmp = tmp.path();
        let device = |name: &str, vendor: &str, number: &str, address: &str| {
            let target = tmp.join("devices").join(address);
            std::fs::create_dir_all(target.join("driver")).expect("a device");
            std::fs::write(target.join("vendor"), format!("0x{vendor}\n")).expect("written");
            std::fs::write(target.join("device"), format!("0x{number}\n")).expect("written");
            std::fs::create_dir_all(tmp.join("drm").join(name)).expect("a node");
            let link = tmp.join("drm").join(name).join("device");
            std::os::unix::fs::symlink(&target, &link).expect("a link");
            link
        };
        let ids = tmp.join("pci.ids");
        std::fs::write(
            &ids,
            "# comment\n1002  Advanced Micro Devices, Inc. [AMD/ATI]\n\t7480  Navi 33 [Radeon RX 7600/7600 XT/7600M XT/7600S/7700S / PRO W7600]\n\
             \t7481  Navi 33 [Radeon Graphics]\n10de  NVIDIA Corporation\n\t1436  GM206GLM [Quadro M2200 Mobile]\n\
             8086  Intel Corporation\n\t0001  Other\n# Kaby Lake\n\n\t591b  HD Graphics 630\n\t\t17aa 224d  ThinkPad P51\n\
             1ae0  Google, Inc.\n\t0001  Virtual GPU\n",
        )
        .expect("written");
        let nvidia = tmp.join("nvidia");
        std::fs::create_dir_all(nvidia.join("0000:01:00.0")).expect("a GPU");
        std::fs::write(
            nvidia.join("0000:01:00.0/information"),
            "Model: \t\t Quadro M2200\nIRQ: 150\n",
        )
        .expect("written");
        let missing = tmp.join("missing");
        let databases: [&Path; 2] = [&missing, &ids];
        let named = |device: &Path, driver: &str| gpu_model(device, driver, &nvidia, &databases);
        let cases = [
            (
                "renderD128",
                "10de",
                "1436",
                "0000:01:00.0",
                "nvidia",
                Some("NVIDIA Quadro M2200"),
            ),
            (
                "renderD129",
                "8086",
                "591b",
                "0000:00:02.0",
                "i915",
                Some("Intel HD Graphics 630"),
            ),
            (
                "renderD130",
                "1ae0",
                "0001",
                "0000:00:03.0",
                "virtio",
                Some("Google, Inc. Virtual GPU"),
            ),
            (
                "renderD133",
                "1002",
                "7481",
                "0000:03:00.0",
                "amdgpu",
                Some("AMD Radeon Graphics"),
            ),
            // The database names the NVIDIA card too when its driver does not.
            (
                "renderD131",
                "10de",
                "1436",
                "0000:02:00.0",
                "nvidia",
                Some("NVIDIA Quadro M2200 Mobile"),
            ),
            ("renderD132", "8086", "ffff", "0000:00:04.0", "i915", None),
        ];
        for (name, vendor, number, address, driver, model) in cases {
            assert_eq!(
                named(&device(name, vendor, number, address), driver).as_deref(),
                model,
                "{name}"
            );
        }
        assert_eq!(
            gpu_model(&tmp.join("drm/renderD129/device"), "i915", &nvidia, &[]),
            None
        );
    }

    fn found(devices: &[&str]) -> Vec<Gpu> {
        devices
            .iter()
            .map(|device| Gpu {
                device: (*device).to_owned(),
                driver: "i915".into(),
                model: None,
                index: None,
                offered: None,
            })
            .collect()
    }

    #[test]
    fn a_node_offers_only_the_gpus_node_gpus_names() {
        let devices = |gpus: Vec<Gpu>| gpus.into_iter().map(|gpu| gpu.device).collect::<Vec<_>>();
        let both = ["/dev/dri/renderD128", "/dev/dri/renderD129"];
        assert_eq!(devices(offered_gpus(found(&both), "")), both);
        assert_eq!(
            devices(offered_gpus(found(&both), " /dev/dri/renderD129 ,")),
            ["/dev/dri/renderD129"]
        );
    }

    #[tokio::test]
    async fn a_node_offers_nvidia_gpus_its_engine_can_give() {
        use crate::docker::stand_in::{self, Engine, Reply};
        let runtime = serde_json::json!({ "Runtimes": { "runc": {}, "nvidia": {} } });
        let cdi = serde_json::json!({ "Runtimes": { "runc": {} }, "DiscoveredDevices": [{ "Source": "cdi", "ID": "nvidia.com/gpu=0" }] });
        let neither = serde_json::json!({ "Runtimes": { "runc": {} }, "DiscoveredDevices": [{ "Source": "cdi", "ID": "vendor.com/nic=0" }] });
        for (info, podman, offers) in [
            (runtime, false, true),
            (cdi, false, true),
            (neither.clone(), false, false),
            (neither, true, true),
        ] {
            let state = tempfile::tempdir().expect("a directory");
            let app =
                crate::api::tests::start_with(state.path(), &[("default_provider", "docker")]);
            let mut gpus = found(&["/dev/dri/renderD128", "/dev/dri/renderD129"]);
            gpus[1].driver = "nvidia".into();
            *app.gpus.write().expect("not poisoned") = gpus;
            let case = format!("{info} podman {podman}");
            let _engine = stand_in::start(Engine {
                podman,
                on_call: Some(Box::new(move |call| {
                    (call.path == "/info").then(|| Reply::Json(200, info.clone()))
                })),
                ..Engine::default()
            })
            .await;
            app.find_gpus().await.unwrap_or_else(|_| panic!("{case}"));
            let status = crate::cluster::local_status(&app);
            let offered = status["gpus"].as_array().map_or(0, Vec::len);
            assert_eq!(offered, if offers { 2 } else { 1 }, "{case}");
            assert_eq!(status.get("gpu_note").is_none(), offers, "{case}");
        }
    }

    #[test]
    fn a_driver_too_old_for_sessions_is_named() {
        // The kernel module's lines, the proprietary one's and the open one's.
        for (module, named) in [
            (
                "NVRM version: NVIDIA UNIX x86_64 Kernel Module  550.163.01  Tue Apr  8 12:41:17 UTC 2025\nGCC version:  gcc version 14.2.0\n",
                Some("550.163.01"),
            ),
            (
                "NVRM version: NVIDIA UNIX Open Kernel Module for x86_64  575.51.02  Release Build\n",
                Some("575.51.02"),
            ),
            (
                "NVRM version: NVIDIA UNIX Open Kernel Module for x86_64  580.65.06  Release Build\n",
                None,
            ),
            ("", None),
        ] {
            let note = old_nvidia(module);
            assert_eq!(note.is_some(), named.is_some(), "{module}");
            assert!(note.is_none_or(|note| note.contains(named.unwrap_or_default())));
        }
    }

    #[tokio::test]
    async fn a_driver_without_modesetting_is_told_by_its_parameter() {
        use crate::docker::stand_in::{self, Engine};
        let tmp = tempfile::tempdir().expect("a directory");
        let path = |name: &str| tmp.path().join(name).to_string_lossy().into_owned();
        std::fs::write(path("off"), "N\n").expect("written");
        std::fs::write(path("on"), "Y\n").expect("written");
        // No user reads a directory as a file, so it stands for what the server's user may not read.
        std::fs::create_dir(path("denied")).expect("made");
        for (name, own, failing_commands, without, asked) in [
            ("off", "sealskin", 0, true, 0),
            ("on", "sealskin", 0, false, 0),
            ("absent", "sealskin", 0, false, 0),
            ("denied", "", 0, false, 0),
            ("denied", "sealskin", 0, true, 1),
            ("denied", "sealskin", 1, false, 1),
        ] {
            let engine = stand_in::start(Engine {
                failing_commands,
                ..Engine::default()
            })
            .await;
            let client = crate::docker::client().await.expect("the stand-in");
            assert_eq!(
                without_modeset(&client, own, &path(name)).await,
                without,
                "{name} in {own:?}, {failing_commands} failing"
            );
            assert_eq!(engine.held().commands.len(), asked, "{name} in {own:?}");
        }
    }

    #[test]
    fn a_gpu_keeps_its_number_where_the_node_offers_only_some() {
        let mut gpus = found(&[
            "/dev/dri/renderD128",
            "/dev/dri/renderD129",
            "/dev/dri/renderD130",
        ]);
        gpus[0].driver = "nvidia".into();
        gpus[2].driver = "nvidia".into();
        let state = tempfile::tempdir().expect("a directory");
        let app = crate::api::tests::start_with(state.path(), &[]);
        *app.gpus.write().expect("not poisoned") =
            offered_gpus(numbered(gpus), "/dev/dri/renderD130");
        let offered = crate::api::available_gpus(&app);
        assert_eq!(offered.len(), 1);
        assert_eq!(
            (&offered[0]["device"], &offered[0]["index"]),
            (
                &serde_json::json!("/dev/dri/renderD130"),
                &serde_json::json!(1)
            )
        );
    }

    #[test]
    fn a_preferred_kind_of_gpu_is_read_in_any_case_and_a_typo_is_reported() {
        let state = tempfile::tempdir().expect("a directory");
        for written in ["NVIDIA", " nvidia "] {
            let app = crate::api::tests::start_with(
                state.path(),
                &[("node_gpu_prefer", written), ("node_gpus", "")],
            );
            assert!(app.gpu_setting_warnings().is_empty(), "{written}");
        }
        let app = crate::api::tests::start_with(
            state.path(),
            &[("node_gpu_prefer", "nvdia"), ("node_gpus", "")],
        );
        let warned = app.gpu_setting_warnings();
        assert!(
            warned.len() == 1 && warned[0].contains("SEALSKIN_NODE_GPU_PREFER is 'nvdia'"),
            "{warned:?}"
        );
    }

    #[test]
    fn a_device_node_gpus_names_and_no_gpu_is_is_reported() {
        let state = tempfile::tempdir().expect("a directory");
        let app = crate::api::tests::start_with(
            state.path(),
            &[
                ("node_gpu_prefer", ""),
                ("node_gpus", "/dev/dri/renderD128, renderD129"),
            ],
        );
        *app.gpus.write().expect("not poisoned") = found(&["/dev/dri/renderD128"]);
        let warned: Vec<String> = app
            .gpu_setting_warnings()
            .into_iter()
            .filter(|warning| warning.contains("SEALSKIN_NODE_GPUS"))
            .collect();
        assert!(
            warned.len() == 1
                && warned[0].contains("names renderD129,")
                && warned[0].contains("offers /dev/dri/renderD128"),
            "{warned:?}"
        );
        let app = crate::api::tests::start_with(
            state.path(),
            &[
                ("node_gpu_prefer", ""),
                ("node_gpus", "/dev/dri/renderD128"),
            ],
        );
        *app.gpus.write().expect("not poisoned") = found(&["/dev/dri/renderD128"]);
        assert!(app.gpu_setting_warnings().is_empty());
    }

    #[tokio::test]
    async fn a_node_that_runs_no_sessions_starts_without_an_engine() {
        for (roles, starts) in [("frontend", true), ("frontend,runtime", false)] {
            let state = tempfile::tempdir().expect("a directory");
            let app = crate::api::tests::start_with(
                state.path(),
                &[("default_provider", "docker"), ("node_roles", roles)],
            );
            std::fs::write(&app.settings.app_stores_path, "[]\n").expect("written");
            std::fs::write(
                &app.settings.installed_apps_path,
                serde_json::json!([{
                    "id": "ff", "source": "Test Store", "source_app_id": "firefox",
                    "app_template": "Default", "users": ["all"], "groups": [], "auto_update": true,
                    "home_directories": true, "is_meta_app": false,
                    "overrides": {
                        "name": "Firefox", "logo": "", "url": "", "provider": "docker",
                        "provider_config": {
                            "image": "x", "port": 3000, "nvidia_support": false, "dri3_support": true,
                            "type": "browser", "url_support": true, "open_support": false, "extensions": [],
                        }
                    }
                }])
                .to_string(),
            )
            .expect("written");
            let prepared = app.prepare().await;
            assert_eq!(app.catalog.read().await.apps().count(), 1);
            assert_eq!(prepared.is_ok(), starts, "{roles}");
        }
    }

    #[tokio::test]
    async fn a_restart_goes_by_the_cached_catalogs_and_asks_no_store() {
        let state = tempfile::tempdir().expect("a directory");
        let silent = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("a port");
        let port = silent.local_addr().expect("an address").port();
        let stores = state.path().join("storage/app_stores_path");
        std::fs::create_dir_all(state.path().join("storage")).expect("a directory");
        std::fs::write(
            &stores,
            serde_json::json!([
                { "name": "Far", "url": format!("http://127.0.0.1:{port}/apps.yml") },
                { "name": "Never", "url": format!("http://127.0.0.1:{port}/never.yml") },
            ])
            .to_string(),
        )
        .expect("written");
        // A frontend, which no engine keeps from starting.
        let app = crate::api::tests::start_with(state.path(), &[("node_roles", "frontend")]);
        // Connections are taken and never answered, as on a line that drops everything. No catalog of
        // `Never` is ever cached.
        let first = tokio::time::timeout(std::time::Duration::from_millis(500), app.prepare());
        assert!(
            first.await.is_err(),
            "the first start waits for its catalog"
        );
        let cache = app.catalog.read().await.cache_file("Far").expect("a file");
        std::fs::write(
            cache,
            r#"{"apps": [{"id": "gimp", "name": "GIMP", "provider_config": {"image": "x", "autostart": true}}]}"#,
        )
        .expect("written");
        let later = tokio::time::timeout(std::time::Duration::from_secs(5), app.prepare());
        assert!(
            later
                .await
                .expect("no store is waited for")
                .expect("prepared")
        );
        assert_eq!(app.catalog.read().await.autostart_jobs().len(), 1);
    }

    #[test]
    fn a_node_in_docker_is_named_after_its_container_unless_a_name_is_set() {
        // Without Docker, as on a host or in tests, the host name stands in.
        assert_eq!(
            node_id_for(&node_name_from("", "", || "Host 1".into())),
            "host-1"
        );
        assert_eq!(
            node_id_for(&node_name_from("", "Sealskin Box", || "0123456789ab".into())),
            "sealskin-box"
        );
        assert_eq!(
            node_id_for(&node_name_from("alpha", "Sealskin Box", || "0123456789ab".into())),
            "alpha"
        );
    }
}
