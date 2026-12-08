"""The key exchange of the node's TLS: the hybrid X25519MLKEM768 first, classical clients still served.

A connection recorded today can be read the day a quantum computer breaks its key exchange, so the
proxy's listeners and the calls between nodes settle on X25519MLKEM768 wherever both ends offer it,
and still take a client that offers a classical group alone. Nothing in the node picks the groups:
Caddy's defaults put the hybrid first on its listeners, Go's on its connections to other nodes, and
OpenSSL's (3.5 and later) on Python's peer client. The peer listener also serves an ML-DSA
certificate before its ECDSA one where Caddy, built with Go 1.27, loads that key, and the ECDSA
one to every client that offers no ML-DSA signature, such as a node on an older Caddy. These tests
hold both against the `openssl` command line tool on loopback. They need OpenSSL 3.5 or later in Python and on PATH, and Caddy on
PATH for the proxy's, and skip without them; `SEALSKIN_TLS_TESTS=required` makes a missing tool a
failure, for a run on the image's own Alpine. `SEALSKIN_EXPECT_PQ_CERT` (1 or 0) names whether
that Caddy loads an ML-DSA key.
"""

import contextlib
import http.server
import os
import re
import shutil
import socket
import ssl
import subprocess
import threading
import time

import httpx
import pytest
from cryptography.hazmat.primitives import hashes
from cryptography.hazmat.primitives.asymmetric import ec

from app import cluster
from tests.conftest import PROXY_SECRET

TEMPLATE = os.path.join(os.path.dirname(os.path.dirname(os.path.abspath(__file__))), "app", "Caddyfile.tpl")
HYBRID = "X25519MLKEM768"
#: Before the conftest turns the Caddy probe off for every test.
CADDY_LOADS = cluster._caddy_loads
SID = "3487533d-0e2d-47e1-a1a9-9620aee90512"


def _require(condition, reason):
    """Skip without what a test needs, or fail where the run says it must be there."""
    if condition:
        return
    if os.environ.get("SEALSKIN_TLS_TESTS") == "required":
        pytest.fail(reason)
    pytest.skip(reason)


def _openssl_cli():
    """Return the `openssl` on PATH when it is 3.5 or later, the first with the hybrid group."""
    tool = shutil.which("openssl")
    if not tool:
        return None
    found = re.match(r"OpenSSL (\d+)\.(\d+)", subprocess.run([tool, "version"], capture_output=True, text=True).stdout)
    return tool if found and (int(found[1]), int(found[2])) >= (3, 5) else None


@pytest.fixture
def openssl():
    tool = _openssl_cli()
    _require(tool, "no openssl 3.5 or later on PATH")
    return tool


@pytest.fixture
def peer_pair(monkeypatch):
    """This node's peer certificate and key, and the trust bundle naming its certificates alone."""
    for name, value in (("_trust_text", ""), ("_client", None), ("_sync_client", None)):
        monkeypatch.setattr(cluster, name, value)
    monkeypatch.setattr(cluster, "_caddy_loads", CADDY_LOADS)
    cluster._ensure_peer_certificate()
    monkeypatch.setattr(cluster, "_pq_certificate", cluster._ensure_pq_certificate())
    cluster._write_trust(cluster.own_peer_certificates())
    return cluster.peer_certificate_paths()


def _free_port():
    with socket.socket() as probe:
        probe.bind(("127.0.0.1", 0))
        return probe.getsockname()[1]


def _wait_listening(port, process):
    for _ in range(200):
        assert process.poll() is None, f"the listener of port {port} exited: {process.returncode}"
        with contextlib.suppress(OSError), socket.create_connection(("127.0.0.1", port), timeout=0.2):
            return
        time.sleep(0.05)
    raise AssertionError(f"nothing listens on port {port}")


@contextlib.contextmanager
def _started(command, port, log=subprocess.DEVNULL, **kwargs):
    # stdin stays open: `s_server` ends a connection at the end of its own input.
    process = subprocess.Popen(command, stdin=subprocess.PIPE, stdout=log, stderr=log, **kwargs)
    try:
        _wait_listening(port, process)
        yield process
    finally:
        process.kill()
        process.wait()


@contextlib.contextmanager
def _s_server(openssl, cert, key, groups):
    """An `openssl s_server` on loopback that takes TLS 1.3 over `groups` alone and answers any GET with its status page."""
    port = _free_port()
    command = [openssl, "s_server", "-accept", f"127.0.0.1:{port}", "-tls1_3", "-groups", groups, "-cert", cert, "-key", key, "-www"]
    with _started(command, port):
        yield port


def _s_client(openssl, port, *options):
    """Return the version and group a handshake of `openssl s_client` with `options` settled on, or `None`."""
    done = subprocess.run(
        [openssl, "s_client", "-connect", f"127.0.0.1:{port}", "-servername", cluster.PEER_NAME, *options],
        input="", capture_output=True, text=True, timeout=10,
    )
    version = re.search(r"^Protocol: (TLSv1\.[23])$", done.stdout, re.M)
    if not version or "Cipher is (NONE)" in done.stdout:
        return None
    group = re.search(r"^Negotiated TLS1\.3 group: (\S+)$", done.stdout, re.M)
    if not group or group[1] == "<NULL>":
        group = re.search(r"^(?:Peer|Server) Temp Key: (?:ECDH, )?([^,]+),", done.stdout, re.M)
    return version[1], group[1] if group else None


def test_the_proxy_leaves_the_groups_to_caddys_defaults():
    with open(TEMPLATE, encoding="utf-8") as handle:
        caddyfile = handle.read()
    # A `curves` list replaces Caddy's defaults, which put the hybrid group first, wherever it is written.
    assert not re.search(r"^\s*(tls_)?curves\b", caddyfile, re.M)


def test_the_peer_client_settles_on_the_hybrid_group_and_takes_a_classical_one(openssl, peer_pair):
    _require(ssl.OPENSSL_VERSION_INFO[:2] >= (3, 5), f"Python's ssl is on {ssl.OPENSSL_VERSION}, which has no hybrid group")
    cert, key, _trust = peer_pair
    for groups, shared in ((HYBRID, HYBRID), ("X25519", "x25519")):
        with _s_server(openssl, cert, key, groups) as port, httpx.Client(verify=cluster._ssl_context()) as client:
            answer = client.get(f"https://127.0.0.1:{port}/", extensions={"sni_hostname": cluster.PEER_NAME})
        assert answer.status_code == 200, groups
        assert f"Shared groups: {shared}\n" in answer.text, answer.text
        assert "Protocol  : TLSv1.3" in answer.text


class _Route(http.server.BaseHTTPRequestHandler):
    """The API's answer to the proxy's sub-request: the session runs on the node at `peer`."""

    peer = ""

    def do_GET(self):
        self.send_response(200 if self.path == f"/internal/route/{SID}" else 404)
        self.send_header("X-Upstream-Peer", self.peer)
        self.send_header("Content-Length", "0")
        self.end_headers()

    def log_message(self, *_args):
        pass


@pytest.fixture
def proxy(openssl, peer_pair, tmp_path):
    """Caddy on the node's own Caddyfile, bound to loopback, with a stand-in API answering its sub-requests."""
    caddy = shutil.which("caddy")
    _require(caddy, "no caddy on PATH")
    cert, key, trust = peer_pair
    # The session site's own certificate, as a deployment's is not the peer one: one pool holds every site's
    # certificates, and a certificate both sites name is listed where it was loaded first.
    session_key = ec.generate_private_key(ec.SECP256R1())
    session_cert = cluster._self_signed(session_key, hashes.SHA256())
    served_cert, served_key = str(tmp_path / "session_cert.pem"), str(tmp_path / "session_key.pem")
    cluster._write_pair(served_cert, served_key, session_key, session_cert)
    cluster._write_trust(cluster._trust_text + session_cert)
    api = http.server.HTTPServer(("127.0.0.1", 0), _Route)
    threading.Thread(target=api.serve_forever, daemon=True).start()
    ports = {"session": _free_port(), "peer": _free_port()}
    with open(TEMPLATE, encoding="utf-8") as handle:
        config = handle.read()
    for placeholder, value in (
        ("{{API_PORT}}", str(api.server_address[1])),
        ("{{SESSION_PORT}}", str(ports["session"])),
        ("{{PEER_PORT}}", str(ports["peer"])),
        ("{{PEER_PQ_TLS}}", cluster.pq_tls_line()),
        ("{{PROXY_CERT_PATH}}", served_cert),
        ("{{PROXY_KEY_PATH}}", served_key),
        ("{{PEER_CERT_PATH}}", cert),
        ("{{PEER_KEY_PATH}}", key),
        ("{{PEER_TRUST_PATH}}", trust),
        ("{{PROXY_SECRET}}", PROXY_SECRET),
        # Loopback alone, and no admin endpoint to share with another Caddy on the host.
        ("{{TRUSTED_PROXIES}}", "        admin off\n        default_bind 127.0.0.1\n        servers {\n                protocols h1 h2\n        }"),
        ("{{HTTP_SITE}}", ""),
    ):
        config = config.replace(placeholder, value)
    assert "{{" not in config
    (tmp_path / "Caddyfile").write_text(config)
    home = str(tmp_path / "caddy-home")
    env = {**os.environ, "HOME": home, "XDG_CONFIG_HOME": home, "XDG_DATA_HOME": home}
    command = [caddy, "run", "--config", str(tmp_path / "Caddyfile"), "--adapter", "caddyfile"]
    try:
        with open(tmp_path / "caddy.log", "wb") as log, _started(command, ports["session"], log=log, env=env) as process:
            _wait_listening(ports["peer"], process)
            yield ports
    finally:
        api.shutdown()
        api.server_close()


@pytest.mark.parametrize("listener", ["session", "peer"])
def test_the_listeners_settle_on_the_hybrid_group_and_still_take_classical_clients(openssl, proxy, listener):
    port = proxy[listener]
    assert _s_client(openssl, port, "-groups", HYBRID) == ("TLSv1.3", HYBRID)
    # A client that offers every group it has, as browsers do, gets the hybrid too.
    assert _s_client(openssl, port) == ("TLSv1.3", HYBRID)
    assert _s_client(openssl, port, "-groups", "X25519") == ("TLSv1.3", "X25519")
    assert _s_client(openssl, port, "-groups", "P-256") == ("TLSv1.3", "prime256v1")
    assert _s_client(openssl, port, "-tls1_2") == ("TLSv1.2", "X25519")


def test_the_proxy_reaches_the_node_of_a_session_over_the_hybrid_group(openssl, proxy, peer_pair):
    cert, key, _trust = peer_pair
    # The other node, as its peer listener would be were it to offer the hybrid group alone.
    with _s_server(openssl, cert, key, HYBRID) as peer, httpx.Client(verify=cluster._ssl_context()) as client:
        _Route.peer = f"127.0.0.1:{peer}"
        # The proxy serves the peer pair here too, so the peer client's trust takes it.
        answer = client.get(f"https://127.0.0.1:{proxy['session']}/room/{SID}/", extensions={"sni_hostname": cluster.PEER_NAME})
    assert answer.status_code == 200, answer.text
    assert f"Shared groups: {HYBRID}\n" in answer.text, answer.text


def _signature(openssl, port, *options):
    """Return the signature type the server's certificate verified with in a TLS 1.3 handshake of `openssl s_client`."""
    done = subprocess.run(
        [openssl, "s_client", "-connect", f"127.0.0.1:{port}", "-servername", cluster.PEER_NAME, "-tls1_3", "-CAfile",
         cluster.peer_certificate_paths()[2], *options],
        input="", capture_output=True, text=True, timeout=10,
    )  # fmt: skip
    found = re.search(r"^Peer signature type: (\S+)$", done.stdout, re.M)
    return found[1] if found else None


def test_caddy_loads_an_ml_dsa_key_where_it_is_built_with_go_1_27(peer_pair):
    expected = os.environ.get("SEALSKIN_EXPECT_PQ_CERT")
    _require(expected in ("0", "1"), "SEALSKIN_EXPECT_PQ_CERT names no expectation")
    _require(shutil.which("caddy"), "no caddy on PATH")
    assert bool(cluster._pq_certificate) is (expected == "1")


def test_the_peer_listener_serves_ml_dsa_to_clients_that_offer_it_and_ecdsa_to_the_rest(openssl, proxy):
    ecdsa = "ecdsa_secp256r1_sha256"
    assert _signature(openssl, proxy["peer"], "-sigalgs", ecdsa) == ecdsa
    assert _signature(openssl, proxy["peer"]) == ("mldsa65" if cluster._pq_certificate else ecdsa)


def test_the_peer_client_trusts_the_certificate_the_listener_serves(openssl, proxy):
    _require(ssl.OPENSSL_VERSION_INFO[:2] >= (3, 5), f"Python's ssl is on {ssl.OPENSSL_VERSION}")
    with httpx.Client(verify=cluster._ssl_context()) as client:
        answer = client.get(f"https://127.0.0.1:{proxy['peer']}/internal/x", extensions={"sni_hostname": cluster.PEER_NAME})
    assert answer.status_code == 403
