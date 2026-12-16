"""Session launch orchestration.

`build_launch_spec` assembles everything a provider needs to start an
application container (environment, volumes, GPU, autostart script, Docker
run options, which the Kubernetes backend maps onto the pod). It is used by
the launch routes for new sessions and by the collaboration module when a room
swaps to another application, so the two paths can no longer drift apart.
"""

from __future__ import annotations

import asyncio
import base64
import logging
import os
import re
import secrets
import shutil
import time
import uuid
from dataclasses import dataclass, field
from typing import Any

import docker
from fastapi import HTTPException

from . import (
    audit,
    bakery,
    browser_policies,
    cluster,
    collaboration_profiles,
    config_store,
    filesync,
    presence,
    progress,
    prootapps,
    quota,
    storage_usage,
    user_manager,
    vpn,
    webclient,
)
from .fsutil import create_exclusive, open_within, safe_copytree, safe_join, sanitize_for_filename
from .models import InstalledApp
from .providers import get_provider
from .providers.base_provider import named_gpus
from .settings import settings
from .state import state

logger = logging.getLogger(__name__)

DOCKER_LIST_KEYS = ("devices", "volumes")
#: Ephemeral directories being deleted, referenced until their task ends.
_removals: set[asyncio.Task] = set()

# User-level hardening switches (see `UserSettings`), each with the base image
# preset it forces on and the Selkies values that preset derives. The image
# derives those only where the environment leaves them unset, so they are forced
# too. Applied after the template and the per-app environment so a restriction
# placed on the account cannot be undone by either.
HARDENING_ENV: dict[str, dict[str, str]] = {
    "harden_container": {
        "HARDEN_DESKTOP": "true",
        "SELKIES_FILE_TRANSFERS": "",
        "SELKIES_COMMAND_ENABLED": "false",
        "SELKIES_PRINTING_ENABLED": "false",
        "SELKIES_UI_SIDEBAR_SHOW_FILES": "false",
        "SELKIES_UI_SIDEBAR_SHOW_APPS": "false",
        "SELKIES_SESSION_SWITCH": "false",
    },
    "harden_openbox": {
        "HARDEN_OPENBOX": "true",
        "SELKIES_WM_MENUS": "false",
        "SELKIES_WM_KEYBINDS": "false",
        "SELKIES_SESSION_SWITCH": "false",
    },
}
#: The title bar buttons the Selkies window manager knows; `close` is what the
#: window manager hardening takes away.
WM_BUTTONS = ("minimize", "maximize", "close")


def valid_pod_template_name(name: str) -> bool:
    """Tell whether `name` can name a PodTemplate: a DNS subdomain (RFC 1123)."""
    return len(name) <= 253 and re.fullmatch(r"[a-z0-9]([-a-z0-9.]*[a-z0-9])?", name) is not None


def hardening_env(effective_settings: dict[str, Any] | None) -> dict[str, str]:
    """Return the environment forced by a user's hardening switches.

    Args:
        effective_settings: The user's effective settings (group applied).

    Returns:
        The variables of `HARDENING_ENV` for each enabled switch; an empty
        dict when none is enabled.
    """
    forced: dict[str, str] = {}
    for key, variables in HARDENING_ENV.items():
        if effective_settings and effective_settings.get(key):
            forced.update(variables)
    return forced


def hardened_window_buttons(env: dict[str, str]) -> str:
    """Return the title bar buttons a session keeps under window manager hardening.

    Args:
        env: The session's environment before the hardening is applied.

    Returns:
        The buttons `env` gives the window manager without `close`, `none` when
        that leaves none: `DISABLE_WINDOW_BUTTONS` and a shorter
        `SELKIES_WM_BUTTONS` stay as strict as they were.
    """
    if env.get("DISABLE_WINDOW_BUTTONS", "").strip().lower() == "true":
        return "none"
    configured = env.get("SELKIES_WM_BUTTONS", ",".join(WM_BUTTONS))
    names = [name.strip().lower() for name in configured.split(",")]
    kept = [name for name in WM_BUTTONS if name in names and name != "close"]
    return ",".join(kept) or "none"


DOCKER_DICT_KEYS = ("environment",)
#: Template settings that configure the session's container or pod rather than its
#: environment; only an administrator may set them.
RUN_OPTION_PREFIXES = ("DOCKER_", "KUBERNETES_")
#: Template setting naming a PodTemplate laid over the session template on Kubernetes.
POD_TEMPLATE_SETTING = "KUBERNETES_POD_TEMPLATE"
#: Template setting holding the pod overlay (`app.pod_overlays`) laid over that PodTemplate.
POD_OVERLAY_SETTING = "KUBERNETES_POD_OVERLAY"


@dataclass
class LaunchSpec:
    """Everything needed to call `provider.launch`.

    Attributes:
        env: Container environment.
        volumes: Server paths to mount, each to `{"bind", "mode"}`.
        gpu_config: Selected GPU, or `None`.
        app_config: Resolved app dictionary with merged `docker_overrides`.
        host_mount_path: Server-side path mounted as the session home.
        shared_files_path: Server-side path mounted at `Desktop/files`.
        launch_context: What the session was opened with (URL or file).
        collaboration: Extra provider kwargs for collaboration sessions.
        vpn: The gateway the session leaves through (`vpn.acquire`), or `None`.
        limits: The session limits the application's template sets (`config_store.template_limits`),
            kept as `template_limits` on the application's entry of the session's `container_registry`
            for `quota` to apply in place of the user's while the session shows the application.
    """

    env: dict[str, str]
    volumes: dict[str, dict[str, str]]
    gpu_config: dict[str, Any] | None
    app_config: dict[str, Any]
    host_mount_path: str | None
    shared_files_path: str | None
    launch_context: dict[str, Any] | None = None
    collaboration: dict[str, Any] = field(default_factory=dict)
    vpn: dict[str, Any] | None = None
    limits: dict[str, float] = field(default_factory=dict)

    def provider_kwargs(self, session_id: str) -> dict[str, Any]:
        """Return the keyword arguments for `provider.launch`."""
        kwargs: dict[str, Any] = {
            "session_id": session_id,
            "env_vars": self.env,
            "volumes": self.volumes,
            "gpu_config": self.gpu_config,
            "network": (self.vpn or {}).get("network") or state.discovered_network,
            "vpn": self.vpn,
        }
        kwargs.update(self.collaboration)
        return kwargs


def ephemeral_base() -> str:
    """Return the directory that holds ephemeral (cleanroom) session storage."""
    return os.path.join(settings.storage_path, "sealskin_ephemeral")


def new_ephemeral_dir(suffix: str = "") -> str:
    """Create and return a fresh ephemeral directory."""
    path = os.path.join(ephemeral_base(), f"{uuid.uuid4()}{suffix}")
    os.makedirs(path, exist_ok=True, mode=0o700)
    return path


def extract_docker_overrides(settings_dict: dict[str, Any]) -> dict[str, Any]:
    """Translate `DOCKER_*` template settings into Docker SDK run options.

    Args:
        settings_dict: Template settings (environment variable names to values).

    Returns:
        Keyword arguments understood by `containers.run`.
    """
    overrides: dict[str, Any] = {}

    def parse_list(val: str) -> list[str]:
        return [x.strip() for x in str(val).split(",") if x.strip()]

    def parse_kv_list(val: str, separator: str = "=") -> dict[str, str]:
        res: dict[str, str] = {}
        for item in str(val).split(","):
            if separator in item:
                k, v = item.split(separator, 1)
                res[k.strip()] = v.strip()
        return res

    for key, raw in settings_dict.items():
        if not key.startswith("DOCKER_"):
            continue
        val = str(raw).strip()
        if not val:
            continue
        if key == "DOCKER_PRIVILEGED":
            overrides["privileged"] = val.lower() == "true"
        elif key == "DOCKER_CAP_ADD":
            overrides["cap_add"] = parse_list(val)
        elif key == "DOCKER_CAP_DROP":
            overrides["cap_drop"] = parse_list(val)
        elif key == "DOCKER_SECURITY_OPT":
            overrides["security_opt"] = parse_list(val)
        elif key == "DOCKER_DEVICES":
            overrides["devices"] = parse_list(val)
        elif key == "DOCKER_DNS":
            overrides["dns"] = parse_list(val)
        elif key == "DOCKER_SHM_SIZE":
            overrides["shm_size"] = val
        elif key == "DOCKER_MEM_LIMIT":
            overrides["mem_limit"] = val
        elif key == "DOCKER_CPU_SHARES":
            try:
                overrides["cpu_shares"] = int(val)
            except ValueError:
                pass
        elif key == "DOCKER_NANO_CPUS":
            try:
                overrides["nano_cpus"] = int(val)
            except ValueError:
                pass
        elif key == "DOCKER_NETWORK_MODE":
            overrides["network_mode"] = val
        elif key == "DOCKER_IPC_MODE":
            overrides["ipc_mode"] = val
        elif key == "DOCKER_PID_MODE":
            overrides["pid_mode"] = val
        elif key == "DOCKER_GROUP_ADD":
            overrides["group_add"] = parse_list(val)
        elif key == "DOCKER_EXTRA_HOSTS":
            overrides["extra_hosts"] = parse_kv_list(val, ":")
        elif key == "DOCKER_SYSCTLS":
            overrides["sysctls"] = parse_kv_list(val, "=")
        elif key == "DOCKER_ULIMITS":
            ulimits = []
            for item in val.split(","):
                if "=" not in item:
                    continue
                name, limit = item.split("=", 1)
                try:
                    if ":" in limit:
                        soft, hard = limit.split(":", 1)
                        ulimits.append(
                            docker.types.Ulimit(name=name.strip(), soft=int(soft), hard=int(hard))
                        )
                    else:
                        ulimits.append(
                            docker.types.Ulimit(name=name.strip(), soft=int(limit), hard=int(limit))
                        )
                except ValueError:
                    continue
            if ulimits:
                overrides["ulimits"] = ulimits
        elif key == "DOCKER_TMPFS":
            overrides["tmpfs"] = parse_kv_list(val, ":")
        elif key == "DOCKER_BIND_MOUNTS":
            overrides["volumes"] = parse_list(val)
        elif key == "DOCKER_ENV":
            overrides["environment"] = parse_kv_list(val, "=")
    return overrides


def merge_docker_overrides(
    existing: dict[str, Any] | None, template_overrides: dict[str, Any]
) -> dict[str, Any]:
    """Combine store/app Docker overrides with template-derived ones.

    Lists (devices, volumes) are concatenated and `environment` dictionaries
    merged; any other key from the template replaces the existing value.

    Args:
        existing: Overrides carried by the app definition.
        template_overrides: Overrides derived from `DOCKER_*` settings.

    Returns:
        The merged overrides.
    """
    merged: dict[str, Any] = dict(existing or {})
    for key, value in template_overrides.items():
        if key in DOCKER_LIST_KEYS and isinstance(merged.get(key), list) and isinstance(value, list):
            merged[key] = list(merged[key]) + list(value)
        elif key in DOCKER_DICT_KEYS and isinstance(merged.get(key), dict) and isinstance(value, dict):
            merged[key] = {**merged[key], **value}
        else:
            merged[key] = value
    return merged


def validate_gpu(
    selected_gpu: str | None, effective_settings: dict[str, Any], app: InstalledApp
) -> dict[str, Any] | None:
    """Validate a GPU selection for a launch.

    Args:
        selected_gpu: A device of this node, `auto`, `auto:<kind>` (`nvidia`
            or `dri3`), or `None`.
        effective_settings: The user's effective settings.
        app: Application being launched.

    `auto` takes the GPU of this node the app supports with the fewest
    sessions on it, those of the kind `node_gpu_prefer` names first;
    `auto:<kind>` takes one of that kind the same way. A forwarded launch
    asks for one of these, since devices are named per node. A user without
    `gpu_share` gets a GPU no session uses and keeps it alone; any other
    user gets one no session holds alone. `node_gpu_slots` caps the GPU
    sessions of the node.

    Returns:
        The GPU descriptor from `state.available_gpus`, or `None`.

    Raises:
        HTTPException: 400 when the GPU is unavailable or unsupported, 503
            when every GPU the session could use is taken.
    """
    if not selected_gpu or not effective_settings.get("gpu", False):
        return None
    using: dict[str, int] = {}
    alone: set[str] = set()
    for data in state.sessions.values():
        device = (data.get("gpu_config") or {}).get("device")
        if device:
            using[device] = using.get(device, 0) + 1
            if data.get("gpu_exclusive"):
                alone.add(device)
    if settings.node_gpu_slots and sum(using.values()) >= settings.node_gpu_slots:
        raise HTTPException(status_code=503, detail="Every GPU slot of this node is taken.")
    exclusive = not effective_settings.get("gpu_share", True)

    def free(gpu: dict[str, Any]) -> bool:
        return gpu["device"] not in alone and not (exclusive and using.get(gpu["device"]))

    if selected_gpu == "auto" or selected_gpu.startswith("auto:"):
        kind = selected_gpu.removeprefix("auto").removeprefix(":")
        if kind and kind not in cluster.GPU_KINDS:
            raise HTTPException(status_code=400, detail=f"Unknown kind of GPU '{kind}'.")
        if kind and not supports_gpu(app, kind):
            raise HTTPException(status_code=400, detail=f"App '{app.name}' does not support {cluster.GPU_KINDS[kind]} GPUs.")
        supported = [g for g in state.available_gpus if (g["type"] == kind if kind else supports_gpu(app, g["type"]))]
        if not supported:
            if kind:
                raise HTTPException(status_code=400, detail=f"This node has no {cluster.GPU_KINDS[kind]} GPU.")
            return None
        candidates = sorted(
            (g for g in supported if free(g)),
            key=lambda g: (g["type"] != preferred_gpu_kind(), using.get(g["device"], 0)),
        )
        if not candidates:
            raise HTTPException(status_code=503, detail="Every GPU of this node is taken.")
        return candidates[0]
    gpu_info = next((g for g in state.available_gpus if g["device"] == selected_gpu), None)
    if not gpu_info:
        raise HTTPException(status_code=400, detail=f"Selected GPU '{selected_gpu}' is not available.")
    if not free(gpu_info):
        raise HTTPException(status_code=503, detail="That GPU is taken; pick another or try later.")
    if not supports_gpu(app, gpu_info["type"]):
        raise HTTPException(status_code=400, detail=f"App '{app.name}' does not support {cluster.GPU_KINDS[gpu_info['type']]} GPUs.")
    return gpu_info


def preferred_gpu_kind() -> str:
    """Return the kind of GPU `node_gpu_prefer` names, in any case and spacing, or `""` when it names none."""
    kind = settings.node_gpu_prefer.strip().lower()
    return kind if kind in cluster.GPU_KINDS else ""


def check_gpu_settings() -> None:
    """Warn of GPU settings that leave the node offering other GPUs than they mean to.

    A `node_gpu_prefer` that names no kind of GPU prefers none, and a device
    in `node_gpus` that no GPU of this node is offers nothing, so a typo in
    either would otherwise go unnoticed. Called once the node's GPUs are
    detected.
    """
    if settings.node_gpu_prefer.strip() and not preferred_gpu_kind():
        logger.warning(
            "SEALSKIN_NODE_GPU_PREFER is '%s', which is not a kind of GPU (%s): no kind is preferred.",
            settings.node_gpu_prefer,
            " or ".join(cluster.GPU_KINDS),
        )
    offered = {gpu["device"] for gpu in state.available_gpus}
    unknown = sorted(named_gpus() - offered)
    if unknown:
        logger.warning(
            "SEALSKIN_NODE_GPUS names %s, which no GPU of this node is; it offers %s. A device is named by its path, "
            "such as `/dev/dri/renderD128`, or on Kubernetes by its option's name.",
            ", ".join(unknown),
            ", ".join(sorted(offered)) or "no GPU",
        )


def supports_gpu(app: InstalledApp, kind: str) -> bool:
    """Whether `app` can render on a GPU of `kind`."""
    return (kind == "nvidia" and app.provider_config.nvidia_support) or (kind == "dri3" and app.provider_config.dri3_support)


def gpu_for_app(gpu_config: dict[str, Any] | None, app: InstalledApp) -> dict[str, Any] | None:
    """Return `gpu_config` if `app` supports it, otherwise `None`.

    Used when a collaboration room swaps applications and the session's GPU
    may not be usable by the new app.
    """
    if not gpu_config or not supports_gpu(app, gpu_config["type"]):
        return None
    return gpu_config


def _autostart_content(app: InstalledApp, wayland_mode: bool, session_id: str) -> str | None:
    """Return the autostart script for an app, custom first then repository cache."""
    provider_config = app.provider_config
    custom = (
        provider_config.custom_autostart_wayland_script_b64
        if wayland_mode
        else provider_config.custom_autostart_script_b64
    )
    flavour = "Wayland " if wayland_mode else ""
    if custom:
        try:
            content = base64.b64decode(custom).decode("utf-8")
            logger.info("[%s] Using custom %sautostart script for '%s'.", session_id, flavour, app.name)
            return content
        except Exception as exc:  # noqa: BLE001
            logger.error("[%s] Failed to decode custom %sautostart script: %s", session_id, flavour, exc)
    if provider_config.autostart:
        cache_path = config_store.autostart_cache_path(app, "-wayland" if wayland_mode else "")
        if cache_path and os.path.exists(cache_path) and os.path.getsize(cache_path) > 0:
            try:
                with open(cache_path, encoding="utf-8") as handle:
                    content = handle.read()
                logger.info(
                    "[%s] Using cached repository %sautostart script for '%s'.",
                    session_id,
                    flavour,
                    app.name,
                )
                return content
            except OSError as exc:
                logger.error("[%s] Failed to read cached %sautostart script: %s", session_id, flavour, exc)
    return None


def write_autostart(app: InstalledApp, host_mount_path: str, wayland_mode: bool, session_id: str) -> None:
    """Write the app's autostart script into the session home, if any.

    Args:
        app: Application being launched.
        host_mount_path: Session home on the server.
        wayland_mode: Select the labwc (Wayland) or openbox script.
        session_id: Session id for log prefixes.
    """
    content = _autostart_content(app, wayland_mode, session_id)
    if not content:
        return
    subpath = (
        os.path.join(".config", "labwc", "autostart")
        if wayland_mode
        else os.path.join(".config", "openbox", "autostart")
    )
    # The home is a tree its user's sessions wrote: a link left in it must not take the script elsewhere.
    try:
        directory = safe_join(host_mount_path, os.path.dirname(subpath))
        os.makedirs(directory, exist_ok=True, mode=0o755)
        dir_fd = open_within(host_mount_path, directory, os.O_RDONLY | os.O_DIRECTORY)
        try:
            try:
                os.unlink("autostart", dir_fd=dir_fd)
            except FileNotFoundError:
                pass
            fd = os.open("autostart", os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW | os.O_CLOEXEC, 0o755, dir_fd=dir_fd)
            with os.fdopen(fd, "w", encoding="utf-8") as handle:
                handle.write(content)
                os.fchmod(handle.fileno(), 0o755)
        finally:
            os.close(dir_fd)
        logger.info("[%s] Wrote autostart script to session storage.", session_id)
    except (OSError, ValueError) as exc:
        logger.error("[%s] Failed to write autostart script: %s", session_id, exc)


def held_slots(value: Any) -> list[int]:
    """The gamepad slots a participant's `slot` holds: none, one, or a list.

    Args:
        value: The participant record's `slot` (`controller_slot` for the
            controller).

    Returns:
        The slot numbers, empty for none.
    """
    items = value if isinstance(value, list) else [value]
    return [s for s in items if isinstance(s, int) and not isinstance(s, bool)]


def slot_value(slots: list[int]) -> int | list[int] | None:
    """`slots` as a participant record and the token table keep them.

    `None` for none, the number for one, and the list for several, which
    Selkies gives one each to the participant's local controllers, in order.

    Args:
        slots: Slot numbers, as `held_slots` gives them.

    Returns:
        The value to store.
    """
    if not slots:
        return None
    return slots[0] if len(slots) == 1 else list(slots)


def collaboration_initial_tokens(session: dict[str, Any]) -> dict[str, Any]:
    """Build the token table pushed to a collaboration container.

    Args:
        session: Session record with `controller_token`, `viewers`, and
            `mk_owner_token`.

    Returns:
        Mapping of token to `{"role", "slot", "mk_control"}`.
    """
    mk_owner = session.get("mk_owner_token")
    controller_token = session.get("controller_token")
    tokens: dict[str, Any] = {
        controller_token: {
            "role": "controller",
            "slot": slot_value(held_slots(session.get("controller_slot"))),
            "mk_control": (mk_owner == controller_token) if mk_owner else True,
        }
    }
    for viewer in session.get("viewers", []):
        # A viewer a room with a limit of people has not let in holds no token.
        if viewer.get("admitted") is False:
            continue
        tokens[viewer["token"]] = {
            "role": "viewer",
            "slot": slot_value(held_slots(viewer.get("slot"))),
            "mk_control": viewer["token"] == mk_owner,
        }
    return tokens


def build_launch_spec(
    app: InstalledApp,
    session_id: str,
    *,
    base_env: dict[str, str],
    extra_env: dict[str, str] | None,
    language: str | None,
    wayland_mode: bool,
    gpu_config: dict[str, Any] | None,
    host_mount_path: str | None,
    shared_files_path: str | None,
    collaboration: dict[str, Any] | None = None,
    forced_env: dict[str, str] | None = None,
    proot_catalog_path: str | None = None,
    image: str | None = None,
) -> LaunchSpec:
    """Assemble the environment, volumes, and Docker options for a launch.

    Args:
        app: Resolved application.
        session_id: Session id for log prefixes.
        base_env: Session-level variables (SUBFOLDER, credentials, ...).
        extra_env: Request-level variables such as `SEALSKIN_URL`.
        language: Locale for `LC_ALL` (ignored for the default English).
        wayland_mode: Whether the session runs the Wayland compositor.
        gpu_config: Validated GPU descriptor or `None`.
        host_mount_path: Session home directory on the server, or `None`.
        shared_files_path: Shared files directory on the server, or `None`.
        collaboration: Extra provider kwargs for collaboration sessions.
        forced_env: Variables applied last, after the template and the app's
            own overrides; the user-level hardening from `hardening_env`.
        proot_catalog_path: This node's folder of the user's PRoot Apps catalog,
            mounted read-only at `prootapps.MOUNT_PATH`, or `None`.
        image: The image the Bakery built for the application on this node
            (`bakery.image_for`), run in place of the application's own, or `None`.

    Returns:
        A `LaunchSpec`, its volumes holding the files of the application's browser policy
        (`browser_policies.mounts_for`) and its `limits` the template's session limits.

    Raises:
        HTTPException: 409 when the application names a browser policy this node lacks.
    """
    env: dict[str, str] = dict(base_env)
    if wayland_mode:
        env["PIXELFLUX_WAYLAND"] = "true"
    else:
        env.setdefault("PIXELFLUX_WAYLAND", "false")

    template = state.app_templates.get(app.app_template)
    template_settings: dict[str, Any] = {}
    if template and template.get("settings"):
        template_settings = config_store.migrate_legacy_template_settings(template["settings"])
        env.update({k: str(v) for k, v in template_settings.items() if not k.startswith(RUN_OPTION_PREFIXES)})
    elif not template:
        logger.warning(
            "[%s] Template '%s' not found for app '%s'. Using container defaults.",
            session_id,
            app.app_template,
            app.name,
        )

    app_config = app.model_dump()
    provider_config = app_config.setdefault("provider_config", {})
    if image:
        provider_config["image"] = image
    provider_config["docker_overrides"] = merge_docker_overrides(
        provider_config.get("docker_overrides"), extract_docker_overrides(template_settings)
    )
    env.update({k: str(v) for k, v in provider_config["docker_overrides"].pop("environment", {}).items()})
    pod_template = str(template_settings.get(POD_TEMPLATE_SETTING) or "").strip()
    if pod_template:
        provider_config["pod_template"] = pod_template
    pod_overlay = str(template_settings.get(POD_OVERLAY_SETTING) or "")
    if pod_overlay.strip():
        provider_config["pod_overlay"] = pod_overlay

    launch_context: dict[str, Any] | None = None
    if extra_env:
        env.update(extra_env)
    if "SEALSKIN_URL" in env:
        launch_context = {"type": "url", "value": env["SEALSKIN_URL"]}
    if language and language.lower() != "en_us.utf-8":
        env["LC_ALL"] = language
    for override in app.provider_config.env or []:
        env[override.name] = override.value
    if forced_env:
        if forced_env.get("HARDEN_OPENBOX") == "true":
            env["SELKIES_WM_BUTTONS"] = hardened_window_buttons(env)
        env.update(forced_env)

    # A Kubernetes GPU is a resource the device plugin mounts wherever it likes.
    if (
        gpu_config
        and gpu_config["device"].startswith("/dev/")
        and (gpu_config["type"] == "dri3" or wayland_mode)
    ):
        env["DRI_NODE"] = gpu_config["device"]
        env["DRINODE"] = gpu_config["device"]

    if host_mount_path:
        write_autostart(app, host_mount_path, wayland_mode, session_id)

    volumes: dict[str, dict[str, str]] = {}
    if host_mount_path:
        volumes[host_mount_path] = {
            "bind": settings.container_config_path,
            "mode": "rw",
        }
    if shared_files_path:
        os.makedirs(shared_files_path, exist_ok=True, mode=0o755)
        if host_mount_path:
            try:
                os.makedirs(safe_join(host_mount_path, "Desktop", "files"), exist_ok=True, mode=0o755)
            except ValueError:
                # A link in the home leads out of it; the mount makes its own mount point.
                pass
        volumes[shared_files_path] = {
            "bind": os.path.join(settings.container_config_path, "Desktop", "files"),
            "mode": "rw",
        }
    if proot_catalog_path:
        # proot-apps installs from the folder PA_REPO_FOLDER names and reaches no registry.
        volumes[proot_catalog_path] = {"bind": prootapps.MOUNT_PATH, "mode": "ro"}
        env["PA_REPO_FOLDER"] = prootapps.MOUNT_PATH
        # proot-apps expands a short name to an image of its built-in remote unless told the catalog's.
        repo = prootapps.default_repo()
        if repo:
            env["PA_DEFAULT_REPO"] = repo
    try:
        volumes.update(browser_policies.mounts_for(app.browser_policy))
    except browser_policies.MissingPolicy as exc:
        # Launching without the policy would open the browser unrestricted.
        raise HTTPException(
            status_code=409,
            detail=f"The browser policy of '{app.name}' is not on this node; assign the application one that exists.",
        ) from exc

    return LaunchSpec(
        env=env,
        volumes=volumes,
        gpu_config=gpu_config,
        app_config=app_config,
        host_mount_path=host_mount_path,
        shared_files_path=shared_files_path,
        launch_context=launch_context,
        collaboration=dict(collaboration or {}),
        limits=config_store.template_limits(template) if template else {},
    )


_TZ_NAME_RE = re.compile(r"^[A-Za-z0-9_+-]+(/[A-Za-z0-9_+-]+){0,2}$")
DEFAULT_TIMEZONE = "Etc/UTC"


def is_valid_timezone(name: Any) -> bool:
    """Whether `name` looks like an IANA zone name (`Europe/Berlin`, `UTC`)."""
    return isinstance(name, str) and 0 < len(name) <= 64 and bool(_TZ_NAME_RE.fullmatch(name))


def resolve_timezone(*candidates: Any) -> str:
    """Pick the `TZ` for a container.

    The first candidate that looks like an IANA zone name wins. Candidates are
    the browser's reported zone and, for containers started inside an existing
    session, the zone the session was created with. With no usable candidate
    the server's own `TZ` applies, and failing that `Etc/UTC`.
    """
    for candidate in candidates:
        if is_valid_timezone(candidate):
            return candidate
    server_tz = os.environ.get("TZ")
    return server_tz if is_valid_timezone(server_tz) else DEFAULT_TIMEZONE


#: Session environment a template never overrides: who the container runs as, and how it is reached.
RESERVED_ENV = ("SUBFOLDER", "PUID", "PGID", "CUSTOM_USER", "PASSWORD", "SELKIES_MASTER_TOKEN", "SELKIES_ALLOWED_ORIGINS")


def session_base_env(
    session_id: str,
    custom_user: str,
    password: str,
    master_token: str | None,
    timezone: str | None = None,
) -> dict[str, str]:
    """Return the session-level environment shared by every container of a session.

    Args:
        session_id: The session; sets `SUBFOLDER`.
        custom_user: Basic-auth user for the container.
        password: Basic-auth password for the container.
        master_token: Collaboration master token, or `None` outside a room.
        timezone: IANA zone for `TZ`; resolved via `resolve_timezone`.
    """
    env = {
        "SUBFOLDER": f"/{session_id}/",
        "PUID": str(settings.puid),
        "PGID": str(settings.pgid),
        "CUSTOM_USER": custom_user,
        "PASSWORD": password,
        "TZ": resolve_timezone(timezone),
        "SELKIES_ALLOWED_ORIGINS": "*",
    }
    if master_token:
        env["SELKIES_MASTER_TOKEN"] = master_token
    return env


async def _resolve_storage(
    app: InstalledApp,
    session_id: str,
    username: str,
    effective_settings: dict[str, Any],
    home_name: str | None,
    forced_rw_mount: str | None,
) -> tuple[str | None, str | None]:
    """Decide the home and shared-files directories of a new session.

    Returns:
        `(host_mount_path, shared_files_path)`.

    Raises:
        HTTPException: When a requested home directory or template is missing.
    """
    persistent_allowed = effective_settings.get("persistent_storage", False)
    if forced_rw_mount:
        os.makedirs(forced_rw_mount, exist_ok=True, mode=0o700)
        return forced_rw_mount, None

    if app.is_meta_app:
        try:
            template_path = safe_join(settings.home_templates_path, app.home_template_name or "")
        except ValueError:
            template_path = ""
        if template_path and not os.path.isdir(template_path):
            bakery.ensure_template(app)
        if not app.home_template_name or not template_path or not os.path.isdir(template_path):
            raise HTTPException(
                status_code=500,
                detail=f"Home directory template for meta app '{app.name}' not found on server.",
            )
        is_persistent = persistent_allowed and (home_name is None or home_name.lower() != "cleanroom")
        if is_persistent:
            try:
                host_mount_path = safe_join(
                    settings.storage_path, username, f"auto-{sanitize_for_filename(app.name)}"
                )
                shared = safe_join(settings.storage_path, username, "_sealskin_shared_files")
            except ValueError as exc:
                raise HTTPException(status_code=400, detail="Invalid user storage path.") from exc
            if not os.path.exists(host_mount_path):
                logger.info(
                    "[%s] First launch for meta-app. Copying template '%s' for user '%s'.",
                    session_id,
                    app.home_template_name,
                    username,
                )
                await asyncio.to_thread(safe_copytree, template_path, host_mount_path, True)
                storage_usage.changed(host_mount_path)
            return host_mount_path, shared
        host_mount_path = os.path.join(ephemeral_base(), str(uuid.uuid4()))
        logger.info(
            "[%s] Launching meta-app in cleanroom mode. Copying template '%s' to ephemeral storage.",
            session_id,
            app.home_template_name,
        )
        await asyncio.to_thread(safe_copytree, template_path, host_mount_path, True)
        return host_mount_path, new_ephemeral_dir("_shared")

    use_persistent = persistent_allowed and app.home_directories
    if not use_persistent:
        home_name = "cleanroom"
    if home_name and home_name.lower() != "cleanroom":
        if not user_manager.is_home_name(home_name):
            raise HTTPException(status_code=404, detail=f"Home directory '{home_name}' not found.")
        try:
            # The caller's own storage is the base, so a name cannot step into a sibling's.
            user_storage = safe_join(settings.storage_path, username)
            host_mount_path = safe_join(user_storage, home_name)
            shared = safe_join(user_storage, "_sealskin_shared_files")
        except ValueError as exc:
            raise HTTPException(status_code=404, detail=f"Home directory '{home_name}' not found.") from exc
        if not os.path.isdir(host_mount_path):
            raise HTTPException(status_code=404, detail=f"Home directory '{home_name}' not found.")
        return host_mount_path, shared
    return new_ephemeral_dir(), new_ephemeral_dir("_shared")


def session_url_for(session_id: str, access_token: str, controller_token: str | None = None) -> str:
    """Return the path a new session opens at: its room when it has a controller token, else itself."""
    if controller_token:
        return f"/room/{session_id}?access_token={access_token}&token={controller_token}"
    return f"/{session_id}/?access_token={access_token}"


async def launch_application(
    application_id: str,
    username: str,
    effective_settings: dict[str, Any],
    home_name: str | None,
    env_vars: dict[str, str],
    language: str | None,
    selected_gpu: str | None,
    file_bytes: bytes | None = None,
    filename: str | None = None,
    open_file_on_launch: bool = True,
    forced_rw_mount: str | None = None,
    launch_in_room_mode: bool = False,
    wayland_mode: bool = True,
    timezone: str | None = None,
    auth_user: dict[str, Any] | None = None,
    vpn_id: str | None = None,
    vpn_endpoint: str | None = None,
    baked_image: str | None = None,
) -> dict[str, str]:
    """Start a new session for a user on this node.

    Args:
        application_id: Installed app id.
        username: Owner of the session.
        effective_settings: The user's effective settings.
        home_name: Home directory to mount, `"cleanroom"`, or `None`.
        env_vars: Request-specific environment (`SEALSKIN_URL` / `SEALSKIN_FILE`).
        language: Locale for the session.
        selected_gpu: GPU device path or `None`.
        file_bytes: Contents of an uploaded file to place in the session.
        filename: Name of that file.
        open_file_on_launch: Whether to open the file automatically.
        forced_rw_mount: Mount this directory as the home (meta-app editing).
        launch_in_room_mode: Start a collaboration session.
        wayland_mode: Use the Wayland compositor.
        timezone: The browser's IANA zone; the container's `TZ` (see
            `resolve_timezone`).
        auth_user: The record of the user launching, when a user is: the app
            must be open to them, a session of a web sign-in is served by
            this node's copy of the application's web client (on an origin
            of its own with `session_isolation`), and the user's storage
            limit applies.
        vpn_id: The VPN profile the session's traffic leaves through, or `None`.
        vpn_endpoint: The profile's endpoint to use, or `None` for the first offered.
        baked_image: An image the Bakery built on this node to run in place
            of the one sessions of the application run: a trial of a draft.

    Returns:
        `{"session_url": str, "session_id": str}`.

    Raises:
        HTTPException: On validation failures or provider errors.
    """
    app = state.installed_apps.get(application_id)
    if not app:
        raise HTTPException(status_code=404, detail=f"Application with ID '{application_id}' not found.")
    if auth_user and not auth_user.get("is_admin"):
        from .routers.applications import user_can_access

        if not user_can_access(app.users, app.groups, username, auth_user.get("groups") or []):
            raise HTTPException(status_code=403, detail="This application is not open to this account.")

    vpn_choice = vpn.choose(vpn_id, vpn_endpoint, auth_user, effective_settings)
    native = bool(auth_user) and auth_user.get("via") != "key"
    session_id = str(uuid.uuid4())
    access_token = secrets.token_urlsafe(32)
    master_token = controller_token = viewer_token = None
    collaboration_rules = None
    if launch_in_room_mode:
        try:
            collaboration_rules = collaboration_profiles.rules_for(effective_settings)
        except collaboration_profiles.ProfileError as exc:
            raise HTTPException(status_code=409, detail=str(exc)) from exc
        master_token = secrets.token_urlsafe(32)
        controller_token = secrets.token_urlsafe(16)
        viewer_token = secrets.token_urlsafe(16)
    custom_user = str(uuid.uuid4())
    password = str(uuid.uuid4())
    timezone = resolve_timezone(timezone)

    progress.step("storage")
    try:
        host_mount_path, shared_files_path = await _resolve_storage(
            app, session_id, username, effective_settings, home_name, forced_rw_mount
        )
    except HTTPException as exc:
        progress.finish(error=str(exc.detail))
        raise
    if selected_gpu:
        await get_provider().refresh_gpus()
    gpu_config = validate_gpu(selected_gpu, effective_settings, app)
    persistent = bool(host_mount_path) and not host_mount_path.startswith(ephemeral_base() + os.sep) and not forced_rw_mount
    if persistent and auth_user:
        await quota.check_storage(auth_user)
    # The session starts over the node's copy; the store's newer files arrive under it as it comes up.
    if persistent and shared_files_path and filesync.enabled():
        filesync.pull_later(username, shared_files_path)

    collaboration: dict[str, Any] = {}
    if launch_in_room_mode:
        collaboration = {
            "is_collaboration": True,
            "master_token": master_token,
            "initial_tokens": {controller_token: {"role": "controller", "slot": None}},
        }

    try:
        image = baked_image or await bakery.image_for(app)
    except HTTPException as exc:
        progress.finish(error=str(exc.detail))
        raise
    try:
        spec = build_launch_spec(
            app,
            session_id,
            base_env=session_base_env(session_id, custom_user, password, master_token, timezone),
            extra_env=env_vars,
            language=language,
            wayland_mode=wayland_mode,
            gpu_config=gpu_config,
            host_mount_path=host_mount_path,
            shared_files_path=shared_files_path,
            collaboration=collaboration,
            forced_env=hardening_env(effective_settings),
            proot_catalog_path=prootapps.mount_path_for(effective_settings),
            image=image,
        )
    except HTTPException as exc:
        progress.finish(error=str(exc.detail))
        raise

    quota.cap_resources(spec.app_config["provider_config"]["docker_overrides"], effective_settings)
    if vpn_choice and spec.app_config["provider_config"]["docker_overrides"].get("network_mode"):
        progress.finish(error="The application's template sets a network mode, which leaves no room for a VPN.")
        raise HTTPException(status_code=400, detail="The application's template sets a network mode, which leaves no room for a VPN.")

    launch_context = spec.launch_context
    if file_bytes is not None and filename and shared_files_path:
        # The user's sessions write this folder: the file is created in it by name, past
        # whatever symlink holds a name already, never by opening a path that could lead out.
        def place(directory: str, name: str, data: bytes) -> str:
            dir_fd = open_within(directory, directory, os.O_RDONLY | os.O_DIRECTORY)
            try:
                out_fd, placed = create_exclusive(dir_fd, os.path.basename(name))
                with os.fdopen(out_fd, "wb") as handle:
                    handle.write(data)
                    os.fchmod(handle.fileno(), 0o644)
            finally:
                os.close(dir_fd)
            return placed

        actual_filename = await asyncio.to_thread(place, shared_files_path, filename, file_bytes)
        storage_usage.stored(shared_files_path, len(file_bytes))
        if open_file_on_launch:
            spec.env["SEALSKIN_FILE"] = os.path.join(
                settings.container_config_path, "Desktop", "files", actual_filename
            )
            launch_context = {"type": "file", "value": filename}

    vpn_record: dict[str, Any] | None = None
    holding: str | None = None
    try:
        if vpn_choice:
            record, endpoint = vpn_choice
            spec.vpn = await vpn.acquire(record, endpoint, session_id)
            holding = spec.vpn["key"]
            vpn_record = {
                "profile": record["id"],
                "endpoint": endpoint["id"],
                "key": spec.vpn["key"],
                "name": record["name"],
                "label": endpoint["label"],
                **{k: spec.vpn[k] for k in ("spoke_public_key", "spoke_address") if k in spec.vpn},
            }
        provider = get_provider(spec.app_config)
        instance = await provider.launch(**spec.provider_kwargs(session_id))
        progress.step("client")
        try:
            web_root = await webclient.root_for_session(
                image or app.provider_config.image, spec.env, required=native and not settings.session_isolation
            )
        except HTTPException:
            try:
                await provider.stop(instance["instance_id"])
            except Exception as exc:  # noqa: BLE001 - the launch's own refusal is what the user is told
                logger.error("Could not remove the instance of a refused launch %s: %s", instance["instance_id"], exc)
            raise
        now = time.time()
        session: dict[str, Any] = {
            "instance_id": instance["instance_id"],
            "ip": instance["ip"],
            "port": instance["port"],
            "created_at": now,
            "access_token": access_token,
            "provider_app_id": application_id,
            "username": username,
            "app_name": app.name,
            "app_logo": app.logo,
            "host_mount_path": host_mount_path,
            "shared_files_path": shared_files_path,
            "launch_context": launch_context,
            "custom_user": custom_user,
            "password": password,
            "gpu_config": gpu_config,
            "gpu_exclusive": bool(gpu_config) and not effective_settings.get("gpu_share", True),
            "native": native,
            "lab": bool(forced_rw_mount) and native,
            "web_root": web_root,
            "home_name": home_name or "",
            "language": language or "",
            "selected_gpu": selected_gpu or "",
            "provider_groups": list((auth_user or {}).get("provider_groups") or []),
            "wayland_mode": wayland_mode,
            "timezone": timezone,
            "vpn": vpn_record,
            "container_registry": {
                application_id: {
                    "instance_id": instance["instance_id"],
                    "ip": instance["ip"],
                    "port": instance["port"],
                    "app_id": application_id,
                    "created_at": now,
                    # As the template stands at the start: a later edit of it leaves this container's alone.
                    "template_limits": spec.limits,
                }
            },
        }
        if native and settings.session_isolation:
            session["own_origin"] = True
        if launch_in_room_mode:
            session.update(
                {
                    "is_collaboration": True,
                    "master_token": master_token,
                    "controller_token": controller_token,
                    "viewer_token": viewer_token,
                    "viewers": [],
                    "collaboration_rules": collaboration_rules,
                }
            )
        async with state.sessions_lock:
            state.sessions[session_id] = session
        # The registered session holds the gateway from here on.
        vpn.launched(holding)
        holding = None
        await config_store.save_sessions()
        if persistent and not cluster.node_of_home(username, os.path.basename(host_mount_path)):
            await asyncio.to_thread(cluster.record_home, username, os.path.basename(host_mount_path), cluster.NODE_ID)

        progress.finish({"session_url": session_url_for(session_id, access_token, controller_token), "session_id": session_id})
        audit.record(
            "launch",
            username,
            session=session_id,
            app=app.name,
            gpu=bool(gpu_config) or None,
            room=launch_in_room_mode or None,
            vpn=vpn_record["name"] if vpn_record else None,
        )
        logger.info(
            "[%s] Session ready for %s. Proxying to %s:%s",
            session_id,
            username,
            instance["ip"],
            instance["port"],
        )
        return {
            "session_url": session_url_for(session_id, access_token, controller_token if launch_in_room_mode else None),
            "session_id": session_id,
        }
    except Exception as exc:
        for path in (host_mount_path, shared_files_path):
            if path and path.startswith(ephemeral_base() + os.sep):
                shutil.rmtree(path, ignore_errors=True)
        vpn.launched(holding)
        holding = None
        if spec.vpn:
            await vpn.release(vpn_record or {"key": spec.vpn["key"]})
        logger.error(
            "[%s] Unhandled exception during launch for app '%s': %s",
            session_id,
            application_id,
            exc,
            exc_info=True,
        )
        if isinstance(exc, HTTPException):
            progress.finish(error=str(exc.detail))
            raise
        progress.finish(error="An internal error occurred during application launch.")
        raise HTTPException(
            status_code=500, detail="An internal error occurred during application launch."
        ) from exc
    finally:
        vpn.launched(holding)


async def ensure_container_for_session(
    session_id: str, target_app_id: str, timezone: str | None = None
) -> dict[str, Any]:
    """Start (or reuse) a container for another app inside an existing session.

    Used by collaboration rooms to swap between applications.

    Args:
        session_id: The session.
        target_app_id: Installed app id to start.
        timezone: IANA zone of the browser requesting the launch. Falls back
            to the zone the session was created with.

    Returns:
        The container registry entry for the app.

    Raises:
        HTTPException: If the session or app is unknown, or the app's template sets a network
            mode in a session that leaves through a VPN.
    """
    session = state.sessions.get(session_id)
    if not session:
        raise HTTPException(status_code=404, detail="Session not found.")
    registry = session.setdefault("container_registry", {})
    if target_app_id in registry:
        return registry[target_app_id]
    app = state.installed_apps.get(target_app_id)
    if not app:
        raise HTTPException(status_code=404, detail=f"App {target_app_id} not found.")

    wayland_mode = session.get("wayland_mode", True)
    username = session.get("username")
    user_settings = user_manager.get_effective_settings(username) if username else None
    current_home = session.get("host_mount_path")
    cleanroom = bool(current_home and current_home.startswith(ephemeral_base() + os.sep))
    if user_settings is not None:
        # The rule a first launch follows: a meta app keeps a home wherever its user may.
        keeps = user_settings.get("persistent_storage", False) and (app.is_meta_app or app.home_directories)
        cleanroom = cleanroom or not keeps
    if cleanroom:
        new_home: str | None = new_ephemeral_dir()
        # Each is deleted with the session, whichever app's home is the current one by then.
        session.setdefault("cleanroom_homes", []).append(new_home)
        if app.is_meta_app and app.home_template_name:
            template_path = os.path.join(settings.home_templates_path, app.home_template_name)
            if os.path.isdir(template_path):
                os.rmdir(new_home)
                await asyncio.to_thread(safe_copytree, template_path, new_home, True)
    else:
        new_home = None
        if username:
            new_home = os.path.join(
                settings.storage_path, username, f"auto-{sanitize_for_filename(app.name)}"
            )
            if app.is_meta_app and app.home_template_name and not os.path.exists(new_home):
                template_path = os.path.join(settings.home_templates_path, app.home_template_name)
                if os.path.isdir(template_path):
                    await asyncio.to_thread(safe_copytree, template_path, new_home, True)
            os.makedirs(new_home, exist_ok=True, mode=0o700)
    if current_home and current_home.startswith(ephemeral_base() + os.sep):
        # The first app's, which no list holds yet.
        homes = session.setdefault("cleanroom_homes", [])
        if current_home not in homes:
            homes.append(current_home)
    session["host_mount_path"] = new_home

    shared_files_path = session.get("shared_files_path")
    if shared_files_path and not os.path.exists(shared_files_path):
        shared_files_path = None

    collaboration: dict[str, Any] = {}
    if session.get("is_collaboration"):
        collaboration = {
            "is_collaboration": True,
            "master_token": session.get("master_token"),
            "initial_tokens": collaboration_initial_tokens(session),
        }
    spec = build_launch_spec(
        app,
        session_id,
        base_env=session_base_env(
            session_id,
            session.get("custom_user", "abc"),
            session.get("password", "abc"),
            session.get("master_token") if session.get("is_collaboration") else None,
            resolve_timezone(timezone, session.get("timezone")),
        ),
        extra_env=None,
        language=None,
        wayland_mode=wayland_mode,
        gpu_config=gpu_for_app(session.get("gpu_config"), app),
        host_mount_path=new_home,
        shared_files_path=shared_files_path,
        collaboration=collaboration,
        forced_env=hardening_env(user_settings),
        proot_catalog_path=prootapps.mount_path_for(user_settings),
        image=await bakery.image_for(app),
    )

    quota.cap_resources(spec.app_config["provider_config"]["docker_overrides"], user_settings)
    if session.get("vpn") and spec.app_config["provider_config"]["docker_overrides"].get("network_mode"):
        raise HTTPException(status_code=400, detail="The application's template sets a network mode, which leaves no room for a VPN.")

    holding: str | None = None
    if session.get("vpn"):
        # Another application of the session leaves the way the session does.
        record = state.vpn_profiles.get(session["vpn"].get("profile", ""))
        endpoint = vpn.endpoint_of(record, session["vpn"].get("endpoint", "")) if record else None
        if not record or not endpoint:
            raise HTTPException(status_code=409, detail="The session's VPN profile is gone.")
        spec.vpn = await vpn.acquire(record, endpoint, f"{session_id}:{target_app_id}")
        holding = spec.vpn["key"]
    provider = get_provider(spec.app_config)
    try:
        instance = await provider.launch(**spec.provider_kwargs(session_id))
    except Exception:
        vpn.launched(holding)
        holding = None
        if spec.vpn:
            await vpn.release({**session["vpn"], **{k: spec.vpn[k] for k in ("spoke_public_key", "spoke_address") if k in spec.vpn}})
        raise
    finally:
        vpn.launched(holding)
    container_info = {
        "instance_id": instance["instance_id"],
        "ip": instance["ip"],
        "port": instance["port"],
        "app_id": target_app_id,
        "created_at": time.time(),
        "template_limits": spec.limits,
    }
    if spec.vpn:
        container_info["vpn"] = {**session["vpn"], **{k: spec.vpn[k] for k in ("spoke_public_key", "spoke_address") if k in spec.vpn}}
    if state.sessions.get(session_id) is not session:
        # The session was stopped while the app started: what started goes, and nothing of the
        # session is written back, its tokens included.
        try:
            await provider.stop(instance["instance_id"])
        except Exception as exc:  # noqa: BLE001 - the reconciler removes an instance no session references
            logger.error("[%s] Could not remove an app started after its session ended: %s", session_id, exc)
        if container_info.get("vpn"):
            await vpn.release(container_info["vpn"])
        raise HTTPException(status_code=409, detail="The session ended.")
    registry[target_app_id] = container_info
    await config_store.save_sessions()
    return container_info


async def stop_container_in_session(session_id: str, target_app_id: str) -> None:
    """Stop one app's container inside a session without ending the session."""
    session = state.sessions.get(session_id)
    if not session or "container_registry" not in session:
        return
    container_info = session["container_registry"].get(target_app_id)
    if not container_info:
        return
    await get_provider().stop(container_info["instance_id"])
    del session["container_registry"][target_app_id]
    await config_store.save_sessions()
    if container_info.get("vpn"):
        await vpn.release(container_info["vpn"])


async def stop_session(session_id: str) -> None:
    """Stop every container of a session and remove its ephemeral storage.

    Args:
        session_id: The session to stop.
    """
    from . import collaboration

    logger.info("[%s] Stopping session...", session_id)
    try:
        await collaboration.notify_session_ended(session_id)
    except Exception as exc:  # noqa: BLE001
        logger.error("[%s] Failed to broadcast session end: %s", session_id, exc)

    async with state.sessions_lock:
        session = state.sessions.pop(session_id, None)
    if not session:
        logger.warning("Attempted to stop session %s, but it was not found in the database.", session_id)
        return

    audit.record("stop", session.get("username") or "", session=session_id, app=session.get("app_name"))
    registry = session.get("container_registry") or {}
    if not registry and "provider_app_id" in session:
        registry = {session["provider_app_id"]: {"instance_id": session["instance_id"]}}
    for app_id, container_info in registry.items():
        try:
            await get_provider().stop(container_info["instance_id"])
        except Exception as exc:  # noqa: BLE001
            logger.error("[%s] Failed to stop container for app %s: %s", session_id, app_id, exc)

    await config_store.save_sessions()
    for entry in registry.values():
        if entry.get("vpn") and entry["vpn"].get("spoke_public_key") != (session.get("vpn") or {}).get("spoke_public_key"):
            await vpn.release(entry["vpn"])
    if session.get("vpn"):
        await vpn.release(session["vpn"])
    shared = session.get("shared_files_path")
    if shared and not shared.startswith(ephemeral_base() + os.sep) and session.get("username"):
        filesync.push_later(session["username"], shared)
    paths = [session.get("host_mount_path"), session.get("shared_files_path"), *session.get("cleanroom_homes", [])]
    for path in dict.fromkeys(paths):
        if path and path.startswith(ephemeral_base() + os.sep):
            # Deleting a cleanroom home on network storage takes long; nobody waits for it.
            task = asyncio.create_task(asyncio.to_thread(shutil.rmtree, path, ignore_errors=True))
            _removals.add(task)
            task.add_done_callback(_removals.discard)
    logger.info("[%s] Session stopped and cleaned up successfully.", session_id)


async def reconcile_sessions() -> None:
    """Stop sessions whose instance ended and remove instances no session references.

    An instance of another app in a room is dropped from the session when it
    ends. A backend that cannot be asked skips the pass, so an outage never
    reads as ended sessions; unreferenced instances are left alone for the
    provider's `orphan_grace`, while a launch may still own them.
    """
    provider = get_provider()
    referenced: set[str] = set()
    changed = False
    quota.tick()
    await presence.watch(quota.watched())
    for session_id, reason in quota.overdue():
        logger.info("[%s] Ending the session: %s.", session_id, reason)
        await stop_session(session_id)
    try:
        owned = await provider.managed_instances()
        for session_id, data in list(state.sessions.items()):
            registry = data.get("container_registry") or {}
            referenced.update(entry["instance_id"] for entry in registry.values())
            referenced.add(data.get("instance_id", ""))
            if not data.get("instance_id") or not await provider.is_running(data["instance_id"]):
                logger.info("[%s] Session instance ended; stopping the session.", session_id)
                await stop_session(session_id)
                continue
            for app_id, entry in list(registry.items()):
                if entry["instance_id"] != data["instance_id"] and not await provider.is_running(
                    entry["instance_id"]
                ):
                    logger.info("[%s] Instance of app %s ended.", session_id, app_id)
                    del registry[app_id]
                    changed = True
    except Exception as exc:  # noqa: BLE001
        logger.warning("Could not reconcile sessions with the backend: %s", exc)
        return
    if changed:
        await config_store.save_sessions()
    cutoff = time.time() - provider.orphan_grace
    for instance_id, created_at in owned.items():
        if instance_id not in referenced and created_at < cutoff:
            logger.info("Removing instance %s, which no session references.", instance_id)
            try:
                await provider.stop(instance_id)
            except Exception as exc:  # noqa: BLE001 - tried again on the next pass
                logger.error("Could not remove instance %s: %s", instance_id, exc)
    await vpn.reconcile()
