"""Collaboration rooms: the room page, its WebSocket, and token fan-out.

A collaboration session is a normal session whose container also runs a
control plane that accepts a table of tokens (controller, viewers, gamepad
slots, mouse/keyboard owner). This module serves the room page, relays chat
and control messages between participants over a WebSocket, and pushes token
changes down to every container of the session.

A room runs under the rules its session record keeps (`collaboration_profiles`):
a feature a rule turns off is left out of the page and refused here, whatever
a participant sends.
"""

from __future__ import annotations

import asyncio
import base64
import hmac
import html
import json
import logging
import os
import posixpath
import re
import secrets
import time
from typing import Any
from urllib.parse import urlencode
from uuid import UUID

import httpx
from fastapi import APIRouter, HTTPException, Query, Request
from fastapi.responses import HTMLResponse, RedirectResponse, Response
from starlette.websockets import WebSocket, WebSocketDisconnect, WebSocketState

from . import app_icons, collaboration_profiles, config_store, launch
from .providers.base_provider import host_port
from .routers.applications import user_can_access
from .security import OWN_ORIGIN_NEEDED, canonical_uuid, on_session_origin, token_matches
from .settings import settings
from .state import state

logger = logging.getLogger(__name__)
router = APIRouter()

#: Live WebSocket connections keyed by session id.
ROOM_CONNECTIONS: dict[str, dict[str, Any]] = {}
#: Per room, the key a viewer's view of the other participants' tokens is drawn with.
ROOM_ALIAS_KEYS: dict[str, bytes] = {}
#: Control-plane URL that last accepted a token push, keyed by container IP.
TOKEN_ENDPOINT_CACHE: dict[str, str] = {}
#: The type byte of a room media packet (after the sender's public id), by what it carries.
VIDEO_PACKETS = frozenset({0x01, 0x03})
AUDIO_PACKETS = frozenset({0x02, 0x04})
#: The actions each feature of a room's rules gates.
GATED_ACTIONS = {
    "send_chat_message": "chat",
    "video_state": "webcams",
    "audio_state": "microphones",
    "set_designated_speaker": "microphones",
    "get_apps": "app_switcher",
    "stop_app": "app_switcher",
    "restart_app": "app_switcher",
    "swap_app": "app_switcher",
    "assign_slot": "gamepads",
    "release_slot": "gamepads",
    "assign_mk": "input_handoff",
}


def _read_text(path: str) -> str:
    """Return the text of a UTF-8 file."""
    with open(path, encoding="utf-8") as handle:
        return handle.read()


def _room_full(session_id: str, rules: dict[str, Any], token: str | None = None) -> bool:
    """Whether the room has as many viewers connected as its rules allow, not counting `token`."""
    limit = rules.get("max_viewers", -1)
    if limit < 0:
        return False
    connected = (ROOM_CONNECTIONS.get(session_id) or {}).get("viewers", {})
    return sum(1 for other in connected if other != token) >= limit


async def _admit(session_id: str, session_data: dict[str, Any], viewer: dict[str, Any], admitted: bool) -> None:
    """Give a viewer of a room with a limit of people the session's stream, or take it back."""
    if viewer.get("admitted", True) == admitted:
        return
    viewer["admitted"] = admitted
    state.sessions[session_id] = session_data
    await config_store.save_sessions()
    await broadcast_token_state(session_id, session_data)


def _action_allowed(rules: dict[str, Any], action: Any) -> bool:
    """Whether a room's rules let a participant's message `action` through."""
    feature = GATED_ACTIONS.get(action)
    if feature and not rules.get(feature, True):
        return False
    if action in ("client_resolution", "request_resolutions"):
        return rules.get("resolution") != "controller"
    return True


def _alias(session_id: str, token: str) -> str:
    """Another participant's token as a viewer is told it.

    Stable for the room, so the room page keys that participant's streams and slots by it,
    and no use for joining.
    """
    key = ROOM_ALIAS_KEYS.setdefault(session_id, secrets.token_bytes(16))
    return "p-" + hmac.new(key, token.encode(), "sha256").hexdigest()[:16]


def _as_viewer_sees(session_id: str, payload: dict[str, Any], own: str) -> dict[str, Any]:
    """`payload` as viewer `own` receives it.

    A room token, the controller's above all, lets whoever holds it take that participant's
    part, so only `own` stays itself.
    """
    def seen(token: Any) -> Any:
        return token if not isinstance(token, str) or token == own else _alias(session_id, token)

    if payload.get("type") == "state_update":
        return {
            **payload,
            "viewers": [dict(u, token=seen(u.get("token"))) for u in payload.get("viewers", [])],
            "designated_speaker": seen(payload.get("designated_speaker")),
        }
    if payload.get("type") == "resolution_update":
        return {**payload, "token": seen(payload.get("token"))}
    if payload.get("type") == "control":
        inner = payload.get("payload") or {}
        return {**payload, "payload": {**inner, "sender_token": seen(inner.get("sender_token"))}}
    return payload


_ROOM_ASSET_RE = re.compile(r'(?P<attr>\b(?:src|href))="(?P<url>[^"]+)"')


def _absolutize_room_assets(html: str) -> str:
    """Rewrite relative asset references in the room template to `/companion/ui/room/`.

    The page is served at `/room/<session_id>` while its hashed assets live
    under the static `/ui/room/` mount, so relative references would 404.
    They are addressed through the companion lane, which a reverse proxy that
    signs users in passes raw, so a guest with an invite link, who has no
    account at the proxy's provider, gets the page whole.

    Args:
        html: Raw room template.

    Returns:
        The template with relative `src`/`href` values made absolute.
    """

    def _rewrite(match: re.Match[str]) -> str:
        url = match.group("url")
        if url.startswith(("/", "http://", "https://", "data:", "about:", "#", "{{", "ws")):
            return match.group(0)
        absolute = posixpath.normpath(posixpath.join("/companion/ui/room/", url))
        return f'{match.group("attr")}="{absolute}"'

    return _ROOM_ASSET_RE.sub(_rewrite, html)


def _join_url(session_id: str, token: str) -> str:
    """Return the relative invite URL of a room for `token`."""
    return f"/room/{session_id}?token={token}"


@router.get("/room/{session_id:uuid}", response_class=HTMLResponse)
async def collaborative_room(
    request: Request,
    session_id: UUID,
    collab_token: str | None = Query(None, alias="token"),
) -> Response:
    """Serve the collaboration room page.

    Authenticates the visitor as controller (session access token or
    controller token), existing viewer, or new participant/read-only viewer
    via an invite token. New viewers get a personal token and are redirected.

    Args:
        request: Incoming request.
        session_id: Collaboration session id.
        collab_token: Controller, viewer, or invite token.

    Returns:
        The room HTML, or a redirect for newly registered viewers.
    """
    session_id_str = canonical_uuid(session_id)
    session_data = state.sessions.get(session_id_str)
    if not session_data or not session_data.get("is_collaboration"):
        raise HTTPException(status_code=404, detail="Collaboration room not found.")
    # With session isolation, a web sign-in's room stays off the web app's origin, like its session.
    if settings.session_isolation and session_data.get("native") and not on_session_origin(request, session_id_str):
        raise HTTPException(status_code=403, detail=OWN_ORIGIN_NEEDED)

    if (
        "viewer_token" in session_data
        and "participant_invite_token" not in session_data
    ):
        session_data["participant_invite_token"] = session_data.pop("viewer_token")
    if "readonly_invite_token" not in session_data:
        session_data["readonly_invite_token"] = secrets.token_urlsafe(16)

    main_access_token = request.query_params.get("access_token") or request.cookies.get(
        settings.session_cookie_name
    )
    is_controller_by_session = token_matches(main_access_token, session_data.get("access_token"))

    is_controller_by_collab = token_matches(collab_token, session_data.get("controller_token"))
    is_viewer_by_collab = any(
        token_matches(collab_token, v["token"]) for v in session_data.get("viewers", [])
    )
    rules = collaboration_profiles.rules_of(session_data)
    is_new_participant_by_collab = rules["participant_invites"] and token_matches(
        collab_token, session_data.get("participant_invite_token")
    )
    is_new_readonly_by_collab = rules["readonly_invites"] and token_matches(
        collab_token, session_data.get("readonly_invite_token")
    )

    if not (
        is_controller_by_session
        or is_controller_by_collab
        or is_viewer_by_collab
        or is_new_participant_by_collab
        or is_new_readonly_by_collab
    ):
        raise HTTPException(
            status_code=401, detail="Invalid or missing authentication token."
        )

    try:
        room_template_path = os.path.join(settings.ui_path, "room", "room.html")
        html_content = await asyncio.to_thread(_read_text, room_template_path)
    except FileNotFoundError as exc:
        logger.error("Collaboration room template not found at %s", room_template_path)
        raise HTTPException(status_code=500, detail="Room UI template is missing.") from exc

    controller_token = session_data["controller_token"]

    user_role = "none"
    user_token = None
    user_permission = "participant"

    if is_controller_by_session or is_controller_by_collab:
        user_role = "controller"
        user_token = controller_token
    elif is_viewer_by_collab:
        user_role = "viewer"
        viewer_data = next(
            (v for v in session_data.get("viewers", []) if v["token"] == collab_token),
            None,
        )
        if viewer_data:
            user_token = viewer_data["token"]
            user_permission = viewer_data.get("permission", "participant")
    elif is_new_participant_by_collab or is_new_readonly_by_collab:
        if _room_full(session_id_str, rules):
            return HTMLResponse(content="<h1>This collaboration room is full.</h1>", status_code=403)
        permission = "participant" if is_new_participant_by_collab else "readonly"
        new_viewer_token = secrets.token_urlsafe(16)
        session_data.setdefault("viewers", []).append(
            {
                "token": new_viewer_token,
                "slot": None,
                "mk_control": False,
                "username": f"User-{100 + secrets.randbelow(900)}",
                "permission": permission,
                "admitted": rules["max_viewers"] < 0,
            }
        )

        try:
            await broadcast_token_state(session_id_str, session_data)
            state.sessions[session_id_str] = session_data
            await config_store.save_sessions()
            logger.info(
                f"[{session_id_str}] New viewer ({permission}) joined and token pushed."
            )
        except Exception as e:
            logger.error(
                f"[{session_id_str}] Failed to update downstream tokens for new viewer: {e}"
            )
            raise HTTPException(
                status_code=500, detail="Failed to register new viewer."
            ) from e

        return RedirectResponse(url=f"/room/{session_id_str}?{urlencode({'token': new_viewer_token})}")
    else:
        return HTMLResponse(
            content="<h1>Invalid or expired collaboration link.</h1>", status_code=403
        )

    # The Selkies client takes its token from the page's query or, in newer images, from the fragment; both are given.
    carried = urlencode({"token": user_token})
    iframe_src = f"/{session_id_str}/?{carried}#{carried}"

    client_data = {
        "sessionId": session_id_str,
        "userRole": user_role,
        "userToken": user_token,
        "userPermission": user_permission,
        "rules": rules,
    }

    is_participant = user_role == "viewer" and user_permission == "participant"
    if user_role == "controller" and rules["participant_invites"]:
        client_data["participantJoinUrl"] = _join_url(
            session_id_str, session_data["participant_invite_token"]
        )
    if rules["readonly_invites"] and (
        user_role == "controller" or (is_participant and rules["participants_share"])
    ):
        client_data["readonlyJoinUrl"] = _join_url(
            session_id_str, session_data["readonly_invite_token"]
        )

    html_content = _absolutize_room_assets(html_content)
    html_content = html_content.replace("{{IFRAME_SRC}}", html.escape(iframe_src, quote=True))
    html_content = html_content.replace(
        "<!-- CLIENT_DATA -->",
        # In an attribute, escaped as one, which the parser hands the script back unescaped.
        f'<script data-collab="{html.escape(json.dumps(client_data), quote=True)}">'
        "window.COLLAB_DATA = JSON.parse(document.currentScript.dataset.collab);</script>",
    )
    response = HTMLResponse(content=html_content)

    initial_auth_token = (
        session_data["access_token"]
        if request.query_params.get("access_token") and is_controller_by_session
        else None
    )
    current_collab_token = user_token

    if initial_auth_token:
        logger.info(f"[{session_id_str}] Collab Room: setting unique session cookie.")
        response.set_cookie(
            key=f"{settings.session_cookie_name}_{session_id_str}",
            value=initial_auth_token,
            path=f"/{session_id_str}",
            httponly=True,
            secure=True,
            samesite="lax",
        )

    if current_collab_token:
        logger.info(
            f"[{session_id_str}] Collab Room: setting collab token cookie for iframe."
        )
        response.set_cookie(
            key=f"collab_token_{session_id_str}",
            value=current_collab_token,
            path=f"/{session_id_str}",
            httponly=True,
            secure=True,
            samesite="none",
        )

    return response


async def broadcast_token_state(session_id: str, session_data: dict[str, Any]) -> None:
    """Push the current token table to every container of a session.

    Args:
        session_id: Session id.
        session_data: Session record.
    """
    all_tokens = launch.collaboration_initial_tokens(session_data)

    targets = {}
    if session_data.get("ip"):
        targets[session_data["ip"]] = session_data.get("port")
    for c in session_data.get("container_registry", {}).values():
        if c.get("ip"):
            targets[c["ip"]] = c.get("port")

    bearer_headers = {"Authorization": f"Bearer {session_data['master_token']}"}
    stacked_headers = {
        "Selkies-Authorization": f"Bearer {session_data['master_token']}"
    }
    if session_data.get("custom_user") and session_data.get("password"):
        auth_b64 = base64.b64encode(
            f"{session_data['custom_user']}:{session_data['password']}".encode()
        ).decode()
        stacked_headers["Authorization"] = f"Basic {auth_b64}"

    async with httpx.AsyncClient(timeout=1.0) as client:
        for ip, port in targets.items():
            urls = []
            if port:
                urls.append(f"http://{host_port(ip, port)}/{session_id}/api/tokens")
            urls.append(f"http://{host_port(ip, 8083)}/tokens")
            cached = TOKEN_ENDPOINT_CACHE.get(ip)
            if cached in urls:
                urls.remove(cached)
                urls.insert(0, cached)
            for url in urls:
                try:
                    resp = await client.post(
                        url,
                        json=all_tokens,
                        headers=stacked_headers
                        if url.endswith("/api/tokens")
                        else bearer_headers,
                    )
                    resp.raise_for_status()
                    TOKEN_ENDPOINT_CACHE[ip] = url
                    break
                except Exception:
                    continue


def _owner_group(username: str) -> list[str]:
    """Return the groups of a user."""
    from . import user_manager

    return user_manager.get_effective_settings(username).get("groups") or []


async def broadcast_to_room(session_id: str, payload: dict[str, Any]) -> None:
    """Send a JSON payload to every participant of a room."""
    connections = ROOM_CONNECTIONS.get(session_id)
    if not connections:
        return

    sends = []
    if connections.get("controller"):
        sends.append((connections["controller"]["websocket"], payload))

    for viewer_token, viewer_conn in connections.get("viewers", {}).items():
        sends.append((viewer_conn["websocket"], _as_viewer_sees(session_id, payload, viewer_token)))

    send_tasks = [
        ws.send_json(message)
        for ws, message in sends
        if ws.client_state == WebSocketState.CONNECTED
    ]
    results = await asyncio.gather(*send_tasks, return_exceptions=True)

    for result in results:
        if isinstance(result, Exception):
            logger.warning(
                f"[{session_id}] Failed to send message to a client: {result}"
            )


async def broadcast_binary_to_room(session_id: str, payload: bytes, sender_ws: WebSocket) -> None:
    """Relay a binary (audio/video) packet to every participant except the sender."""
    connections = ROOM_CONNECTIONS.get(session_id)
    if not connections:
        return

    all_ws = []
    if (
        connections.get("controller")
        and connections["controller"]["websocket"] != sender_ws
    ):
        all_ws.append(connections["controller"]["websocket"])

    for viewer_conn in connections.get("viewers", {}).values():
        if viewer_conn["websocket"] != sender_ws:
            all_ws.append(viewer_conn["websocket"])

    send_tasks = []
    for ws in all_ws:
        if ws.client_state == WebSocketState.CONNECTED:
            send_tasks.append(ws.send_bytes(payload))

    if send_tasks:
        results = await asyncio.gather(*send_tasks, return_exceptions=True)
        for result in results:
            if isinstance(result, Exception):
                logger.warning(
                    f"[{session_id}] Failed to send binary message to a client: {result}"
                )


@router.websocket("/ws/room/{session_id:uuid}")
async def room_websocket(websocket: WebSocket, session_id: UUID) -> None:
    """Handle a participant's WebSocket for the lifetime of the connection.

    Args:
        websocket: The accepted socket.
        session_id: Collaboration session id.
    """
    session_id_str = str(session_id)
    token = websocket.query_params.get("token")

    session_data = state.sessions.get(session_id_str)
    if not session_data or not session_data.get("is_collaboration"):
        await websocket.close(code=1008)
        return

    is_controller = token_matches(token, session_data.get("controller_token"))
    viewer_data_ref = next(
        (v for v in session_data.get("viewers", []) if token_matches(token, v["token"])), None
    )
    is_viewer = viewer_data_ref is not None

    if not is_controller and not is_viewer:
        await websocket.close(code=1008)
        return

    await websocket.accept()

    rules = collaboration_profiles.rules_of(session_data)
    limited = is_viewer and rules["max_viewers"] >= 0
    if limited:
        full = _room_full(session_id_str, rules, token)
        await _admit(session_id_str, session_data, viewer_data_ref, not full)
        if full:
            await websocket.send_json({"type": "room_full"})
            await websocket.close(code=1008)
            return

    if session_id_str not in ROOM_CONNECTIONS:
        ROOM_CONNECTIONS[session_id_str] = {"controller": None, "viewers": {}}

    alias = "Controller"
    if is_viewer:
        alias = viewer_data_ref.get("username", f"User-{token[:6]}")

    public_id = secrets.token_hex(4)
    connection_info = {
        "websocket": websocket,
        "username": alias,
        "token": token,
        "public_id": public_id,
        "has_joined": False,
        "camera": False,
        "mic": False,
    }
    if is_controller:
        previous = ROOM_CONNECTIONS[session_id_str].get("controller")
        ROOM_CONNECTIONS[session_id_str]["controller"] = connection_info
    else:
        previous = ROOM_CONNECTIONS[session_id_str]["viewers"].get(token)
        ROOM_CONNECTIONS[session_id_str]["viewers"][token] = connection_info
    if previous is not None:
        try:
            await previous["websocket"].close(code=1000)
        except Exception:
            pass
    join_payload = {
        "type": "user_joined",
        "username": alias,
        "timestamp": int(time.time() * 1000),
    }
    await broadcast_to_room(session_id_str, join_payload)
    connection_info["has_joined"] = True
    await broadcast_state(session_id_str)

    async def send_app_list() -> None:
        """Send the controller the apps the session owner may swap to."""
        user_apps = []
        session_registry = session_data.get("container_registry", {})
        owner = session_data.get("username", "")
        owner_group = _owner_group(owner)

        for app in state.installed_apps.values():
            if user_can_access(app.users, app.groups, owner, owner_group):
                    logo_src = app.logo
                    if logo_src and logo_src.startswith(app_icons.ROUTE):
                        try:
                            logo_src = await asyncio.to_thread(app_icons.data_url, app.id) or logo_src
                        except Exception as e:
                            logger.warning(f"Failed to load icon for app {app.id}: {e}")

                    user_apps.append({
                        "id": app.id,
                        "name": app.name,
                        "running": app.id in session_registry,
                        "active": app.id == session_data.get("provider_app_id"),
                        "logo": logo_src
                    })

        await websocket.send_json({
            "type": "app_list",
            "apps": sorted(user_apps, key=lambda x: x['name'])
        })

    def owner_may_run(target_app_id: str) -> bool:
        """Whether the session's owner may run the app, the rule `send_app_list` offers by.

        The controller names an app id, which may be any installed app's.
        """
        app = state.installed_apps.get(target_app_id)
        owner = session_data.get("username", "")
        return bool(app) and user_can_access(app.users, app.groups, owner, _owner_group(owner))

    async def handle_restart_app(target_app_id: str, timezone: str | None) -> None:
        """Restart one app's container inside the session."""
        try:
            await launch.stop_container_in_session(session_id_str, target_app_id)
            container_info = await launch.ensure_container_for_session(
                session_id_str, target_app_id, timezone
            )

            if state.sessions.get(session_id_str) is not session_data:
                return  # Stopped meanwhile: the room is not brought back.
            if target_app_id == session_data.get("provider_app_id"):
                session_data["instance_id"] = container_info["instance_id"]
                session_data["ip"] = container_info["ip"]
                session_data["port"] = container_info["port"]
                state.sessions[session_id_str] = session_data
                await config_store.save_sessions()

                await broadcast_to_room(session_id_str, {
                    "type": "app_swapped",
                    "app_name": session_data.get("app_name"),
                    "timestamp": int(time.time() * 1000)
                })
        except Exception as e:
            logger.error(f"Restart failed: {e}")
            if websocket.client_state == WebSocketState.CONNECTED:
                await websocket.send_json({"type": "error", "message": "Failed to restart application."})

    async def handle_swap_app(target_app_id: str, timezone: str | None) -> None:
        """Make another app the active one, starting its container if needed."""
        try:
            container_info = await launch.ensure_container_for_session(
                session_id_str, target_app_id, timezone
            )
            app_config = state.installed_apps.get(target_app_id)

            session_data["instance_id"] = container_info["instance_id"]
            session_data["ip"] = container_info["ip"]
            session_data["port"] = container_info["port"]
            session_data["provider_app_id"] = target_app_id
            session_data["app_name"] = app_config.name
            session_data["app_logo"] = app_config.logo

            if state.sessions.get(session_id_str) is not session_data:
                return  # Stopped meanwhile: the room is not brought back.
            await broadcast_token_state(session_id_str, session_data)
            if state.sessions.get(session_id_str) is not session_data:
                return
            state.sessions[session_id_str] = session_data
            await config_store.save_sessions()

            await broadcast_to_room(session_id_str, {
                "type": "app_swapped",
                "app_name": app_config.name,
                "timestamp": int(time.time() * 1000)
            })
        except Exception as e:
            logger.error(f"Swap failed: {e}")
            if websocket.client_state == WebSocketState.CONNECTED:
                await websocket.send_json({"type": "error", "message": "Failed to swap application."})

    try:
        while True:
            message = await websocket.receive()
            if "text" in message:
                data = json.loads(message["text"])
                action = data.get("action")

                data["sender_token"] = token

                if not _action_allowed(rules, action):
                    continue
                # A read-only viewer sends no media and has no input, so reports and asks for neither.
                readonly = is_viewer and viewer_data_ref.get("permission") == "readonly"
                if readonly and action in ("video_state", "audio_state", "force_cursor_render"):
                    continue

                if action == "assign_slot" and is_controller:
                    viewer_token = data.get("viewer_token")
                    slot = data.get("slot")
                    await handle_assign_slot(session_id_str, viewer_token, slot)
                elif action == "release_slot" and is_controller:
                    await handle_release_slot(session_id_str, data.get("slot"))
                elif action == "assign_mk" and is_controller:
                    target_token = data.get("token")
                    await handle_assign_mk(session_id_str, target_token)
                elif action == "set_designated_speaker" and is_controller:
                    speaker_token = data.get("token")
                    session_data["designated_speaker"] = speaker_token
                    state.sessions[session_id_str] = session_data
                    await config_store.save_sessions()
                    logger.info("[%s] Designated speaker changed.", session_id_str)
                    await broadcast_state(session_id_str)
                elif action == "set_username" and is_viewer:
                    now = time.time()
                    last_change = connection_info.get("last_username_change", 0)
                    if now - last_change < 2.0:
                        continue
                    new_username = data.get("username", "").strip()
                    if (
                        new_username
                        and viewer_data_ref
                        and 1 <= len(new_username) <= 25
                    ):
                        old_username = viewer_data_ref.get("username")
                        viewer_data_ref["username"] = new_username
                        if old_username == new_username:
                            continue

                        viewer_data_ref["username"] = new_username
                        connection_info["last_username_change"] = now
                        alias = new_username
                        state.sessions[session_id_str] = session_data
                        await config_store.save_sessions()
                        logger.info(
                            f"[{session_id_str}] Viewer {token[:6]} changed name from '{old_username}' to '{new_username}'."
                        )

                        change_payload = {
                            "type": "username_changed",
                            "old_username": old_username,
                            "new_username": new_username,
                            "timestamp": int(time.time() * 1000),
                        }
                        await broadcast_to_room(session_id_str, change_payload)

                        await broadcast_state(session_id_str)

                elif action == "send_chat_message":
                    message_text = data.get("message", "").strip()
                    if message_text and 1 <= len(message_text) <= 500:
                        chat_payload = {
                            "type": "chat_message",
                            "sender": alias,
                            "message": message_text,
                            "timestamp": int(time.time() * 1000),
                            "messageId": f"{int(time.time() * 1000)}-{secrets.token_hex(4)}",
                            "replyTo": data.get("replyTo"),
                        }
                        await broadcast_to_room(session_id_str, chat_payload)

                elif action in ["video_state", "audio_state", "force_cursor_render"]:
                    # Only the fields the room page reads go on, never whatever else the sender wrote.
                    # The cursor switch is 1 or 0 on Selkies' input channel; the other two are flags.
                    on = bool(data.get("state"))
                    if action != "force_cursor_render":
                        connection_info["camera" if action == "video_state" else "mic"] = on
                    relayed = {"action": action, "state": int(on) if action == "force_cursor_render" else on, "sender_token": token}
                    await broadcast_to_room(session_id_str, {"type": "control", "payload": relayed})
                    if action != "force_cursor_render":
                        await broadcast_state(session_id_str)

                elif action == "get_apps" and is_controller:
                    await send_app_list()

                elif action == "stop_app" and is_controller:
                    target_app_id = data.get("app_id")
                    if target_app_id and target_app_id != session_data.get("provider_app_id"):
                        await launch.stop_container_in_session(session_id_str, target_app_id)
                        await send_app_list()

                elif action == "restart_app" and is_controller:
                    target_app_id = data.get("app_id")
                    if target_app_id and not owner_may_run(target_app_id):
                        await websocket.send_json(
                            {"type": "error", "message": "This application is not open to the session's owner."}
                        )
                    elif target_app_id:
                        asyncio.create_task(
                            handle_restart_app(target_app_id, data.get("timezone"))
                        )

                elif action == "swap_app" and is_controller:
                    target_app_id = data.get("app_id")
                    if target_app_id and not owner_may_run(target_app_id):
                        await websocket.send_json(
                            {"type": "error", "message": "This application is not open to the session's owner."}
                        )
                    elif target_app_id:
                        asyncio.create_task(
                            handle_swap_app(target_app_id, data.get("timezone"))
                        )

                elif action == "request_resolutions" and is_controller:
                    await broadcast_to_room(session_id_str, {"type": "request_resolutions"})

                elif action == "client_resolution":
                    width = data.get("width")
                    height = data.get("height")
                    scale = data.get("scale")
                    if width and height:
                        update = {"type": "resolution_update", "token": token, "width": width, "height": height}
                        if isinstance(scale, (int, float)) and not isinstance(scale, bool) and 0 < scale <= 8:
                            update["scale"] = scale
                        await broadcast_to_room(session_id_str, update)

            elif "bytes" in message:
                binary_data = message["bytes"]
                if is_viewer and viewer_data_ref.get("permission") == "readonly":
                    logger.warning(
                        f"[{session_id_str}] Received binary packet from read-only user {token[:6]}, discarding."
                    )
                    continue

                if len(binary_data) > (1024 * 1024):
                    logger.warning(
                        f"[{session_id_str}] Received oversized binary packet ({len(binary_data)} bytes) from {token[:6]}, discarding."
                    )
                    continue

                # The first 8 bytes name the sender to the other pages, so they are the sender's own.
                if binary_data[:8] != public_id.encode():
                    continue

                kind = binary_data[8] if len(binary_data) > 8 else None
                if (kind in VIDEO_PACKETS and not rules["webcams"]) or (
                    kind in AUDIO_PACKETS and not rules["microphones"]
                ):
                    continue

                designated_speaker = session_data.get("designated_speaker")
                is_audio_packet = kind in AUDIO_PACKETS
                if (
                    designated_speaker
                    and is_audio_packet
                    and token != designated_speaker
                ):
                    continue

                await broadcast_binary_to_room(session_id_str, binary_data, websocket)

    except (WebSocketDisconnect, RuntimeError):
        logger.info(
            f"[{session_id_str}] WebSocket disconnected for {alias} ({token[:6]})."
        )
    except Exception as e:
        logger.error(
            f"[{session_id_str}] Unhandled exception in websocket handler for {alias} ({token[:6]}): {e}",
            exc_info=True,
        )
    finally:
        has_joined = connection_info.get("has_joined")

        connections = ROOM_CONNECTIONS.get(session_id_str)
        if is_controller:
            was_live = bool(connections) and connections.get("controller") is connection_info
            if was_live:
                connections["controller"] = None
            logger.info(f"[{session_id_str}] Controller disconnected from collab room.")
        else:
            was_live = (
                bool(connections)
                and connections.get("viewers", {}).get(token) is connection_info
            )
            if was_live:
                connections["viewers"].pop(token, None)
            logger.info(
                f"[{session_id_str}] Viewer {token[:6]} disconnected from collab room."
            )

            session_data = state.sessions.get(session_id_str)
            if was_live and session_data:
                state_changed = False
                input_released = False
                if session_data.get("designated_speaker") == token:
                    session_data["designated_speaker"] = None
                    state_changed = True

                disconnected_viewer = next(
                    (
                        v
                        for v in session_data.get("viewers", [])
                        if v.get("token") == token
                    ),
                    None,
                )
                if disconnected_viewer:
                    assigned_slots = launch.held_slots(disconnected_viewer.get("slot"))
                    if assigned_slots:
                        disconnected_viewer["slot"] = None
                        state_changed = True
                        input_released = True
                        username_for_msg = disconnected_viewer.get(
                            "username", "A user"
                        )
                        await broadcast_to_room(
                            session_id_str,
                            {
                                "type": "gamepad_change",
                                "message": f"{username_for_msg} disconnected and was unassigned from {gamepads_text(assigned_slots)}.",
                                "timestamp": int(time.time() * 1000),
                            },
                        )

                    if session_data.get("mk_owner_token") == token:
                        session_data["mk_owner_token"] = None
                        state_changed = True
                        input_released = True
                        await broadcast_to_room(
                            session_id_str,
                            {
                                "type": "mk_change",
                                "message": f"{disconnected_viewer.get('username', 'User')} disconnected. MK control reverted to Controller.",
                                "timestamp": int(time.time() * 1000),
                            },
                        )

                if limited and disconnected_viewer and disconnected_viewer.get("admitted", True):
                    disconnected_viewer["admitted"] = False
                    state_changed = True
                    input_released = True

                if state_changed:
                    state.sessions[session_id_str] = session_data
                    await config_store.save_sessions()

                if input_released:
                    try:
                        await broadcast_token_state(session_id_str, session_data)
                        logger.info(
                            f"[{session_id_str}] Pushed token update to downstream after viewer disconnect."
                        )
                    except Exception as e:
                        logger.error(
                            f"[{session_id_str}] Failed to push token update after viewer disconnect: {e}"
                        )

        if was_live and has_joined:
            leave_payload = {
                "type": "user_left",
                "username": alias,
                "timestamp": int(time.time() * 1000),
            }
            await broadcast_to_room(session_id_str, leave_payload)

        await broadcast_state(session_id_str)

        if (
            ROOM_CONNECTIONS.get(session_id_str)
            and not ROOM_CONNECTIONS[session_id_str].get("controller")
            and not ROOM_CONNECTIONS[session_id_str].get("viewers")
        ):
            ROOM_CONNECTIONS.pop(session_id_str, None)
            ROOM_ALIAS_KEYS.pop(session_id_str, None)
            logger.info(
                f"[{session_id_str}] Collab room is now empty and has been cleaned up."
            )


async def broadcast_state(session_id: str) -> None:
    """Send the participant list and designated speaker to the room."""
    connections = ROOM_CONNECTIONS.get(session_id)
    session_data = state.sessions.get(session_id)
    if not connections or not session_data:
        return

    controller_info = {
        "token": session_data.get("controller_token"),
        "username": "Controller",
        "slot": session_data.get("controller_slot"),
        "online": connections.get("controller") is not None,
        "has_mk": (session_data.get("mk_owner_token") == session_data.get("controller_token")) or (session_data.get("mk_owner_token") is None),
        "permission": "controller",
        "publicId": connections["controller"]["public_id"]
        if connections.get("controller")
        else None,
        "camera": bool(connections.get("controller") and connections["controller"].get("camera")),
        "mic": bool(connections.get("controller") and connections["controller"].get("mic")),
    }

    online_viewer_tokens = set(connections.get("viewers", {}).keys())
    users_with_status = [controller_info]
    for v in session_data.get("viewers", []):
        viewer_info = v.copy()
        is_online = v["token"] in online_viewer_tokens
        viewer_info["has_mk"] = session_data.get("mk_owner_token") == v["token"]
        viewer_info["online"] = is_online
        viewer_info["camera"] = viewer_info["mic"] = False
        if is_online:
            viewer_conn = connections["viewers"].get(v["token"])
            if viewer_conn:
                viewer_info["publicId"] = viewer_conn.get("public_id")
                viewer_info["camera"] = bool(viewer_conn.get("camera"))
                viewer_info["mic"] = bool(viewer_conn.get("mic"))
        users_with_status.append(viewer_info)

    state_payload = {
        "type": "state_update",
        "viewers": users_with_status,
        "designated_speaker": session_data.get("designated_speaker"),
    }
    await broadcast_to_room(session_id, state_payload)


#: Gamepad slots a session's container presents.
GAMEPAD_SLOTS = 4


def valid_slot(slot: Any) -> bool:
    """Whether `slot` names one of the container's gamepad slots."""
    return isinstance(slot, int) and not isinstance(slot, bool) and 1 <= slot <= GAMEPAD_SLOTS


def gamepads_text(slots: list[int]) -> str:
    """Name slots for a room notice: "Gamepad 3", "Gamepads 3 and 4"."""
    if len(slots) == 1:
        return f"Gamepad {slots[0]}"
    return f"Gamepads {', '.join(str(s) for s in slots[:-1])} and {slots[-1]}"


def _slot_holders(session_data: dict[str, Any]) -> list[tuple[dict[str, Any], str, str, Any]]:
    """Every participant that can hold gamepad slots.

    Returns:
        (record, key, name, token) for each: the controller's slots live under
        the session record's `controller_slot`, a viewer's under its own `slot`.
    """
    holders = [
        (session_data, "controller_slot", "Controller", session_data.get("controller_token"))
    ]
    for v in session_data.get("viewers", []):
        holders.append((v, "slot", v.get("username", "Unnamed"), v.get("token")))
    return holders


def _take_slot(session_data: dict[str, Any], slot: int, keep: Any = None) -> list[str]:
    """Take `slot` from whoever holds it other than token `keep`.

    Returns:
        The room notices saying so.
    """
    notices = []
    for record, key, name, token in _slot_holders(session_data):
        held = launch.held_slots(record.get(key))
        if slot in held and token != keep:
            held.remove(slot)
            record[key] = launch.slot_value(held)
            notices.append(f"{name} was unassigned from Gamepad {slot}.")
    return notices


async def _push_slots(session_id: str, session_data: dict[str, Any], notices: list[str]) -> None:
    """Push a slot change to the session's containers, keep it, and tell the room."""
    try:
        await broadcast_token_state(session_id, session_data)
        state.sessions[session_id] = session_data
        await config_store.save_sessions()
        logger.info(f"[{session_id}] Gamepad slots changed and pushed.")

        for msg in notices:
            notification_payload = {
                "type": "gamepad_change",
                "message": msg,
                "timestamp": int(time.time() * 1000),
            }
            await broadcast_to_room(session_id, notification_payload)
        await broadcast_state(session_id)
    except Exception as e:
        logger.error(
            f"[{session_id}] Failed to update downstream tokens for slot assignment: {e}"
        )


async def handle_assign_slot(session_id: str, viewer_token: str, slot: int | None) -> None:
    """Give a participant a gamepad slot beside those it holds.

    The slot is taken from whoever held it, and `None` clears every slot the
    participant holds. A participant holding several drives one with each of
    its local controllers, in slot order: Selkies hands a token's list to the
    page's pads in turn.
    """
    session_data = state.sessions.get(session_id)
    if not session_data:
        return
    if slot is not None and not valid_slot(slot):
        logger.warning(f"[{session_id}] Ignored assignment of invalid gamepad slot {slot!r}.")
        return

    target = next(
        (h for h in _slot_holders(session_data) if viewer_token and h[3] == viewer_token), None
    )
    if not target:
        logger.warning(
            f"[{session_id}] Attempted to assign slot to non-existent user token."
        )
        return
    record, key, name, _ = target
    if record.get("permission") == "readonly":
        logger.warning(f"[{session_id}] Ignored a gamepad slot for a read-only viewer.")
        return
    held = launch.held_slots(record.get(key))

    notices = []
    if slot is None:
        record[key] = None
        if held:
            notices.append(f"{name} was unassigned from {gamepads_text(held)}.")
    elif slot not in held:
        notices = _take_slot(session_data, slot, keep=viewer_token)
        record[key] = launch.slot_value(sorted(held + [slot]))
        notices.append(f"Gamepad {slot} was assigned to {name}.")
    await _push_slots(session_id, session_data, notices)


async def handle_release_slot(session_id: str, slot: Any) -> None:
    """Return a gamepad slot to the pool from whoever holds it."""
    session_data = state.sessions.get(session_id)
    if not session_data or not valid_slot(slot):
        return
    notices = _take_slot(session_data, slot)
    if notices:
        await _push_slots(session_id, session_data, notices)


async def handle_assign_mk(session_id: str, target_token: str | None) -> None:
    """Give mouse and keyboard control to a participant (`None` = controller)."""
    session_data = state.sessions.get(session_id)
    if not session_data:
        return

    if target_token == session_data.get("controller_token"):
        target_token = None

    current_owner = session_data.get("mk_owner_token")
    if current_owner == target_token:
        return
    if target_token and not any(
        v["token"] == target_token and v.get("permission", "participant") == "participant"
        for v in session_data.get("viewers", [])
    ):
        logger.warning(f"[{session_id}] Ignored mouse and keyboard for a token that is no participant.")
        return

    session_data["mk_owner_token"] = target_token

    holder = "Controller"
    if target_token:
        for v in session_data.get("viewers", []):
            if v["token"] == target_token:
                holder = v.get("username", "User")
                break

    try:
        await broadcast_token_state(session_id, session_data)
        state.sessions[session_id] = session_data
        await config_store.save_sessions()

        msg = f"Mouse & Keyboard control assigned to {holder}."
        await broadcast_to_room(
            session_id,
            {
                "type": "mk_change",
                "message": msg,
                "timestamp": int(time.time() * 1000),
            },
        )
        await broadcast_state(session_id)
    except Exception as e:
        logger.error(f"[{session_id}] Failed to assign MK control: {e}")

async def notify_session_ended(session_id: str) -> None:
    """Tell every participant that the session ended and drop the room."""
    if session_id in ROOM_CONNECTIONS:
        logger.info(f"[{session_id}] Broadcasting session termination to room.")
        await broadcast_to_room(session_id, {"type": "session_ended"})
        ROOM_CONNECTIONS.pop(session_id, None)
        ROOM_ALIAS_KEYS.pop(session_id, None)
