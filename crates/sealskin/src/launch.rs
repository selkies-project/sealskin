// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! What a provider needs to start an application's container, as the Python server's
//! `launch.build_launch_spec` assembles it: the environment (the session's, the template's, the
//! request's, the application's, then the account's hardening), the volumes, the GPU, the
//! autostart script written into the home, and the Docker run options the template's `DOCKER_*`
//! settings name.

use std::path::Path;

use serde_json::{Map, Value, json};

use crate::fsutil;

/// The user-level hardening switches, each with the variables it forces.
const HARDENING_ENV: [(&str, &[(&str, &str)]); 2] = [
    (
        "harden_container",
        &[
            ("HARDEN_DESKTOP", "true"),
            ("SELKIES_FILE_TRANSFERS", ""),
            ("SELKIES_COMMAND_ENABLED", "false"),
            ("SELKIES_PRINTING_ENABLED", "false"),
            ("SELKIES_UI_SIDEBAR_SHOW_FILES", "false"),
            ("SELKIES_UI_SIDEBAR_SHOW_APPS", "false"),
            ("SELKIES_SESSION_SWITCH", "false"),
        ],
    ),
    (
        "harden_openbox",
        &[
            ("HARDEN_OPENBOX", "true"),
            ("SELKIES_WM_MENUS", "false"),
            ("SELKIES_WM_KEYBINDS", "false"),
            ("SELKIES_SESSION_SWITCH", "false"),
        ],
    ),
];
/// The title bar buttons the Selkies window manager knows.
const WM_BUTTONS: [&str; 3] = ["minimize", "maximize", "close"];
/// Template settings that configure the container or pod rather than its environment.
const RUN_OPTION_PREFIXES: [&str; 2] = ["DOCKER_", "KUBERNETES_"];

/// An environment, in the order its variables were set.
pub type Env = Map<String, Value>;

/// The environment a user's hardening switches force.
#[must_use]
pub fn hardening_env(effective: &Map<String, Value>) -> Env {
    let mut forced = Env::new();
    for (key, variables) in HARDENING_ENV {
        if crate::users::truthy(effective.get(key)) {
            for (name, value) in variables {
                forced.insert((*name).to_owned(), json!(value));
            }
        }
    }
    forced
}

/// The title bar buttons a session keeps under window manager hardening: those `env` gives
/// without `close`, `none` when that leaves none.
#[must_use]
pub fn hardened_window_buttons(env: &Env) -> String {
    let get = |name: &str| env.get(name).and_then(Value::as_str).unwrap_or_default();
    if get("DISABLE_WINDOW_BUTTONS")
        .trim()
        .eq_ignore_ascii_case("true")
    {
        return "none".into();
    }
    let configured = env
        .get("SELKIES_WM_BUTTONS")
        .and_then(Value::as_str)
        .map_or_else(|| WM_BUTTONS.join(","), str::to_owned);
    let names: Vec<String> = configured
        .split(',')
        .map(|name| name.trim().to_lowercase())
        .collect();
    let kept: Vec<&str> = WM_BUTTONS
        .into_iter()
        .filter(|name| names.iter().any(|given| given == name) && *name != "close")
        .collect();
    if kept.is_empty() {
        "none".into()
    } else {
        kept.join(",")
    }
}

/// Python's `str()` of a setting's value.
#[must_use]
pub fn python_str(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Bool(true) => "True".into(),
        Value::Bool(false) => "False".into(),
        Value::Null => "None".into(),
        Value::Number(number) => number
            .as_f64()
            .filter(|_| number.is_f64())
            .map_or_else(|| number.to_string(), crate::yaml::python_repr),
        other => other.to_string(),
    }
}

fn list_of(value: &str) -> Vec<Value> {
    value
        .split(',')
        .map(str::trim)
        .filter(|item| !item.is_empty())
        .map(|item| json!(item))
        .collect()
}

fn pairs_of(value: &str, separator: char) -> Map<String, Value> {
    let mut found = Map::new();
    for item in value.split(',') {
        if let Some((key, value)) = item.split_once(separator) {
            found.insert(key.trim().to_owned(), json!(value.trim()));
        }
    }
    found
}

/// The Docker run options a template's `DOCKER_*` settings name.
#[must_use]
pub fn extract_docker_overrides(settings: &Map<String, Value>) -> Map<String, Value> {
    let mut overrides = Map::new();
    for (key, raw) in settings {
        if !key.starts_with("DOCKER_") {
            continue;
        }
        let value = python_str(raw);
        let value = value.trim();
        if value.is_empty() {
            continue;
        }
        let (name, taken) = match key.as_str() {
            "DOCKER_PRIVILEGED" => ("privileged", json!(value.eq_ignore_ascii_case("true"))),
            "DOCKER_CAP_ADD" => ("cap_add", Value::Array(list_of(value))),
            "DOCKER_CAP_DROP" => ("cap_drop", Value::Array(list_of(value))),
            "DOCKER_SECURITY_OPT" => ("security_opt", Value::Array(list_of(value))),
            "DOCKER_DEVICES" => ("devices", Value::Array(list_of(value))),
            "DOCKER_DNS" => ("dns", Value::Array(list_of(value))),
            "DOCKER_SHM_SIZE" => ("shm_size", json!(value)),
            "DOCKER_MEM_LIMIT" => ("mem_limit", json!(value)),
            "DOCKER_CPU_SHARES" | "DOCKER_NANO_CPUS" => match python_int(value) {
                Some(number) => (
                    if key == "DOCKER_CPU_SHARES" {
                        "cpu_shares"
                    } else {
                        "nano_cpus"
                    },
                    json!(number),
                ),
                None => continue,
            },
            "DOCKER_NETWORK_MODE" => ("network_mode", json!(value)),
            "DOCKER_IPC_MODE" => ("ipc_mode", json!(value)),
            "DOCKER_PID_MODE" => ("pid_mode", json!(value)),
            "DOCKER_GROUP_ADD" => ("group_add", Value::Array(list_of(value))),
            "DOCKER_EXTRA_HOSTS" => ("extra_hosts", Value::Object(pairs_of(value, ':'))),
            "DOCKER_SYSCTLS" => ("sysctls", Value::Object(pairs_of(value, '='))),
            "DOCKER_ULIMITS" => {
                let mut ulimits = Vec::new();
                for item in value.split(',') {
                    let Some((name, limit)) = item.split_once('=') else {
                        continue;
                    };
                    let (soft, hard) = limit.split_once(':').unwrap_or((limit, limit));
                    if let (Some(soft), Some(hard)) = (python_int(soft), python_int(hard)) {
                        ulimits.push(json!({ "Name": name.trim(), "Soft": soft, "Hard": hard }));
                    }
                }
                if ulimits.is_empty() {
                    continue;
                }
                ("ulimits", Value::Array(ulimits))
            }
            "DOCKER_TMPFS" => ("tmpfs", Value::Object(pairs_of(value, ':'))),
            "DOCKER_BIND_MOUNTS" => ("volumes", Value::Array(list_of(value))),
            "DOCKER_ENV" => ("environment", Value::Object(pairs_of(value, '='))),
            _ => continue,
        };
        overrides.insert(name.to_owned(), taken);
    }
    overrides
}

/// Python's `int()` of text.
fn python_int(text: &str) -> Option<i64> {
    let text = text.trim();
    let digits = text.strip_prefix(['+', '-']).unwrap_or(text);
    if digits.is_empty()
        || digits.starts_with('_')
        || digits.ends_with('_')
        || digits.contains("__")
        || !digits.chars().all(|ch| ch.is_ascii_digit() || ch == '_')
    {
        return None;
    }
    text.replace('_', "").parse().ok()
}

/// Store and template Docker options combined: lists (`devices`, `volumes`) joined, the
/// `environment` merged, anything else of the template's in place of the store's.
#[must_use]
pub fn merge_docker_overrides(
    existing: &Value,
    template: &Map<String, Value>,
) -> Map<String, Value> {
    let mut merged = existing.as_object().cloned().unwrap_or_default();
    for (key, value) in template {
        match (merged.get(key), value) {
            (Some(Value::Array(had)), Value::Array(more))
                if matches!(key.as_str(), "devices" | "volumes") =>
            {
                let mut joined = had.clone();
                joined.extend(more.iter().cloned());
                merged.insert(key.clone(), Value::Array(joined));
            }
            (Some(Value::Object(had)), Value::Object(more)) if key == "environment" => {
                let mut joined = had.clone();
                joined.extend(
                    more.iter()
                        .map(|(name, value)| (name.clone(), value.clone())),
                );
                merged.insert(key.clone(), Value::Object(joined));
            }
            _ => {
                merged.insert(key.clone(), value.clone());
            }
        }
    }
    merged
}

/// Lower a launch's CPU and memory to the user's `session_cpus` and `session_memory_mb`.
pub fn cap_resources(overrides: &mut Map<String, Value>, effective: &Map<String, Value>) {
    if let Some(cpus) = effective
        .get("session_cpus")
        .and_then(Value::as_f64)
        .filter(|cpus| *cpus > 0.0)
    {
        #[expect(
            clippy::cast_possible_truncation,
            reason = "Python's int() of the product"
        )]
        let cap = (cpus * 1_000_000_000.0) as i64;
        let asked = overrides
            .get("nano_cpus")
            .and_then(Value::as_i64)
            .filter(|asked| *asked != 0)
            .unwrap_or(cap);
        overrides.insert("nano_cpus".into(), json!(asked.min(cap)));
    }
    if let Some(memory) = effective
        .get("session_memory_mb")
        .and_then(Value::as_f64)
        .filter(|memory| *memory > 0.0)
    {
        #[expect(
            clippy::cast_possible_truncation,
            reason = "Python's int() of the setting"
        )]
        let cap = (memory as i64) * 1024 * 1024;
        let asked = overrides.get("mem_limit").and_then(memory_bytes);
        overrides.insert(
            "mem_limit".into(),
            json!(
                asked
                    .filter(|asked| *asked != 0)
                    .map_or(cap, |asked| asked.min(cap))
            ),
        );
    }
}

/// A Docker memory size (`512m`, `4g`, a byte count) in bytes.
#[must_use]
pub fn memory_bytes(value: &Value) -> Option<i64> {
    if let Some(number) = value.as_f64() {
        #[expect(clippy::cast_possible_truncation, reason = "Python's int()")]
        return Some(number as i64);
    }
    let text = value.as_str()?.trim();
    let unit_at = text
        .find(|ch: char| !(ch.is_ascii_digit() || ch == '.'))
        .unwrap_or(text.len());
    let (number, unit) = text.split_at(unit_at);
    let unit = unit.trim_start().to_lowercase();
    // `512mb` is `512m`, as the engine reads it.
    let scale: i64 = match unit.strip_suffix('b').unwrap_or(&unit) {
        "" => 1,
        "k" => 1024,
        "m" => 1024 * 1024,
        "g" => 1024 * 1024 * 1024,
        "t" => 1024 * 1024 * 1024 * 1024,
        _ => return None,
    };
    let number: f64 = number.parse().ok()?;
    #[expect(
        clippy::cast_precision_loss,
        clippy::cast_possible_truncation,
        reason = "Python's int(float * scale)"
    )]
    Some((number * scale as f64) as i64)
}

/// Whether a value looks like an IANA zone name (`Europe/Berlin`, `UTC`).
#[must_use]
pub fn is_valid_timezone(name: &str) -> bool {
    let valid_part = |part: &str| {
        !part.is_empty()
            && part
                .chars()
                .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '+' | '-'))
    };
    let parts: Vec<&str> = name.split('/').collect();
    !name.is_empty()
        && name.len() <= 64
        && parts.len() <= 3
        && parts.iter().all(|part| valid_part(part))
}

/// The `TZ` of a container: the first candidate that looks like a zone, else the server's own
/// `TZ`, else `Etc/UTC`.
#[must_use]
pub fn resolve_timezone(candidates: &[Option<&str>]) -> String {
    if let Some(found) = candidates
        .iter()
        .flatten()
        .find(|zone| is_valid_timezone(zone))
    {
        return (*found).to_owned();
    }
    std::env::var("TZ")
        .ok()
        .filter(|zone| is_valid_timezone(zone))
        .unwrap_or_else(|| "Etc/UTC".into())
}

/// The session-level environment every container of a session shares.
#[must_use]
pub fn session_base_env(
    settings: &crate::settings::Settings,
    session_id: &str,
    custom_user: &str,
    password: &str,
    master_token: Option<&str>,
    timezone: &str,
) -> Env {
    let mut env = Env::new();
    for (name, value) in [
        ("SUBFOLDER", format!("/{session_id}/")),
        ("PUID", settings.puid.to_string()),
        ("PGID", settings.pgid.to_string()),
        ("CUSTOM_USER", custom_user.to_owned()),
        ("PASSWORD", password.to_owned()),
        ("TZ", resolve_timezone(&[Some(timezone)])),
        ("SELKIES_ALLOWED_ORIGINS", "*".to_owned()),
    ] {
        env.insert(name.into(), json!(value));
    }
    if let Some(master) = master_token {
        env.insert("SELKIES_MASTER_TOKEN".into(), json!(master));
    }
    env
}

/// The autostart script of an application: its custom one first, then the store's cached one.
fn autostart_content(
    app: &Map<String, Value>,
    wayland: bool,
    cache_path: Option<&Path>,
    session_id: &str,
) -> Option<String> {
    let config = &app["provider_config"];
    let name = app["name"].as_str().unwrap_or_default();
    let custom = config
        .get(if wayland {
            "custom_autostart_wayland_script_b64"
        } else {
            "custom_autostart_script_b64"
        })
        .and_then(Value::as_str)
        .filter(|custom| !custom.is_empty());
    let flavour = if wayland { "Wayland " } else { "" };
    if let Some(custom) = custom {
        use base64::Engine as _;
        let kept: String = custom
            .chars()
            .filter(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '+' | '/' | '='))
            .collect();
        match crate::api::STRICT
            .decode(kept)
            .map_err(|error| error.to_string())
            .and_then(|bytes| String::from_utf8(bytes).map_err(|error| error.to_string()))
        {
            Ok(content) => {
                log::info!("[{session_id}] Using custom {flavour}autostart script for '{name}'.");
                return Some(content);
            }
            Err(error) => {
                log::error!(
                    "[{session_id}] Failed to decode custom {flavour}autostart script: {error}"
                );
            }
        }
    }
    if crate::users::truthy(config.get("autostart"))
        && let Some(path) = cache_path
            .filter(|path| std::fs::metadata(path).is_ok_and(|metadata| metadata.len() > 0))
    {
        match std::fs::read_to_string(path) {
            Ok(content) => {
                log::info!(
                    "[{session_id}] Using cached repository {flavour}autostart script for '{name}'."
                );
                return Some(content);
            }
            Err(error) => log::error!(
                "[{session_id}] Failed to read cached {flavour}autostart script: {error}"
            ),
        }
    }
    None
}

/// Write an application's autostart script into a session's home, past any link left there.
pub fn write_autostart(
    app: &Map<String, Value>,
    home: &Path,
    wayland: bool,
    cache_path: Option<&Path>,
    session_id: &str,
) {
    let Some(content) = autostart_content(app, wayland, cache_path, session_id) else {
        return;
    };
    let subdirectory = if wayland {
        ".config/labwc"
    } else {
        ".config/openbox"
    };
    let written = (|| -> Result<(), fsutil::Refusal> {
        let directory = fsutil::safe_join(home, &[subdirectory]).ok_or(fsutil::Refusal::Outside)?;
        let mut builder = std::fs::DirBuilder::new();
        std::os::unix::fs::DirBuilderExt::mode(builder.recursive(true), 0o755);
        builder.create(&directory)?;
        let dir_fd = fsutil::open_directory_within(home, &directory)?;
        match nix::unistd::unlinkat(
            &dir_fd,
            "autostart",
            nix::unistd::UnlinkatFlags::NoRemoveDir,
        ) {
            Ok(()) | Err(nix::errno::Errno::ENOENT) => {}
            Err(errno) => return Err(errno.into()),
        }
        let fd = nix::fcntl::openat(
            &dir_fd,
            "autostart",
            nix::fcntl::OFlag::O_WRONLY
                | nix::fcntl::OFlag::O_CREAT
                | nix::fcntl::OFlag::O_EXCL
                | nix::fcntl::OFlag::O_NOFOLLOW
                | nix::fcntl::OFlag::O_CLOEXEC,
            nix::sys::stat::Mode::from_bits_truncate(0o755),
        )?;
        let mut file = std::fs::File::from(fd);
        std::io::Write::write_all(&mut file, content.as_bytes())?;
        nix::sys::stat::fchmod(&file, nix::sys::stat::Mode::from_bits_truncate(0o755))?;
        Ok(())
    })();
    match written {
        Ok(()) => log::info!("[{session_id}] Wrote autostart script to session storage."),
        Err(error) => log::error!("[{session_id}] Failed to write autostart script: {error}"),
    }
}

/// Everything a provider's launch takes.
#[derive(Clone, Debug)]
pub struct LaunchSpec {
    /// The container's environment.
    pub env: Env,
    /// Server paths to mount, each to `{"bind", "mode"}`.
    pub volumes: Map<String, Value>,
    /// The GPU, or none.
    pub gpu_config: Option<Value>,
    /// The application with its merged `docker_overrides`.
    pub app_config: Map<String, Value>,
    /// What the session was opened with.
    pub launch_context: Value,
    /// The session limits the application's template sets.
    pub limits: Map<String, Value>,
}

/// What [`build_launch_spec`] takes.
pub struct SpecRequest<'a> {
    /// The application, resolved.
    pub app: &'a Map<String, Value>,
    /// Its template, none where it names one that is gone.
    pub template: Option<&'a Map<String, Value>>,
    /// The session.
    pub session_id: &'a str,
    /// The session's own variables.
    pub base_env: Env,
    /// The request's variables, such as `SEALSKIN_URL`.
    pub extra_env: Env,
    /// The locale for `LC_ALL`.
    pub language: Option<&'a str>,
    /// Whether the session runs the Wayland compositor.
    pub wayland: bool,
    /// The GPU, validated.
    pub gpu_config: Option<Value>,
    /// The session's home on the server.
    pub home: Option<&'a Path>,
    /// The shared files on the server.
    pub shared: Option<&'a Path>,
    /// Variables applied last: the account's hardening.
    pub forced_env: Env,
    /// Where the container's home is mounted.
    pub container_config_path: &'a str,
    /// The store's cached autostart script for the session's flavour.
    pub autostart_cache: Option<&'a Path>,
    /// This node's folder of the user's PRoot Apps catalog, and the registry its short names
    /// are tags of.
    pub proot_catalog: Option<(&'a Path, Option<String>)>,
    /// The browser policy's read-only volumes (`browser_policies::Policies::mounts_for`).
    pub policy_volumes: Map<String, Value>,
}

/// The environment, volumes, and Docker options of a launch.
#[must_use]
pub fn build_launch_spec(request: SpecRequest<'_>) -> LaunchSpec {
    let SpecRequest {
        app,
        template,
        session_id,
        base_env,
        extra_env,
        language,
        wayland,
        gpu_config,
        home,
        shared,
        forced_env,
        container_config_path,
        autostart_cache,
        proot_catalog,
        policy_volumes,
    } = request;
    let mut env = base_env;
    if wayland {
        env.insert("PIXELFLUX_WAYLAND".into(), json!("true"));
    } else if !env.contains_key("PIXELFLUX_WAYLAND") {
        env.insert("PIXELFLUX_WAYLAND".into(), json!("false"));
    }
    let mut template_settings = Map::new();
    match template {
        Some(template) => {
            if let Some(settings) = template
                .get("settings")
                .and_then(Value::as_object)
                .filter(|settings| !settings.is_empty())
            {
                template_settings = crate::config_store::migrate_legacy_template_settings(settings);
                for (key, value) in &template_settings {
                    if !RUN_OPTION_PREFIXES
                        .iter()
                        .any(|prefix| key.starts_with(prefix))
                    {
                        env.insert(key.clone(), json!(python_str(value)));
                    }
                }
            }
        }
        None => log::warn!(
            "[{session_id}] Template '{}' not found for app '{}'. Using container defaults.",
            app["app_template"].as_str().unwrap_or_default(),
            app["name"].as_str().unwrap_or_default()
        ),
    }
    let mut app_config = app.clone();
    let config = app_config
        .entry("provider_config")
        .or_insert_with(|| json!({}));
    let mut overrides = merge_docker_overrides(
        config.get("docker_overrides").unwrap_or(&Value::Null),
        &extract_docker_overrides(&template_settings),
    );
    if let Some(Value::Object(variables)) = overrides.shift_remove("environment") {
        for (key, value) in variables {
            env.insert(key, json!(python_str(&value)));
        }
    }
    if let Value::Object(config) = config {
        config.insert("docker_overrides".into(), Value::Object(overrides));
        let pod_template = template_settings
            .get("KUBERNETES_POD_TEMPLATE")
            .map(python_str)
            .unwrap_or_default();
        if !pod_template.trim().is_empty()
            && !template_settings["KUBERNETES_POD_TEMPLATE"].is_null()
        {
            config.insert("pod_template".into(), json!(pod_template.trim()));
        }
        let overlay = template_settings
            .get("KUBERNETES_POD_OVERLAY")
            .filter(|overlay| !overlay.is_null())
            .map(python_str)
            .unwrap_or_default();
        if !overlay.trim().is_empty() {
            config.insert("pod_overlay".into(), json!(overlay));
        }
    }
    for (key, value) in extra_env {
        env.insert(key, value);
    }
    let launch_context = env
        .get("SEALSKIN_URL")
        .map_or(Value::Null, |url| json!({ "type": "url", "value": url }));
    if let Some(language) =
        language.filter(|language| !language.is_empty() && language.to_lowercase() != "en_us.utf-8")
    {
        env.insert("LC_ALL".into(), json!(language));
    }
    for item in app["provider_config"]["env"]
        .as_array()
        .into_iter()
        .flatten()
    {
        if let (Some(name), Some(value)) = (item["name"].as_str(), item.get("value")) {
            env.insert(name.to_owned(), json!(python_str(value)));
        }
    }
    if !forced_env.is_empty() {
        if forced_env.get("HARDEN_OPENBOX").and_then(Value::as_str) == Some("true") {
            let buttons = hardened_window_buttons(&env);
            env.insert("SELKIES_WM_BUTTONS".into(), json!(buttons));
        }
        for (key, value) in forced_env {
            env.insert(key, value);
        }
    }
    // The container would read such a name up to its `=`, past every check of the whole: a template
    // may hold one from before it was refused.
    env.retain(|name, _| {
        let whole = !name.is_empty() && !name.contains(['=', '\0']);
        if !whole {
            log::warn!("[{session_id}] Ignoring {name:?}, which names no variable.");
        }
        whole
    });
    if let Some(gpu) = &gpu_config {
        let device = gpu["device"].as_str().unwrap_or_default();
        if device.starts_with("/dev/") && (gpu["type"] == "dri3" || wayland) {
            env.insert("DRI_NODE".into(), json!(device));
            env.insert("DRINODE".into(), json!(device));
            // The images give their user the group of a node they find under `/dev/dri`. They miss
            // one the engine binds there, as it does in a user namespace, unless it is named here.
            env.entry("ATTACHED_DEVICES_PERMS").or_insert(json!(device));
        }
    }
    if let Some(home) = home {
        write_autostart(app, home, wayland, autostart_cache, session_id);
    }
    let mut volumes = Map::new();
    if let Some(home) = home {
        volumes.insert(
            home.to_string_lossy().into_owned(),
            json!({ "bind": container_config_path, "mode": "rw" }),
        );
    }
    if let Some(shared) = shared {
        let mut builder = std::fs::DirBuilder::new();
        std::os::unix::fs::DirBuilderExt::mode(builder.recursive(true), 0o755);
        let _ = builder.create(shared);
        if let Some(files) = home.and_then(|home| fsutil::safe_join(home, &["Desktop", "files"])) {
            let _ = builder.create(files);
        }
        volumes.insert(
            shared.to_string_lossy().into_owned(),
            json!({ "bind": format!("{}/Desktop/files", container_config_path.trim_end_matches('/')), "mode": "rw" }),
        );
    }
    if let Some((catalog, repo)) = proot_catalog {
        // proot-apps installs from the folder PA_REPO_FOLDER names and reaches no registry.
        let mount = crate::prootapps::MOUNT_PATH;
        volumes.insert(
            catalog.to_string_lossy().into_owned(),
            json!({ "bind": mount, "mode": "ro" }),
        );
        env.insert("PA_REPO_FOLDER".into(), json!(mount));
        // proot-apps expands a short name to an image of its built-in remote unless told the catalog's.
        if let Some(repo) = repo {
            env.insert("PA_DEFAULT_REPO".into(), json!(repo));
        }
    }
    volumes.extend(policy_volumes);
    LaunchSpec {
        env,
        volumes,
        gpu_config,
        app_config,
        launch_context,
        limits: template
            .map(|template| crate::config_store::template_limits(template, ""))
            .unwrap_or_default(),
    }
}

/// The kinds of GPU and how a launch names them.
pub const GPU_KINDS: [(&str, &str); 2] = [("nvidia", "NVIDIA"), ("dri3", "Intel/AMD")];

/// Whether an application renders on a GPU of a kind.
#[must_use]
pub fn supports_gpu(app: &Map<String, Value>, kind: &str) -> bool {
    let config = &app["provider_config"];
    (kind == "nvidia" && crate::users::truthy(config.get("nvidia_support")))
        || (kind == "dri3" && crate::users::truthy(config.get("dri3_support")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hardening_forces_its_variables_and_keeps_the_window_buttons_strict() {
        let effective = json!({ "harden_openbox": true })
            .as_object()
            .cloned()
            .unwrap_or_default();
        let forced = hardening_env(&effective);
        assert_eq!(forced["HARDEN_OPENBOX"], "true");
        assert!(!forced.contains_key("HARDEN_DESKTOP"));
        let env = |pairs: Value| pairs.as_object().cloned().unwrap_or_default();
        assert_eq!(
            hardened_window_buttons(&env(json!({}))),
            "minimize,maximize"
        );
        assert_eq!(
            hardened_window_buttons(&env(json!({ "SELKIES_WM_BUTTONS": "close" }))),
            "none"
        );
        assert_eq!(
            hardened_window_buttons(&env(json!({ "DISABLE_WINDOW_BUTTONS": "True" }))),
            "none"
        );
        assert_eq!(
            hardened_window_buttons(&env(json!({ "SELKIES_WM_BUTTONS": " Maximize ,close" }))),
            "maximize"
        );
    }

    #[test]
    fn template_settings_become_docker_options() {
        let settings = json!({
            "DOCKER_PRIVILEGED": "TRUE",
            "DOCKER_CAP_ADD": "SYS_ADMIN, NET_ADMIN,",
            "DOCKER_CPU_SHARES": "x",
            "DOCKER_NANO_CPUS": 5,
            "DOCKER_EXTRA_HOSTS": "a:1.2.3.4,b",
            "DOCKER_ULIMITS": "nofile=1024:2048,core=0,bad",
            "DOCKER_ENV": "A=1,B=x=y",
            "DOCKER_SHM_SIZE": "",
            "OTHER": "kept out",
        });
        let overrides = extract_docker_overrides(settings.as_object().expect("an object"));
        assert_eq!(
            Value::Object(overrides),
            json!({
                "privileged": true,
                "cap_add": ["SYS_ADMIN", "NET_ADMIN"],
                "nano_cpus": 5,
                "extra_hosts": { "a": "1.2.3.4" },
                "ulimits": [{ "Name": "nofile", "Soft": 1024, "Hard": 2048 }, { "Name": "core", "Soft": 0, "Hard": 0 }],
                "environment": { "A": "1", "B": "x=y" },
            })
        );
        let merged = merge_docker_overrides(
            &json!({ "devices": ["/dev/a"], "environment": { "A": "0", "C": "3" }, "privileged": false }),
            json!({ "devices": ["/dev/b"], "environment": { "A": "1" }, "privileged": true })
                .as_object()
                .expect("an object"),
        );
        assert_eq!(
            Value::Object(merged),
            json!({ "devices": ["/dev/a", "/dev/b"], "environment": { "A": "1", "C": "3" }, "privileged": true })
        );
    }

    #[test]
    fn resources_are_capped_to_the_account() {
        let effective = json!({ "session_cpus": 1.5, "session_memory_mb": 512 })
            .as_object()
            .cloned()
            .unwrap_or_default();
        let mut overrides = json!({ "nano_cpus": 4_000_000_000_i64, "mem_limit": "256m" })
            .as_object()
            .cloned()
            .unwrap_or_default();
        cap_resources(&mut overrides, &effective);
        assert_eq!(overrides["nano_cpus"], 1_500_000_000_i64);
        assert_eq!(overrides["mem_limit"], 268_435_456);
        let mut none = Map::new();
        cap_resources(&mut none, &effective);
        assert_eq!(none["mem_limit"], 536_870_912);
    }

    #[test]
    fn a_timezone_is_the_first_that_looks_like_one() {
        assert!(is_valid_timezone("America/Argentina/Buenos_Aires"));
        assert!(
            !is_valid_timezone("a/b/c/d") && !is_valid_timezone("../etc") && !is_valid_timezone("")
        );
        assert_eq!(
            resolve_timezone(&[Some("bad zone"), Some("Europe/Berlin")]),
            "Europe/Berlin"
        );
    }

    fn app() -> Map<String, Value> {
        json!({
            "id": "firefox", "name": "Firefox", "app_template": "Default",
            "provider_config": {
                "image": "img:latest", "port": 3000, "nvidia_support": false, "dri3_support": true,
                "env": [{"name": "APP_ENV", "value": "1"}],
                "docker_overrides": {"devices": ["/dev/snd"]},
            },
        })
        .as_object()
        .cloned()
        .unwrap_or_default()
    }

    fn template(settings: Value) -> Map<String, Value> {
        json!({ "name": "Default", "settings": settings })
            .as_object()
            .cloned()
            .unwrap_or_default()
    }

    fn base() -> Env {
        let settings = crate::settings::Settings::read(|_| None);
        session_base_env(
            &settings,
            "sess",
            "u",
            &crate::catalog::random_uuid(),
            None,
            "Etc/UTC",
        )
    }

    #[test]
    fn a_spec_holds_the_environment_volumes_and_overrides() {
        let tree = tempfile::tempdir().expect("a directory");
        let (home, shared) = (tree.path().join("home"), tree.path().join("shared"));
        std::fs::create_dir_all(&home).expect("a home");
        let template = template(
            json!({ "TITLE": "Hi", "DOCKER_DEVICES": "/dev/dri/renderD128", "DOCKER_SHM_SIZE": "2g" }),
        );
        let app = app();
        let mut extra = Env::new();
        extra.insert("SEALSKIN_URL".into(), json!("https://example.com"));
        let spec = build_launch_spec(SpecRequest {
            app: &app,
            template: Some(&template),
            session_id: "sess",
            base_env: base(),
            extra_env: extra,
            language: Some("de_DE.UTF-8"),
            wayland: true,
            gpu_config: Some(json!({ "type": "dri3", "device": "/dev/dri/renderD128" })),
            home: Some(&home),
            shared: Some(&shared),
            forced_env: Env::new(),
            container_config_path: "/config",
            autostart_cache: None,
            proot_catalog: None,
            policy_volumes: Map::new(),
        });
        assert_eq!(spec.env["SUBFOLDER"], "/sess/");
        assert_eq!(spec.env["PIXELFLUX_WAYLAND"], "true");
        assert_eq!(spec.env["TITLE"], "Hi");
        assert!(!spec.env.contains_key("DOCKER_DEVICES"));
        assert_eq!(spec.env["LC_ALL"], "de_DE.UTF-8");
        assert_eq!(spec.env["APP_ENV"], "1");
        assert_eq!(spec.env["DRI_NODE"], "/dev/dri/renderD128");
        assert_eq!(
            spec.launch_context,
            json!({ "type": "url", "value": "https://example.com" })
        );
        let overrides = &spec.app_config["provider_config"]["docker_overrides"];
        assert_eq!(
            overrides["devices"],
            json!(["/dev/snd", "/dev/dri/renderD128"])
        );
        assert_eq!(overrides["shm_size"], "2g");
        let mounted: Vec<&String> = spec.volumes.keys().collect();
        assert_eq!(
            mounted,
            [
                &home.to_string_lossy().into_owned(),
                &shared.to_string_lossy().into_owned()
            ]
        );
        assert!(home.join("Desktop/files").is_dir());
    }

    #[test]
    fn a_render_node_is_named_to_the_image_unless_the_template_or_the_app_names_devices() {
        let own = json!("/dev/ttyUSB0");
        for (settings, variables, named) in [
            (json!({}), json!([]), "/dev/dri/renderD128"),
            (
                json!({ "ATTACHED_DEVICES_PERMS": own }),
                json!([]),
                "/dev/ttyUSB0",
            ),
            (
                json!({}),
                json!([{ "name": "ATTACHED_DEVICES_PERMS", "value": own }]),
                "/dev/ttyUSB0",
            ),
        ] {
            let mut app = app();
            app["provider_config"]["env"] = variables;
            let spec = build_launch_spec(SpecRequest {
                app: &app,
                template: Some(&template(settings)),
                session_id: "sess",
                base_env: base(),
                extra_env: Env::new(),
                language: None,
                wayland: false,
                gpu_config: Some(json!({ "type": "dri3", "device": "/dev/dri/renderD128" })),
                home: None,
                shared: None,
                forced_env: Env::new(),
                container_config_path: "/config",
                autostart_cache: None,
                proot_catalog: None,
                policy_volumes: Map::new(),
            });
            assert_eq!(spec.env["ATTACHED_DEVICES_PERMS"], named);
        }
    }

    #[test]
    fn docker_env_joins_the_session_environment() {
        let tree = tempfile::tempdir().expect("a directory");
        let template = template(json!({
            "DOCKER_ENV": "EXTRA=1,APP_ENV=template", "DOCKER_BIND_MOUNTS": "/srv:/srv:ro",
            "BASH_ENV=/config/x": "", "": "x",
        }));
        let app = app();
        let base_env = base();
        let password = base_env["PASSWORD"].clone();
        let spec = build_launch_spec(SpecRequest {
            app: &app,
            template: Some(&template),
            session_id: "sess",
            base_env,
            extra_env: Env::new(),
            language: None,
            wayland: false,
            gpu_config: Some(json!({ "type": "nvidia", "device": "nvidia.com/gpu" })),
            home: Some(tree.path()),
            shared: None,
            forced_env: Env::new(),
            container_config_path: "/config",
            autostart_cache: None,
            proot_catalog: None,
            policy_volumes: Map::new(),
        });
        assert_eq!(
            (spec.env["EXTRA"].as_str(), &spec.env["PASSWORD"]),
            (Some("1"), &password)
        );
        assert_eq!(
            spec.env["APP_ENV"], "1",
            "the application's own variable comes after the template's"
        );
        assert!(!spec.env.contains_key("DRI_NODE"));
        assert!(
            spec.env
                .keys()
                .all(|name| !name.is_empty() && !name.contains('='))
        );
        let overrides = &spec.app_config["provider_config"]["docker_overrides"];
        assert!(overrides.get("environment").is_none());
        assert_eq!(overrides["volumes"], json!(["/srv:/srv:ro"]));
        assert_eq!(spec.volumes.len(), 1);
    }

    #[test]
    fn forced_variables_win_and_legacy_keys_are_made_current() {
        let template = template(json!({
            "HARDEN_DESKTOP": "false",
            "SELKIES_FILE_TRANSFERS": "upload,download",
            "SELKIES_WM_KEYBINDS": "true",
            "SELKIES_WM_BUTTONS": "minimize,close",
            "SELKIES_H264_CRF": "10-40",
            "SELKIES_CLIPBOARD_IN_ENABLED": "false",
        }));
        let mut app = app();
        app["provider_config"]["env"] = json!([{ "name": "HARDEN_OPENBOX", "value": "false" }]);
        let effective = json!({ "harden_container": true, "harden_openbox": true })
            .as_object()
            .cloned()
            .unwrap_or_default();
        let spec = build_launch_spec(SpecRequest {
            app: &app,
            template: Some(&template),
            session_id: "sess",
            base_env: base(),
            extra_env: Env::new(),
            language: None,
            wayland: true,
            gpu_config: None,
            home: None,
            shared: None,
            forced_env: hardening_env(&effective),
            container_config_path: "/config",
            autostart_cache: None,
            proot_catalog: None,
            policy_volumes: Map::new(),
        });
        for (name, value) in [
            ("HARDEN_DESKTOP", "true"),
            ("HARDEN_OPENBOX", "true"),
            ("SELKIES_FILE_TRANSFERS", ""),
            ("SELKIES_WM_KEYBINDS", "false"),
            ("SELKIES_WM_BUTTONS", "minimize"),
            ("SELKIES_VIDEO_CRF", "10-40"),
            ("SELKIES_ENABLE_CLIPBOARD", "out"),
        ] {
            assert_eq!(spec.env[name], value, "{name}");
        }
        assert!(
            !spec.env.contains_key("SELKIES_H264_CRF")
                && !spec.env.contains_key("SELKIES_CLIPBOARD_IN_ENABLED")
        );
    }

    #[test]
    fn an_autostart_script_is_written_past_a_link_in_the_home() {
        let tree = tempfile::tempdir().expect("a directory");
        let home = tree.path().join("home");
        let outside = tree.path().join("outside");
        std::fs::create_dir_all(home.join(".config/labwc")).expect("a home");
        std::os::unix::fs::symlink(&outside, home.join(".config/labwc/autostart")).expect("a link");
        let mut app = app();
        app["provider_config"]["custom_autostart_wayland_script_b64"] = json!("IyEvYmluL3NoCg==");
        write_autostart(&app, &home, true, None, "sess");
        let written = home.join(".config/labwc/autostart");
        assert_eq!(
            std::fs::read_to_string(&written).ok().as_deref(),
            Some("#!/bin/sh\n")
        );
        assert!(
            !std::fs::symlink_metadata(&written)
                .expect("written")
                .file_type()
                .is_symlink()
        );
        assert!(!outside.exists());
    }

    #[test]
    fn a_catalog_and_a_policy_are_mounted_read_only() {
        let tree = tempfile::tempdir().expect("a directory");
        let catalog = tree.path().join("catalog");
        let app = app();
        let mut policy_volumes = Map::new();
        policy_volumes.insert(
            "/srv/policies/p/chromium.json".into(),
            json!({ "bind": "/etc/chromium/policies/managed/sealskin.json", "mode": "ro" }),
        );
        let spec = build_launch_spec(SpecRequest {
            app: &app,
            template: None,
            session_id: "sess",
            base_env: base(),
            extra_env: Env::new(),
            language: None,
            wayland: false,
            gpu_config: None,
            home: None,
            shared: None,
            forced_env: Env::new(),
            container_config_path: "/config",
            autostart_cache: None,
            proot_catalog: Some((&catalog, Some("ghcr.io/linuxserver/proot-apps".into()))),
            policy_volumes,
        });
        assert_eq!(spec.env["PA_REPO_FOLDER"], "/mnt/proot-apps");
        assert_eq!(
            spec.env["PA_DEFAULT_REPO"],
            "ghcr.io/linuxserver/proot-apps"
        );
        assert_eq!(
            Value::Object(spec.volumes),
            json!({
                catalog.to_string_lossy(): { "bind": "/mnt/proot-apps", "mode": "ro" },
                "/srv/policies/p/chromium.json": { "bind": "/etc/chromium/policies/managed/sealskin.json", "mode": "ro" },
            })
        );
    }

    #[test]
    fn a_memory_limit_is_read_with_its_unit_in_either_form() {
        for (asked, bytes) in [
            (json!("512m"), Some(512 << 20)),
            (json!("512mb"), Some(512 << 20)),
            (json!("1.5 GB"), Some(3 << 29)),
            (json!("1024b"), Some(1024)),
            (json!(1024), Some(1024)),
            (json!("lots"), None),
        ] {
            assert_eq!(memory_bytes(&asked), bytes, "{asked}");
        }
        let account = json!({ "session_memory_mb": 2048 });
        let mut overrides = Map::new();
        overrides.insert("mem_limit".into(), json!("512MB"));
        cap_resources(&mut overrides, account.as_object().expect("an object"));
        assert_eq!(overrides["mem_limit"], json!(512 << 20));
    }

    #[test]
    fn session_resources_are_capped_below_what_the_app_asks() {
        let settings = |value: Value| value.as_object().cloned().unwrap_or_default();
        let mut overrides = settings(json!({ "mem_limit": "8g", "nano_cpus": 6_000_000_000_i64 }));
        cap_resources(
            &mut overrides,
            &settings(json!({ "session_cpus": 2, "session_memory_mb": 4096 })),
        );
        assert_eq!(
            Value::Object(overrides),
            json!({ "mem_limit": 4096_i64 * 1024 * 1024, "nano_cpus": 2_000_000_000_i64 })
        );
        let mut small = settings(json!({ "mem_limit": "512m" }));
        cap_resources(
            &mut small,
            &settings(json!({ "session_cpus": -1, "session_memory_mb": 4096 })),
        );
        assert_eq!(
            Value::Object(small),
            json!({ "mem_limit": 512_i64 * 1024 * 1024 })
        );
    }

    /// A spec of [`app`] under the template settings `settings`, launched plainly.
    fn plain_spec(app: &Map<String, Value>, settings: Value) -> LaunchSpec {
        let home = tempfile::tempdir().expect("a directory");
        let template = template(settings);
        build_launch_spec(SpecRequest {
            app,
            template: Some(&template),
            session_id: "sess",
            base_env: base(),
            extra_env: Env::new(),
            language: None,
            wayland: false,
            gpu_config: None,
            home: Some(home.path()),
            shared: None,
            forced_env: Env::new(),
            container_config_path: "/config",
            autostart_cache: None,
            proot_catalog: None,
            policy_volumes: Map::new(),
        })
    }

    #[test]
    fn a_template_names_the_session_pod_template_outside_the_environment() {
        for (value, expected) in [(" cad-workstation ", Some("cad-workstation")), ("", None)] {
            let spec = plain_spec(
                &app(),
                json!({ "TITLE": "Hi", "KUBERNETES_POD_TEMPLATE": value }),
            );
            assert_eq!(spec.env["TITLE"], "Hi");
            assert!(!spec.env.contains_key("KUBERNETES_POD_TEMPLATE"));
            assert_eq!(
                spec.app_config["provider_config"].get("pod_template"),
                expected.map(|name| json!(name)).as_ref()
            );
        }
        let overlay = "spec:\n  runtimeClassName: gvisor\n";
        for (value, expected) in [(overlay, Some(overlay)), (" \n", None)] {
            let spec = plain_spec(&app(), json!({ "KUBERNETES_POD_OVERLAY": value }));
            assert!(!spec.env.contains_key("KUBERNETES_POD_OVERLAY"));
            assert_eq!(
                spec.app_config["provider_config"].get("pod_overlay"),
                expected.map(|text| json!(text)).as_ref()
            );
        }
        // Nor does a store entry carry one in: only the template's setting reaches the provider.
        let Value::Object(entry) = json!({
            "id": "app-1", "name": "Firefox", "logo": "x", "url": "x", "source": "Test Store",
            "source_app_id": "firefox", "provider": "docker", "home_directories": true,
            "users": ["all"], "groups": [], "app_template": "Default",
            "provider_config": {
                "image": "img:latest", "port": 3000, "nvidia_support": false, "dri3_support": true,
                "type": "browser", "url_support": true, "open_support": false, "extensions": [],
                "env": [{"name": "APP_ENV", "value": "1"}], "docker_overrides": {"devices": ["/dev/snd"]},
                "pod_overlay": "spec: {serviceAccountName: sealskin}", "pod_template": "sealskin-session",
            },
        }) else {
            unreachable!("an object")
        };
        let entry = crate::catalog::installed(entry).expect("an installed app");
        let spec = plain_spec(&entry, json!({}));
        let config = &spec.app_config["provider_config"];
        assert!(config.get("pod_overlay").is_none() && config.get("pod_template").is_none());
    }

    #[test]
    fn resolve_timezone_prefers_valid_client_zone() {
        for zone in [
            "America/New_York",
            "UTC",
            "America/Argentina/Buenos_Aires",
            "Etc/GMT+5",
        ] {
            assert_eq!(resolve_timezone(&[Some(zone)]), zone);
        }
    }

    /// The process's `TZ`, which the fallbacks read, set by one test at a time.
    fn with_tz<T>(tz: Option<&str>, body: impl FnOnce() -> T) -> T {
        static TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let _turn = TURN
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        // SAFETY: the tests that read `TZ` take turns under `TURN`, and nothing else reads it.
        unsafe {
            match tz {
                Some(tz) => std::env::set_var("TZ", tz),
                None => std::env::remove_var("TZ"),
            }
        }
        body()
    }

    #[test]
    fn resolve_timezone_falls_back_through_candidates() {
        with_tz(Some("Europe/Berlin"), || {
            assert_eq!(resolve_timezone(&[None, Some("Asia/Tokyo")]), "Asia/Tokyo");
            assert_eq!(
                resolve_timezone(&[Some("not a zone"), Some("Asia/Tokyo")]),
                "Asia/Tokyo"
            );
            assert_eq!(resolve_timezone(&[None]), "Europe/Berlin");
            assert_eq!(resolve_timezone(&[Some("../etc/passwd")]), "Europe/Berlin");
            assert_eq!(resolve_timezone(&[Some(&"A".repeat(65))]), "Europe/Berlin");
        });
        with_tz(Some(":/etc/localtime"), || {
            assert_eq!(resolve_timezone(&[None]), "Etc/UTC");
        });
        with_tz(None, || {
            assert_eq!(resolve_timezone(&[None]), "Etc/UTC");
            assert_eq!(resolve_timezone(&[]), "Etc/UTC");
        });
    }

    #[test]
    fn session_base_env_timezone() {
        let settings = crate::settings::Settings::read(|_| None);
        let tz = |zone: &str| session_base_env(&settings, "s", "u", "p", None, zone)["TZ"].clone();
        with_tz(None, || {
            assert_eq!(tz(""), "Etc/UTC");
            assert_eq!(tz("Australia/Sydney"), "Australia/Sydney");
            assert_eq!(tz("bogus zone"), "Etc/UTC");
        });
    }

    #[test]
    fn hardening_env_from_user_settings() {
        let settings = |value: Value| value.as_object().cloned().unwrap_or_default();
        assert!(hardening_env(&Map::new()).is_empty());
        assert!(
            hardening_env(&settings(
                json!({ "harden_container": false, "harden_openbox": false })
            ))
            .is_empty()
        );
        let container: Env = HARDENING_ENV[0]
            .1
            .iter()
            .map(|(name, value)| ((*name).to_owned(), json!(value)))
            .collect();
        assert_eq!(
            hardening_env(&settings(json!({ "harden_container": true }))),
            container
        );
        let both = hardening_env(&settings(
            json!({ "harden_container": true, "harden_openbox": true }),
        ));
        assert_eq!(both["HARDEN_DESKTOP"], "true");
        assert_eq!(both["HARDEN_OPENBOX"], "true");
        assert_eq!(both["SELKIES_FILE_TRANSFERS"], "");
        assert_eq!(both["SELKIES_WM_KEYBINDS"], "false");
    }

    #[test]
    fn hardened_window_buttons_drop_close_only() {
        let env = |pairs: Value| pairs.as_object().cloned().unwrap_or_default();
        for (given, kept) in [
            (json!({}), "minimize,maximize"),
            (
                json!({ "SELKIES_WM_BUTTONS": "close,maximize" }),
                "maximize",
            ),
            (json!({ "SELKIES_WM_BUTTONS": "close" }), "none"),
            (json!({ "SELKIES_WM_BUTTONS": "none" }), "none"),
            (json!({ "DISABLE_WINDOW_BUTTONS": "true" }), "none"),
        ] {
            assert_eq!(
                hardened_window_buttons(&env(given.clone())),
                kept,
                "{given}"
            );
        }
    }
}
