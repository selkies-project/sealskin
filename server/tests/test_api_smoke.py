"""End-to-end smoke test through the ASGI app: handshake, JWT, E2EE, install/patch."""

import base64
import json
import os
import time

import httpx
import jwt
import pytest
import yaml
from cryptography.hazmat.primitives import hashes, serialization
from cryptography.hazmat.primitives.asymmetric import padding, rsa
from cryptography.hazmat.primitives.ciphers.aead import AESGCM
from fastapi.testclient import TestClient

from app.settings import settings
from app.state import state
from tests.conftest import PROXY_SECRET, STORE_APP

#: What Caddy's forward_auth sub-request carries.
INTERNAL = {"X-SealSkin-Secret": PROXY_SECRET}

pytestmark = pytest.mark.filterwarnings("ignore::DeprecationWarning")

#: The token names the calling client's own crypto session.
OWN = object()


def _pem_pair():
    key = rsa.generate_private_key(public_exponent=65537, key_size=2048)
    priv = key.private_bytes(
        serialization.Encoding.PEM, serialization.PrivateFormat.PKCS8, serialization.NoEncryption()
    ).decode()
    pub = key.public_key().public_bytes(
        serialization.Encoding.PEM, serialization.PublicFormat.SubjectPublicKeyInfo
    ).decode()
    return key, priv, pub


class Client:
    """Minimal replica of the browser client's crypto."""

    def __init__(self, http, server_pub_pem, username, user_priv_pem):
        self.http = http
        self.server_pub = serialization.load_pem_public_key(server_pub_pem.encode())
        self.username = username
        self.user_priv = user_priv_pem
        self.session_id = None
        self.aes_key = None

    def handshake(self):
        init = self.http.post("/api/handshake/initiate").json()
        self.server_pub.verify(
            base64.b64decode(init["signature"]),
            base64.b64decode(init["nonce"]),
            padding.PSS(mgf=padding.MGF1(hashes.SHA256()), salt_length=32),
            hashes.SHA256(),
        )
        self.aes_key = os.urandom(32)
        wrapped = self.server_pub.encrypt(
            self.aes_key,
            padding.OAEP(mgf=padding.MGF1(hashes.SHA256()), algorithm=hashes.SHA256(), label=None),
        )
        resp = self.http.post(
            "/api/handshake/exchange",
            json={"encrypted_session_key": base64.b64encode(wrapped).decode()},
        )
        assert resp.status_code == 200, resp.text
        self.session_id = resp.json()["session_id"]

    def call(self, method, url, body=None, extra_headers=None, sid=OWN):
        """An encrypted request whose token names `sid`: this client's session by default, none for None."""
        now = int(time.time())
        claims = {"iat": now, "exp": now + 300, "sub": self.username}
        if sid is not None:
            claims["sid"] = self.session_id if sid is OWN else sid
        token = jwt.encode(claims, self.user_priv, algorithm="RS256")
        headers = {"X-Session-ID": self.session_id, "Authorization": f"Bearer {token}"}
        headers.update(extra_headers or {})
        content = None
        if body is not None:
            iv = os.urandom(12)
            ct = AESGCM(self.aes_key).encrypt(iv, json.dumps(body).encode(), None)
            content = json.dumps(
                {"iv": base64.b64encode(iv).decode(), "ciphertext": base64.b64encode(ct).decode()}
            )
            headers["Content-Type"] = "application/json"
        resp = self.http.request(method, url, headers=headers, content=content)
        if resp.status_code == 204 or not resp.content:
            return resp.status_code, None
        payload = resp.json()
        if "ciphertext" in payload:
            plain = AESGCM(self.aes_key).decrypt(
                base64.b64decode(payload["iv"]), base64.b64decode(payload["ciphertext"]), None
            )
            return resp.status_code, json.loads(plain)
        return resp.status_code, payload


@pytest.fixture
def api_client(tmp_path, monkeypatch, store_with_firefox):
    _key, server_priv, server_pub = _pem_pair()
    key_path = tmp_path / "server_key.pem"
    key_path.write_text(server_priv)
    monkeypatch.setattr(settings, "server_private_key_path", str(key_path))
    monkeypatch.setattr(settings, "auto_update_apps", False)
    monkeypatch.setattr(settings, "watch_config_files", False)
    monkeypatch.setattr(settings, "ui_path", str(tmp_path / "no-ui"))

    _ukey, user_priv, user_pub = _pem_pair()
    admins = tmp_path / "config" / "keys" / "admins"
    admins.mkdir(parents=True)
    (admins / "tester").write_text(user_pub)
    from app import persistence

    persistence.write_yaml_sync(
        settings.app_stores_path, [{"name": "Test Store", "url": "https://example.invalid/apps.yml"}]
    )

    import app.api as api_module
    from app import security

    security.init_server_keys()
    with TestClient(api_module.api_app, client=("127.0.0.1", 50000)) as http:
        client = Client(http, server_pub, "tester", user_priv)
        client.handshake()
        yield client


def test_template_schema_is_public(api_client):
    resp = api_client.http.get("/api/ui/template_schema")
    assert resp.status_code == 200
    names = [s["name"] for s in resp.json()["settings"]]
    assert "SELKIES_ENCODER" in names and "DOCKER_PRIVILEGED" in names
    assert api_client.http.get("/api/ui/version").json()["bridge"] == 1


def test_a_key_token_is_taken_only_with_the_session_it_names(api_client):
    """A key-file token travels outside the E2EE envelope, in cleartext on the API port after a
    plain-HTTP fallback, so one seen on the wire must buy nothing with a crypto session of another's
    making: it names the session it was signed for. A token naming none is taken only over this
    node's proxy, so over TLS, where an older client's still works."""
    assert api_client.call("POST", "/api/admin/status", {})[0] == 200
    victim = api_client.session_id
    api_client.handshake()
    assert api_client.session_id != victim
    status, body = api_client.call("POST", "/api/admin/status", {}, sid=victim)
    assert status == 401 and body["detail"] == "Token names another session."
    status, body = api_client.call("POST", "/api/admin/status", {}, sid=None)
    assert status == 401 and body["detail"] == "Token names no session."
    assert api_client.call("POST", "/api/admin/status", {}, sid=None, extra_headers=INTERNAL)[0] == 200
    assert api_client.call("POST", "/api/admin/status", {})[0] == 200


def test_status_install_patch_flow(api_client, store_with_firefox):
    status, data = api_client.call("POST", "/api/admin/status", {})
    assert status == 200 and data["is_admin"] is True and data["username"] == "tester"
    # Storage is measured only for a caller that asks, the profile, never for a page landing.
    assert data["expires"] is None and data["provider_groups"] == [] and data["storage_used"] is None
    assert api_client.call("POST", "/api/admin/status?storage=1", {})[1]["storage_used"] == 0

    status, available = api_client.call(
        "GET", "/api/admin/apps/available?url=https://example.invalid/apps.yml&store_name=Test%20Store"
    )
    assert status == 200 and available[0]["id"] == "firefox"

    install_body = {
        **available[0],
        "id": "inst-1",
        "source": "Test Store",
        "source_app_id": "firefox",
        "home_directories": True,
        "users": ["all"],
        "groups": [],
        "app_template": "Default",
    }
    status, installed = api_client.call("POST", "/api/admin/apps/installed", install_body)
    assert status == 201, installed
    assert installed["name"] == "Firefox"

    status, patched = api_client.call(
        "PATCH", "/api/admin/apps/installed/inst-1", {"name": "Work Firefox", "users": ["tester"]}
    )
    assert status == 200 and patched["name"] == "Work Firefox" and patched["users"] == ["tester"]

    with open(settings.installed_apps_path, encoding="utf-8") as handle:
        on_disk = yaml.safe_load(handle)
    assert on_disk == [
        {
            "id": "inst-1",
            "source": "Test Store",
            "source_app_id": "firefox",
            "app_template": "Default",
            "users": ["tester"],
            "groups": [],
            "auto_update": True,
            "home_directories": True,
            "is_meta_app": False,
            "overrides": {"name": "Work Firefox"},
        }
    ]

    status, apps = api_client.call("POST", "/api/applications", {})
    assert status == 200 and [a["name"] for a in apps] == ["Work Firefox"]

    status, listing = api_client.call("GET", "/api/admin/apps/installed")
    assert status == 200 and listing[0]["provider_config"]["image"].endswith("firefox:latest")

    status, _ = api_client.call("DELETE", "/api/admin/apps/installed/inst-1")
    assert status == 204


def test_gpu_options_are_refreshed_when_offered(api_client, monkeypatch):
    from app.providers.docker_provider import DockerProvider

    async def refresh(self):
        state.available_gpus[:] = [{"device": "gpu-l40s", "driver": "nvidia", "type": "nvidia"}]

    monkeypatch.setattr(DockerProvider, "refresh_gpus", refresh)
    status, data = api_client.call("POST", "/api/admin/data", {})
    assert status == 200 and [gpu["device"] for gpu in data["gpus"]] == ["gpu-l40s"]


def test_unauthenticated_and_bad_session_are_rejected(api_client):
    resp = api_client.http.post("/api/admin/status", headers={"X-Session-ID": "nope"})
    assert resp.status_code in (400, 401)
    assert api_client.http.get("/internal/resolve_session/abc", headers=INTERNAL).status_code == 404


def test_idempotency_key_replays_without_reexecuting(api_client, store_with_firefox):
    """A retried POST with the same key is answered once and installs one app."""
    status, available = api_client.call(
        "GET", "/api/admin/apps/available?url=https://example.invalid/apps.yml&store_name=Test%20Store"
    )
    assert status == 200
    install_body = {
        **available[0],
        "id": "inst-idem",
        "source": "Test Store",
        "source_app_id": "firefox",
        "home_directories": True,
        "users": ["all"],
        "groups": [],
        "app_template": "Default",
    }
    key = {"X-Idempotency-Key": "11111111-2222-3333-4444-555555555555"}
    first = api_client.call("POST", "/api/admin/apps/installed", install_body, extra_headers=key)
    second = api_client.call("POST", "/api/admin/apps/installed", install_body, extra_headers=key)
    assert first[0] == 201 and second == first

    status, listing = api_client.call("GET", "/api/admin/apps/installed")
    assert status == 200
    assert [app["id"] for app in listing].count("inst-idem") == 1


@pytest.fixture
def role_clients(tmp_path, monkeypatch, store_with_firefox):
    """An administrator, a user granted `edit_templates`, and a user without it."""
    _key, server_priv, server_pub = _pem_pair()
    key_path = tmp_path / "server_key.pem"
    key_path.write_text(server_priv)
    monkeypatch.setattr(settings, "server_private_key_path", str(key_path))
    monkeypatch.setattr(settings, "auto_update_apps", False)
    monkeypatch.setattr(settings, "watch_config_files", False)
    monkeypatch.setattr(settings, "ui_path", str(tmp_path / "no-ui"))
    keys = tmp_path / "config" / "keys"
    (keys / "admins").mkdir(parents=True)
    (keys / "users").mkdir(parents=True)
    private = {}
    for name, folder, edit in (("boss", "admins", None), ("editor", "users", True), ("plain", "users", False)):
        _k, priv, pub = _pem_pair()
        private[name] = priv
        if edit is None:
            (keys / folder / name).write_text(pub)
        else:
            (keys / folder / name).write_text(
                f"--- Settings ---\nactive: true\nedit_templates: {str(edit).lower()}\n--- Public Key ---\n{pub}"
            )
    from app import persistence

    persistence.write_yaml_sync(
        settings.app_stores_path, [{"name": "Test Store", "url": "https://example.invalid/apps.yml"}]
    )

    import app.api as api_module
    from app import security

    security.init_server_keys()
    with TestClient(api_module.api_app) as http:
        clients = {}
        for name in private:
            clients[name] = Client(http, server_pub, name, private[name])
            clients[name].handshake()
        yield clients


def test_template_editors_keep_docker_settings_to_administrators(role_clients):
    boss, editor, plain = role_clients["boss"], role_clients["editor"], role_clients["plain"]
    templates = "/api/admin/apps/templates"

    assert plain.call("GET", templates)[0] == 403
    assert editor.call("GET", templates)[0] == 200
    assert editor.call("GET", "/api/admin/apps/stores")[0] == 403

    assert editor.call("POST", templates, {"name": "Team", "settings": {"TITLE": "Team"}})[0] == 201
    assert editor.call("POST", templates, {"name": "Team", "settings": {"DOCKER_PRIVILEGED": "true"}})[0] == 403
    assert editor.call("POST", templates, {"name": "Team", "settings": {"KUBERNETES_POD_TEMPLATE": "cad"}})[0] == 403
    placed = {"KUBERNETES_POD_TEMPLATE": "../secrets/sealskin"}
    assert boss.call("POST", templates, {"name": "Placed", "settings": placed})[0] == 422
    assert boss.call("POST", templates, {"name": "Placed", "settings": {"KUBERNETES_POD_TEMPLATE": "cad"}})[0] == 201
    assert editor.call("DELETE", f"{templates}/Placed")[0] == 403
    assert boss.call("DELETE", f"{templates}/Placed")[0] == 204

    # A pod overlay is an administrator's, held to the fields SealSkin takes; an editor saves it as it is.
    overlay = "spec:\n  runtimeClassName: gvisor\n  containers:\n  - name: app\n    resources: {limits: {memory: 4Gi}}\n"
    refused = {"KUBERNETES_POD_OVERLAY": "spec: {volumes: [{name: s, secret: {secretName: tls}}]}"}
    status, body = boss.call("POST", templates, {"name": "Overlaid", "settings": refused})
    assert status == 422 and "spec.volumes" in body["detail"]
    assert boss.call("POST", templates, {"name": "Overlaid", "settings": {"KUBERNETES_POD_OVERLAY": "spec: ["}})[0] == 422
    assert editor.call("POST", templates, {"name": "Team", "settings": {"KUBERNETES_POD_OVERLAY": overlay}})[0] == 403
    assert boss.call("POST", templates, {"name": "Overlaid", "settings": {"KUBERNETES_POD_OVERLAY": overlay}})[0] == 201
    status, saved = editor.call("POST", templates, {"name": "Overlaid", "settings": {"TITLE": "Kept"}})
    assert status == 201 and saved["settings"] == {"TITLE": "Kept", "KUBERNETES_POD_OVERLAY": overlay}
    same = {"TITLE": "Again", "KUBERNETES_POD_OVERLAY": overlay}
    assert editor.call("POST", templates, {"name": "Overlaid", "settings": same})[0] == 201
    flattened = {"TITLE": "Again", "KUBERNETES_POD_OVERLAY": overlay.replace("\n", " ")}
    assert editor.call("POST", templates, {"name": "Overlaid", "settings": flattened})[0] == 403
    assert boss.call("POST", templates, {"name": "Overlaid", "settings": flattened})[0] == 422
    assert boss.call("DELETE", f"{templates}/Overlaid")[0] == 204

    devices = "/dev/dri/renderD128"
    assert boss.call("POST", templates, {"name": "Hosted", "settings": {"DOCKER_DEVICES": devices}})[0] == 201
    status, saved = editor.call("POST", templates, {"name": "Hosted", "settings": {"TITLE": "Kept"}})
    assert status == 201 and saved["settings"] == {"TITLE": "Kept", "DOCKER_DEVICES": devices}
    changed = {"TITLE": "Kept", "DOCKER_DEVICES": "/dev/dri/renderD129"}
    assert editor.call("POST", templates, {"name": "Hosted", "settings": changed})[0] == 403
    same = {"TITLE": "Again", "DOCKER_DEVICES": devices}
    assert editor.call("POST", templates, {"name": "Hosted", "settings": same})[0] == 201

    # Nor what the container would run as it starts, under any of its names.
    for name in ("S6_STAGE2_HOOK", "LD_PRELOAD", "BASH_ENV", "PATH", "FILE__PASSWORD"):
        assert editor.call("POST", templates, {"name": "Team", "settings": {name: "/tmp/x"}})[0] == 403, name
    assert boss.call("POST", templates, {"name": "Hooked", "settings": {"S6_STAGE2_HOOK": "/x"}})[0] == 201
    status, saved = editor.call("POST", templates, {"name": "Hooked", "settings": {"TITLE": "Kept"}})
    assert status == 201 and saved["settings"] == {"TITLE": "Kept", "S6_STAGE2_HOOK": "/x"}
    assert editor.call("DELETE", f"{templates}/Hooked")[0] == 403
    assert boss.call("DELETE", f"{templates}/Hooked")[0] == 204

    assert editor.call("DELETE", f"{templates}/Hosted")[0] == 403
    for twin in ("hosted", "HOSTED"):
        assert editor.call("POST", templates, {"name": twin, "settings": {"TITLE": "Twin"}})[0] == 409
        assert boss.call("POST", templates, {"name": twin, "settings": {}})[0] == 409
        assert editor.call("DELETE", f"{templates}/{twin}")[0] == 404
    listed = {t["name"]: t["settings"] for t in boss.call("GET", templates)[1]}
    assert "hosted" not in listed and listed["Hosted"]["DOCKER_DEVICES"] == devices
    assert editor.call("DELETE", f"{templates}/Team")[0] == 204
    assert boss.call("DELETE", f"{templates}/Hosted")[0] == 204
    status, data = boss.call("POST", "/api/admin/status", {})
    assert status == 200 and data["settings"]["edit_templates"] is False


def test_handshake_bodies_are_bounded(api_client):
    """The exchange answers anyone, so it reads no more than a wrapped key's worth."""
    resp = api_client.http.post("/api/handshake/exchange", json={"encrypted_session_key": "A" * 20000})
    assert resp.status_code == 413
    resp = api_client.http.post("/api/handshake/exchange", json={"encrypted_session_key": "A" * 2000})
    assert resp.status_code == 422
    resp = api_client.http.post("/api/handshake/exchange", content=b"{" * 100)
    assert resp.status_code == 422


def test_crypto_sessions_are_capped(monkeypatch):
    """Past the cap, the sessions used least recently make room for a new one."""
    from app import security

    monkeypatch.setattr(security, "MAX_CRYPTO_SESSIONS", 8)
    state.crypto_sessions.clear()
    ids = [security.register_crypto_session(os.urandom(32)) for _ in range(20)]
    assert len(state.crypto_sessions) == 8
    assert set(state.crypto_sessions) == set(ids[-8:])
    state.crypto_sessions.clear()


def test_an_app_store_is_repointed_and_removed_by_administrators(role_clients, monkeypatch):
    from app import config_store

    boss, editor = role_clients["boss"], role_clients["editor"]
    stores = "/api/admin/apps/stores"
    first = "https://mirror.invalid/apps.yml"
    document = yaml.safe_dump({"apps": [STORE_APP]})

    class Fetched:
        text = document

        def raise_for_status(self):
            return None

    class Failing(Fetched):
        def raise_for_status(self):
            raise httpx.HTTPStatusError("404", request=httpx.Request("GET", first), response=httpx.Response(404))

    answers = {"response": Fetched()}
    asked = []

    class FakeClient:
        def __init__(self, *args, **kwargs):
            pass

        async def __aenter__(self):
            return self

        async def __aexit__(self, *exc):
            return False

        async def get(self, url, **kwargs):
            asked.append(url)
            return answers["response"]

    monkeypatch.setattr(config_store.httpx, "AsyncClient", FakeClient)

    # Only an administrator may change a store
    assert editor.call("PUT", f"{stores}/Test%20Store", {"url": first})[0] == 403
    assert editor.call("DELETE", f"{stores}/Test%20Store")[0] == 403
    assert boss.call("PUT", f"{stores}/Nowhere", {"url": first})[0] == 404
    assert boss.call("DELETE", f"{stores}/Nowhere")[0] == 404
    assert boss.call("PUT", f"{stores}/Test%20Store", {})[0] == 422
    assert boss.call("PUT", f"{stores}/Test%20Store", {"url": "  "})[0] == 422

    # A new address is fetched before it is taken, and the name stays
    status, store = boss.call("PUT", f"{stores}/Test%20Store", {"url": first})
    assert (status, store) == (200, {"name": "Test Store", "url": first})
    assert asked == [first]
    assert boss.call("GET", stores)[1] == [{"name": "Test Store", "url": first}]

    # An address that fails, or holds no catalogue, leaves the store and its catalogue as they were
    answers["response"] = Failing()
    status, error = boss.call("PUT", f"{stores}/Test%20Store", {"url": "https://down.invalid/apps.yml"})
    assert status == 400 and "down.invalid" in error["detail"]
    answers["response"] = type("Other", (Fetched,), {"text": "not: [a, catalogue"})()
    assert boss.call("PUT", f"{stores}/Test%20Store", {"url": "https://other.invalid/apps.yml"})[0] == 422
    assert boss.call("GET", stores)[1] == [{"name": "Test Store", "url": first}]
    assert config_store.get_store_entry("Test Store", "firefox") is not None

    # A store an installed app comes from stays until the app goes
    status, available = boss.call("GET", "/api/admin/apps/available?store_name=Test%20Store")
    assert status == 200, available
    body = {
        **available[0],
        "id": "inst-1",
        "source": "Test Store",
        "source_app_id": "firefox",
        "home_directories": True,
        "users": ["all"],
        "groups": [],
        "app_template": "Default",
    }
    status, installed = boss.call("POST", "/api/admin/apps/installed", body)
    assert status == 201, installed
    status, refused = boss.call("DELETE", f"{stores}/Test%20Store")
    assert status == 409 and "1 installed app" in refused["detail"]
    assert boss.call("DELETE", "/api/admin/apps/installed/inst-1")[0] == 204
    assert boss.call("DELETE", f"{stores}/Test%20Store")[0] == 204
    assert boss.call("GET", stores)[1] == []
    assert not os.path.exists(config_store.store_cache_file("Test Store"))
