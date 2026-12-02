"""Session management for users plus the session proxy entry point."""

from __future__ import annotations

import asyncio
import logging
import os
import uuid
from typing import Any
from urllib.parse import urlencode

from fastapi import APIRouter, Depends, HTTPException, Request, Response
from fastapi.responses import JSONResponse, RedirectResponse
from pydantic import ValidationError

from .. import audit, cluster, config_store, logos, routing, screenshots, storage_usage
from ..fsutil import place_file, resolve_within, safe_join
from ..launch import ephemeral_base, stop_session
from ..models import ActiveSessionInfo, OpenUrlRequest, SendFileToSessionRequest
from ..providers import get_provider
from ..security import (
    OWN_ORIGIN_NEEDED,
    WEB_CLIENT_NEEDED,
    EncryptedRoute,
    canonical_uuid,
    get_decrypted_request_body,
    on_session_origin,
    token_matches,
    verify_token,
)
from ..settings import settings
from ..state import state
from . import entry
from .uploads import reassemble_file

logger = logging.getLogger(__name__)

router = APIRouter(
    prefix="/api/sessions",
    dependencies=[Depends(verify_token)],
    route_class=EncryptedRoute,
)
proxy_router = APIRouter()


def _home_of(data: dict[str, Any]) -> str:
    """Return the name of the persistent home directory a session mounts, or nothing for a cleanroom."""
    path = data.get("host_mount_path") or ""
    return "" if not path or path.startswith(ephemeral_base() + os.sep) else os.path.basename(path)


def session_info(session_id: str, data: dict[str, Any], for_owner: bool = True) -> ActiveSessionInfo:
    """Build the session summary returned to clients.

    Args:
        session_id: Session id.
        data: Session record.
        for_owner: Use the collaboration controller URL for room sessions.

    Returns:
        The `ActiveSessionInfo`.
    """
    if for_owner and data.get("is_collaboration"):
        url = f"/room/{session_id}?token={data['controller_token']}"
    else:
        url = f"/{session_id}/?access_token={data['access_token']}"
    return ActiveSessionInfo(
        session_id=session_id,
        app_id=data["provider_app_id"],
        app_name=data["app_name"],
        app_logo=logos.local(data["app_logo"]),
        created_at=data["created_at"],
        session_url=url,
        launch_context=data.get("launch_context"),
        is_collaboration=data.get("is_collaboration", False),
        own_origin=bool(data.get("own_origin")),
        node=cluster.node_name(),
        home=_home_of(data),
        gpu=bool(data.get("gpu_config")),
        # The device the session got, which `auto` and `auto:<kind>` leave to the node.
        gpu_device=str((data.get("gpu_config") or {}).get("device") or data.get("selected_gpu") or ""),
        vpn=str((data.get("vpn") or {}).get("name") or ""),
        language=str(data.get("language") or ""),
        wayland_mode=bool(data.get("wayland_mode", True)),
    )


@router.get("", response_model=list[ActiveSessionInfo])
async def get_my_sessions(
    request: Request, user: dict[str, Any] = Depends(verify_token)
) -> list[ActiveSessionInfo]:
    """List the calling user's sessions on every node, newest first."""
    sessions = [
        session_info(sid, data)
        for sid, data in state.sessions.items()
        if data.get("username") == user["username"] and not data.get("lab")
    ]
    for answer in await routing.gather(request, user):
        sessions.extend(ActiveSessionInfo(**item) for item in answer)
    return sorted(sessions, key=lambda s: s.created_at, reverse=True)


@router.delete("/{session_id}", status_code=204, dependencies=[Depends(routing.session_node)])
async def stop_my_session(session_id: str, user: dict[str, Any] = Depends(verify_token)) -> Response:
    """Stop one of the calling user's sessions."""
    data = state.sessions.get(session_id)
    if not data or data.get("username") != user["username"]:
        raise HTTPException(status_code=404, detail="Session not found or permission denied.")
    await stop_session(session_id)
    return Response(status_code=204)


@router.get("/{session_id}/screenshot", dependencies=[Depends(routing.session_node)])
async def session_screenshot(
    session_id: str, fresh: bool = False, user: dict[str, Any] = Depends(verify_token)
) -> dict[str, Any]:
    """A thumbnail of one of the calling user's sessions, as `screenshots.thumbnail` makes it; `fresh` takes a new one."""
    data = state.sessions.get(session_id)
    if not data or data.get("username") != user["username"]:
        raise HTTPException(status_code=404, detail="Session not found or permission denied.")
    return await screenshots.thumbnail(session_id, data, fresh=fresh)


@router.post("/{session_id}/open_url", dependencies=[Depends(routing.session_node)])
async def open_url_in_session(
    session_id: str,
    decrypted_body: dict[str, Any] = Depends(get_decrypted_request_body),
    user: dict[str, Any] = Depends(verify_token),
) -> dict[str, str]:
    """Hand one of the caller's running sessions an address, which its application opens beside what it has open.

    Answers 409 where the session's application takes no addresses or none is running in it to take one, so the
    caller can launch a session for the address instead.
    """
    try:
        req = OpenUrlRequest(**decrypted_body)
    except ValidationError as exc:
        raise HTTPException(status_code=422, detail="The address is not one a session opens.") from exc
    data = state.sessions.get(session_id)
    if not data or data.get("username") != user["username"]:
        raise HTTPException(status_code=404, detail="Session not found or permission denied.")
    app = state.installed_apps.get(data.get("provider_app_id") or "")
    if not app or not app.provider_config.url_support or not data.get("instance_id"):
        raise HTTPException(status_code=409, detail="The session's application opens no addresses.")
    if not await get_provider().open_url(data["instance_id"], req.url):
        raise HTTPException(status_code=409, detail="Nothing in the session took the address.")
    data["launch_context"] = {"type": "url", "value": req.url}
    audit.record("open_url", user["username"], session=session_id, app=data.get("app_name"))
    return {"status": "opened"}


@router.post("/{session_id}/send_file", dependencies=[Depends(routing.session_node)])
async def send_file_to_session(
    session_id: str,
    decrypted_body: dict[str, Any] = Depends(get_decrypted_request_body),
    user: dict[str, Any] = Depends(verify_token),
) -> dict[str, str]:
    """Place an uploaded file into a running session's files directory."""
    try:
        req = SendFileToSessionRequest(**decrypted_body)
    except ValidationError as exc:
        raise HTTPException(status_code=422, detail=f"Invalid request body: {exc}") from exc

    data = state.sessions.get(session_id)
    if not data or data.get("username") != user["username"]:
        raise HTTPException(status_code=404, detail="Session not found or permission denied.")
    host_mount_path = data.get("host_mount_path")
    if not host_mount_path:
        raise HTTPException(
            status_code=400, detail="Cannot send files to this session as it has no mounted storage."
        )

    reassembled_path = await reassemble_file(user["username"], req.upload_id, req.total_chunks)
    safe_filename = os.path.basename(req.filename)
    # A room's shared files stay where its first app put them, whichever home is current.
    shared_files_path = data.get("shared_files_path")
    is_persistent = not (shared_files_path or host_mount_path).startswith(ephemeral_base() + os.sep)
    try:
        if is_persistent:
            dest_dir = safe_join(settings.storage_path, user["username"], "_sealskin_shared_files")
        else:
            dest_dir = resolve_within(
                ephemeral_base(),
                data.get("shared_files_path") or os.path.join(host_mount_path, "Desktop", "files"),
            )
    except ValueError as exc:
        os.remove(reassembled_path)
        raise HTTPException(status_code=400, detail="Session storage path is invalid.") from exc
    os.makedirs(dest_dir, exist_ok=True, mode=0o755)

    if safe_filename in ("", ".", ".."):
        os.remove(reassembled_path)
        raise HTTPException(status_code=400, detail="Invalid file name.")
    size = os.path.getsize(reassembled_path)
    try:
        actual_filename = await asyncio.to_thread(place_file, reassembled_path, dest_dir, dest_dir, safe_filename)
    except Exception as exc:  # noqa: BLE001
        if os.path.exists(reassembled_path):
            os.remove(reassembled_path)
        logger.error("[%s] Failed to move reassembled file to session storage: %s", session_id, exc)
        raise HTTPException(status_code=500, detail="Could not place file in session storage.") from exc
    storage_usage.stored(dest_dir, size)

    logger.info(
        "[%s] User '%s' wrote file '%s' (as '%s') to session.",
        session_id,
        user["username"],
        actual_filename,
        safe_filename,
    )
    return {"status": "success", "message": f"File '{safe_filename}' sent to session."}


def _session_of_request(session_id: uuid.UUID, request: Request) -> tuple[str, dict[str, Any]]:
    """Return a running session the request's cookie or token lets its page in to.

    Raises:
        HTTPException: 404 for an unknown session, 403 for a request without its cookie.
    """
    session_id_str = canonical_uuid(session_id)
    data = state.sessions.get(session_id_str)
    if not data:
        raise HTTPException(status_code=404, detail="Session not found.")
    token = request.cookies.get(f"{settings.session_cookie_name}_{session_id_str}")
    collab = request.cookies.get(f"collab_token_{session_id_str}")
    if not token_matches(token, data.get("access_token")) and not _known_collab_token(data, collab):
        raise HTTPException(status_code=403, detail="Forbidden: Invalid session or token.")
    return session_id_str, data


@proxy_router.get("/{session_id:uuid}/manifest.json", include_in_schema=False)
async def session_manifest(session_id: uuid.UUID, request: Request) -> JSONResponse:
    """Describe a running session's application for installing it, as its own address does.

    The page of a session served by this node asks for its manifest here, so
    installing from inside a desktop installs the application's address with
    the options the session runs with (see `entry.app_manifest`).
    """
    session_id_str, data = _session_of_request(session_id, request)
    app = state.installed_apps.get(data.get("provider_app_id", ""))
    if not app:
        raise HTTPException(status_code=404, detail="Application not found.")
    options = {
        "home": data.get("home_name") or "",
        "gpu": data.get("selected_gpu") or "",
        "room": "1" if data.get("is_collaboration") else "",
        "lang": data.get("language") or "",
        "wayland": "" if data.get("wayland_mode", True) else "0",
    }
    return JSONResponse(
        entry.manifest_for(app, options, icon=f"/{session_id_str}/icon.png"),
        media_type="application/manifest+json",
        headers={"Cache-Control": "no-cache"},
    )


@proxy_router.get("/{session_id:uuid}/icon.png", include_in_schema=False)
@proxy_router.get("/{session_id:uuid}/icon-512.png", include_in_schema=False)
@proxy_router.get("/{session_id:uuid}/favicon.ico", include_in_schema=False)
async def session_icon(session_id: uuid.UUID, request: Request) -> Response:
    """Answer a session page's icon with its application's."""
    _session_id_str, data = _session_of_request(session_id, request)
    app = state.installed_apps.get(data.get("provider_app_id", ""))
    if not app:
        raise HTTPException(status_code=404, detail="Application not found.")
    return entry.icon_response(app)


def _known_collab_token(data: dict[str, Any], token: str | None) -> str | None:
    """Return the stored copy of a collaboration token, or `None` if unknown.

    Args:
        data: Session record.
        token: Token supplied by the client.

    Returns:
        The controller or viewer token as held in the session record.
    """
    if not token:
        return None
    candidates = [data.get("controller_token")] + [
        viewer.get("token") for viewer in data.get("viewers", [])
    ]
    for candidate in candidates:
        if token_matches(token, candidate):
            return candidate
    return None


@proxy_router.get("/{session_id:uuid}/")
async def initial_session_auth(session_id: uuid.UUID, request: Request) -> Response:
    """Exchange the one-time access token for the session cookie and redirect.

    The first exchange settles the origin the session is served from (see
    `on_session_origin`); a collaboration session of a key-file client stays
    on the shared origin, where its room frames it. With `session_isolation`
    a session of a web sign-in, room or not, is served on its own origin
    alone; without, on the shared origin, by this node's copy of its web
    client, and never by its container.
    """
    session_id_str = canonical_uuid(session_id)
    token = request.query_params.get("access_token")
    data = state.sessions.get(session_id_str)
    if not data or not token_matches(token, data.get("access_token")):
        raise HTTPException(status_code=403, detail="Forbidden: Invalid session or token.")
    token = data["access_token"]
    own_origin = on_session_origin(request, session_id_str)
    if data.get("native") and not own_origin:
        if settings.session_isolation:
            raise HTTPException(status_code=403, detail=OWN_ORIGIN_NEEDED)
        if not data.get("web_root"):
            raise HTTPException(status_code=403, detail=WEB_CLIENT_NEEDED)
    if "own_origin" not in data and not (own_origin and data.get("is_collaboration")):
        data["own_origin"] = own_origin
        await config_store.save_sessions()
    if bool(data.get("own_origin")) != own_origin:
        raise HTTPException(status_code=403, detail="Forbidden: the session is served from another origin.")

    # The session's own page, with what its query carried but the token it was just exchanged for.
    kept = urlencode([(k, v) for k, v in request.query_params.multi_items() if k != "access_token"])
    response = RedirectResponse(url=f"/{session_id_str}/" + (f"?{kept}" if kept else ""), status_code=303)
    is_embedded = request.query_params.get("embedded") == "true"
    samesite_policy = "none" if is_embedded else "lax"
    logger.info(
        "[%s] Initial auth successful on the %s origin. Setting session cookie (SameSite=%s) and redirecting.",
        session_id_str,
        "session's own" if own_origin else "shared",
        samesite_policy,
    )
    response.set_cookie(
        key=f"{settings.session_cookie_name}_{session_id_str}",
        value=token,
        httponly=True,
        secure=True,
        samesite=samesite_policy,
        path=f"/{session_id_str}",
    )
    collab_token = _known_collab_token(data, request.query_params.get("token"))
    if collab_token and data.get("is_collaboration"):
        response.set_cookie(
            key=f"collab_token_{session_id_str}",
            value=collab_token,
            path=f"/{session_id_str}",
            httponly=True,
            secure=True,
            samesite="none",
        )
    return response
