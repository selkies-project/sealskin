// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Image references, their mirrors, and the registry credentials of the node's Docker
//! `config.json` (`registry_auth_path`), as the Python server's `registries` reads them.
//!
//! `image_mirrors` names a mirror per upstream registry (`lscr.io=registry.example/lscr`): every
//! pull goes through [`mirror`], records keep the upstream name, and the credential looked up is
//! the mirror's. The file is read at every use, so a rotated credential needs no restart.

use std::collections::HashMap;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use serde_json::Value;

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

pub(crate) fn host_of(key: &str) -> String {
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

/// The credentials of the node's registry file, none without one.
#[must_use]
pub fn file_auths(path: &str) -> HashMap<String, (String, String)> {
    match std::fs::read(path) {
        Ok(bytes) => match serde_json::from_slice::<Value>(&bytes) {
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
                HashMap::new()
            }
        },
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => HashMap::new(),
        Err(error) => {
            log::warn!("Registry credentials not read from {path}: {error}");
            HashMap::new()
        }
    }
}

/// The `auth_config` the Docker SDK pulls `reference` with, from the file alone.
#[must_use]
pub fn docker_auth(reference: &str, registry_auth_path: &str) -> Option<(String, String)> {
    let (registry, _, _) = split_reference(reference);
    file_auths(registry_auth_path).remove(&host_of(&registry))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn references_split_and_mirror_as_python_splits_them() {
        let split = |image: &str| {
            let (registry, repository, reference) = split_reference(image);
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
}
