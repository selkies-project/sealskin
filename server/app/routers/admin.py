"""Administrator endpoints: users, groups, stores, installed apps, templates."""

from __future__ import annotations

import asyncio
import logging
import os
import shutil
import uuid
from collections import defaultdict
from typing import Any

import httpx
import yaml
from fastapi import APIRouter, Depends, HTTPException, Request, Response
from pydantic import ValidationError

from .. import (
    app_icons,
    application_keys,
    bakery,
    cluster,
    config_store,
    filesync,
    pod_overlays,
    progress,
    prootapps,
    quota,
    routing,
    sso,
    storage_usage,
    user_manager,
    vpn,
    webclient,
)
from ..docker_utils import get_and_cache_image_metadata, get_system_stats, pull_and_cache_image
from ..fsutil import safe_rmtree
from ..launch import (
    POD_OVERLAY_SETTING,
    POD_TEMPLATE_SETTING,
    RESERVED_ENV,
    RUN_OPTION_PREFIXES,
    launch_application,
    stop_session,
    valid_pod_template_name,
)
from ..models import (
    TEMPLATE_LIMITS,
    ActiveSessionInfo,
    AdminStatusResponse,
    ApproveUserRequest,
    AppStore,
    AppTemplate,
    AvailableApp,
    BrowserPolicyName,
    CollaborationProfileName,
    CreateAdminRequest,
    CreateGroupRequest,
    CreateMetaAppRequest,
    CreateUserRequest,
    CreateUserResponse,
    GPUInfo,
    Group,
    HomeDirectoryCreate,
    HomeDirectoryList,
    ImagePullResponse,
    ImageUpdateCheckResponse,
    InstalledApp,
    InstalledAppRecord,
    InstalledAppWithStatus,
    LaunchMetaCustomizeRequest,
    LaunchResponse,
    ManagementDataResponse,
    ProotCatalog,
    ProotCatalogName,
    ProotCatalogStatus,
    ProotRemoteApp,
    UpdateGroupRequest,
    UpdateUserRequest,
    User,
    UserSessionList,
)
from ..providers import get_provider
from ..security import (
    EncryptedRoute,
    get_decrypted_request_body,
    proxy_cert_not_after,
    verify_admin,
    verify_template_editor,
    verify_token,
)
from ..settings import settings
from ..state import state
from . import shares, uploads
from .sessions import session_info

logger = logging.getLogger(__name__)

status_router = APIRouter(route_class=EncryptedRoute)
router = APIRouter(
    prefix="/api/admin",
    dependencies=[Depends(verify_admin), Depends(routing.announce_changes)],
    route_class=EncryptedRoute,
)
# Templates are open to users granted `edit_templates` as well, short of the settings that
# carry authority over the Docker host or the namespace (`_run_option_settings`).
template_router = APIRouter(
    prefix="/api/admin",
    dependencies=[Depends(verify_template_editor), Depends(routing.announce_changes)],
    route_class=EncryptedRoute,
)


async def _gpu_list() -> list[GPUInfo]:
    """Return the GPUs sessions can request now, as API models."""
    await get_provider().refresh_gpus()
    return [GPUInfo(device=gpu["device"], driver=gpu["driver"], model=gpu.get("model")) for gpu in state.available_gpus]


@status_router.post("/api/admin/status", response_model=AdminStatusResponse)
async def admin_status(storage: bool = False, user: dict[str, Any] = Depends(verify_token)) -> dict[str, Any]:
    """Return the caller's role, settings, and host statistics.

    `provider_groups` are the groups the identity provider or proxy named,
    `expires` is when a web sign-in ends by the server's own clock, and
    `storage_used` the bytes under the user's storage on this node, for a user
    with persistent storage who asks with `storage=1`, as `storage_usage` last
    measured it; a page landing does not ask.
    """
    response: dict[str, Any] = {
        "is_admin": user.get("is_admin", False),
        "held": user.get("held", False),
        "username": user.get("username"),
        "settings": user.get("effective_settings"),
        "via": user.get("via") or "key",
        "key_files": bool(settings.legacy_auth),
        "sign_out_url": settings.proxy_auth_logout_url if user.get("via") == "proxy" else "",
        "session_domain": settings.session_domain,
        "session_isolation": settings.session_isolation,
        "clustered": cluster.is_clustered(),
        "node_id": cluster.NODE_ID,
        "allowance": quota.allowance(user),
        "provider_groups": user.get("provider_groups") or [],
        "expires": user.get("expires"),
        "storage_used": None,
        "gpus": [],
        "proxy_cert_expires_at": proxy_cert_not_after(settings.proxy_cert_path),
        **get_system_stats(),
    }
    effective = user.get("effective_settings") or {}
    if effective.get("gpu", False):
        response["gpus"] = await _gpu_list()
    response["vpns"] = vpn.choices_for(user)
    if storage and effective.get("persistent_storage", False):
        response["storage_used"] = await storage_usage.used(user["username"])
    return response


@router.post("/data", response_model=ManagementDataResponse)
async def get_management_data() -> dict[str, Any]:
    """Return users, groups, and server details for the dashboard."""
    return {
        "admins": user_manager.get_all_admins(),
        "users": user_manager.get_all_users(),
        "groups": user_manager.get_all_groups(),
        "server_public_key": state.server_public_key_pem,
        "api_port": state.discovered_api_port,
        "session_port": state.discovered_session_port,
        "gpus": await _gpu_list(),
        "proot_catalogs": sorted(
            (ProotCatalogName(id=c.id, name=c.name) for c in state.proot_catalogs.values()),
            key=lambda c: c.name.lower(),
        ),
        "proot_remote": settings.proot_apps_remote,
        "browser_policies": sorted(
            (BrowserPolicyName(id=p.id, name=p.name) for p in state.browser_policies.values()),
            key=lambda p: p.name.lower(),
        ),
        "collaboration_profiles": sorted(
            (CollaborationProfileName(id=p.id, name=p.name) for p in state.collaboration_profiles.values()),
            key=lambda p: p.name.lower(),
        ),
    }


# --- App stores ------------------------------------------------------------


def _require_safe_name(name: str, kind: str) -> str:
    """Validate a store or template name for use in file paths."""
    if not config_store.is_safe_name(name):
        raise HTTPException(status_code=400, detail=f"Invalid {kind} name.")
    return name


@router.get("/apps/stores", response_model=list[AppStore])
async def get_app_stores() -> list[AppStore]:
    """List configured app stores."""
    return state.app_stores


@router.post("/apps/stores", response_model=AppStore, status_code=201)
async def add_app_store(decrypted_body: dict[str, Any] = Depends(get_decrypted_request_body)) -> AppStore:
    """Add an app store."""
    try:
        store = AppStore(**decrypted_body)
    except ValidationError as exc:
        raise HTTPException(status_code=422, detail=str(exc)) from exc
    _require_safe_name(store.name, "app store")
    if config_store.get_store(store.name):
        raise HTTPException(status_code=409, detail=f"App store with name '{store.name}' already exists.")
    state.app_stores.append(store)
    await config_store.save_app_stores()
    return store


@router.put("/apps/stores/{store_name}", response_model=AppStore)
async def update_app_store(
    store_name: str, decrypted_body: dict[str, Any] = Depends(get_decrypted_request_body)
) -> AppStore:
    """Point an app store at another address.

    The name stays, so the apps installed from the store keep their reference. The catalogue is
    fetched from the new address first, and a store whose new address fails keeps the old one.
    """
    _require_safe_name(store_name, "app store")
    store = config_store.get_store(store_name)
    if not store:
        raise HTTPException(status_code=404, detail="App store not found.")
    try:
        url = AppStore(name=store_name, url=decrypted_body.get("url")).url.strip()
    except ValidationError as exc:
        raise HTTPException(status_code=422, detail=str(exc)) from exc
    if not url:
        raise HTTPException(status_code=422, detail="The store needs an address.")
    if url != store.url:
        try:
            await config_store.repoint_store(store, url)
        except httpx.HTTPError as exc:
            raise HTTPException(status_code=400, detail=f"Failed to fetch app store from URL '{url}': {exc}") from exc
        except (yaml.YAMLError, ValueError) as exc:
            raise HTTPException(status_code=422, detail=f"Not an app store document: {exc}") from exc
        await config_store.save_app_stores()
    return store


@router.delete("/apps/stores/{store_name}", status_code=204)
async def delete_app_store(store_name: str) -> Response:
    """Remove an app store, the default one included, unless an installed app comes from it."""
    _require_safe_name(store_name, "app store")
    store = config_store.get_store(store_name)
    if not store:
        raise HTTPException(status_code=404, detail="App store not found.")
    installed = sum(1 for record in state.installed_records.values() if record.source == store_name)
    if installed:
        raise HTTPException(
            status_code=409,
            detail=f"{installed} installed app(s) come from this store; remove them, or point the store elsewhere, first.",
        )
    state.app_stores.remove(store)
    config_store.forget_store_cache(store_name)
    config_store.load_store_entries()
    await config_store.save_app_stores()
    return Response(status_code=204)


@router.get("/apps/available", response_model=list[AvailableApp])
async def get_available_apps(
    store_name: str, url: str | None = None, refresh: bool = False
) -> list[dict[str, Any]]:
    """Return the apps published by a configured store (cached unless `refresh`).

    The store is fetched from the URL saved with it; a `url` query parameter
    is accepted for older clients but must match that saved URL.
    """
    _require_safe_name(store_name, "app store")
    store = config_store.get_store(store_name)
    if not store:
        raise HTTPException(status_code=404, detail="App store not found.")
    if url is not None and url != store.url:
        raise HTTPException(status_code=400, detail="URL does not match the configured app store.")
    try:
        return await config_store.fetch_store_apps(store, refresh)
    except httpx.RequestError as exc:
        raise HTTPException(
            status_code=400, detail=f"Failed to fetch app store from URL '{store.url}': {exc}"
        ) from exc
    except (yaml.YAMLError, ValueError) as exc:
        raise HTTPException(status_code=500, detail=f"Failed to parse app store YAML: {exc}") from exc


# --- PRoot Apps catalogs -----------------------------------------------------


def _catalog_status(catalog: ProotCatalog) -> ProotCatalogStatus:
    """Attach this node's sync state to a catalog."""
    status = prootapps.status_of(catalog.id)
    fields = {key: value for key, value in status.items() if key in ProotCatalogStatus.model_fields}
    return ProotCatalogStatus(**catalog.model_dump(), **fields)


def _catalog_from(body: dict[str, Any], catalog_id: str, revision: int) -> ProotCatalog:
    """Validate the catalog the admin UI sent, without repeats among its apps."""
    content = {key: body.get(key) for key in ("name", "apps", "auto_update") if key in body}
    try:
        catalog = ProotCatalog(id=catalog_id, revision=revision, **content)
    except ValidationError as exc:
        raise HTTPException(status_code=422, detail=str(exc)) from exc
    seen: set[tuple[str, str]] = set()
    apps = []
    for app in catalog.apps:
        try:
            key = (prootapps.remote_key(app.remote), app.name)
        except ValueError as exc:
            raise HTTPException(status_code=422, detail=str(exc)) from exc
        if key not in seen:
            seen.add(key)
            apps.append(app)
    catalog.apps = apps
    for other in state.proot_catalogs.values():
        if other.id != catalog.id and other.name.lower() == catalog.name.lower():
            raise HTTPException(status_code=409, detail=f"A catalog named '{catalog.name}' already exists.")
    return catalog


@router.get("/proot/catalogs", response_model=list[ProotCatalogStatus])
async def list_proot_catalogs() -> list[ProotCatalogStatus]:
    """List the PRoot Apps catalogs with the state of this node's copy of each."""
    return sorted((_catalog_status(c) for c in state.proot_catalogs.values()), key=lambda c: c.name.lower())


@router.get("/proot/remote", response_model=list[ProotRemoteApp])
async def list_proot_remote(remote: str, refresh: bool = False) -> list[ProotRemoteApp]:
    """Return the apps a PRoot Apps remote publishes (see `prootapps.Remote`)."""
    try:
        apps = await prootapps.fetch_remote(remote, refresh)
    except ValueError as exc:
        raise HTTPException(status_code=400, detail=str(exc)) from exc
    except httpx.HTTPError as exc:
        raise HTTPException(status_code=400, detail=f"Could not fetch the apps of '{remote}': {exc}") from exc
    return prootapps.remote_apps(remote, apps)


@router.post("/proot/catalogs", response_model=ProotCatalogStatus, status_code=201)
async def create_proot_catalog(
    decrypted_body: dict[str, Any] = Depends(get_decrypted_request_body),
) -> ProotCatalogStatus:
    """Create a catalog; every node starts fetching its apps."""
    catalog = _catalog_from(decrypted_body, str(uuid.uuid4()), 1)
    state.proot_catalogs[catalog.id] = catalog
    await prootapps.save_catalogs()
    prootapps.start_sync(catalog)
    return _catalog_status(catalog)


@router.put("/proot/catalogs/{catalog_id}", response_model=ProotCatalogStatus)
async def update_proot_catalog(
    catalog_id: str, decrypted_body: dict[str, Any] = Depends(get_decrypted_request_body)
) -> ProotCatalogStatus:
    """Replace a catalog's name and apps; every node brings its copy along."""
    existing = state.proot_catalogs.get(catalog_id)
    if not existing:
        raise HTTPException(status_code=404, detail="Catalog not found.")
    catalog = _catalog_from(decrypted_body, catalog_id, existing.revision + 1)
    state.proot_catalogs[catalog_id] = catalog
    await prootapps.save_catalogs()
    prootapps.start_sync(catalog)
    return _catalog_status(catalog)


@router.post("/proot/catalogs/{catalog_id}/update", response_model=ProotCatalogStatus)
async def refresh_proot_catalog(catalog_id: str) -> ProotCatalogStatus:
    """Fetch the catalog's apps again now, on every node, where their packages changed."""
    existing = state.proot_catalogs.get(catalog_id)
    if not existing:
        raise HTTPException(status_code=404, detail="Catalog not found.")
    catalog = existing.model_copy(update={"revision": existing.revision + 1})
    state.proot_catalogs[catalog_id] = catalog
    await prootapps.save_catalogs()
    prootapps.start_sync(catalog)
    return _catalog_status(catalog)


@router.delete("/proot/catalogs/{catalog_id}", status_code=204)
async def delete_proot_catalog(catalog_id: str) -> Response:
    """Delete a catalog; every node removes its copy. Users assigned to it keep the setting, which then does nothing."""
    if catalog_id not in state.proot_catalogs:
        raise HTTPException(status_code=404, detail="Catalog not found.")
    del state.proot_catalogs[catalog_id]
    await prootapps.save_catalogs()
    await prootapps.discard(catalog_id)
    return Response(status_code=204)


# --- Installed apps --------------------------------------------------------


def _save_logo(app_id: str, logo: str | None) -> str | None:
    """Keep the icon a logo carries for an application, and return the logo that names it (`app_icons.save`).

    Raises:
        HTTPException: 400 for picture data that is not a picture an icon is made from.
    """
    try:
        return app_icons.save(app_id, logo)
    except ValueError as exc:
        raise HTTPException(status_code=400, detail=str(exc)) from exc


def _normalise_scripts(provider_config: dict[str, Any]) -> None:
    """Turn empty autostart script strings into `None` in place."""
    for key in ("custom_autostart_script_b64", "custom_autostart_wayland_script_b64"):
        if provider_config.get(key) == "":
            provider_config[key] = None


def _known_browser_policy(policy_id: Any) -> str | None:
    """Return the browser policy an application is to name, `None` for none.

    Raises:
        HTTPException: 400 for a policy that does not exist.
    """
    if not policy_id:
        return None
    if policy_id not in state.browser_policies:
        raise HTTPException(status_code=400, detail="The browser policy named for this application does not exist.")
    return str(policy_id)


def _require_collaboration_profile(profile_id: str | None) -> None:
    """Refuse settings that name a collaboration profile no longer kept.

    Raises:
        HTTPException: 400 for a profile that does not exist.
    """
    if profile_id and profile_id not in state.collaboration_profiles:
        raise HTTPException(status_code=400, detail="The collaboration profile named does not exist.")


def _with_status(app: InstalledApp) -> InstalledAppWithStatus:
    """Attach image metadata to an installed app."""
    metadata = state.image_metadata.get(app.provider_config.image, {})
    return InstalledAppWithStatus(
        **app.model_dump(),
        image_sha=metadata.get("sha"),
        last_checked_at=metadata.get("last_checked_at"),
        baked=app.id in state.bake_recipes,
        held_by=bakery.held_by(app.id),
        pull_status=state.pull_status.get(app.provider_config.image),
    )


@router.get("/apps/installed", response_model=list[InstalledAppWithStatus])
async def list_installed_apps() -> list[InstalledAppWithStatus]:
    """List installed apps with image status."""
    apps = [_with_status(app) for app in state.installed_apps.values()]
    return sorted(apps, key=lambda a: a.name.lower())


@router.post("/apps/installed", response_model=InstalledApp, status_code=201)
async def install_app(decrypted_body: dict[str, Any] = Depends(get_decrypted_request_body)) -> InstalledApp:
    """Install an app from a store entry sent by the admin UI."""
    try:
        app = InstalledApp(**decrypted_body)
    except ValidationError as exc:
        raise HTTPException(status_code=422, detail=str(exc)) from exc
    if app.id in state.installed_records:
        raise HTTPException(status_code=409, detail="App with this ID already exists.")
    app.browser_policy = _known_browser_policy(app.browser_policy)
    app.logo = _save_logo(app.id, app.logo) or ""
    record = config_store.record_from_app(app)
    resolved = config_store.set_record(record)
    await config_store.save_installed_apps()
    if not resolved:
        raise HTTPException(status_code=422, detail="Application could not be resolved against its store.")
    asyncio.create_task(pull_and_cache_image(resolved.provider_config.image))
    return resolved


@router.put("/apps/installed/{app_id}", response_model=InstalledApp)
async def update_installed_app(
    app_id: str, decrypted_body: dict[str, Any] = Depends(get_decrypted_request_body)
) -> InstalledApp:
    """Replace an installed app with a full definition."""
    try:
        app_update = InstalledApp(**decrypted_body)
    except ValidationError as exc:
        raise HTTPException(status_code=422, detail=str(exc)) from exc
    if app_id not in state.installed_records:
        raise HTTPException(status_code=404, detail="Installed app not found.")
    if app_id != app_update.id:
        raise HTTPException(status_code=400, detail="App ID in path does not match body.")

    app_update.browser_policy = _known_browser_policy(app_update.browser_policy)
    app_update.logo = _save_logo(app_id, app_update.logo) or ""
    provider_config = app_update.provider_config
    if provider_config.custom_autostart_script_b64 == "":
        provider_config.custom_autostart_script_b64 = None
    if provider_config.custom_autostart_wayland_script_b64 == "":
        provider_config.custom_autostart_wayland_script_b64 = None

    old_app = state.installed_apps.get(app_id)
    old_image = old_app.provider_config.image if old_app else None
    record = config_store.record_from_app(app_update, state.installed_records[app_id])
    resolved = config_store.set_record(record)
    await config_store.save_installed_apps()
    if not resolved:
        raise HTTPException(status_code=422, detail="Application could not be resolved against its store.")
    app_icons.forget(app_id, resolved.logo)
    if old_image != resolved.provider_config.image:
        asyncio.create_task(pull_and_cache_image(resolved.provider_config.image))
    return resolved


@router.patch("/apps/installed/{app_id}", response_model=InstalledApp)
async def patch_installed_app(
    app_id: str, decrypted_body: dict[str, Any] = Depends(get_decrypted_request_body)
) -> InstalledApp:
    """Partially update an installed app.

    Record fields (`users`, `groups`, `app_template`, `browser_policy`,
    `auto_update`, `home_directories`) are applied directly; any other `InstalledApp`
    field is merged into the record's overrides.
    """
    record = state.installed_records.get(app_id)
    if not record:
        raise HTTPException(status_code=404, detail="Installed app not found.")
    if not isinstance(decrypted_body, dict) or not decrypted_body:
        raise HTTPException(status_code=422, detail="Request body must be a non-empty object.")

    patch = dict(decrypted_body)
    if "logo" in patch:
        patch["logo"] = _save_logo(app_id, patch["logo"])
    if isinstance(patch.get("provider_config"), dict):
        _normalise_scripts(patch["provider_config"])
    if "browser_policy" in patch:
        patch["browser_policy"] = _known_browser_policy(patch["browser_policy"])

    old_app = state.installed_apps.get(app_id)
    old_image = old_app.provider_config.image if old_app else None
    updated = config_store.apply_partial_update(record, patch)
    resolved = config_store.set_record(updated)
    await config_store.save_installed_apps()
    if not resolved:
        raise HTTPException(status_code=422, detail="Application could not be resolved against its store.")
    app_icons.forget(app_id, resolved.logo)
    if old_image != resolved.provider_config.image:
        asyncio.create_task(pull_and_cache_image(resolved.provider_config.image))
    return resolved


@router.delete("/apps/installed/{app_id}", status_code=204)
async def delete_installed_app(app_id: str) -> Response:
    """Uninstall an app with its uploaded icon and what it was baked from (and purge a meta-app's home template); its Bakery recipe stays.

    Raises:
        HTTPException: 409 while a baked application, or a meta-app of a baked one, is built on it.
    """
    record = state.installed_records.get(app_id)
    if not record:
        raise HTTPException(status_code=404, detail="Installed app not found.")
    held_by = bakery.held_by(app_id)
    if held_by:
        raise HTTPException(status_code=409, detail=f"{', '.join(held_by)} are built on this application. Delete them first.")

    if record.is_meta_app:
        template_dir = None
        if record.home_template_name:
            # Resolved and held under the templates' folder here, beside the removal it guards.
            templates_root = os.path.realpath(settings.home_templates_path)
            template_dir = os.path.realpath(os.path.join(templates_root, os.path.basename(record.home_template_name)))
            if not template_dir.startswith(templates_root + os.sep):
                raise HTTPException(status_code=400, detail="Invalid home template.")
        if template_dir and os.path.isdir(template_dir):
            try:
                safe_rmtree(template_dir)
                logger.info("Purged home template directory for meta-app %s", app_id)
            except (OSError, HTTPException) as exc:
                logger.error("Failed to purge home template for meta-app %s: %s", app_id, exc)

    config_store.remove_record(app_id)
    await config_store.save_installed_apps()
    await bakery.forget(app_id)
    app_icons.forget(app_id)
    return Response(status_code=204)


@router.post("/apps/installed/{app_id}/check_update", response_model=ImageUpdateCheckResponse)
async def check_app_update(app_id: str) -> ImageUpdateCheckResponse:
    """Compare the local image digest with the registry."""
    app = state.installed_apps.get(app_id)
    if not app:
        raise HTTPException(status_code=404, detail="Installed app not found.")
    image_name = app.provider_config.image
    provider = get_provider()
    local_info = await provider.get_local_image_info(image_name)
    remote_digest = await provider.get_remote_image_digest(image_name)
    if not remote_digest:
        raise HTTPException(
            status_code=502,
            detail=f"Could not retrieve update information for {image_name} from its registry.",
        )
    local_digests = local_info.get("digests", []) if local_info else []
    return ImageUpdateCheckResponse(
        current_sha=local_info["short_id"] if local_info else None,
        update_available=not any(remote_digest in digest for digest in local_digests),
    )


@router.post("/apps/installed/{app_id}/pull_latest", response_model=ImagePullResponse)
async def pull_latest_app_image(app_id: str) -> ImagePullResponse:
    """Pull the latest image of an app, refresh its autostart cache, and bake the recipes built on it."""
    app = state.installed_apps.get(app_id)
    if not app:
        raise HTTPException(status_code=404, detail="Installed app not found.")
    image_name = app.provider_config.image
    try:
        await get_provider().pull_image(image_name)
        await config_store.refresh_autostart_for_app(app)
        await get_and_cache_image_metadata(image_name, force_refresh=True)
        await webclient.export_quietly(image_name)
        await bakery.base_pulled(image_name)
        return ImagePullResponse(
            status="success", new_sha=state.image_metadata.get(image_name, {}).get("sha")
        )
    except Exception as exc:  # noqa: BLE001
        logger.error("Error pulling image for app %s: %s", app_id, exc)
        raise HTTPException(status_code=500, detail=f"Failed to pull image: {exc}") from exc


@router.post("/apps/meta", response_model=InstalledApp, status_code=201)
async def create_meta_app(decrypted_body: dict[str, Any] = Depends(get_decrypted_request_body)) -> InstalledApp:
    """Create a meta-app: a copy of an installed app, or of a baked one, with its own home template.

    One made from a baked application runs that application's baked image (`bakery.recipe_for`).
    """
    try:
        req = CreateMetaAppRequest(**decrypted_body)
    except ValidationError as exc:
        raise HTTPException(status_code=422, detail=str(exc)) from exc
    base_record = state.installed_records.get(req.base_app_id)
    base_app = state.installed_apps.get(req.base_app_id)
    if not base_record or not base_app:
        raise HTTPException(
            status_code=404, detail=f"Base application with ID '{req.base_app_id}' not found."
        )
    if base_record.is_meta_app and req.base_app_id not in state.bake_recipes:
        raise HTTPException(
            status_code=400, detail="A meta-app is made from an installed application or a baked one, not from another meta-app."
        )

    new_app_id = str(uuid.uuid4())
    home_template_name = f"meta_{new_app_id}"
    try:
        template_dir = os.path.join(settings.home_templates_path, home_template_name)
        os.makedirs(os.path.join(template_dir, "Desktop", "files"), exist_ok=True, mode=0o755)
        os.chmod(template_dir, 0o700)
        logo_url = _save_logo(new_app_id, req.logo or base_app.logo) or ""

        overrides = config_store.deep_merge(
            base_record.overrides,
            {
                "name": req.name,
                "logo": logo_url,
                "provider_config": {
                    "custom_autostart_script_b64": req.custom_autostart_script_b64,
                    "custom_autostart_wayland_script_b64": req.custom_autostart_wayland_script_b64,
                },
            },
        )
        record = InstalledAppRecord(
            id=new_app_id,
            source=base_record.source,
            source_app_id=base_record.source_app_id,
            app_template=base_record.app_template,
            browser_policy=base_record.browser_policy,
            users=req.users,
            groups=req.groups,
            auto_update=False,
            home_directories=base_record.home_directories,
            is_meta_app=True,
            base_app_id=req.base_app_id,
            home_template_name=home_template_name,
            overrides=overrides,
        )
        resolved = config_store.set_record(record)
        await config_store.save_installed_apps()
        if not resolved:
            raise HTTPException(status_code=422, detail="Meta app could not be resolved.")
        return resolved
    except HTTPException:
        raise
    except Exception as exc:  # noqa: BLE001
        logger.error("Error creating meta app: %s", exc)
        raise HTTPException(
            status_code=500, detail="Internal server error while creating meta app."
        ) from exc


def _lab_session(username: str) -> tuple[str, dict[str, Any]] | None:
    """Return the App Laboratory session an administrator has open on this node, if any."""
    for session_id, data in state.sessions.items():
        if data.get("lab") and data.get("username") == username:
            return session_id, data
    return None


@router.get("/lab")
async def lab_session(auth_user: dict[str, Any] = Depends(verify_admin)) -> dict[str, Any]:
    """Return the caller's open App Laboratory session, which no session list shows.

    Returns:
        `{"session": null}`, or the session with `app_id`, `app_name`,
        `session_id`, `session_url`, and `created_at`.
    """
    found = _lab_session(auth_user["username"])
    if not found:
        return {"session": None}
    return {"session": session_info(found[0], found[1]).model_dump()}


def _measure(path: str) -> dict[str, int]:
    """Return the file count and size of a directory."""
    files = size = 0
    for directory, _subdirs, names in os.walk(path):
        for name in names:
            try:
                size += os.lstat(os.path.join(directory, name)).st_size
                files += 1
            except OSError:
                continue
    return {"files": files, "bytes": size}


@router.delete("/lab")
async def close_lab_session(progress_id: str = "", auth_user: dict[str, Any] = Depends(verify_admin)) -> dict[str, Any]:
    """Stop the caller's App Laboratory session, which keeps what it changed as the meta-app's template.

    With `progress_id`, a UUID the client chose, the closing reports its
    stages to `GET /api/launch/progress/{progress_id}`: `stopping` the
    session, then `saving`, which measures the template, then `ready` with
    the template's `files` and `bytes`.

    Returns:
        `{"files": n, "bytes": n}` of the template kept, zeros when no
        session was open.
    """
    progress.begin(progress_id, auth_user["username"])
    found = _lab_session(auth_user["username"])
    kept = {"files": 0, "bytes": 0}
    if found:
        progress.step("stopping", app=found[1].get("app_name"))
        await stop_session(found[0])
        template = found[1].get("host_mount_path") or ""
        if os.path.isdir(template):
            progress.step("saving", app=found[1].get("app_name"))
            kept = await asyncio.to_thread(_measure, template)
    progress.finish(kept)
    return kept


@router.post("/launch/meta_customize", response_model=LaunchResponse, dependencies=[Depends(routing.follow_launch)])
async def launch_meta_for_customization(
    decrypted_body: dict[str, Any] = Depends(get_decrypted_request_body),
    auth_user: dict[str, Any] = Depends(verify_admin),
) -> dict[str, str]:
    """Launch a meta-app with its home template mounted read-write.

    An administrator of a web sign-in has one such session at a time: a
    second is refused with 409 until the first is closed.
    """
    try:
        req = LaunchMetaCustomizeRequest(**decrypted_body)
    except ValidationError as exc:
        raise HTTPException(status_code=422, detail=f"Invalid request body: {exc}") from exc
    # A key-file client frames its customization session and tracks it itself, as it always has.
    open_already = _lab_session(auth_user["username"]) if auth_user.get("via") != "key" else None
    if open_already:
        raise HTTPException(
            status_code=409,
            detail=f"An App Laboratory session for '{open_already[1].get('app_name')}' is open. Close it before starting another.",
        )
    app = state.installed_apps.get(req.application_id)
    if not app or not app.is_meta_app or not app.home_template_name:
        raise HTTPException(
            status_code=400, detail="This endpoint is only for customizing meta applications."
        )
    template_path = os.path.join(settings.home_templates_path, app.home_template_name)
    return await launch_application(
        application_id=req.application_id,
        username=auth_user["username"],
        effective_settings=auth_user["effective_settings"],
        home_name=None,
        env_vars={},
        language=req.language,
        selected_gpu=req.selected_gpu,
        forced_rw_mount=template_path,
        wayland_mode=req.wayland_mode,
        timezone=req.timezone,
        auth_user=auth_user,
    )


# --- Templates -------------------------------------------------------------


def _run_option_settings(template_settings: dict[str, Any]) -> dict[str, str]:
    """A template's `DOCKER_*` and `KUBERNETES_*` settings, as text.

    They become container run options (privileged mode, devices, namespaces, binds)
    or the pod template a session starts from, and so carry authority over the
    Docker host or the namespace. Text, since a hand-edited template may hold them
    as YAML booleans or numbers.
    """
    return {
        key: ("true" if value is True else "false" if value is False else str(value))
        for key, value in template_settings.items()
        if key.startswith(RUN_OPTION_PREFIXES)
    }


def _identity_settings(template_settings: dict[str, Any]) -> dict[str, str]:
    """A template's settings that name the session's identity (`RESERVED_ENV`), as text."""
    return {key: str(value) for key, value in template_settings.items() if key in RESERVED_ENV}


def _init_settings(template_settings: dict[str, Any]) -> dict[str, str]:
    """A template's variables that the image's init, the loader, or a shell runs or reads code from, as text.

    They are the ones a store may not set either (`config_store.store_env_allowed`):
    code as root in every session of the template.
    """
    return {
        key: str(value)
        for key, value in template_settings.items()
        if not config_store.store_env_allowed(key) and key not in RESERVED_ENV and not key.startswith(RUN_OPTION_PREFIXES)
    }


def editor_settings(stored: dict[str, Any], submitted: dict[str, Any]) -> dict[str, Any]:
    """Return the settings a template editor who is not an administrator may save.

    The stored template's `DOCKER_*` and `KUBERNETES_*` run options, identity
    variables, and the variables that run code as the container starts
    (`_init_settings`) stay as they are: one left out keeps its value, and
    one added or changed is refused.

    Raises:
        HTTPException: 403 for a changed run option, identity setting, or such a variable.
    """
    kept = _run_option_settings(stored)
    if any(kept.get(key) != value for key, value in _run_option_settings(submitted).items()):
        raise HTTPException(
            status_code=403, detail="Only an administrator can change a template's Docker or Kubernetes settings."
        )
    identity = _identity_settings(stored)
    if any(identity.get(key) != value for key, value in _identity_settings(submitted).items()):
        raise HTTPException(
            status_code=403,
            detail="Only an administrator can set a session's user, password, or Selkies tokens in a template.",
        )
    init = _init_settings(stored)
    refused = sorted(key for key, value in _init_settings(submitted).items() if init.get(key) != value)
    if refused:
        raise HTTPException(
            status_code=403,
            detail=f"Only an administrator can set {', '.join(refused)} in a template: the container runs it as it starts.",
        )
    return {**submitted, **kept, **identity, **init}


def keep_limits(stored: dict[str, Any], template: AppTemplate, administrator: bool) -> None:
    """Fill in the session limits a submitted template leaves out, and hold an editor who is not an administrator to them.

    A limit left out of the submission keeps its stored value, so a client
    that knows no limits keeps them. An editor who is not an administrator
    changes none: they take the place of the editor's own limits in the
    sessions of the template.

    Args:
        stored: The template as stored, or `{}` for a new one.
        template: The template submitted, whose limits are filled in.
        administrator: Whether the editor is an administrator.

    Raises:
        HTTPException: 403 for a limit an editor who is not an administrator changed.
    """
    kept = config_store.template_limits(stored)
    for name in TEMPLATE_LIMITS:
        if name not in template.model_fields_set:
            setattr(template, name, kept.get(name))
        elif not administrator and getattr(template, name) != kept.get(name):
            raise HTTPException(status_code=403, detail="Only an administrator can change a template's session limits.")


@template_router.get("/apps/templates", response_model=list[AppTemplate])
async def get_app_templates() -> list[dict[str, Any]]:
    """List app templates."""
    return sorted(state.app_templates.values(), key=lambda t: t["name"])


@template_router.post("/apps/templates", response_model=AppTemplate, status_code=201)
async def save_app_template(
    decrypted_body: dict[str, Any] = Depends(get_decrypted_request_body),
    user: dict[str, Any] = Depends(verify_template_editor),
) -> AppTemplate:
    """Create or replace a template.

    A template editor who is not an administrator keeps the template's `DOCKER_*`
    and `KUBERNETES_*` settings and the session's identity variables as they are
    (`editor_settings`) and its session limits (`keep_limits`); a limit the
    request leaves out keeps its value for anyone. A PodTemplate the template
    names must be a valid name.
    """
    try:
        template = AppTemplate(**decrypted_body)
    except ValidationError as exc:
        raise HTTPException(status_code=422, detail=str(exc)) from exc
    _require_safe_name(template.name, "template")
    pod_template = str(template.settings.get(POD_TEMPLATE_SETTING) or "").strip()
    if pod_template and not valid_pod_template_name(pod_template):
        raise HTTPException(
            status_code=422,
            detail=f"'{pod_template}' is not a PodTemplate name: lowercase letters, digits, '-' and '.'.",
        )
    if not user.get("is_admin"):
        template.settings = editor_settings(state.app_templates.get(template.name, {}).get("settings", {}), template.settings)
    keep_limits(state.app_templates.get(template.name, {}), template, bool(user.get("is_admin")))
    overlay = str(template.settings.get(POD_OVERLAY_SETTING) or "")
    if overlay != str(state.app_templates.get(template.name, {}).get("settings", {}).get(POD_OVERLAY_SETTING) or ""):
        try:
            pod_overlays.parse_overlay(overlay, POD_OVERLAY_SETTING)
        except ValueError as exc:
            raise HTTPException(status_code=422, detail=f"The Kubernetes pod overlay is refused: {exc}") from exc
    try:
        await config_store.save_app_template(template)
    except FileExistsError as exc:
        raise HTTPException(
            status_code=409, detail=f"The template '{exc.args[0]}' is stored under that name; choose another."
        ) from exc
    except OSError as exc:
        logger.error("Error saving app template: %s", exc)
        raise HTTPException(
            status_code=500, detail="Internal server error while saving template."
        ) from exc
    return template


@template_router.delete("/apps/templates/{template_name}", status_code=204)
async def delete_app_template(
    template_name: str, user: dict[str, Any] = Depends(verify_template_editor)
) -> Response:
    """Delete a user template; one with settings or limits an editor may not change only as an administrator."""
    _require_safe_name(template_name, "template")
    record = state.app_templates.get(template_name, {})
    stored = record.get("settings", {})
    limited = config_store.template_limits(record)
    if not user.get("is_admin") and (_run_option_settings(stored) or _identity_settings(stored) or _init_settings(stored) or limited):
        raise HTTPException(
            status_code=403, detail="Only an administrator can delete a template with settings only an administrator sets."
        )
    try:
        config_store.delete_app_template(template_name)
    except PermissionError as exc:
        raise HTTPException(
            status_code=403,
            detail=(
                f"Cannot delete the default template '{template_name}'. You can override it by "
                "creating a new template with the same name."
            ),
        ) from exc
    except FileNotFoundError as exc:
        raise HTTPException(status_code=404, detail=f"Template '{template_name}' not found.") from exc
    except OSError as exc:
        logger.error("Error deleting template '%s': %s", template_name, exc)
        raise HTTPException(status_code=500, detail="Failed to delete template file.") from exc
    return Response(status_code=204)


# --- Sessions --------------------------------------------------------------


@router.get("/sessions", response_model=list[UserSessionList])
async def get_all_sessions(request: Request, user: dict[str, Any] = Depends(verify_admin)) -> list[UserSessionList]:
    """List every session on every node grouped by user."""
    by_user: dict[str, list] = defaultdict(list)
    for sid, data in state.sessions.items():
        if not data.get("lab"):
            by_user[data.get("username", "unknown")].append(session_info(sid, data, for_owner=False))
    for answer in await routing.gather(request, user):
        for entry in answer:
            by_user[entry["username"]].extend(ActiveSessionInfo(**item) for item in entry["sessions"])
    response = [
        UserSessionList(username=name, sessions=sorted(items, key=lambda s: s.created_at, reverse=True))
        for name, items in by_user.items()
    ]
    return sorted(response, key=lambda u: u.username)


@router.delete("/sessions/{session_id}", status_code=204, dependencies=[Depends(routing.session_node)])
async def stop_any_session(session_id: str) -> Response:
    """Stop any user's session."""
    if session_id not in state.sessions:
        raise HTTPException(status_code=404, detail="Session not found.")
    await stop_session(session_id)
    return Response(status_code=204)


# --- Admins, users, groups -------------------------------------------------


@router.post("/admins", response_model=CreateUserResponse, status_code=201)
async def create_admin(decrypted_body: dict[str, Any] = Depends(get_decrypted_request_body)) -> dict[str, Any]:
    """Create a key-file administrator; refused where key files are off, since administrators then come from the provider."""
    if not settings.legacy_auth:
        raise HTTPException(
            status_code=400,
            detail="Key-file clients are off: administrators come from the identity provider's group or a group's Administrator switch.",
        )
    try:
        req = CreateAdminRequest(**decrypted_body)
        user, private_key = user_manager.create_admin(req.username, req.public_key)
        return {"user": user, "private_key": private_key}
    except ValueError as exc:
        raise HTTPException(status_code=409, detail=str(exc)) from exc
    except ValidationError as exc:
        raise HTTPException(status_code=422, detail=f"Invalid request body: {exc}") from exc


@router.delete("/admins/{username}", status_code=204)
async def delete_admin(username: str) -> Response:
    """Delete an administrator."""
    try:
        user_manager.delete_admin(username)
        await cluster.forget_user(username)
        await asyncio.to_thread(application_keys.revoke_all, username)
        return Response(status_code=204)
    except ValueError as exc:
        if "cannot be deleted" in str(exc).lower():
            raise HTTPException(status_code=403, detail=str(exc)) from exc
        raise HTTPException(status_code=404, detail=str(exc)) from exc


@router.post("/users", response_model=CreateUserResponse, status_code=201)
async def create_user(decrypted_body: dict[str, Any] = Depends(get_decrypted_request_body)) -> dict[str, Any]:
    """Create a user; with key files off, a sign-in-only user, whatever key the request carries."""
    try:
        req = CreateUserRequest(**decrypted_body)
        _require_collaboration_profile(req.settings.collaboration_profile)
        user, private_key = user_manager.create_user(
            req.username, req.public_key if settings.legacy_auth else "", req.settings.model_dump()
        )
        return {"user": user, "private_key": private_key}
    except ValueError as exc:
        raise HTTPException(status_code=409, detail=str(exc)) from exc
    except ValidationError as exc:
        raise HTTPException(status_code=422, detail=f"Invalid request body: {exc}") from exc


@router.put("/users/{username}", response_model=User)
async def update_user(
    username: str, decrypted_body: dict[str, Any] = Depends(get_decrypted_request_body)
) -> dict[str, Any]:
    """Replace a user's settings."""
    try:
        req = UpdateUserRequest(**decrypted_body)
        _require_collaboration_profile(req.settings.collaboration_profile)
        user_manager.update_user_settings(username, req.settings.model_dump())
        return user_manager.get_user(username)
    except ValueError as exc:
        raise HTTPException(status_code=404, detail=str(exc)) from exc
    except ValidationError as exc:
        raise HTTPException(status_code=422, detail=f"Invalid request body: {exc}") from exc


@router.post("/users/{username}/approve", response_model=User)
async def approve_user(username: str, decrypted_body: dict[str, Any] = Depends(get_decrypted_request_body)) -> dict[str, Any]:
    """Let a held user in, placed in the groups the body names; none leaves them in `default`."""
    try:
        req = ApproveUserRequest(**decrypted_body)
        return user_manager.approve(username, req.groups)
    except ValueError as exc:
        raise HTTPException(status_code=404, detail=str(exc)) from exc
    except ValidationError as exc:
        raise HTTPException(status_code=422, detail=f"Invalid request body: {exc}") from exc


@router.delete("/users/{username}", status_code=204)
async def delete_user(username: str) -> Response:
    """Delete a user and their storage."""
    try:
        user_manager.delete_user(username)
        await cluster.forget_user(username)
        await sso.end_sign_ins_of(username)
        await asyncio.to_thread(application_keys.revoke_all, username)
        # What else the user had: running sessions, unfinished uploads, public shares.
        for session_id, session in list(state.sessions.items()):
            if session.get("username") == username:
                await stop_session(session_id)
        await asyncio.to_thread(shutil.rmtree, uploads.user_upload_root(username), True)
        await shares.forget_owner(username)
        await asyncio.to_thread(filesync.forget, username)
        return Response(status_code=204)
    except ValueError as exc:
        raise HTTPException(status_code=404, detail=str(exc)) from exc


def _require_storage_user(username: str) -> None:
    """Ensure a user exists and has persistent storage enabled."""
    if not user_manager.get_user(username):
        raise HTTPException(status_code=404, detail=f"User '{username}' not found.")
    if not user_manager.get_effective_settings(username).get("persistent_storage", False):
        raise HTTPException(status_code=403, detail="Persistent storage is disabled for this user.")


def _require_admin_user(username: str) -> None:
    """Ensure `username` is an administrator."""
    user = user_manager.get_user(username)
    if not user or not user.get("is_admin"):
        raise HTTPException(status_code=404, detail=f"Admin '{username}' not found.")


@router.get("/users/{username}/homedirs", response_model=HomeDirectoryList)
async def list_user_home_dirs(username: str) -> dict[str, list[str]]:
    """List a user's home directories."""
    _require_storage_user(username)
    return {"home_dirs": routing.homes_of(username)}


@router.post("/users/{username}/homedirs", status_code=201, dependencies=[Depends(routing.new_home_node)])
async def create_user_home_dir(
    username: str, decrypted_body: dict[str, Any] = Depends(get_decrypted_request_body)
) -> dict[str, str]:
    """Create a home directory for a user."""
    _require_storage_user(username)
    try:
        req = HomeDirectoryCreate(**decrypted_body)
        if cluster.node_of_home(username, req.home_name):
            raise ValueError(f"Home directory '{req.home_name}' already exists for user '{username}'.")
        user_manager.create_home_dir(username, req.home_name)
        cluster.record_home(username, req.home_name, cluster.NODE_ID)
        return {"status": "success"}
    except ValueError as exc:
        raise HTTPException(status_code=409, detail=str(exc)) from exc
    except ValidationError as exc:
        raise HTTPException(status_code=422, detail=f"Invalid request body: {exc}") from exc


@router.delete(
    "/users/{username}/homedirs/{home_name}", status_code=204, dependencies=[Depends(routing.home_node)]
)
async def delete_user_home_dir(username: str, home_name: str) -> Response:
    """Delete a user's home directory."""
    _require_storage_user(username)
    try:
        user_manager.delete_home_dir(username, home_name)
        cluster.record_home(username, home_name, None)
        return Response(status_code=204)
    except ValueError as exc:
        raise HTTPException(status_code=404, detail=str(exc)) from exc


@router.get("/admins/{username}/homedirs", response_model=HomeDirectoryList)
async def list_admin_home_dirs(username: str) -> dict[str, list[str]]:
    """List an administrator's home directories."""
    _require_admin_user(username)
    return {"home_dirs": routing.homes_of(username)}


@router.post("/admins/{username}/homedirs", status_code=201, dependencies=[Depends(routing.new_home_node)])
async def create_admin_home_dir(
    username: str, decrypted_body: dict[str, Any] = Depends(get_decrypted_request_body)
) -> dict[str, str]:
    """Create a home directory for an administrator."""
    _require_admin_user(username)
    try:
        req = HomeDirectoryCreate(**decrypted_body)
        if cluster.node_of_home(username, req.home_name):
            raise ValueError(f"Home directory '{req.home_name}' already exists for user '{username}'.")
        user_manager.create_home_dir(username, req.home_name)
        cluster.record_home(username, req.home_name, cluster.NODE_ID)
        return {"status": "success"}
    except ValueError as exc:
        raise HTTPException(status_code=409, detail=str(exc)) from exc
    except ValidationError as exc:
        raise HTTPException(status_code=422, detail=f"Invalid request body: {exc}") from exc


@router.delete(
    "/admins/{username}/homedirs/{home_name}", status_code=204, dependencies=[Depends(routing.home_node)]
)
async def delete_admin_home_dir(username: str, home_name: str) -> Response:
    """Delete an administrator's home directory."""
    _require_admin_user(username)
    try:
        user_manager.delete_home_dir(username, home_name)
        cluster.record_home(username, home_name, None)
        return Response(status_code=204)
    except ValueError as exc:
        raise HTTPException(status_code=404, detail=str(exc)) from exc


@router.post("/groups", response_model=Group, status_code=201)
async def create_group(decrypted_body: dict[str, Any] = Depends(get_decrypted_request_body)) -> dict[str, Any]:
    """Create a group."""
    try:
        req = CreateGroupRequest(**decrypted_body)
    except ValidationError as exc:
        raise HTTPException(status_code=422, detail=f"Invalid request body: {exc}") from exc
    if req.name in user_manager.GROUP_DATA:
        raise HTTPException(status_code=409, detail=f"Group '{req.name}' already exists.")
    _require_collaboration_profile(req.settings.collaboration_profile)
    try:
        user_manager.write_group_file(req.name, req.settings.model_dump())
    except ValueError as exc:
        raise HTTPException(status_code=409, detail=str(exc)) from exc
    return user_manager.GROUP_DATA.get(req.name)


@router.put("/groups/{group_name}", response_model=Group)
async def update_group(
    group_name: str, decrypted_body: dict[str, Any] = Depends(get_decrypted_request_body)
) -> dict[str, Any]:
    """Replace a group's settings; `default` has none to replace."""
    try:
        req = UpdateGroupRequest(**decrypted_body)
    except ValidationError as exc:
        raise HTTPException(status_code=422, detail=f"Invalid request body: {exc}") from exc
    if group_name == user_manager.DEFAULT_GROUP:
        raise HTTPException(status_code=409, detail=f"'{group_name}' is built in.")
    if group_name not in user_manager.GROUP_DATA:
        raise HTTPException(status_code=404, detail=f"Group '{group_name}' not found.")
    _require_collaboration_profile(req.settings.collaboration_profile)
    user_manager.write_group_file(group_name, req.settings.model_dump())
    return user_manager.GROUP_DATA.get(group_name)


@router.delete("/groups/{group_name}", status_code=204)
async def delete_group(group_name: str) -> Response:
    """Delete a group; `default` cannot be."""
    if group_name == user_manager.DEFAULT_GROUP:
        raise HTTPException(status_code=409, detail=f"'{group_name}' is built in.")
    try:
        user_manager.delete_group(group_name)
        return Response(status_code=204)
    except ValueError as exc:
        raise HTTPException(status_code=404, detail=str(exc)) from exc
