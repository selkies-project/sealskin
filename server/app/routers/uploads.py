"""Chunked uploads, scoped to the uploading user.

Uploads live under `<upload_dir>/<username>/<upload uuid>/` and every
consumer must pass the authenticated username, so one user can never read or
complete another user's upload.
"""

from __future__ import annotations

import asyncio
import base64
import binascii
import json
import logging
import os
import re
import shutil
import tempfile
import threading
import time
import uuid
from typing import Any

from fastapi import APIRouter, Depends, HTTPException
from pydantic import ValidationError

from .. import routing, storage_usage, user_manager
from ..fsutil import place_file, safe_join
from ..models import (
    UploadChunkRequest,
    UploadInitiateRequest,
    UploadInitiateResponse,
    UploadToStorageRequest,
)
from ..security import (
    EncryptedRoute,
    get_decrypted_request_body,
    verify_persistent_storage_enabled,
    verify_token,
)
from ..settings import settings

logger = logging.getLogger(__name__)

# The chunks being written of each upload's directory, by writer: name and size, which its
# declared size counts before they are on disk.
_writing: dict[str, dict[object, tuple[str, int]]] = {}
_writing_lock = threading.Lock()

router = APIRouter(
    prefix="/api/upload",
    dependencies=[Depends(verify_token)],
    route_class=EncryptedRoute,
)

#: The most one chunk may carry; the clients send 1-2 MiB.
MAX_CHUNK_BYTES = 8 * 1024 * 1024
#: Chunk files one upload may hold: the byte bound alone would let one-byte chunks make a file each.
MAX_CHUNKS = 1_000_000
#: Uploads a user may have open at once.
MAX_OPEN_UPLOADS = 16
#: How long an upload may sit unfinished before the next one a user starts clears it.
UPLOAD_TTL_SECONDS = 24 * 3600

_UPLOAD_ID_RE = re.compile(r"^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$")
_USERNAME_RE = re.compile(r"^[a-zA-Z0-9_-]+$")


def validate_upload_id(upload_id: str) -> str:
    """Ensure an upload id is a lower-case UUID.

    Args:
        upload_id: Client-supplied id.

    Returns:
        The id unchanged.

    Raises:
        HTTPException: 400 when the id is malformed.
    """
    if not upload_id or not _UPLOAD_ID_RE.fullmatch(upload_id):
        raise HTTPException(status_code=400, detail="Invalid upload id.")
    return upload_id


def user_upload_root(username: str) -> str:
    """Return the upload directory of a user (created on demand).

    Raises:
        HTTPException: 400 when the username is not filesystem safe.
    """
    if not _USERNAME_RE.fullmatch(username or ""):
        raise HTTPException(status_code=400, detail="Invalid username.")
    try:
        root = safe_join(settings.upload_dir, os.path.basename(username))
    except ValueError as exc:
        raise HTTPException(status_code=400, detail="Invalid username.") from exc
    os.makedirs(root, exist_ok=True, mode=0o700)
    return root


def upload_path(username: str, upload_id: str) -> str:
    """Return the directory of one upload after validating ownership inputs."""
    try:
        return safe_join(user_upload_root(username), os.path.basename(validate_upload_id(upload_id)))
    except ValueError as exc:
        raise HTTPException(status_code=400, detail="Invalid upload id.") from exc


async def reassemble_file(username: str, upload_id: str, total_chunks: int) -> str:
    """Concatenate the chunks of an upload into a temporary file.

    Args:
        username: Owner of the upload.
        upload_id: Upload id.
        total_chunks: Expected number of chunks.

    Returns:
        Path of the reassembled temporary file (caller removes it).

    Raises:
        HTTPException: 404 when the upload is unknown, 400 when a chunk is
            missing, 500 on I/O errors.
    """
    directory = upload_path(username, upload_id)
    if not os.path.isdir(directory):
        raise HTTPException(status_code=404, detail="Upload session not found.")
    for index in range(total_chunks):
        if not os.path.exists(os.path.join(directory, f"chunk_{index}")):
            raise HTTPException(status_code=400, detail=f"Missing chunk {index} for upload.")

    fd, temp_path = tempfile.mkstemp(dir=user_upload_root(username), prefix="reassembled-")
    try:

        def concatenate() -> None:
            with os.fdopen(fd, "wb") as final_file:
                for index in range(total_chunks):
                    with open(os.path.join(directory, f"chunk_{index}"), "rb") as chunk:
                        shutil.copyfileobj(chunk, final_file)

        await asyncio.to_thread(concatenate)
        await asyncio.to_thread(shutil.rmtree, directory, ignore_errors=True)
        return temp_path
    except Exception as exc:  # noqa: BLE001
        if os.path.exists(temp_path):
            os.remove(temp_path)
        await asyncio.to_thread(shutil.rmtree, directory, ignore_errors=True)
        logger.error("Failed to reassemble file for upload %s: %s", upload_id, exc)
        raise HTTPException(status_code=500, detail="Failed to reassemble file.") from exc


def take_reassembled(path: str, limit: int | None = None) -> bytes | None:
    """Read a reassembled upload into memory and remove its file.

    Args:
        path: The file `reassemble_file` returned.
        limit: The most bytes the caller takes, or `None` for any size.

    Returns:
        The file's bytes, or `None` when it is larger than `limit`. The file is gone either way.
    """
    try:
        if limit is not None and os.path.getsize(path) > limit:
            return None
        with open(path, "rb") as handle:
            return handle.read()
    finally:
        if os.path.exists(path):
            os.remove(path)


def _open_uploads(username: str) -> list[str]:
    """The user's unfinished uploads, after clearing those idle past `UPLOAD_TTL_SECONDS`."""
    root = user_upload_root(username)
    if not os.path.isdir(root):
        return []
    kept = []
    for name in os.listdir(root):
        path = os.path.join(root, name)
        if not os.path.isdir(path):
            continue
        if time.time() - os.path.getmtime(path) > UPLOAD_TTL_SECONDS:
            shutil.rmtree(path, ignore_errors=True)
        else:
            kept.append(path)
    return kept


@router.post("/initiate", response_model=UploadInitiateResponse, dependencies=[Depends(routing.storage_room)])
async def upload_initiate(
    decrypted_body: dict[str, Any] = Depends(get_decrypted_request_body),
    user: dict[str, Any] = Depends(verify_token),
) -> dict[str, str]:
    """Start a chunked upload and return its id.

    One that would not fit the user's storage limit, or past `MAX_OPEN_UPLOADS` open, is refused.
    """
    try:
        req = UploadInitiateRequest(**decrypted_body)
    except ValidationError as exc:
        raise HTTPException(status_code=422, detail=f"Invalid request body: {exc}") from exc
    limit = (user.get("effective_settings") or {}).get("storage_limit", -1)
    if req.total_size < 0 or (
        not user.get("is_admin") and limit is not None and limit >= 0 and req.total_size > limit * 1024**3
    ):
        raise HTTPException(status_code=413, detail="The file is larger than this account may store.")
    if len(await asyncio.to_thread(_open_uploads, user["username"])) >= MAX_OPEN_UPLOADS:
        raise HTTPException(status_code=429, detail="Too many uploads in progress; finish or wait for one.")
    upload_id = str(uuid.uuid4())
    directory = upload_path(user["username"], upload_id)
    metadata = {"filename": req.filename, "size": req.total_size, "started": time.time()}

    def open_upload() -> None:
        os.makedirs(directory, exist_ok=True, mode=0o700)
        with open(os.path.join(directory, "metadata.json"), "w", encoding="utf-8") as handle:
            json.dump(metadata, handle)

    await asyncio.to_thread(open_upload)
    return {"upload_id": upload_id}


@router.post("/chunk")
async def upload_chunk(
    decrypted_body: dict[str, Any] = Depends(get_decrypted_request_body),
    user: dict[str, Any] = Depends(verify_token),
) -> dict[str, Any]:
    """Store one chunk of an upload."""
    try:
        req = UploadChunkRequest(**decrypted_body)
    except ValidationError as exc:
        raise HTTPException(status_code=422, detail=f"Invalid request body: {exc}") from exc
    if req.chunk_index < 0:
        raise HTTPException(status_code=400, detail="Invalid chunk index.")
    directory = upload_path(user["username"], req.upload_id)
    if not os.path.isdir(directory):
        raise HTTPException(status_code=404, detail="Upload session not found.")
    if len(req.chunk_data_b64) > 4 * -(-MAX_CHUNK_BYTES // 3):
        raise HTTPException(status_code=413, detail="Chunk too large.")
    try:
        data = base64.b64decode(req.chunk_data_b64)
    except (ValueError, TypeError, binascii.Error) as exc:
        raise HTTPException(status_code=400, detail=f"Invalid Base64 chunk data: {exc}") from exc
    if len(data) > MAX_CHUNK_BYTES:
        raise HTTPException(status_code=413, detail="Chunk too large.")

    def write() -> None:
        # The chunks together may not pass the size the upload declared.
        with open(os.path.join(directory, "metadata.json"), encoding="utf-8") as handle:
            declared = json.load(handle).get("size", 0)
        # Each chunk before this one holds a byte at least: an empty chunk belongs to an empty file
        # alone, as its only chunk, and no index reaches the declared size.
        if (not data and (declared or req.chunk_index)) or req.chunk_index >= max(declared, 1):
            raise HTTPException(status_code=400, detail="Invalid chunk index.")
        name = f"chunk_{req.chunk_index}"
        ticket = object()
        with _writing_lock:
            sizes = {entry.name: entry.stat().st_size for entry in os.scandir(directory) if entry.name.startswith("chunk_")}
            writing = _writing.setdefault(directory, {})
            for other, size in writing.values():
                sizes[other] = max(sizes.get(other, 0), size)
            sizes.pop(name, None)
            if len(sizes) >= MAX_CHUNKS:
                if not writing:
                    del _writing[directory]
                raise HTTPException(status_code=413, detail="The upload has too many chunks.")
            if sum(sizes.values()) + len(data) > declared:
                if not writing:
                    del _writing[directory]
                raise HTTPException(status_code=413, detail="The upload's chunks pass its declared size.")
            writing[ticket] = (name, len(data))
        try:
            with open(os.path.join(directory, name), "wb") as handle:
                handle.write(data)
        finally:
            with _writing_lock:
                del writing[ticket]
                if not writing:
                    _writing.pop(directory, None)

    await asyncio.to_thread(write)
    return {"status": "ok", "chunk_index": req.chunk_index}


@router.post(
    "/to_storage",
    dependencies=[Depends(verify_persistent_storage_enabled), Depends(routing.body_home_node), Depends(routing.storage_room)],
)
async def upload_to_storage(
    decrypted_body: dict[str, Any] = Depends(get_decrypted_request_body),
    user: dict[str, Any] = Depends(verify_persistent_storage_enabled),
) -> dict[str, str]:
    """Finalise an upload into the user's shared files directory."""
    try:
        req = UploadToStorageRequest(**decrypted_body)
    except ValidationError as exc:
        raise HTTPException(status_code=422, detail=f"Invalid request body: {exc}") from exc
    username = user["username"]
    if req.home_name not in user_manager.get_home_dirs(username):
        raise HTTPException(
            status_code=404, detail=f"Home directory '{req.home_name}' not found for user."
        )

    reassembled_path = await reassemble_file(username, req.upload_id, req.total_chunks)
    safe_filename = os.path.basename(req.filename)
    dest_dir = os.path.join(settings.storage_path, username, "_sealskin_shared_files")
    await asyncio.to_thread(os.makedirs, dest_dir, exist_ok=True, mode=0o755)
    if safe_filename in ("", ".", ".."):
        os.remove(reassembled_path)
        raise HTTPException(status_code=400, detail="Invalid file name.")
    size = os.path.getsize(reassembled_path)
    try:
        actual_filename = await asyncio.to_thread(place_file, reassembled_path, dest_dir, dest_dir, safe_filename)
    except Exception as exc:  # noqa: BLE001
        if os.path.exists(reassembled_path):
            os.remove(reassembled_path)
        logger.error("Failed to move reassembled file to storage for user '%s': %s", username, exc)
        raise HTTPException(status_code=500, detail="Could not place file in session storage.") from exc
    storage_usage.stored(dest_dir, size)

    logger.info(
        "User '%s' uploaded file '%s' (as '%s') to shared storage.", username, actual_filename, safe_filename
    )
    return {"status": "success", "message": f"File '{safe_filename}' uploaded successfully."}
