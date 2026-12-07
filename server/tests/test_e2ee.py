"""The E2EE handshake's two versions (`app.e2ee`), through the ASGI app.

`V2` replays what the version 2 client does, with pyca's ML-KEM-768 and RSA, so a session it
agrees on is used for an encrypted call; `e2ee_v2_vector.json` holds a derivation the client's
tests derive too, so the two ends agree byte for byte.
"""

import base64
import hashlib
import hmac
import json
import os
import pathlib
import time

import pytest
from cryptography.hazmat.primitives import hashes, serialization
from cryptography.hazmat.primitives.asymmetric import mlkem, padding

from app import e2ee
from app.state import state
from tests import test_api_smoke as smoke

#: The smoke tests' server, with a version 1 handshake done.
api_client = smoke.api_client

VECTOR = json.loads((pathlib.Path(__file__).parent / "e2ee_v2_vector.json").read_text())
PSS = padding.PSS(mgf=padding.MGF1(hashes.SHA256()), salt_length=32)
OAEP = padding.OAEP(mgf=padding.MGF1(algorithm=hashes.SHA256()), algorithm=hashes.SHA256(), label=None)


def _b(value):
    return base64.b64decode(value)


def _b64(data):
    return base64.b64encode(data).decode()


class V2:
    """The version 2 client's side of the handshake, step by step."""

    def __init__(self, client: smoke.Client, kem=True):
        self.http = client.http
        self.server_pub = client.server_pub
        self.client = client
        self.kem = kem

    def initiate(self):
        self.client_random = os.urandom(32)
        body = {"client_random": _b64(self.client_random), "kem": ["ML-KEM-768"] if self.kem else []}
        answer = self.http.post("/api/handshake/initiate", json=body)
        assert answer.status_code == 200, answer.text
        self.answer = answer.json()
        self.nonce = _b(self.answer["nonce"])
        self.server_pub.verify(_b(self.answer["signature"]), self.nonce, PSS, hashes.SHA256())
        # The client's checks: the mark, its random and its offer back, and the key the nonce names.
        assert self.nonce[:16] == e2ee.MARK and self.nonce[16:48] == self.client_random
        offered, selected = self.nonce[96], self.nonce[97]
        assert offered == (1 if self.kem else 0) and selected == offered
        self.kem_key = _b(self.answer["kem_public_key"]) if selected else b""
        assert self.nonce[98:] == (hashlib.sha256(self.kem_key).digest() if selected else bytes(32))
        return self

    def exchange(self, tamper=None, **override):
        self.secret = os.urandom(32)
        self.wrapped = self.server_pub.encrypt(self.secret, OAEP)
        self.kem_secret, self.kem_ciphertext = b"", b""
        if self.kem_key:
            self.kem_secret, self.kem_ciphertext = mlkem.MLKEM768PublicKey.from_public_bytes(self.kem_key).encapsulate()
        body = {"handshake_id": self.answer["handshake_id"], "encrypted_session_key": _b64(self.wrapped)}
        if self.kem_ciphertext:
            body["kem_ciphertext"] = _b64(tamper(self.kem_ciphertext) if tamper else self.kem_ciphertext)
        body.update(override)
        body = {k: v for k, v in body.items() if v is not None}
        return self.http.post("/api/handshake/exchange", json=body)

    def agreed(self, response):
        """The key the client derives, after checking the server's confirmation of it."""
        server_key = self.server_pub.public_bytes(serialization.Encoding.DER, serialization.PublicFormat.SubjectPublicKeyInfo)
        record = e2ee.transcript(self.nonce, server_key, self.kem_key, self.kem_ciphertext, self.wrapped)
        key, confirmation = e2ee.derive(self.kem_secret + self.secret, record)
        assert hmac.compare_digest(_b(response.json()["confirm"]), confirmation)
        return key


def _call_with(api_client, session_id, key):
    api_client.session_id, api_client.aes_key = session_id, key
    return api_client.call("POST", "/api/admin/status", {})


def test_every_nonce_the_server_signs_is_marked_a_version_1_clients_too(api_client):
    answer = api_client.http.post("/api/handshake/initiate").json()
    assert set(answer) == {"nonce", "signature"}
    signed = _b(answer["nonce"])
    api_client.server_pub.verify(_b(answer["signature"]), signed, PSS, hashes.SHA256())
    assert len(signed) == 130 and signed[:16] == e2ee.MARK
    assert signed[16:48] == bytes(32) and signed[96:98] == b"\0\0" and signed[98:] == bytes(32)
    assert state.pending_handshakes == {}


def test_a_version_1_client_agrees_on_its_own_key_as_before(api_client):
    api_client.handshake()
    assert state.crypto_sessions[api_client.session_id].key == api_client.aes_key
    assert api_client.call("POST", "/api/admin/status", {})[0] == 200


def test_a_version_2_client_with_ml_kem_agrees_on_a_key_the_server_confirms(api_client):
    v2 = V2(api_client).initiate()
    response = v2.exchange()
    assert response.status_code == 200, response.text
    key = v2.agreed(response)
    session_id = response.json()["session_id"]
    assert state.crypto_sessions[session_id].key == key
    # The key is neither secret alone, so a break of RSA or of ML-KEM alone does not give it.
    assert key not in (v2.secret, v2.kem_secret)
    assert _call_with(api_client, session_id, key)[0] == 200
    assert state.pending_handshakes == {}


def test_a_version_2_client_without_ml_kem_agrees_on_rsa_alone_bound_to_its_nonce(api_client):
    v2 = V2(api_client, kem=False).initiate()
    assert "kem_public_key" not in v2.answer
    response = v2.exchange()
    assert response.status_code == 200, response.text
    key = v2.agreed(response)
    assert key != v2.secret
    assert _call_with(api_client, response.json()["session_id"], key)[0] == 200


def test_mechanisms_the_server_does_not_know_are_passed_over(api_client):
    answer = api_client.http.post("/api/handshake/initiate", json={"client_random": _b64(os.urandom(32)), "kem": ["X-KEM-9000"]}).json()
    assert _b(answer["nonce"])[96:98] == b"\0\0" and "kem_public_key" not in answer


def test_an_exchange_without_the_ml_kem_ciphertext_its_handshake_took_is_refused_and_the_handshake_spent(api_client):
    v2 = V2(api_client).initiate()
    assert v2.exchange(kem_ciphertext=None).status_code == 400
    assert v2.exchange().status_code == 400


def test_an_ml_kem_ciphertext_for_a_handshake_without_ml_kem_is_refused(api_client):
    v2 = V2(api_client, kem=False).initiate()
    assert v2.exchange(kem_ciphertext=_b64(bytes(1088))).status_code == 400


def test_an_ml_kem_ciphertext_of_another_size_is_refused(api_client):
    v2 = V2(api_client).initiate()
    assert v2.exchange(tamper=lambda ct: ct[:-1]).status_code == 400


def test_a_tampered_ml_kem_ciphertext_gives_a_confirmation_the_client_refuses(api_client):
    v2 = V2(api_client).initiate()
    response = v2.exchange(tamper=lambda ct: bytes([ct[0] ^ 1]) + ct[1:])
    assert response.status_code == 200
    with pytest.raises(AssertionError):
        v2.agreed(response)


def test_a_handshake_completes_once(api_client):
    v2 = V2(api_client).initiate()
    body = None

    def keep(ct):
        nonlocal body
        body = ct
        return ct

    assert v2.exchange(tamper=keep).status_code == 200
    replay = {"handshake_id": v2.answer["handshake_id"], "encrypted_session_key": _b64(v2.wrapped), "kem_ciphertext": _b64(body)}
    assert api_client.http.post("/api/handshake/exchange", json=replay).status_code == 400


def test_an_unknown_or_late_handshake_is_refused(api_client):
    v2 = V2(api_client).initiate()
    assert v2.exchange(handshake_id=_b64(os.urandom(16))).status_code == 400
    v2 = V2(api_client).initiate()
    state.pending_handshakes[v2.answer["handshake_id"]].created = time.monotonic() - e2ee.PENDING_SECONDS - 1
    assert v2.exchange().status_code == 400


def test_waiting_handshakes_are_capped_and_the_oldest_go(api_client, monkeypatch):
    monkeypatch.setattr(e2ee, "MAX_PENDING", 4)
    opened = [V2(api_client, kem=False).initiate() for _ in range(6)]
    assert list(state.pending_handshakes) == [v2.answer["handshake_id"] for v2 in opened[2:]]
    assert opened[0].exchange().status_code == 400
    assert opened[-1].exchange().status_code == 200


def test_initiate_bodies_are_bounded_and_checked(api_client):
    initiate = "/api/handshake/initiate"
    assert api_client.http.post(initiate, content=b" " * 20000).status_code == 413
    assert api_client.http.post(initiate, json={"client_random": "A" * 44, "kem": ["ML-KEM-768"] * 9}).status_code == 422
    assert api_client.http.post(initiate, json={"client_random": "!" * 44}).status_code == 422
    assert api_client.http.post(initiate, json={"client_random": _b64(os.urandom(31))}).status_code == 422
    # An object without a random is a version 1 opening.
    assert set(api_client.http.post(initiate, json={}).json()) == {"nonce", "signature"}


def _hkdf(secret, salt, info):
    """HKDF-SHA256 (RFC 5869) to 32 bytes, written out: one expansion block."""
    prk = hmac.new(salt, secret, hashlib.sha256).digest()
    return hmac.new(prk, info + b"\x01", hashlib.sha256).digest()


@pytest.mark.parametrize("case", ["hybrid", "rsa_only"])
def test_the_derivation_is_the_shared_vector_and_plain_hkdf(case):
    v = {k: _b(x) for k, x in VECTOR.items() if isinstance(x, str) and k != "about"}
    expected = VECTOR[case]
    hybrid = case == "hybrid"
    kem_key = v["kem_public_key"] if hybrid else b""
    assert mlkem.MLKEM768PrivateKey.from_seed_bytes(v["kem_seed"]).public_key().public_bytes_raw() == v["kem_public_key"]
    signed = e2ee.nonce(v["client_random"], v["server_random"], v["handshake_id"], expected["offered"], expected["selected"], kem_key)
    assert signed == _b(expected["nonce"])
    record = e2ee.transcript(signed, v["server_key"], kem_key, v["kem_ciphertext"] if hybrid else b"", v["wrapped"])
    assert hashlib.sha256(record).hexdigest() == expected["transcript_sha256"]
    secret = (v["ml_kem_secret"] if hybrid else b"") + v["rsa_secret"]
    key, confirmation = e2ee.derive(secret, record)
    assert (_b64(key), _b64(confirmation)) == (expected["key"], expected["confirm"])
    salt = hashlib.sha256(record).digest()
    assert key == _hkdf(secret, salt, e2ee.SESSION_KEY_INFO)
    assert confirmation == hmac.new(_hkdf(secret, salt, e2ee.CONFIRM_KEY_INFO), salt, hashlib.sha256).digest()
