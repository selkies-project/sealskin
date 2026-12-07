"""The VPN gateway image's entrypoint and the OpenVPN it starts.

`ip`, `nft`, `ping`, `getent` and `openvpn` are stand-ins on PATH that log what they were asked,
so the commands the gateway runs are checked here: OpenVPN takes a profile with a static key,
which OpenVPN 2.7 refuses unless told, and runs without its kernel data channel (DCO); and a
gateway Docker starts again waits for a tunnel of its own rather than the last run's.
"""

import os
import subprocess

import pytest

ENTRYPOINT = os.path.join(os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__)))), "vpn", "entrypoint.sh")
FAKES = {
    "ip": (
        '#!/bin/sh\ncase "$*" in\n  "-4 route show default") echo "default via 10.0.0.1 dev eth0" ;;\n  "link show"*) exit 1 ;;\n'
        '  "-o link show") printf "1: lo: <LOOPBACK>\\n2: eth0@if9: <UP>\\n3: eth1@if10: <UP>\\n" ;;\n'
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
            **env,
        }
        done = subprocess.run(["sh", ENTRYPOINT, *args], input=stdin, capture_output=True, text=True, env=environment, timeout=30)
        calls = log.read_text().splitlines() if log.exists() else []
        log.unlink(missing_ok=True)
        return done, calls

    run.conf = conf
    return run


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
