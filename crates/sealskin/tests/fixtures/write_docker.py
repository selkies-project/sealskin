"""Write the Engine API create requests docker-py makes of `containers.run` options, for the Rust server's tests.

`docker/create.json` pairs the options the Docker provider and the VPN gateways pass
`containers.run` or `containers.create` (as JSON: a ulimit, device request, or endpoint
config as its Engine API object) with the query and body docker-py's `create_container`
sends for them under API version 1.45, after its `_post_json` drops the top-level fields
that are `None`. `docker/networks.json` holds what docker-py sends to make a gateway's
network, to join a container to one (the server with its endpoint sysctl), and to take
one off by force. Run from the repository root with the server's Python:
`python crates/sealskin/tests/fixtures/write_docker.py`.
"""

import json
import os

import base64
import copy
import tempfile

import docker
from docker import auth
from docker.api.client import APIClient
from docker.models.containers import _create_container_args

HERE = os.path.join(os.path.dirname(os.path.abspath(__file__)), "docker")
VERSION = "1.45"
CASES = [
    {
        "image": "registry.invalid/parity/firefox:latest", "name": "sealskin-0b000000-abcdef", "detach": True,
        "shm_size": "1g", "environment": {"SUBFOLDER": "/x/", "TZ": "Etc/UTC", "EMPTY": ""}, "devices": [],
        "remove": True, "network": None, "labels": {"app.kubernetes.io/managed-by": "sealskin"},
        "volumes": {"/srv/a": {"bind": "/config", "mode": "rw"}, "/srv/b": {"bind": "/config/Desktop/files", "mode": "rw"}},
    },
    {
        "image": "img:1", "name": "n", "detach": True, "shm_size": "2g", "environment": {"A": "1"},
        "devices": ["/dev/dri/renderD128:/dev/dri/renderD128", "/dev/x"], "remove": True, "network": "sealskin",
        "labels": {"x": "y"}, "volumes": {}, "privileged": True, "cap_add": ["SYS_ADMIN"], "cap_drop": ["NET_RAW"],
        "security_opt": ["seccomp=unconfined"], "dns": ["1.1.1.1"], "mem_limit": "512m", "cpu_shares": 512,
        "nano_cpus": 1500000000, "ipc_mode": "host", "pid_mode": "host", "group_add": ["video"],
        "extra_hosts": {"b": "5.6.7.8", "a": "1.2.3.4"}, "sysctls": {"net.x": "1"},
        "ulimits": [{"Name": "nofile", "Soft": 1024, "Hard": 2048}], "tmpfs": {"/tmp": "size=1g"}, "runtime": "nvidia",
        "device_requests": [{"DeviceIDs": ["0"], "Capabilities": [["compute", "gpu"]]}],
    },
    {
        "image": "img:1", "name": "m", "detach": True, "shm_size": "1g", "environment": {}, "devices": [],
        "remove": True, "network_mode": "host", "labels": {}, "volumes": {"/a": {"bind": "/b", "mode": "ro"}},
        "device_requests": [{"Driver": "cdi", "DeviceIDs": ["nvidia.com/gpu=0"]}], "mem_limit": 1073741824,
    },
    {
        "image": "img:1", "entrypoint": ["true"], "network_disabled": True,
        "labels": {"app.kubernetes.io/managed-by": "sealskin", "app.kubernetes.io/component": "web-export"},
    },
    {
        "image": "ghcr.io/selkies-project/sealskin-vpn:latest", "name": "sealskin-vpn-5290d3bca48e",
        "labels": {"sealskin.managed-by": "sealskin-vpn", "app.kubernetes.io/instance": "node", "sealskin.vpn": "5290d3bca48e",
                   "sealskin.vpn.profile": "b3366f9ea988", "sealskin.vpn.endpoint": "aa87b62241bd"},
        "cap_add": ["NET_ADMIN"], "devices": ["/dev/net/tun:/dev/net/tun"],
        "healthcheck": {"Test": ["CMD", "/usr/local/bin/sealskin-vpn", "health"], "Interval": 15_000_000_000,
                        "Timeout": 5_000_000_000, "StartPeriod": 90_000_000_000, "Retries": 3},
        "sysctls": {"net.ipv4.ip_forward": "1", "net.ipv6.conf.all.disable_ipv6": "1"},
        "volumes": {"/srv/node/vpn/5290d3bca48e": {"bind": "/run/sealskin-vpn", "mode": "ro"}},
        "restart_policy": {"Name": "on-failure", "MaximumRetryCount": 5}, "network": "sealskin-vpn-5290d3bca48e",
        "networking_config": {"sealskin-vpn-5290d3bca48e": {"IPAMConfig": {"IPv4Address": "10.230.0.2"}}},
    },
    {
        "image": "ghcr.io/selkies-project/sealskin-vpn:latest", "command": ["route", "10.230.0.2"],
        "network_mode": "container:0123abcd", "cap_add": ["NET_ADMIN"],
        "labels": {"app.kubernetes.io/managed-by": "sealskin-vpn-helper"},
    },
    {
        "image": "ghcr.io/selkies-project/sealskin-vpn:latest", "command": ["addresses"], "network_mode": "host",
        "labels": {"app.kubernetes.io/managed-by": "sealskin-vpn-helper"},
    },
    {
        "image": "lscr.io/linuxserver/firefox:latest", "entrypoint": ["/bin/sh", "-c"],
        "command": ["apt-get update >/dev/null 2>&1; apt-cache search ."], "detach": True, "network": "sealskin",
        "labels": {"app.kubernetes.io/managed-by": "sealskin-bakery"},
    },
    {
        "image": "alpine:3", "entrypoint": ["/bin/sh", "-c"], "command": ["apk update >/dev/null 2>&1; apk search -v"],
        "detach": True, "network": None, "labels": {"app.kubernetes.io/managed-by": "sealskin-bakery"},
    },
]


def request_of(options: dict) -> dict:
    """The query and body docker-py sends to create a container of `options`."""
    client = APIClient(base_url="unix:///nonexistent", version=VERSION)
    seen = {}

    class Answer:
        status_code = 201

        def json(self):
            return {"Id": "x"}

        def raise_for_status(self):
            pass

    def post(url, data=None, params=None, headers=None, **_kwargs):
        seen.update(params=params, body=json.loads(data))
        return Answer()

    client._post = post
    kwargs = dict(options)
    if kwargs.pop("remove", False):
        kwargs["auto_remove"] = True
    for key, kind in (("ulimits", docker.types.Ulimit), ("device_requests", docker.types.DeviceRequest)):
        if key in kwargs:
            names = {"Name": "name", "Soft": "soft", "Hard": "hard", "Driver": "driver", "DeviceIDs": "device_ids",
                     "Capabilities": "capabilities", "Count": "count", "Options": "options"}
            kwargs[key] = [kind(**{names[name]: value for name, value in item.items()}) for item in kwargs[key]]
    if "networking_config" in kwargs:
        kwargs["networking_config"] = {
            name: client.create_endpoint_config(ipv4_address=config["IPAMConfig"]["IPv4Address"])
            for name, config in kwargs["networking_config"].items()
        }
    kwargs["version"] = VERSION
    kwargs.setdefault("command", None)
    kwargs.setdefault("detach", False)
    client.create_container(**_create_container_args(kwargs))
    return seen


def network_requests() -> list:
    """The bodies docker-py posts to make a gateway's network, join containers to it, and take one off."""
    client = APIClient(base_url="unix:///nonexistent", version=VERSION)
    seen = []

    class Answer:
        status_code = 201

        def json(self):
            return {"Id": "x"}

        def raise_for_status(self):
            pass

    def post(url, data=None, params=None, headers=None, **_kwargs):
        seen.append({"path": url.split(VERSION, 1)[1], "body": json.loads(data)})
        return Answer()

    client._post = post
    labels = {"sealskin.managed-by": "sealskin-vpn", "app.kubernetes.io/instance": "node", "sealskin.vpn": "5290d3bca48e"}
    for driver in ("macvlan", "bridge"):
        client.create_network(
            "sealskin-vpn-5290d3bca48e", driver=driver, internal=True, labels=labels,
            ipam=docker.types.IPAMConfig(pool_configs=[docker.types.IPAMPool(subnet="10.230.0.0/24")]),
        )
    client.connect_container_to_network("0123abcd", "netid")
    client.connect_container_to_network(
        "sealskin", "netid", driver_opt={"com.docker.network.endpoint.sysctls": "net.ipv4.conf.IFNAME.forwarding=0"}
    )
    client.disconnect_container_from_network("sealskin", "netid", force=True)
    return seen


os.makedirs(HERE, exist_ok=True)
with open(os.path.join(HERE, "networks.json"), "w", encoding="utf-8") as handle:
    json.dump(network_requests(), handle, indent=1)
    handle.write("\n")
with open(os.path.join(HERE, "create.json"), "w", encoding="utf-8") as handle:
    json.dump([{"options": case, **request_of(case)} for case in CASES], handle, indent=1)
    handle.write("\n")


def b64(text: str) -> str:
    return base64.b64encode(text.encode()).decode()


CONFIGS = [
    {"auths": {"https://index.docker.io/v1/": {"auth": b64("hub:pw"), "email": "a@example.org"},
               "ghcr.io": {"auth": b64("me:tok")}, "quay.io": {"identitytoken": "idt"}, "registry.example:5000": {}}},
    {"auths": {}, "proxies": {"default": {}}},
    {"ghcr.io": {"auth": b64("legacy:pw")}},
    {"auths": {"https://registry.example/v2/": {"auth": b64("u:p:with:colons")}, "docker.io": {"auth": b64("plain:hub")}}},
    {"currentContext": "default", "auths": {}},
]
REGISTRIES = ["docker.io", "ghcr.io", "quay.io", "registry.example:5000", "registry.example", "localhost:5000"]


def headers_of(config: auth.AuthConfig) -> dict:
    pulls = {}
    for registry in REGISTRIES:
        found = auth.resolve_authconfig(config, registry)
        pulls[registry] = auth.encode_header(found).decode() if found else None
    everything = config.get_all_credentials()
    if auth.INDEX_URL not in everything and auth.INDEX_NAME in everything:
        everything[auth.INDEX_URL] = everything.get(auth.INDEX_NAME, {})
    return {"pulls": pulls, "build": auth.encode_header(everything).decode() if everything else None}


with open(os.path.join(HERE, "registries.json"), "w", encoding="utf-8") as handle:
    cases = [{"config": config, **headers_of(auth.load_config(config_dict=copy.deepcopy(config)))} for config in CONFIGS]
    legacy = f"auth = {b64('old:pw')}\nemail = old@example.org\n"
    with tempfile.NamedTemporaryFile("w", suffix=".dockercfg") as written:
        written.write(legacy)
        written.flush()
        cases.append({"legacy": legacy, **headers_of(auth.load_config(config_path=written.name))})
    json.dump(cases, handle, indent=1)
    handle.write("\n")
