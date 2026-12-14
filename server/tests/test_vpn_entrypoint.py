"""The VPN gateway image's entrypoint: the spokes' preshared keys, and the OpenVPN it starts.

`wg`, `ip`, `nft`, `ping`, `getent` and `openvpn` are stand-ins on PATH that log what they were
asked, so the commands the hub, the spoke and the gateway run are checked here: a preshared key
reaches `wg` on its stdin, never on a command line; OpenVPN takes a profile with a static key,
which OpenVPN 2.7 refuses unless told, and runs without its kernel data channel (DCO); and a
gateway Docker starts again waits for a tunnel of its own rather than the last run's.
"""

import os
import subprocess

import pytest

ENTRYPOINT = os.path.join(os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__)))), "vpn", "entrypoint.sh")
OLD = "b2xkc3Bva2Utb2xkc3Bva2Utb2xkc3Bva2Utb2xkc3Bv"
NEW = "bmV3c3Bva2UtbmV3c3Bva2UtbmV3c3Bva2UtbmV3c3Bv"
PSK = "cHJlc2hhcmVkLXByZXNoYXJlZC1wcmVzaGFyZWQtcHJl"

FAKES = {
    # Each call is a line of arguments, a file under the key directory named `KEYS/<its name>`, and
    # then a line `read <name> <content>` for each such file, its lines joined.
    "wg": (
        '#!/bin/sh\nline=wg\nreads=""\nfor arg in "$@"; do\n  case "$arg" in\n'
        '    "$SEALSKIN_VPN_WG_KEYS"/*) base=${arg##*/}; line="$line KEYS/${base%%.*}"; reads="$reads|read ${base%%.*} $(paste -sd " " "$arg")" ;;\n'
        '    *) line="$line $arg" ;;\n  esac\ndone\necho "$line" >> "$LOG"\n'
        '[ -z "$reads" ] || printf "%s\\n" "${reads#|}" | tr "|" "\\n" >> "$LOG"\n'
    ),
    "ip": (
        '#!/bin/sh\ncase "$*" in\n  "-4 route show default") echo "default via 10.0.0.1 dev eth0" ;;\n  "link show"*) exit 1 ;;\n'
        '  "-o link show") printf "1: lo: <LOOPBACK>\\n2: tunl0@NONE: <NOARP>\\n3: eth0@if9: <UP>\\n4: eth1@if10: <UP>\\n" ;;\n'
        '  "-4 -o addr show scope global") printf "3: eth0    inet 10.0.0.2/24 scope global eth0\\n4: eth1    inet 172.30.0.2/24 scope global eth1\\n" ;;\n'
        '  "-4 -o addr show dev eth1") echo "3: eth1    inet 172.30.0.2/24 brd 172.30.0.255 scope global eth1" ;;\nesac\nexit 0\n'
    ),
    # Started as a daemon that is already gone: the gateway stops once it has the arguments.
    "openvpn": '#!/bin/sh\necho "openvpn $*" >> "$LOG"\nwhile [ "$#" -gt 0 ]; do [ "$1" = --writepid ] && echo $$ > "$2"; shift; done\n',
    "getent": '#!/bin/sh\necho "$2 STREAM $2"\n',
    "nft": "#!/bin/sh\ncat > /dev/null\n",
    "ping": "#!/bin/sh\nexit 0\n",
}


@pytest.fixture
def gateway(tmp_path):
    bin_dir = tmp_path / "bin"
    bin_dir.mkdir()
    for name, body in FAKES.items():
        (bin_dir / name).write_text(body)
        (bin_dir / name).chmod(0o755)
    conf = tmp_path / "conf"
    conf.mkdir()
    log = tmp_path / "log"

    def run(*args, stdin="", **env):
        environment = {
            "PATH": f"{bin_dir}:{os.environ['PATH']}",
            "LOG": str(log),
            "SEALSKIN_VPN_CONF": str(conf),
            "SEALSKIN_VPN_STATE": str(tmp_path / "state"),
            "SEALSKIN_VPN_WG_KEYS": str(tmp_path / "wg"),
            **env,
        }
        done = subprocess.run(["sh", ENTRYPOINT, *args], input=stdin, capture_output=True, text=True, env=environment, timeout=30)
        calls = log.read_text().splitlines() if log.exists() else []
        log.unlink(missing_ok=True)
        return done, calls

    run.conf = conf
    run.keys = tmp_path / "wg"
    return run


def _left(gateway):
    """The key files left in the key directory, which wg's every call removes."""
    return sorted(p.name for p in gateway.keys.iterdir()) if gateway.keys.exists() else []


def test_a_spoke_added_to_a_running_hub_gets_its_preshared_key_from_stdin(gateway):
    done, calls = gateway("peer", NEW, "10.231.0.9/32", stdin=PSK + "\n")
    assert done.returncode == 0, done.stdout + done.stderr
    assert calls == [f"wg set hub0 peer {NEW} preshared-key KEYS/psk allowed-ips 10.231.0.9/32", f"read psk {PSK}"]
    assert PSK not in done.stdout + done.stderr
    assert _left(gateway) == []


def test_a_spoke_without_a_key_is_added_without_one(gateway):
    done, calls = gateway("peer", OLD, "10.231.0.8/32")
    assert done.returncode == 0 and calls == [f"wg set hub0 peer {OLD} allowed-ips 10.231.0.8/32"]


def test_peer_alone_answers_that_the_hub_takes_preshared_keys(gateway):
    done, calls = gateway("peer")
    assert done.returncode == 0 and calls == []


def test_a_hub_that_starts_again_holds_each_spokes_key_and_none_for_one_without(gateway):
    (gateway.conf / "peers").write_text(f"{OLD} 10.231.0.8/32\n{NEW} 10.231.0.9/32\n")
    (gateway.conf / "psks").write_text(f"{NEW} {PSK}\n")
    done, calls = gateway("peers")
    assert done.returncode == 0, done.stdout + done.stderr
    assert calls == [
        f"wg set hub0 peer {OLD} allowed-ips 10.231.0.8/32",
        f"wg set hub0 peer {NEW} preshared-key KEYS/psk allowed-ips 10.231.0.9/32",
        f"read psk {PSK}",
    ]
    assert _left(gateway) == []


def test_a_hub_secret_from_an_earlier_server_has_no_psks_and_its_spokes_no_keys(gateway):
    (gateway.conf / "peers").write_text(f"{OLD} 10.231.0.8/32\n")
    done, calls = gateway("peers")
    assert done.returncode == 0 and calls == [f"wg set hub0 peer {OLD} allowed-ips 10.231.0.8/32"]


SPOKE = {
    "SPOKE_PRIVATE_KEY": "c3Bva2UtcHJpdmF0ZS1rZXktc3Bva2UtcHJpdmF0ZS0=",
    "SPOKE_ADDRESS": "10.231.0.9/32",
    "HUB_PUBLIC_KEY": "aHViLXB1YmxpYy1rZXktaHViLXB1YmxpYy1rZXktaHU=",
    "HUB_ENDPOINT": "10.96.0.50:51820",
    "HUB_ADDRESS": "10.231.0.1",
}


@pytest.mark.parametrize("psk", [PSK, None])
def test_a_spoke_holds_the_preshared_key_the_server_gave_it_or_none(gateway, psk):
    env = {**SPOKE, **({"SPOKE_PRESHARED_KEY": psk} if psk else {})}
    done, calls = gateway("spoke", **env)
    # The stand-in `ip` has no wg0 for the spoke to watch, so it stops there, its setup done.
    assert "the spoke interface is gone" in done.stdout, done.stdout + done.stderr
    hub = SPOKE["HUB_PUBLIC_KEY"]
    expected = [
        f"wg set wg0 private-key KEYS/spoke-key peer {hub} endpoint 10.96.0.50:51820 allowed-ips 0.0.0.0/0 persistent-keepalive 25",
        f"read spoke-key {SPOKE['SPOKE_PRIVATE_KEY']}",
    ]
    if psk:
        expected += [f"wg set wg0 peer {hub} preshared-key KEYS/spoke-psk", f"read spoke-psk {psk}"]
    assert calls == expected
    assert PSK not in done.stdout + done.stderr
    assert _left(gateway) == []


def test_a_wireguard_profile_reaches_wg_in_a_file_of_its_own_removed_after(gateway):
    (gateway.conf / "env").write_text("KIND=wireguard\nENDPOINT_HOST=192.0.2.10\nENDPOINT_PORT=51820\nENDPOINT_PROTO=udp\nDNS_UPSTREAM=\nWG_ADDRESS=10.2.0.2/32\nWG_MTU=\n")
    (gateway.conf / "wg0.conf").write_text(f"[Interface]\nPrivateKey = {OLD}\n\n[Peer]\nPublicKey = {NEW}\nEndpoint = vpn.example:51820\n")
    done, calls = gateway("gateway")
    (setconf,) = [i for i, c in enumerate(calls) if c.startswith("wg setconf")]
    assert calls[setconf] == "wg setconf wg0 KEYS/wg0-conf"
    assert calls[setconf + 1] == f"read wg0-conf [Interface] PrivateKey = {OLD}  [Peer] PublicKey = {NEW} Endpoint = 192.0.2.10:51820"
    assert _left(gateway) == []
    assert OLD not in done.stdout + done.stderr


def _openvpn_profile(gateway, template):
    (gateway.conf / "env").write_text("KIND=openvpn\nENDPOINT_HOST=192.0.2.10\nENDPOINT_PORT=1194\nENDPOINT_PROTO=udp\nDNS_UPSTREAM=\n")
    (gateway.conf / "client.ovpn").write_text(template)


def _openvpn_args(calls):
    (line,) = [c for c in calls if c.startswith("openvpn ")]
    return line.split()


@pytest.mark.parametrize(
    "template,static",
    [
        ("client\ndev tun\nremote-cert-tls server\n<ca>\nCA\n</ca>\n", False),
        ("client\n<tls-crypt>\nKEY\n</tls-crypt>\nsetenv secret_marker 1\n", False),
        ("dev tun\nifconfig 10.8.0.2 10.8.0.1\n<secret>\nKEY\n</secret>\n", True),
        ("dev tun\nsecret static.key 1\n", True),
    ],
)
def test_openvpn_lets_a_static_key_through_and_keeps_dco_off(gateway, template, static):
    _openvpn_profile(gateway, template)
    done, calls = gateway("gateway")
    assert "OpenVPN did not come up" in done.stdout, done.stdout + done.stderr
    args = _openvpn_args(calls)
    assert "--disable-dco" in args
    assert ("--allow-deprecated-insecure-static-crypto" in args) == static
    assert args[args.index("--remote") + 1 : args.index("--remote") + 4] == ["192.0.2.10", "1194", "udp"]


def test_a_gateway_serves_the_sessions_on_its_addressed_interface_beside_a_fallback_tunnel(gateway):
    # A host with ipip loaded puts `tunl0` in every namespace, listed before the container's own links.
    _openvpn_profile(gateway, "client\ndev tun\n")
    done, _ = gateway("gateway")
    assert "via eth0, sessions on eth1 (172.30.0.2)" in done.stdout, done.stdout + done.stderr


def test_a_gateway_docker_starts_again_waits_for_a_tunnel_of_its_own(gateway, tmp_path):
    # Docker starts a stopped container over the files of its last run, which marked its tunnel up.
    _openvpn_profile(gateway, "client\ndev tun\n")
    state = tmp_path / "state"
    state.mkdir()
    for name in ("tun-up", "healthy"):
        (state / name).touch()
    (state / "dns").write_text("10.8.0.1\n")
    done, _ = gateway("gateway")
    assert "OpenVPN did not come up" in done.stdout, done.stdout + done.stderr
    assert not (state / "healthy").exists()
