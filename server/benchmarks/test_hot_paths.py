"""What the server does on every API call and every file it names, timed for CodSpeed.

Every call of the web UI and the extension is an AES-256-GCM envelope the server opens
(`get_decrypted_request_body`) and an answer it seals (`_encrypt_json_response`); every
credential is compared in constant time (`token_matches`); every user, home or share named
in a request becomes a path through `safe_join`; every user record is read from its file
(`parse_key_file`); and an app template's settings are brought to the current form on each
load (`migrate_legacy_template_settings`). Inputs are fixed, and each path is checked to
succeed once before it is timed: a benchmark that measured an error's early return would
read as a speedup.

`pytest --codspeed server/benchmarks` runs them; CI runs them under CodSpeed's instruction
counting (.github/workflows/codspeed.yml), which keys its history on the test names.
"""

from __future__ import annotations

import asyncio
import base64
import json
import os

import pytest
from cryptography.hazmat.primitives.ciphers.aead import AESGCM
from starlette.requests import Request

from app import security, user_manager
from app.config_store import migrate_legacy_template_settings
from app.fsutil import safe_join
from app.settings import settings
from app.state import CryptoSession, state

KEY = bytes(range(32))
IV = bytes(range(12))

#: A launch request as the web UI sends it, about the size of the common ones.
LAUNCH = {
    "application_id": "firefox",
    "home_name": "work",
    "language": "en_US.UTF-8",
    "launch_in_background": False,
    "selected_gpu": None,
    "env": {f"VAR_{i}": "x" * 24 for i in range(16)},
    "url": "https://example.com/" + "a" * 120,
}

#: An answer of an app list's size: forty applications with their settings.
APPS = json.dumps(
    [
        {
            "id": f"app-{i}",
            "name": f"Application {i}",
            "image": f"ghcr.io/example/app-{i}:latest",
            "logo": f"/logos/app-{i}.png",
            "settings": {"gpu": True, "persistent": i % 2 == 0, "env": {"A": "1", "B": "2"}},
        }
        for i in range(40)
    ]
).encode()


@pytest.fixture
def loop():
    """One event loop for every call a benchmark makes."""
    running = asyncio.new_event_loop()
    yield running
    running.close()


@pytest.fixture
def session(monkeypatch):
    """A negotiated E2EE session, registered as the handshake leaves it."""
    monkeypatch.setattr(state, "crypto_sessions", {})
    return security.register_crypto_session(KEY)


def _sealed_request(session_id: str, document: dict) -> Request:
    """A request carrying `document` in an E2EE envelope for `session_id`."""
    ciphertext = AESGCM(KEY).encrypt(IV, json.dumps(document).encode(), None)
    body = json.dumps(
        {"iv": base64.b64encode(IV).decode(), "ciphertext": base64.b64encode(ciphertext).decode()}
    ).encode()

    async def receive() -> dict:
        return {"type": "http.request", "body": body, "more_body": False}

    scope = {
        "type": "http",
        "method": "POST",
        "path": "/api/launch",
        "headers": [(b"x-session-id", session_id.encode()), (b"content-type", b"application/json")],
        "query_string": b"",
        "client": ("127.0.0.1", 50000),
        "server": ("127.0.0.1", 8000),
        "scheme": "https",
    }
    return Request(scope, receive)


def test_open_a_request_envelope(benchmark, loop, session):
    """Open the AES-GCM envelope of a launch request, as every API call's body is."""
    assert loop.run_until_complete(security.get_decrypted_request_body(_sealed_request(session, LAUNCH))) == LAUNCH

    @benchmark
    def opened():
        return loop.run_until_complete(security.get_decrypted_request_body(_sealed_request(session, LAUNCH)))


def test_seal_an_answer(benchmark):
    """Seal an app list's answer in an envelope, as every API call's answer is."""
    sealed = CryptoSession(key=KEY)
    first = json.loads(security._encrypt_json_response(sealed, APPS, 200).body)
    assert AESGCM(KEY).decrypt(base64.b64decode(first["iv"]), base64.b64decode(first["ciphertext"]), None) == APPS
    benchmark(security._encrypt_json_response, sealed, APPS, 200)


def test_compare_a_credential(benchmark):
    """Compare a token in constant time, as every credential check does."""
    token = "t" * 43
    assert security.token_matches(token, token)
    benchmark(security.token_matches, token, token)


def test_join_a_home_path(benchmark):
    """Join a user's home into a path held in the storage, as every named file is."""
    path = safe_join(settings.storage_path, "alice", "work")
    assert path == os.path.join(os.path.realpath(settings.storage_path), "alice", "work")
    benchmark(safe_join, settings.storage_path, "alice", "work")


def test_read_a_user_record(benchmark):
    """Read a user record from its file, settings and public key."""
    settings_dict = {"active": True, "groups": ["staff", "gpu"], "persistent_storage": True, "storage_limit": 50}
    pem = "-----BEGIN PUBLIC KEY-----\n" + "A" * 64 + "\n" * 1 + "-----END PUBLIC KEY-----"
    user_manager.write_user_file("alice", pem, settings_dict)
    path = safe_join(settings.keys_base_path, "users", "alice")
    parsed, key = user_manager.parse_key_file(path)
    assert parsed is not None and parsed["groups"] == ["staff", "gpu"] and key.startswith("-----BEGIN")
    benchmark(user_manager.parse_key_file, path)


def test_bring_a_template_up_to_date(benchmark):
    """Translate a legacy app template's Selkies settings to their current names."""
    legacy = {
        "SELKIES_IS_MANUAL_RESOLUTION_MODE": "true",
        "SELKIES_H264_CRF": "25",
        "SELKIES_H264_FULLCOLOR": "false",
        "SELKIES_H264_STREAMING_MODE": "true",
        "SELKIES_H264_PAINTOVER_CRF": "18",
        "SELKIES_CLIPBOARD_ENABLED": "true",
        "SELKIES_CLIPBOARD_IN_ENABLED": "true",
        "SELKIES_CLIPBOARD_OUT_ENABLED": "false",
        "DASHBOARD": "selkies-dashboard-wish",
        "SELKIES_ENCODER": "x264enc,x264enc-striped,jpeg",
        **{f"SELKIES_OTHER_{i}": str(i) for i in range(12)},
    }
    migrated = migrate_legacy_template_settings(legacy)
    assert migrated["SELKIES_VIDEO_CRF"] == "25" and migrated["SELKIES_ENABLE_CLIPBOARD"] == "in"
    assert migrated["SELKIES_UI_LAYOUT"] and migrated["SELKIES_ENCODER"] == "h264enc,jpeg"
    benchmark(migrate_legacy_template_settings, legacy)
