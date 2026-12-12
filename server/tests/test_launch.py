"""Launch spec assembly."""

import asyncio
import os
import re

import pytest
from fastapi import HTTPException
from pydantic import ValidationError

from app import launch
from app.models import InstalledApp, LaunchRequestURL
from app.settings import settings
from app.state import state


def make_app(**overrides):
    data = {
        "id": "app-1",
        "name": "Firefox",
        "logo": "x",
        "url": "x",
        "source": "Test Store",
        "source_app_id": "firefox",
        "provider": "docker",
        "home_directories": True,
        "users": ["all"],
        "groups": [],
        "app_template": "Default",
        "provider_config": {
            "image": "img:latest",
            "port": 3000,
            "nvidia_support": False,
            "dri3_support": True,
            "type": "browser",
            "url_support": True,
            "open_support": False,
            "extensions": [],
            "env": [{"name": "APP_ENV", "value": "1"}],
            "docker_overrides": {"devices": ["/dev/snd"]},
        },
    }
    data.update(overrides)
    return InstalledApp(**data)


@pytest.mark.parametrize("url", ["--renderer-cmd-prefix=/bin/sh", "javascript:alert(1)", "file:///etc/passwd", "https://a b", "", "https://ok.example/\n--flag"])
def test_a_launch_takes_a_web_address_alone(url):
    with pytest.raises(ValidationError):
        LaunchRequestURL(url=url, application_id="firefox")


def test_a_launch_takes_web_ftp_and_magnet_addresses():
    for url in ("https://example.org/a?b=c#d", "http://10.0.0.1:8080/", "ftp://example.org/file", "magnet:?xt=urn:btih:abc"):
        assert LaunchRequestURL(url=url, application_id="firefox").url == url


def test_build_launch_spec_env_volumes_and_overrides(tmp_path):
    state.app_templates["Default"] = {
        "name": "Default",
        "settings": {"TITLE": "Hi", "DOCKER_DEVICES": "/dev/dri/renderD128", "DOCKER_SHM_SIZE": "2g"},
    }
    home = tmp_path / "home"
    shared = tmp_path / "shared"
    home.mkdir()
    app = make_app()
    spec = launch.build_launch_spec(
        app,
        "sess",
        base_env=launch.session_base_env("sess", "u", "p", None),
        extra_env={"SEALSKIN_URL": "https://example.com"},
        language="de_DE.UTF-8",
        wayland_mode=True,
        gpu_config={"type": "dri3", "device": "/dev/dri/renderD128"},
        host_mount_path=str(home),
        shared_files_path=str(shared),
    )
    assert spec.env["SUBFOLDER"] == "/sess/"
    assert spec.env["PIXELFLUX_WAYLAND"] == "true"
    assert spec.env["TITLE"] == "Hi"
    assert "DOCKER_DEVICES" not in spec.env
    assert spec.env["LC_ALL"] == "de_DE.UTF-8"
    assert spec.env["APP_ENV"] == "1"
    assert spec.env["DRI_NODE"] == "/dev/dri/renderD128"
    assert spec.launch_context == {"type": "url", "value": "https://example.com"}
    overrides = spec.app_config["provider_config"]["docker_overrides"]
    assert overrides["devices"] == ["/dev/snd", "/dev/dri/renderD128"]
    assert overrides["shm_size"] == "2g"
    assert set(spec.volumes) == {str(home), str(shared)}
    assert os.path.isdir(home / "Desktop" / "files")
    kwargs = spec.provider_kwargs("sess")
    assert kwargs["env_vars"] is spec.env and "is_collaboration" not in kwargs


def test_a_template_names_the_session_pod_template_outside_the_environment(tmp_path):
    for value, expected in ((" cad-workstation ", "cad-workstation"), ("", None)):
        state.app_templates["Default"] = {"name": "Default", "settings": {"TITLE": "Hi", "KUBERNETES_POD_TEMPLATE": value}}
        spec = launch.build_launch_spec(
            make_app(),
            "sess",
            base_env=launch.session_base_env("sess", "u", "p", None),
            extra_env=None,
            language=None,
            wayland_mode=False,
            gpu_config=None,
            host_mount_path=str(tmp_path),
            shared_files_path=None,
        )
        assert spec.env["TITLE"] == "Hi" and "KUBERNETES_POD_TEMPLATE" not in spec.env
        assert spec.app_config["provider_config"].get("pod_template") == expected
    overlay = "spec:\n  runtimeClassName: gvisor\n"
    for value, expected in ((overlay, overlay), (" \n", None)):
        state.app_templates["Default"] = {"name": "Default", "settings": {"KUBERNETES_POD_OVERLAY": value}}
        spec = launch.build_launch_spec(
            make_app(),
            "sess",
            base_env=launch.session_base_env("sess", "u", "p", None),
            extra_env=None,
            language=None,
            wayland_mode=False,
            gpu_config=None,
            host_mount_path=str(tmp_path),
            shared_files_path=None,
        )
        assert "KUBERNETES_POD_OVERLAY" not in spec.env
        assert spec.app_config["provider_config"].get("pod_overlay") == expected
    # Nor does a store entry carry one in: only the template's setting reaches the provider.
    state.app_templates["Default"] = {"name": "Default", "settings": {}}
    entry = make_app().model_dump()
    entry["provider_config"]["pod_overlay"] = "spec: {serviceAccountName: sealskin}"
    entry["provider_config"]["pod_template"] = "sealskin-session"
    spec = launch.build_launch_spec(
        InstalledApp(**entry),
        "sess",
        base_env=launch.session_base_env("sess", "u", "p", None),
        extra_env=None,
        language=None,
        wayland_mode=False,
        gpu_config=None,
        host_mount_path=str(tmp_path),
        shared_files_path=None,
    )
    assert "pod_overlay" not in spec.app_config["provider_config"] and "pod_template" not in spec.app_config["provider_config"]
    assert launch.valid_pod_template_name("cad-workstation") and launch.valid_pod_template_name("a.b-1")
    for name in ("../secrets/x", "Cad", "-cad", "cad-", "a" * 254, "cad/x", "cad?x"):
        assert not launch.valid_pod_template_name(name), name


def test_docker_env_joins_the_session_environment(tmp_path):
    state.app_templates["Default"] = {
        "name": "Default",
        "settings": {"DOCKER_ENV": "EXTRA=1,APP_ENV=template", "DOCKER_BIND_MOUNTS": "/srv:/srv:ro"},
    }
    spec = launch.build_launch_spec(
        make_app(),
        "sess",
        base_env=launch.session_base_env("sess", "u", "p", None),
        extra_env=None,
        language=None,
        wayland_mode=False,
        gpu_config={"type": "nvidia", "device": "nvidia.com/gpu", "resource": "nvidia.com/gpu"},
        host_mount_path=str(tmp_path),
        shared_files_path=None,
    )
    assert spec.env["EXTRA"] == "1" and spec.env["SUBFOLDER"] == "/sess/" and spec.env["PASSWORD"] == "p"
    assert spec.env["APP_ENV"] == "1"
    assert "DRI_NODE" not in spec.env
    overrides = spec.app_config["provider_config"]["docker_overrides"]
    assert "environment" not in overrides and overrides["volumes"] == ["/srv:/srv:ro"]
    assert set(spec.volumes) == {str(tmp_path)}


def test_docker_bind_mounts_keep_session_volumes():
    from app.providers.docker_provider import _bind_volumes

    assert _bind_volumes(["/srv:/srv:ro", "/data:/mnt", "bad"]) == {
        "/srv": {"bind": "/srv", "mode": "ro"},
        "/data": {"bind": "/mnt", "mode": "rw"},
    }
    assert _bind_volumes({"/a": {"bind": "/b", "mode": "rw"}}) == {"/a": {"bind": "/b", "mode": "rw"}}
    assert _bind_volumes(None) == {}


async def test_docker_session_containers_are_named_after_the_session(monkeypatch):
    """The container carries the `sealskin-` prefix and the session's first eight characters, and a
    session's second application gets a name of its own."""
    from types import SimpleNamespace

    from app.providers import docker_provider

    runs = []

    def run(**kwargs):
        runs.append(kwargs)
        return SimpleNamespace(id="c1", short_id="c1", attrs={}, reload=lambda: None)

    client = SimpleNamespace(images=SimpleNamespace(get=lambda _image: None), containers=SimpleNamespace(run=run))
    monkeypatch.setattr(docker_provider, "get_docker_client", lambda: client)

    async def ready(self, *_args, **_kwargs):
        return "10.0.0.2"

    monkeypatch.setattr(docker_provider.DockerProvider, "_wait_until_ready", ready)
    provider = docker_provider.DockerProvider({"provider_config": {"image": "img:latest", "port": 3000}})
    for _ in range(2):
        await provider.launch("0123abcd-4567-89ef-0123-456789abcdef", {})
    names = [run["name"] for run in runs]
    assert all(re.fullmatch(r"sealskin-0123abcd-[0-9a-f]{6}", name) for name in names), names
    assert names[0] != names[1]


async def test_a_session_on_the_hosts_network_is_reached_at_the_hosts_address(monkeypatch):
    """A template's network mode replaces the server's network, a session on the host's network is
    reached where the server reaches the host, and one whose port is taken there is refused."""
    import asyncio
    from types import SimpleNamespace

    from fastapi import HTTPException

    from app.providers import docker_provider
    from app.state import state

    runs = []

    def run(**kwargs):
        runs.append(kwargs)
        attrs = {"HostConfig": {"NetworkMode": "host"}, "NetworkSettings": {"Networks": {"host": {"IPAddress": ""}}}}
        return SimpleNamespace(id="c1", short_id="c1", attrs=attrs, reload=lambda: None)

    client = SimpleNamespace(images=SimpleNamespace(get=lambda _image: None), containers=SimpleNamespace(run=run))
    monkeypatch.setattr(docker_provider, "get_docker_client", lambda: client)

    async def ready(self, _session_id, current_ip, *_args, **_kwargs):
        return await current_ip()

    monkeypatch.setattr(docker_provider.DockerProvider, "_wait_until_ready", ready)
    taken = await asyncio.start_server(lambda _r, w: w.close(), "127.0.0.1", 0)
    free = await asyncio.start_server(lambda _r, w: w.close(), "127.0.0.1", 0)
    free_port = free.sockets[0].getsockname()[1]
    free.close()
    await free.wait_closed()
    monkeypatch.setattr(state, "host_address", "127.0.0.1")
    config = {"image": "img:latest", "port": free_port, "docker_overrides": {"network_mode": "host"}}
    provider = docker_provider.DockerProvider({"provider_config": config})

    launched = await provider.launch("0123abcd-4567-89ef-0123-456789abcdef", {}, network="sealskin")
    assert "network" not in runs[-1] and runs[-1]["network_mode"] == "host"
    assert launched["ip"] == "127.0.0.1" and launched["port"] == free_port

    config["port"] = taken.sockets[0].getsockname()[1]
    with pytest.raises(HTTPException) as refused:
        await provider.launch("0123abcd-4567-89ef-0123-456789abcdef", {}, network="sealskin")
    assert refused.value.status_code == 409 and len(runs) == 1
    taken.close()
    await taken.wait_closed()

    del config["docker_overrides"]
    await provider.launch("0123abcd-4567-89ef-0123-456789abcdef", {}, network="sealskin")
    assert runs[-1]["network"] == "sealskin" and "network_mode" not in runs[-1]


async def test_launches_on_the_hosts_network_take_its_port_one_at_a_time(monkeypatch):
    """Sessions on the host's network, by the template or by the server's own network, take the port in turn:
    of two launched at once one starts and the other is refused once the first answers there."""
    import asyncio
    from types import SimpleNamespace

    from fastapi import HTTPException

    from app.providers import docker_provider
    from app.state import state

    runs = []

    def run(**kwargs):
        runs.append(kwargs)
        attrs = {"HostConfig": {"NetworkMode": "host"}, "NetworkSettings": {"Networks": {"host": {"IPAddress": ""}}}}
        return SimpleNamespace(id="c1", short_id="c1", attrs=attrs, reload=lambda: None)

    client = SimpleNamespace(images=SimpleNamespace(get=lambda _image: None), containers=SimpleNamespace(run=run))
    monkeypatch.setattr(docker_provider, "get_docker_client", lambda: client)
    probe = await asyncio.start_server(lambda _r, w: w.close(), "127.0.0.1", 0)
    port = probe.sockets[0].getsockname()[1]
    probe.close()
    await probe.wait_closed()
    servers = []

    async def ready(self, _session_id, current_ip, *_args, **_kwargs):
        await asyncio.sleep(0.2)
        servers.append(await asyncio.start_server(lambda _r, w: w.close(), "127.0.0.1", port))
        return await current_ip()

    monkeypatch.setattr(docker_provider.DockerProvider, "_wait_until_ready", ready)
    monkeypatch.setattr(state, "host_address", "127.0.0.1")
    for overrides, network in (({"network_mode": "host"}, "sealskin"), ({}, "host")):
        provider = docker_provider.DockerProvider({"provider_config": {"image": "img:latest", "port": port, "docker_overrides": overrides}})
        launched = await asyncio.gather(
            provider.launch("0123abcd-4567-89ef-0123-456789abcdef", {}, network=network),
            provider.launch("4567abcd-4567-89ef-0123-456789abcdef", {}, network=network),
            return_exceptions=True,
        )
        assert launched[0]["ip"] == "127.0.0.1" and launched[0]["port"] == port
        assert isinstance(launched[1], HTTPException) and launched[1].status_code == 409
        servers.pop().close()
    assert len(runs) == 2


async def test_an_nvidia_session_asks_podman_for_its_gpu_as_a_cdi_device(monkeypatch):
    """Podman ignores Docker's `nvidia` runtime and an index request; it gives a GPU only as a CDI device."""
    import threading
    from types import SimpleNamespace

    from docker.errors import APIError
    from fastapi import HTTPException

    from app.providers import docker_provider

    runs = []

    def run(**kwargs):
        runs.append(kwargs)
        return SimpleNamespace(id="c1", short_id="c1", attrs={}, reload=lambda: None)

    client = SimpleNamespace(images=SimpleNamespace(get=lambda _image: None), containers=SimpleNamespace(run=run))
    monkeypatch.setattr(docker_provider, "get_docker_client", lambda: client)

    async def ready(self, *_args, **_kwargs):
        return "10.0.0.2"

    monkeypatch.setattr(docker_provider.DockerProvider, "_wait_until_ready", ready)
    provider = docker_provider.DockerProvider({"provider_config": {"image": "img:latest", "port": 3000}})
    gpu = {"type": "nvidia", "index": 1, "device": "/dev/dri/renderD129"}

    monkeypatch.setattr(docker_provider, "engine_is_podman", lambda: False)
    await provider.launch("0123abcd-4567-89ef-0123-456789abcdef", {}, gpu_config=gpu)
    docker_run = runs.pop()
    assert docker_run["runtime"] == "nvidia" and docker_run["device_requests"][0]["DeviceIDs"] == ["1"]
    assert "/dev/nvidia-modeset:/dev/nvidia-modeset" in docker_run["devices"]

    asked_in = []

    def podman():
        asked_in.append(threading.current_thread())
        return True

    monkeypatch.setattr(docker_provider, "engine_is_podman", podman)
    await provider.launch("0123abcd-4567-89ef-0123-456789abcdef", {}, gpu_config=gpu)
    # The engine is asked off the event loop.
    assert asked_in and threading.main_thread() not in asked_in
    podman_run = runs.pop()
    assert "runtime" not in podman_run and podman_run["devices"] == []
    assert podman_run["device_requests"][0]["Driver"] == "cdi"
    assert podman_run["device_requests"][0]["DeviceIDs"] == ["nvidia.com/gpu=1"]

    def unresolvable(**_kwargs):
        raise APIError("500 Server Error", explanation="setting up CDI devices: unresolvable CDI devices nvidia.com/gpu=1")

    removed = []
    client.containers.run = unresolvable
    unstarted = {"status": "created", "session": "0123abcd-4567-89ef-0123-456789abcdef"}

    def get(name):
        labels = {docker_provider.SESSION_LABEL: unstarted["session"]}
        return SimpleNamespace(
            status=unstarted["status"],
            labels=labels,
            remove=lambda *, v=False: removed.append((name, v)),
        )

    client.containers.get = get
    with pytest.raises(HTTPException) as missing:
        await provider.launch("0123abcd-4567-89ef-0123-456789abcdef", {}, gpu_config=gpu)
    assert "nvidia-ctk cdi generate" in missing.value.detail
    # Podman leaves the container it created before the start failed, and it goes with the launch along with its volumes.
    assert len(removed) == 1 and removed[0][0].startswith("sealskin-0123abcd-") and removed[0][1] is True

    # A launch that fails on a name `docker_overrides` fixed finds another session's container under it, which stays,
    # running or not.
    removed.clear()
    for status in ("running", "created"):
        unstarted.update(status=status, session="fedcba98-7654-3210-fedc-ba9876543210")
        with pytest.raises(HTTPException):
            await provider.launch("0123abcd-4567-89ef-0123-456789abcdef", {}, gpu_config=gpu)
    # Nor does a container of this session that started after all.
    unstarted.update(status="running", session="0123abcd-4567-89ef-0123-456789abcdef")
    with pytest.raises(HTTPException):
        await provider.launch("0123abcd-4567-89ef-0123-456789abcdef", {}, gpu_config=gpu)
    assert removed == []


def test_the_engine_is_podman_when_its_version_names_a_podman_component(monkeypatch):
    from types import SimpleNamespace

    from app import docker_utils

    def engine(*names):
        version = {"Components": [{"Name": name} for name in names]}
        return SimpleNamespace(version=lambda: version)

    monkeypatch.setattr(docker_utils, "_PODMAN", None)
    monkeypatch.setattr(docker_utils, "get_docker_client", lambda: engine("Engine", "containerd", "runc"))
    assert docker_utils.engine_is_podman() is False
    monkeypatch.setattr(docker_utils, "_PODMAN", None)
    monkeypatch.setattr(docker_utils, "get_docker_client", lambda: engine("Podman Engine", "Conmon", "OCI Runtime (crun)"))
    assert docker_utils.engine_is_podman() is True

    def unreachable():
        raise RuntimeError("Failed to connect to Docker daemon.")

    monkeypatch.setattr(docker_utils, "_PODMAN", None)
    monkeypatch.setattr(docker_utils, "get_docker_client", unreachable)
    assert docker_utils.engine_is_podman() is False and docker_utils._PODMAN is None


def test_extract_docker_overrides_parsing():
    result = launch.extract_docker_overrides(
        {
            "DOCKER_PRIVILEGED": "true",
            "DOCKER_CAP_ADD": "SYS_ADMIN, NET_ADMIN",
            "DOCKER_ENV": "A=1,B=2",
            "DOCKER_CPU_SHARES": "notanumber",
            "NOT_DOCKER": "x",
        }
    )
    assert result == {
        "privileged": True,
        "cap_add": ["SYS_ADMIN", "NET_ADMIN"],
        "environment": {"A": "1", "B": "2"},
    }


def test_validate_gpu_rejects_unsupported():
    state.available_gpus.append({"device": "/dev/dri/renderD128", "driver": "nvidia", "type": "nvidia", "index": 0})
    app = make_app()
    assert launch.validate_gpu(None, {"gpu": True}, app) is None
    assert launch.validate_gpu("/dev/dri/renderD128", {"gpu": False}, app) is None
    with pytest.raises(HTTPException):
        launch.validate_gpu("/dev/dri/renderD128", {"gpu": True}, app)
    with pytest.raises(HTTPException):
        launch.validate_gpu("/dev/dri/renderD999", {"gpu": True}, app)
    assert launch.gpu_for_app({"type": "nvidia"}, app) is None


def test_auto_takes_a_gpu_of_the_kind_asked_for_and_the_kind_the_node_prefers(monkeypatch):
    igpu = {"device": "/dev/dri/renderD128", "driver": "i915", "type": "dri3"}
    nvidia = {"device": "/dev/dri/renderD129", "driver": "nvidia", "type": "nvidia", "index": 0}
    state.available_gpus[:] = [igpu, nvidia]
    both = make_app(provider_config={**make_app().provider_config.model_dump(), "nvidia_support": True})
    assert launch.validate_gpu("auto", {"gpu": True}, both) == igpu
    assert launch.validate_gpu("auto:nvidia", {"gpu": True}, both) == nvidia
    assert launch.validate_gpu("auto:dri3", {"gpu": True}, both) == igpu
    monkeypatch.setattr(settings, "node_gpu_prefer", "nvidia")
    assert launch.validate_gpu("auto", {"gpu": True}, both) == nvidia
    # The preferred kind gives way while a GPU of it is held alone.
    state.sessions["held"] = {"gpu_config": nvidia, "gpu_exclusive": True}
    assert launch.validate_gpu("auto", {"gpu": True}, both) == igpu
    with pytest.raises(HTTPException) as taken:
        launch.validate_gpu("auto:nvidia", {"gpu": True}, both)
    assert taken.value.status_code == 503
    with pytest.raises(HTTPException) as unsupported:
        launch.validate_gpu("auto:nvidia", {"gpu": True}, make_app())
    assert unsupported.value.status_code == 400
    with pytest.raises(HTTPException):
        launch.validate_gpu("auto:quantum", {"gpu": True}, both)
    state.available_gpus[:] = [igpu]
    with pytest.raises(HTTPException) as missing:
        launch.validate_gpu("auto:nvidia", {"gpu": True}, both)
    assert missing.value.status_code == 400 and "NVIDIA" in missing.value.detail


def test_a_preferred_kind_of_gpu_is_read_in_any_case_and_a_typo_is_reported(monkeypatch, caplog):
    nvidia = {"device": "/dev/dri/renderD129", "driver": "nvidia", "type": "nvidia", "index": 0}
    igpu = {"device": "/dev/dri/renderD128", "driver": "i915", "type": "dri3"}
    state.available_gpus[:] = [igpu, nvidia]
    for written in ("NVIDIA", " nvidia "):
        monkeypatch.setattr(settings, "node_gpu_prefer", written)
        assert launch.preferred_gpu_kind() == "nvidia"
    monkeypatch.setattr(settings, "node_gpus", "")
    caplog.clear()
    launch.check_gpu_settings()
    assert not caplog.records
    monkeypatch.setattr(settings, "node_gpu_prefer", "nvdia")
    assert launch.preferred_gpu_kind() == ""
    launch.check_gpu_settings()
    assert any("SEALSKIN_NODE_GPU_PREFER is 'nvdia'" in r.getMessage() for r in caplog.records)


def test_a_device_node_gpus_names_and_no_gpu_is_is_reported(monkeypatch, caplog):
    monkeypatch.setattr(settings, "node_gpu_prefer", "")
    monkeypatch.setattr(settings, "node_gpus", "/dev/dri/renderD128, renderD129")
    state.available_gpus[:] = [{"device": "/dev/dri/renderD128", "driver": "i915", "type": "dri3"}]
    caplog.clear()
    launch.check_gpu_settings()
    warned = [r.getMessage() for r in caplog.records if "SEALSKIN_NODE_GPUS" in r.getMessage()]
    assert len(warned) == 1 and "names renderD129," in warned[0] and "offers /dev/dri/renderD128" in warned[0]
    monkeypatch.setattr(settings, "node_gpus", "/dev/dri/renderD128")
    caplog.clear()
    launch.check_gpu_settings()
    assert not caplog.records


def test_a_node_offers_only_the_gpus_node_gpus_names(monkeypatch):
    from app.providers.base_provider import offered_gpus

    found = [{"device": "/dev/dri/renderD128"}, {"device": "/dev/dri/renderD129"}]
    assert offered_gpus(found) == found
    monkeypatch.setattr(settings, "node_gpus", " /dev/dri/renderD129 ,")
    assert offered_gpus(found) == [{"device": "/dev/dri/renderD129"}]


def test_a_gpu_is_named_by_its_model_where_the_node_can_name_it(monkeypatch, tmp_path):
    from app import docker_utils

    def device(name, vendor, number, address):
        target = tmp_path / "devices" / address
        (target / "driver").mkdir(parents=True)
        (target / "vendor").write_text(f"0x{vendor}\n")
        (target / "device").write_text(f"0x{number}\n")
        (tmp_path / "drm" / name).mkdir(parents=True)
        (tmp_path / "drm" / name / "device").symlink_to(target)
        return str(tmp_path / "drm" / name / "device")

    ids = tmp_path / "pci.ids"
    ids.write_text(
        "# comment\n1002  Advanced Micro Devices, Inc. [AMD/ATI]\n\t7480  Navi 33 [Radeon RX 7600/7600 XT/7600M XT/7600S/7700S / PRO W7600]\n"
        "\t7481  Navi 33 [Radeon Graphics]\n10de  NVIDIA Corporation\n\t1436  GM206GLM [Quadro M2200 Mobile]\n"
        "8086  Intel Corporation\n\t0001  Other\n# Kaby Lake\n\n\t591b  HD Graphics 630\n\t\t17aa 224d  ThinkPad P51\n"
        "1ae0  Google, Inc.\n\t0001  Virtual GPU\n"
    )
    nvidia = tmp_path / "nvidia"
    (nvidia / "0000:01:00.0").mkdir(parents=True)
    (nvidia / "0000:01:00.0" / "information").write_text("Model: \t\t Quadro M2200\nIRQ: 150\n")
    monkeypatch.setattr(docker_utils, "PCI_IDS_PATHS", (str(tmp_path / "missing"), str(ids)))
    monkeypatch.setattr(docker_utils, "NVIDIA_GPUS_DIR", str(nvidia))

    assert docker_utils.gpu_model(device("renderD128", "10de", "1436", "0000:01:00.0"), "nvidia") == "NVIDIA Quadro M2200"
    assert docker_utils.gpu_model(device("renderD129", "8086", "591b", "0000:00:02.0"), "i915") == "Intel HD Graphics 630"
    assert docker_utils.gpu_model(device("renderD130", "1ae0", "0001", "0000:00:03.0"), "virtio") == "Google, Inc. Virtual GPU"
    assert docker_utils.gpu_model(device("renderD133", "1002", "7481", "0000:03:00.0"), "amdgpu") == "AMD Radeon Graphics"
    # The database names the NVIDIA card too when its driver does not.
    assert docker_utils.gpu_model(device("renderD131", "10de", "1436", "0000:02:00.0"), "nvidia") == "NVIDIA Quadro M2200 Mobile"
    assert docker_utils.gpu_model(device("renderD132", "8086", "ffff", "0000:00:04.0"), "i915") is None
    monkeypatch.setattr(docker_utils, "PCI_IDS_PATHS", ())
    assert docker_utils.gpu_model(str(tmp_path / "drm" / "renderD129" / "device"), "i915") is None


def test_collaboration_initial_tokens():
    tokens = launch.collaboration_initial_tokens(
        {
            "controller_token": "c",
            "controller_slot": 1,
            "mk_owner_token": "v1",
            "viewers": [{"token": "v1", "slot": None}, {"token": "v2", "slot": 2}],
        }
    )
    assert tokens["c"] == {"role": "controller", "slot": 1, "mk_control": False}
    assert tokens["v1"]["mk_control"] is True and tokens["v2"]["mk_control"] is False


def test_collaboration_initial_tokens_slot_lists():
    """A participant holding several slots hands Selkies the list, and one
    holding one the number it always did."""
    tokens = launch.collaboration_initial_tokens(
        {
            "controller_token": "c",
            "controller_slot": [1],
            "viewers": [{"token": "v1", "slot": [3, 4]}, {"token": "v2", "slot": []}],
        }
    )
    assert tokens["c"]["slot"] == 1
    assert tokens["v1"]["slot"] == [3, 4]
    assert tokens["v2"]["slot"] is None


def test_resolve_timezone_prefers_valid_client_zone(monkeypatch):
    monkeypatch.setenv("TZ", "Europe/Berlin")
    assert launch.resolve_timezone("America/New_York") == "America/New_York"
    assert launch.resolve_timezone("UTC") == "UTC"
    assert launch.resolve_timezone("America/Argentina/Buenos_Aires") == "America/Argentina/Buenos_Aires"
    assert launch.resolve_timezone("Etc/GMT+5") == "Etc/GMT+5"


def test_resolve_timezone_falls_back_through_candidates(monkeypatch):
    monkeypatch.setenv("TZ", "Europe/Berlin")
    assert launch.resolve_timezone(None, "Asia/Tokyo") == "Asia/Tokyo"
    assert launch.resolve_timezone("not a zone", "Asia/Tokyo") == "Asia/Tokyo"
    assert launch.resolve_timezone(None) == "Europe/Berlin"
    assert launch.resolve_timezone("../etc/passwd") == "Europe/Berlin"
    assert launch.resolve_timezone("A" * 65) == "Europe/Berlin"
    assert launch.resolve_timezone(42) == "Europe/Berlin"
    monkeypatch.setenv("TZ", ":/etc/localtime")
    assert launch.resolve_timezone(None) == "Etc/UTC"
    monkeypatch.delenv("TZ")
    assert launch.resolve_timezone(None) == "Etc/UTC"
    assert launch.resolve_timezone() == "Etc/UTC"


def test_session_base_env_timezone(monkeypatch):
    monkeypatch.delenv("TZ", raising=False)
    assert launch.session_base_env("s", "u", "p", None)["TZ"] == "Etc/UTC"
    env = launch.session_base_env("s", "u", "p", None, "Australia/Sydney")
    assert env["TZ"] == "Australia/Sydney"
    assert launch.session_base_env("s", "u", "p", None, "bogus zone")["TZ"] == "Etc/UTC"


def test_hardening_env_from_user_settings():
    assert launch.hardening_env(None) == {}
    assert launch.hardening_env({"harden_container": False, "harden_openbox": False}) == {}
    assert launch.hardening_env({"harden_container": True}) == launch.HARDENING_ENV["harden_container"]
    both = launch.hardening_env({"harden_container": True, "harden_openbox": True})
    assert both["HARDEN_DESKTOP"] == "true"
    assert both["HARDEN_OPENBOX"] == "true"
    assert both["SELKIES_FILE_TRANSFERS"] == ""
    assert both["SELKIES_WM_KEYBINDS"] == "false"


def test_hardened_window_buttons_drop_close_only():
    assert launch.hardened_window_buttons({}) == "minimize,maximize"
    assert launch.hardened_window_buttons({"SELKIES_WM_BUTTONS": "close,maximize"}) == "maximize"
    assert launch.hardened_window_buttons({"SELKIES_WM_BUTTONS": "close"}) == "none"
    assert launch.hardened_window_buttons({"SELKIES_WM_BUTTONS": "none"}) == "none"
    assert launch.hardened_window_buttons({"DISABLE_WINDOW_BUTTONS": "true"}) == "none"


def test_build_launch_spec_forced_env_wins_and_legacy_keys_migrate(tmp_path):
    state.app_templates["Default"] = {
        "name": "Default",
        "settings": {
            "HARDEN_DESKTOP": "false",
            "SELKIES_FILE_TRANSFERS": "upload,download",
            "SELKIES_WM_KEYBINDS": "true",
            "SELKIES_WM_BUTTONS": "minimize,close",
            "SELKIES_H264_CRF": "10-40",
            "SELKIES_CLIPBOARD_IN_ENABLED": "false",
        },
    }
    app = make_app(provider_config={
        "image": "img:latest",
        "port": 3000,
        "nvidia_support": False,
        "dri3_support": True,
        "type": "browser",
        "url_support": True,
        "open_support": False,
        "extensions": [],
        "env": [{"name": "HARDEN_OPENBOX", "value": "false"}],
        "docker_overrides": {},
    })
    spec = launch.build_launch_spec(
        app,
        "sess",
        base_env=launch.session_base_env("sess", "u", "p", None),
        extra_env=None,
        language=None,
        wayland_mode=True,
        gpu_config=None,
        host_mount_path=None,
        shared_files_path=None,
        forced_env=launch.hardening_env({"harden_container": True, "harden_openbox": True}),
    )
    assert spec.env["HARDEN_DESKTOP"] == "true"
    assert spec.env["HARDEN_OPENBOX"] == "true"
    assert spec.env["SELKIES_FILE_TRANSFERS"] == ""
    assert spec.env["SELKIES_WM_KEYBINDS"] == "false"
    assert spec.env["SELKIES_WM_BUTTONS"] == "minimize"
    assert spec.env["SELKIES_VIDEO_CRF"] == "10-40"
    assert "SELKIES_H264_CRF" not in spec.env
    assert spec.env["SELKIES_ENABLE_CLIPBOARD"] == "out"
    assert "SELKIES_CLIPBOARD_IN_ENABLED" not in spec.env


def test_home_name_stays_in_the_callers_storage():
    for user, home in (("attacker", "work"), ("victim", "private")):
        os.makedirs(os.path.join(settings.storage_path, user, home))
    app = make_app()
    allowed = {"persistent_storage": True}

    def resolve(home_name):
        return asyncio.run(launch._resolve_storage(app, "s1", "attacker", allowed, home_name, None))

    own, _ = resolve("work")
    assert own == os.path.realpath(os.path.join(settings.storage_path, "attacker", "work"))
    for name in ("../victim/private", "../../etc", "/etc"):
        with pytest.raises(HTTPException) as refused:
            resolve(name)
        assert refused.value.status_code == 404, name


def test_template_editors_keep_docker_and_identity_settings_to_administrators():
    from app.routers.admin import editor_settings

    stored = {"TITLE": "Old", "DOCKER_DEVICES": "/dev/dri", "PUID": "1000"}
    assert editor_settings(stored, {"TITLE": "New"}) == {"TITLE": "New", "DOCKER_DEVICES": "/dev/dri", "PUID": "1000"}
    assert editor_settings(stored, {"PUID": 1000, "DOCKER_DEVICES": "/dev/dri"})["PUID"] == "1000"
    for change in ({"PUID": "0"}, {"PGID": "0"}, {"CUSTOM_USER": "abc"}, {"PASSWORD": "x"}, {"SUBFOLDER": "/"}, {"SELKIES_MASTER_TOKEN": "t"}, {"SELKIES_ALLOWED_ORIGINS": "*"}):
        with pytest.raises(HTTPException) as refused:
            editor_settings(stored, change)
        assert refused.value.status_code == 403 and "administrator" in refused.value.detail, change
    with pytest.raises(HTTPException) as refused:
        editor_settings(stored, {"DOCKER_PRIVILEGED": "true"})
    assert refused.value.status_code == 403
    placed = {"TITLE": "Old", "KUBERNETES_POD_TEMPLATE": "cad"}
    assert editor_settings(placed, {"TITLE": "New"}) == {"TITLE": "New", "KUBERNETES_POD_TEMPLATE": "cad"}
    for change in ({"KUBERNETES_POD_TEMPLATE": "privileged"}, {"KUBERNETES_ANYTHING": "x"}):
        with pytest.raises(HTTPException) as refused:
            editor_settings(placed, change)
        assert refused.value.status_code == 403, change
    assert set(launch.RESERVED_ENV) <= set(launch.session_base_env("s", "u", "p", "m"))


class _Provider:
    def __init__(self, app_config):
        self.app_config = app_config

    async def launch(self, **kwargs):
        _Provider.launched = (self.app_config, kwargs)
        return {"instance_id": "c2", "ip": "10.0.0.2", "port": 3000}


async def test_a_room_swap_caps_resources_and_keeps_the_network_rule(monkeypatch):
    from app import user_manager

    state.installed_apps["app-2"] = make_app(id="app-2", name="Chromium", provider_config={**make_app().provider_config.model_dump(), "docker_overrides": {"nano_cpus": 4_000_000_000}})
    state.sessions["s"] = {"username": "alice", "host_mount_path": launch.new_ephemeral_dir(), "container_registry": {}}
    monkeypatch.setattr(user_manager, "get_effective_settings", lambda _username: {"session_cpus": 2, "session_memory_mb": 512})
    monkeypatch.setattr(launch, "get_provider", _Provider)
    info = await launch.ensure_container_for_session("s", "app-2")
    assert info["instance_id"] == "c2"
    overrides = _Provider.launched[0]["provider_config"]["docker_overrides"]
    assert overrides["nano_cpus"] == 2_000_000_000 and overrides["mem_limit"] == 512 * 1024 * 1024

    state.installed_apps["app-3"] = make_app(id="app-3", name="Host", provider_config={**make_app().provider_config.model_dump(), "docker_overrides": {"network_mode": "host"}})
    state.sessions["s"]["vpn"] = {"key": "k", "profile": "p", "endpoint": "e"}
    with pytest.raises(HTTPException) as refused:
        await launch.ensure_container_for_session("s", "app-3")
    assert refused.value.status_code == 400 and "network mode" in refused.value.detail


async def test_a_running_session_takes_an_address_only_from_its_owner_and_only_a_web_one(monkeypatch, store_with_firefox):
    import pytest
    from fastapi import HTTPException

    from app import config_store
    from app.models import InstalledAppRecord
    from app.providers.base_provider import open_url_command
    from app.routers import sessions as routes

    config_store.set_record(InstalledAppRecord(id="ff", source="Test Store", source_app_id="firefox"))
    state.sessions["s1"] = {"username": "alice", "provider_app_id": "ff", "instance_id": "c1", "app_name": "Firefox"}
    state.sessions["s2"] = {"username": "alice", "provider_app_id": "gone", "instance_id": "c2"}
    handed = []

    class Fake:
        async def open_url(self, instance_id, url):
            handed.append((instance_id, url))
            return "refused" not in url

    monkeypatch.setattr(routes, "get_provider", lambda: Fake())
    alice, bob = {"username": "alice"}, {"username": "bob"}
    assert await routes.open_url_in_session("s1", {"url": "http://wiki.lan/a?b=c"}, alice) == {"status": "opened"}
    assert handed == [("c1", "http://wiki.lan/a?b=c")] and state.sessions["s1"]["launch_context"] == {"type": "url", "value": "http://wiki.lan/a?b=c"}
    for session, body, user, code in (
        ("s1", {"url": "http://wiki.lan/"}, bob, 404),
        ("nope", {"url": "http://wiki.lan/"}, alice, 404),
        ("s1", {"url": "--remote-debugging-port=9222"}, alice, 422),
        ("s1", {"url": "javascript:alert(1)"}, alice, 422),
        ("s1", {"url": "http://a b"}, alice, 422),
        ("s2", {"url": "http://wiki.lan/"}, alice, 409),
        ("s1", {"url": "http://refused.lan/"}, alice, 409),
    ):
        with pytest.raises(HTTPException) as refused:
            await routes.open_url_in_session(session, body, user)
        assert refused.value.status_code == code
    assert len(handed) == 2
    # The address travels as an argument of its own, never inside the script's text.
    command = open_url_command('http://x/";touch /tmp/p;"')
    assert command[:2] == ["bash", "-c"] and command[-1] == 'http://x/";touch /tmp/p;"' and "touch" not in command[2]


async def test_a_session_is_ready_once_its_stream_route_answers(monkeypatch):
    """The page answers a few seconds before Selkies' server takes the stream route, which answers 404 till then."""
    import httpx

    from app.providers import base_provider
    from app.providers.docker_provider import DockerProvider

    asked = []
    real = httpx.AsyncClient

    def container(answers):
        def handler(request):
            asked.append(request.url.path)
            if request.url.path == "/sess/":
                return httpx.Response(200, text="<html>")
            return httpx.Response(answers.pop(0) if len(answers) > 1 else answers[0])

        transport = httpx.MockTransport(handler)
        monkeypatch.setattr(base_provider.httpx, "AsyncClient", lambda **kwargs: real(transport=transport, **kwargs))

    clock = [0.0]

    async def tick(seconds):
        clock[0] += seconds

    monkeypatch.setattr(base_provider.asyncio, "sleep", tick)
    monkeypatch.setattr(base_provider.time, "monotonic", lambda: clock[0])
    provider = DockerProvider({"provider_config": {"image": "x", "port": 3000}})

    async def ip():
        return "10.0.0.5"

    for answers, stream_asks in (([404, 404, 204], 3), ([404, 409], 2)):
        asked.clear()
        container(answers)
        assert await provider._wait_until_ready("s", ip, {"SUBFOLDER": "/sess/"}) == "10.0.0.5"
        assert asked.count("/sess/api/websockets") == stream_asks, answers
    # An image that never takes the route still opens, after the grace.
    asked.clear()
    clock[0] = 0.0
    container([404])
    assert await provider._wait_until_ready("s", ip, {"SUBFOLDER": "/sess/"}) == "10.0.0.5"
    assert base_provider.STREAM_GRACE <= clock[0] < base_provider.STREAM_GRACE + 1


def _swap_room(monkeypatch, home, effective, shared=None):
    from app import user_manager

    state.sessions["s"] = {
        "username": "alice",
        "provider_app_id": "app-1",
        "instance_id": "c1",
        "host_mount_path": home,
        "shared_files_path": shared,
        "container_registry": {"app-1": {"instance_id": "c1"}},
    }
    monkeypatch.setattr(user_manager, "get_effective_settings", lambda _username: effective)
    monkeypatch.setattr(launch, "get_provider", _StoppingProvider)


class _StoppingProvider(_Provider):
    def __init__(self, app_config=None):
        super().__init__(app_config)

    async def stop(self, instance_id):
        pass


@pytest.mark.parametrize(
    ("meta", "home_directories", "allowed", "kept"),
    [
        (False, True, True, True),
        (False, False, True, False),
        (False, True, False, False),
        (True, False, True, True),
        (True, False, False, False),
    ],
)
async def test_a_room_swap_keeps_a_home_only_where_a_first_launch_would(
    monkeypatch, tmp_path, meta, home_directories, allowed, kept
):
    template = os.path.join(settings.home_templates_path, "tmpl")
    os.makedirs(template, exist_ok=True)
    with open(os.path.join(template, "seeded"), "w", encoding="utf-8") as handle:
        handle.write("x")
    app = make_app(id="app-2", name="Swapped", home_directories=home_directories, is_meta_app=meta, home_template_name="tmpl" if meta else None)
    state.installed_apps["app-2"] = app
    first = tmp_path / "home"
    first.mkdir()
    _swap_room(monkeypatch, str(first), {"persistent_storage": allowed})
    await launch.ensure_container_for_session("s", "app-2")
    home = state.sessions["s"]["host_mount_path"]
    assert (not home.startswith(launch.ephemeral_base() + os.sep)) is kept
    assert os.path.exists(os.path.join(home, "seeded")) is meta
    assert first.is_dir()


async def test_every_cleanroom_home_of_a_room_lives_until_the_session_ends(monkeypatch):
    first = launch.new_ephemeral_dir()
    _swap_room(monkeypatch, first, {"persistent_storage": True})
    homes = [first]
    for app_id in ("app-2", "app-3"):
        state.installed_apps[app_id] = make_app(id=app_id, name=app_id)
        await launch.ensure_container_for_session("s", app_id)
        homes.append(state.sessions["s"]["host_mount_path"])
    assert len(set(homes)) == 3
    await launch.stop_container_in_session("s", "app-2")
    await asyncio.gather(*launch._removals)
    assert all(os.path.isdir(home) for home in homes)
    await launch.stop_session("s")
    await asyncio.gather(*launch._removals)
    assert not any(os.path.exists(home) for home in homes)


async def test_a_file_reaches_a_rooms_kept_shared_files_from_a_cleanroom_app(monkeypatch, tmp_path):
    from app.routers import sessions

    shared = os.path.join(settings.storage_path, "alice", "_sealskin_shared_files")
    os.makedirs(shared, exist_ok=True)
    state.installed_apps["app-2"] = make_app(id="app-2", name="Swapped", home_directories=False)
    first = tmp_path / "home"
    first.mkdir()
    _swap_room(monkeypatch, str(first), {"persistent_storage": True}, shared)
    await launch.ensure_container_for_session("s", "app-2")
    sent = tmp_path / "upload"
    sent.write_bytes(b"sent")

    async def reassembled(*_args):
        return str(sent)

    monkeypatch.setattr(sessions, "reassemble_file", reassembled)
    body = {"upload_id": "u", "total_chunks": 1, "filename": "note.txt"}
    await sessions.send_file_to_session("s", body, {"username": "alice"})
    with open(os.path.join(shared, "note.txt"), "rb") as handle:
        assert handle.read() == b"sent"


async def test_a_container_that_does_not_stop_is_removed_by_force_or_its_session_keeps_it(monkeypatch):
    from types import SimpleNamespace

    from docker.errors import APIError

    from app import launch
    from app.providers import docker_provider

    removed = []

    def refuse(**_kwargs):
        raise APIError("500 Server Error", explanation="cannot stop container")

    def remove(force=False, v=False):
        if not force or removed == ["fails"]:
            raise APIError("500 Server Error", explanation="cannot remove container")
        removed.append(("forced", v))

    container = SimpleNamespace(status="running", short_id="c1", stop=refuse, remove=remove)
    client = SimpleNamespace(containers=SimpleNamespace(get=lambda _id: container))
    monkeypatch.setattr(docker_provider, "get_docker_client", lambda: client)
    provider = docker_provider.DockerProvider({"provider_config": {"image": "img:latest", "port": 3000}})
    await provider.stop("c1")
    assert removed == [("forced", True)]

    removed[:] = ["fails"]
    with pytest.raises(APIError):
        await provider.stop("c1")
    monkeypatch.setattr(launch, "get_provider", lambda: provider)
    state.sessions["s1"] = {"container_registry": {"app": {"instance_id": "c1"}}}
    try:
        with pytest.raises(APIError):
            await launch.stop_container_in_session("s1", "app")
        assert state.sessions["s1"]["container_registry"] == {"app": {"instance_id": "c1"}}, "kept while it runs"
    finally:
        state.sessions.pop("s1", None)


async def test_a_room_app_that_starts_after_its_session_stopped_goes_and_brings_nothing_back(monkeypatch):
    from app import user_manager

    stopped = []

    class StoppedMeanwhile(_Provider):
        async def launch(self, **kwargs):
            state.sessions.pop("s", None)  # The owner stops the room while the app starts.
            return await super().launch(**kwargs)

        async def stop(self, instance_id):
            stopped.append(instance_id)

    state.installed_apps["app-2"] = make_app(id="app-2", name="Chromium")
    room = {"username": "alice", "host_mount_path": launch.new_ephemeral_dir(), "container_registry": {}}
    state.sessions["s"] = room
    monkeypatch.setattr(user_manager, "get_effective_settings", lambda _username: {})
    monkeypatch.setattr(launch, "get_provider", StoppedMeanwhile)
    with pytest.raises(HTTPException) as ended:
        await launch.ensure_container_for_session("s", "app-2")
    assert ended.value.status_code == 409 and stopped == ["c2"]
    assert "s" not in state.sessions and room["container_registry"] == {}


async def test_docker_provider_removes_anonymous_volumes_with_throwaway_and_stopped_containers(monkeypatch):
    from types import SimpleNamespace

    from docker.errors import NotFound

    from app.providers import docker_provider

    removals = []

    class Throwaway:
        def __init__(self, fail_archive=False, fail_wait=False):
            self.fail_archive = fail_archive
            self.fail_wait = fail_wait
            self.status = "exited"
            self.short_id = "c1"

        def get_archive(self, _path):
            if self.fail_archive:
                raise NotFound("missing")
            return [b"tar", b"data"], {}

        def wait(self, timeout=None):
            if self.fail_wait:
                raise OSError("timed out")
            return {"StatusCode": 0}

        def logs(self, stdout=True, stderr=False):
            return b"ok\n"

        def remove(self, **kwargs):
            removals.append(kwargs)

    queued = [Throwaway(), Throwaway(fail_archive=True)]
    run_queued = [Throwaway(), Throwaway(fail_wait=True)]
    stopped_container = Throwaway()
    client = SimpleNamespace(
        containers=SimpleNamespace(
            create=lambda *_args, **_kwargs: queued.pop(0),
            run=lambda *_args, **_kwargs: run_queued.pop(0),
            get=lambda _id: stopped_container,
        )
    )
    monkeypatch.setattr(docker_provider, "get_docker_client", lambda: client)
    provider = docker_provider.DockerProvider({"provider_config": {"image": "img:latest", "port": 3000}})

    assert await provider.export_web_client("img:latest", "/usr/share/selkies") == b"tardata"
    with pytest.raises(RuntimeError):
        await provider.export_web_client("img:latest", "/missing")

    assert await provider.run_once("img:latest", "echo ok", 30) == (0, "ok\n")
    with pytest.raises(RuntimeError):
        await provider.run_once("img:latest", "sleep 60", 1)

    await provider.stop("c1")

    assert removals == [
        {"force": True, "v": True},
        {"force": True, "v": True},
        {"force": True, "v": True},
        {"force": True, "v": True},
        {"v": True},
    ]
