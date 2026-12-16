"""VPN profiles: importing provider bundles, sealing their secrets, who may pick what, and the gateway's files."""

import asyncio
import io
import json
import threading
import zipfile
from pathlib import Path

import pytest
import yaml
from fastapi import HTTPException

from app import cluster, filecrypt, store, vpn
from app.providers.base_provider import MANAGED_BY_LABEL
from app.settings import settings
from app.state import state
from tests.test_cluster import _other_node

DOCKERFILE = Path(__file__).resolve().parents[2] / "vpn" / "Dockerfile"

OVPN_BODY = """client
dev tun
proto udp
resolv-retry infinite
remote-random
nobind
persist-key
auth-user-pass
cipher AES-256-GCM
verb 3
<ca>
-----BEGIN CERTIFICATE-----
MIIFCjCCAvKgAwIBAgIBATANBgkqhkiG9w0BAQ0FADA5
-----END CERTIFICATE-----
</ca>
<tls-auth>
-----BEGIN OpenVPN Static key V1-----
e685bdaf659a25a200e2b9e39e51ff03
-----END OpenVPN Static key V1-----
</tls-auth>
key-direction 1
"""

WG_INTERFACE = """[Interface]
PrivateKey = cGVlci1wcml2YXRlLWtleS1wZWVyLXByaXZhdGUta2V5MQ=
Address = 10.64.0.5/32
DNS = 10.64.0.1
"""


def _zip(files: dict[str, str]) -> bytes:
    buffer = io.BytesIO()
    with zipfile.ZipFile(buffer, "w") as archive:
        for name, content in files.items():
            archive.writestr(name, content)
    return buffer.getvalue()


def _nord_zip(servers=("us100", "us101", "de200")) -> bytes:
    files = {}
    for server in servers:
        files[f"ovpn_udp/{server}.example.com.udp.ovpn"] = f"# comment\nremote {server}.example.com 1194\n{OVPN_BODY}"
        files[f"ovpn_tcp/{server}.example.com.tcp.ovpn"] = f"remote {server}.example.com 443\nproto tcp\n{OVPN_BODY.replace('proto udp', 'proto tcp')}"
    return _zip(files)


def test_a_provider_bundle_is_one_template_with_an_endpoint_per_file_and_protocol():
    (group,) = vpn.parse_bundle("ovpn.zip", _nord_zip())
    assert group.kind == "openvpn" and group.needs_credentials
    assert "remote " not in group.template and "proto " not in group.template and "remote-random" not in group.template
    assert "<ca>" in group.template and "auth-user-pass\n" in group.template
    # The TCP and UDP folders differ in the server line alone, so they are endpoints of one profile.
    assert [(e["label"], e["port"]) for e in group.endpoints] == [
        ("de200.example.com:443/tcp", 443),
        ("us100.example.com:443/tcp", 443),
        ("us101.example.com:443/tcp", 443),
        ("de200.example.com:1194/udp", 1194),
        ("us100.example.com:1194/udp", 1194),
        ("us101.example.com:1194/udp", 1194),
    ]


def test_imported_profiles_are_named_after_the_upload():
    (record,) = vpn.import_profiles("Nord", "ovpn.zip", _nord_zip(), username="svc", password="pw")
    assert record["name"] == "Nord"
    assert record["needs_credentials"] and record["published"] == [] and record["users"] == ["all"]
    assert vpn._secret(record)["username"] == "svc"
    assert set(state.vpn_profiles) == {record["id"]}


def test_a_template_that_asks_for_credentials_needs_them():
    with pytest.raises(ValueError, match="username and password"):
        vpn.import_profiles("Nord", "ovpn.zip", _nord_zip())


def test_one_file_with_repeated_remotes_gives_distinct_endpoints_labelled_by_port():
    text = "client\nremote vpn.example.com 1194 udp\nremote vpn.example.com 1194 udp\nremote vpn.example.com 443 tcp\n<ca>\nx\n</ca>\n"
    (group,) = vpn.parse_bundle("profile.ovpn", text.encode())
    assert [(e["host"], e["port"], e["proto"], e["label"]) for e in group.endpoints] == [
        ("vpn.example.com", 1194, "udp", "vpn.example.com:1194/udp"),
        ("vpn.example.com", 443, "tcp", "vpn.example.com:443/tcp"),
    ]
    assert not group.needs_credentials


def test_split_certificate_files_are_inlined_from_the_bundle():
    files = {
        "OpenVPN256/openvpn.ovpn": "client\nremote 1.2.3.4 443\nproto tcp\nca ca.crt\ncert client.crt\nkey client.key\ntls-auth ta.key 1\n",
        "OpenVPN256/ca.crt": "CA\n",
        "OpenVPN256/client.crt": "CERT\n",
        "OpenVPN256/client.key": "KEY\n",
        "OpenVPN256/ta.key": "TA\n",
    }
    (group,) = vpn.parse_bundle("cyberghost.zip", _zip(files))
    assert "<ca>\nCA\n</ca>" in group.template and "<key>\nKEY\n</key>" in group.template
    assert "<tls-auth>\nTA\n</tls-auth>\nkey-direction 1" in group.template
    assert "ca ca.crt" not in group.template
    assert group.endpoints[0]["label"] == "openvpn"


def test_a_missing_certificate_file_is_refused():
    with pytest.raises(ValueError, match="not in the upload"):
        vpn.parse_bundle("x.ovpn", b"client\nremote a.b 1194\nca missing.crt\n")


def test_wireguard_files_sharing_an_interface_are_one_profile_with_a_peer_each():
    files = {
        "se-sto-001.conf": WG_INTERFACE + "\n[Peer]\nPublicKey = peer1\nPresharedKey = psk1\nAllowedIPs = 0.0.0.0/0\nEndpoint = 185.1.1.1:51820\n",
        "se-sto-002.conf": WG_INTERFACE + "[Peer]\nPublicKey = peer2\nAllowedIPs = 0.0.0.0/0,::/0\nEndpoint = [2a03::1]:51820\n",
    }
    (group,) = vpn.parse_bundle("mullvad.zip", _zip(files))
    assert group.kind == "wireguard"
    assert group.template == "PrivateKey = cGVlci1wcml2YXRlLWtleS1wZWVyLXByaXZhdGUta2V5MQ=\nAddress = 10.64.0.5/32\nDNS = 10.64.0.1\n"
    assert [(e["host"], e["port"], e["public_key"], e["preshared_key"], e["label"]) for e in group.endpoints] == [
        ("185.1.1.1", 51820, "peer1", "psk1", "se-sto-001"),
        ("2a03::1", 51820, "peer2", "", "se-sto-002"),
    ]
    (record,) = vpn.import_profiles("Mullvad", "mullvad.zip", _zip(files))
    secret = vpn._secret(record)
    assert secret["preshared_keys"] == {record["endpoints"][0]["id"]: "psk1"}
    assert "preshared_key" not in record["endpoints"][0]


def test_wireguard_files_with_their_own_keys_are_profiles_of_their_own():
    files = {
        "a.conf": WG_INTERFACE + "[Peer]\nPublicKey = p\nEndpoint = h:1\n",
        "b.conf": WG_INTERFACE.replace("MQ=", "Mg=") + "[Peer]\nPublicKey = p\nEndpoint = h:1\n",
    }
    groups = vpn.parse_bundle("proton.zip", _zip(files))
    assert len(groups) == 2
    records = vpn.import_profiles("Proton", "proton.zip", _zip(files))
    assert sorted(r["name"] for r in records) == ["Proton a", "Proton b"]


def test_the_chosen_type_must_match_the_config():
    with pytest.raises(ValueError, match="is an OpenVPN config; pick that type"):
        vpn.import_profiles("Nord", "ovpn.zip", _nord_zip(("us1",)), username="u", password="p", kind="wireguard")
    (record,) = vpn.import_profiles("Nord", "ovpn.zip", _nord_zip(("us1",)), username="u", password="p", kind="openvpn")
    assert record["kind"] == "openvpn"


def test_an_upload_with_no_config_is_refused():
    with pytest.raises(ValueError, match="Nothing in the upload"):
        vpn.parse_bundle("readme.zip", _zip({"readme.txt": "hi"}))


def test_secrets_are_sealed_under_the_store_key_and_survive_a_save(monkeypatch):
    monkeypatch.setattr(settings, "store_key", "cluster-secret")
    (record,) = vpn.import_profiles("Office", "a.ovpn", b"client\nremote a.b 1194\nauth-user-pass\n<ca>\nx\n</ca>\n", username="u", password="p")
    assert "secret" not in record and record["sealed"]["key_id"] == filecrypt.key_id()
    assert vpn._secret(record) == {"template": "client\nauth-user-pass\n<ca>\nx\n</ca>\n", "preshared_keys": {}, "username": "u", "password": "p"}
    import asyncio

    asyncio.run(vpn.save())
    written = yaml.safe_load(open(settings.vpn_profiles_path, encoding="utf-8"))
    assert "auth-user-pass" not in yaml.safe_dump(written) and "u\n" not in yaml.safe_dump(written)
    state.vpn_profiles.clear()
    vpn.load()
    assert vpn.readable(state.vpn_profiles[record["id"]])
    monkeypatch.setattr(settings, "store_key", "another-secret")
    assert not vpn.readable(state.vpn_profiles[record["id"]])
    with pytest.raises(vpn.Unusable):
        vpn.render(state.vpn_profiles[record["id"]], record["endpoints"][0], "10.230.0.2")


def _user(username="alice", groups=(), vpn_allowed=True, admin=False):
    return {"username": username, "groups": list(groups), "is_admin": admin, "effective_settings": {"vpn": vpn_allowed, "groups": list(groups)}}


def test_users_are_offered_the_profiles_open_to_them_and_the_endpoints_published(monkeypatch):
    monkeypatch.setattr(vpn, "_on_docker", lambda: True)
    (record,) = vpn.import_profiles("Nord", "ovpn.zip", _nord_zip(("us1", "de1", "fr1")), username="u", password="p", users=["bob"], groups=["staff"])
    ids = [e["id"] for e in record["endpoints"]]
    assert len(ids) == 6
    assert vpn.choices_for(_user("alice")) == []
    assert [c.name for c in vpn.choices_for(_user("bob"))] == ["Nord"]
    assert [c.name for c in vpn.choices_for(_user("carol", groups=["staff"]))] == ["Nord"]
    # Nothing published offers the first endpoint alone; publishing orders the offer.
    assert [e.id for e in vpn.choices_for(_user("bob"))[0].endpoints] == ids[:1]
    vpn.update_profile(record, {"published": [ids[2], ids[0]]})
    assert [e.id for e in vpn.choices_for(_user("bob"))[0].endpoints] == [ids[2], ids[0]]
    assert vpn.choices_for(_user("bob", vpn_allowed=False)) == []


def test_choose_resolves_a_launch_to_a_profile_and_an_endpoint():
    from fastapi import HTTPException

    (record,) = vpn.import_profiles("Nord", "ovpn.zip", _nord_zip(("us1", "de1")), username="u", password="p", users=["bob"], groups=[])
    ids = [e["id"] for e in record["endpoints"]]
    assert vpn.choose(None, None, _user("bob"), _user("bob")["effective_settings"]) is None
    chosen = vpn.choose(record["id"], None, _user("bob"), _user("bob")["effective_settings"])
    assert chosen[1]["id"] == ids[0]
    vpn.update_profile(record, {"published": [ids[1]]})
    with pytest.raises(HTTPException) as refused:
        vpn.choose(record["id"], ids[0], _user("bob"), _user("bob")["effective_settings"])
    assert refused.value.status_code == 404
    with pytest.raises(HTTPException) as refused:
        vpn.choose(record["id"], None, _user("alice"), _user("alice")["effective_settings"])
    assert refused.value.status_code == 403
    with pytest.raises(HTTPException) as refused:
        vpn.choose(record["id"], None, _user("bob", vpn_allowed=False), {"vpn": False})
    assert refused.value.status_code == 403
    assert vpn.choose(record["id"], None, _user("admin", admin=True), _user("admin")["effective_settings"])[1]["id"] == ids[1]


def test_update_changes_what_was_given_and_refuses_unknown_endpoints():
    (record,) = vpn.import_profiles("Nord", "ovpn.zip", _nord_zip(("us1",)), username="u", password="p")
    endpoint_id = record["endpoints"][0]["id"]
    vpn.update_profile(record, {"name": "Work", "max_tunnels": 3, "labels": {endpoint_id: "Chicago"}, "username": "u2", "password": "p2"})
    assert record["name"] == "Work" and record["max_tunnels"] == 3 and record["revision"] == 2
    assert record["endpoints"][0]["label"] == "Chicago"
    assert vpn._secret(record)["password"] == "p2"
    with pytest.raises(ValueError, match="Unknown endpoint"):
        vpn.update_profile(record, {"published": ["nope"]})
    assert vpn.view(record).has_credentials and vpn.view(record).needs_credentials


def test_endpoints_are_edited_added_and_removed_in_place():
    (record,) = vpn.import_profiles("Mullvad", "a.conf", (WG_INTERFACE + "[Peer]\nPublicKey = p1\nPresharedKey = psk1\nEndpoint = 1.1.1.1:51820\n[Peer]\nPublicKey = p2\nEndpoint = 2.2.2.2:51820\n").encode())
    first, second = record["endpoints"]
    vpn.update_profile(record, {"published": [second["id"], first["id"]]})
    edits = [
        {"id": first["id"], "label": "Stockholm", "host": "1.1.1.1", "port": 51821, "public_key": "p1", "preshared_key": None},
        {"id": "new-1", "host": "3.3.3.3", "port": 51820, "public_key": "p3", "preshared_key": "psk3", "label": ""},
    ]
    # A new endpoint is published in the same save under the id the editor gave it.
    vpn.update_profile(record, {"endpoints": edits, "published": ["new-1", first["id"]]})
    kept, new = record["endpoints"]
    assert kept["id"] == first["id"] and kept["label"] == "Stockholm" and kept["port"] == 51821
    assert new["label"] == "3.3.3.3" and new["public_key"] == "p3" and new["proto"] == "udp" and new["id"] != "new-1"
    assert vpn._secret(record)["preshared_keys"] == {first["id"]: "psk1", new["id"]: "psk3"}
    assert record["published"] == [new["id"], first["id"]]
    assert [e.has_preshared_key for e in vpn.view(record).endpoints] == [True, True]
    vpn.update_profile(record, {"endpoints": [{"id": first["id"], "host": "1.1.1.1", "port": 51821, "public_key": "p1", "preshared_key": ""}]})
    assert vpn._secret(record)["preshared_keys"] == {}
    with pytest.raises(ValueError, match="public key"):
        vpn.update_profile(record, {"endpoints": [{"host": "h", "port": 1}]})


def test_endpoints_are_added_from_another_upload_of_the_same_kind():
    (record,) = vpn.import_profiles("Nord", "ovpn.zip", _nord_zip(("us1",)), username="u", password="p")
    added = vpn.add_endpoints(record, "more.zip", _nord_zip(("us1", "de1")))
    assert added == 2 and sorted(e["label"] for e in record["endpoints"]) == ["de1.example.com:1194/udp", "de1.example.com:443/tcp", "us1.example.com:1194/udp", "us1.example.com:443/tcp"]
    with pytest.raises(ValueError, match="not an OpenVPN config"):
        vpn.add_endpoints(record, "a.conf", (WG_INTERFACE + "[Peer]\nPublicKey = p\nEndpoint = h:1\n").encode())


def test_connections_are_counted_across_the_deployment(monkeypatch):
    from app import cluster

    (record,) = vpn.import_profiles("Nord", "ovpn.zip", _nord_zip(("us1",)), username="u", password="p")
    tcp, udp = (e["id"] for e in record["endpoints"])
    monkeypatch.setattr(vpn, "_on_docker", lambda: False)
    monkeypatch.setattr(cluster, "members", lambda *a, **k: [cluster.NODE_ID, "n97", "n98"])
    reports = {
        "n97": {"name": "n97", "sessions": [{"vpn": {"profile": record["id"], "endpoint": udp}}, {"vpn": {"profile": record["id"], "endpoint": udp}}, {"vpn": None}]},
        "n98": {"name": "n98", "sessions": [{"vpn": {"profile": record["id"], "endpoint": tcp}}, {"vpn": {"profile": "other", "endpoint": tcp}}]},
    }
    monkeypatch.setattr(cluster, "status_of", lambda node_id: reports.get(node_id))
    tunnels = vpn.tunnels_sync(record["id"])
    assert [(t.node, t.endpoint, t.sessions, t.state) for t in tunnels] == [("n97", udp, 2, "running"), ("n98", tcp, 1, "running")]


def test_the_gateway_files_of_each_kind():
    (ovpn,) = vpn.import_profiles("Nord", "ovpn.zip", _nord_zip(("us1",)), username="svc", password="pw")
    udp = next(e for e in ovpn["endpoints"] if e["proto"] == "udp")
    files = vpn.render(ovpn, udp, "10.230.0.2")
    assert files["env"] == "KIND=openvpn\nENDPOINT_HOST=us1.example.com\nENDPOINT_PORT=1194\nENDPOINT_PROTO=udp\nDNS_UPSTREAM=''\nWG_ADDRESS=''\nWG_MTU=''\n"
    assert files["auth.txt"] == "svc\npw\n" and files["resolv.conf"] == "nameserver 10.230.0.2\n"
    assert files["client.ovpn"].startswith("client\ndev tun\n")

    (wg,) = vpn.import_profiles("Mullvad", "a.conf", (WG_INTERFACE + "MTU = 1380\n[Peer]\nPublicKey = peer1\nPresharedKey = psk1\nEndpoint = 185.1.1.1:51820\n").encode())
    files = vpn.render(wg, wg["endpoints"][0], "10.230.1.2")
    assert "WG_ADDRESS=10.64.0.5/32\nWG_MTU=1380\n" in files["env"] and "DNS_UPSTREAM=10.64.0.1\n" in files["env"]
    assert files["wg0.conf"] == (
        "[Interface]\nPrivateKey = cGVlci1wcml2YXRlLWtleS1wZWVyLXByaXZhdGUta2V5MQ=\n\n"
        "[Peer]\nPublicKey = peer1\nPresharedKey = psk1\nEndpoint = 185.1.1.1:51820\nAllowedIPs = 0.0.0.0/0\nPersistentKeepalive = 25\n"
    )
    assert "auth.txt" not in files


def test_a_mesh_profile_is_the_plane_its_address_and_a_key():
    record = vpn.import_mesh("Tailnet", "https://headscale.example.com", "tskey-auth-abc")
    (endpoint,) = record["endpoints"]
    assert record["kind"] == "tailscale" and record["control_url"] == "https://headscale.example.com"
    assert (endpoint["host"], endpoint["port"], endpoint["proto"]) == ("headscale.example.com", 443, "tcp")
    assert record["published"] == [endpoint["id"]] and record["needs_credentials"] is False
    assert vpn.view(record).control_url == "https://headscale.example.com"
    # The key is a secret like a provider's password: it is kept, and the view never carries it.
    assert vpn._secret(record)["join_key"] == "tskey-auth-abc"
    assert "join_key" not in vpn.view(record).model_dump()


def test_a_plane_on_a_port_keeps_it_and_plain_http_falls_back_to_eighty():
    record = vpn.import_mesh("Lab", "http://192.168.1.225:8080", "key")
    (endpoint,) = record["endpoints"]
    assert (endpoint["host"], endpoint["port"]) == ("192.168.1.225", 8080)
    (plain,) = vpn.import_mesh("Plain", "http://plane.example.com", "key")["endpoints"]
    assert plain["port"] == 80


@pytest.mark.parametrize(
    ("url", "key"),
    [("headscale.example.com", "k"), ("ftp://plane.example.com", "k"), ("https://", "k"), ("https://plane.example.com", "  ")],
)
def test_a_mesh_profile_refuses_an_address_that_is_no_url_or_a_missing_key(url, key):
    with pytest.raises(ValueError):
        vpn.import_mesh("Bad", url, key)


def test_a_mesh_gateway_is_given_the_plane_the_key_and_the_mesh_resolver():
    record = vpn.import_mesh("Tailnet", "https://headscale.example.com", "tskey-auth-abc")
    files = vpn.render(record, record["endpoints"][0], "10.230.2.2")
    assert files["join.key"] == "tskey-auth-abc\n"
    assert files["resolv.conf"] == "nameserver 10.230.2.2\n"
    assert "KIND=tailscale\n" in files["env"] and "CONTROL_URL=https://headscale.example.com\n" in files["env"]
    # The sessions resolve at the gateway, which sends the mesh's own names where the mesh answers
    # them and the rest where that traffic goes, so a mesh profile sets no resolver of its own.
    assert f"MESH_RESOLVER={vpn.MESH_RESOLVER}\n" in files["env"] and "DNS_UPSTREAM=''\n" in files["env"]
    # Nothing of the other kinds is rendered beside it.
    assert "wg0.conf" not in files and "client.ovpn" not in files and "auth.txt" not in files


def test_direct_paths_are_offered_unless_the_profile_turns_them_off():
    on = vpn.import_mesh("Direct", "https://plane.example.com", "k")
    off = vpn.import_mesh("Relayed", "https://plane.example.com", "k", direct=False)
    assert "MESH_DIRECT=1\n" in vpn.render(on, on["endpoints"][0], "10.230.3.2")["env"]
    assert "MESH_DIRECT=0\n" in vpn.render(off, off["endpoints"][0], "10.230.4.2")["env"]
    assert vpn.view(on).mesh_direct is True and vpn.view(off).mesh_direct is False


def test_direct_egress_is_told_the_nodes_own_addresses_to_hold_the_sessions_off():
    # A destination that is one of the node's own addresses never leaves the node: the node
    # delivers it to itself. So a session leaving by the node would reach every service the node
    # listens on, the ones a firewall in front of it keeps from the internet included, and be seen
    # there as the node. The gateway cannot see those addresses from its own namespace, so they are
    # named for it and dropped beside the private ranges.
    record = vpn.import_mesh("Tailnet", "https://plane.example.com", "k")
    env = vpn.render(record, record["endpoints"][0], "10.230.8.2", ["198.51.100.7", "10.52.3.146"])["env"]
    assert "NODE_ADDRESSES=198.51.100.7,10.52.3.146\n" in env
    # Nothing that is no IPv4 address is passed on: the rules that hold them read `ip daddr`, and a
    # value nft cannot read would take the whole ruleset with it.
    held = vpn.render(record, record["endpoints"][0], "10.230.8.2", ["198.51.100.7", "", "node.example.com", "fd00::1", "198.51.100.7"])
    assert "NODE_ADDRESSES=198.51.100.7\n" in held["env"]
    # A gateway that was told none is no worse off than before, and says so itself.
    assert "NODE_ADDRESSES=''\n" in vpn.render(record, record["endpoints"][0], "10.230.8.2")["env"]


def test_the_nodes_addresses_are_read_in_its_own_namespace_and_keep_the_address_it_is_reached_on(daemon, monkeypatch):
    monkeypatch.setattr(settings, "node_address", "198.51.100.7:8444")
    monkeypatch.setattr(vpn, "_client", lambda: daemon.client)
    assert vpn.own_addresses(daemon.client) == ["10.52.3.146", "198.51.100.7"]
    (image, command, kwargs) = daemon.ran[-1]
    # Only the node's own namespace holds its addresses, so that is where the image is run.
    assert command == ["addresses"] and kwargs["network_mode"] == "host" and kwargs["remove"] is True
    assert image == settings.vpn_image
    # A run that cannot be made leaves the address the node is reached on, which the server knows
    # without asking anything, rather than nothing at all.
    def refuse(*args, **kwargs):
        raise RuntimeError("host networking is not available")

    monkeypatch.setattr(daemon.containers_api, "run", refuse)
    assert vpn.own_addresses(daemon.client) == ["198.51.100.7"]
    # And a node reached by a name alone has nothing to add to what the run found.
    monkeypatch.setattr(settings, "node_address", "node.example.com:8444")
    monkeypatch.setattr(daemon.containers_api, "run", lambda *a, **k: b"198.51.100.7\n")
    assert vpn.own_addresses(daemon.client) == ["198.51.100.7"]


def test_a_mesh_profile_leaves_by_this_node_unless_it_was_told_otherwise():
    # What the mesh does not answer for leaves as it would have without the profile, which is what
    # a mesh client does for the machine it runs on.
    plain = vpn.import_mesh("Tailnet", "https://plane.example.com", "k")
    held = vpn.import_mesh("Mesh only", "https://plane.example.com", "k", egress="mesh")
    out = vpn.import_mesh("By the exit", "https://plane.example.com", "k", egress="exit", exit_node="egress-fra")
    assert "MESH_EGRESS=direct\n" in vpn.render(plain, plain["endpoints"][0], "10.230.5.2")["env"]
    assert "MESH_EGRESS=mesh\n" in vpn.render(held, held["endpoints"][0], "10.230.6.2")["env"]
    rendered = vpn.render(out, out["endpoints"][0], "10.230.7.2")["env"]
    assert "MESH_EGRESS=exit\n" in rendered and "MESH_EXIT_NODE=egress-fra\n" in rendered
    assert (vpn.view(plain).mesh_egress, vpn.view(held).mesh_egress) == ("direct", "mesh")
    assert vpn.view(out).mesh_egress == "exit" and vpn.view(out).mesh_exit_node == "egress-fra"


def test_leaving_by_a_peer_needs_a_peer_to_name():
    with pytest.raises(ValueError):
        vpn.import_mesh("Nameless", "https://plane.example.com", "k", egress="exit")
    with pytest.raises(ValueError):
        vpn.import_mesh("Unknown way", "https://plane.example.com", "k", egress="sideways")
    record = vpn.import_mesh("Tailnet", "https://plane.example.com", "k")
    with pytest.raises(ValueError):
        vpn.update_profile(record, {"egress": "exit"})
    # Refused before anything was written, so the profile is what it was.
    assert vpn.view(record).mesh_egress == "direct"


def test_how_a_mesh_profiles_sessions_leave_is_changed_by_an_edit():
    record = vpn.import_mesh("Tailnet", "https://plane.example.com", "k")
    vpn.update_profile(record, {"egress": "exit", "exit_node": "  egress-ams  "})
    assert (record["mesh_egress"], record["mesh_exit_node"]) == ("exit", "egress-ams")
    # The peer stays named for a later edit, and the sessions stop leaving by it all the same.
    vpn.update_profile(record, {"egress": "mesh"})
    rendered = vpn.render(record, record["endpoints"][0], "10.230.8.2")["env"]
    assert "MESH_EGRESS=mesh\n" in rendered and "MESH_EXIT_NODE=egress-ams\n" in rendered


def test_a_gateway_names_itself_from_the_profiles_prefix_this_node_and_itself(monkeypatch):
    record = vpn.import_mesh("Tailnet", "https://plane.example.com", "k")
    endpoint = record["endpoints"][0]
    monkeypatch.setattr(vpn.cluster, "NODE_ID", "node-a")
    name = vpn._mesh_hostname(record, endpoint)
    assert name == f"sealskin-node-a-{vpn.key_for(record['id'], endpoint['id'])[:6]}"
    # A plane keeps one member per name, so the same profile on another node asks for another name.
    monkeypatch.setattr(vpn.cluster, "NODE_ID", "node-b")
    assert vpn._mesh_hostname(record, endpoint) != name
    assert len(name) <= 63

    # A node already named for the server does not carry the prefix twice.
    for node, expected in (("sealskin", "sealskin"), ("sealskin-mesh", "sealskin-mesh"), ("pve03", "sealskin-pve03")):
        monkeypatch.setattr(vpn.cluster, "NODE_ID", node)
        assert vpn._mesh_hostname(record, endpoint).startswith(f"{expected}-")

    # The administrator picks the prefix, never the whole name, and it is made safe for a label.
    chosen = vpn.import_mesh("Named", "https://plane.example.com", "k", hostname="Egress FRA")
    rendered = vpn.render(chosen, chosen["endpoints"][0], "10.230.5.2")["env"]
    assert "MESH_HOSTNAME=egress-fra-pve03-" in rendered


def test_tags_are_advertised_only_when_the_profile_names_them():
    plain = vpn.import_mesh("Plain", "https://plane.example.com", "k")
    tagged = vpn.import_mesh("Tagged", "https://plane.example.com", "k", tags="tag:sealskin,tag:egress")
    assert "MESH_TAGS=''\n" in vpn.render(plain, plain["endpoints"][0], "10.230.6.2")["env"]
    assert "MESH_TAGS=tag:sealskin,tag:egress\n" in vpn.render(tagged, tagged["endpoints"][0], "10.230.7.2")["env"]


def test_a_mesh_key_is_replaced_the_way_a_credential_is():
    record = vpn.import_mesh("Tailnet", "https://plane.example.com", "tskey-old")
    vpn.update_profile(record, {"join_key": "  tskey-new  "})
    # A plane expires its keys, so a profile outlives the key it was imported with.
    assert vpn.render(record, record["endpoints"][0], "10.230.8.2")["join.key"] == "tskey-new\n"
    assert record["revision"] == 2


class _Network:
    def __init__(self, subnet):
        self.attrs = {"IPAM": {"Config": [{"Subnet": subnet}]}}


class _Client:
    def __init__(self, subnets):
        self.networks = self

    def list(self):
        return [_Network(s) for s in self._subnets]


def test_a_gateway_network_takes_the_first_free_slice_of_the_pool(monkeypatch):
    client = _Client.__new__(_Client)
    client.networks = client
    client._subnets = ["172.17.0.0/16", "10.230.0.0/24", "10.230.1.0/24"]
    assert str(vpn._free_subnet(client)) == "10.230.2.0/24"
    monkeypatch.setattr(settings, "vpn_subnets", "10.230.0.0/23")
    with pytest.raises(RuntimeError, match="No free /24"):
        vpn._free_subnet(client)


def test_a_launch_without_docker_offers_no_vpn(monkeypatch):
    monkeypatch.setattr(vpn, "_on_docker", lambda: False)
    vpn.import_profiles("Nord", "ovpn.zip", _nord_zip(("us1",)), username="u", password="p")
    assert vpn.choices_for(_user("bob")) == []


def test_script_directives_of_an_openvpn_config_are_dropped(caplog):
    text = "client\nremote a.b 1194\nup /tmp/x.sh\nplugin foo.so\nscript-security 2\nroute-up 'sh -c id'\ncipher AES-256-GCM\n<ca>\nx\n</ca>\n"
    with caplog.at_level("WARNING", logger="app.vpn"):
        (group,) = vpn.parse_bundle("hooks.ovpn", text.encode())
    assert group.template == "client\ncipher AES-256-GCM\n<ca>\nx\n</ca>\n"
    assert "dropped up, plugin, script-security, route-up" in caplog.text


# --- Gateways against a fake Docker daemon ----------------------------------------


class _Gateway:
    """A gateway container as the daemon shows it; starting or restarting it makes it healthy."""

    def __init__(self, daemon, name, status="running", health="healthy", created="2026-10-14T00:00:00Z"):
        self.daemon, self.name, self.id, self.status = daemon, name, name, status
        self.labels = {vpn.KEY_LABEL: name.removeprefix("sealskin-vpn-")}
        self.attrs = {"State": {"Health": {"Status": health}}, "Created": created, "NetworkSettings": {"Networks": {name: {"IPAddress": "10.230.0.2"}}}}
        self.actions = []

    def reload(self):
        pass

    def start(self, action="start"):
        self.actions.append(action)
        self.status = "running"
        self.attrs["State"]["Health"]["Status"] = "healthy"

    def restart(self, timeout=None):
        self.start("restart")

    def remove(self, v=False, force=False):
        self.actions.append("remove" if v else "remove, keeping its volumes")
        self.daemon.containers.pop(self.name, None)

    def logs(self, tail=3):
        return b""


class _Net:
    def __init__(self, daemon, name, **options):
        self.daemon, self.name, self.containers, self.attrs = daemon, name, [], {"IPAM": {"Config": [{"Subnet": "10.230.0.0/24"}]}}
        self.options, self.joined = options, {}

    def connect(self, container, **kwargs):
        self.joined[getattr(container, "name", container)] = kwargs

    def disconnect(self, container, force=False):
        pass

    def remove(self):
        self.daemon.networks.pop(self.name, None)


class _Daemon:
    """What `vpn._acquire_sync` and `_teardown_sync` ask of a Docker client."""

    def __init__(self):
        from docker.errors import NotFound

        self.containers = {}
        self.networks = {"bridge": _Net(self, "bridge")}
        self.not_found = NotFound
        #: What a one-shot helper was run with, and what the `addresses` run answers.
        self.ran: list[tuple[str, list[str], dict]] = []
        self.addresses = b"198.51.100.7\n10.52.3.146\n"
        daemon = self

        class Containers:
            def get(self, name):
                if name not in daemon.containers:
                    raise daemon.not_found(name)
                return daemon.containers[name]

            def list(self, all=False, filters=None):
                return [c for c in daemon.containers.values() if c.name.startswith("sealskin-vpn-")]

            def create(self, image, name, **kwargs):
                daemon.containers[name] = _Gateway(daemon, name, status="created", health=None)
                daemon.containers[name].attrs["NetworkSettings"]["Networks"][name]["IPAddress"] = kwargs["networking_config"][name]
                return daemon.containers[name]

            def run(self, image, command, **kwargs):
                daemon.ran.append((image, command, kwargs))
                return daemon.addresses

        class Networks:
            def get(self, name):
                if name not in daemon.networks:
                    raise daemon.not_found(name)
                return daemon.networks[name]

            def list(self):
                return list(daemon.networks.values())

            def create(self, name, **kwargs):
                daemon.networks[name] = _Net(daemon, name, **kwargs)
                return daemon.networks[name]

        class Images:
            def get(self, image):
                return object()

        class Api:
            def create_endpoint_config(self, ipv4_address):
                return ipv4_address

        self.containers_api, self.networks_api, self.images, self.api = Containers(), Networks(), Images(), Api()

    @property
    def client(self):
        daemon = self

        class Client:
            containers = daemon.containers_api
            networks = daemon.networks_api
            images = daemon.images
            api = daemon.api

        return Client()


@pytest.fixture
def daemon(monkeypatch):
    fake = _Daemon()
    monkeypatch.setattr(vpn, "_client", lambda: fake.client)
    monkeypatch.setattr(vpn, "_on_docker", lambda: True)
    monkeypatch.setattr(vpn, "_on_kubernetes", lambda: False)
    monkeypatch.setattr(vpn.time, "sleep", lambda _s: None)
    monkeypatch.setattr(vpn, "_server_held", False)
    vpn._in_flight.clear()
    yield fake
    vpn._in_flight.clear()


def _gateway_of(daemon, status="running", health="healthy", created="2026-10-14T00:00:00Z"):
    (record,) = vpn.import_profiles("Mullvad", "a.conf", (WG_INTERFACE + "[Peer]\nPublicKey = p1\nEndpoint = 1.1.1.1:51820\n").encode())
    endpoint = record["endpoints"][0]
    key = vpn.key_for(record["id"], endpoint["id"])
    name = vpn._name(key)
    daemon.containers[name] = _Gateway(daemon, name, status, health, created)
    daemon.networks[name] = _Net(daemon, name)
    return record, endpoint, key


async def test_the_gateway_is_given_the_healthcheck_its_image_declares(daemon, monkeypatch):
    (record,) = vpn.import_profiles("Mullvad", "a.conf", (WG_INTERFACE + "[Peer]\nPublicKey = p1\nEndpoint = 1.1.1.1:51820\n").encode())
    endpoint = record["endpoints"][0]
    seen = {}
    create = daemon.containers_api.create

    def capture(image, name, **kwargs):
        seen.update(kwargs)
        return create(image, name, **kwargs)

    monkeypatch.setattr(daemon.containers_api, "create", capture)
    await vpn.acquire(record, endpoint, "launching")
    assert seen["healthcheck"] == vpn.GATEWAY_HEALTHCHECK


def test_the_gateways_healthcheck_is_the_one_its_dockerfile_declares():
    line = next(line for line in DOCKERFILE.read_text().splitlines() if line.startswith("HEALTHCHECK "))
    flags, command = line.removeprefix("HEALTHCHECK ").split(" CMD ", 1)
    options = dict(flag.removeprefix("--").split("=", 1) for flag in flags.split())
    nanoseconds = {name: int(options[flag].removesuffix("s")) * 1_000_000_000 for name, flag in (("Interval", "interval"), ("Timeout", "timeout"), ("StartPeriod", "start-period"))}
    assert vpn.GATEWAY_HEALTHCHECK == {"Test": ["CMD", *json.loads(command)], **nanoseconds, "Retries": int(options["retries"])}


async def test_a_launch_in_progress_holds_the_gateway_against_a_release(daemon):
    record, endpoint, key = _gateway_of(daemon)
    name = vpn._name(key)
    got = await vpn.acquire(record, endpoint, "launching")
    assert got["key"] == key and vpn.in_flight(key) == 1 and vpn.in_use(key) == 1
    # Another session of the endpoint ends while the launch has not registered its session yet.
    await vpn.release({"key": key})
    assert name in daemon.containers and name in daemon.networks
    vpn.launched(key)
    assert vpn.in_flight(key) == 0
    await vpn.release({"key": key})
    assert name not in daemon.containers and name not in daemon.networks


async def test_reconcile_leaves_a_gateway_a_launch_holds(daemon):
    record, endpoint, key = _gateway_of(daemon, created="2020-01-01T00:00:00Z")
    name = vpn._name(key)
    await vpn.acquire(record, endpoint, "launching")
    await vpn.reconcile()
    assert name in daemon.containers
    vpn.launched(key)
    await vpn.reconcile()
    assert name not in daemon.containers


async def test_a_gateway_with_sessions_is_brought_back_in_place(daemon):
    record, endpoint, key = _gateway_of(daemon, status="exited", health="unhealthy")
    name = vpn._name(key)
    state.sessions["s"] = {"vpn": {"key": key}}
    gateway = daemon.containers[name]
    got = await vpn.acquire(record, endpoint, "another")
    assert gateway.actions == ["start"] and daemon.containers[name] is gateway and name in daemon.networks
    assert got["gateway_ip"] == "10.230.0.2" and got["network"] == name
    vpn.launched(key)

    gateway.status, gateway.attrs["State"]["Health"]["Status"], gateway.actions = "running", "unhealthy", []
    await vpn.acquire(record, endpoint, "third")
    assert gateway.actions == ["restart"] and daemon.containers[name] is gateway


async def test_a_gateway_nobody_uses_is_rebuilt(daemon):
    record, endpoint, key = _gateway_of(daemon, status="exited", health="unhealthy")
    name = vpn._name(key)
    old = daemon.containers[name]
    got = await vpn.acquire(record, endpoint, "first")
    assert old.actions == ["remove"] and daemon.containers[name] is not old
    assert daemon.containers[name].actions == ["start"] and got["gateway_ip"] == "10.230.1.2"


def _docker_server(monkeypatch, daemon, server_network="sealskin", podman=False):
    """Make this server a container on `server_network` (`None`: on the host) of Docker or Podman."""
    from app import docker_utils

    monkeypatch.setattr(state, "discovered_network", server_network)
    monkeypatch.setattr(state, "instance_name", "sealskin")
    monkeypatch.setattr(docker_utils, "engine_is_podman", lambda: podman)
    daemon.networks["sealskin"] = _Net(daemon, "sealskin")
    if server_network is None:

        connect = _Net.connect

        def not_a_container(self, container, **kwargs):
            if container == "sealskin":
                raise daemon.not_found(container)
            connect(self, container, **kwargs)

        monkeypatch.setattr(_Net, "connect", not_a_container)


def _held(daemon):
    """The helper runs that held the server's container to forwarding nothing."""
    return [kwargs for _image, command, kwargs in daemon.ran if command == ["nft", vpn.SERVER_RULES]]


@pytest.mark.parametrize(
    ("server_network", "podman", "driver"),
    [("sealskin", False, "macvlan"), ("sealskin", True, "bridge"), (None, False, "bridge")],
    ids=["docker", "podman", "server-on-host"],
)
async def test_the_sessions_network_crosses_no_host_bridge_where_the_server_joins_it(daemon, monkeypatch, server_network, podman, driver):
    _docker_server(monkeypatch, daemon, server_network, podman)
    (record,) = vpn.import_profiles("Mullvad", "a.conf", (WG_INTERFACE + "[Peer]\nPublicKey = p1\nEndpoint = 1.1.1.1:51820\n").encode())
    got = await vpn.acquire(record, record["endpoints"][0], "first")
    network = daemon.networks[got["network"]]
    # Docker hangs an internal macvlan network off a dummy link of its own only when it is given no parent.
    assert network.options["driver"] == driver and network.options["internal"] is True and "options" not in network.options
    held = _held(daemon)
    if server_network:
        assert network.joined["sealskin"] == {"driver_opt": vpn.SERVER_ENDPOINT} and got["network"] in daemon.networks["sealskin"].joined
        assert vpn.SERVER_ENDPOINT == {"com.docker.network.endpoint.sysctls": "net.ipv4.conf.IFNAME.forwarding=0"}
        assert held == [{"network_mode": "container:sealskin", "cap_add": ["NET_ADMIN"], "remove": True, "labels": {MANAGED_BY_LABEL: "sealskin-vpn-helper"}}]
    else:
        assert held == []
    vpn.launched(got["key"])
    # The server's namespace is held once, however many gateways it joins.
    (other,) = vpn.import_profiles("Proton", "b.conf", (WG_INTERFACE + "[Peer]\nPublicKey = p2\nEndpoint = 2.2.2.2:51820\n").encode())
    vpn.launched((await vpn.acquire(other, other["endpoints"][0], "second"))["key"])
    assert _held(daemon) == held


async def test_a_gateway_falls_back_to_a_bridge_where_macvlan_is_refused(daemon, monkeypatch, caplog):
    from docker.errors import APIError

    _docker_server(monkeypatch, daemon)
    start = _Gateway.start

    def start_unless_on_macvlan(self, action="start"):
        if self.daemon.networks[self.name].options.get("driver") == "macvlan":
            raise APIError("failed to create the macvlan port: operation not supported")
        start(self, action)

    monkeypatch.setattr(_Gateway, "start", start_unless_on_macvlan)
    (record,) = vpn.import_profiles("Mullvad", "a.conf", (WG_INTERFACE + "[Peer]\nPublicKey = p1\nEndpoint = 1.1.1.1:51820\n").encode())
    with caplog.at_level("WARNING", logger="app.vpn"):
        got = await vpn.acquire(record, record["endpoints"][0], "first")
    assert daemon.networks[got["network"]].options["driver"] == "bridge"
    assert daemon.containers[got["network"]].status == "running"
    assert "could not join a macvlan network" in caplog.text
    vpn.launched(got["key"])


async def test_a_server_started_again_beside_its_gateways_is_held_again(daemon, monkeypatch):
    _docker_server(monkeypatch, daemon)
    _gateway_of(daemon)
    await vpn.reconcile()
    await vpn.reconcile()
    assert len(_held(daemon)) == 1
    # A node with no gateway has nothing the server is on to hold it for.
    daemon.containers.clear()
    monkeypatch.setattr(vpn, "_server_held", False)
    await vpn.reconcile()
    assert len(_held(daemon)) == 1


async def test_a_server_on_the_host_network_never_holds_the_host_to_forwarding_nothing(daemon, monkeypatch):
    _docker_server(monkeypatch, daemon, server_network="host")
    _gateway_of(daemon)
    await vpn.reconcile()
    assert _held(daemon) == []


async def test_profile_cap_is_atomic_across_endpoints(daemon, monkeypatch):
    record = vpn.import_profiles(
        "Nord",
        "provider.zip",
        _nord_zip(("one.example", "two.example")),
        username="user",
        password="password",
    )[0]
    vpn.update_profile(record, {"max_tunnels": 1})
    _other_node()

    create = daemon.containers_api.create

    def create_with_metadata(image, name, **kwargs):
        container = create(image, name, **kwargs)
        container.labels.update(kwargs.get("labels", {}))
        return container

    monkeypatch.setattr(daemon.containers_api, "create", create_with_metadata)
    subnet = vpn._free_subnet
    gather_started = threading.Barrier(2, timeout=1.0)

    def contended(client):
        try:
            gather_started.wait()
        except threading.BrokenBarrierError:
            pass
        return subnet(client)

    monkeypatch.setattr(vpn, "_free_subnet", contended)
    endpoints = record["endpoints"][:2]
    results = await asyncio.gather(
        *(vpn.acquire(record, endpoint, "contender") for endpoint in endpoints),
        return_exceptions=True,
    )
    assert sum(isinstance(result, dict) for result in results) == 1, results
    assert [result.status_code for result in results if isinstance(result, HTTPException)] == [409], results
    assert len(daemon.containers) == 1, results
    assert len(vpn.tunnels_sync(record["id"], daemon.client)) == 1


async def test_a_capped_start_waits_for_no_other_gateway(daemon, monkeypatch):
    record = vpn.import_profiles(
        "Nord",
        "provider.zip",
        _nord_zip(("one.example", "two.example")),
        username="user",
        password="password",
    )[0]
    vpn.update_profile(record, {"max_tunnels": 2})
    first, second = record["endpoints"][:2]
    entered, release = threading.Event(), threading.Event()
    healthy = vpn._wait_healthy

    def slow(container, profile, endpoint, key):
        if endpoint["id"] == first["id"]:
            entered.set()
            release.wait(5)
        return healthy(container, profile, endpoint, key)

    monkeypatch.setattr(vpn, "_wait_healthy", slow)
    starting = asyncio.create_task(vpn.acquire(record, first, "one"))
    try:
        assert await asyncio.to_thread(entered.wait, 5)
        assert await asyncio.wait_for(vpn.acquire(record, second, "two"), 3)
    finally:
        release.set()
    assert await starting
    assert len(daemon.containers) == 2
    assert not vpn._starting[record["id"]]


def _as_peer():
    """Make what this node says of itself the status of another node, as a poll would read it, and forget its own."""
    status = json.loads(json.dumps(cluster.local_status()))
    node_id, _key = _other_node()
    cluster.NODES.setdefault(cluster.NODE_ID, {"id": cluster.NODE_ID, "name": "alpha"})["approved"] = True
    return node_id, dict(status, id=node_id, name="bravo")


def _answer(monkeypatch, node_id, status):
    """Have the node `node_id`, last heard of before it had any gateway, answer its next poll with `status`."""
    stale = {"id": node_id, "name": "bravo", "roles": ["runtime"], "sessions": []}
    cluster.PEERS[node_id] = {"seen": 1.0, "missed": 0, "status": stale, "error": ""}

    async def poll(asked, timeout):
        assert asked == node_id
        cluster.PEERS[asked]["status"] = status

    monkeypatch.setattr(cluster, "_poll_one", poll)


def _capped(cap=1):
    record = vpn.import_profiles("Nord", "provider.zip", _nord_zip(("one.example", "two.example")), username="u", password="p")[0]
    vpn.update_profile(record, {"max_tunnels": cap})
    return record, *record["endpoints"][:2]


@pytest.mark.parametrize("phase", ["starting", "launching"])
async def test_the_cap_counts_a_gateway_another_node_holds_for_a_launch(daemon, monkeypatch, phase):
    record, first, second = _capped()
    key = vpn.key_for(record["id"], first["id"])
    if phase == "starting":
        entered, release = threading.Event(), threading.Event()
        healthy = vpn._wait_healthy

        def slow(*args):
            entered.set()
            release.wait(5)
            return healthy(*args)

        monkeypatch.setattr(vpn, "_wait_healthy", slow)
        start = asyncio.create_task(vpn.acquire(record, first, "one"))
        assert await asyncio.to_thread(entered.wait, 5)
        node_id, status = _as_peer()
        release.set()
        await start
    else:
        await vpn.acquire(record, first, "one")
        node_id, status = _as_peer()
    vpn.launched(key)
    del daemon.containers[vpn._name(key)], daemon.networks[vpn._name(key)]
    _answer(monkeypatch, node_id, status)

    with pytest.raises(HTTPException) as refused:
        await vpn.acquire(record, second, "two")
    assert refused.value.status_code == 409 and "1 of its 1 connections" in refused.value.detail
    assert not daemon.containers and not vpn._starting[record["id"]]


async def test_a_capped_start_goes_on_without_the_store_or_a_peer_that_reports_gateways(daemon, monkeypatch):
    record, first, _second = _capped()
    node_id, _key = _other_node()
    _answer(monkeypatch, node_id, {"id": node_id, "name": "bravo", "roles": ["runtime"], "sessions": []})

    def away(_key):
        raise store.StoreUnavailable("away")

    monkeypatch.setattr(cluster, "_take_lease", away)
    assert await vpn.acquire(record, first, "one")


@pytest.mark.parametrize(("cap", "clustered"), [(0, True), (1, False)])
async def test_only_a_capped_start_in_a_cluster_asks_the_others(daemon, monkeypatch, cap, clustered):
    record, first, _second = _capped(cap)
    if clustered:
        _other_node()

    def unexpected(*_args, **_kwargs):
        raise AssertionError("asked")

    monkeypatch.setattr(cluster, "_take_lease", unexpected)
    monkeypatch.setattr(cluster, "refresh_peers", unexpected)
    assert await vpn.acquire(record, first, "one")
