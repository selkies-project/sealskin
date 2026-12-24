// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The proxy the executable starts ends with it, however it ends before it serves: a stand-in
//! `caddy` on the `PATH` tells its process id and waits.

use std::net::TcpListener;
use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use nix::sys::signal::{Signal, kill};
use nix::unistd::Pid;

const PATIENCE: Duration = Duration::from_secs(20);

/// What `found` gives once it gives anything.
fn waited<T>(what: &str, mut found: impl FnMut() -> Option<T>) -> T {
    let since = Instant::now();
    loop {
        if let Some(found) = found() {
            return found;
        }
        assert!(since.elapsed() < PATIENCE, "waited for {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// The server started on `state` with its API on `port` and its only app store at `store`.
fn started(state: &Path, port: u16, store: &str) -> Child {
    let bin = state.join("bin");
    std::fs::create_dir(&bin).expect("a directory");
    let caddy = bin.join("caddy");
    std::fs::write(
        &caddy,
        format!(
            "#!/bin/sh\n[ \"$1\" = run ] || exit 0\necho $$ > {0}.new\nmv {0}.new {0}\nexec sleep 60\n",
            state.join("caddy.pid").display()
        ),
    )
    .expect("written");
    std::fs::set_permissions(&caddy, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    let mut command = Command::new(env!("CARGO_BIN_EXE_sealskin"));
    command
        .env_clear()
        .env(
            "PATH",
            format!(
                "{}:{}",
                bin.display(),
                std::env::var("PATH").unwrap_or_default()
            ),
        )
        .env("DOCKER_HOST", "unix:///nonexistent/docker.sock")
        .env("SEALSKIN_DEFAULT_PROVIDER", "docker")
        .env("SEALSKIN_NODE_ROLES", "frontend")
        .env("SEALSKIN_LEGACY_AUTH", "no")
        .env("SEALSKIN_NODE_NAME", "test")
        .env("SEALSKIN_API_PORT", port.to_string())
        .env("SEALSKIN_APP_RESOURCE_PATH", store)
        .env(
            "SEALSKIN_SERVER_PRIVATE_KEY_PATH",
            concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/tests/fixtures/e2ee/server_key.pem"
            ),
        )
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    // Every path of the settings, under the state of this test.
    for definition in sealskin::settings::DEFINITIONS {
        if let sealskin::settings::Default::Str(path) = definition.default
            && (path.starts_with("/config/") || path.starts_with("/storage"))
            && definition.name != "server_private_key_path"
        {
            command.env(
                format!("SEALSKIN_{}", definition.name.to_uppercase()),
                format!("{}{path}", state.display()),
            );
        }
    }
    command.spawn().expect("the server")
}

fn proxy_of(state: &Path) -> Pid {
    Pid::from_raw(waited("the proxy", || {
        std::fs::read_to_string(state.join("caddy.pid"))
            .ok()?
            .trim()
            .parse()
            .ok()
    }))
}

fn ended(server: &mut Child, proxy: Pid) {
    waited("the server's end", || server.try_wait().expect("waited"));
    let left = kill(proxy, None).is_ok();
    if left {
        let _ = kill(proxy, Signal::SIGKILL);
    }
    assert!(!left, "the proxy outlived the server");
}

#[test]
fn a_taken_port_leaves_no_proxy_behind() {
    let state = tempfile::tempdir().expect("a directory");
    let taken = TcpListener::bind("[::]:0")
        .or_else(|_| TcpListener::bind("0.0.0.0:0"))
        .expect("a port");
    let port = taken.local_addr().expect("an address").port();
    let mut server = started(state.path(), port, "http://127.0.0.1:9/apps.yml");
    let proxy = proxy_of(state.path());
    ended(&mut server, proxy);
}

#[test]
fn a_stop_while_the_server_starts_leaves_no_proxy_behind() {
    let state = tempfile::tempdir().expect("a directory");
    // A store that takes the connection and says nothing holds the start.
    let store = TcpListener::bind("127.0.0.1:0").expect("a port");
    let address = store.local_addr().expect("an address");
    let mut server = started(state.path(), 0, &format!("http://{address}/apps.yml"));
    let proxy = proxy_of(state.path());
    let _asked = store.accept().expect("asked for the catalog");
    let id = i32::try_from(server.id()).expect("a process id");
    kill(Pid::from_raw(id), Signal::SIGTERM).expect("signaled");
    ended(&mut server, proxy);
}
