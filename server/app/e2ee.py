"""The E2EE handshake's key agreement: RSA alone, and RSA with ML-KEM-768.

A key-file client authenticates the server by an RSA-PSS signature over a nonce
of the server's, then sends a secret only the server can read, from which the
session's AES-256-GCM key comes. The server answers two versions of that.

**Version 1** is the first: the client wraps a random AES-256 key with RSA-OAEP
(SHA-256) under the server's key, and that key is the session's. Clients that
know nothing newer keep using it, unchanged.

**Version 2** adds ML-KEM-768 (FIPS 203) beside RSA, so a recording of the
session stays sealed unless both are broken, a quantum computer's break of RSA
included. The client opens with its own 32 random bytes and the key
encapsulation mechanisms it can use. The server answers with a nonce that binds
them (`nonce`): the mark `MARK`, the client's random, the server's, a handshake
id, the mechanisms the client offered and the one the server took, and the
SHA-256 of an ML-KEM-768 key made for this handshake alone; it signs the nonce
and sends the key beside it. The client checks the signature, that its random
and offer came back, and the key's hash; it wraps 32 random bytes with RSA-OAEP
and, with ML-KEM-768 taken, encapsulates a second secret to the key. Both ends
then derive the session key with HKDF-SHA256 (RFC 5869), the two-step key
derivation of NIST SP 800-56C, over the two secrets, the ML-KEM one first as
in TLS's X25519MLKEM768, salted with the SHA-256 of a transcript of the
nonce, the server's RSA key, the ML-KEM key and both ciphertexts
(`transcript`), so the key depends on every part of the exchange. The server
returns an HMAC of the transcript under a second derived key, which the
client checks before it uses the session. A client without ML-KEM takes
version 2 over the RSA secret alone, which still binds the exchange to its
nonce.

Every nonce the server signs carries the mark, a version 1 client's included,
which verifies the signature over whatever bytes it is given. A version 2
client that meets a nonce without the mark is talking to a server before
version 2, or to someone replaying one of its old signatures; it falls back to
version 1 only for a server it has never completed version 2 with and whose key
file does not ask for version 2. A handshake's ML-KEM key lives in memory for
`PENDING_SECONDS` at most, is used once, and the server holds `MAX_PENDING`
waiting handshakes at most.
"""

from __future__ import annotations

import base64
import hashlib
import hmac
import os
import time
from collections.abc import Iterable

from cryptography.hazmat.primitives import hashes, serialization
from cryptography.hazmat.primitives.asymmetric import mlkem, padding
from cryptography.hazmat.primitives.kdf.hkdf import HKDF

from .state import PendingHandshake, state

#: The handshake version a key file asks of its client, as its `e2ee`: a client that imports the
#: file takes no version 1 answer from the server.
VERSION = 2
#: Opens every nonce the server signs.
MARK = b"SealSkin E2EE v2"
#: The key encapsulation mechanisms a client may offer, each with the bit it sets in the nonce's
#: `offered` byte and the value of its `selected` byte.
KEMS = {"ML-KEM-768": 1}
#: Bytes of the client's random, of the server's, and of a handshake id.
RANDOM_BYTES = 32
HANDSHAKE_ID_BYTES = 16
#: Bytes of an RSA-wrapped secret once unwrapped, and of an ML-KEM-768 ciphertext.
SECRET_BYTES = 32
ML_KEM_768_CIPHERTEXT_BYTES = 1088
#: Seconds a version 2 handshake may take between its two calls.
PENDING_SECONDS = 60
#: The most version 2 handshakes waiting for their exchange at once. The initiate answers anyone,
#: so past this the oldest are dropped and their clients hand-shake again.
MAX_PENDING = 4096
#: HKDF's `info` for the session key and for the key of the server's confirmation.
SESSION_KEY_INFO = b"SealSkin E2EE v2 session key"
CONFIRM_KEY_INFO = b"SealSkin E2EE v2 key confirmation"


class Refused(Exception):
    """A version 2 exchange the server does not complete, with why for the log."""


def _b64(data: bytes) -> str:
    return base64.b64encode(data).decode("ascii")


def _sign(data: bytes) -> bytes:
    return state.server_private_key.sign(
        data,
        padding.PSS(mgf=padding.MGF1(hashes.SHA256()), salt_length=32),
        hashes.SHA256(),
    )


def _server_key() -> bytes:
    """Return the server's public key as the DER SubjectPublicKeyInfo its PEM carries."""
    return state.server_private_key.public_key().public_bytes(
        serialization.Encoding.DER, serialization.PublicFormat.SubjectPublicKeyInfo
    )


def nonce(client_random: bytes, server_random: bytes, handshake_id: bytes, offered: int, selected: int, kem_key: bytes) -> bytes:
    """Return the nonce the server signs.

    Args:
        client_random: The client's 32 random bytes, zeros for a version 1 client.
        server_random: The server's 32 random bytes.
        handshake_id: The handshake's 16-byte id.
        offered: The bits of the mechanisms the client offered (`KEMS`).
        selected: The mechanism the server took, 0 for none.
        kem_key: The ML-KEM-768 public key, empty for none.

    Returns:
        `MARK`, the two randoms, the id, `offered` and `selected` as a byte each, and the SHA-256
        of `kem_key` (zeros for none): 130 bytes.
    """
    digest = hashlib.sha256(kem_key).digest() if kem_key else bytes(32)
    return MARK + client_random + server_random + handshake_id + bytes([offered, selected]) + digest


def transcript(signed: bytes, server_key: bytes, kem_key: bytes, kem_ciphertext: bytes, wrapped: bytes) -> bytes:
    """Return the handshake's transcript: each part after its length as 4 big-endian bytes.

    Args:
        signed: The nonce the server signed.
        server_key: The server's RSA public key, DER SubjectPublicKeyInfo.
        kem_key: The ML-KEM-768 public key, empty for none.
        kem_ciphertext: The client's ML-KEM-768 ciphertext, empty for none.
        wrapped: The client's RSA-OAEP ciphertext.
    """
    return b"".join(len(part).to_bytes(4, "big") + part for part in (signed, server_key, kem_key, kem_ciphertext, wrapped))


def derive(secret: bytes, record: bytes) -> tuple[bytes, bytes]:
    """Return the session key and the server's confirmation of it.

    Args:
        secret: The hybrid shared secret, the ML-KEM secret and then the RSA one, or the RSA one alone.
        record: The handshake's transcript.

    Returns:
        `(key, confirmation)`: HKDF-SHA256 of `secret` with the transcript's SHA-256 as its salt and
        `SESSION_KEY_INFO`, and the HMAC-SHA256 of that SHA-256 under the key HKDF gives with
        `CONFIRM_KEY_INFO`.
    """
    salt = hashlib.sha256(record).digest()
    key = HKDF(algorithm=hashes.SHA256(), length=32, salt=salt, info=SESSION_KEY_INFO).derive(secret)
    confirm_key = HKDF(algorithm=hashes.SHA256(), length=32, salt=salt, info=CONFIRM_KEY_INFO).derive(secret)
    return key, hmac.new(confirm_key, salt, hashlib.sha256).digest()


def _prune() -> None:
    """Drop the waiting handshakes past `PENDING_SECONDS`, and the oldest past `MAX_PENDING`."""
    cutoff = time.monotonic() - PENDING_SECONDS
    pending = state.pending_handshakes
    for handshake_id in list(pending):
        if pending[handshake_id].created >= cutoff and len(pending) < MAX_PENDING:
            break
        del pending[handshake_id]


def begin(client_random: bytes | None = None, offer: Iterable[str] = ()) -> dict[str, str]:
    """Answer an initiate with a signed nonce, and a version 2 client also with its handshake.

    Args:
        client_random: A version 2 client's 32 random bytes; `None` for a version 1 client.
        offer: The mechanisms a version 2 client can use; names not in `KEMS` are passed over.

    Returns:
        `nonce` and `signature`, base64; for a version 2 client also `handshake_id`, and with
        ML-KEM-768 taken `kem_public_key`, the raw key.
    """
    offered = 0
    for name in offer:
        offered |= KEMS.get(name, 0)
    selected = KEMS["ML-KEM-768"] if client_random is not None and offered & KEMS["ML-KEM-768"] else 0
    kem = mlkem.MLKEM768PrivateKey.generate() if selected else None
    kem_key = kem.public_key().public_bytes_raw() if kem else b""
    handshake_id = os.urandom(HANDSHAKE_ID_BYTES)
    signed = nonce(client_random or bytes(RANDOM_BYTES), os.urandom(RANDOM_BYTES), handshake_id, offered, selected, kem_key)
    answer = {"nonce": _b64(signed), "signature": _b64(_sign(signed))}
    if client_random is not None:
        _prune()
        state.pending_handshakes[_b64(handshake_id)] = PendingHandshake(
            nonce=signed, kem_seed=kem.private_bytes_raw() if kem else b""
        )
        answer["handshake_id"] = _b64(handshake_id)
        if kem_key:
            answer["kem_public_key"] = _b64(kem_key)
    return answer


def complete(handshake_id: str, wrapped: bytes, kem_ciphertext: bytes | None) -> tuple[bytes, bytes]:
    """Finish a version 2 handshake, once.

    Args:
        handshake_id: The id `begin` gave, base64.
        wrapped: The client's RSA-OAEP ciphertext of its 32-byte secret.
        kem_ciphertext: The client's ML-KEM-768 ciphertext, which the handshake has exactly when
            the server took ML-KEM-768.

    Returns:
        `(key, confirmation)`, as `derive` returns them.

    Raises:
        Refused: For a handshake unknown, used, or past `PENDING_SECONDS`, a ciphertext the
            handshake does not have or has not, or one that does not open.
    """
    pending = state.pending_handshakes.pop(handshake_id, None)
    if pending is None or time.monotonic() - pending.created > PENDING_SECONDS:
        raise Refused("unknown, used, or expired handshake")
    if bool(pending.kem_seed) != (kem_ciphertext is not None):
        raise Refused("an ML-KEM ciphertext the handshake does not call for, or none where it does")
    try:
        secret = state.server_private_key.decrypt(
            wrapped, padding.OAEP(mgf=padding.MGF1(algorithm=hashes.SHA256()), algorithm=hashes.SHA256(), label=None)
        )
    except ValueError as exc:
        raise Refused("the wrapped secret does not open") from exc
    if len(secret) != SECRET_BYTES:
        raise Refused("the wrapped secret is not 32 bytes")
    kem_key = b""
    shared = b""
    if pending.kem_seed:
        if len(kem_ciphertext or b"") != ML_KEM_768_CIPHERTEXT_BYTES:
            raise Refused("the ML-KEM ciphertext is not 1088 bytes")
        kem = mlkem.MLKEM768PrivateKey.from_seed_bytes(pending.kem_seed)
        kem_key = kem.public_key().public_bytes_raw()
        shared = kem.decapsulate(kem_ciphertext or b"")
    record = transcript(pending.nonce, _server_key(), kem_key, kem_ciphertext or b"", wrapped)
    return derive(shared + secret, record)
