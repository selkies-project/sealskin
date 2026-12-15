"""What the Rust server (`crates/sealskin`) made of a handshake opens here.

`crates/sealskin/tests/fixtures/e2ee/rust.json` is a version 2 exchange over
RSA alone that the Rust server completed with the server key beside it, and
an answer it sealed under the key it derived. The Rust tests open what this
server made of one (`python.json`); this opens the reverse.
"""

import base64
import json
import os

from cryptography.hazmat.primitives import hashes, serialization
from cryptography.hazmat.primitives.asymmetric import padding
from cryptography.hazmat.primitives.ciphers.aead import AESGCM

from app import e2ee

FIXTURES = os.path.join(os.path.dirname(__file__), "..", "..", "crates", "sealskin", "tests", "fixtures", "e2ee")


def _load() -> tuple[dict, object]:
    with open(os.path.join(FIXTURES, "rust.json"), encoding="utf-8") as handle:
        vector = json.load(handle)
    with open(os.path.join(FIXTURES, "server_key.pem"), "rb") as handle:
        key = serialization.load_pem_private_key(handle.read(), password=None)
    return vector, key


def test_the_rust_servers_nonce_is_signed_by_its_key():
    vector, key = _load()
    signed = base64.b64decode(vector["nonce"])
    key.public_key().verify(
        base64.b64decode(vector["signature"]),
        signed,
        padding.PSS(mgf=padding.MGF1(hashes.SHA256()), salt_length=32),
        hashes.SHA256(),
    )
    assert signed.startswith(e2ee.MARK)


def test_the_rust_servers_key_is_the_one_python_derives():
    vector, key = _load()
    wrapped = base64.b64decode(vector["encrypted_session_key"])
    secret = key.decrypt(wrapped, padding.OAEP(mgf=padding.MGF1(hashes.SHA256()), algorithm=hashes.SHA256(), label=None))
    assert secret == base64.b64decode(vector["secret"])
    server_der = key.public_key().public_bytes(serialization.Encoding.DER, serialization.PublicFormat.SubjectPublicKeyInfo)
    derived, confirmation = e2ee.derive(secret, e2ee.transcript(base64.b64decode(vector["nonce"]), server_der, b"", b"", wrapped))
    assert base64.b64encode(derived).decode() == vector["key"]
    assert base64.b64encode(confirmation).decode() == vector["confirm"]


def test_an_answer_the_rust_server_sealed_opens():
    vector, _key = _load()
    envelope = vector["envelope"]
    opened = AESGCM(base64.b64decode(vector["key"])).decrypt(
        base64.b64decode(envelope["iv"]), base64.b64decode(envelope["ciphertext"]), None
    )
    assert json.loads(opened) == json.loads(vector["body"])
