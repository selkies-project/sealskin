"""Write the files the Python server renders for a VPN gateway, and the keys and subnets it picks, for the Rust server's tests.

`vpn/render.json` pairs a profile, an endpoint, the gateway's address, and the
node's addresses with what `vpn.render` answers for them; `vpn/keys.json` the
gateway keys and mesh host names of a few profiles and endpoints; and
`vpn/subnets.json` the `/24` `_free_subnet` picks from a range beside the
subnets the engine's networks hold; `vpn/bundles.json` provider archives whose
members are bzip2-compressed, as `zipfile` writes them, and what
`vpn.parse_bundle` reads from each. The secrets are placeholders, no keys. Run
from the repository root with the server's Python:
`python crates/sealskin/tests/fixtures/write_vpn.py`.
"""

import base64
import io
import json
import os
import sys
import zipfile

HERE = os.path.join(os.path.dirname(os.path.abspath(__file__)), "vpn")
sys.path.insert(0, os.path.join(os.path.dirname(HERE), "..", "..", "..", "..", "server"))

from app import cluster, vpn  # noqa: E402
from app.settings import settings  # noqa: E402

WIREGUARD = {
    "id": "p-wg", "name": "Office", "kind": "wireguard",
    "secret": {
        "template": "[Interface]\nPrivateKey = placeholder-not-a-key\nAddress = 10.64.1.2/32, fd00::2/128\n"
        "DNS = 10.64.0.1, fd00::1, resolver.example, 1.1.1.1\nMTU = 1380\n",
        "preshared_keys": {"e-1": "placeholder-shared"},
    },
}
OPENVPN = {
    "id": "p-ovpn", "name": "Provider", "kind": "openvpn",
    "secret": {
        "template": "client\ndev tun\nauth-user-pass\ndhcp-option DNS 10.8.0.1\ndhcp-option DNS not-an-address\n"
        "dhcp-option DNS 10.8.0.2\nverb 3\n",
        "username": "it's me", "password": "a b$c",
    },
}
OPENVPN_PLAIN = {"id": "p-plain", "name": "Plain", "kind": "openvpn", "secret": {"template": "client\nremote-cert-tls server\n"}}
MESH = {
    "id": "p-mesh", "name": "Mesh", "kind": "tailscale", "control_url": "https://control.example/",
    "mesh_prefix": "Sealskin Lab", "mesh_tags": "tag:sealskin,tag:lab", "mesh_direct": False, "mesh_egress": "direct",
    "mesh_exit_node": "", "secret": {"join_key": "placeholder-join"},
}
MESH_EXIT = {
    "id": "p-exit", "name": "Exit", "kind": "tailscale", "mesh_egress": "exit", "mesh_exit_node": "exit-1",
    "secret": {"join_key": "placeholder-join-2"},
}
CASES = [
    (WIREGUARD, {"id": "e-1", "host": "vpn.example.com", "port": 51820, "proto": "udp", "public_key": "placeholder-public",
                 "allowed_ips": "0.0.0.0/0, ::/0"}, "10.230.0.2", []),
    (WIREGUARD, {"id": "e-2", "host": "198.51.100.7", "port": 443, "proto": "udp", "public_key": "placeholder-public-2"},
     "10.230.1.2", []),
    (OPENVPN, {"id": "e-1", "host": "nl 1.example.net", "port": 1194, "proto": "tcp"}, "10.230.2.2", []),
    (OPENVPN_PLAIN, {"id": "e-1", "host": "ovpn.example", "port": 1194, "proto": "udp"}, "10.230.3.2", []),
    (MESH, {"id": "mesh", "host": "", "port": 0, "proto": ""}, "10.230.4.2",
     ["192.0.2.10", " 192.0.2.10", "fe80::1", "not-an-address", "198.51.100.1", "192.0.2.10"]),
    (MESH_EXIT, {"id": "mesh", "host": "", "port": 0, "proto": ""}, "10.230.5.2", ["192.0.2.10"]),
]

os.makedirs(HERE, exist_ok=True)
cluster.NODE_ID = "east-1"
rendered = [
    {"record": record, "endpoint": endpoint, "gateway_ip": gateway_ip, "node_addresses": addresses,
     "files": vpn.render(record, endpoint, gateway_ip, addresses)}
    for record, endpoint, gateway_ip, addresses in CASES
]
keys = []
for node_id in ("east-1", "sealskin-lab-east", "Sealskin Lab"):
    cluster.NODE_ID = cluster.node_id_for(node_id)
    for record in (MESH, MESH_EXIT, {**MESH, "mesh_prefix": ""}):
        endpoint = {"id": "mesh"}
        keys.append({"node_id": cluster.NODE_ID, "record": record, "endpoint": endpoint,
                     "key": vpn.key_for(record["id"], endpoint["id"]), "hostname": vpn._mesh_hostname(record, endpoint)})


class Network:
    def __init__(self, subnets):
        self.attrs = {"IPAM": {"Config": [{"Subnet": subnet} for subnet in subnets] + [{"Gateway": "x"}]}}


class Networks:
    def __init__(self, subnets):
        self.subnets = subnets

    def list(self):
        return [Network(self.subnets), Network(["fd00:1::/64", "not a subnet"])]


class Client:
    def __init__(self, subnets):
        self.networks = Networks(subnets)


subnets = []
for pool, used in (
    ("10.230.0.0/16", ["172.17.0.0/16"]),
    ("10.230.0.0/16", ["10.230.0.0/24", "10.230.1.0/25", "10.0.0.0/8"]),
    ("10.230.0.0/16", ["10.230.0.0/23", "10.230.3.128/25"]),
    ("10.230.5.7/22", ["10.230.4.0/24"]),
    ("10.230.0.0/24", ["10.230.0.0/24"]),
):
    settings.vpn_subnets = pool
    try:
        picked = str(vpn._free_subnet(Client(used)))
    except RuntimeError as exc:
        picked = {"error": str(exc)}
    subnets.append({"pool": pool, "used": used, "picked": picked})


def bzipped(members, crc_off=False):
    """A zip of `members` (name, text) compressed with bzip2; `crc_off` spoils its first member's CRC in both headers."""
    buffer = io.BytesIO()
    with zipfile.ZipFile(buffer, "w", compression=zipfile.ZIP_BZIP2) as archive:
        for name, text in members:
            archive.writestr(name, text)
    data = bytearray(buffer.getvalue())
    if crc_off:
        data[14] ^= 1
        data[data.index(b"PK\x01\x02") + 16] ^= 1
    return bytes(data)


OVPN = "client\ndev tun\nproto udp\nauth-user-pass\n<ca>\n-----BEGIN CERTIFICATE-----\nMIIB\n-----END CERTIFICATE-----\n</ca>\n"
members = [
    ("ovpn_udp/a.example.com.udp.ovpn", "remote a.example.com 1194\n" + OVPN),
    ("ovpn_udp/b.example.com.udp.ovpn", "remote b.example.com 1194\n" + OVPN),
    ("wg/c.conf", WIREGUARD["secret"]["template"] + "\n[Peer]\nPublicKey = cGVlcg==\nEndpoint = c.example.com:51820\nAllowedIPs = 0.0.0.0/0\n"),
]
bundles = []
for label, data in (("bzip2", bzipped(members)), ("bzip2 with a bad CRC", bzipped(members, crc_off=True))):
    try:
        read = {"parsed": [{"kind": p.kind, "template": p.template, "endpoints": p.endpoints, "files": p.files} for p in vpn.parse_bundle("a.zip", data)]}
    except Exception as exc:  # noqa: BLE001
        read = {"error": type(exc).__name__, "message": str(exc)}
    bundles.append({"name": label, "archive": base64.b64encode(data).decode(), **read})
for name, value in (("render.json", rendered), ("keys.json", keys), ("subnets.json", subnets), ("bundles.json", bundles)):
    with open(os.path.join(HERE, name), "w", encoding="utf-8") as handle:
        json.dump(value, handle, indent=1, ensure_ascii=False)
        handle.write("\n")
