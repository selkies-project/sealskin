"""The cluster: peer signatures, joining, placement, limits, and the web sign-in of the plain lane."""

import hashlib
import re
import time

import httpx
import pytest
import yaml
from cryptography.hazmat.primitives import hashes, serialization
from cryptography.hazmat.primitives.asymmetric import ec
from fastapi import HTTPException, Request
from fastapi.testclient import TestClient

from app import (
    application_keys,
    cluster,
    persistence,
    proxy_auth,
    quota,
    security,
    sso,
    store,
    user_manager,
)
from app.settings import settings
from app.state import state
from tests.conftest import PROXY_SECRET, WEB
from tests.test_api_smoke import _pem_pair

PEER = {"X-SealSkin-Secret": PROXY_SECRET, "X-SealSkin-Listener": "peer"}
#: What marks a request as having come through this node's proxy.
VIA = {"X-SealSkin-Secret": PROXY_SECRET}


@pytest.fixture
def node(tmp_path, monkeypatch):
    """This process as a started node, with its API."""
    _key, private, _public = _pem_pair()
    key_path = tmp_path / "server_key.pem"
    key_path.write_text(private)
    monkeypatch.setattr(settings, "server_private_key_path", str(key_path))
    monkeypatch.setattr(settings, "auto_update_apps", False)
    monkeypatch.setattr(settings, "watch_config_files", False)
    monkeypatch.setattr(settings, "ui_path", str(tmp_path / "no-ui"))
    monkeypatch.setattr(settings, "root_key", "a-root-key-for-the-tests")
    import app.api as api_module

    security.init_server_keys()
    sso._KEYS.clear()
    application_keys._FAILURES.clear()
    with TestClient(api_module.api_app) as client:
        yield client


def _other_node(name="bravo", roles=("runtime",), approved=True, pool="default"):
    """Add the record of a second node, whose key this test holds, and return `(id, private_pem)`."""
    key, private, public = _pem_pair()
    der = key.public_key().public_bytes(serialization.Encoding.DER, serialization.PublicFormat.SubjectPublicKeyInfo)
    node_id = hashlib.sha256(der).hexdigest()[:16]
    cluster.NODES[node_id] = {
        "id": node_id, "name": name, "public_key": public, "address": f"{name}:8444", "roles": list(roles),
        "approved": approved, "pool": pool, "peer_cert": "",
    }  # fmt: skip
    return node_id, key


def _signed(key, node_id, method, path, body=b"", act=None):
    """Sign a peer request as the node `node_id` whose key is `key`."""
    real, cluster.NODE_ID, state_key = cluster.NODE_ID, node_id, state.server_private_key
    state.server_private_key = key
    try:
        return cluster.sign_request(real, method, path, body, act)
    finally:
        cluster.NODE_ID, state.server_private_key = real, state_key


def _status(node_id, sessions=(), gpus=(), **extra):
    cluster.PEERS[node_id] = {
        "seen": time.time(), "missed": 0,
        "status": {"roles": cluster.NODES[node_id]["roles"], "cpus": 4, "sessions": list(sessions), "gpus": list(gpus), **extra},
    }  # fmt: skip


def test_the_first_node_of_a_store_approves_itself_and_is_known_by_its_name(node):
    assert cluster.NODE_ID == cluster.node_id_for(cluster.node_name()) and cluster.is_approved() and not cluster.is_clustered()
    record = persistence.read_yaml(cluster.node_file(cluster.NODE_ID))
    assert record["approved"] is True and record["pool"] == "default" and "BEGIN CERTIFICATE" in record["peer_cert"]
    assert record["public_key"] == state.server_public_key_pem
    assert cluster.node_id_for(" GPU Box #2 ") == "gpu-box-2" and cluster.node_id_for("***") == "node"


def test_a_node_started_again_with_a_new_key_takes_its_record_over(node):
    record = persistence.read_yaml(cluster.node_file(cluster.NODE_ID))
    record["public_key"] = "-----BEGIN PUBLIC KEY-----\nold\n-----END PUBLIC KEY-----\n"
    record["pool"] = "gpu"
    persistence.write_yaml_sync(cluster.node_file(cluster.NODE_ID), record)
    cluster.apply_registry()
    taken = cluster.NODES[cluster.NODE_ID]
    assert taken["public_key"] == state.server_public_key_pem and taken["pool"] == "gpu" and taken["approved"] is True


def test_a_node_of_a_bucket_is_a_member_as_it_registers(node, monkeypatch):
    monkeypatch.setattr(cluster, "members_by_right", lambda: True)
    persistence.remove(cluster.node_file(cluster.NODE_ID))
    cluster.NODES[cluster.NODE_ID]["approved"] = False
    _other_node("bravo")
    cluster.register_self()
    cluster.load_registry()
    assert cluster.is_approved()
    signed_in = node.post("/api/auth/key", json={"key": "a-root-key-for-the-tests"}, headers=WEB)
    cookie = {"Cookie": signed_in.headers["set-cookie"].split(";", 1)[0]}
    shown = {n["id"]: n for n in node.get("/api/admin/cluster", headers={**WEB, **cookie}).json()["nodes"]}
    assert shown[cluster.NODE_ID]["pending"] is False


@pytest.mark.asyncio
async def test_a_launch_lease_is_held_in_the_store_and_taken_over_when_it_expired(node):
    _other_node("bravo")
    key = cluster._lease_key("launch", "alice")

    def released():
        found = store.get(key)
        return found is not None and float(yaml.safe_load(found[0])["expires"]) <= time.time()

    async with cluster.lease("launch", "alice"):
        held = store.get(key)
        assert held and f"node: {cluster.NODE_ID}".encode() in held[0]
    assert released(), "given back, it is written expired"
    store.delete(key)
    store.put(key, persistence.dump_yaml({"node": "bravo", "expires": time.time() + 60}).encode(), if_absent=True)
    with pytest.raises(HTTPException) as refused:
        async with cluster.lease("launch", "alice", wait=0.6):
            pass
    assert refused.value.status_code == 409
    store.delete(key)
    store.put(key, persistence.dump_yaml({"node": "bravo", "expires": time.time() - 1}).encode(), if_absent=True)
    async with cluster.lease("launch", "alice", wait=0.6):
        assert f"node: {cluster.NODE_ID}".encode() in store.get(key)[0]
    assert released()
    async with cluster.lease("launch", "alice", wait=0.6):
        assert f"node: {cluster.NODE_ID}".encode() in store.get(key)[0], "an expired lease is taken again"
        # Another node takes it over meanwhile, as it would one it read as expired.
        store.put(key, persistence.dump_yaml({"node": "bravo", "expires": time.time() + 60}).encode(), if_match=store.get(key)[1])
    assert b"node: bravo" in store.get(key)[0] and not released(), "giving it back leaves the other node's lease"


@pytest.mark.asyncio
async def test_a_lease_held_past_its_time_is_renewed_and_not_taken_over(node, monkeypatch):
    import asyncio

    _other_node("bravo")
    monkeypatch.setattr(cluster, "LEASE_SECONDS", 0.6)
    key = cluster._lease_key("launch", "alice")
    async with cluster.lease("launch", "alice"):
        await asyncio.sleep(1.5)
        held = yaml.safe_load(store.get(key)[0])
        assert held["node"] == cluster.NODE_ID and float(held["expires"]) > time.time(), "renewed while held"
        with pytest.raises(store.Conflict):
            cluster._take_lease(key)
    assert float(yaml.safe_load(store.get(key)[0])["expires"]) <= time.time(), "given back after the renewals"


def test_a_peer_request_is_taken_only_signed_by_an_approved_node_on_the_peer_listener(node):
    node_id, key = _other_node()
    token = _signed(key, node_id, "GET", "/peer/status")
    assert node.get("/peer/status", headers={"Authorization": token}).status_code == 401
    assert node.get("/peer/status", headers={**PEER, "Authorization": token}).status_code == 200
    assert node.get("/peer/status", headers={**PEER, "Authorization": token}).status_code == 401
    other = _signed(key, node_id, "POST", "/peer/notify")
    assert node.get("/peer/status", headers={**PEER, "Authorization": other}).status_code == 401
    cluster.NODES[node_id]["approved"] = False
    fresh = _signed(key, node_id, "GET", "/peer/status")
    assert node.get("/peer/status", headers={**PEER, "Authorization": fresh}).status_code == 403


def test_only_a_frontend_may_act_for_a_user(node):
    user_manager.write_user_file("alice", "", user_manager.DEFAULT_USER_SETTINGS.copy())
    user_manager.load_users_and_groups()
    act = {"username": "alice", "provider_groups": [], "is_admin": False, "via": "oidc"}
    runtime_id, runtime_key = _other_node("bravo", roles=("runtime",))
    token = _signed(runtime_key, runtime_id, "POST", "/api/admin/status", b"{}", act)
    refused = node.post("/api/admin/status", content=b"{}", headers={**PEER, "Authorization": token})
    assert refused.status_code == 403
    front_id, front_key = _other_node("charlie", roles=("frontend",))
    token = _signed(front_key, front_id, "POST", "/api/admin/status", b"{}", act)
    answer = node.post("/api/admin/status", content=b"{}", headers={**PEER, "Authorization": token})
    assert answer.status_code == 200 and answer.json()["username"] == "alice" and answer.json()["via"] == "oidc"
    tampered = _signed(front_key, front_id, "POST", "/api/admin/status", b"{}", act)
    assert node.post("/api/admin/status", content=b'{"x":1}', headers={**PEER, "Authorization": tampered}).status_code == 401


def test_a_join_code_admits_one_node_that_proves_it(node):
    issued = cluster.create_join_code("gpu")
    code_id, secret = issued["code"].split(".", 1)
    node_id, key = _other_node(approved=False)
    record = dict(cluster.self_record(), id=node_id, name="bravo", public_key=cluster.NODES.pop(node_id)["public_key"])
    proof = cluster._proof(cluster._join_key(secret), record)
    wrong = cluster._proof(cluster._join_key("guess"), record)
    assert node.post("/peer/join", json={"code_id": code_id, "record": record, "proof": wrong}, headers=PEER).status_code == 403
    assert node.post("/peer/join", json={"code_id": code_id, "record": record, "proof": proof}).status_code == 404
    admitted = node.post("/peer/join", json={"code_id": code_id, "record": record, "proof": proof}, headers=PEER)
    assert admitted.status_code == 200
    body = admitted.json()
    assert body["store_node"]["id"] == cluster.NODE_ID
    assert body["proof"] == cluster._proof(cluster._join_key(secret), body["store_node"])
    assert cluster.NODES[node_id]["approved"] is True and cluster.NODES[node_id]["pool"] == "gpu"
    assert node.post("/peer/join", json={"code_id": code_id, "record": record, "proof": proof}, headers=PEER).status_code == 403


def test_the_keeper_serves_shared_objects_to_peers_within_what_each_may_write(node):
    node_id, key = _other_node("bravo", roles=("runtime",))

    def send(method, path, body=b"", headers=None):
        token = _signed(key, node_id, method, path, body)
        return node.request(method, path, content=body, headers={**PEER, "Authorization": token, **(headers or {})})

    assert send("GET", "/peer/store/cluster/application_keys.yml").status_code == 200
    assert send("GET", "/peer/store/sessions.yml").status_code == 400
    assert f"cluster/nodes/{cluster.NODE_ID}.yml" in send("GET", "/peer/store/", headers={"x-sealskin-list": "cluster/"}).json()
    assert send("PUT", "/peer/store/keys/users/mallory", b"x").status_code == 403
    own = f"/peer/store/cluster/nodes/{node_id}.yml"
    # A node with no record has no standing to keep.
    assert send("PUT", own, b"id: x\n", {"if-none-match": "*"}).status_code == 403
    persistence.write_yaml_sync(cluster.node_file(node_id), dict(cluster.NODES[node_id]))
    assert send("PUT", own, b"id: y\n", {"if-none-match": "*"}).status_code == 412
    # It rewrites its own record, and keeps the roles, approval, and pool it was admitted with.
    asked = yaml.safe_dump({**cluster.NODES[node_id], "name": "bravo2", "roles": ["frontend", "runtime"], "pool": "gpu"}).encode()
    assert send("PUT", own, asked).status_code == 200
    kept = persistence.read_yaml(cluster.node_file(node_id), None)
    assert (kept["name"], kept["roles"], kept["pool"], kept["approved"]) == ("bravo2", ["runtime"], "default", True)


def _user(username="alice", **effective):
    return {"username": username, "is_admin": False, "effective_settings": {**user_manager.DEFAULT_USER_SETTINGS, **effective}}


def test_placement_follows_the_home_then_pool_access_then_room_and_load(node):
    bravo, _ = _other_node("bravo")
    charlie, _ = _other_node("charlie", pool="gpu")
    busy = [{"session_id": str(n), "username": "x", "gpu": False} for n in range(3)]
    _status(bravo, sessions=busy)
    _status(charlie, gpus=[{"device": "/dev/dri/renderD128"}])
    assert cluster.choose_node(_user()) == cluster.NODE_ID
    cluster.HOMES["alice"] = {"work": bravo}
    assert cluster.choose_node(_user(), home_name="work") == bravo
    assert cluster.choose_node(_user(), home_name="work", node=bravo) == bravo
    # A node or pool named against the home's is refused.
    with pytest.raises(HTTPException) as elsewhere:
        cluster.choose_node(_user(), home_name="work", node=cluster.NODE_ID)
    assert elsewhere.value.status_code == 409 and "work" in elsewhere.value.detail
    cluster.PEERS[bravo]["missed"] = cluster.MISSED_POLLS
    with pytest.raises(HTTPException) as away:
        cluster.choose_node(_user(), home_name="work")
    assert away.value.status_code == 503
    cluster.POOLS["gpu"] = {"restricted": True, "groups": ["render"]}
    with pytest.raises(HTTPException) as closed:
        cluster.choose_node(_user(), pool="gpu")
    assert closed.value.status_code == 403
    assert cluster.choose_node(_user(groups=["render"]), pool="gpu") == charlie
    assert cluster.choose_node(_user(groups=["render"], pools_denied=["gpu"]), wants_gpu=False) == cluster.NODE_ID
    state.available_gpus.clear()
    assert cluster.choose_node(_user(groups=["render"]), wants_gpu=True) == charlie
    cluster.PEERS[charlie]["status"]["sessions"] = [{"session_id": "g", "username": "y", "gpu": True, "gpu_exclusive": True}]
    with pytest.raises(HTTPException):
        cluster.choose_node(_user(groups=["render"]), wants_gpu=True)


NVIDIA = {"device": "/dev/dri/renderD129", "driver": "nvidia", "type": "nvidia"}
IGPU = {"device": "/dev/dri/renderD128", "driver": "i915", "type": "dri3"}


def test_a_node_tells_the_others_the_kind_of_each_gpu_and_the_device_of_each_session(node):
    state.available_gpus[:] = [{**IGPU}, {**NVIDIA, "index": 0}]
    state.sessions["s1"] = {"username": "alice", "gpu_config": {**NVIDIA, "index": 0}}
    status = cluster.local_status()
    assert [(g["device"], g["type"], g["driver"]) for g in status["gpus"]] == [
        (IGPU["device"], "dri3", "i915"),
        (NVIDIA["device"], "nvidia", "nvidia"),
    ]
    assert status["sessions"][0]["gpu_device"] == NVIDIA["device"]


def test_a_gpu_session_of_a_kind_goes_to_a_node_with_a_free_gpu_of_that_kind(node):
    bravo, _ = _other_node("bravo")
    state.available_gpus[:] = [IGPU]
    _status(bravo, gpus=[IGPU, NVIDIA])
    # The node signed in at wins a tie, unless the kind asked for is not there.
    assert cluster.choose_node(_user(), wants_gpu=True) == cluster.NODE_ID
    assert cluster.choose_node(_user(), wants_gpu=True, gpu_kinds={"dri3"}) == cluster.NODE_ID
    assert cluster.choose_node(_user(), wants_gpu=True, gpu_kinds={"nvidia"}) == bravo
    cluster.PEERS[bravo]["status"]["sessions"] = [
        {"session_id": "g", "username": "y", "gpu": True, "gpu_device": NVIDIA["device"], "gpu_exclusive": True}
    ]
    with pytest.raises(HTTPException) as taken:
        cluster.choose_node(_user(), wants_gpu=True, gpu_kinds={"nvidia"})
    assert taken.value.status_code == 503 and "NVIDIA" in taken.value.detail
    # A GPU in shared use takes another shared session, but not one that wants it alone.
    cluster.PEERS[bravo]["status"]["sessions"] = [
        {"session_id": "g", "username": "y", "gpu": True, "gpu_device": NVIDIA["device"], "gpu_exclusive": False}
    ]
    assert cluster.choose_node(_user(), wants_gpu=True, gpu_kinds={"nvidia"}) == bravo
    with pytest.raises(HTTPException):
        cluster.choose_node(_user(gpu_share=False), wants_gpu=True, gpu_kinds={"nvidia"})
    assert cluster.choose_node(_user(gpu_share=False), wants_gpu=True, gpu_kinds={"dri3"}) == cluster.NODE_ID


async def test_a_forwarded_launch_keeps_the_kind_or_the_device_of_the_gpu_it_asks_for(node, monkeypatch):
    from app import routing
    from tests.test_launch import make_app

    bravo, _ = _other_node("bravo")
    state.available_gpus[:] = [IGPU]
    _status(bravo, gpus=[IGPU, NVIDIA])
    app = make_app(provider_config={**make_app().provider_config.model_dump(), "nvidia_support": True})
    state.installed_apps[app.id] = app
    sent: list[tuple[str, dict]] = []

    async def send(_request, node_id, _user, body=None):
        sent.append((node_id, body))

    async def no_limits(_user):
        return None

    monkeypatch.setattr(routing, "_send", send)
    monkeypatch.setattr(quota, "check_launch", no_limits)

    async def place(**body):
        sent.clear()
        await routing._place(None, {"application_id": app.id, **body}, _user())
        return sent[0] if sent else None

    assert await place(selected_gpu="auto:nvidia") == (bravo, {"application_id": app.id, "selected_gpu": "auto:nvidia"})
    assert await place(selected_gpu="auto:dri3") is None
    # A device of the node named stays that device; one of this node, sent elsewhere, becomes its kind.
    assert (await place(selected_gpu=NVIDIA["device"], node=bravo))[1]["selected_gpu"] == NVIDIA["device"]
    assert (await place(selected_gpu=IGPU["device"], node=bravo))[1]["selected_gpu"] == IGPU["device"]
    # This node's NVIDIA GPU, held alone here, sends the launch on for an NVIDIA GPU there.
    local = {"device": "/dev/dri/renderD130", "driver": "nvidia", "type": "nvidia", "index": 0}
    state.available_gpus[:] = [local]
    assert await place(selected_gpu=local["device"]) is None
    state.sessions["held"] = {"username": "y", "gpu_config": local, "gpu_exclusive": True}
    assert (await place(selected_gpu=local["device"]))[1]["selected_gpu"] == "auto:nvidia"
    # An app without NVIDIA support asks for no NVIDIA GPU at all.
    state.installed_apps[app.id] = make_app()
    assert routing._gpu_kinds({"application_id": app.id, "selected_gpu": "auto:nvidia"}, _user()) == (set(), None)
    assert routing._gpu_kinds({"application_id": app.id, "selected_gpu": "auto"}, _user()) == ({"dri3"}, None)
    assert routing._gpu_kinds({"application_id": app.id, "selected_gpu": "auto"}, _user(gpu=False)) == (set(), None)


async def test_a_launch_forwarded_to_a_node_of_the_earlier_version_asks_it_for_any_gpu(node, monkeypatch):
    from app import routing
    from tests.test_launch import make_app

    bravo, _ = _other_node("bravo")
    local = {"device": "/dev/dri/renderD130", "driver": "nvidia", "type": "nvidia", "index": 0}
    state.available_gpus[:] = [local]
    state.sessions["held"] = {"username": "y", "gpu_config": local, "gpu_exclusive": True}
    # A node of the earlier version names its GPUs without their kind, and takes `auto` or a device of its own.
    _status(bravo, gpus=[{"device": "/dev/dri/renderD128", "name": "renderD128"}])
    app = make_app(provider_config={**make_app().provider_config.model_dump(), "nvidia_support": True})
    state.installed_apps[app.id] = app
    sent: list[tuple[str, dict]] = []

    async def send(_request, node_id, _user, body=None):
        sent.append((node_id, body))

    async def no_limits(_user):
        return None

    monkeypatch.setattr(routing, "_send", send)
    monkeypatch.setattr(quota, "check_launch", no_limits)

    async def place(**body):
        sent.clear()
        await routing._place(None, {"application_id": app.id, **body}, _user())
        return sent[0]

    assert await place(selected_gpu="auto:nvidia") == (bravo, {"application_id": app.id, "selected_gpu": "auto"})
    assert (await place(selected_gpu=local["device"]))[1]["selected_gpu"] == "auto"
    assert (await place(selected_gpu="/dev/dri/renderD128", node=bravo))[1]["selected_gpu"] == "/dev/dri/renderD128"
    # A node without GPUs keeps the kind asked for, which it refuses rather than start the session with no GPU.
    _status(bravo, gpus=[])
    state.installed_apps[app.id] = make_app()
    assert (await place(selected_gpu="auto:nvidia", node=bravo))[1]["selected_gpu"] == "auto:nvidia"


async def test_limits_count_sessions_on_every_node_and_spend_the_allowance(node):
    bravo, _ = _other_node("bravo")
    _status(bravo, sessions=[{"session_id": "1", "username": "alice", "gpu": False}])
    cluster.PEERS[bravo]["missed"] = cluster.MISSED_POLLS
    with pytest.raises(HTTPException) as limited:
        await quota.check_launch(_user(session_limit=1))
    assert "Session limit" in limited.value.detail
    await quota.check_launch(_user(session_limit=2))
    await quota.check_launch(dict(_user(session_limit=0), is_admin=True))
    cluster.POOLS["default"] = {"cost": 2.0, "gpu_cost": 8.0}
    state.sessions["s1"] = {"username": "alice", "created_at": time.time()}
    state.sessions["s2"] = {"username": "alice", "created_at": time.time(), "gpu_config": {"device": "x"}}
    quota._last_tick = time.time() - 180
    quota.tick()
    assert quota.used_hours("alice", "day") == pytest.approx(180 * 10 / 3600, rel=0.05)
    await quota.flush()
    written = persistence.read_yaml(f"{settings.cluster_path}/usage/{quota._today()}/{cluster.NODE_ID}.yml")
    assert written["alice"] == pytest.approx(1800, rel=0.05)
    with pytest.raises(HTTPException) as spent:
        await quota.check_launch(_user(allowance_hours=0.4, allowance_period="week"))
    assert "allowance" in spent.value.detail
    await quota.check_launch(_user(allowance_hours=1))


def test_session_resources_are_capped_below_what_the_app_asks():
    overrides = {"mem_limit": "8g", "nano_cpus": 6_000_000_000}
    quota.cap_resources(overrides, {"session_cpus": 2, "session_memory_mb": 4096})
    assert overrides == {"mem_limit": 4096 * 1024 * 1024, "nano_cpus": 2_000_000_000}
    small = {"mem_limit": "512m"}
    quota.cap_resources(small, {"session_cpus": -1, "session_memory_mb": 4096})
    assert small == {"mem_limit": 512 * 1024 * 1024}


def test_root_signs_in_with_the_key_and_the_plain_lane_needs_the_proxy_and_the_apps_own_origin(node):
    assert node.post("/api/auth/key", json={"key": "a-root-key-for-the-tests"}).status_code == 403
    assert node.post("/api/auth/key", json={"key": "wrong"}, headers=WEB).status_code == 403
    signed_in = node.post("/api/auth/key", json={"key": "a-root-key-for-the-tests"}, headers=WEB)
    assert signed_in.status_code == 200 and "HttpOnly" in signed_in.headers["set-cookie"]
    assert signed_in.headers["set-cookie"].startswith(f"{sso.SESSION_COOKIE}=")
    cookie = {"Cookie": signed_in.headers["set-cookie"].split(";", 1)[0]}
    status = node.post("/api/admin/status", json={}, headers={**WEB, **cookie})
    assert status.status_code == 200 and status.json()["username"] == "admin" and status.json()["is_admin"] is True
    assert status.json()["via"] == "root"
    assert node.post("/api/admin/status", json={}, headers=cookie).status_code in (400, 401)
    sibling = {**WEB, **cookie, "Sec-Fetch-Site": "same-site"}
    assert node.post("/api/admin/status", json={}, headers=sibling).status_code == 403
    assert node.get("/api/admin/cluster", headers={**WEB, **cookie}).json()["store"]["kind"] == "file"
    assert node.post("/api/auth/signout", json={}, headers={**WEB, **cookie}).status_code == 204
    assert node.post("/api/admin/status", json={}, headers={**WEB, **cookie}).status_code == 401
    assert store.get("cluster/application_keys.yml")[0].count(b"a-root-key") == 0


def _entrance(monkeypatch, handler):
    """Stand `handler` in for the node's public entrance, which the proxy check asks."""
    monkeypatch.setattr(settings, "proxy_auth_user_header", "Remote-User")
    monkeypatch.setattr(settings, "proxy_auth_groups_header", "Remote-Groups")
    monkeypatch.setattr(settings, "trusted_proxies", "10.0.0.0/8")
    monkeypatch.setattr(settings, "public_url", "https://sealskin.example")
    monkeypatch.setattr(proxy_auth, "_transport", httpx.MockTransport(handler))
    proxy_auth._result.clear()
    proxy_auth._forged.clear()
    monkeypatch.setattr(proxy_auth, "_cookies", "")


def _signs_in(request):
    """A proxy that sends a visitor with no sign-in to its own page."""
    return httpx.Response(302, headers={"Location": "https://auth.example/"})


NAMED = {**WEB, "Remote-User": "alice", "Remote-Groups": "staff, admins", "X-SealSkin-Remote": "10.1.2.3"}


def test_a_trusted_proxy_signs_users_in_and_no_one_else_can_name_one(node, monkeypatch):
    _entrance(monkeypatch, _signs_in)
    monkeypatch.setattr(settings, "sso_admin_group", "admins")
    assert node.post("/api/admin/status", json={}, headers={**NAMED, "X-SealSkin-Remote": "203.0.113.9"}).status_code == 401
    answer = node.post("/api/admin/status", json={}, headers=NAMED)
    assert answer.status_code == 200 and answer.json()["username"] == "alice" and answer.json()["is_admin"] is True
    assert answer.json()["via"] == "proxy"
    assert user_manager.get_user("alice")["settings"]["provider_groups"] == ["admins", "staff"]
    forged = {k: v for k, v in NAMED.items() if k != "X-SealSkin-Secret"}
    assert node.post("/api/admin/status", json={}, headers=forged).status_code in (400, 401)


def test_a_retried_request_of_one_proxy_user_is_never_answered_for_another(node, monkeypatch):
    _entrance(monkeypatch, _signs_in)
    monkeypatch.setattr(settings, "sso_admin_group", "admins")
    retry = {"X-Idempotency-Key": "11111111-2222-3333-4444-555555555555"}
    first = node.post("/api/admin/status", json={}, headers={**NAMED, **retry})
    assert first.status_code == 200 and first.json()["username"] == "alice"
    bob = {**NAMED, "Remote-User": "bob", "Remote-Groups": "staff"}
    answer = node.post("/api/admin/status", json={}, headers={**bob, **retry})
    assert answer.status_code != 200 or answer.json()["username"] == "bob", "bob is not handed alice's answer"
    assert node.post("/api/admin/status", json={}, headers={**NAMED, **retry}).json() == first.json()


def test_a_proxy_that_passes_a_visitors_own_header_on_signs_nobody_in(node, monkeypatch):
    def passes_on(request):
        # What the node's own answer would be to the request the proxy passed on untouched.
        assert request.headers["remote-user"] == request.headers["remote-groups"] == proxy_auth.FORGED
        return httpx.Response(200, json={"sealskin": "proxy-check", "forged": ["Remote-User", "Remote-Groups"], "trusted": True})

    _entrance(monkeypatch, passes_on)
    assert node.post("/api/admin/status", json={}, headers=NAMED).status_code == 401
    assert proxy_auth._result["state"] == "open"
    monkeypatch.setattr(settings, "proxy_auth_unchecked", True)
    assert node.post("/api/admin/status", json={}, headers=NAMED).status_code == 200


def test_a_proxy_that_drops_the_header_of_a_request_it_lets_through_is_believed(node, monkeypatch):
    _entrance(monkeypatch, lambda request: httpx.Response(200, json={"sealskin": "proxy-check", "forged": [], "trusted": True}))
    assert node.post("/api/admin/status", json={}, headers=NAMED).status_code == 200


def test_a_node_that_cannot_reach_its_entrance_believes_the_proxy_only_when_told_to(node, monkeypatch):
    asked = []

    def away(request):
        asked.append(str(request.url))
        raise httpx.ConnectError("no route")

    _entrance(monkeypatch, away)
    monkeypatch.setattr(settings, "trusted_proxies", "10.0.0.0/8, 10.1.2.3")
    assert node.post("/api/admin/status", json={}, headers=NAMED).status_code == 401
    assert proxy_auth._result["state"] == "unreachable"
    # The public URL first, then the one address named alone, under the public name.
    assert asked == ["https://sealskin.example/api/auth/proxy", "https://10.1.2.3/api/auth/proxy"]
    monkeypatch.setattr(settings, "proxy_auth_unchecked", True)
    assert node.post("/api/admin/status", json={}, headers=NAMED).status_code == 200


def test_a_session_on_a_trusted_network_cannot_name_a_user(node, monkeypatch):
    _entrance(monkeypatch, _signs_in)
    monkeypatch.setitem(state.sessions, "123e4567-e89b-12d3-a456-426614174000", {"ip": "10.1.2.3"})
    assert node.post("/api/admin/status", json={}, headers=NAMED).status_code == 401
    assert node.post("/api/admin/status", json={}, headers={**NAMED, "X-SealSkin-Remote": "10.1.2.4"}).status_code == 200


def test_a_proxys_groups_are_read_whichever_way_it_separates_them(node, monkeypatch):
    _entrance(monkeypatch, _signs_in)
    monkeypatch.setattr(settings, "sso_admin_group", "admins")
    answer = node.post("/api/admin/status", json={}, headers={**NAMED, "Remote-Groups": "staff|admins"})
    assert answer.status_code == 200 and answer.json()["is_admin"] is True
    assert user_manager.get_user("alice")["settings"]["provider_groups"] == ["admins", "staff"]


def test_a_proxys_user_is_told_where_signing_out_happens(node, monkeypatch):
    _entrance(monkeypatch, _signs_in)
    monkeypatch.setattr(settings, "proxy_auth_logout_url", "https://auth.example/logout")
    assert node.post("/api/admin/status", json={}, headers=NAMED).json()["sign_out_url"] == "https://auth.example/logout"


def test_the_address_of_a_request_is_what_this_nodes_proxy_resolved(node):
    seen = {}

    @node.app.get("/_address")
    def address(request: Request):
        seen["address"] = cluster.client_address(request)
        return {}

    node.get("/_address", headers={**WEB, "X-SealSkin-Client": "198.51.100.7", "X-Forwarded-For": "6.6.6.6"})
    assert seen["address"] == "198.51.100.7"
    # A session on a network trusted whole says nothing about where a request came from.
    state.sessions["123e4567-e89b-12d3-a456-426614174000"] = {"ip": "10.1.2.3"}
    node.get("/_address", headers={**WEB, "X-SealSkin-Remote": "10.1.2.3", "X-SealSkin-Client": "198.51.100.7"})
    state.sessions.clear()
    assert seen["address"] == "10.1.2.3"
    # Past the proxy secret, the header is anyone's to write.
    node.get("/_address", headers={"X-SealSkin-Client": "198.51.100.7"})
    assert seen["address"] != "198.51.100.7"


def test_the_http_listener_opens_only_for_trusted_proxies(monkeypatch):
    from app import main

    monkeypatch.setattr(settings, "http_port", 8080)
    monkeypatch.setattr(settings, "trusted_proxies", "")
    assert main.http_listener() is False
    monkeypatch.setattr(settings, "trusted_proxies", "10.0.0.5")
    assert main.http_listener() is True
    site = main.HTTP_SITE.format(port=8080, networks="10.0.0.5", public="https://sealskin.example")
    assert "not remote_ip 10.0.0.5" in site and "redir https://sealskin.example{uri} 308" in site
    monkeypatch.setattr(settings, "http_port", 0)
    assert main.http_listener() is False


def test_the_check_path_says_what_arrived(node, monkeypatch):
    _entrance(monkeypatch, _signs_in)
    seen = node.get("/api/auth/proxy", headers={**VIA, "Remote-User": "mallory", "X-SealSkin-Remote": "10.1.2.3"}).json()
    assert seen == {
        "sealskin": "proxy-check", "headers": ["Remote-User", "Remote-Groups"], "user": "mallory", "groups": "",
        "forged": [], "trusted": True,
    }  # fmt: skip
    assert node.get("/api/auth/proxy", headers={**VIA, "X-SealSkin-Remote": "203.0.113.9"}).json()["trusted"] is False
    # On the API port the mark is anyone's to write, so it says nothing.
    assert node.get("/api/auth/proxy", headers={"X-SealSkin-Remote": "10.1.2.3"}).json()["trusted"] is False


def test_a_groups_header_the_proxy_leaves_to_the_browser_ends_header_sign_ins(node, monkeypatch):
    _entrance(monkeypatch, _signs_in)
    assert node.post("/api/admin/status", json={}, headers=NAMED).status_code == 200
    # The web app's request from a signed-in browser: the proxy set the user and passed the groups on.
    forged = {**VIA, "Remote-User": "alice", "Remote-Groups": proxy_auth.FORGED, "X-SealSkin-Remote": "10.1.2.3"}
    assert node.get("/api/auth/proxy", headers=forged).json()["forged"] == ["Remote-Groups"]
    assert node.post("/api/admin/status", json={}, headers=NAMED).status_code == 401
    # The same from anywhere but a trusted proxy says nothing about the proxy.
    proxy_auth._forged.clear()
    node.get("/api/auth/proxy", headers={**forged, "X-SealSkin-Remote": "203.0.113.9"})
    assert node.post("/api/admin/status", json={}, headers=NAMED).status_code == 200
    # Nor does a request that did not come through this node's proxy, whatever address it claims.
    node.get("/api/auth/proxy", headers={k: v for k, v in forged.items() if k not in VIA})
    assert node.post("/api/admin/status", json={}, headers=NAMED).status_code == 200


async def test_a_test_counts_only_the_forged_headers_of_its_own_moment(node, monkeypatch):
    _entrance(monkeypatch, _signs_in)
    proxy_auth._forged["Remote-Groups"] = time.time() - 60
    assert (await proxy_auth.check())["state"] == "open"
    assert (await proxy_auth.check(fresh=True))["state"] == "guarded"
    proxy_auth._forged["Remote-Groups"] = time.time()
    assert (await proxy_auth.check(fresh=True))["state"] == "open"


def test_the_first_request_a_proxy_signed_in_has_the_proxy_tried_with_its_cookies(node, monkeypatch):
    def sets_the_user_alone(request):
        # Guarded against a visitor with no sign-in; with one, the groups header goes through as sent.
        if "cookie" not in request.headers:
            return httpx.Response(401)
        assert request.headers["cookie"] == "authelia_session=valid"
        return httpx.Response(200, json={"sealskin": "proxy-check", "forged": ["Remote-Groups"], "trusted": True})

    _entrance(monkeypatch, sets_the_user_alone)
    claimed = {**NAMED, "Remote-Groups": "admins", "Cookie": "authelia_session=valid"}
    assert node.post("/api/admin/status", json={}, headers=claimed).status_code == 401
    assert proxy_auth._result["state"] == "open" and "Remote-Groups" in proxy_auth._result["detail"]


def test_no_groups_are_taken_from_a_proxy_until_a_header_is_named(node, monkeypatch):
    _entrance(monkeypatch, _signs_in)
    monkeypatch.setattr(settings, "proxy_auth_groups_header", "")
    monkeypatch.setattr(settings, "sso_admin_group", "admins")
    answer = node.post("/api/admin/status", json={}, headers=NAMED)
    assert answer.status_code == 200 and answer.json()["is_admin"] is False


async def test_deleting_a_user_forgets_its_homes_here_and_on_the_nodes_that_hold_them(node, monkeypatch):
    other, _key = _other_node("bravo")
    cluster.record_home("alice", "work", cluster.NODE_ID)
    cluster.record_home("alice", "games", other)
    asked = []

    async def call(node_id, method, path, **_kwargs):
        asked.append((node_id, method, path))
        return httpx.Response(204)

    monkeypatch.setattr(cluster, "call", call)
    await cluster.forget_user("alice")
    assert asked == [(other, "DELETE", "/peer/users/alice")]
    assert "alice" not in cluster.HOMES and not persistence.exists(f"{settings.cluster_path}/homes/alice.yml")


def test_a_node_reports_which_sessions_leave_through_a_vpn(node):
    state.sessions["s1"] = {"username": "alice", "provider_app_id": "a", "app_name": "A", "created_at": 1.0, "vpn": {"profile": "p1", "endpoint": "e1", "key": "k", "name": "Nord", "label": "x"}}
    state.sessions["s2"] = {"username": "alice", "provider_app_id": "a", "app_name": "A", "created_at": 1.0}
    reported = {s["session_id"]: s["vpn"] for s in cluster.local_status()["sessions"]}
    # The other nodes count connections by profile and endpoint; the gateway's key and name stay home.
    assert reported == {"s1": {"profile": "p1", "endpoint": "e1"}, "s2": None}


def test_a_home_recorded_on_a_node_that_is_gone_is_this_nodes_again(node):
    import os

    user_manager.write_user_file("alice", "", user_manager.DEFAULT_USER_SETTINGS.copy())
    user_manager.load_users_and_groups()
    for home in ("work", "games", "old"):
        os.makedirs(os.path.join(settings.storage_path, "alice", home))
    other, _key = _other_node("bravo")
    cluster.record_home("alice", "work", other)
    cluster.record_home("alice", "games", cluster.NODE_ID)
    cluster.record_home("alice", "old", "deadbeefdeadbeef")
    cluster.adopt_local_homes()
    # A living node's record stands; a vanished node's home, like an unrecorded one, is adopted.
    assert cluster.node_of_home("alice", "work") == other
    assert cluster.node_of_home("alice", "games") == cluster.NODE_ID
    assert cluster.node_of_home("alice", "old") == cluster.NODE_ID


def test_only_a_frontend_has_another_node_drop_a_users_storage(node):
    import os

    home = os.path.join(settings.storage_path, "alice", "games")
    os.makedirs(home)

    def drop(roles):
        node_id, key = _other_node("charlie", roles=roles)
        token = _signed(key, node_id, "DELETE", "/peer/users/alice")
        return node.delete("/peer/users/alice", headers={**PEER, "Authorization": token}).status_code

    assert drop(("runtime",)) == 403 and os.path.isdir(home)
    assert drop(("frontend",)) == 204 and not os.path.exists(os.path.dirname(home))


def test_a_frontend_hands_an_upload_over_file_by_file(node):
    front_id, front_key = _other_node("charlie", roles=("frontend",))
    upload = "123e4567-e89b-12d3-a456-426614174000"

    def put(name, body=b"data"):
        path = f"/peer/upload/alice/{upload}/{name}"
        token = _signed(front_key, front_id, "PUT", path, body)
        return node.put(path, content=body, headers={**PEER, "Authorization": token}).status_code

    assert put("chunk_0") == 204 and put("metadata.json") == 204
    assert put("..%2Fescape") in (400, 404) and put("chunk_x") == 400
    with open(f"{settings.upload_dir}/alice/{upload}/chunk_0", "rb") as handle:
        assert handle.read() == b"data"


def test_only_a_frontend_hands_an_upload_over(node):
    import os

    runtime_id, runtime_key = _other_node("delta", roles=("runtime",))
    upload = "123e4567-e89b-12d3-a456-426614174001"
    path = f"/peer/upload/alice/{upload}/chunk_0"
    token = _signed(runtime_key, runtime_id, "PUT", path, b"evil")
    answer = node.put(path, content=b"evil", headers={**PEER, "Authorization": token})
    assert answer.status_code == 403
    assert not os.path.exists(f"{settings.upload_dir}/alice/{upload}")


def test_only_the_node_holding_a_home_moves_it_here_or_takes_it_back(node):
    import os

    owner_id, owner_key = _other_node("echo", roles=("runtime",))
    other_id, other_key = _other_node("foxtrot", roles=("runtime",))
    cluster.HOMES["alice"] = {"games": owner_id}
    home = os.path.join(settings.storage_path, "alice", "games")
    path = "/peer/homes/alice/games"
    for node_id, key in ((other_id, other_key),):
        token = _signed(key, node_id, "PUT", path)
        assert node.put(path, content=b"", headers={**PEER, "Authorization": token}).status_code == 403
    os.makedirs(home)
    token = _signed(other_key, other_id, "DELETE", path)
    assert node.delete(path, headers={**PEER, "Authorization": token}).status_code == 403
    assert os.path.isdir(home), "another node cannot remove a copy it did not send"
    token = _signed(owner_key, owner_id, "DELETE", path)
    assert node.delete(path, headers={**PEER, "Authorization": token}).status_code == 204
    assert not os.path.exists(home), "the node that sent it takes back a move that failed"


def test_a_launch_reports_its_stages_to_the_user_who_started_it(node):
    from app import progress

    launch = "123e4567-e89b-12d3-a456-426614174abc"
    assert progress.begin("not-a-uuid", "alice") is None
    progress.step("storage")
    assert progress.begin(launch, "alice") == launch
    progress.step("image", image="example/app:latest")
    assert progress.get(launch, "bob") is None and progress.begin(launch, "bob") is None
    progress.begin(launch, "alice")
    seen = progress.view(progress.get(launch, "alice"))
    assert seen["stage"] == "image" and seen["detail"] == {"image": "example/app:latest"}
    progress.finish({"session_url": "/x/?access_token=t", "session_id": "x"})
    progress.step("waiting")
    done = progress.view(progress.get(launch, "alice"))
    assert done["stage"] == "ready" and done["session_id"] == "x"
    other = "123e4567-e89b-12d3-a456-426614174abd"
    progress.begin(other, "alice")
    progress.finish(error="No node open to this account has room for the session.")
    assert progress.view(progress.get(other, "alice"))["error"].startswith("No node")


def test_a_refused_launch_is_reported_as_failed_and_only_to_its_owner(node):
    signed_in = node.post("/api/auth/key", json={"key": "a-root-key-for-the-tests"}, headers=WEB)
    cookie = {**WEB, "Cookie": signed_in.headers["set-cookie"].split(";", 1)[0]}
    launch = "123e4567-e89b-12d3-a456-426614174abe"
    assert node.get(f"/api/launch/progress/{launch}", headers=cookie).status_code == 404
    refused = node.post("/api/launch/simple", json={"application_id": "missing", "launch_id": launch}, headers=cookie)
    assert refused.status_code == 404
    seen = node.get(f"/api/launch/progress/{launch}", headers=cookie)
    assert seen.status_code == 200 and seen.json()["stage"] == "failed" and "not found" in seen.json()["error"]
    assert node.get(f"/api/launch/progress/{launch}").status_code in (400, 401)


def test_the_audit_log_is_searched_and_paged_newest_first(node):
    from app import audit

    for n in range(7):
        audit.record("launch", "alice" if n % 2 else "bob", session=f"s{n}", app="Firefox")
    audit.record("admin", "admin", method="PUT", path="/api/admin/groups/staff")
    signed_in = node.post("/api/auth/key", json={"key": "a-root-key-for-the-tests"}, headers=WEB)
    cookie = {**WEB, "Cookie": signed_in.headers["set-cookie"].split(";", 1)[0]}
    page = node.get("/api/admin/cluster/audit?limit=3", headers=cookie).json()
    assert page["total"] == 9 and len(page["events"]) == 3 and page["events"][0]["event"] == "sign_in"
    assert page["days"] == [audit.datetime.datetime.now(audit.datetime.UTC).strftime("%Y-%m-%d")]
    found = node.get("/api/admin/cluster/audit?q=ALICE+firefox&limit=50", headers=cookie).json()
    assert found["total"] == 3 and {e["user"] for e in found["events"]} == {"alice"}
    later = node.get("/api/admin/cluster/audit?q=launch&offset=5&limit=5", headers=cookie).json()
    assert later["total"] == 7 and len(later["events"]) == 2
    assert node.get("/api/admin/cluster/audit?day=2020-01-01", headers=cookie).json()["total"] == 0
    assert node.get("/api/admin/cluster/audit?since=2020-01-01&q=staff", headers=cookie).json()["total"] == 1


def test_an_app_laboratory_session_is_one_per_admin_and_in_no_session_list(node):
    signed_in = node.post("/api/auth/key", json={"key": "a-root-key-for-the-tests"}, headers=WEB)
    cookie = {**WEB, "Cookie": signed_in.headers["set-cookie"].split(";", 1)[0]}
    assert node.get("/api/admin/lab", headers=cookie).json() == {"session": None}
    state.sessions["11111111-1111-4111-8111-111111111111"] = {
        "username": "admin", "lab": True, "provider_app_id": "meta", "app_name": "Meta", "app_logo": "",
        "created_at": time.time(), "access_token": "t", "instance_id": "",
    }  # fmt: skip
    state.sessions["22222222-2222-4222-8222-222222222222"] = dict(
        state.sessions["11111111-1111-4111-8111-111111111111"], lab=False, app_name="Plain"
    )
    open_lab = node.get("/api/admin/lab", headers=cookie).json()["session"]
    assert open_lab["app_name"] == "Meta" and open_lab["session_url"].startswith("/11111111-")
    assert [s["app_name"] for s in node.get("/api/sessions", headers=cookie).json()] == ["Plain"]
    listed = node.get("/api/admin/sessions", headers=cookie).json()
    assert [s["app_name"] for u in listed for s in u["sessions"]] == ["Plain"]
    assert [s["session_id"][:8] for s in cluster.sessions_of("admin")] == ["22222222"]
    again = node.post("/api/admin/launch/meta_customize", json={"application_id": "meta"}, headers=cookie)
    assert again.status_code == 409 and "Meta" in again.json()["detail"]


def test_a_node_in_docker_is_named_after_its_container_unless_a_name_is_set(node, monkeypatch):
    from app import docker_utils

    # Without Docker, as on a host or in tests, the host name stands in.
    assert docker_utils.own_container_name() == "" and cluster.NODE_ID == cluster.node_id_for(cluster.os.uname()[1])
    monkeypatch.setattr(docker_utils, "own_container_name", lambda: "Sealskin Box")
    cluster.init()
    assert cluster.NODE_ID == "sealskin-box"
    monkeypatch.setattr(settings, "node_name", "alpha")
    cluster.init()
    assert cluster.NODE_ID == "alpha"


def test_a_recreated_container_takes_over_the_records_of_its_earlier_names_and_stays_alone(node, monkeypatch):
    from app import filesync

    own = cluster.self_record()
    stale = {**own, "id": "0123456789ab", "name": "0123456789ab", "public_key": "-----BEGIN PUBLIC KEY-----\nold\n-----END PUBLIC KEY-----",
             "approved": True, "pool": "gpu", "joined_at": time.time() - 86400}  # fmt: skip
    persistence.write_yaml_sync(cluster.node_file("0123456789ab"), stale)
    persistence.remove(cluster.node_file(cluster.NODE_ID))
    monkeypatch.setattr(settings, "files_sync", "auto")
    cluster.register_self()
    cluster.load_registry()
    assert set(cluster.NODES) == {cluster.NODE_ID}
    taken = cluster.NODES[cluster.NODE_ID]
    assert taken["approved"] is True and taken["pool"] == "gpu" and taken["joined_at"] == stale["joined_at"]
    assert cluster.is_approved() and not cluster.is_clustered() and not filesync.enabled()
    assert cluster.members() == [cluster.NODE_ID] and cluster.PEERS == {}
    # A record of another node, under another address and key, makes the new name a new node that waits.
    persistence.remove(cluster.node_file(cluster.NODE_ID))
    other_id, _ = _other_node("bravo")
    persistence.write_yaml_sync(cluster.node_file(other_id), cluster.NODES[other_id])
    cluster.register_self()
    cluster.load_registry()
    assert cluster.is_approved() is False and len(cluster.NODES) == 2
    # With a bucket, membership is the bucket's keys: no takeover and no approval.
    monkeypatch.setattr(cluster, "members_by_right", lambda: True)
    persistence.remove(cluster.node_file(cluster.NODE_ID))
    persistence.write_yaml_sync(cluster.node_file("0123456789ab"), stale)
    cluster.register_self()
    cluster.load_registry()
    assert cluster.is_approved() and "0123456789ab" in cluster.NODES


def test_a_peer_signature_binds_the_path_as_it_goes_on_the_wire(node):
    from urllib.parse import quote

    node_id, key = _other_node("bravo", roles=("runtime",))
    for raw_key in ("files/alice/My Doc.txt", "files/alice/Überblick.txt", "files/alice/a+b&c=d.txt"):
        # As `store.PeerStore` sends it, through `cluster.call_sync`.
        path = "/peer/store/" + quote(raw_key, safe="/-_.~")
        token = _signed(key, node_id, "PUT", path, b"hello")
        assert node.put(path, content=b"hello", headers={**PEER, "Authorization": token}).status_code == 200
        assert store.get(raw_key)[0] == b"hello"
        token = _signed(key, node_id, "GET", "/peer/store/files/alice/other.txt")
        assert node.get(path, headers={**PEER, "Authorization": token}).status_code == 401
    # A path given decoded is signed as the client will encode it.
    token = _signed(key, node_id, "GET", "/peer/store/files/alice/My Doc.txt")
    assert node.get("/peer/store/files/alice/My%20Doc.txt", headers={**PEER, "Authorization": token}).content == b"hello"
    assert cluster.wire_path("/peer/status?q=a b") == "/peer/status?q=a%20b"


def test_a_pod_overlay_setting_is_written_only_as_the_nodes_take_it(node):
    path = cluster.os.path.join(settings.cluster_path, "settings.yml")
    signed_in = node.post("/api/auth/key", json={"key": "a-root-key-for-the-tests"}, headers=WEB)
    cookie = {**WEB, "Cookie": signed_in.headers["set-cookie"].split(";", 1)[0]}
    overlay = "spec:\n  runtimeClassName: gvisor\n"
    options = "- name: l40s\n  driver: nvidia\n"
    for name, value, named in (
        ("kubernetes_session_overlay", "spec: {serviceAccountName: sealskin}", "serviceAccountName"),
        ("kubernetes_gpu_options", "- {name: auto, driver: nvidia}", "'auto'"),
        ("kubernetes_session_overlay", "spec: [", "not YAML"),
    ):
        refused = node.put("/api/admin/cluster/settings", json={name: value, "files_sync": "on"}, headers=cookie)
        assert refused.status_code == 400 and named in refused.json()["detail"], name
    assert "files_sync" not in (persistence.read_yaml(path, {}) or {})
    written = node.put(
        "/api/admin/cluster/settings", json={"kubernetes_session_overlay": overlay, "kubernetes_gpu_options": options}, headers=cookie
    )
    assert written.status_code == 200 and written.json()["written_settings"] == ["kubernetes_gpu_options", "kubernetes_session_overlay"]
    # Writing another setting leaves the overlays as they were written, newlines and all.
    node.put("/api/admin/cluster/settings", json={"files_sync": "on"}, headers=cookie)
    record = persistence.read_yaml(path)
    assert record["kubernetes_session_overlay"] == overlay and record["kubernetes_gpu_options"] == options
    cluster.load_registry()
    assert settings.kubernetes_session_overlay == overlay
    node.put("/api/admin/cluster/settings", json={"kubernetes_session_overlay": "", "kubernetes_gpu_options": ""}, headers=cookie)
    cluster.load_registry()
    assert settings.kubernetes_session_overlay == ""


def test_a_secret_cluster_setting_is_sealed_under_the_store_key(node, monkeypatch):
    from app import filecrypt

    path = cluster.os.path.join(settings.cluster_path, "settings.yml")
    signed_in = node.post("/api/auth/key", json={"key": "a-root-key-for-the-tests"}, headers=WEB)
    cookie = {**WEB, "Cookie": signed_in.headers["set-cookie"].split(";", 1)[0]}
    monkeypatch.setattr(settings, "store_key", "a-long-random-string-every-node-holds")
    written = node.put("/api/admin/cluster/settings", json={"oidc_client_secret": "hunter2", "oidc_client_id": "app"}, headers=cookie)
    assert written.status_code == 200 and written.json()["written_settings"] == ["oidc_client_id", "oidc_client_secret"]
    assert b"hunter2" not in persistence.read_bytes(path)
    record = persistence.read_yaml(path)
    assert record["oidc_client_secret"]["key_id"] == filecrypt.key_id() and record["oidc_client_id"] == "app"
    cluster.load_registry()
    assert settings.oidc_client_secret == "hunter2" and settings.oidc_client_id == "app"
    # A value written before the key was set is read as it is; one sealed under another key is left to the node's own.
    persistence.write_yaml_sync(path, {**record, "oidc_client_secret": "plain-old"})
    cluster.load_registry()
    assert settings.oidc_client_secret == "plain-old"
    persistence.write_yaml_sync(path, record)
    monkeypatch.setattr(settings, "store_key", "another-key")
    cluster.load_registry()
    assert settings.oidc_client_secret == ""
    # Without a store key the secret is written as it is.
    monkeypatch.setattr(settings, "store_key", "")
    node.put("/api/admin/cluster/settings", json={"oidc_client_secret": "hunter3"}, headers=cookie)
    assert persistence.read_yaml(path)["oidc_client_secret"] == "hunter3"


def _certificates_of(text):
    return re.findall(r"-----BEGIN CERTIFICATE-----.*?-----END CERTIFICATE-----", text, re.S)


def test_a_trust_bundle_kept_from_the_last_run_survives_the_node_taking_up_a_certificate(node, monkeypatch):
    other = cluster._self_signed(ec.generate_private_key(ec.SECP256R1()), hashes.SHA256()).strip()
    monkeypatch.setattr(cluster, "_trust_text", "")
    _cert, _key, trust_path = cluster.peer_certificate_paths()
    cluster._write_trust(other + "\n")
    monkeypatch.setattr(cluster, "_caddy_loads", lambda *_paths: True)
    cluster.init()
    bundle = open(trust_path, encoding="utf-8").read()
    assert other in bundle
    assert all(block in bundle for block in _certificates_of(cluster.own_peer_certificates())) and len(_certificates_of(bundle)) == 3
