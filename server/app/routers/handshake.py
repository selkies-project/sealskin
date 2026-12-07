"""E2EE handshake endpoints, the routes a client reaches before it has a session key.

Both versions of the key agreement (`app.e2ee`) go through the same two routes: a version 1
client sends the initiate no body and the exchange its wrapped AES key alone; a version 2 client
opens the initiate with its random and the mechanisms it offers, and names its handshake in the
exchange, whose answer carries the server's confirmation of the derived key.
"""

from __future__ import annotations

import base64
import binascii
import json
import logging

from fastapi import APIRouter, HTTPException, Request
from pydantic import ValidationError

from .. import e2ee
from ..models import (
    HandshakeExchangeRequest,
    HandshakeExchangeResponse,
    HandshakeInitiateRequest,
    HandshakeInitiateResponse,
)
from ..security import register_crypto_session, unwrap_session_key

logger = logging.getLogger(__name__)
router = APIRouter()

#: The most a handshake body may hold: a wrapped key and an ML-KEM ciphertext are a few
#: kilobytes, and the routes answer anyone, so nothing larger is read off the connection.
HANDSHAKE_BODY_MAX = 16 * 1024


async def _bounded_body(request: Request) -> bytes:
    """The request's body, refused with 413 past `HANDSHAKE_BODY_MAX` before more is read."""
    declared = request.headers.get("content-length", "")
    if declared.isdigit() and int(declared) > HANDSHAKE_BODY_MAX:
        raise HTTPException(status_code=413, detail="Handshake body too large.")
    body = bytearray()
    async for chunk in request.stream():
        body += chunk
        if len(body) > HANDSHAKE_BODY_MAX:
            raise HTTPException(status_code=413, detail="Handshake body too large.")
    return bytes(body)


def _bytes(value: str, size: int | None = None) -> bytes:
    """Decode a base64 field, of `size` bytes when given.

    Raises:
        HTTPException: 422 for a value that is not that.
    """
    try:
        decoded = base64.b64decode(value, validate=True)
    except (binascii.Error, ValueError) as exc:
        raise HTTPException(status_code=422, detail="Invalid handshake body.") from exc
    if size is not None and len(decoded) != size:
        raise HTTPException(status_code=422, detail="Invalid handshake body.")
    return decoded


@router.post("/api/handshake/initiate", response_model=HandshakeInitiateResponse, response_model_exclude_none=True)
async def handshake_initiate(raw: Request) -> dict[str, str]:
    """Return a signed nonce so the client can authenticate the server; a version 2 client's also opens its handshake."""
    body = await _bounded_body(raw)
    if not body.strip():
        return e2ee.begin()
    try:
        opening = HandshakeInitiateRequest.model_validate(json.loads(body))
    except (ValueError, ValidationError) as exc:
        raise HTTPException(status_code=422, detail="Invalid handshake body.") from exc
    if opening.client_random is None:
        return e2ee.begin()
    return e2ee.begin(_bytes(opening.client_random, e2ee.RANDOM_BYTES), opening.kem)


@router.post("/api/handshake/exchange", response_model=HandshakeExchangeResponse, response_model_exclude_none=True)
async def handshake_exchange(raw: Request) -> dict[str, str]:
    """Accept the client's wrapped secret and open an E2EE session."""
    try:
        request = HandshakeExchangeRequest.model_validate(json.loads(await _bounded_body(raw)))
    except (ValueError, ValidationError) as exc:
        raise HTTPException(status_code=422, detail="Invalid handshake body.") from exc
    if request.handshake_id is not None:
        wrapped = _bytes(request.encrypted_session_key)
        kem_ciphertext = None if request.kem_ciphertext is None else _bytes(request.kem_ciphertext)
        try:
            key, confirmation = e2ee.complete(request.handshake_id, wrapped, kem_ciphertext)
        except e2ee.Refused as exc:
            logger.warning("Refused an E2EE handshake: %s", exc)
            raise HTTPException(status_code=400, detail="The handshake was refused; start it again.") from exc
        session_id = register_crypto_session(key)
        agreed = "ML-KEM-768 and RSA" if kem_ciphertext is not None else "RSA alone"
        logger.info("E2EE handshake (version 2, %s) successful. New crypto session: %s...", agreed, session_id[:8])
        return {"session_id": session_id, "confirm": base64.b64encode(confirmation).decode("ascii")}
    try:
        aes_key = unwrap_session_key(request.encrypted_session_key)
    except Exception as exc:  # noqa: BLE001
        logger.error("Failed to decrypt session key during handshake: %s", exc)
        raise HTTPException(status_code=400, detail="Failed to decrypt session key") from exc
    session_id = register_crypto_session(aes_key)
    logger.info("E2EE handshake successful. New crypto session: %s...", session_id[:8])
    return {"session_id": session_id}
