// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The VPN gateway image's entrypoint (`vpn/entrypoint.sh`): the spokes' preshared keys, the
//! OpenVPN and the mesh client it starts, the rules that keep each session's network to itself,
//! and the router.
//!
//! `wg`, `ip`, `nft`, `ping`, `getent` and `openvpn` are stand-ins on PATH that log what they
//! were asked, so the commands the hub, the spoke and the gateway run are checked here: a
//! preshared key reaches `wg` on its stdin, never on a command line; OpenVPN takes a profile with
//! a static key, which OpenVPN 2.7 refuses unless told, and runs without its kernel data channel
//! (DCO); a gateway whose OpenVPN ends does not wait for a tunnel, one whose OpenVPN is slow to
//! write its PID file does, and one Docker starts again waits for a tunnel of its own rather than
//! the last run's; a gateway forwards from every session's network into its tunnel and from none
//! to another; and the router forwards the sessions to the server's network alone.

use std::io::Write as _;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const ENTRYPOINT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../vpn/entrypoint.sh");
const OLD: &str = "b2xkc3Bva2Utb2xkc3Bva2Utb2xkc3Bva2Utb2xkc3Bv";
const NEW: &str = "bmV3c3Bva2UtbmV3c3Bva2UtbmV3c3Bva2UtbmV3c3Bv";
const PSK: &str = "cHJlc2hhcmVkLXByZXNoYXJlZC1wcmVzaGFyZWQtcHJl";

/// Each call is a line of arguments, a file under the key directory named `KEYS/<its name>`, and
/// then a line `read <name> <content>` for each such file, its lines joined.
const FAKES: [(&str, &str); 6] = [
    (
        "wg",
        "#!/bin/sh\nline=wg\nreads=\"\"\nfor arg in \"$@\"; do\n  case \"$arg\" in\n\
         \x20   \"$SEALSKIN_VPN_WG_KEYS\"/*) base=${arg##*/}; line=\"$line KEYS/${base%%.*}\"; reads=\"$reads|read ${base%%.*} $(paste -sd \" \" \"$arg\")\" ;;\n\
         \x20   *) line=\"$line $arg\" ;;\n  esac\ndone\necho \"$line\" >> \"$LOG\"\n\
         [ -z \"$reads\" ] || printf \"%s\\n\" \"${reads#|}\" | tr \"|\" \"\\n\" >> \"$LOG\"\n",
    ),
    (
        "ip",
        "#!/bin/sh\ncase \"$*\" in\n  \"-4 route show default\") echo \"default via 10.0.0.1 dev eth0\" ;;\n  \"link show\"*) exit 1 ;;\n\
         \x20 \"-o link show\") printf \"1: lo: <LOOPBACK>\\n2: tunl0@NONE: <NOARP>\\n3: eth0@if9: <UP>\\n4: eth1@if10: <UP>\\n\" ;;\n\
         \x20 \"-4 -o addr show scope global\") printf \"3: eth0    inet 10.0.0.2/24 scope global eth0\\n4: eth1    inet 172.30.0.2/24 scope global eth1\\n\" ;;\n\
         \x20 \"-4 -o addr show dev eth1\") echo \"3: eth1    inet 172.30.0.2/24 brd 172.30.0.255 scope global eth1\" ;;\n\
         \x20 \"-4 route show table main scope link dev eth0\") echo \"10.0.0.0/24 proto kernel scope link src 10.0.0.2\" ;;\n\
         \x20 \"route replace default dev \"*|\"rule add \"*) echo \"ip $*\" >> \"$LOG\" ;;\n\
         \x20 \"route replace\"*) [ \"$#\" -ne 5 ] || [ \"$4\" != via ] || echo \"ip $*\" >> \"$LOG\" ;;\nesac\nexit 0\n",
    ),
    // Started as a daemon that is already gone: the gateway stops once it has the arguments.
    (
        "openvpn",
        "#!/bin/sh\necho \"openvpn $*\" >> \"$LOG\"\nwhile [ \"$#\" -gt 0 ]; do [ \"$1\" = --writepid ] && echo $$ > \"$2\"; shift; done\n",
    ),
    ("getent", "#!/bin/sh\necho \"$2 STREAM $2\"\n"),
    ("nft", "#!/bin/sh\ncat > \"${NFT:-/dev/null}\"\n"),
    ("ping", "#!/bin/sh\nexit 0\n"),
];

/// A gateway's directories with the stand-ins on PATH.
struct Gateway {
    root: tempfile::TempDir,
}

/// What a run did: its exit, its output, and the calls the stand-ins logged.
struct Run {
    ok: bool,
    output: String,
    calls: Vec<String>,
}

impl Gateway {
    fn new() -> Self {
        let root = tempfile::tempdir().expect("a directory");
        let bin = root.path().join("bin");
        std::fs::create_dir(&bin).expect("a directory");
        for (name, body) in FAKES {
            let path = bin.join(name);
            std::fs::write(&path, body).expect("written");
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).expect("mode");
        }
        std::fs::create_dir(root.path().join("conf")).expect("a directory");
        Self { root }
    }

    fn conf(&self) -> PathBuf {
        self.root.path().join("conf")
    }

    fn state(&self) -> PathBuf {
        self.root.path().join("state")
    }

    /// The entrypoint with `args`, the stand-ins on its PATH.
    fn command(&self, args: &[&str], env: &[(&str, &str)]) -> Command {
        let path = format!(
            "{}:{}",
            self.root.path().join("bin").display(),
            std::env::var("PATH").unwrap_or_default()
        );
        let mut command = Command::new("sh");
        command
            .arg(ENTRYPOINT)
            .args(args)
            .env("PATH", path)
            .env("LOG", self.root.path().join("log"))
            .env("SEALSKIN_VPN_CONF", self.conf())
            .env("SEALSKIN_VPN_STATE", self.state())
            .env("SEALSKIN_VPN_WG_KEYS", self.root.path().join("wg"))
            .envs(env.iter().copied());
        command
    }

    fn run(&self, args: &[&str], stdin: &str, env: &[(&str, &str)]) -> Run {
        let log = self.root.path().join("log");
        let mut child = self
            .command(args, env)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("started");
        child
            .stdin
            .take()
            .expect("stdin")
            .write_all(stdin.as_bytes())
            .expect("written");
        let done = child.wait_with_output().expect("ran");
        let calls = std::fs::read_to_string(&log)
            .map(|text| text.lines().map(str::to_owned).collect())
            .unwrap_or_default();
        let _ = std::fs::remove_file(&log);
        Run {
            ok: done.status.success(),
            output: format!(
                "{}{}",
                String::from_utf8_lossy(&done.stdout),
                String::from_utf8_lossy(&done.stderr)
            ),
            calls,
        }
    }

    /// The key files left in the key directory, which wg's every call removes.
    fn left(&self) -> Vec<String> {
        let mut left: Vec<String> = std::fs::read_dir(self.root.path().join("wg"))
            .into_iter()
            .flatten()
            .filter_map(Result::ok)
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect();
        left.sort();
        left
    }

    fn write(&self, name: &str, text: &str) {
        std::fs::write(self.conf().join(name), text).expect("written");
    }

    /// Another stand-in on PATH.
    fn fake(&self, name: &str, body: &str) {
        let path = self.root.path().join("bin").join(name);
        std::fs::write(&path, body).expect("written");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).expect("mode");
    }

    /// Where the stand-in `nft` writes the ruleset it is given.
    fn ruleset(&self) -> PathBuf {
        self.root.path().join("ruleset")
    }
}

/// A dnsmasq that logs its arguments, the state directory as `STATE`.
const DNSMASQ: &str =
    "#!/bin/sh\necho \"dnsmasq $*\" | sed \"s|$SEALSKIN_VPN_STATE|STATE|\" >> \"$LOG\"\n";

/// What a Docker gateway is started with: the range its sessions' networks come from.
const SESSIONS: [(&str, &str); 1] = [("SESSIONS_NET", "10.230.0.0/16")];

#[test]
fn a_spoke_added_to_a_running_hub_gets_its_preshared_key_from_stdin() {
    let gateway = Gateway::new();
    let done = gateway.run(&["peer", NEW, "10.231.0.9/32"], &format!("{PSK}\n"), &[]);
    assert!(done.ok, "{}", done.output);
    assert_eq!(
        done.calls,
        [
            format!("wg set hub0 peer {NEW} preshared-key KEYS/psk allowed-ips 10.231.0.9/32"),
            format!("read psk {PSK}"),
        ]
    );
    assert!(!done.output.contains(PSK));
    assert!(gateway.left().is_empty());
}

#[test]
fn a_spoke_without_a_key_is_added_without_one() {
    let done = Gateway::new().run(&["peer", OLD, "10.231.0.8/32"], "", &[]);
    assert!(done.ok, "{}", done.output);
    assert_eq!(
        done.calls,
        [format!("wg set hub0 peer {OLD} allowed-ips 10.231.0.8/32")]
    );
}

#[test]
fn peer_alone_answers_that_the_hub_takes_preshared_keys() {
    let done = Gateway::new().run(&["peer"], "", &[]);
    assert!(done.ok && done.calls.is_empty(), "{}", done.output);
}

#[test]
fn a_hub_that_starts_again_holds_each_spokes_key_and_none_for_one_without() {
    let gateway = Gateway::new();
    gateway.write(
        "peers",
        &format!("{OLD} 10.231.0.8/32\n{NEW} 10.231.0.9/32\n"),
    );
    gateway.write("psks", &format!("{NEW} {PSK}\n"));
    let done = gateway.run(&["peers"], "", &[]);
    assert!(done.ok, "{}", done.output);
    assert_eq!(
        done.calls,
        [
            format!("wg set hub0 peer {OLD} allowed-ips 10.231.0.8/32"),
            format!("wg set hub0 peer {NEW} preshared-key KEYS/psk allowed-ips 10.231.0.9/32"),
            format!("read psk {PSK}"),
        ]
    );
    assert!(gateway.left().is_empty());
}

#[test]
fn a_hub_secret_from_an_earlier_server_has_no_psks_and_its_spokes_no_keys() {
    let gateway = Gateway::new();
    gateway.write("peers", &format!("{OLD} 10.231.0.8/32\n"));
    let done = gateway.run(&["peers"], "", &[]);
    assert!(done.ok, "{}", done.output);
    assert_eq!(
        done.calls,
        [format!("wg set hub0 peer {OLD} allowed-ips 10.231.0.8/32")]
    );
}

/// Over the preshared key `cHJlc2hhcmVkLXByZXNoYXJlZC1wcmVzaGFyZWQtcHJl` and none.
#[test]
fn a_spoke_holds_the_preshared_key_the_server_gave_it_or_none() {
    let private = "c3Bva2UtcHJpdmF0ZS1rZXktc3Bva2UtcHJpdmF0ZS0=";
    let hub = "aHViLXB1YmxpYy1rZXktaHViLXB1YmxpYy1rZXktaHU=";
    for psk in [Some(PSK), None] {
        let gateway = Gateway::new();
        let mut env = vec![
            ("SPOKE_PRIVATE_KEY", private),
            ("SPOKE_ADDRESS", "10.231.0.9/32"),
            ("HUB_PUBLIC_KEY", hub),
            ("HUB_ENDPOINT", "10.96.0.50:51820"),
            ("HUB_ADDRESS", "10.231.0.1"),
        ];
        env.extend(psk.map(|psk| ("SPOKE_PRESHARED_KEY", psk)));
        let done = gateway.run(&["spoke"], "", &env);
        // The stand-in `ip` has no wg0 for the spoke to watch, so it stops there, its setup done.
        assert!(
            done.output.contains("the spoke interface is gone"),
            "{}",
            done.output
        );
        let mut expected = vec![
            format!(
                "wg set wg0 private-key KEYS/spoke-key peer {hub} endpoint 10.96.0.50:51820 allowed-ips 0.0.0.0/0 persistent-keepalive 25"
            ),
            format!("read spoke-key {private}"),
        ];
        if let Some(psk) = psk {
            expected.extend([
                format!("wg set wg0 peer {hub} preshared-key KEYS/spoke-psk"),
                format!("read spoke-psk {psk}"),
            ]);
        }
        expected.push("ip route replace default dev wg0".into());
        assert_eq!(done.calls, expected, "{psk:?}");
        assert!(!done.output.contains(PSK));
        assert!(gateway.left().is_empty());
    }
}

#[test]
fn a_wireguard_profile_reaches_wg_in_a_file_of_its_own_removed_after() {
    let gateway = Gateway::new();
    gateway.write(
        "env",
        "KIND=wireguard\nENDPOINT_HOST=192.0.2.10\nENDPOINT_PORT=51820\nENDPOINT_PROTO=udp\nDNS_UPSTREAM=\nWG_ADDRESS=10.2.0.2/32\nWG_MTU=\n",
    );
    gateway.write(
        "wg0.conf",
        &format!(
            "[Interface]\nPrivateKey = {OLD}\n\n[Peer]\nPublicKey = {NEW}\nEndpoint = vpn.example:51820\n"
        ),
    );
    let done = gateway.run(&["gateway"], "", &SESSIONS);
    let at = done
        .calls
        .iter()
        .position(|call| call.starts_with("wg setconf"))
        .expect("wg setconf");
    assert_eq!(done.calls[at], "wg setconf wg0 KEYS/wg0-conf");
    assert_eq!(
        done.calls[at + 1],
        format!(
            "read wg0-conf [Interface] PrivateKey = {OLD}  [Peer] PublicKey = {NEW} Endpoint = 192.0.2.10:51820"
        )
    );
    assert!(gateway.left().is_empty());
    assert!(!done.output.contains(OLD));
}

fn openvpn_profile(gateway: &Gateway, template: &str) {
    gateway.write(
        "env",
        "KIND=openvpn\nENDPOINT_HOST=192.0.2.10\nENDPOINT_PORT=1194\nENDPOINT_PROTO=udp\nDNS_UPSTREAM=\n",
    );
    gateway.write("client.ovpn", template);
}

/// Over the four templates of the pytest case, two with a static key.
#[test]
fn openvpn_lets_a_static_key_through_and_keeps_dco_off() {
    for (template, static_key) in [
        (
            "client\ndev tun\nremote-cert-tls server\n<ca>\nCA\n</ca>\n",
            false,
        ),
        (
            "client\n<tls-crypt>\nKEY\n</tls-crypt>\nsetenv secret_marker 1\n",
            false,
        ),
        (
            "dev tun\nifconfig 10.8.0.2 10.8.0.1\n<secret>\nKEY\n</secret>\n",
            true,
        ),
        ("dev tun\nsecret static.key 1\n", true),
    ] {
        let gateway = Gateway::new();
        openvpn_profile(&gateway, template);
        let done = gateway.run(&["gateway"], "", &SESSIONS);
        assert!(
            done.output.contains("OpenVPN did not come up"),
            "{}",
            done.output
        );
        let line = done
            .calls
            .iter()
            .find(|call| call.starts_with("openvpn "))
            .expect("openvpn ran");
        let args: Vec<&str> = line.split_whitespace().collect();
        assert!(args.contains(&"--disable-dco"), "{template}");
        assert_eq!(
            args.contains(&"--allow-deprecated-insecure-static-crypto"),
            static_key,
            "{template}"
        );
        let remote = args
            .iter()
            .position(|arg| *arg == "--remote")
            .expect("--remote");
        assert_eq!(args[remote + 1..remote + 4], ["192.0.2.10", "1194", "udp"]);
        // The sessions take the tunnel by their table, which OpenVPN's up script points at the
        // tunnel each time it opens it; the main table keeps the egress.
        assert!(
            line.contains("--route-noexec --setenv SESSION_TABLE 100")
                && !line.contains("--redirect-gateway"),
            "{line}"
        );
        let up = std::fs::read_to_string(gateway.state().join("up.sh")).expect("an up script");
        assert!(
            up.contains(r#"ip route replace default dev "$dev" table "$SESSION_TABLE""#),
            "{up}"
        );
    }
}

#[test]
fn a_mesh_client_that_cannot_join_gives_up_and_says_why() {
    let gateway = Gateway::new();
    gateway.write(
        "env",
        "KIND=tailscale\nENDPOINT_HOST=plane.example.com\nENDPOINT_PORT=443\nENDPOINT_PROTO=tcp\nCONTROL_URL=https://plane.example.com\nMESH_EGRESS=mesh\nMESH_RESOLVER=resolver\n",
    );
    gateway.write("join.key", "key\n");
    // The client's daemon answers on its socket and logs why; the command knows of a timeout alone.
    std::fs::create_dir(gateway.state()).expect("a directory");
    let _socket = std::os::unix::net::UnixListener::bind(gateway.state().join("tailscaled.sock"))
        .expect("a socket");
    gateway.fake(
        "tailscaled",
        "#!/bin/sh\nprintf 'now Received error: certificate signed by unknown authority\\nhealth: ok\\n'\n",
    );
    gateway.fake(
        "tailscale",
        "#!/bin/sh\necho \"tailscale $*\" >> \"$LOG\"\nsocket=${1#*=}\nuntil [ -s \"${socket%.sock}.log\" ]; do sleep 0.1; done\necho timeout\nexit 1\n",
    );
    let done = gateway.run(&["gateway"], "", &SESSIONS);
    assert!(
        done.calls
            .iter()
            .any(|call| call.starts_with("tailscale ") && call.contains(" --timeout=")),
        "{:?}\n{}",
        done.calls,
        done.output
    );
    // Its last words, which the server reports.
    assert!(
        done.output
            .contains("\ntimeout\nnow Received error: certificate signed by unknown authority\n"),
        "{}",
        done.output
    );
}

#[test]
fn a_gateway_forwards_each_sessions_network_into_its_tunnel_and_none_to_another() {
    let gateway = Gateway::new();
    gateway.write(
        "env",
        "KIND=wireguard\nENDPOINT_HOST=192.0.2.10\nENDPOINT_PORT=51820\nENDPOINT_PROTO=udp\nDNS_UPSTREAM=\nWG_ADDRESS=10.2.0.2/32\nWG_MTU=\n",
    );
    gateway.write("wg0.conf", "[Interface]\n");
    let ruleset = gateway.ruleset();
    let nft = ruleset.to_string_lossy();
    let mut env = SESSIONS.to_vec();
    env.push(("NFT", &nft));
    let done = gateway.run(&["gateway"], "", &env);
    assert!(
        done.output.contains("via eth0, sessions in 10.230.0.0/16"),
        "{}",
        done.output
    );
    let rules = std::fs::read_to_string(&ruleset).expect("a ruleset");
    let sessions = r#"{ "eth0", "wg0", "lo" }"#;
    for rule in [
        format!(r#"iifname != {sessions} udp dport 53 accept"#),
        format!(
            "iifname != {sessions} oifname \"wg0\" tcp flags syn / syn,rst tcp option maxseg size set rt mtu\n    \
             iifname != {sessions} oifname \"wg0\" accept"
        ),
        format!(r#"iifname "wg0" oifname != {sessions} ct state established,related accept"#),
        format!(r#"oifname != {sessions} accept"#),
        format!(r#"meta nfproto ipv4 iifname != {sessions} fib saddr . iif oif missing drop"#),
    ] {
        assert!(rules.contains(&rule), "{rule}\n{rules}");
    }
    assert!(
        !rules.contains("eth1"),
        "no session's interface is singled out: {rules}"
    );
    // Only what comes from the sessions takes the tunnel, by a table of its own; replies to the
    // sessions keep the main table.
    for call in [
        "ip route replace default dev wg0 table 100",
        "ip rule add to 10.230.0.0/16 table main priority 99",
        "ip rule add from 10.230.0.0/16 table 100 priority 100",
    ] {
        assert!(
            done.calls.iter().any(|made| made == call),
            "{call}: {:?}",
            done.calls
        );
    }
}

/// 0.5.3 runs the image under the same tag, and gives its gateways no `SESSIONS_NET`: the sessions
/// share the one network the gateway starts on beside its egress.
#[test]
fn a_gateway_of_a_0_5_3_server_sends_everything_by_its_tunnel() {
    let gateway = Gateway::new();
    // As 0.5.3's `vpn.render` writes it.
    gateway.write(
        "env",
        "KIND=wireguard\nENDPOINT_HOST=192.0.2.10\nENDPOINT_PORT=51820\nENDPOINT_PROTO=udp\nDNS_UPSTREAM=\nWG_ADDRESS=10.2.0.2/32\nWG_MTU=\n",
    );
    gateway.write("wg0.conf", "[Interface]\n");
    let ruleset = gateway.ruleset();
    let nft = ruleset.to_string_lossy();
    let done = gateway.run(&["gateway"], "", &[("NFT", &nft)]);
    assert!(
        done.calls
            .iter()
            .any(|call| call == "ip route replace default dev wg0"),
        "{:?}\n{}",
        done.calls,
        done.output
    );
    assert!(
        !done
            .calls
            .iter()
            .any(|call| call.contains("rule add") || call.contains(" table ")),
        "{:?}",
        done.calls
    );
    let rules = std::fs::read_to_string(&ruleset).expect("a ruleset");
    assert!(
        rules.contains(r#"iifname != { "eth0", "wg0", "lo" } oifname "wg0" accept"#),
        "{rules}"
    );

    let gateway = Gateway::new();
    openvpn_profile(&gateway, "client\ndev tun\n");
    let done = gateway.run(&["gateway"], "", &[]);
    let line = done
        .calls
        .iter()
        .find(|call| call.starts_with("openvpn "))
        .unwrap_or_else(|| panic!("openvpn ran: {}", done.output));
    assert!(
        line.contains("--redirect-gateway def1") && !line.contains("--route-noexec"),
        "{line}"
    );
}

#[test]
fn a_hub_that_stops_before_its_rules_are_in_forwards_nothing() {
    let hub = Gateway::new();
    hub.write("env", "KIND=wireguard\nENDPOINT_HOST=vpn.example\nENDPOINT_PORT=51820\nENDPOINT_PROTO=udp\nHUB_ADDRESS=10.231.0.1/16\n");
    hub.write("hub.key", "a-key\n");
    hub.fake(
        "cat",
        "#!/bin/sh\n[ \"$*\" != /proc/sys/net/ipv4/ip_forward ] || { echo 1; exit; }\nexec /bin/cat \"$@\"\n",
    );
    hub.fake("getent", "#!/bin/sh\nexit 2\n");
    hub.fake(
        "nft",
        "#!/bin/sh\ngrep -E \"^table|^flush|hook forward\" >> \"$LOG\"\n",
    );
    hub.fake("ip", "#!/bin/sh\n[ \"$*\" != \"-4 route show default\" ] || echo \"default via 10.0.0.1 dev eth0\"\n[ \"$1 $2\" != \"link add\" ] || echo \"ip $*\" >> \"$LOG\"\n");
    let done = hub.run(&["hub"], "", &[]);
    assert!(done.output.contains("cannot resolve"), "{}", done.output);
    let calls: Vec<&str> = done.calls.iter().map(|call| call.trim()).collect();
    assert_eq!(
        calls[..3],
        [
            "table inet sealskin_hold {",
            "type filter hook forward priority -10; policy drop;",
            "ip link add hub0 type wireguard",
        ]
    );
    assert!(!calls.contains(&"flush ruleset"), "{calls:?}");
}

#[test]
fn the_router_forwards_the_sessions_to_the_servers_network_alone_and_relays_and_answers() {
    let router = Gateway::new();
    router.fake("dnsmasq", DNSMASQ);
    // The relay stays up while the resolver is gone, so the router stops on the resolver alone.
    router.fake(
        "sealskin-relay",
        "#!/bin/sh\n[ \"$(ulimit -Sn)\" = \"$(ulimit -Hn)\" ] || set -- \"$@\" \"held to $(ulimit -Sn)\"\n\
         echo \"sealskin-relay $*\" >> \"$LOG\"\n",
    );
    let ruleset = router.ruleset();
    let nft = ruleset.to_string_lossy();
    let done = router.run(
        &["router"],
        "",
        &[("SESSIONS_NET", "10.232.0.0/16"), ("NFT", &nft)],
    );
    assert!(
        done.output.contains(
            "routing the sessions in 10.232.0.0/16 out through 10.0.0.0/24 on eth0, relaying their broadcast and multicast"
        ),
        "{}",
        done.output
    );
    let rules = std::fs::read_to_string(&ruleset).expect("a ruleset");
    for rule in [
        r#"iifname != "eth0" oifname "eth0" ip saddr 10.232.0.0/16 ct state != { established, related } ip dscp set 3"#,
        r#"iifname != "eth0" oifname "eth0" ip saddr 10.232.0.0/16 accept"#,
        r#"iifname "eth0" oifname != "eth0" ct state established,related accept"#,
        r#"oifname "eth0" ip saddr 10.232.0.0/16 masquerade"#,
        r#"iifname "eth0" ip protocol igmp accept"#,
        r#"iifname "eth0" meta l4proto udp accept"#,
        r#"meta nfproto ipv4 iifname != { "eth0", "lo" } fib saddr . iif oif missing drop"#,
        r#"iifname != "eth0" meta l4proto udp fib daddr . iif type local accept"#,
        r#"iifname "eth0" oifname != "eth0" ip daddr 10.232.0.0/16 ct state new accept"#,
        "type filter hook forward priority 0; policy drop;",
    ] {
        assert!(rules.contains(rule), "{rule}\n{rules}");
    }
    // What a session of another server on this network starts is refused before the rest is taken.
    for (refused, taken) in [
        (
            r#"iifname "eth0" ip dscp 3 drop"#,
            r#"iifname "eth0" meta l4proto udp accept"#,
        ),
        (
            r#"iifname "eth0" oifname != "eth0" ct state new ip dscp 3 drop"#,
            r#"iifname "eth0" oifname != "eth0" ip daddr 10.232.0.0/16 ct state new accept"#,
        ),
    ] {
        assert!(rules.contains(refused), "{refused}\n{rules}");
        assert!(rules.find(refused) < rules.find(taken), "{refused}");
    }
    assert!(
        !rules.contains("flush ruleset"),
        "Docker's resolver keeps its rules"
    );
    let mut calls = done.calls;
    // The relay starts in the background, and may write after the router stopped.
    for _ in 0..50 {
        if calls.iter().any(|call| call.starts_with("sealskin-relay")) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
        calls.extend(
            std::fs::read_to_string(router.root.path().join("log"))
                .unwrap_or_default()
                .lines()
                .map(str::to_owned),
        );
    }
    for call in [
        "dnsmasq --no-resolv --no-hosts --cache-size=1000 --bind-dynamic --except-interface=eth0 --server=127.0.0.11 --bogus-nxdomain=10.232.0.0/16 --pid-file=STATE/dnsmasq.pid",
        "sealskin-relay eth0 10.232.0.0/16",
    ] {
        assert!(calls.iter().any(|made| made == call), "{call}: {calls:?}");
    }
}

#[test]
fn a_router_that_is_told_to_stop_does_at_once() {
    let router = Gateway::new();
    router.fake(
        "dnsmasq",
        "#!/bin/sh\nsleep 9 > /dev/null 2>&1 &\necho $! > \"$SEALSKIN_VPN_STATE/dnsmasq.pid\"\n",
    );
    router.fake(
        "sealskin-relay",
        "#!/bin/sh\nexec sleep 9 > /dev/null 2>&1\n",
    );
    let mut command = router.command(&["router"], &[("SESSIONS_NET", "10.232.0.0/16")]);
    let mut running = command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("sh");
    let healthy = router.state().join("healthy");
    let started = std::time::Instant::now();
    while !healthy.exists() {
        assert!(started.elapsed().as_secs() < 9, "it did not come up");
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    let told = std::time::Instant::now();
    let pid = running.id().to_string();
    assert!(
        Command::new("kill")
            .arg(&pid)
            .status()
            .expect("kill")
            .success()
    );
    // The first process of a container gets the signal only where it takes it, and then has a code.
    assert_eq!(running.wait().expect("ended").code(), Some(143));
    assert!(told.elapsed().as_secs() < 3, "after {:?}", told.elapsed());
}

/// A server's network made `internal` hands the router no default route.
#[test]
fn the_router_serves_a_servers_network_without_a_way_out() {
    let router = Gateway::new();
    router.fake("dnsmasq", DNSMASQ);
    router.fake("sealskin-relay", "#!/bin/sh\n");
    router.fake("sleep", "#!/bin/sh\n");
    router.fake(
        "ip",
        "#!/bin/sh\ncase \"$*\" in\n\
         \x20 \"-4 -o addr show scope global\") printf \"4: eth1    inet 10.232.0.34/27 scope global eth1\\n3: eth0    inet 10.0.0.2/24 scope global eth0\\n\" ;;\n\
         \x20 \"-4 route show table main scope link dev eth0\") echo \"10.0.0.0/24 proto kernel src 10.0.0.2\" ;;\nesac\n",
    );
    let sessions = [("SESSIONS_NET", "10.232.0.0/16")];
    let done = router.run(&["router"], "", &sessions);
    assert!(
        done.output
            .contains("routing the sessions in 10.232.0.0/16 out through 10.0.0.0/24 on eth0"),
        "{}",
        done.output
    );
    let done = router.run(&["gateway"], "", &sessions);
    assert!(
        done.output.contains("no route to reach anything through"),
        "a gateway reaches its endpoint or stops: {}",
        done.output
    );
}

#[test]
fn a_sessions_resolver_answers_through_dockers_and_refuses_the_sessions_addresses() {
    let resolver = Gateway::new();
    resolver.fake("dnsmasq", DNSMASQ);
    let done = resolver.run(&["resolver"], "", &[("SESSIONS_NET", "10.232.0.0/16")]);
    assert!(
        done.output
            .contains("answering a session's names through Docker's resolver on eth0"),
        "{}",
        done.output
    );
    assert_eq!(
        done.calls,
        [
            "dnsmasq --no-resolv --no-hosts --cache-size=1000 --bind-dynamic --except-interface=eth0 --server=127.0.0.11 --bogus-nxdomain=10.232.0.0/16 --pid-file=STATE/dnsmasq.pid"
        ]
    );
}

#[test]
fn hostroute_sets_and_removes_its_own_route_alone() {
    // `ip` answers with what $ROUTES holds: a route of a sealskin server's, through this one's
    // network (`ours`) or another's, whose router answers (`theirs`) or not (`gone`), or a route
    // of anything else's (`other`), or none.
    let ip = "#!/bin/sh\ncase \"$*\" in\n\
              \x20 *\"show exact\"*proto*) case \"$ROUTES\" in\n\
              \x20\x20   ours) echo \"10.232.0.0/16 via 172.18.0.9 dev br-ours\" ;;\n\
              \x20\x20   theirs|gone) echo \"10.232.0.0/16 via 172.19.0.9 dev br-theirs\" ;; esac ;;\n\
              \x20 *\"show exact\"*) [ -n \"$ROUTES\" ] && echo \"10.232.0.0/16 via 192.0.2.1 dev eth0\" ;;\n\
              \x20 *\"route get\"*) echo \"$4 dev br-ours src 172.18.0.1 uid 0\" ;;\n\
              \x20 *\"neigh show\"*) [ \"$ROUTES\" = gone ] && echo \"$4 dev br-theirs FAILED\" || echo \"$4 dev br-theirs lladdr 02:42:00:00:00:09 REACHABLE\" ;;\n\
              \x20 *) echo \"ip $*\" >> \"$LOG\" ;;\nesac\nexit 0\n";
    let run = |args: &[&str], routes: &str| {
        let host = Gateway::new();
        host.fake("ip", ip);
        host.fake("ping", "#!/bin/sh\nexit 1\n");
        host.run(args, "", &[("ROUTES", routes)])
    };
    let replaced = "ip route replace 10.232.0.0/16 via 172.18.0.10 proto 246";
    for (routes, calls, why) in [
        (
            "",
            vec!["ip route add 10.232.0.0/16 via 172.18.0.10 proto 246"],
            None,
        ),
        ("ours", vec![replaced], None),
        ("gone", vec![replaced], None),
        (
            "theirs",
            vec![],
            Some("another server on this host routes 10.232.0.0/16 through 172.19.0.9"),
        ),
        (
            "other",
            vec![],
            Some("already routes 10.232.0.0/16 otherwise"),
        ),
    ] {
        let done = run(
            &["hostroute", "add", "10.232.0.0/16", "172.18.0.10"],
            routes,
        );
        assert_eq!(done.ok, why.is_none(), "{routes}: {}", done.output);
        assert_eq!(done.calls, calls, "{routes}");
        assert!(done.output.contains(why.unwrap_or_default()), "{routes}");
    }
    // The route found on the network given, or anywhere; a router named is not looked for.
    let ours = "ip route del 10.232.0.0/16 via 172.18.0.9 proto 246";
    let named = "ip route del 10.232.0.0/16 via 172.18.0.7 proto 246";
    for (through, call) in [
        (vec![], ours),
        (vec!["172.18.0.0/16"], ours),
        (vec!["172.18.0.7"], named),
    ] {
        let mut args = vec!["hostroute", "del", "10.232.0.0/16"];
        args.extend(&through);
        let done = run(&args, "ours");
        assert!(done.ok, "{}", done.output);
        assert_eq!(done.calls, [call], "{through:?}");
    }
}

#[test]
fn route_replaces_the_default_route() {
    let done = Gateway::new().run(&["route", "10.232.0.2"], "", &[]);
    assert!(done.ok, "{}", done.output);
    assert_eq!(done.calls, ["ip route replace default via 10.232.0.2"]);
}

#[test]
fn a_gateway_docker_starts_again_waits_for_a_tunnel_of_its_own() {
    // Docker starts a stopped container over the files of its last run, which marked its tunnel up.
    let gateway = Gateway::new();
    openvpn_profile(&gateway, "client\ndev tun\n");
    let state: &Path = &gateway.state();
    std::fs::create_dir(state).expect("a directory");
    for name in ["tun-up", "healthy"] {
        std::fs::write(state.join(name), "").expect("written");
    }
    std::fs::write(state.join("dns"), "10.8.0.1\n").expect("written");
    let done = gateway.run(&["gateway"], "", &SESSIONS);
    assert!(
        done.output.contains("OpenVPN did not come up"),
        "{}",
        done.output
    );
    assert!(!state.join("healthy").exists());
}

#[test]
fn a_gateway_whose_openvpn_ends_does_not_wait_for_its_tunnel() {
    // OpenVPN removes its PID file as it exits, which it does once a provider refuses its sign-in.
    let gateway = Gateway::new();
    openvpn_profile(&gateway, "client\ndev tun\n");
    gateway.fake("openvpn", "#!/bin/sh\nexit 0\n");
    let started = Instant::now();
    let done = gateway.run(&["gateway"], "", &SESSIONS);
    assert!(
        done.output.contains("OpenVPN did not come up"),
        "{}",
        done.output
    );
    assert!(
        started.elapsed() < Duration::from_secs(30),
        "noticed after {:?}",
        started.elapsed()
    );
}

#[test]
fn a_gateway_waits_for_an_openvpn_slow_to_write_its_pid_file() {
    // The daemon writes it on its own, after the command that started it has returned.
    let gateway = Gateway::new();
    openvpn_profile(&gateway, "client\ndev tun\n");
    gateway.fake(
        "openvpn",
        "#!/bin/sh\nwhile [ \"$1\" != --writepid ]; do shift; done\n\
         { sleep 2; sleep 20 & echo $! > \"$2\"; touch \"${2%/*}/tun-up\"; } > /dev/null 2>&1 &\n",
    );
    let done = gateway.run(&["gateway"], "", &SESSIONS);
    assert!(
        done.calls
            .iter()
            .any(|call| call.starts_with("ip rule add from ")),
        "its sessions are routed: {:?}\n{}",
        done.calls,
        done.output
    );
}
