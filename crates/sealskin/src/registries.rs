// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Image references, their mirrors, and the registry credentials of the node's Docker
//! `config.json` (`registry_auth_path`), as the Python server's `registries` reads them.
//!
//! `image_mirrors` names a mirror per upstream registry (`lscr.io=registry.example/lscr`): every
//! pull goes through [`mirror`], records keep the upstream name, and the credential looked up is
//! the mirror's. The file is read at every use, so a rotated credential needs no restart.
//!
//! Where the file has no credential for a pull, the Docker SDK the Python server drives reads
//! its own client configuration, and so does this server ([`ClientConfig`]): `$DOCKER_CONFIG/
//! config.json`, else `~/.docker/config.json`, else the legacy `~/.dockercfg`, with its `auths`,
//! and a credential helper (`credsStore`, `credHelpers`) run as `docker-credential-<name>`. A pull
//! sends the credential for its registry ([`pull_header`]) and a build every credential
//! ([`build_header`]), each encoded as the SDK encodes them.

pub mod distribution;

use std::collections::HashMap;
use std::path::PathBuf;

use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, URL_SAFE};
use serde_json::{Map, Value, json};

/// The host Docker Hub's images are pulled from.
pub const DOCKER_HUB: &str = "registry-1.docker.io";
const HUB_NAMES: [&str; 3] = ["docker.io", "index.docker.io", DOCKER_HUB];

/// An image reference split into registry host, repository, and tag or digest; a reference
/// without a host is Docker Hub's, with `library/` before a single-segment name.
#[must_use]
pub fn split_reference(image: &str) -> (String, String, String) {
    let (name, digest) = image.split_once('@').unwrap_or((image, ""));
    let (first, rest) = name.split_once('/').unwrap_or((name, ""));
    let (mut registry, mut repository) = if !rest.is_empty()
        && (first.contains('.') || first.contains(':') || first == "localhost")
    {
        (first.to_owned(), rest.to_owned())
    } else {
        let repository = if name.contains('/') {
            name.to_owned()
        } else {
            format!("library/{name}")
        };
        (DOCKER_HUB.to_owned(), repository)
    };
    if HUB_NAMES.contains(&registry.as_str()) {
        DOCKER_HUB.clone_into(&mut registry);
    }
    if !digest.is_empty() {
        return (registry, repository_of(&repository), digest.to_owned());
    }
    let last = repository.rsplit('/').next().unwrap_or_default();
    if last.contains(':') {
        let at = repository.rfind(':').unwrap_or(repository.len());
        let tag = repository[at + 1..].to_owned();
        repository.truncate(at);
        return (registry, repository, tag);
    }
    (registry, repository, "latest".to_owned())
}

/// An image reference without its tag or digest.
#[must_use]
pub fn repository_of(image: &str) -> String {
    let name = image.split('@').next().unwrap_or_default();
    if name.rsplit('/').next().unwrap_or_default().contains(':') {
        name.rsplit_once(':')
            .map_or(name, |(repository, _)| repository)
            .to_owned()
    } else {
        name.to_owned()
    }
}

fn mirrors(image_mirrors: &str) -> HashMap<String, String> {
    let mut found = HashMap::new();
    for item in image_mirrors.split(',') {
        let (upstream, replacement) = item.trim().split_once('=').unwrap_or((item.trim(), ""));
        let upstream = upstream.trim().to_lowercase();
        let replacement = replacement.trim().trim_matches('/');
        if upstream.is_empty() || replacement.is_empty() {
            continue;
        }
        let upstream = if HUB_NAMES.contains(&upstream.as_str()) {
            DOCKER_HUB.to_owned()
        } else {
            upstream
        };
        found.insert(upstream, replacement.to_owned());
    }
    found
}

/// The reference an image is pulled by: its mirror's when `image_mirrors` names one.
#[must_use]
pub fn mirror(image: &str, image_mirrors: &str) -> String {
    let mirrors = mirrors(image_mirrors);
    if mirrors.is_empty() {
        return image.to_owned();
    }
    let (registry, repository, reference) = split_reference(image);
    let Some(replacement) = mirrors.get(&registry) else {
        return image.to_owned();
    };
    let separator = if reference.starts_with("sha256:") {
        '@'
    } else {
        ':'
    };
    format!("{replacement}/{repository}{separator}{reference}")
}

fn host_of(key: &str) -> String {
    let key = key.trim();
    let key = key
        .strip_prefix("https://")
        .or_else(|| key.strip_prefix("http://"))
        .unwrap_or(key);
    let host = key.split('/').next().unwrap_or_default().to_lowercase();
    if HUB_NAMES.contains(&host.as_str()) {
        DOCKER_HUB.to_owned()
    } else {
        host
    }
}

/// The username and password per registry host of a Docker `config.json` document; entries that
/// name a credential helper or hold a token only are passed over.
#[must_use]
pub fn parse_docker_config(document: &Value) -> HashMap<String, (String, String)> {
    let mut auths = HashMap::new();
    for (key, entry) in document["auths"].as_object().into_iter().flatten() {
        let text = |name: &str| entry.get(name).and_then(Value::as_str).map(str::to_owned);
        let (mut username, mut password) = (text("username"), text("password"));
        if let Some(auth) = text("auth").filter(|auth| !auth.is_empty()) {
            let Some(decoded) = STANDARD
                .decode(auth)
                .ok()
                .and_then(|bytes| String::from_utf8(bytes).ok())
            else {
                continue;
            };
            let (user, pass) = decoded.split_once(':').unwrap_or((&decoded, ""));
            (username, password) = (Some(user.to_owned()), Some(pass.to_owned()));
        }
        if let (Some(username), Some(password)) = (username, password) {
            auths.insert(host_of(key), (username, password));
        }
    }
    auths
}

/// Registry credentials by host: a username and password each.
pub type Auths = HashMap<String, (String, String)>;

/// The text of a Docker configuration file, none where there is none or it cannot be read.
fn read_config(path: &std::path::Path) -> Option<String> {
    match std::fs::read_to_string(path) {
        Ok(text) => Some(text),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => {
            log::warn!(
                "Registry credentials not read from {}: {error}",
                path.display()
            );
            None
        }
    }
}

/// The credentials of the node's registry file, none without one.
fn file_auths(path: &str) -> Auths {
    let Some(text) = read_config(std::path::Path::new(path)) else {
        return Auths::new();
    };
    match serde_json::from_str::<Value>(&text) {
        Ok(document) => {
            if document.get("credsStore").is_some() || document.get("credHelpers").is_some() {
                log::warn!(
                    "{path} names a credential helper, which this server cannot run; only its `auths` serve."
                );
            }
            parse_docker_config(&document)
        }
        Err(error) => {
            log::warn!("Registry credentials not read from {path}: {error}");
            Auths::new()
        }
    }
}

/// Every registry credential this node holds, as the Python server's `registry_auths` gathers
/// them: `backend`'s (a Kubernetes provider's pull secrets; none on Docker) with the node's file's
/// over them. Whoever sends one sends it to its own registry alone: a redirect to another origin
/// is followed without it.
#[must_use]
pub fn registry_auths(backend: Auths, registry_auth_path: &str) -> Auths {
    let mut auths = backend;
    auths.extend(file_auths(registry_auth_path));
    auths
}

/// The credential of `registry` (a host, or a key as a configuration writes it) among `auths`.
#[must_use]
pub fn credential(registry: &str, auths: &Auths) -> Option<(String, String)> {
    auths.get(&host_of(registry)).cloned()
}

/// The `auth_config` the Docker SDK pulls `reference` with: the node's credentials, which on Docker
/// are the file's alone.
#[must_use]
pub fn docker_auth(reference: &str, registry_auth_path: &str) -> Option<(String, String)> {
    let (registry, _, _) = split_reference(reference);
    credential(&registry, &registry_auths(Auths::new(), registry_auth_path))
}

/// Docker Hub as the SDK names it in its configuration.
const INDEX_NAME: &str = "docker.io";
/// Docker Hub's key in a configuration and with a credential helper.
const INDEX_URL: &str = "https://index.docker.io/v1/";
/// What a credential helper answers for a user that holds an identity token.
const TOKEN_USERNAME: &str = "<token>";

/// The SDK's `convert_to_hostname`.
fn hostname(url: &str) -> &str {
    let url = url.strip_prefix("http://").unwrap_or(url);
    let url = url.strip_prefix("https://").unwrap_or(url);
    url.split('/').next().unwrap_or_default()
}

/// The SDK's `resolve_index_name`.
fn index_name(name: &str) -> &str {
    match hostname(name) {
        "index.docker.io" => INDEX_NAME,
        host => host,
    }
}

/// The registry the SDK asks credentials of for a repository (`resolve_repository_name`).
#[must_use]
pub fn registry_of(repository: &str) -> String {
    match repository.split_once('/') {
        Some((first, _)) if first.contains('.') || first.contains(':') || first == "localhost" => {
            index_name(first).to_owned()
        }
        _ => INDEX_NAME.to_owned(),
    }
}

/// The SDK's `encode_header`: `json.dumps` of the value, URL-safe base64.
#[must_use]
pub fn encode_header(value: &Value) -> String {
    URL_SAFE.encode(crate::audit::python_dumps(value, false))
}

/// The SDK's client configuration (`AuthConfig`): credentials by registry, and the credential
/// helpers it names.
#[derive(Debug, Default)]
pub struct ClientConfig {
    auths: Map<String, Value>,
    creds_store: Option<String>,
    cred_helpers: Map<String, Value>,
}

/// The SDK's `find_config_file`.
fn client_config_file() -> Option<PathBuf> {
    let mut paths = Vec::new();
    if let Some(folder) = std::env::var_os("DOCKER_CONFIG").filter(|folder| !folder.is_empty()) {
        paths.push(PathBuf::from(folder).join("config.json"));
    }
    if let Some(home) = std::env::home_dir() {
        paths.push(home.join(".docker").join("config.json"));
        paths.push(home.join(".dockercfg"));
    }
    paths.into_iter().find(|path| path.exists())
}

/// A `user:password` pair of an `auth` entry, as the SDK's `decode_auth` splits it.
fn decode_auth(auth: &str) -> Option<(String, String)> {
    let cleaned: String = auth
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '/' | '='))
        .collect();
    let decoded = String::from_utf8(STANDARD.decode(cleaned).ok()?).ok()?;
    let (user, password) = decoded.split_once(':')?;
    Some((user.to_owned(), password.to_owned()))
}

/// The SDK's `parse_auth`: each registry's entry as the SDK keeps it; none where an entry is no
/// object.
fn parse_auth(entries: &Map<String, Value>) -> Option<Map<String, Value>> {
    let mut parsed = Map::new();
    for (registry, entry) in entries {
        let entry = entry.as_object()?;
        let kept = if let Some(token) = entry.get("identitytoken") {
            json!({ "IdentityToken": token })
        } else if let Some(auth) = entry.get("auth") {
            let Some((username, password)) = auth.as_str().and_then(decode_auth) else {
                log::warn!(
                    "The Docker client configuration's entry for {registry} is not readable."
                );
                continue;
            };
            json!({
                "username": username,
                "password": password,
                "email": entry.get("email").cloned().unwrap_or(Value::Null),
                "serveraddress": registry,
            })
        } else {
            json!({})
        };
        parsed.insert(registry.clone(), kept);
    }
    Some(parsed)
}

/// The legacy `.dockercfg` lines (`auth = ...`, `email = ...`) as Docker Hub's credential.
fn legacy(text: &str) -> ClientConfig {
    let values: Option<Vec<&str>> = text
        .lines()
        .map(|line| line.trim().split(" = ").nth(1))
        .collect();
    let mut config = ClientConfig::default();
    if let Some(values) = values.filter(|values| values.len() >= 2)
        && let Some((username, password)) = decode_auth(values[0])
    {
        config.auths.insert(
            INDEX_NAME.into(),
            json!({ "username": username, "password": password, "email": values[1], "serveraddress": INDEX_URL }),
        );
    }
    config
}

impl ClientConfig {
    /// The configuration the SDK loads, none where there is no file.
    #[must_use]
    pub fn load() -> Self {
        let Some(text) = client_config_file().and_then(|path| read_config(&path)) else {
            return Self::default();
        };
        match serde_json::from_str::<Value>(&text) {
            Ok(Value::Object(document)) => Self::from_document(&document),
            Ok(_) => Self::default(),
            Err(_) => legacy(&text),
        }
    }

    fn from_document(document: &Map<String, Value>) -> Self {
        let truthy = |name: &str| {
            document
                .get(name)
                .filter(|value| crate::users::truthy(Some(value)))
        };
        let mut config = Self::default();
        if let Some(auths) = truthy("auths") {
            match auths.as_object().and_then(parse_auth) {
                Some(parsed) => config.auths = parsed,
                None => {
                    log::warn!("The Docker client configuration's auths are not readable.");
                    return Self::default();
                }
            }
        }
        config.creds_store = truthy("credsStore")
            .and_then(Value::as_str)
            .map(str::to_owned);
        if let Some(helpers) = truthy("credHelpers").and_then(Value::as_object) {
            config.cred_helpers.clone_from(helpers);
        }
        if config.auths.is_empty() && config.creds_store.is_none() && config.cred_helpers.is_empty()
        {
            config.auths = parse_auth(document).unwrap_or_default();
        }
        config
    }

    /// A credential helper's answer for `registry`, as the SDK's `_resolve_authconfig_credstore`
    /// words it; none where the helper holds none.
    fn from_helper(registry: &str, helper: &str) -> Result<Option<Value>, String> {
        let registry = if registry.is_empty() || registry == INDEX_NAME {
            INDEX_URL
        } else {
            registry
        };
        let Some(data) = run_helper(helper, "get", Some(registry))? else {
            return Ok(None);
        };
        let field = |name: &str| data.get(name).and_then(Value::as_str).unwrap_or_default();
        if field("Username").is_empty() && field("Secret").is_empty() {
            return Ok(None);
        }
        Ok(Some(if field("Username") == TOKEN_USERNAME {
            json!({ "ServerAddress": registry, "IdentityToken": field("Secret") })
        } else {
            json!({ "ServerAddress": registry, "Username": field("Username"), "Password": field("Secret") })
        }))
    }

    /// The credential the SDK sends for `registry` (`resolve_authconfig`): its helper's, else the
    /// `auths` entry of that host.
    ///
    /// # Errors
    ///
    /// A credential helper that failed.
    pub fn resolve(&self, registry: &str) -> Result<Option<Value>, String> {
        if self.creds_store.is_some() || !self.cred_helpers.is_empty() {
            let key = if registry.is_empty() || registry == INDEX_NAME {
                INDEX_URL
            } else {
                registry
            };
            let helper = self
                .cred_helpers
                .get(key)
                .and_then(Value::as_str)
                .filter(|helper| !helper.is_empty())
                .or(self.creds_store.as_deref());
            if let Some(helper) = helper
                && let Some(found) = Self::from_helper(registry, helper)?
            {
                return Ok(Some(found));
            }
        }
        let registry = if registry.is_empty() {
            INDEX_NAME
        } else {
            index_name(registry)
        };
        if let Some(found) = self.auths.get(registry) {
            return Ok(Some(found.clone()));
        }
        Ok(self
            .auths
            .iter()
            .find(|(key, _)| index_name(key) == registry)
            .map(|(_, found)| found.clone()))
    }

    /// Every credential the SDK sends with a build (`get_all_credentials`), Docker Hub's under
    /// both its names.
    ///
    /// # Errors
    ///
    /// A credential helper that failed.
    pub fn all(&self) -> Result<Map<String, Value>, String> {
        let mut all = self.auths.clone();
        if let Some(store) = &self.creds_store {
            let listed = run_helper(store, "list", None)?.unwrap_or_default();
            for registry in listed.as_object().into_iter().flat_map(Map::keys) {
                let found = Self::from_helper(registry, store)?.unwrap_or(Value::Null);
                all.insert(registry.clone(), found.clone());
                all.insert(hostname(registry).to_owned(), found);
            }
        }
        for (registry, helper) in &self.cred_helpers {
            let found = Self::from_helper(registry, helper.as_str().unwrap_or_default())?
                .unwrap_or(Value::Null);
            all.insert(registry.clone(), found.clone());
            all.insert(hostname(registry).to_owned(), found);
        }
        if !all.contains_key(INDEX_URL)
            && let Some(hub) = all.get(INDEX_NAME).cloned()
        {
            all.insert(INDEX_URL.into(), hub);
        }
        Ok(all)
    }
}

/// `docker-credential-<helper> <action>`, the registry on its input: its JSON answer, none where
/// it holds no credential for the registry.
fn run_helper(helper: &str, action: &str, registry: Option<&str>) -> Result<Option<Value>, String> {
    use std::io::Write as _;
    let program = format!("docker-credential-{helper}");
    let unusable = || format!("{program} not installed or not available in PATH");
    let mut child = std::process::Command::new(&program)
        .arg(action)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map_err(|error| match error.kind() {
            std::io::ErrorKind::NotFound => unusable(),
            _ => format!(
                "Unexpected OS error \"{error}\", errno={}",
                error.raw_os_error().unwrap_or_default()
            ),
        })?;
    if let Some(mut input) = child.stdin.take() {
        let _ = input.write_all(registry.unwrap_or_default().as_bytes());
    }
    let output = child
        .wait_with_output()
        .map_err(|error| error.to_string())?;
    let text = String::from_utf8_lossy(&output.stdout).into_owned();
    if !output.status.success() {
        if text.contains("credentials not found in native keychain") {
            return Ok(None);
        }
        return Err(format!(
            "Credentials store error: Credentials store {program} exited with \"{text}\"."
        ));
    }
    serde_json::from_str(&text)
        .map(Some)
        .map_err(|error| format!("Credentials store error: {error}"))
}

/// The `X-Registry-Auth` a pull of `repository` (its tag cut) sends: the node's file's
/// credential for its host as the Python server hands it to the SDK, else the SDK's own for its
/// registry; none without either.
///
/// # Errors
///
/// A credential helper that failed.
pub fn pull_header(repository: &str, registry_auth_path: &str) -> Result<Option<String>, String> {
    if let Some((username, password)) = docker_auth(repository, registry_auth_path) {
        return Ok(Some(encode_header(
            &json!({ "username": username, "password": password }),
        )));
    }
    Ok(ClientConfig::load()
        .resolve(&registry_of(repository))?
        .filter(|found| found.as_object().is_some_and(|found| !found.is_empty()))
        .map(|found| encode_header(&found)))
}

/// The `X-Registry-Config` a build sends: every credential of the SDK's client configuration;
/// none without any.
///
/// # Errors
///
/// A credential helper that failed.
pub fn build_header() -> Result<Option<String>, String> {
    let all = ClientConfig::load().all()?;
    Ok((!all.is_empty()).then(|| encode_header(&Value::Object(all))))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn references_split_and_mirror_as_python_splits_them() {
        let split = |image: &str| {
            let (registry, repository, reference) = super::split_reference(image);
            format!("{registry}|{repository}|{reference}")
        };
        assert_eq!(
            split("firefox"),
            "registry-1.docker.io|library/firefox|latest"
        );
        assert_eq!(
            split("lscr.io/linuxserver/firefox:1.2"),
            "lscr.io|linuxserver/firefox|1.2"
        );
        assert_eq!(split("localhost:5000/a"), "localhost:5000|a|latest");
        assert_eq!(
            split("docker.io/a/b@sha256:ab"),
            "registry-1.docker.io|a/b|sha256:ab"
        );
        let mirrors = "lscr.io=registry.example/lscr/, docker.io=hub.example";
        assert_eq!(
            mirror("lscr.io/linuxserver/firefox", mirrors),
            "registry.example/lscr/linuxserver/firefox:latest"
        );
        assert_eq!(
            mirror("alpine", mirrors),
            "hub.example/library/alpine:latest"
        );
        assert_eq!(mirror("ghcr.io/a/b:1", mirrors), "ghcr.io/a/b:1");
        assert_eq!(mirror("ghcr.io/a/b:1", ""), "ghcr.io/a/b:1");
    }

    const MIRRORS: &str = "lscr.io=registry.example/lscr, docker.io=registry.example/hub/,ghcr.io=registry.example/ghcr";

    #[test]
    fn mirrors_rewrite_the_registry_of_a_reference() {
        let digest = format!("sha256:{}", "b".repeat(64));
        for (image, expected) in [
            (
                "lscr.io/linuxserver/firefox:latest".to_owned(),
                "registry.example/lscr/linuxserver/firefox:latest".to_owned(),
            ),
            (
                "nginx".to_owned(),
                "registry.example/hub/library/nginx:latest".to_owned(),
            ),
            (
                "docker.io/linuxserver/webtop:ubuntu".to_owned(),
                "registry.example/hub/linuxserver/webtop:ubuntu".to_owned(),
            ),
            (
                format!("ghcr.io/x/y@{digest}"),
                format!("registry.example/ghcr/x/y@{digest}"),
            ),
            (
                "quay.io/team/app:1".to_owned(),
                "quay.io/team/app:1".to_owned(),
            ),
        ] {
            assert_eq!(mirror(&image, MIRRORS), expected, "{image}");
        }
    }

    #[test]
    fn without_mirrors_a_reference_is_left_as_it_is() {
        assert_eq!(mirror("nginx", ""), "nginx");
    }

    #[test]
    fn docker_config_serves_hosts_however_it_spells_them() {
        let directory = tempfile::tempdir().expect("a directory");
        let path = directory.path().join("config.json");
        std::fs::write(
            &path,
            serde_json::json!({
                "auths": {
                    "https://index.docker.io/v1/": { "auth": STANDARD.encode("hubuser:hubpass") },
                    "registry.example:5000": { "username": "u", "password": "p" },
                    "ghcr.io": { "identitytoken": "only-a-token" },
                },
                "credsStore": "desktop",
            })
            .to_string(),
        )
        .expect("written");
        let path = path.to_string_lossy();
        let pair = |user: &str, password: &str| Some((user.to_owned(), password.to_owned()));
        let auths = registry_auths(Auths::new(), &path);
        assert_eq!(
            auths,
            [
                (
                    DOCKER_HUB.to_owned(),
                    ("hubuser".to_owned(), "hubpass".to_owned())
                ),
                (
                    "registry.example:5000".to_owned(),
                    ("u".to_owned(), "p".to_owned())
                ),
            ]
            .into()
        );
        assert_eq!(credential("docker.io", &auths), pair("hubuser", "hubpass"));
        assert_eq!(credential("ghcr.io", &auths), None);
        assert_eq!(docker_auth("nginx", &path), pair("hubuser", "hubpass"));
        assert_eq!(
            docker_auth("registry.example:5000/team/app:v2", &path),
            pair("u", "p")
        );
        assert_eq!(docker_auth("lscr.io/linuxserver/firefox", &path), None);
    }

    #[test]
    fn no_file_means_no_credentials() {
        let directory = tempfile::tempdir().expect("a directory");
        let missing = directory.path().join("missing.json");
        let missing = missing.to_string_lossy();
        assert!(registry_auths(Auths::new(), &missing).is_empty());
        assert_eq!(docker_auth("nginx", &missing), None);
    }

    #[test]
    fn a_config_file_gives_a_credential_per_host() {
        let document = serde_json::json!({
            "auths": {
                "https://index.docker.io/v1/": { "auth": STANDARD.encode("hub:pw") },
                "ghcr.io": { "username": "me", "password": "token" },
                "quay.io": { "identitytoken": "x" },
            }
        });
        let auths = parse_docker_config(&document);
        assert_eq!(auths[DOCKER_HUB], ("hub".to_owned(), "pw".to_owned()));
        assert_eq!(auths["ghcr.io"], ("me".to_owned(), "token".to_owned()));
        assert!(!auths.contains_key("quay.io"));
    }

    #[test]
    fn the_sdks_client_configuration_gives_the_headers_docker_py_sends() {
        let cases: Value =
            serde_json::from_str(include_str!("../tests/fixtures/docker/registries.json"))
                .expect("the fixture");
        for case in cases.as_array().expect("cases") {
            let config = match (&case["config"], case["legacy"].as_str()) {
                (Value::Object(document), _) => ClientConfig::from_document(document),
                (_, Some(text)) => legacy(text),
                _ => unreachable!("a configuration or a legacy file"),
            };
            for (registry, expected) in case["pulls"].as_object().expect("pulls") {
                let found = config
                    .resolve(registry)
                    .expect("no helper")
                    .filter(|found| found.as_object().is_some_and(|found| !found.is_empty()))
                    .map(|found| encode_header(&found));
                assert_eq!(found.as_deref(), expected.as_str(), "{registry} of {case}");
            }
            let all = config.all().expect("no helper");
            let build = (!all.is_empty()).then(|| encode_header(&Value::Object(all)));
            assert_eq!(build.as_deref(), case["build"].as_str(), "{case}");
        }
        assert_eq!(registry_of("ghcr.io/a/b:1"), "ghcr.io");
        assert_eq!(registry_of("index.docker.io/library/alpine"), "docker.io");
        assert_eq!(registry_of("alpine:3"), "docker.io");
        assert_eq!(registry_of("localhost/a"), "localhost");
    }

    #[test]
    fn the_files_credentials_lie_over_the_backends_and_are_found_by_host() {
        let directory = tempfile::tempdir().expect("a directory");
        let path = directory.path().join("config.json");
        std::fs::write(
            &path,
            serde_json::json!({ "auths": { "https://ghcr.io/v2/": { "auth": STANDARD.encode("file:pw") } } })
                .to_string(),
        )
        .expect("written");
        let backend: Auths = [
            ("ghcr.io".to_owned(), ("secret".to_owned(), "x".to_owned())),
            (DOCKER_HUB.to_owned(), ("hub".to_owned(), "y".to_owned())),
        ]
        .into();
        let path = path.to_string_lossy();
        let auths = registry_auths(backend, &path);
        assert_eq!(
            credential("ghcr.io", &auths),
            Some(("file".to_owned(), "pw".to_owned()))
        );
        assert_eq!(
            credential("docker.io", &auths),
            Some(("hub".to_owned(), "y".to_owned()))
        );
        assert_eq!(credential("quay.io", &auths), None);
        assert_eq!(
            docker_auth("ghcr.io/a/b:1", &path),
            Some(("file".to_owned(), "pw".to_owned()))
        );
        assert_eq!(
            docker_auth("alpine", &path),
            None,
            "a backend's credential is not the file's"
        );
    }

    #[test]
    fn split_reference() {
        let digest = format!("sha256:{}", "b".repeat(64));
        let pinned = format!("ghcr.io/x/y@{digest}");
        for (image, expected) in [
            (
                "firefox",
                ("registry-1.docker.io", "library/firefox", "latest"),
            ),
            (
                "linuxserver/firefox:1.2",
                ("registry-1.docker.io", "linuxserver/firefox", "1.2"),
            ),
            (
                "docker.io/library/nginx",
                ("registry-1.docker.io", "library/nginx", "latest"),
            ),
            (
                "lscr.io/linuxserver/firefox:latest",
                ("lscr.io", "linuxserver/firefox", "latest"),
            ),
            ("localhost:5000/app", ("localhost:5000", "app", "latest")),
            (
                "registry.test:5000/team/app:v2",
                ("registry.test:5000", "team/app", "v2"),
            ),
            (pinned.as_str(), ("ghcr.io", "x/y", digest.as_str())),
        ] {
            let (registry, repository, reference) = super::split_reference(image);
            assert_eq!(
                (registry.as_str(), repository.as_str(), reference.as_str()),
                expected,
                "{image}"
            );
        }
    }
}
