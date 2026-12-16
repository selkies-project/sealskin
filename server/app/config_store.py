"""Loading, saving, and resolving the YAML configuration.

Installed applications are stored as *references plus overrides*: the record
names the store and the store app id, and `overrides` holds only the fields
the administrator changed. `resolve_app` merges the processed store entry
with those overrides to produce the `InstalledApp` the rest
of the server works with. Store updates therefore apply automatically after
every cache refresh, and the file stays small enough to edit by hand.
"""

from __future__ import annotations

import asyncio
import base64
import copy
import json
import logging
import os
import re
from typing import Any

import httpx
import yaml
from pydantic import TypeAdapter, ValidationError

from . import logos, persistence, registries
from .fsutil import resolve_within, safe_join
from .models import (
    RECORD_FIELDS,
    TEMPLATE_LIMITS,
    AppStore,
    AppTemplate,
    InstalledApp,
    InstalledAppRecord,
    PublicShareMetadata,
)
from .settings import settings
from .state import state

logger = logging.getLogger(__name__)

SAFE_NAME_RE = re.compile(r"^[A-Za-z0-9 _.-]+$")
STORE_ENTRY_FIELDS: tuple[str, ...] = ("name", "logo", "url", "provider", "provider_config")


def is_safe_name(name: str) -> bool:
    """Tell whether a store or template name is safe to use in a file path.

    Args:
        name: Name supplied by an administrator.

    Returns:
        `True` when the name only contains letters, digits, spaces, `_`,
        `.`, and `-` and does not reduce to `.` or `..`.
    """
    return bool(name) and bool(SAFE_NAME_RE.fullmatch(name)) and name.strip(". ") != ""


def deep_merge(base: dict[str, Any], overrides: dict[str, Any]) -> dict[str, Any]:
    """Recursively merge `overrides` into a copy of `base`.

    Dictionaries are merged key by key; lists and scalars in `overrides`
    replace the base value.

    Args:
        base: Base dictionary (not modified).
        overrides: Values that win.

    Returns:
        A new merged dictionary.
    """
    result = copy.deepcopy(base)
    for key, value in overrides.items():
        if isinstance(value, dict) and isinstance(result.get(key), dict):
            result[key] = deep_merge(result[key], value)
        else:
            result[key] = copy.deepcopy(value)
    return result


def diff_overrides(full: dict[str, Any], base: dict[str, Any]) -> dict[str, Any]:
    """Return the subset of `full` that differs from `base`.

    Nested dictionaries are compared recursively so an override only records
    the leaves that changed.

    Args:
        full: Complete desired values.
        base: Reference values (the store entry).

    Returns:
        A dictionary suitable for `InstalledAppRecord.overrides`.
    """
    result: dict[str, Any] = {}
    for key, value in full.items():
        if key not in base:
            if value is not None and value != [] and value != {}:
                result[key] = copy.deepcopy(value)
            continue
        base_value = base[key]
        if isinstance(value, dict) and isinstance(base_value, dict):
            nested = diff_overrides(value, base_value)
            if nested:
                result[key] = nested
        elif value != base_value:
            result[key] = copy.deepcopy(value)
    return result


# ---------------------------------------------------------------------------
# App stores and their caches
# ---------------------------------------------------------------------------


def ensure_config_dir() -> None:
    """Create the configuration directories if they do not exist."""
    os.makedirs(os.path.dirname(settings.installed_apps_path), exist_ok=True)
    os.makedirs(settings.app_templates_path, exist_ok=True)
    os.makedirs(settings.app_store_cache_path, exist_ok=True)
    os.makedirs(settings.autostart_cache_path, exist_ok=True)


def load_app_stores() -> None:
    """Load `app_stores.yml` into `state.app_stores`.

    A default store pointing at the LinuxServer catalogue is written when the
    file does not exist.
    """
    ensure_config_dir()
    try:
        stores_data = persistence.read_yaml(settings.app_stores_path)
        if stores_data is None:
            state.app_stores = [AppStore(name="SealSkin Apps", url=settings.app_resource_path)]
            save_app_stores_sync()
        else:
            stores: list[AppStore] = []
            for raw in stores_data or []:
                try:
                    store = AppStore(**raw)
                except (ValidationError, TypeError) as exc:
                    logger.error("Skipping invalid app store entry %r: %s", raw, exc)
                    continue
                if not is_safe_name(store.name):
                    logger.error("Skipping app store with unsafe name %r.", store.name)
                    continue
                stores.append(store)
            state.app_stores = stores
        logger.info("Loaded %d app store(s).", len(state.app_stores))
    except (OSError, yaml.YAMLError) as exc:
        logger.error("Error loading app stores config: %s", exc)
        state.app_stores = []


def save_app_stores_sync() -> None:
    """Write `state.app_stores` to disk synchronously."""
    ensure_config_dir()
    try:
        persistence.write_yaml_sync(
            settings.app_stores_path, [store.model_dump() for store in state.app_stores]
        )
    except OSError as exc:
        logger.error("Failed to save app stores config: %s", exc)


async def save_app_stores() -> None:
    """Write `state.app_stores` to disk."""
    ensure_config_dir()
    try:
        await persistence.write_yaml(
            settings.app_stores_path, [store.model_dump() for store in state.app_stores]
        )
    except OSError as exc:
        logger.error("Failed to save app stores config: %s", exc)


def get_store(store_name: str) -> AppStore | None:
    """Return the configured store with the given name, if any."""
    return next((s for s in state.app_stores if s.name == store_name), None)


def forget_store_cache(store_name: str) -> None:
    """Delete a store's cached catalogue and the validators saved beside it, so the next fetch starts afresh."""
    cache_path = store_cache_file(store_name)
    for path in (cache_path, cache_path + ".meta"):
        try:
            os.remove(path)
        except FileNotFoundError:
            pass
        except OSError as exc:
            logger.warning("Could not delete %s: %s", path, exc)


async def repoint_store(store: AppStore, url: str) -> None:
    """Point a store at `url` and fetch its catalogue from there.

    The apps installed from the store keep resolving: where the new address cannot be fetched or
    does not hold a catalogue, the store keeps its address and its catalogue and the error is raised.
    """
    cache_path = store_cache_file(store.name)
    previous_url = store.url

    def read_previous() -> bytes | None:
        if not os.path.exists(cache_path):
            return None
        with open(cache_path, "rb") as handle:
            return handle.read()

    def restore_previous() -> None:
        if previous is None:
            if os.path.exists(cache_path):
                os.remove(cache_path)
        else:
            with open(cache_path, "wb") as handle:
                handle.write(previous)

    previous = await asyncio.to_thread(read_previous)
    store.url = url
    try:
        await fetch_store_apps(store, True)
    except Exception:
        store.url = previous_url
        await asyncio.to_thread(restore_previous)
        load_store_entries()
        resolve_all_apps()
        raise
    # The validators saved beside the catalogue belong to the old address
    try:
        os.remove(cache_path + ".meta")
    except FileNotFoundError:
        pass


def _read_text(path: str) -> str:
    """Return the text of a UTF-8 file."""
    with open(path, encoding="utf-8") as handle:
        return handle.read()


def _write_text(path: str, text: str) -> None:
    """Write `text` to a file as UTF-8, replacing what it held."""
    with open(path, "w", encoding="utf-8") as handle:
        handle.write(text)


def _read_json(path: str) -> Any:
    """Return the JSON document a UTF-8 file holds."""
    with open(path, encoding="utf-8") as handle:
        return json.load(handle)


def store_cache_file(store_name: str) -> str:
    """Return the cache file path of a store.

    Raises:
        ValueError: If the name would place the file outside the cache directory.
    """
    return safe_join(settings.app_store_cache_path, f"{store_name}.yml")


def _extract_apps(data: Any) -> list[dict[str, Any]]:
    """Return the app list from a parsed store document.

    Raises:
        ValueError: If the document is neither a list nor `{"apps": [...]}`.
    """
    if isinstance(data, dict) and "apps" in data:
        apps = list(data["apps"] or [])
    elif isinstance(data, list):
        apps = data
    else:
        raise ValueError("App store YAML has an invalid format.")
    # An app id names the app's autostart cache files: one that is not a plain name
    # (a path, `..`) never enters the catalog.
    kept = []
    for app in apps:
        app_id = app.get("id") if isinstance(app, dict) else None
        if app_id is not None and not (isinstance(app_id, str) and is_safe_name(app_id)):
            logger.warning("Skipping store app with unsafe id %r", app_id)
            continue
        kept.append(app)
    return kept


#: What a store's own `docker_overrides` may set: the container's resources and
#: runtime, nothing that reaches past it to the host (privileges, capabilities,
#: devices, bind mounts, the host's namespaces). An admin's overrides of an
#: installed app may still set anything.
STORE_DOCKER_KEYS = frozenset(
    {"shm_size", "mem_limit", "cpu_shares", "nano_cpus", "ulimits", "tmpfs", "dns", "extra_hosts", "environment", "security_opt"}
)
#: The `security_opt` entries a store may ask for: the container's own syscall and AppArmor
#: confinement lifted for apps that sandbox themselves (the default store's Steam and ScummVM).
STORE_SECURITY_OPTS = frozenset({"seccomp=unconfined", "apparmor=unconfined"})


#: Environment a store never sets: who the session runs as and how it is reached (`launch.RESERVED_ENV`),
#: and what the image's init or the loader would run as root.
STORE_ENV_DENIED = frozenset(
    {"SUBFOLDER", "PUID", "PGID", "CUSTOM_USER", "PASSWORD", "SELKIES_MASTER_TOKEN", "SELKIES_ALLOWED_ORIGINS"}
    | {"DOCKER_MODS", "BASH_ENV", "ENV", "PATH", "HOME", "IFS"}
)
STORE_ENV_DENIED_PREFIXES = ("S6_", "LD_", "FILE__")


def store_env_allowed(name: Any) -> bool:
    """Whether a store's app may set the environment variable `name` (see `STORE_ENV_DENIED`)."""
    return isinstance(name, str) and name not in STORE_ENV_DENIED and not name.startswith(STORE_ENV_DENIED_PREFIXES)


def store_docker_overrides(overrides: Any, app_id: Any) -> dict[str, Any]:
    """The part of a store app's `docker_overrides` a store may set (`STORE_DOCKER_KEYS`)."""
    if not isinstance(overrides, dict):
        return {}
    kept: dict[str, Any] = {}
    for key, value in overrides.items():
        if key == "security_opt":
            value = [o for o in value or [] if o in STORE_SECURITY_OPTS] if isinstance(value, list) else []
        if key == "environment":
            value = {k: v for k, v in value.items() if store_env_allowed(k)} if isinstance(value, dict) else {}
        if key in STORE_DOCKER_KEYS and value:
            kept[key] = value
    dropped = {k: v for k, v in overrides.items() if k not in kept}
    if isinstance(overrides.get("environment"), dict):
        denied = sorted(str(k) for k in overrides["environment"] if not store_env_allowed(k))
        if denied:
            dropped["environment"] = denied
    if "security_opt" in kept and kept["security_opt"] != overrides["security_opt"]:
        dropped["security_opt"] = [o for o in overrides["security_opt"] if o not in kept["security_opt"]]
    if dropped:
        logger.warning("Store app %r: ignoring docker_overrides only an admin may set: %s", app_id, dropped)
    return kept


def _read_cached_script_b64(store_name: str, app_id: str, suffix: str = "") -> str | None:
    """Return the cached autostart script of an app as base64, if present."""
    try:
        path = safe_join(settings.autostart_cache_path, os.path.basename(store_name), os.path.basename(f"{app_id}{suffix}"))
    except ValueError:
        logger.error("Refusing autostart cache lookup for unsafe name %r/%r", store_name, app_id)
        return None
    try:
        if os.path.exists(path) and os.path.getsize(path) > 0:
            with open(path, "rb") as handle:
                return base64.b64encode(handle.read()).decode("utf-8")
    except OSError as exc:
        logger.error("Failed to read autostart cache for %s%s: %s", app_id, suffix, exc)
    return None


def process_store_content(content: str, store_name: str) -> list[dict[str, Any]]:
    """Parse a store document into the entries the clients and resolver use.

    Cached autostart scripts are injected as base64 and nested extension lists
    are flattened, matching what the admin UI sends back at install time.

    Args:
        content: Raw YAML text of the store.
        store_name: Store name, used to locate the autostart cache.

    Returns:
        List of app dictionaries.

    Raises:
        yaml.YAMLError: If the document is not valid YAML.
        ValueError: If the document has an unexpected shape.
    """
    apps_list = _extract_apps(yaml.safe_load(content))
    processed: list[dict[str, Any]] = []
    for app in apps_list:
        if not isinstance(app, dict):
            continue
        app = copy.deepcopy(app)
        if isinstance(app.get("logo"), str):
            app["logo"] = logos.local(app["logo"])
        provider_config = app.setdefault("provider_config", {})
        if provider_config.get("docker_overrides"):
            provider_config["docker_overrides"] = store_docker_overrides(
                provider_config["docker_overrides"], app.get("id")
            )
        if provider_config.get("env"):
            listed = provider_config["env"] if isinstance(provider_config["env"], list) else []
            provider_config["env"] = [
                entry for entry in listed if isinstance(entry, dict) and store_env_allowed(entry.get("name"))
            ]
        if provider_config.get("autostart") and app.get("id"):
            provider_config["custom_autostart_script_b64"] = _read_cached_script_b64(
                store_name, app["id"]
            )
            provider_config["custom_autostart_wayland_script_b64"] = _read_cached_script_b64(
                store_name, app["id"], "-wayland"
            )
        extensions = provider_config.get("extensions")
        if extensions:
            flattened: list[str] = []
            for item in extensions:
                if isinstance(item, list):
                    flattened.extend(item)
                else:
                    flattened.append(item)
            provider_config["extensions"] = flattened
        processed.append(app)
    return processed


def load_store_entries() -> None:
    """Parse every cached store into `state.store_entries`."""
    entries: dict[str, dict[str, dict[str, Any]]] = {}
    for store in state.app_stores:
        path = store_cache_file(store.name)
        if not os.path.exists(path):
            continue
        try:
            with open(path, encoding="utf-8") as handle:
                apps = process_store_content(handle.read(), store.name)
            entries[store.name] = {app["id"]: app for app in apps if app.get("id")}
        except Exception as exc:  # noqa: BLE001
            logger.error("Error reading cached store '%s': %s", store.name, exc)
    state.store_entries = entries


def get_store_entry(store_name: str, app_id: str) -> dict[str, Any] | None:
    """Return the processed store entry for an app, if the store knows it."""
    return state.store_entries.get(store_name, {}).get(app_id)


async def _fetch_and_cache_app_store(store: AppStore) -> None:
    """Refresh one store's cache file using ETag conditional requests."""
    cache_path = store_cache_file(store.name)
    meta_path = cache_path + ".meta"
    headers: dict[str, str] = {}
    if os.path.exists(meta_path):
        try:
            meta = await asyncio.to_thread(_read_json, meta_path)
            if "etag" in meta:
                headers["If-None-Match"] = meta["etag"]
        except (json.JSONDecodeError, OSError):
            pass

    try:
        async with httpx.AsyncClient(follow_redirects=True, auth=registries.netrc_auth()) as client:
            response = await client.get(store.url, timeout=15, headers=headers)
        if response.status_code == 304:
            logger.debug("App store '%s' is up to date.", store.name)
            return
        response.raise_for_status()
        try:
            yaml.safe_load(response.text)
        except yaml.YAMLError:
            logger.error("Invalid YAML content for store '%s'. Skipping cache.", store.name)
            return

        def write_cache_and_meta() -> None:
            with open(cache_path, "w", encoding="utf-8") as handle:
                handle.write(response.text)
            if "etag" in response.headers:
                with open(meta_path, "w", encoding="utf-8") as handle:
                    json.dump({"etag": response.headers["etag"]}, handle)

        await asyncio.to_thread(write_cache_and_meta)
        logger.info("Successfully cached app store '%s'.", store.name)
    except Exception as exc:  # noqa: BLE001
        logger.error("Failed to update cache for app store '%s': %s", store.name, exc)


async def refresh_store_caches() -> None:
    """Refresh every configured store's cache and reload store entries."""
    logger.info("Starting app store cache refresh...")
    ensure_config_dir()
    await asyncio.gather(*(_fetch_and_cache_app_store(store) for store in state.app_stores))
    load_store_entries()
    await logos.prefetch()
    logger.info("App store cache refresh complete.")


async def fetch_store_apps(store: AppStore, refresh: bool) -> list[dict[str, Any]]:
    """Return the processed app list of a configured store, fetching it when needed.

    Args:
        store: A configured store; only its saved URL is ever fetched.
        refresh: Ignore the cache and fetch from the store URL.

    Returns:
        Processed app entries.

    Raises:
        httpx.RequestError: If the store cannot be fetched.
        ValueError, yaml.YAMLError: If the name or document is invalid.
    """
    store_name = store.name
    cache_path = store_cache_file(store_name)
    if not refresh and os.path.exists(cache_path):
        try:
            return process_store_content(await asyncio.to_thread(_read_text, cache_path), store_name)
        except Exception as exc:  # noqa: BLE001
            logger.warning("Cache read failed for %s: %s", store_name, exc)

    async with httpx.AsyncClient(auth=registries.netrc_auth()) as client:
        response = await client.get(store.url, follow_redirects=True, timeout=15)
        response.raise_for_status()
    ensure_config_dir()
    await asyncio.to_thread(_write_text, cache_path, response.text)
    apps = process_store_content(response.text, store_name)
    load_store_entries()
    resolve_all_apps()
    return apps


# ---------------------------------------------------------------------------
# Autostart script cache
# ---------------------------------------------------------------------------


def autostart_cache_path(app: InstalledApp | InstalledAppRecord, suffix: str = "") -> str | None:
    """Return the cache file for an app's repository autostart script.

    Args:
        app: Installed app or record; `source` must name a configured store.
        suffix: `""` for X11 or `"-wayland"`.

    Returns:
        The path, or `None` when the store is unknown.
    """
    store = get_store(app.source)
    if not store:
        return None
    try:
        return safe_join(settings.autostart_cache_path, store.name, f"{app.source_app_id}{suffix}")
    except ValueError:
        logger.error("Refusing autostart cache path for unsafe name %r/%r", store.name, app.source_app_id)
        return None


#: Autostart scripts fetched at once while every store's are refreshed: a store has a few hundred, which
#: fetched together time out on an ordinary uplink.
AUTOSTART_FETCHES = 8


async def _fetch_and_cache_single_script(
    store_name: str, base_url: str, app_id: str, suffix: str = "", client: httpx.AsyncClient | None = None
) -> None:
    """Fetch one autostart script into the cache using ETag conditional requests, over `client` when given."""
    try:
        cache_dir = safe_join(settings.autostart_cache_path, os.path.basename(store_name))
        cache_path = safe_join(cache_dir, os.path.basename(f"{app_id}{suffix}"))
    except ValueError:
        logger.error("Refusing autostart cache for unsafe name %r/%r", store_name, app_id)
        return
    os.makedirs(cache_dir, exist_ok=True)
    meta_path = cache_path + ".meta"
    headers: dict[str, str] = {}
    if os.path.exists(meta_path):
        try:
            meta = await asyncio.to_thread(_read_json, meta_path)
            if "etag" in meta:
                headers["If-None-Match"] = meta["etag"]
        except (json.JSONDecodeError, OSError):
            logger.warning("Could not read meta file for %s%s", app_id, suffix)

    autostart_url = f"{base_url}/autostart/{app_id}{suffix}"
    try:
        if client is None:
            async with httpx.AsyncClient(follow_redirects=True, auth=registries.netrc_auth()) as own:
                response = await own.get(autostart_url, timeout=10, headers=headers)
        else:
            response = await client.get(autostart_url, timeout=10, headers=headers)
        if response.status_code == 304:
            logger.debug("Autostart script for '%s%s' in '%s' is up to date.", app_id, suffix, store_name)
            return
        if response.status_code == 404:

            def clear_cache_and_meta() -> None:
                with open(cache_path, "w", encoding="utf-8") as handle:
                    handle.write("")
                if os.path.exists(meta_path):
                    os.remove(meta_path)

            await asyncio.to_thread(clear_cache_and_meta)
            return
        response.raise_for_status()
        script_content = response.text

        def write_cache_and_meta() -> None:
            with open(cache_path, "w", encoding="utf-8") as handle:
                handle.write(script_content)
            if "etag" in response.headers:
                with open(meta_path, "w", encoding="utf-8") as handle:
                    json.dump({"etag": response.headers["etag"]}, handle)

        await asyncio.to_thread(write_cache_and_meta)
        logger.info("Cached autostart script for '%s%s' from store '%s'.", app_id, suffix, store_name)
    except httpx.RequestError as exc:
        # A timeout says nothing of itself, so its kind is the message.
        logger.warning("Failed to fetch autostart script for '%s%s': %s", app_id, suffix, str(exc) or type(exc).__name__)
    except Exception as exc:  # noqa: BLE001
        logger.error("Unexpected error updating autostart script for '%s%s': %s", app_id, suffix, exc)


async def refresh_autostart_caches() -> None:
    """Fetch autostart scripts for every store app that declares one."""
    logger.info("Starting autostart script cache refresh for all app stores...")
    jobs: list[tuple[str, str, str, str]] = []
    for store in state.app_stores:
        base_url = store.url.rsplit("/", 1)[0]
        apps = state.store_entries.get(store.name)
        if apps is None:
            path = store_cache_file(store.name)
            if not os.path.exists(path):
                continue
            try:
                apps = {a["id"]: a for a in _extract_apps(yaml.safe_load(await asyncio.to_thread(_read_text, path))) if a.get("id")}
            except Exception as exc:  # noqa: BLE001
                logger.error("Error reading cached store '%s': %s", store.name, exc)
                continue
        for app_id, app in apps.items():
            if app.get("provider_config", {}).get("autostart"):
                jobs.append((store.name, base_url, app_id, ""))
                jobs.append((store.name, base_url, app_id, "-wayland"))
    if jobs:
        limit = asyncio.Semaphore(AUTOSTART_FETCHES)
        async with httpx.AsyncClient(follow_redirects=True, auth=registries.netrc_auth()) as client:

            async def fetch(job: tuple[str, str, str, str]) -> None:
                async with limit:
                    await _fetch_and_cache_single_script(*job, client=client)

            await asyncio.gather(*(fetch(job) for job in jobs))
    load_store_entries()
    logger.info("Autostart script cache refresh complete.")


async def refresh_autostart_for_app(app: InstalledApp) -> None:
    """Refresh the cached autostart scripts of a single installed app.

    Args:
        app: The resolved installed app.
    """
    if not app.provider_config.autostart:
        return
    store = get_store(app.source)
    if not store:
        logger.error(
            "Could not find app store named '%s' for app '%s'. Cannot fetch autostart script.",
            app.source,
            app.name,
        )
        return
    if not (store.url.endswith(".yml") or store.url.endswith(".yaml")):
        logger.error("App store URL does not appear to be a YAML file: %s", store.url)
        return
    base_url = store.url.rsplit("/", 1)[0]
    await _fetch_and_cache_single_script(store.name, base_url, app.source_app_id, "")
    await _fetch_and_cache_single_script(store.name, base_url, app.source_app_id, "-wayland")
    load_store_entries()
    resolve_all_apps()


# ---------------------------------------------------------------------------
# Installed apps: records, resolution, migration
# ---------------------------------------------------------------------------


def _store_base(record: InstalledAppRecord) -> dict[str, Any] | None:
    """Return the store entry restricted to the fields an installed app derives."""
    entry = get_store_entry(record.source, record.source_app_id)
    if not entry:
        return None
    return {key: copy.deepcopy(entry[key]) for key in STORE_ENTRY_FIELDS if key in entry}


def resolve_app(record: InstalledAppRecord) -> InstalledApp | None:
    """Compute the effective installed app from a record.

    Args:
        record: Reference plus overrides as stored on disk.

    Returns:
        The resolved `InstalledApp`, or `None` (logged) when the
        store entry is missing and the overrides alone are incomplete.
    """
    base = _store_base(record) or {}
    merged = deep_merge(base, record.overrides)
    for key in RECORD_FIELDS:
        merged[key] = getattr(record, key)
    # An override from before the server served the logos may still name a web address.
    if isinstance(merged.get("logo"), str):
        merged["logo"] = logos.local(merged["logo"], trusted=True)
    try:
        return InstalledApp(**merged)
    except ValidationError as exc:
        logger.error(
            "Installed app '%s' (%s/%s) cannot be resolved and is skipped: %s",
            record.id,
            record.source,
            record.source_app_id,
            exc.errors()[0].get("msg", exc) if exc.errors() else exc,
        )
        return None


def record_from_app(app: InstalledApp, existing: InstalledAppRecord | None = None) -> InstalledAppRecord:
    """Convert a full installed app into a reference-plus-overrides record.

    Args:
        app: Complete app as received from the admin UI; an empty `logo` is the store entry's.
        existing: Current record of the same app, whose overrides are replaced.

    Returns:
        The record to persist.
    """
    full = app.model_dump()
    full["logo"] = logos.local(full["logo"], trusted=True)
    record_fields = {key: full.pop(key) for key in RECORD_FIELDS}
    temp = InstalledAppRecord(**record_fields)
    base = _store_base(temp)
    overrides = diff_overrides(full, base) if base else full
    # An empty logo shows the store's.
    if base and overrides.get("logo") == "":
        del overrides["logo"]
    return InstalledAppRecord(**record_fields, overrides=overrides)


def apply_partial_update(record: InstalledAppRecord, patch: dict[str, Any]) -> InstalledAppRecord:
    """Merge a partial update into a record.

    Record fields (users, groups, template, ...) are set directly; everything
    else is deep-merged into `overrides`.

    Args:
        record: Current record.
        patch: Partial `InstalledApp` shaped dictionary.

    Returns:
        The updated record (a new object).
    """
    data = record.model_dump()
    override_patch: dict[str, Any] = {}
    for key, value in patch.items():
        if key == "id":
            continue
        if key in RECORD_FIELDS:
            data[key] = value
        elif key == "overrides" and isinstance(value, dict):
            override_patch = deep_merge(override_patch, value)
        elif key == "logo" and isinstance(value, str):
            override_patch[key] = logos.local(value, trusted=True)
        else:
            override_patch[key] = value
    data["overrides"] = deep_merge(data.get("overrides", {}), override_patch)
    updated = InstalledAppRecord(**data)
    base = _store_base(updated)
    if base:
        updated.overrides = diff_overrides(deep_merge(base, updated.overrides), base)
    return updated


def _migrate_legacy_record(raw: dict[str, Any]) -> InstalledAppRecord:
    """Convert a pre-0.2 full snapshot into a reference-plus-overrides record."""
    record_fields = {key: raw.get(key) for key in RECORD_FIELDS if key in raw}
    temp = InstalledAppRecord(**record_fields)
    full = {key: value for key, value in raw.items() if key not in RECORD_FIELDS}
    if isinstance(full.get("logo"), str):
        full["logo"] = logos.local(full["logo"], trusted=True)
    base = _store_base(temp)
    if base is None and temp.is_meta_app and temp.base_app_id:
        # Legacy meta-apps stored the base app *name* in `source`; recover the store.
        base_raw = next(
            (r for r in state.installed_records.values() if r.id == temp.base_app_id), None
        )
        if base_raw:
            temp.source = base_raw.source
            temp.source_app_id = base_raw.source_app_id
            record_fields["source"] = temp.source
            record_fields["source_app_id"] = temp.source_app_id
            base = _store_base(temp)
    overrides = diff_overrides(full, base) if base else full
    return InstalledAppRecord(**record_fields, overrides=overrides)


def load_installed_apps() -> None:
    """Load `installed_apps.yml` into `state.installed_records` and resolve.

    Legacy full-snapshot records are migrated once and the file rewritten.
    Invalid records are skipped with a log line instead of clearing the list.
    """
    ensure_config_dir()
    try:
        apps_data = persistence.read_yaml(settings.installed_apps_path, default=[]) or []
    except (OSError, yaml.YAMLError) as exc:
        logger.error("Error loading installed apps config: %s", exc)
        return

    records: dict[str, InstalledAppRecord] = {}
    legacy_seen = False
    # Two passes so meta-app migration can look up its base app's record.
    pending_legacy: list[dict[str, Any]] = []
    for raw in apps_data:
        if not isinstance(raw, dict):
            logger.error("Skipping malformed installed app entry: %r", raw)
            continue
        if "overrides" not in raw and "provider_config" in raw:
            pending_legacy.append(raw)
            continue
        try:
            record = InstalledAppRecord(**raw)
            records[record.id] = record
        except ValidationError as exc:
            logger.error("Skipping invalid installed app entry %r: %s", raw.get("id"), exc)
    state.installed_records = records
    for raw in sorted(pending_legacy, key=lambda r: bool(r.get("is_meta_app"))):
        legacy_seen = True
        try:
            record = _migrate_legacy_record(raw)
            state.installed_records[record.id] = record
        except ValidationError as exc:
            logger.error("Skipping invalid legacy installed app entry %r: %s", raw.get("id"), exc)

    resolve_all_apps()
    logger.info("Loaded %d installed application(s).", len(state.installed_apps))
    if legacy_seen:
        logger.info("Migrated installed apps to the reference+overrides format; rewriting file.")
        save_installed_apps_sync()


def resolve_all_apps() -> None:
    """Re-resolve every record into `state.installed_apps`."""
    resolved: dict[str, InstalledApp] = {}
    for app_id, record in state.installed_records.items():
        app = resolve_app(record)
        if app:
            resolved[app_id] = app
    state.installed_apps = resolved


def _records_for_disk() -> list[dict[str, Any]]:
    """Serialise the records, dropping empty overrides for readability."""
    output = []
    for record in state.installed_records.values():
        data = record.model_dump()
        if not data.get("overrides"):
            data.pop("overrides", None)
        for key in ("base_app_id", "home_template_name", "browser_policy"):
            if data.get(key) is None:
                data.pop(key, None)
        output.append(data)
    return output


def save_installed_apps_sync() -> None:
    """Write the installed app records synchronously."""
    ensure_config_dir()
    try:
        persistence.write_yaml_sync(settings.installed_apps_path, _records_for_disk())
    except OSError as exc:
        logger.error("Failed to save installed apps config: %s", exc)


async def save_installed_apps() -> None:
    """Write the installed app records to disk."""
    ensure_config_dir()
    try:
        await persistence.write_yaml(settings.installed_apps_path, _records_for_disk())
    except OSError as exc:
        logger.error("Failed to save installed apps config: %s", exc)


def set_record(record: InstalledAppRecord) -> InstalledApp | None:
    """Store a record in memory and resolve it.

    Args:
        record: The record to keep.

    Returns:
        The resolved app, or `None` if it could not be resolved (the record
        is still kept so the administrator can fix it).
    """
    state.installed_records[record.id] = record
    app = resolve_app(record)
    if app:
        state.installed_apps[record.id] = app
    else:
        state.installed_apps.pop(record.id, None)
    return app


def remove_record(app_id: str) -> None:
    """Forget an installed app."""
    state.installed_records.pop(app_id, None)
    state.installed_apps.pop(app_id, None)


# ---------------------------------------------------------------------------
# Templates
# ---------------------------------------------------------------------------


# Template keys whose upstream Selkies name changed. Older template files keep
# working: the legacy key is translated when the template is loaded, and the
# editor then shows and saves the current name.
LEGACY_TEMPLATE_KEYS = {
    "SELKIES_IS_MANUAL_RESOLUTION_MODE": "SELKIES_MANUAL_RESOLUTION",
    "SELKIES_H264_CRF": "SELKIES_VIDEO_CRF",
    "SELKIES_H264_FULLCOLOR": "SELKIES_VIDEO_FULLCOLOR",
    "SELKIES_H264_STREAMING_MODE": "SELKIES_VIDEO_STREAMING_MODE",
    "SELKIES_H264_PAINTOVER_CRF": "SELKIES_VIDEO_PAINTOVER_CRF",
    "SELKIES_H264_PAINTOVER_BURST_FRAMES": "SELKIES_VIDEO_PAINTOVER_BURST_FRAMES",
}
LEGACY_CLIPBOARD_KEYS = (
    "SELKIES_CLIPBOARD_ENABLED",
    "SELKIES_CLIPBOARD_IN_ENABLED",
    "SELKIES_CLIPBOARD_OUT_ENABLED",
)
# Selkies 2.3.0 drops the CPU-striped H.264 encoder; `h264enc` encodes on the CPU
# where no GPU carries H.264.
LEGACY_ENCODER_NAMES = {"x264enc": "h264enc", "x264enc-striped": "h264enc", "h264enc-striped": "h264enc"}
# The base image's dashboard picker, which Selkies' one client replaced with a layout.
LEGACY_DASHBOARD_KEY = "DASHBOARD"
LEGACY_DASHBOARD_LAYOUTS = {"selkies-dashboard-wish": "wish,default,edge"}


def _is_true(value: Any) -> bool:
    return str(value).strip().lower() in ("true", "1", "yes")


def migrate_legacy_template_settings(template_settings: dict[str, Any]) -> dict[str, Any]:
    """Return `template_settings` with pre-refresh Selkies keys translated.

    Renamed keys move to their current name unless the current name is
    already present. The three clipboard booleans collapse into the
    `SELKIES_ENABLE_CLIPBOARD` policy (`true`, `in`, `out`, or `false`), the
    `DASHBOARD` that picked the Wish dashboard becomes its
    `SELKIES_UI_LAYOUT`, and encoder spellings the current Selkies no longer
    lists are mapped onto the encoders that serve them. Unknown keys pass
    through untouched.
    """
    migrated: dict[str, Any] = {}
    for key, value in template_settings.items():
        if key in LEGACY_CLIPBOARD_KEYS or key == LEGACY_DASHBOARD_KEY:
            continue
        migrated[LEGACY_TEMPLATE_KEYS.get(key, key)] = value
    for legacy, current in LEGACY_TEMPLATE_KEYS.items():
        if legacy in template_settings and current in template_settings:
            migrated[current] = template_settings[current]

    if "SELKIES_ENABLE_CLIPBOARD" not in template_settings and any(
        key in template_settings for key in LEGACY_CLIPBOARD_KEYS
    ):
        enabled = _is_true(template_settings.get("SELKIES_CLIPBOARD_ENABLED", "true"))
        inbound = enabled and _is_true(template_settings.get("SELKIES_CLIPBOARD_IN_ENABLED", "true"))
        outbound = enabled and _is_true(template_settings.get("SELKIES_CLIPBOARD_OUT_ENABLED", "true"))
        if inbound and outbound:
            policy = "true"
        elif inbound:
            policy = "in"
        elif outbound:
            policy = "out"
        else:
            policy = "false"
        migrated["SELKIES_ENABLE_CLIPBOARD"] = policy

    layout = LEGACY_DASHBOARD_LAYOUTS.get(str(template_settings.get(LEGACY_DASHBOARD_KEY) or "").strip())
    if layout and "SELKIES_UI_LAYOUT" not in template_settings:
        migrated["SELKIES_UI_LAYOUT"] = layout

    encoder = migrated.get("SELKIES_ENCODER")
    if isinstance(encoder, str) and encoder.strip():
        names = [LEGACY_ENCODER_NAMES.get(n.strip().lower(), n.strip()) for n in encoder.split(",")]
        deduped = list(dict.fromkeys(n for n in names if n))
        migrated["SELKIES_ENCODER"] = ",".join(deduped)
    return migrated


_LIMIT = TypeAdapter(float)


def template_limits(template: dict[str, Any], source: str = "") -> dict[str, float]:
    """Return the session limits a template sets (`TEMPLATE_LIMITS`), each as a number.

    A limit that is not a number, as a hand-edited file may hold, is logged
    and left out, so the user's own applies.

    Args:
        template: A template as stored, or as `state.app_templates` holds it.
        source: Where the template was read from, for the log.
    """
    limits: dict[str, float] = {}
    for name in TEMPLATE_LIMITS:
        value = template.get(name)
        if value is None:
            continue
        try:
            limits[name] = _LIMIT.validate_python(value)
        except ValidationError:
            logger.error("Ignoring %s of template %s: %r is not a number.", name, source or template.get("name"), value)
    return limits


def _load_templates_from(directory: str, source: str) -> None:
    """Load every YAML template in `directory` into state."""
    for filename in persistence.list_names(directory):
        if not filename.endswith((".yml", ".yaml")):
            continue
        path = os.path.join(directory, filename)
        try:
            template_data = persistence.read_yaml(path, default={})
            name = template_data.get("name") if isinstance(template_data, dict) else None
            if name:
                template_data.setdefault("settings", {})
                state.app_templates[name] = {
                    "name": name,
                    "settings": migrate_legacy_template_settings(template_data.get("settings") or {}),
                    **template_limits(template_data, path),
                }
                state.template_files[name] = path
        except Exception as exc:  # noqa: BLE001
            logger.error("Error loading %s template %s: %s", source, filename, exc)


def load_app_templates() -> None:
    """Load default and user templates into `state.app_templates`.

    A blank `Default` template is created when none exist.
    """
    state.app_templates.clear()
    state.template_files.clear()
    _load_templates_from(settings.default_app_templates_path, "default")
    _load_templates_from(settings.app_templates_path, "user")

    if not state.app_templates:
        logger.warning("No app templates found. Creating a blank 'Default' template.")
        default_template = {"name": "Default", "settings": {}}
        path = os.path.join(settings.app_templates_path, "default.yml")
        try:
            persistence.write_yaml_sync(path, default_template)
        except OSError as exc:
            logger.error("Could not write default template file: %s", exc)
        state.app_templates["Default"] = default_template
        state.template_files["Default"] = path

    logger.info("Loaded %d application template(s).", len(state.app_templates))


def template_filename(name: str) -> str:
    """Return the file name derived from a template name."""
    return name.lower().replace(" ", "_") + ".yml"


async def save_app_template(template: AppTemplate) -> None:
    """Write a template to the user template directory and reload.

    When a template of that name was loaded from a differently named file
    (for example after a hand edit) the existing file is reused so no
    orphan is left behind.

    Args:
        template: Template to save.

    Raises:
        FileExistsError: If another template's file is the one the name maps to
            (names differing only in case or in spaces against underscores).
    """
    existing = state.template_files.get(template.name)
    if existing and existing.startswith(os.path.abspath(settings.app_templates_path)):
        path = existing
    else:
        path = os.path.join(settings.app_templates_path, template_filename(template.name))
    holder = next(
        (name for name, file in state.template_files.items()
         if name != template.name and os.path.realpath(file) == os.path.realpath(path)),
        None,
    )
    if holder is not None:
        raise FileExistsError(holder)
    # A limit the template leaves to the user's settings is no key of the file.
    await persistence.write_yaml(path, template.model_dump(exclude={name for name in TEMPLATE_LIMITS if getattr(template, name) is None}))
    load_app_templates()


def delete_app_template(name: str) -> None:
    """Delete a user template by name.

    Args:
        name: Template name.

    Raises:
        PermissionError: If the template is a default template.
        FileNotFoundError: If no template of that name exists.
    """
    known = state.template_files.get(name)
    if known is None:
        raise FileNotFoundError(name)
    try:
        path = resolve_within(settings.app_templates_path, known)
    except ValueError as exc:
        raise PermissionError(name) from exc
    if path == os.path.realpath(settings.app_templates_path):
        raise FileNotFoundError(name)
    # Through the store, which holds the template where a cluster shares it; the file here is
    # its mirror, and a template removed from the mirror alone comes back with the next read.
    persistence.remove(os.path.join(settings.app_templates_path, os.path.basename(known)))
    load_app_templates()


# ---------------------------------------------------------------------------
# Sessions and public shares
# ---------------------------------------------------------------------------


async def load_sessions() -> None:
    """Load persisted sessions into `state.sessions`."""
    if not os.path.exists(settings.sessions_db_path):
        logger.info("Session persistence file not found. Starting with an empty session database.")
        return
    async with state.sessions_lock:
        try:
            loaded = persistence.read_yaml(settings.sessions_db_path, default={}) or {}
            if isinstance(loaded, dict):
                state.sessions.update(loaded)
            logger.info("Loaded %d session(s) from disk.", len(loaded))
        except Exception as exc:  # noqa: BLE001
            logger.error("Failed to load sessions from disk: %s", exc)


async def save_sessions() -> None:
    """Persist `state.sessions` to disk."""
    async with state.sessions_lock:
        snapshot = copy.deepcopy(state.sessions)
    try:
        await persistence.write_yaml(settings.sessions_db_path, snapshot)
        logger.debug("Saved %d session(s) to disk.", len(snapshot))
    except Exception as exc:  # noqa: BLE001
        logger.error("Failed to save sessions to disk: %s", exc)


def load_public_shares() -> None:
    """Load public share metadata into `state.public_shares`."""
    try:
        data = persistence.read_yaml(settings.public_shares_metadata_path, default={}) or {}
        shares: dict[str, PublicShareMetadata] = {}
        for share_id, metadata in data.items():
            try:
                shares[share_id] = PublicShareMetadata(**metadata)
            except (ValidationError, TypeError) as exc:
                logger.error("Skipping invalid public share %s: %s", share_id, exc)
        state.public_shares = shares
        logger.info("Loaded %d public share(s) from metadata file.", len(shares))
    except (OSError, yaml.YAMLError) as exc:
        logger.error("Error loading public shares metadata: %s", exc)
        state.public_shares = {}


async def save_public_shares() -> None:
    """Persist `state.public_shares` to disk."""
    async with state.metadata_lock:
        snapshot = {
            share_id: metadata.model_dump(exclude_none=True)
            for share_id, metadata in state.public_shares.items()
        }
    try:
        await persistence.write_yaml(settings.public_shares_metadata_path, snapshot)
    except OSError as exc:
        logger.error("Failed to save public shares metadata: %s", exc)
