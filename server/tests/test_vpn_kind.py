"""VPN hubs and spokes on a real cluster, through the server's own Kubernetes code.

`vpn/tests/kind.sh` makes a kind cluster, loads the image under test into it, starts an OpenVPN
server on the cluster's Docker network for the hubs to leave through, gives a namespace the
server's service account and Role from `kubernetes/sealskin.yml`, and runs this module with the
`SEALSKIN_KIND_*` settings below. Elsewhere it skips; with `SEALSKIN_KIND_TESTS=required` it
fails instead.

The server's API client, signed in with that service account's token, starts the hubs
(`vpn_kube.acquire`), adds each spoke to its running hub over `pods/exec`, a preshared key on
stdin, writes the spokes' Secrets and session pods (`KubernetesProvider`), and starts a deleted
hub again (`vpn_kube.reconcile`). What the hubs and spokes hold is read over the same exec from
`wg show`, which prints keys hidden.
"""

import asyncio
import os
import ssl
import time

import pytest

from app import vpn, vpn_kube
from app.providers import kubernetes_provider as kp
from app.settings import settings
from app.state import state

NAMES = ("API", "CA", "TOKEN", "NAMESPACE", "IMAGE", "PREVIOUS_IMAGE", "PROFILE", "PASSWORD", "LOCAL_CIDRS", "SERVER_TUN_IP")
#: The API server, its CA and the service account's token (files), the namespace, the image under
#: test and the previous release's, the OpenVPN server's config and its password (files), the
#: cluster's networks for `vpn_local_cidrs`, and the address the server answers on in its tunnel.
KIND = {name: os.environ.get(f"SEALSKIN_KIND_{name}", "") for name in NAMES}

pytestmark = pytest.mark.skipif(
    not all(KIND.values()) and os.environ.get("SEALSKIN_KIND_TESTS") != "required",
    reason="no kind cluster; vpn/tests/kind.sh makes one and runs these",
)


@pytest.fixture
async def cluster(monkeypatch):
    verify = ssl.create_default_context(cafile=KIND["CA"])
    # Cluster CAs often lack the key identifiers strict mode demands, as `KubeClient.in_cluster` allows.
    verify.verify_flags &= ~ssl.VERIFY_X509_STRICT
    client = kp.KubeClient(KIND["API"], KIND["NAMESPACE"], verify, token_path=KIND["TOKEN"])
    monkeypatch.setattr(kp, "_client", client)
    monkeypatch.setattr(state, "instance_name", "kind")
    monkeypatch.setattr(settings, "vpn_image", KIND["IMAGE"])
    monkeypatch.setattr(settings, "vpn_local_cidrs", KIND["LOCAL_CIDRS"])
    monkeypatch.setattr(vpn_kube, "_takes_psk", set())
    # What a test leaves stays for `kind.sh` to show when it fails; the cluster goes with the run.
    yield client
    await client.http.aclose()


def _profile(name):
    """Import the OpenVPN server's config as an administrator does, a profile of its own per call."""
    with open(KIND["PROFILE"], "rb") as handle:
        data = handle.read()
    with open(KIND["PASSWORD"], encoding="utf-8") as handle:
        password = handle.read().strip()
    (record,) = vpn.import_profiles(name, "provider.ovpn", data, username="sealskin", password=password)
    return record, record["endpoints"][0]


async def _until(check, seconds, what):
    deadline = time.monotonic() + seconds
    while True:
        try:
            if await check():
                return
        except kp.KubeError:
            pass
        if time.monotonic() > deadline:
            raise AssertionError(f"not {what} in {seconds} s")
        await asyncio.sleep(2)


async def _ready(client, name):
    return vpn_kube._ready(await client.request("GET", client.path("pods", name)))


async def _session(client, session_id, info):
    """Start a session's pod as `KubernetesProvider.launch` does: its spoke Secret, the pod with the spoke sidecar, and the Secret owned by the pod."""
    provider = kp.KubernetesProvider({"provider_config": {"image": KIND["IMAGE"], "port": 8080}})
    manifest = provider._pod_manifest(session_id, {}, None, None, None, vpn=info)
    # The session's own container idles; the image's entrypoint runs what it does not know.
    manifest["spec"]["containers"][0]["args"] = ["sleep", "3600"]
    await provider._spoke_secret(session_id, info["spoke"])
    pod = await provider._create(session_id, manifest)
    await provider._own_spoke_secret(session_id, pod)
    name = pod["metadata"]["name"]
    await _until(lambda: _ready(client, name), 180, f"the session pod {name} ready")
    return name


async def _reaches_the_server(client, pod):
    """Whether the session's own container reaches the OpenVPN server's tunnel address, through its spoke and hub."""
    try:
        await client.exec(pod, "app", ["ping", "-c", "2", "-W", "3", KIND["SERVER_TUN_IP"]])
    except kp.KubeError:
        return False
    return True


async def _peer(client, pod, container, interface, peer):
    """Return whether an interface holds a preshared key for a peer, and whether it had a handshake with it."""
    shown = await client.exec(pod, container, ["wg", "show", interface])
    current, key, handshake = "", False, False
    for line in shown.splitlines():
        line = line.strip()
        if line.startswith("peer: "):
            current = line.split(" ", 1)[1]
        elif current == peer and line == "preshared key: (hidden)":
            key = True
        elif current == peer and line.startswith("latest handshake: "):
            handshake = True
    return key, handshake


async def test_a_spoke_and_its_hub_hold_its_key_and_a_hub_reconcile_starts_again_takes_it_back(cluster):
    record, endpoint = _profile("current")
    info = await vpn_kube.acquire(record, endpoint, "kind-current")
    hub = vpn_kube._name(info["key"])
    assert info["spoke"].get("SPOKE_PRESHARED_KEY"), "the hub of the image under test takes a preshared key"

    pod = await _session(cluster, "kind-current", info)
    assert await _reaches_the_server(cluster, pod)
    assert await _peer(cluster, hub, "gateway", "hub0", info["spoke_public_key"]) == (True, True)
    assert await _peer(cluster, pod, "vpn", "wg0", info["spoke"]["HUB_PUBLIC_KEY"]) == (True, True)

    # The hub's pod goes; the session that leaves through it has reconcile start it again over its Secret.
    state.sessions["kind-current"] = {
        "vpn": {
            "key": info["key"],
            "profile": record["id"],
            "endpoint": endpoint["id"],
            "spoke_public_key": info["spoke_public_key"],
            "spoke_address": info["spoke_address"],
        }
    }
    before = (await cluster.request("GET", cluster.path("pods", hub)))["metadata"]["uid"]
    await cluster.request("DELETE", cluster.path("pods", hub), params={"gracePeriodSeconds": 0})
    await vpn_kube.reconcile()

    async def back():
        found = await vpn_kube._get("pods", hub)
        return bool(found) and found["metadata"]["uid"] != before and vpn_kube._ready(found)

    await _until(back, 300, "the hub started again and ready")
    await _until(lambda: _reaches_the_server(cluster, pod), 120, "the session reaching the server through the hub again")
    assert await _peer(cluster, hub, "gateway", "hub0", info["spoke_public_key"]) == (True, True)
    assert await _peer(cluster, pod, "vpn", "wg0", info["spoke"]["HUB_PUBLIC_KEY"]) == (True, True)


async def test_a_hub_of_the_previous_image_gives_its_spoke_no_key_and_carries_it_all_the_same(cluster, monkeypatch):
    record, endpoint = _profile("previous")
    monkeypatch.setattr(settings, "vpn_image", KIND["PREVIOUS_IMAGE"])
    info = await vpn_kube.acquire(record, endpoint, "kind-previous")
    hub = vpn_kube._name(info["key"])
    found = await cluster.request("GET", cluster.path("pods", hub))
    assert found["spec"]["containers"][0]["image"] == KIND["PREVIOUS_IMAGE"]
    assert "SPOKE_PRESHARED_KEY" not in info["spoke"]
    assert found["metadata"]["uid"] not in vpn_kube._takes_psk

    # The server has moved on to the image under test, which the session's spoke is of.
    monkeypatch.setattr(settings, "vpn_image", KIND["IMAGE"])
    pod = await _session(cluster, "kind-previous", info)
    assert await _reaches_the_server(cluster, pod)
    assert await _peer(cluster, hub, "gateway", "hub0", info["spoke_public_key"]) == (False, True)
    assert await _peer(cluster, pod, "vpn", "wg0", info["spoke"]["HUB_PUBLIC_KEY"]) == (False, True)
