"""Session reconciliation against a backend's view of its instances."""

import asyncio
import os
import time

from app import launch
from app.state import state


class FakeProvider:
    orphan_grace = 100

    def __init__(self, running, owned, fail=False):
        self.running = set(running)
        self.owned = owned
        self.fail = fail
        self.stopped = []

    async def managed_instances(self):
        if self.fail:
            raise RuntimeError("backend unreachable")
        return self.owned

    async def is_running(self, instance_id):
        return instance_id in self.running

    async def stop(self, instance_id):
        self.stopped.append(instance_id)


def _use(monkeypatch, provider):
    monkeypatch.setattr(launch, "get_provider", lambda *args: provider)


async def test_ended_sessions_stop_and_orphans_go(monkeypatch):
    ephemeral = launch.new_ephemeral_dir()
    old = time.time() - 1000
    state.sessions.update(
        {
            "live": {
                "instance_id": "a",
                "container_registry": {"app1": {"instance_id": "a"}, "app2": {"instance_id": "b"}},
            },
            "dead": {
                "instance_id": "c",
                "provider_app_id": "app1",
                "container_registry": {"app1": {"instance_id": "c"}},
                "host_mount_path": ephemeral,
            },
        }
    )
    provider = FakeProvider(running={"a"}, owned={"a": old, "b": old, "stray": old, "starting": time.time()})
    _use(monkeypatch, provider)

    await launch.reconcile_sessions()
    await asyncio.gather(*launch._removals)

    assert set(state.sessions) == {"live"}
    assert state.sessions["live"]["container_registry"] == {"app1": {"instance_id": "a"}}
    assert not os.path.exists(ephemeral)
    assert provider.stopped == ["c", "stray"]


async def test_backend_outage_changes_nothing(monkeypatch):
    state.sessions["s"] = {"instance_id": "gone"}
    provider = FakeProvider(running=set(), owned={}, fail=True)
    _use(monkeypatch, provider)
    await launch.reconcile_sessions()
    assert "s" in state.sessions and provider.stopped == []


async def test_a_server_takes_only_the_container_with_its_own_host_name_for_itself(monkeypatch):
    import os

    from docker.errors import NotFound

    from app import docker_utils

    class Container:
        def __init__(self, name, hostname):
            self.name, self.id = name, "f" * 64
            self.attrs = {"Config": {"Hostname": hostname}, "Mounts": [{"Source": "/host", "Destination": "/config"}]}

    class Containers:
        def __init__(self, known):
            self.known = known

        def get(self, name):
            if name not in self.known:
                raise NotFound(name)
            return self.known[name]

    class Client:
        def __init__(self, known):
            self.containers = Containers(known)

    monkeypatch.setattr(os.path, "exists", lambda path: True)
    here = os.uname()[1]
    monkeypatch.setattr(docker_utils, "get_docker_client", lambda: Client({"sealskin": Container("sealskin", "another-host")}))
    await docker_utils.inspect_self_container()
    assert state.instance_name == here and not state.path_prefix_map
    monkeypatch.setattr(docker_utils, "get_docker_client", lambda: Client({"sealskin": Container("sealskin", here)}))
    await docker_utils.inspect_self_container()
    assert state.instance_name == "sealskin" and state.path_prefix_map == {"/config": "/host"}


async def test_a_server_on_no_network_says_its_sessions_will_be_out_of_reach(monkeypatch, caplog):
    import os
    from types import SimpleNamespace

    from app import docker_utils

    here = os.uname()[1]

    def container(networks):
        attrs = {"Config": {"Hostname": here}, "HostConfig": {"NetworkMode": "pasta"}, "NetworkSettings": {"Networks": networks}}
        return SimpleNamespace(name="sealskin", id="f" * 64, status="running", attrs=attrs)

    monkeypatch.setattr(os.path, "exists", lambda path: True)
    monkeypatch.setattr(docker_utils, "_own_id", lambda: "f" * 64)
    monkeypatch.setattr(state, "discovered_network", None)
    for networks in ({"sealskin": {"IPAddress": "10.89.0.2"}}, None):
        found = container(networks)
        client = SimpleNamespace(containers=SimpleNamespace(get=lambda name, found=found: found))
        monkeypatch.setattr(docker_utils, "get_docker_client", lambda client=client: client)
        caplog.clear()
        await docker_utils.inspect_self_container()
        out_of_reach = [r for r in caplog.records if "on no network" in r.getMessage()]
        assert bool(out_of_reach) == (networks is None)
    assert "'pasta'" in out_of_reach[0].getMessage()


async def test_a_server_takes_its_own_network_over_a_gateways_left_from_before(monkeypatch):
    import os
    from types import SimpleNamespace

    from app import docker_utils

    networks = {
        "sealskin-vpn-433c02a0e64c": {"Gateway": "10.230.0.1"},
        "sealskin_default": {"Gateway": "172.18.0.1"},
    }
    attrs = {"Config": {"Hostname": os.uname()[1]}, "NetworkSettings": {"Networks": networks}}
    found = SimpleNamespace(name="sealskin", id="f" * 64, status="running", attrs=attrs)
    monkeypatch.setattr(os.path, "exists", lambda path: True)
    monkeypatch.setattr(docker_utils, "_own_id", lambda: "f" * 64)
    monkeypatch.setattr(docker_utils, "get_docker_client", lambda: SimpleNamespace(containers=SimpleNamespace(get=lambda name: found)))
    monkeypatch.setattr(state, "discovered_network", None)
    await docker_utils.inspect_self_container()
    assert (state.discovered_network, state.host_address) == ("sealskin_default", "172.18.0.1")


def test_a_server_finds_its_container_id_in_docker_and_podman_mounts(monkeypatch, tmp_path):
    from app import docker_utils

    mounts = tmp_path / "mountinfo"
    monkeypatch.setattr(docker_utils, "MOUNTINFO", str(mounts))
    docker_id, podman_id = "d" * 64, "e" * 64
    mounts.write_text(f"1 2 0:1 /var/lib/docker/containers/{docker_id}/hostname /etc/hostname rw - ext4 /dev/sda rw\n")
    assert docker_utils._own_id() == docker_id
    mounts.write_text(
        "1 2 0:1 / / rw - overlay overlay rw,lowerdir=/home/deck/.local/share/containers/storage/overlay/l/X\n"
        f"3 2 0:2 /containers/overlay-containers/{podman_id}/userdata/hostname /etc/hostname rw - tmpfs tmpfs rw\n"
    )
    assert docker_utils._own_id() == podman_id
    mounts.write_text("1 2 0:1 / / rw - ext4 /dev/sda rw\n")
    assert docker_utils._own_id() == ""


async def test_a_server_does_not_start_under_a_name_another_container_runs_under(monkeypatch):
    import os

    import pytest
    from docker.errors import NotFound

    from app import docker_utils
    from app.settings import settings

    class Container:
        def __init__(self, name, hostname, ident, status="running"):
            self.name, self.id, self.status = name, ident, status
            self.attrs = {"Config": {"Hostname": hostname}, "Mounts": []}

    class Client:
        def __init__(self, known):
            self.containers = self
            self.known = known

        def get(self, name):
            if name not in self.known:
                raise NotFound(name)
            return self.known[name]

    here = os.uname()[1]
    exists = os.path.exists
    monkeypatch.setattr(os.path, "exists", lambda path: True)
    # In a container that shares its host name with another one: the other is not this process.
    monkeypatch.setattr(docker_utils, "_own_id", lambda: "a" * 64)
    monkeypatch.setattr(docker_utils, "get_docker_client", lambda: Client({"sealskin": Container("sealskin", here, "b" * 64)}))
    with pytest.raises(docker_utils.NameTaken):
        await docker_utils.inspect_self_container()
    monkeypatch.setattr(docker_utils, "get_docker_client", lambda: Client({"sealskin": Container("sealskin", here, "a" * 64)}))
    await docker_utils.inspect_self_container()
    assert state.instance_name == "sealskin"
    # In a Podman container whose mounts do not show its id, and which has no `/.dockerenv`.
    monkeypatch.setattr(docker_utils, "_own_id", lambda: "")
    monkeypatch.setattr(os.path, "exists", lambda path: path != "/.dockerenv" and (path in ("/var/run/docker.sock", "/run/.containerenv") or exists(path)))
    await docker_utils.inspect_self_container()
    # On a host whose name a running container carries.
    monkeypatch.setattr(docker_utils, "_own_id", lambda: "")
    monkeypatch.setattr(os.path, "exists", lambda path: path != "/.dockerenv" and (path == "/var/run/docker.sock" or exists(path)))
    with pytest.raises(docker_utils.NameTaken):
        await docker_utils.inspect_self_container()
    monkeypatch.setattr(docker_utils, "get_docker_client", lambda: Client({"sealskin": Container("sealskin", here, "a" * 64, status="exited")}))
    await docker_utils.inspect_self_container()
    # A name set for this server that a running container already goes by.
    monkeypatch.setattr(settings, "node_name", "render-1")
    monkeypatch.setattr(docker_utils, "get_docker_client", lambda: Client({"render-1": Container("render-1", "elsewhere", "c" * 64)}))
    with pytest.raises(docker_utils.NameTaken):
        await docker_utils.inspect_self_container()
    monkeypatch.setattr(docker_utils, "get_docker_client", lambda: Client({"sealskin": Container("sealskin", "elsewhere", "c" * 64)}))
    await docker_utils.inspect_self_container()
    assert state.instance_name == here
