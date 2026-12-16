"""Endpoints the nodes of a cluster call on each other (see `app.cluster`).

They are served on the peer listener alone, and every one but `join`, which
proves a join code instead, takes only a request signed by an approved node.
"""

from __future__ import annotations

import asyncio
import logging
import os
import re
from typing import Any

import yaml
from fastapi import APIRouter, Depends, HTTPException, Request, Response
from pydantic import BaseModel

from .. import cluster, homes, store, user_manager
from ..fsutil import safe_join
from .uploads import upload_path

logger = logging.getLogger(__name__)
router = APIRouter(prefix="/peer", include_in_schema=False)

_NAME = re.compile(r"[a-zA-Z0-9_-]+")
_UPLOAD_FILE = re.compile(r"chunk_\d+|metadata\.json")


class JoinRequest(BaseModel):
    """A node asking to join with the proof of its join code."""

    code_id: str
    record: dict[str, Any]
    proof: str


async def peer(request: Request) -> dict[str, Any]:
    """Dependency: the approved node that signed the request."""
    return (await cluster.verify_request(request))["node"]


async def streaming_peer(request: Request) -> dict[str, Any]:
    """Dependency: the approved node that signed a request whose body it streams."""
    return (await cluster.verify_request(request, body=b""))["node"]


def _names(*values: str) -> None:
    """Refuse path segments that are not plain names."""
    if not all(_NAME.fullmatch(value) for value in values):
        raise HTTPException(status_code=400, detail="Invalid name.")


@router.get("/status")
async def status(_node: dict[str, Any] = Depends(peer)) -> dict[str, Any]:
    """Return this node's load and sessions."""
    return cluster.local_status()


@router.post("/notify", status_code=204)
async def notify(_node: dict[str, Any] = Depends(peer)) -> Response:
    """Look at the shared records now: another node changed them."""
    cluster.store_wake.set()
    return Response(status_code=204)


@router.post("/join")
async def join(req: JoinRequest, request: Request) -> dict[str, Any]:
    """Admit a node that proves a join code an administrator issued."""
    if not cluster.on_peer_listener(request):
        raise HTTPException(status_code=404)
    admitted = cluster.accept_join(req.code_id, req.record, req.proof)
    cluster.apply_registry()
    cluster.store_wake.set()
    return admitted


def _keeper() -> store.FileStore:
    """Return this node's own file store, which it serves to the nodes that joined through it."""
    current = store.get_store()
    if not isinstance(current, store.FileStore):
        raise HTTPException(status_code=409, detail="This node does not keep the shared records.")
    return current


def _shared(key: str) -> str:
    """Refuse a key that names no shared object."""
    try:
        store.path_for(key)
    except ValueError as exc:
        raise HTTPException(status_code=400, detail="Not a shared object.") from exc
    return key


#: What a node's record says of its standing in the cluster, which the node itself never changes.
STANDING = ("roles", "approved", "pool", "joined_at")


def _own_record(keeper: store.FileStore, key: str, content: bytes, node: dict[str, Any]) -> bytes:
    """Return a node's rewrite of its own record with its standing as the record held it.

    A node that only runs sessions was admitted as that: more roles, another
    pool, or an approval are an administrator's to give, or a new join's.

    Raises:
        HTTPException: 400 for a record that does not parse, 403 where the node has no record to keep.
    """
    held = keeper.get(key)
    try:
        written = yaml.safe_load(content)
        kept = yaml.safe_load(held[0]) if held else None
    except yaml.YAMLError as exc:
        raise HTTPException(status_code=400, detail="Not a node record.") from exc
    if not isinstance(written, dict) or not isinstance(kept, dict):
        raise HTTPException(status_code=403, detail="This node may not write that object.")
    if sorted(written.get("roles") or []) != sorted(kept.get("roles") or []):
        logger.warning(
            "Node '%s' asked for the roles %s and keeps %s: a node joins again to change its roles.",
            node["id"], written.get("roles"), kept.get("roles"),
        )  # fmt: skip
    for field in STANDING:
        if field in kept:
            written[field] = kept[field]
        else:
            written.pop(field, None)
    return yaml.safe_dump(written, sort_keys=False).encode()


@router.get("/store/{key:path}")
async def store_get(key: str, request: Request, _node: dict[str, Any] = Depends(peer)) -> Response:
    """Return a shared object, or the entity tags under a prefix when `X-SealSkin-List` names one."""
    keeper = _keeper()
    listing = request.headers.get("x-sealskin-list")
    if listing is not None:
        from fastapi.responses import JSONResponse

        return JSONResponse(keeper.list("" if listing == "*" else listing))
    found = keeper.get(_shared(key))
    if found is None:
        raise HTTPException(status_code=404)
    return Response(content=found[0], headers={"etag": found[1]}, media_type="application/octet-stream")


@router.put("/store/{key:path}")
async def store_put(key: str, request: Request, node: dict[str, Any] = Depends(peer)) -> Response:
    """Write a shared object, on the condition the request names."""
    keeper = _keeper()
    if not cluster.may_write(node, _shared(key)):
        raise HTTPException(status_code=403, detail="This node may not write that object.")
    content = await request.body()
    if key == f"cluster/nodes/{node['id']}.yml" and "frontend" not in (node.get("roles") or []):
        content = _own_record(keeper, key, content, node)
    try:
        tag = keeper.put(
            key,
            content,
            if_match=request.headers.get("if-match"),
            if_absent=request.headers.get("if-none-match") == "*",
        )
    except store.Conflict as exc:
        raise HTTPException(status_code=412) from exc
    cluster.store_wake.set()
    return Response(status_code=200, headers={"etag": tag})


@router.delete("/store/{key:path}", status_code=204)
async def store_delete(key: str, request: Request, node: dict[str, Any] = Depends(peer)) -> Response:
    """Delete a shared object."""
    keeper = _keeper()
    if not cluster.may_write(node, _shared(key)):
        raise HTTPException(status_code=403, detail="This node may not write that object.")
    try:
        keeper.delete(key, if_match=request.headers.get("if-match"))
    except store.Conflict as exc:
        raise HTTPException(status_code=412) from exc
    cluster.store_wake.set()
    return Response(status_code=204)


def _home_sender(node: dict[str, Any], username: str, home_name: str) -> None:
    """Refuse a home directory move from any node but the one the records name as holding it.

    Every approved node signs peer requests, so the signature alone would let any of them place
    a copy of another user's home here or remove one: the move's source is the only node that may.
    """
    if cluster.node_of_home(username, home_name) != node.get("id"):
        raise HTTPException(status_code=403, detail="This node does not hold that home directory.")


@router.put("/upload/{username}/{upload_id}/{name}", status_code=204)
async def take_upload_chunk(
    username: str, upload_id: str, name: str, request: Request, node: dict[str, Any] = Depends(peer)
) -> Response:
    """Take one file of an upload a frontend received for a request it forwards here."""
    _names(username)
    if "frontend" not in (node.get("roles") or []):
        raise HTTPException(status_code=403, detail="This node may not hand uploads over.")
    if not _UPLOAD_FILE.fullmatch(name):
        raise HTTPException(status_code=400, detail="Not a file of an upload.")
    directory = upload_path(username, upload_id)
    data = await request.body()

    def keep() -> None:
        os.makedirs(directory, exist_ok=True, mode=0o700)
        with open(safe_join(directory, os.path.basename(name)), "wb") as handle:
            handle.write(data)

    await asyncio.to_thread(keep)
    return Response(status_code=204)


@router.put("/homes/{username}/{home_name}")
async def take_home(
    username: str, home_name: str, request: Request, node: dict[str, Any] = Depends(streaming_peer)
) -> dict[str, str]:
    """Unpack a home directory another node moves here: only the node the records say holds it moves it."""
    _names(username, home_name)
    _home_sender(node, username, home_name)
    await homes.receive(username, home_name, request.stream())
    return {"status": "success"}


@router.delete("/users/{username}", status_code=204)
async def drop_user(username: str, node: dict[str, Any] = Depends(peer)) -> Response:
    """Remove what this node holds of a user a frontend deleted."""
    _names(username)
    if "frontend" not in (node.get("roles") or []):
        raise HTTPException(status_code=403, detail="This node may not delete users.")
    user_manager.delete_storage(username)
    return Response(status_code=204)


@router.delete("/homes/{username}/{home_name}", status_code=204)
async def drop_home(username: str, home_name: str, node: dict[str, Any] = Depends(peer)) -> Response:
    """Remove a home directory received in a move that failed afterwards, at the word of the node that sent it."""
    _names(username, home_name)
    _home_sender(node, username, home_name)
    if cluster.node_of_home(username, home_name) == cluster.NODE_ID:
        raise HTTPException(status_code=409, detail="That home directory lives here.")
    homes.discard(username, home_name)
    return Response(status_code=204)
