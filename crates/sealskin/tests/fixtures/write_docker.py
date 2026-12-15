"""Write the Engine API create requests docker-py makes of `containers.run` options, for the Rust server's tests.

`docker/create.json` pairs the options the Docker provider passes `containers.run`
(as JSON: a ulimit or device request as its Engine API object) with the query and
body docker-py's `create_container` sends for them under API version 1.45, after
its `_post_json` drops the top-level fields that are `None`. Run from the
repository root with the server's Python:
`python crates/sealskin/tests/fixtures/write_docker.py`.
"""

import json
import os

import docker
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
    kwargs["version"] = VERSION
    kwargs.setdefault("command", None)
    kwargs.setdefault("detach", False)
    client.create_container(**_create_container_args(kwargs))
    return seen


os.makedirs(HERE, exist_ok=True)
with open(os.path.join(HERE, "create.json"), "w", encoding="utf-8") as handle:
    json.dump([{"options": case, **request_of(case)} for case in CASES], handle, indent=1)
    handle.write("\n")
