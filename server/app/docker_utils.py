"""Docker host helpers: client access, self-inspection, GPUs, and images.

Everything that talks to the Docker daemon outside of a launch goes through
this module so the rest of the server never creates its own client.
"""

from __future__ import annotations

import asyncio
import logging
import os
import re
import shutil
import time
from typing import Any

import docker
from docker.errors import DockerException, ImageNotFound, NotFound

from . import progress
from .settings import settings
from .state import state

logger = logging.getLogger(__name__)

_CLIENT: docker.DockerClient | None = None
_PODMAN: bool | None = None


def get_docker_client() -> docker.DockerClient:
    """Return the shared Docker client, creating it on first use.

    Returns:
        A `DockerClient` connected from the environment.

    Raises:
        RuntimeError: If the daemon cannot be reached.
    """
    global _CLIENT
    if _CLIENT is None:
        try:
            client = docker.from_env()
            client.ping()
        except Exception as exc:  # noqa: BLE001
            logger.error("Could not connect to Docker daemon: %s", exc)
            raise RuntimeError("Failed to connect to Docker daemon.") from exc
        _CLIENT = client
    return _CLIENT


def local_image(client: docker.DockerClient, image: str) -> str:
    """Return the reference this node runs an image by, pulling it through its mirror when it is not here.

    Raises:
        APIError: If the pull fails.
    """
    from . import registries

    reference = registries.mirror(image)
    try:
        client.images.get(reference)
    except ImageNotFound:
        progress.step("image", image=reference)
        client.images.pull(reference, auth_config=registries.docker_auth(reference))
    return reference


async def prune_dangling_images() -> None:
    """Remove dangling images left behind by pulls."""
    try:
        client = await asyncio.to_thread(get_docker_client)
        await asyncio.to_thread(client.images.prune, filters={"dangling": True})
        logger.info("Successfully cleaned up dangling images.")
    except Exception as exc:  # noqa: BLE001
        logger.error("Failed to prune dangling images: %s", exc)


class NameTaken(RuntimeError):
    """Docker runs another container under the name this server would go by."""


def engine_is_podman() -> bool:
    """Return whether the engine behind the socket is Podman, which serves Docker's API with its own GPU devices.

    The answer is read once from the engine's version; an engine that does not
    answer counts as Docker.
    """
    global _PODMAN
    if _PODMAN is None:
        try:
            components = get_docker_client().version().get("Components") or []
        except Exception:  # noqa: BLE001 - an engine that cannot be asked keeps Docker's behavior
            return False
        _PODMAN = any("podman" in str(component.get("Name", "")).lower() for component in components)
    return _PODMAN


MOUNTINFO = "/proc/self/mountinfo"
"""The mounts of this process, among them the files its container runtime gave it."""

CONTAINER_MARKERS = ("/.dockerenv", "/run/.containerenv")
"""The files Docker and Podman place at a container's root, which a host has none of."""


def _own_id() -> str:
    """Return the id of the container this process runs in, as its mounts show it, or `""` on a host.

    Docker keeps a container's files under `containers/<id>/`, and Podman
    under `overlay-containers/<id>/userdata/`.
    """
    try:
        with open(MOUNTINFO, encoding="utf-8") as handle:
            found = re.search(r"/(?:overlay-)?containers/([0-9a-f]{64})/", handle.read())
    except OSError:
        return ""
    return found.group(1) if found else ""


def _taken(container: Any) -> NameTaken:
    return NameTaken(
        f"Docker runs another container, '{container.name}', under this server's name. A server's name is its "
        "identity: its sessions, its records, and its place in a cluster go by it. Stop that container, or give "
        "this server a name of its own (its container's name and host name, or SEALSKIN_NODE_NAME)."
    )


def _own_container(client: docker.DockerClient) -> Any | None:
    """Return the server's own container, or `None` on a host or when Docker holds no container of this process.

    The server's own container is the one whose host name is this process's:
    the container Docker knows by that name or id, else the one named
    `sealskin` exactly. A container that merely carries the name is another
    server's, whose mounts and sessions are not this one's to use.

    Raises:
        NameTaken: When the container found by this process's host name is not the one the process runs in, or
            a running container is named as `node_name` names this server: two servers would then go by one name.
    """
    hostname = os.uname()[1]
    own = _own_id()
    for candidate in (hostname, "sealskin"):
        try:
            found = client.containers.get(candidate)
        except NotFound:
            continue
        if found.attrs.get("Config", {}).get("Hostname") == hostname or found.id.startswith(hostname):
            running = getattr(found, "status", "running") == "running"
            if (own and found.id != own) or (not own and not any(map(os.path.exists, CONTAINER_MARKERS)) and running):
                raise _taken(found)
            return found
    if settings.node_name:
        try:
            named = client.containers.get(settings.node_name)
        except NotFound:
            return None
        if getattr(named, "status", "") == "running" and named.id != own:
            raise _taken(named)
    return None


def own_container_name() -> str:
    """Return the name of the server's own container, or `""` on a host or when Docker does not answer.

    A container's short id is its default host name and changes each time it
    is recreated, while its name stays, so the cluster identity of a node in
    Docker is taken from the name.
    """
    if not os.path.exists("/var/run/docker.sock"):
        return ""
    try:
        container = _own_container(get_docker_client())
    except Exception:  # noqa: BLE001 - the host name stands in when Docker cannot be asked; a taken name stops the start in `inspect_self_container`
        return ""
    return container.name if container is not None else ""


async def inspect_self_container() -> None:
    """Discover mount mappings, ports, and network of the server's own container.

    Populates `state.path_prefix_map`, `state.discovered_api_port`,
    `state.discovered_session_port`, `state.discovered_network`,
    `state.host_address`, and `state.instance_name` (the container's name,
    else the host name). The
    container is the one `_own_container` finds.

    Raises:
        NameTaken: When another container runs under this server's name, which stops the server from starting.
    """
    state.discovered_api_port = settings.api_port
    state.discovered_session_port = settings.session_port
    state.instance_name = os.uname()[1]
    if not os.path.exists("/var/run/docker.sock"):
        logger.info("Docker socket not found. Assuming running on host.")
        return

    container = None
    try:
        client = await asyncio.to_thread(get_docker_client)
        hostname = os.uname()[1]
        container = await asyncio.to_thread(_own_container, client)
        if container is None:
            logger.warning(
                "Could not find this server's own container by host name '%s' or the name 'sealskin'. "
                "Path remapping will be disabled.",
                hostname,
            )
            return

        logger.info("Found self-container '%s'. Inspecting mounts.", container.name)
        state.instance_name = container.name
        for mount in container.attrs.get("Mounts", []) or []:
            host_path = mount.get("Source")
            container_path = mount.get("Destination")
            if host_path and container_path:
                state.path_prefix_map[container_path] = host_path

        if state.path_prefix_map:
            logger.info("Detected container mount prefixes: %s", state.path_prefix_map)
        else:
            logger.warning("Could not find any usable mount points on the current container.")
    except NameTaken as exc:
        logger.critical("%s", exc)
        raise
    except (DockerException, RuntimeError) as exc:
        logger.warning("Could not inspect self in Docker. Path mapping disabled. Error: %s", exc)
        return
    except Exception as exc:  # noqa: BLE001
        logger.error("An unexpected error occurred during Docker self-inspection: %s", exc)
        return

    from .vpn import NAME_PREFIX

    network_settings = container.attrs.get("NetworkSettings", {})
    # The server joins its gateways' networks to reach their sessions, and stays on one left over from before a
    # restart; none of them is a way out.
    networks = {
        name: network
        for name, network in (network_settings.get("Networks") or {}).items()
        if not name.startswith(NAME_PREFIX)
    }
    if networks:
        state.discovered_network = list(networks.keys())[0]
        state.host_address = networks[state.discovered_network].get("Gateway") or state.host_address
        logger.info("Discovered self-container network: %s", state.discovered_network)
    else:
        # Rootless Podman's default, `pasta`, gives a container no network another container can join.
        logger.error(
            "This server's container is on no network (network mode '%s'), so it cannot reach the sessions it "
            "starts. Run it on a network of its own, such as one made with `podman network create sealskin` "
            "and joined with `--network sealskin`.",
            container.attrs.get("HostConfig", {}).get("NetworkMode", ""),
        )

    ports = network_settings.get("Ports", {}) or {}
    if not ports:
        logger.info("Container '%s' has no port mappings to inspect.", container.name)
        return

    api_internal = f"{settings.api_port}/tcp"
    session_internal = f"{settings.session_port}/tcp"
    if ports.get(api_internal):
        if host_port := ports[api_internal][0].get("HostPort"):
            state.discovered_api_port = int(host_port)
            logger.info(
                "Discovered external API port mapping: %s -> %s",
                settings.api_port,
                state.discovered_api_port,
            )
    if ports.get(session_internal):
        if host_port := ports[session_internal][0].get("HostPort"):
            state.discovered_session_port = int(host_port)
            logger.info(
                "Discovered external Session port mapping: %s -> %s",
                settings.session_port,
                state.discovered_session_port,
            )


def translate_path_to_host(internal_path: str) -> str:
    """Map a path inside the server container to the equivalent host path.

    Args:
        internal_path: Absolute path as seen by the server process.

    Returns:
        The host path when a mount prefix matches, otherwise the input.
    """
    if not state.path_prefix_map or not internal_path:
        return internal_path

    for container_prefix in sorted(state.path_prefix_map, key=len, reverse=True):
        if internal_path == container_prefix or internal_path.startswith(container_prefix + "/"):
            host_prefix = state.path_prefix_map[container_prefix]
            relative_path = os.path.relpath(internal_path, container_prefix)
            if relative_path == ".":
                return host_prefix
            translated = os.path.join(host_prefix, relative_path)
            logger.debug("Translated path '%s' -> '%s'", internal_path, translated)
            return translated

    return internal_path


def read_cpu_model() -> None:
    """Read the CPU model name from `/proc/cpuinfo` into `state.cpu_model`."""
    try:
        with open("/proc/cpuinfo", encoding="utf-8") as handle:
            for line in handle:
                if "model name" in line:
                    state.cpu_model = line.split(":", 1)[1].strip()
                    logger.info("Detected CPU Model: %s", state.cpu_model)
                    break
    except Exception as exc:  # noqa: BLE001
        logger.warning("Could not read CPU model from /proc/cpuinfo: %s", exc)


def get_system_stats() -> dict[str, Any]:
    """Return CPU model and storage usage, cached for one minute.

    Returns:
        Dictionary with `cpu_model`, `disk_total`, and `disk_used`.
    """
    now = time.time()
    cache = state.system_stats_cache
    if cache["data"] and (now - cache["timestamp"] < 60):
        return cache["data"]

    try:
        usage = shutil.disk_usage(settings.storage_path)
        stats = {
            "cpu_model": state.cpu_model,
            "disk_total": usage.total,
            "disk_used": usage.used,
        }
        cache["data"] = stats
        cache["timestamp"] = now
        return stats
    except Exception as exc:  # noqa: BLE001
        logger.error("Failed to get system stats: %s", exc)
        return {"cpu_model": state.cpu_model, "disk_total": None, "disk_used": None}


PCI_IDS_PATHS = ("/usr/share/hwdata/pci.ids", "/usr/share/misc/pci.ids", "/usr/share/pci.ids")
"""Where distributions keep the PCI ID database that names a GPU by its vendor and device numbers."""

NVIDIA_GPUS_DIR = "/proc/driver/nvidia/gpus"
"""The NVIDIA driver's directory of its GPUs, one per PCI address, each naming its model."""

VENDOR_NAMES = {"8086": "Intel", "1002": "AMD", "10de": "NVIDIA"}
"""The short names of the vendors whose GPUs are common, where the database gives a company's full name."""


def _pci_name(vendor: str, device: str) -> str | None:
    """Return the vendor and model the PCI ID database gives a device, such as `Intel HD Graphics 630`."""
    path = next((p for p in PCI_IDS_PATHS if os.path.isfile(p)), None)
    if not path:
        return None
    vendor_name = None
    try:
        with open(path, encoding="utf-8", errors="replace") as ids:
            for line in ids:
                # Comments sit inside a vendor's block as well as between blocks.
                if line.startswith("#") or not line.strip():
                    continue
                if vendor_name is None:
                    if line[:4].lower() == vendor and line[4:6] == "  ":
                        vendor_name = VENDOR_NAMES.get(vendor) or line[6:].strip()
                    continue
                if not line.startswith("\t"):
                    break
                if line[1:5].lower() == device and line[5:7] == "  ":
                    model = line[7:].strip()
                    # A bracket holds the product name beside the chip's codename, as in `GM206GLM [Quadro M2200]`.
                    bracket = re.search(r"\[([^\]]+)\]", model)
                    return f"{vendor_name} {bracket.group(1) if bracket else model}"
    except OSError:
        return None
    return None


def gpu_model(device_dir: str, driver: str) -> str | None:
    """Return the model of the GPU behind a DRM device, or `None` when nothing on the node names it.

    The NVIDIA driver names its GPUs itself; every other GPU is looked up by
    its PCI vendor and device numbers in the PCI ID database, when the node
    has one.

    Args:
        device_dir: The device's sysfs directory, such as `/sys/class/drm/renderD128/device`.
        driver: The kernel driver bound to it.
    """
    if driver == "nvidia":
        information = os.path.join(NVIDIA_GPUS_DIR, os.path.basename(os.path.realpath(device_dir)), "information")
        try:
            with open(information, encoding="utf-8") as info:
                model = next((line.split(":", 1)[1].strip() for line in info if line.startswith("Model:")), "")
        except OSError:
            model = ""
        if model:
            return model if model.upper().startswith("NVIDIA") else f"NVIDIA {model}"
    try:
        vendor, device = (_pci_number(os.path.join(device_dir, name)) for name in ("vendor", "device"))
    except OSError:
        return None
    return _pci_name(vendor, device)


def _pci_number(path: str) -> str:
    """Return a sysfs PCI number such as `0x8086` the way the PCI ID database writes it, `8086`."""
    with open(path, encoding="utf-8") as number:
        return number.read().strip().lower().removeprefix("0x")


def scan_render_nodes() -> list[dict[str, Any]]:
    """Return the render nodes under `/sys/class/drm` as GPU descriptors.

    NVIDIA nodes are typed `nvidia` and numbered in order for the runtime's
    device request; every other driver is `dri3`. Each carries its `model`
    when `gpu_model` finds one.
    """
    drm_root = "/sys/class/drm"
    try:
        render_devices = sorted(
            [name for name in os.listdir(drm_root) if name.startswith("renderD")],
            key=lambda name: int(name.replace("renderD", "")),
        )
    except FileNotFoundError:
        logger.info("No DRM devices found. No GPUs will be available.")
        return []
    except Exception as exc:  # noqa: BLE001
        logger.error("An unexpected error occurred during GPU detection: %s", exc)
        return []

    gpus: list[dict[str, Any]] = []
    nvidia_index = 0
    for device_name in render_devices:
        driver_link = os.path.join(drm_root, device_name, "device", "driver")
        try:
            driver = os.path.basename(os.path.realpath(driver_link))
        except OSError:
            continue
        if not driver or not os.path.exists(driver_link):
            continue
        gpu_info: dict[str, Any] = {"device": f"/dev/dri/{device_name}", "driver": driver}
        model = gpu_model(os.path.join(drm_root, device_name, "device"), driver)
        if model:
            gpu_info["model"] = model
        if driver == "nvidia":
            gpu_info["type"] = "nvidia"
            gpu_info["index"] = nvidia_index
            nvidia_index += 1
        else:
            gpu_info["type"] = "dri3"
        gpus.append(gpu_info)
    return gpus


def record_image_metadata(image_name: str, info: dict[str, Any] | None) -> None:
    """Write local image digest fields from `info` into `state.image_metadata`."""
    entry = state.image_metadata.setdefault(image_name, {})
    if info:
        entry["id"] = info["id"]
        entry["sha"] = info["short_id"]
        entry["digests"] = info["digests"]
    else:
        entry["id"] = None
        entry["sha"] = None
        entry["digests"] = []


async def get_and_cache_image_metadata(image_name: str, force_refresh: bool = False) -> None:
    """Record the local id and digests of an image in `state.image_metadata`.

    Args:
        image_name: Image reference such as `ghcr.io/org/app:latest`.
        force_refresh: Re-query Docker even when a digest is cached.
    """
    if (
        not force_refresh
        and image_name in state.image_metadata
        and "sha" in state.image_metadata[image_name]
        and "id" in state.image_metadata[image_name]
    ):
        return

    from .providers import get_provider

    info = await get_provider().get_local_image_info(image_name)
    record_image_metadata(image_name, info)


async def pull_and_cache_image(image_name: str) -> None:
    """Pull an image in the background, refresh its cached digest, and bake the recipes built on it.

    Args:
        image_name: Image reference to pull.
    """
    if state.pull_status.get(image_name) == "pulling":
        logger.info("Pull for image '%s' is already in progress.", image_name)
        return

    from .providers import get_provider

    state.pull_status[image_name] = "pulling"
    try:
        logger.info("Starting background pull for image '%s'...", image_name)
        await get_provider().pull_image(image_name)
        await get_and_cache_image_metadata(image_name, force_refresh=True)
        state.image_metadata.setdefault(image_name, {})["last_checked_at"] = time.time()
        logger.info("Background pull for '%s' completed successfully.", image_name)
        from . import bakery, webclient

        await webclient.export_quietly(image_name)
        await bakery.base_pulled(image_name)
    except Exception as exc:  # noqa: BLE001
        logger.error("Background pull for image '%s' failed: %s", image_name, exc)
    finally:
        state.pull_status.pop(image_name, None)
