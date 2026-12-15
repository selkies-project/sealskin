"""Write the API requests the Python server's Kubernetes provider and VPN hubs make, for the Rust server's tests.

Each file under `kube/` is one flow driven against the stand-in API servers of
`server/tests/test_kubernetes_provider.py` and `test_vpn_kube.py`: a list of
the requests in the order they were sent (method, target with its query as
httpx encodes it, content type, and JSON body) with the answer each got, and
the `pods/exec` calls as the WebSocket's URL and what was sent on its stdin.
The Rust tests answer the same requests with the recorded answers and hold
what the Rust server sends to these. The hubs' keys are numbered placeholders,
no keys; the tests mask them and the Rust server's own keys alike. Run from the
repository root with the server's Python:
`python crates/sealskin/tests/fixtures/write_kube.py`.
"""

import asyncio
import json
import os
import sys
import tempfile
from urllib.parse import urlsplit

HERE = os.path.join(os.path.dirname(os.path.abspath(__file__)), "kube")
sys.path.insert(0, os.path.join(os.path.dirname(HERE), "..", "..", "..", "..", "server"))

import httpx  # noqa: E402

from app import vpn, vpn_kube  # noqa: E402
from app.providers import kubernetes_provider as kp  # noqa: E402
from app.providers import provider_class  # noqa: E402
from app.settings import settings  # noqa: E402
from app.state import state  # noqa: E402
from tests.test_kubernetes_provider import FakeApi  # noqa: E402
from tests.test_vpn_kube import HubApi  # noqa: E402

SESSION = "11111111-2222-3333-4444-555555555555"
OTHER = "66666666-7777-8888-9999-000000000000"
IMAGE = "lscr.io/linuxserver/firefox:latest"
SESSION_OVERLAY = """
metadata: {labels: {tier: desktop}}
spec:
  tolerations: [{key: sealskin, operator: Exists}]
  imagePullSecrets: [{name: regcred}]
  containers:
  - name: app
    resources:
      requests: {cpu: "1", ephemeral-storage: 4Gi}
      limits: {cpu: 1200m, ephemeral-storage: 4800Mi}
"""
GPU_OPTIONS = (
    "- name: l40s\n  driver: nvidia\n  template:\n    spec:\n      nodeSelector: {gpu: l40s}\n"
    "      containers: [{name: app, resources: {limits: {nvidia.com/gpu: 1}}}]\n"
)
WIREGUARD = {
    "id": "p-wg", "name": "Office", "kind": "wireguard",
    "secret": {"template": "[Interface]\nPrivateKey = placeholder-not-a-key\nAddress = 10.64.1.2/32\nDNS = 10.64.0.1\n"},
    "endpoints": [{"id": "e-1", "label": "Home", "host": "vpn.example.com", "port": 51820, "proto": "udp", "public_key": "cHVi"}],
}


class Recorder:
    """Pass each request to a stand-in API server and keep it with its answer."""

    def __init__(self, handler):
        self.handler = handler
        self.calls = []

    def __call__(self, request: httpx.Request) -> httpx.Response:
        response = self.handler(request)
        response.read()
        try:
            answer = {"status": response.status_code, "json": response.json()}
        except ValueError:
            answer = {"status": response.status_code, "text": response.text}
        self.calls.append(
            {
                "method": request.method,
                "target": request.url.raw_path.decode(),
                "content_type": request.headers.get("content-type"),
                "authorization": request.headers.get("authorization"),
                "body": json.loads(request.content) if request.content else None,
                "answer": answer,
            }
        )
        return response


class Socket:
    """The exec channel of a hub that takes every command: stdout empty, status `Success`."""

    def __init__(self, recorder, url, kwargs):
        self.recorder = recorder
        parts = urlsplit(url)
        self.entry = {
            "method": "EXEC",
            "target": f"{parts.path}?{parts.query}",
            "subprotocols": kwargs.get("subprotocols"),
            "authorization": kwargs.get("additional_headers", {}).get("Authorization"),
            "stdin": None,
        }

    async def __aenter__(self):
        self.recorder.calls.append(self.entry)
        return self

    async def __aexit__(self, *_exc):
        return False

    async def send(self, data):
        self.entry["stdin"] = data.decode()

    def __aiter__(self):
        return self._frames()

    async def _frames(self):
        yield b'\x03{"status": "Success"}'


_made = [0]


def _placeholder(kind: str) -> str:
    _made[0] += 1
    return f"placeholder-{kind}-{_made[0]}"


async def _no_sleep(_seconds):
    return None


def _client(handler, recorder_holder):
    token = os.path.join(tempfile.mkdtemp(), "token")
    with open(token, "w", encoding="utf-8") as handle:
        handle.write("t0k3n\n")
    recorder = Recorder(handler)
    recorder_holder.append(recorder)
    client = kp.KubeClient("https://kube.test", "team-a", token_path=token, transport=httpx.MockTransport(recorder))
    kp._client = client
    kp.websockets.connect = lambda url, **kwargs: Socket(recorder, url, kwargs)
    return recorder


async def _ready(self, session_id, current_ip, env_vars, **kwargs):
    return await current_ip()


def _reset(storage: str) -> None:
    settings.storage_path = storage
    settings.kubernetes_session_overlay = ""
    settings.kubernetes_gpu_options = ""
    settings.image_mirrors = ""
    settings.default_provider = "kubernetes"
    provider_class.cache_clear()
    kp._scanned = None
    kp._pull_secrets = (-kp.math.inf, {})
    state.image_metadata.clear()
    state.sessions.clear()
    state.available_gpus[:] = []
    vpn._in_flight.clear()
    vpn._launching.clear()
    vpn_kube._takes_psk.clear()


def _provider(**overrides):
    return kp.KubernetesProvider({"provider_config": {"image": IMAGE, "port": 3000, "docker_overrides": overrides}})


async def launch():
    """A session over the namespace's templates and overlays with a GPU option and storage, one through a VPN, then the reconcile calls."""
    _reset("/storage")
    fake = FakeApi()
    fake.reject_runtime_class = True
    fake.pod_templates["sealskin-session"] = {
        "template": {
            "metadata": {"labels": {"team": "a"}, "annotations": {"note": "x"}},
            "spec": {
                "nodeSelector": {"pool": "desktops"},
                "tolerations": [{"key": "desktops", "operator": "Exists"}],
                "containers": [
                    {"name": "sidecar", "image": "proxy"},
                    {"name": "app", "image": "placeholder", "resources": {"requests": {"cpu": "2"}}, "env": [{"name": "SITE", "value": "1"}]},
                ],
            },
        }
    }
    fake.pod_templates["cad-workstation"] = {
        "template": {
            "metadata": {"labels": {"example.com/profile": "cad"}},
            "spec": {"nodeSelector": {"workload-type": "cad"}, "restartPolicy": "Always", "containers": [{"name": "app", "image": "x"}]},
        }
    }
    fake.pod_templates["radeon"] = {
        "metadata": {"labels": {"sealskin.app/gpu": "amdgpu"}},
        "template": {"spec": {"nodeSelector": {"amd.com/gpu.product-name": "W7900"}, "containers": [{"name": "app", "image": "x", "resources": {"limits": {"amd.com/gpu": "1"}}}]}},
    }
    fake.nodes = [{"metadata": {"labels": {}}, "status": {"allocatable": {"nvidia.com/gpu": "4"}}}]
    held = []
    recorder = _client(fake.handler, held)
    settings.kubernetes_session_overlay = SESSION_OVERLAY
    settings.kubernetes_gpu_options = GPU_OPTIONS
    kp.KubernetesProvider._wait_until_ready = _ready
    await kp.KubernetesProvider().inspect_self()
    await kp.KubernetesProvider().detect_gpus()
    gpus = {gpu["device"]: gpu for gpu in state.available_gpus}
    provider = _provider(
        shm_size="2g", mem_limit="4g", nano_cpus=1_500_000_000, cpu_shares=512,
        security_opt=["seccomp=unconfined", "apparmor:unconfined", "no-new-privileges"], cap_add=["CAP_SYS_NICE"],
        extra_hosts={"a.test": "10.0.0.1", "b.test": "10.0.0.1"}, sysctls={"net.ipv4.ping_group_range": "0 2147483647"},
        group_add=["44", "video"], volumes=["/srv/models:/models:ro"], tmpfs={"/scratch": "size=64m"},
        devices=["/dev/dri/renderD128"], labels={"extra": "1"}, ulimits=["ignored"], dns=["1.1.1.1"],
    )
    provider.app_config["provider_config"]["pod_template"] = "cad-workstation"
    provider.app_config["provider_config"]["pod_overlay"] = "spec:\n  nodeSelector: {workload-type: cad-gpu}\n"
    volumes = {
        "/storage/alice/work": {"bind": "/config", "mode": "rw"},
        "/storage/alice/_sealskin_shared_files": {"bind": "/config/Desktop/files", "mode": "rw"},
    }
    first = await provider.launch(SESSION, {"SUBFOLDER": "/s/", "PASSWORD": "p"}, volumes, gpus["radeon"])
    spoke = {
        "SPOKE_PRIVATE_KEY": "private-key", "SPOKE_ADDRESS": "10.231.4.5/32", "HUB_PUBLIC_KEY": "h",
        "HUB_ENDPOINT": "10.96.0.50:51820", "HUB_ADDRESS": "10.231.0.1", "LOCAL_CIDRS": "10.0.0.0/8",
        "SPOKE_PRESHARED_KEY": "preshared-key",
    }
    second = await _provider().launch(OTHER, {"TZ": "Etc/UTC"}, {}, gpus["l40s"], vpn={"key": "k", "spoke": spoke})
    for pod in fake.posted:
        pod["metadata"]["creationTimestamp"] = "2026-09-26T00:00:00.123456789Z"
    provider = _provider()
    assert await provider.is_running(first["instance_id"])
    await provider.managed_instances()
    await provider.stop(second["instance_id"])
    assert not await provider.is_running(second["instance_id"])
    return recorder.calls


async def failures():
    """Launches that end: a pod that fails, one the scheduler cannot place, an image that cannot be pulled."""
    _reset("/storage")
    fake = FakeApi()
    held = []
    recorder = _client(fake.handler, held)
    kp.KubernetesProvider._wait_until_ready = _ready
    await kp.KubernetesProvider().inspect_self()
    unschedulable, pull = kp.UNSCHEDULABLE_TIMEOUT, kp.PULL_FAILURE_GRACE
    kp.UNSCHEDULABLE_TIMEOUT = kp.PULL_FAILURE_GRACE = -1
    for status in (
        {"phase": "Failed", "containerStatuses": [{"state": {"terminated": {"reason": "OOMKilled"}}}]},
        {"phase": "Pending", "conditions": [{"type": "PodScheduled", "status": "False", "message": "0/3 nodes"}]},
        {"phase": "Pending", "containerStatuses": [{"state": {"waiting": {"reason": "ImagePullBackOff", "message": "manifest unknown"}}}]},
    ):
        fake.pod_status = status
        try:
            await _provider().launch(SESSION, {}, {}, None)
        except Exception as exc:  # noqa: BLE001
            recorder.calls.append({"method": "RAISED", "status": exc.status_code, "detail": exc.detail})
    kp.UNSCHEDULABLE_TIMEOUT, kp.PULL_FAILURE_GRACE = unschedulable, pull
    return recorder.calls


async def gpus():
    """GPUs from nodes, a quota, and device classes, then from PodTemplates."""
    _reset("/storage")
    fake = FakeApi()
    fake.nodes = [
        {"metadata": {"labels": {"nvidia.com/gpu.product": "NVIDIA-L4"}}, "status": {"allocatable": {"nvidia.com/gpu": "4", "cpu": "32"}}},
        {"metadata": {"labels": {}}, "status": {"allocatable": {"gpu.intel.com/i915": "1"}}},
        {"metadata": {"labels": {}}, "status": {"allocatable": {"nvidia.com/h100": "8"}}},
    ]
    fake.quotas = [{"spec": {"hard": {"requests.nvidia.com/h100": "0"}}}]
    fake.device_classes = [{"metadata": {"name": "gpu.nvidia.com"}, "spec": {"extendedResourceName": "nvidia.com/gpu"}}]
    held = []
    recorder = _client(fake.handler, held)
    await kp.KubernetesProvider().inspect_self()
    await kp.KubernetesProvider().detect_gpus()
    recorder.calls.append({"method": "OFFERED", "gpus": list(state.available_gpus)})
    fake.pod_templates["radeon"] = {"metadata": {"labels": {"sealskin.app/gpu": "amdgpu"}}, "template": {"spec": {}}}
    settings.kubernetes_gpu_options = "- {name: arc, driver: xe}"
    await kp.KubernetesProvider().refresh_gpus()
    recorder.calls.append({"method": "OFFERED", "gpus": list(state.available_gpus)})
    return recorder.calls


async def images():
    """The web client exported through a pod's log, and the session template's pull secrets read."""
    _reset("/storage")
    fake = FakeApi()
    fake.pod_status = {"phase": "Succeeded"}
    fake.log = "dGFyIGJ5dGVz"
    fake.pod_templates["sealskin-session"] = {
        "template": {
            "spec": {
                "imagePullSecrets": [{"name": "regcred"}, {"name": "gone"}],
                "tolerations": [{"key": "desktops", "operator": "Exists"}],
                "runtimeClassName": "gvisor",
                "nodeSelector": {"pool": "desktops"},
                "containers": [{"name": "app", "image": "x"}],
            }
        }
    }
    fake.secrets["regcred"] = {
        "type": "kubernetes.io/dockerconfigjson",
        "data": {".dockerconfigjson": "eyJhdXRocyI6IHsicmVnaXN0cnkuZXhhbXBsZSI6IHsiYXV0aCI6ICJkVHB3In19fQ=="},
    }
    held = []
    recorder = _client(fake.handler, held)
    await kp.KubernetesProvider().inspect_self()
    state.image_metadata[IMAGE] = {"pinned": "sha256:" + "a" * 64}
    data = await _provider().export_web_client(IMAGE, "/usr/share/selkies")
    recorder.calls.append({"method": "EXPORTED", "data": data.decode()})
    found = await kp.KubernetesProvider().registry_credentials()
    recorder.calls.append({"method": "CREDENTIALS", "auths": {host: list(pair) for host, pair in found.items()}})
    return recorder.calls


async def hub():
    """Two sessions join a hub, the tunnels are listed, the hub's pod fails and comes back, both leave."""
    _reset("/storage")
    fake = HubApi()
    fake.pod_templates["sealskin-session"] = {
        "template": {"spec": {"imagePullSecrets": [{"name": "registry"}], "nodeSelector": {"egress": "true"}, "containers": [{"name": "app", "image": "x"}]}}
    }
    held = []
    recorder = _client(fake.handler, held)
    kp._client.owner = {"apiVersion": "apps/v1", "kind": "Deployment", "name": "sealskin", "uid": "dep-uid", "blockOwnerDeletion": False}
    vpn_kube.asyncio.sleep = _no_sleep
    vpn_kube.keypair = lambda: (_placeholder("private"), _placeholder("public"))
    vpn_kube.preshared_key = lambda: _placeholder("psk")
    state.instance_name = "sealskin"
    record = json.loads(json.dumps(WIREGUARD))
    state.vpn_profiles[record["id"]] = record
    endpoint = record["endpoints"][0]
    key = vpn.key_for(record["id"], endpoint["id"])
    first = await vpn.acquire(record, endpoint, SESSION)
    vpn.launched(key)
    state.sessions[SESSION] = {"vpn": {"profile": record["id"], "endpoint": endpoint["id"], "key": key, **{k: first[k] for k in ("spoke_public_key", "spoke_address")}}}
    second = await vpn.acquire(record, endpoint, OTHER)
    vpn.launched(key)
    tunnels = await vpn.tunnels(record["id"])
    recorder.calls.append({"method": "TUNNELS", "tunnels": [t.model_dump() for t in tunnels]})
    fake.pods[vpn_kube._name(key)]["status"]["phase"] = "Failed"
    await vpn.reconcile()
    await vpn.release({"key": key, **{k: second[k] for k in ("spoke_public_key", "spoke_address")}})
    del state.sessions[SESSION]
    await vpn.release({"key": key, **{k: first[k] for k in ("spoke_public_key", "spoke_address")}})
    return recorder.calls


async def main() -> None:
    kp.socket.gethostname = lambda: "sealskin-0"
    kp.asyncio.sleep = _no_sleep
    kp.NVIDIA_GPUS_DIR = "/nonexistent-nvidia"
    os.makedirs(HERE, exist_ok=True)
    for flow in (launch, failures, gpus, images, hub):
        calls = await flow()
        with open(os.path.join(HERE, f"{flow.__name__}.json"), "w", encoding="utf-8") as handle:
            json.dump(calls, handle, indent=1)
            handle.write("\n")


if __name__ == "__main__":
    asyncio.run(main())
