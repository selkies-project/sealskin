// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The tags a push to main publishes the VPN gateway image under (`vpn/tags.sh`).
//!
//! `curl` is a stand-in on PATH that answers as the registry does: a token, then the status of
//! the version's manifest. A release's tag is published once, by the push that brings its
//! version.

use std::os::unix::fs::PermissionsExt as _;
use std::process::Command;

const TAGS: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../vpn/tags.sh");
const IMAGE: &str = "ghcr.io/selkies-project/sealskin-vpn";
const COMMIT: &str = "6aa3d0e5b1c24f0d9a1e2b3c4d5e6f708192a3b4";
const CURL: &str = "#!/bin/sh\necho \"args $*\" >> \"$LOG\"\necho \"stdin $(cat)\" >> \"$LOG\"\ncase \"$*\" in\n  *\"/token?\"*) echo '{\"token\": \"registry-token\"}' ;;\n  *\"/manifests/\"*) printf '%s' \"$STATUS\" ;;\nesac\n";

/// What a run did: its exit, its stdout and stderr, and the calls `curl` logged.
struct Run {
    ok: bool,
    stdout: String,
    stderr: String,
    calls: Vec<String>,
}

fn tags(version: &str, status: &str, env: &[(&str, &str)]) -> Run {
    let root = tempfile::tempdir().expect("a directory");
    let bin = root.path().join("bin");
    std::fs::create_dir(&bin).expect("a directory");
    std::fs::write(bin.join("curl"), CURL).expect("written");
    std::fs::set_permissions(bin.join("curl"), std::fs::Permissions::from_mode(0o755))
        .expect("mode");
    let log = root.path().join("log");
    let path = format!(
        "{}:{}",
        bin.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let done = Command::new("sh")
        .args([TAGS, IMAGE, version, COMMIT])
        .env("PATH", path)
        .env("LOG", &log)
        .env("STATUS", status)
        .env_remove("REGISTRY_USER")
        .env_remove("REGISTRY_PASSWORD")
        .envs(env.iter().copied())
        .output()
        .expect("ran");
    Run {
        ok: done.status.success(),
        stdout: String::from_utf8_lossy(&done.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&done.stderr).into_owned(),
        calls: std::fs::read_to_string(&log)
            .map(|text| text.lines().map(str::to_owned).collect())
            .unwrap_or_default(),
    }
}

fn words(text: &str) -> Vec<&str> {
    text.split_whitespace().collect()
}

#[test]
fn a_version_the_registry_lacks_yet_is_published_with_latest() {
    let done = tags("0.5.4", "404", &[]);
    assert!(done.ok, "{}", done.stderr);
    assert_eq!(
        words(&done.stdout),
        [
            format!("{IMAGE}:main"),
            format!("{IMAGE}:main-6aa3d0e"),
            format!("{IMAGE}:0.5.4"),
            format!("{IMAGE}:latest"),
        ]
    );
    assert!(
        done.calls
            .iter()
            .any(|call| call.contains("/v2/selkies-project/sealskin-vpn/manifests/0.5.4"))
    );
}

#[test]
fn a_version_out_already_and_latest_are_left_as_they_are() {
    let done = tags("0.5.3", "200", &[]);
    assert!(done.ok, "{}", done.stderr);
    assert_eq!(
        words(&done.stdout),
        [format!("{IMAGE}:main"), format!("{IMAGE}:main-6aa3d0e")]
    );
}

/// Over the statuses 401, 403, 429, 500, and 000 (no answer).
#[test]
fn any_other_answer_of_the_registry_publishes_nothing() {
    for status in ["401", "403", "429", "500", "000"] {
        let done = tags("0.5.4", status, &[]);
        assert!(!done.ok, "{status}");
        assert_eq!(done.stdout, "", "{status}");
        assert!(done.stderr.contains(status), "{status}: {}", done.stderr);
    }
}

#[test]
fn a_version_no_tag_can_carry_publishes_nothing() {
    let done = tags("0.5.4/../latest", "404", &[]);
    assert!(!done.ok);
    assert_eq!(done.stdout, "");
    assert!(done.calls.is_empty());
}

#[test]
fn the_credentials_and_the_token_reach_curl_on_stdin_only() {
    let done = tags(
        "0.5.4",
        "404",
        &[
            ("REGISTRY_USER", "octocat"),
            ("REGISTRY_PASSWORD", "ghs_s3cret"),
        ],
    );
    let lines = |prefix: &str| {
        done.calls
            .iter()
            .filter(|call| call.starts_with(prefix))
            .cloned()
            .collect::<Vec<_>>()
            .join("\n")
    };
    let (arguments, stdin) = (lines("args "), lines("stdin "));
    assert!(!arguments.contains("ghs_s3cret") && !arguments.contains("registry-token"));
    assert!(stdin.contains("user = \"octocat:ghs_s3cret\""), "{stdin}");
    assert!(
        stdin.contains("header = \"Authorization: Bearer registry-token\""),
        "{stdin}"
    );
    assert!(arguments.contains("scope=repository:selkies-project/sealskin-vpn:pull"));
}

#[test]
fn without_credentials_the_token_is_an_anonymous_one() {
    let done = tags("0.5.4", "404", &[]);
    assert!(!done.calls.join("\n").contains("user = "));
}
