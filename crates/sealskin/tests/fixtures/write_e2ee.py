"""Write what the Python server and a key-file client make of a handshake, for the Rust server to open.

`e2ee/server_key.pem` is a server key (PKCS#8, and the same key as PKCS#1 in
`server_key_pkcs1.pem`); `e2ee/python.json` holds a first-version wrapped key
and a second-version exchange over RSA alone, each with the key Python's
`app.e2ee` derives and an envelope it sealed under that key; `e2ee/tokens.json`
holds tokens PyJWT signed or broke, each with what `security.verify_token`'s
reading of it comes to, and the key that signed them as SPKI and as PKCS#1. Run from the repository root with the server's Python:
`python crates/sealskin/tests/fixtures/write_e2ee.py`.
"""

import base64
import json
import os
import sys

import jwt
from cryptography.hazmat.primitives import hashes, serialization
from cryptography.hazmat.primitives.asymmetric import padding, rsa
from cryptography.hazmat.primitives.ciphers.aead import AESGCM

HERE = os.path.join(os.path.dirname(os.path.abspath(__file__)), "e2ee")
sys.path.insert(0, os.path.join(os.path.dirname(HERE), "..", "..", "..", "..", "server"))

from app import e2ee  # noqa: E402

OAEP = padding.OAEP(mgf=padding.MGF1(algorithm=hashes.SHA256()), algorithm=hashes.SHA256(), label=None)
BODY = json.dumps({"apps": ["firefox"], "note": "sealed by Python"}).encode()


def b64(data: bytes) -> str:
    """Base64, as the wire carries bytes."""
    return base64.b64encode(data).decode()


def sealed(key: bytes) -> dict[str, str]:
    """`BODY` sealed under `key` as `security._encrypt_json_response` seals an answer."""
    iv = os.urandom(12)
    return {"iv": b64(iv), "ciphertext": b64(AESGCM(key).encrypt(iv, BODY, None))}


def outcome(token: str, public_pem: str) -> str:
    """What `security._key_user` makes of a token: `format`, `claims`, or `ok`."""
    try:
        jwt.decode(token, options={"verify_signature": False})
    except jwt.PyJWTError:
        return "format"
    try:
        jwt.decode(token, public_pem, algorithms=["RS256"], options={"require": ["exp"]}, leeway=60)
    except jwt.PyJWTError:
        return "claims"
    return "ok"


def main() -> None:
    """Write the key, the exchanges, and the tokens."""
    os.makedirs(HERE, exist_ok=True)
    server = rsa.generate_private_key(public_exponent=65537, key_size=2048)
    pkcs8 = server.private_bytes(serialization.Encoding.PEM, serialization.PrivateFormat.PKCS8, serialization.NoEncryption())
    pkcs1 = server.private_bytes(serialization.Encoding.PEM, serialization.PrivateFormat.TraditionalOpenSSL, serialization.NoEncryption())
    for name, data in (("server_key.pem", pkcs8), ("server_key_pkcs1.pem", pkcs1)):
        with open(os.path.join(HERE, name), "wb") as handle:
            handle.write(data)
    public = server.public_key()
    server_der = public.public_bytes(serialization.Encoding.DER, serialization.PublicFormat.SubjectPublicKeyInfo)

    first_key = os.urandom(32)
    secret = os.urandom(32)
    signed = e2ee.nonce(os.urandom(32), os.urandom(32), os.urandom(16), 0, 0, b"")
    wrapped = public.encrypt(secret, OAEP)
    key, confirmation = e2ee.derive(secret, e2ee.transcript(signed, server_der, b"", b"", wrapped))
    exchanges = {
        "server_public_key": public.public_bytes(serialization.Encoding.PEM, serialization.PublicFormat.SubjectPublicKeyInfo).decode(),
        "body": BODY.decode(),
        "first": {"encrypted_session_key": b64(public.encrypt(first_key, OAEP)), "key": b64(first_key), "envelope": sealed(first_key)},
        "second": {
            "nonce": b64(signed),
            "secret": b64(secret),
            "encrypted_session_key": b64(wrapped),
            "key": b64(key),
            "confirm": b64(confirmation),
            "envelope": sealed(key),
        },
    }
    with open(os.path.join(HERE, "python.json"), "w", encoding="utf-8") as handle:
        json.dump(exchanges, handle, indent=1)
        handle.write("\n")

    user = rsa.generate_private_key(public_exponent=65537, key_size=2048)
    other = rsa.generate_private_key(public_exponent=65537, key_size=2048)
    user_pem = user.public_key().public_bytes(serialization.Encoding.PEM, serialization.PublicFormat.SubjectPublicKeyInfo).decode()
    later, past = 4102444800, 1000000000
    claims = {"sub": "alice", "iat": past, "exp": later, "sid": "0" * 32}
    tokens = {
        "valid": jwt.encode(claims, user, algorithm="RS256"),
        "exp as text": jwt.encode({**claims, "exp": str(later)}, user, algorithm="RS256"),
        "exp as a float": jwt.encode({**claims, "exp": later + 0.5}, user, algorithm="RS256"),
        "expired": jwt.encode({**claims, "exp": past}, user, algorithm="RS256"),
        "no exp": jwt.encode({k: v for k, v in claims.items() if k != "exp"}, user, algorithm="RS256"),
        "exp that is no number": jwt.encode({**claims, "exp": "soon"}, user, algorithm="RS256"),
        "issued later": jwt.encode({**claims, "iat": later}, user, algorithm="RS256"),
        "not before later": jwt.encode({**claims, "nbf": later}, user, algorithm="RS256"),
        "an audience": jwt.encode({**claims, "aud": "x"}, user, algorithm="RS256"),
        "an empty audience": jwt.encode({**claims, "aud": ""}, user, algorithm="RS256"),
        "a subject that is no text": jwt.encode({**claims, "sub": 7}, user, algorithm="RS256"),
        "another key": jwt.encode(claims, other, algorithm="RS256"),
        "another algorithm": jwt.encode(claims, user, algorithm="RS512"),
        "no token": "a.b.c",
        "two segments": "a.b",
        "claims that are no object": "eyJhbGciOiJSUzI1NiJ9.WzFd.AAAA",
        "a header that is no JSON": "bm90.e30.AAAA",
    }
    signer = jwt.PyJWS()
    unencoded = json.dumps(claims, separators=(",", ":")).encode()
    tokens["an unencoded payload"] = signer.encode(unencoded, user, algorithm="RS256", headers={"b64": False, "crit": ["b64"]}, is_payload_detached=False)
    tokens["an unencoded payload not marked critical"] = signer.encode(unencoded, user, algorithm="RS256", headers={"b64": False})
    header = base64.urlsafe_b64encode(json.dumps({"alg": "RS256", "typ": "JWT", "crit": ["exp"]}).encode()).rstrip(b"=").decode()
    tokens["an unknown critical extension"] = header + "." + tokens["valid"].split(".", 1)[1]
    tokens["tampered"] = tokens["valid"][:-6] + ("A" if tokens["valid"][-6] != "A" else "B") + tokens["valid"][-5:]
    with open(os.path.join(HERE, "tokens.json"), "w", encoding="utf-8") as handle:
        pkcs1 = user.public_key().public_bytes(serialization.Encoding.PEM, serialization.PublicFormat.PKCS1).decode()
        cases = {name: [token, outcome(token, user_pem)] for name, token in tokens.items()}
        json.dump({"public_key": user_pem, "public_key_pkcs1": pkcs1, "tokens": cases}, handle, indent=1)
        handle.write("\n")


if __name__ == "__main__":
    main()
