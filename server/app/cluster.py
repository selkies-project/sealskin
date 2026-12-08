"""The cluster: this node's identity, the other nodes, and the calls between them.

Every node runs this same server. What a node does is its roles: a
`frontend` signs users in and proxies their sessions, a `runtime` runs
sessions. Nothing is a master; what the nodes share is the object store
(`store`), and what each knows of the others it asks them.

* **Identity.** A node is its name (`node_name`; by default its container's
  name in Docker, else the host name): its record,
  `cluster/nodes/<name>.yml`, publishes its current server key, the address
  of its peer listener, and the certificates that listener serves: one
  ECDSA, and an ML-DSA one beside it where the node's Caddy can load that
  key (`_ensure_pq_certificate`). A node started again with an empty configuration directory but the same name and
  storage takes its record over with a new key and is the same node. With a
  bucket, a node that can write it is a member as soon as it registers, since
  the bucket's keys admit to everything anyway; a node of a file store takes
  part once its record is approved, and the first node of an empty store
  approves itself. A node of a file store that registers under a new name
  while every other record carries its own address or key was renamed: it
  takes those records' place (`register_self`).
* **Peer calls.** A node calls another on its peer listener over TLS pinned to
  the certificates of the approved records, and signs each request with its
  server key (`sign_request`, `verify_request`) over the path as it goes on
  the wire, percent-encoded. A frontend may make a call
  act as a user (`act`), which is how a user's request reaches the node that
  holds the session or home directory it is about (`forward`).
* **Live state.** Sessions stay with the node that runs them. Every node asks
  every other for its sessions and load each `peer_poll_seconds` and keeps the
  answers (`PEERS`), which placement, limits, and the dashboard read. A count
  taken from them is only as fresh as the last poll, so a launch of a user
  with limits holds the user's launch lease (`lease`) from the check to the
  session's registration, and two frontends cannot admit one user twice.
* **Joining.** A node with a bucket registers itself and is in. A node with a
  join code asks a node of the cluster (`join`), proves the code without
  sending it, and from then on keeps the shared records on the node that
  holds them (`store.PeerStore`).
"""

from __future__ import annotations

import asyncio
import contextlib
import datetime
import hashlib
import hmac
import ipaddress
import json
import logging
import os
import re
import secrets
import shutil
import ssl
import subprocess
import time
from collections import Counter
from collections.abc import AsyncIterator, Collection
from typing import Any

import httpx
import jwt
import yaml
from cryptography import x509
from cryptography.exceptions import UnsupportedAlgorithm
from cryptography.hazmat.primitives import hashes, serialization
from cryptography.hazmat.primitives.asymmetric import ec, mldsa
from cryptography.x509.oid import NameOID
from fastapi import HTTPException, Request, Response

from . import audit, docker_utils, filecrypt, persistence, store, user_manager
from .fsutil import safe_join
from .settings import SECRET_SETTINGS, settings
from .state import state
from .version import __version__

logger = logging.getLogger(__name__)

#: Name every peer certificate is issued for, since nodes are dialed by address.
PEER_NAME = "sealskin-peer"
SCHEME = "SealSkin-Node"
TOKEN_SECONDS = 60
JOIN_CODE_SECONDS = 3600
#: Polls a node may miss before it counts as away.
MISSED_POLLS = 3
DEFAULT_POOL = "default"
#: How the kinds of GPU a session can ask for by `auto:<kind>` are named to people.
GPU_KINDS = {"nvidia": "NVIDIA", "dri3": "Intel/AMD"}
#: Seconds a lease outlives the node that took it and did not give it back.
LEASE_SECONDS = 120
_NODE_ID_CHARS = re.compile(r"[^a-z0-9_-]+")

NODE_ID = ""
#: Approved and pending node records keyed by node id.
NODES: dict[str, dict[str, Any]] = {}
#: Pool records keyed by name.
POOLS: dict[str, dict[str, Any]] = {}
#: The last answer of every other node: `{"seen": time, "missed": int, "status": dict}`.
PEERS: dict[str, dict[str, Any]] = {}
#: Home directory locations: user to home name to node id.
HOMES: dict[str, dict[str, str]] = {}
#: Called when the peer trust bundle changed and the proxy has to read it again.
reload_proxy: Any = None
#: Set to make the store watcher look at once.
store_wake = asyncio.Event()

_client: httpx.AsyncClient | None = None
_sync_client: httpx.Client | None = None
_trust_text = ""
#: The PEM of this node's ML-DSA peer certificate while its Caddy loads the key, else empty.
_pq_certificate = ""
_seen_tokens: dict[str, float] = {}
_lease_locks: dict[str, asyncio.Lock] = {}


def node_file(node_id: str) -> str:
    """Return the path of a node record, inside the cluster's records."""
    return safe_join(settings.cluster_path, "nodes", f"{node_id}.yml")


def pool_file(name: str) -> str:
    """Return the path of a pool record, inside the cluster's records."""
    return safe_join(settings.cluster_path, "pools", f"{name}.yml")


def join_file(code_id: str) -> str:
    """Return the path of a join code's record, inside the cluster's records."""
    return safe_join(settings.cluster_path, "join", f"{code_id}.yml")


def _state_file(name: str) -> str:
    """Return the path of one of this node's own state files."""
    return os.path.join(settings.node_state_path, name)


def roles() -> set[str]:
    """Return this node's roles."""
    return {role.strip().lower() for role in settings.node_roles.split(",") if role.strip()}


def node_name() -> str:
    """Return the name this node shows."""
    return settings.node_name or state.instance_name or os.uname()[1]


def node_id_for(name: str) -> str:
    """Return the id a node named `name` has: the name lowered, with anything but letters, digits, `_`, and `-` as `-`."""
    cleaned = _NODE_ID_CHARS.sub("-", name.strip().lower()).strip("-")[:63]
    return cleaned or "node"


def peer_address() -> str:
    """Return the `host:port` other nodes reach this node's peer listener on."""
    if settings.node_address:
        return settings.node_address
    host, _port = user_manager.external_address()
    return f"{host}:{settings.peer_port}"


def public_url() -> str:
    """Return the URL browsers reach this node's web app on."""
    if settings.public_url:
        return settings.public_url.rstrip("/")
    host, port = user_manager.external_address()
    port = port or state.discovered_session_port or settings.session_port
    return f"https://{host}" if port == 443 else f"https://{host}:{port}"


# --- Identity ------------------------------------------------------------------


def _self_signed(key: ec.EllipticCurvePrivateKey | mldsa.MLDSA65PrivateKey, algorithm: hashes.HashAlgorithm | None) -> str:
    """Return the PEM of a certificate `key` signs for itself, a ten-year trust anchor for `PEER_NAME`."""
    name = x509.Name([x509.NameAttribute(NameOID.COMMON_NAME, PEER_NAME)])
    now = datetime.datetime.now(datetime.UTC)
    cert = (
        x509.CertificateBuilder()
        .subject_name(name)
        .issuer_name(name)
        .public_key(key.public_key())
        .serial_number(x509.random_serial_number())
        .not_valid_before(now - datetime.timedelta(days=1))
        .not_valid_after(now + datetime.timedelta(days=3650))
        .add_extension(x509.SubjectAlternativeName([x509.DNSName(PEER_NAME)]), critical=False)
        .add_extension(x509.BasicConstraints(ca=True, path_length=0), critical=True)
        .sign(key, algorithm)
    )
    return cert.public_bytes(serialization.Encoding.PEM).decode()


def _write_pair(cert_path: str, key_path: str, key: ec.EllipticCurvePrivateKey | mldsa.MLDSA65PrivateKey, pem: str) -> None:
    """Write a certificate and its private key, which only this process may read."""
    os.makedirs(settings.node_state_path, exist_ok=True, mode=0o700)
    fd = os.open(key_path, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
    with os.fdopen(fd, "wb") as handle:
        handle.write(key.private_bytes(serialization.Encoding.PEM, serialization.PrivateFormat.PKCS8, serialization.NoEncryption()))
    with open(cert_path, "w", encoding="utf-8") as handle:
        handle.write(pem)


def _ensure_peer_certificate() -> str:
    """Return the PEM of this node's ECDSA peer certificate, issuing key and certificate once.

    New nodes take P-384 with SHA-384, the curve CNSA keeps where it drops P-256; a certificate issued
    earlier, on P-256, stays until its files are deleted and the node restarted.
    """
    cert_path, key_path, _trust = peer_certificate_paths()
    if os.path.exists(cert_path) and os.path.exists(key_path):
        with open(cert_path, encoding="utf-8") as handle:
            return handle.read()
    key = ec.generate_private_key(ec.SECP384R1())
    pem = _self_signed(key, hashes.SHA384())
    _write_pair(cert_path, key_path, key, pem)
    return pem


def _caddy_loads(cert_path: str, key_path: str) -> bool:
    """Whether the Caddy on PATH accepts a site served with this certificate and key.

    Caddy built with Go 1.26 or older cannot parse an ML-DSA key and refuses its whole
    configuration, so the key is tried on a configuration of its own before any real one names it.
    """
    caddy = shutil.which("caddy")
    if not caddy:
        return False
    probe = os.path.join(settings.node_state_path, "peer_pq_probe.Caddyfile")
    fd = os.open(probe, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
    with os.fdopen(fd, "w", encoding="utf-8") as handle:
        handle.write(f"{{\n\tadmin off\n\tauto_https off\n}}\nhttps://127.0.0.1 {{\n\ttls {cert_path} {key_path}\n\trespond ok\n}}\n")
    try:
        done = subprocess.run([caddy, "validate", "--config", probe, "--adapter", "caddyfile"], capture_output=True, timeout=30, check=False)
    except (OSError, subprocess.SubprocessError):
        return False
    return done.returncode == 0


def _ensure_pq_certificate() -> str:
    """Return the PEM of this node's ML-DSA peer certificate where its Caddy can serve it, else an empty string.

    The certificate is served beside the ECDSA one, first, so that a client whose TLS stack offers
    ML-DSA signatures takes it and every other client takes the ECDSA one: a node whose Caddy is
    older than the others' needs no coordination, and one upgraded later takes the certificate up
    on its next start. The key is issued once, whether or not Caddy loads it yet.
    """
    cert_path, key_path = pq_certificate_paths()
    if not (os.path.exists(cert_path) and os.path.exists(key_path)):
        try:
            key = mldsa.MLDSA65PrivateKey.generate()
        except UnsupportedAlgorithm:
            return ""
        _write_pair(cert_path, key_path, key, _self_signed(key, None))
    if not _caddy_loads(cert_path, key_path):
        return ""
    with open(cert_path, encoding="utf-8") as handle:
        return handle.read()


def peer_certificate_paths() -> tuple[str, str, str]:
    """Return the paths of the peer certificate, its key, and the trust bundle Caddy reads."""
    base = settings.node_state_path
    return (
        os.path.join(base, "peer_cert.pem"),
        os.path.join(base, "peer_key.pem"),
        os.path.join(base, "peer_trust.pem"),
    )


def pq_certificate_paths() -> tuple[str, str]:
    """Return the paths of the ML-DSA peer certificate and its key."""
    base = settings.node_state_path
    return os.path.join(base, "peer_pq_cert.pem"), os.path.join(base, "peer_pq_key.pem")


# Caddy's default groups, with P-384 for the ECDSA certificate. Where two certificates are listed, Go offers a
# TLS 1.2 client one only if the server's groups include its curve, and falls back to the first, the ML-DSA one,
# which TLS 1.2 cannot use.
PEER_GROUPS = ("x25519mlkem768", "x25519", "secp256r1", "secp384r1")


def pq_tls_line() -> str:
    """Return the Caddyfile block that serves the ML-DSA peer certificate, empty where the node has none to serve."""
    if not _pq_certificate:
        return ""
    cert_path, key_path = pq_certificate_paths()
    return f"tls {cert_path} {key_path} {{\n                curves {' '.join(PEER_GROUPS)}\n        }}"


def own_peer_certificates() -> str:
    """Return the PEM of every peer certificate this node serves, the ML-DSA one last."""
    cert_path, _key, _trust = peer_certificate_paths()
    with open(cert_path, encoding="utf-8") as handle:
        certificates = handle.read().strip()
    return f"{certificates}\n{_pq_certificate.strip()}\n" if _pq_certificate else certificates + "\n"


def init() -> None:
    """Take this node's id from its name, issue its peer certificates, and resume a cluster it joined."""
    global NODE_ID, _pq_certificate
    NODE_ID = node_id_for(settings.node_name or docker_utils.own_container_name() or os.uname()[1])
    global _trust_text
    _ensure_peer_certificate()
    _pq_certificate = _ensure_pq_certificate()
    own = own_peer_certificates()
    _cert, _key, trust_path = peer_certificate_paths()
    if os.path.exists(trust_path):
        # The proxy starts on the bundle of the last run, before the registry is read.
        with open(trust_path, encoding="utf-8") as handle:
            _trust_text = handle.read()
    if own.strip() not in _trust_text:
        _write_trust((_trust_text.strip() + "\n" + own).lstrip())
    joined = persistence.read_yaml(_state_file("join.yml"), {}) or {}
    if joined.get("store_node"):
        _use_store_node(joined["store_node"])


def self_record() -> dict[str, Any]:
    """Return what this node publishes about itself."""
    return {
        "id": NODE_ID,
        "name": node_name(),
        "public_key": state.server_public_key_pem,
        "peer_cert": own_peer_certificates(),
        "address": peer_address(),
        "public_url": public_url(),
        "session_domain": settings.session_domain,
        "roles": sorted(roles()),
        "version": __version__,
        "max_sessions": settings.node_max_sessions,
        "gpu_slots": settings.node_gpu_slots,
    }


def members_by_right() -> bool:
    """Whether a node that can write the store is a member by that alone, as with a bucket."""
    return store.describe()["kind"] == "s3"


def register_self() -> None:
    """Write this node's record, keeping what an administrator set on it.

    With a bucket the node is approved as it registers, and a suspension
    stays until an administrator lifts it. With a file store the first node
    approves itself and any other waits for approval, unless it joined with
    a code, which approved it already. A node of a file store whose name
    changed, as a recreated container's host name does, finds the records of
    its past names and takes their place: it keeps the pool, approval, and
    joining time an administrator saw on the newest and removes them.
    """
    path = node_file(NODE_ID)
    for _attempt in range(3):
        existing = persistence.read_yaml(path, None)
        record = dict(existing or {})
        record.update(self_record())
        if existing is None:
            others = [n for n in persistence.list_names(os.path.dirname(path)) if n != f"{NODE_ID}.yml"]
            former = [] if members_by_right() else _former_records(record, others)
            if former:
                record.update({k: former[0].get(k) for k in ("approved", "pool", "joined_at") if k in former[0]})
            record.setdefault("approved", members_by_right() or not others)
            record.setdefault("pool", settings.node_pool or DEFAULT_POOL)
            record.setdefault("joined_at", time.time())
            for past in former:
                persistence.remove(node_file(past["id"]))
        elif existing.get("public_key") != record["public_key"]:
            logger.warning(
                "Taking over the record of node '%s' with a new key; a node still running under that name is replaced.",
                NODE_ID,
            )
        if record == existing:
            return
        try:
            persistence.write_yaml_sync(path, record)
            return
        except store.Conflict:
            continue
    logger.error("Could not write this node's record: another node keeps changing it.")


def _former_records(own: dict[str, Any], names: list[str]) -> list[dict[str, Any]]:
    """Return the records `names` hold when every one is this node's under an earlier name, newest first, else none.

    A record is this node's when it carries the node's peer address or
    server key; one of another node makes the whole set another's, since a
    name this node held could as well be a node that is away.
    """
    found: list[dict[str, Any]] = []
    directory = os.path.join(settings.cluster_path, "nodes")
    for name in names:
        past = persistence.read_yaml(os.path.join(directory, name), None)
        if not isinstance(past, dict) or past.get("id") != name.removesuffix(".yml"):
            return []
        if past.get("address") != own["address"] and past.get("public_key") != own["public_key"]:
            return []
        found.append(past)
    if found:
        logger.info(
            "Node %s was known as %s before; taking that record over. SEALSKIN_NODE_NAME pins the name.",
            NODE_ID,
            ", ".join(sorted(str(p.get("name") or p["id"]) for p in found)),
        )
    return sorted(found, key=lambda p: float(p.get("joined_at") or 0), reverse=True)


def is_approved(node_id: str | None = None) -> bool:
    """Whether a node, this one by default, is an approved member of the cluster."""
    return bool(NODES.get(node_id or NODE_ID, {}).get("approved"))


def is_clustered() -> bool:
    """Whether the cluster has an approved node besides this one."""
    return any(n.get("approved") for node_id, n in NODES.items() if node_id != NODE_ID)


# --- Registry ------------------------------------------------------------------


def _write_trust(text: str) -> bool:
    """Write the peer trust bundle when it changed and drop the clients built on the old one."""
    global _trust_text, _client, _sync_client
    if text == _trust_text:
        return False
    _trust_text = text
    _cert, _key, trust_path = peer_certificate_paths()
    os.makedirs(os.path.dirname(trust_path), exist_ok=True, mode=0o700)
    temp = trust_path + ".tmp"
    with open(temp, "w", encoding="utf-8") as handle:
        handle.write(text)
    os.replace(temp, trust_path)
    _client = None
    _sync_client = None
    return True


def load_registry() -> bool:
    """Read the node, pool, and home records and rebuild the peer trust bundle.

    Returns:
        `True` when the trust bundle changed, so the proxy has to reload it.
    """
    nodes: dict[str, dict[str, Any]] = {}
    directory = os.path.join(settings.cluster_path, "nodes")
    for name in persistence.list_names(directory):
        try:
            record = persistence.read_yaml(os.path.join(directory, name), None)
        except Exception as exc:  # noqa: BLE001
            logger.error("Could not read node record %s: %s", name, exc)
            continue
        if isinstance(record, dict) and record.get("id") and f"{record['id']}.yml" == name:
            nodes[record["id"]] = record
    pools: dict[str, dict[str, Any]] = {}
    directory = os.path.join(settings.cluster_path, "pools")
    for name in persistence.list_names(directory):
        try:
            record = persistence.read_yaml(os.path.join(directory, name), None)
        except Exception as exc:  # noqa: BLE001
            logger.error("Could not read pool record %s: %s", name, exc)
            continue
        if isinstance(record, dict):
            pools[name.removesuffix(".yml")] = record
    homes: dict[str, dict[str, str]] = {}
    directory = os.path.join(settings.cluster_path, "homes")
    for name in persistence.list_names(directory):
        try:
            record = persistence.read_yaml(os.path.join(directory, name), None)
        except Exception:  # noqa: BLE001
            continue
        if isinstance(record, dict):
            homes[name.removesuffix(".yml")] = {str(k): str(v) for k, v in record.items()}
    NODES.clear()
    NODES.update(nodes)
    POOLS.clear()
    POOLS.update(pools)
    HOMES.clear()
    HOMES.update(homes)
    for node_id in list(PEERS):
        if node_id not in NODES:
            del PEERS[node_id]
    overrides = persistence.read_yaml(os.path.join(settings.cluster_path, "settings.yml"), {}) or {}
    settings.apply_overrides(_unsealed_settings(overrides if isinstance(overrides, dict) else {}))
    own = self_record()["peer_cert"]
    certificates = [own] + [
        n["peer_cert"] for node_id, n in sorted(NODES.items()) if node_id != NODE_ID and n.get("approved") and n.get("peer_cert")
    ]
    joined = persistence.read_yaml(_state_file("join.yml"), {}) or {}
    if joined.get("store_node", {}).get("peer_cert"):
        certificates.append(joined["store_node"]["peer_cert"])
    return _write_trust("\n".join(dict.fromkeys(c.strip() for c in certificates)) + "\n")


def seal_setting(value: str) -> dict[str, Any] | str:
    """Return a secret setting as it is written to `cluster/settings.yml`: sealed under the cluster key when there is one."""
    return filecrypt.wrap(value.encode("utf-8")) if filecrypt.enabled() else value


def _unsealed_settings(written: dict[str, Any]) -> dict[str, Any]:
    """Return the written settings with the secrets `seal_setting` sealed opened; one this node cannot open is left out."""
    opened = dict(written)
    for name in SECRET_SETTINGS:
        value = opened.get(name)
        if not isinstance(value, dict):
            continue
        try:
            opened[name] = filecrypt.unwrap(value, f"The cluster setting '{name}'").decode("utf-8")
        except filecrypt.Unreadable as exc:
            logger.error("%s This node runs on its own value.", exc)
            del opened[name]
    return opened


def apply_registry() -> None:
    """Read the cluster's records, put this node's own back if it is gone or another's, and reload the proxy when the peer trust changed."""
    changed = load_registry()
    own = NODES.get(NODE_ID)
    if own is not None and own.get("public_key") != state.server_public_key_pem:
        logger.error("Another node registered under the name '%s'. Give every node its own SEALSKIN_NODE_NAME.", NODE_ID)
    if own is None or own.get("public_key") != state.server_public_key_pem:
        register_self()
        changed = load_registry() or changed
    if changed and reload_proxy:
        reload_proxy()


def pool_of(node_id: str) -> str:
    """Return the pool a node is in."""
    return NODES.get(node_id, {}).get("pool") or DEFAULT_POOL


def pool_record(name: str) -> dict[str, Any]:
    """Return a pool's record, the defaults for a pool that has none."""
    return {"restricted": False, "cost": 1.0, "users": [], "groups": [], "domain": "", **POOLS.get(name, {})}


def may_use_pool(user: dict[str, Any], pool: str) -> bool:
    """Whether a user's sessions may run in `pool`.

    A pool a user's groups deny is closed to the user. A restricted pool is
    open only to administrators and to the users and groups it or the user's
    settings name.
    """
    effective = user.get("effective_settings") or {}
    if pool in (effective.get("pools_denied") or []):
        return False
    record = pool_record(pool)
    if not record.get("restricted") or user.get("is_admin"):
        return True
    return (
        pool in (effective.get("pools") or [])
        or user.get("username") in (record.get("users") or [])
        or bool(set(effective.get("groups") or []) & set(record.get("groups") or []))
    )


# --- Peer calls ----------------------------------------------------------------


def _ssl_context() -> ssl.SSLContext:
    """Return a context that trusts exactly the peer certificates of the approved nodes."""
    context = ssl.SSLContext(ssl.PROTOCOL_TLS_CLIENT)
    context.verify_flags |= ssl.VERIFY_X509_PARTIAL_CHAIN
    context.load_verify_locations(cadata=_trust_text)
    return context


def wire_path(path: str) -> str:
    """Return a path and query as the peer client sends them, percent-encoded, which is what a signature binds."""
    return httpx.URL(f"https://{PEER_NAME}{path}").raw_path.decode("ascii")


def raw_path(request: Request) -> str:
    """Return the path and query of a request as they came in, before the server decoded them."""
    raw = request.scope.get("raw_path")
    path = raw.decode("ascii", "replace") if raw else wire_path(request.url.path)
    query = request.scope.get("query_string") or b""
    return path + ("?" + query.decode("ascii", "replace") if query else "")


def sign_request(
    target: str, method: str, path: str, body: bytes | None, act: dict[str, Any] | None = None
) -> str:
    """Return the `Authorization` value of a peer request.

    Args:
        target: Id of the node called.
        method: HTTP method.
        path: Path and query, as sent or as the server decoded them.
        body: Request body, or `None` for a streamed one, which is not bound.
        act: The user the call acts as: `username`, `provider_groups`,
            `is_admin`, and `via`.
    """
    now = int(time.time())
    claims: dict[str, Any] = {
        "iss": NODE_ID,
        "aud": target,
        "iat": now,
        "exp": now + TOKEN_SECONDS,
        "jti": secrets.token_urlsafe(12),
        "m": method.upper(),
        "p": wire_path(path),
        "b": hashlib.sha256(body).hexdigest() if body is not None else "-",
    }
    if act:
        claims["act"] = act
    return f"{SCHEME} {jwt.encode(claims, state.server_private_key, algorithm='RS256')}"


def _verify(token: str, public_key: str, method: str, path: str, body: bytes | None) -> dict[str, Any]:
    """Check a peer token against the request it came with and return its claims."""
    try:
        claims = jwt.decode(
            token,
            public_key,
            algorithms=["RS256"],
            audience=NODE_ID,
            options={"require": ["exp", "iat", "iss", "aud", "jti"]},
            leeway=30,
        )
    except jwt.InvalidAudienceError as exc:
        raise HTTPException(
            status_code=421,
            detail=f"This request was signed for another node; this is node {NODE_ID} ('{node_name()}').",
        ) from exc
    except jwt.PyJWTError as exc:
        raise HTTPException(status_code=401, detail=f"The peer signature does not verify: {exc}") from exc
    if claims.get("m") != method.upper() or claims.get("p") != path:
        raise HTTPException(status_code=401, detail="The peer signature is for another request.")
    if claims.get("b") != "-" and (body is None or claims.get("b") != hashlib.sha256(body).hexdigest()):
        raise HTTPException(status_code=401, detail="The peer signature is for another body.")
    now = time.time()
    for jti in [j for j, until in _seen_tokens.items() if until < now]:
        del _seen_tokens[jti]
    if claims["jti"] in _seen_tokens:
        raise HTTPException(status_code=401, detail="The peer request was sent before.")
    _seen_tokens[claims["jti"]] = now + TOKEN_SECONDS + 60
    return claims


def on_peer_listener(request: Request) -> bool:
    """Whether a request arrived on the peer listener, as the proxy marks it."""
    return (
        request.headers.get("x-sealskin-listener") == "peer"
        and bool(state.proxy_secret)
        and hmac.compare_digest(request.headers.get("x-sealskin-secret", ""), state.proxy_secret)
    )


def companion_lane(request: Request) -> bool:
    """Whether a request came in under `/companion/`, the companion apps' lane, as the proxy marks it."""
    return request.headers.get("x-sealskin-lane") == "companion" and via_proxy(request)


def via_proxy(request: Request) -> bool:
    """Whether a request came through this node's own proxy, so over TLS."""
    return bool(state.proxy_secret) and hmac.compare_digest(
        request.headers.get("x-sealskin-secret", ""), state.proxy_secret
    )


def session_address(address: str) -> bool:
    """Whether `address` is that of a session this node runs.

    Sessions sit on the node's own network, which `trusted_proxies` may name
    whole, as on Kubernetes where the ingress controller's address is any of
    the pod network's. Nothing a session says about a request is believed.
    """
    if not address:
        return False
    for session in state.sessions.values():
        if session.get("ip") == address:
            return True
        # A room keeps the containers of the applications it showed before.
        if any(entry.get("ip") == address for entry in (session.get("container_registry") or {}).values()):
            return True
    return False


def client_address(request: Request) -> str:
    """Return the address a request came from, past this node's proxy and the reverse proxies it trusts."""
    if not via_proxy(request):
        return request.client.host if request.client else ""
    remote = request.headers.get("x-sealskin-remote", "")
    return remote if session_address(remote) else request.headers.get("x-sealskin-client", "")


async def verify_request(request: Request, body: bytes | None = None, approved: bool = True) -> dict[str, Any]:
    """Authenticate a peer request and return `{"node": record, "claims": claims}`.

    Args:
        request: The request, which must have arrived on the peer listener.
        body: Its body when the caller read it already; read here otherwise,
            unless the signature leaves the body unbound.
        approved: Refuse a node whose record is not approved.

    Raises:
        HTTPException: 401 when the signature does not verify, 403 for a node
            that is unknown or not approved.
    """
    header = request.headers.get("authorization", "")
    if not on_peer_listener(request) or not header.startswith(SCHEME + " "):
        raise HTTPException(status_code=401, detail="Not a peer request.")
    token = header.split(" ", 1)[1]
    try:
        unverified = jwt.decode(token, options={"verify_signature": False})
    except jwt.PyJWTError as exc:
        raise HTTPException(status_code=401, detail="Malformed peer token.") from exc
    node = NODES.get(str(unverified.get("iss")))
    if not node or (approved and not node.get("approved")):
        raise HTTPException(status_code=403, detail="This node is not an approved member of the cluster.")
    if body is None and unverified.get("b") != "-":
        body = await request.body()
    return {"node": node, "claims": _verify(token, node["public_key"], request.method, raw_path(request), body)}


def _address_of(node_id: str) -> str:
    """Return the peer address of a node, also of the store node before the registry is read."""
    node = NODES.get(node_id)
    if node:
        return node["address"]
    joined = persistence.read_yaml(_state_file("join.yml"), {}) or {}
    if joined.get("store_node", {}).get("id") == node_id:
        return joined["store_node"]["address"]
    raise HTTPException(status_code=502, detail=f"Node {node_id} is not known.")


def _prepare(
    node_id: str, method: str, path: str, body: bytes | None, act: dict[str, Any] | None, headers: dict[str, str] | None
) -> tuple[str, dict[str, str]]:
    """Return the URL and headers of a peer call."""
    sent = {k: v for k, v in (headers or {}).items() if v is not None}
    sent["authorization"] = sign_request(node_id, method, path, body, act)
    return f"https://{_address_of(node_id)}{path}", sent


async def call(
    node_id: str,
    method: str,
    path: str,
    *,
    json_body: Any = None,
    content: bytes | None = None,
    stream: Any = None,
    act: dict[str, Any] | None = None,
    headers: dict[str, str] | None = None,
    timeout: float = 30.0,
) -> httpx.Response:
    """Call another node on its peer listener.

    Args:
        node_id: The node to call.
        method: HTTP method.
        path: Path and query.
        json_body: Body sent as JSON.
        content: Raw body.
        stream: Async byte iterator sent as the body, unbound by the signature.
        act: The user the call acts as (see `sign_request`).
        headers: Extra request headers.
        timeout: Seconds to wait for the answer.

    Raises:
        httpx.HTTPError: When the node does not answer.
    """
    global _client
    if _client is None:
        _client = httpx.AsyncClient(verify=_ssl_context())
    sent_headers = dict(headers or {})
    if json_body is not None:
        content = json.dumps(json_body).encode()
        sent_headers["content-type"] = "application/json"
    body = None if stream is not None else content or b""
    url, sent_headers = _prepare(node_id, method, path, body, act, sent_headers)
    return await _client.request(
        method,
        url,
        content=stream if stream is not None else body,
        headers=sent_headers,
        timeout=timeout,
        extensions={"sni_hostname": PEER_NAME},
    )


def call_sync(
    node_id: str, method: str, path: str, headers: dict[str, str] | None = None, content: bytes = b""
) -> httpx.Response:
    """Call another node from blocking code, as the peer store does."""
    global _sync_client
    if _sync_client is None:
        _sync_client = httpx.Client(verify=_ssl_context(), timeout=httpx.Timeout(15, connect=4))
    url, sent_headers = _prepare(node_id, method, path, content, None, headers)
    return _sync_client.request(
        method, url, content=content, headers=sent_headers, extensions={"sni_hostname": PEER_NAME}
    )


def acting(user: dict[str, Any]) -> dict[str, Any]:
    """Return the `act` claim for a user record `security.verify_token` returned."""
    return {
        "username": user["username"],
        "provider_groups": list(user.get("provider_groups") or []),
        "is_admin": bool(user.get("is_admin")),
        "via": user.get("via") or "",
    }


async def forward(request: Request, node_id: str, user: dict[str, Any], body: bytes | None = None) -> Response:
    """Send a user's request to the node it concerns and return that node's answer.

    Raises:
        HTTPException: 503 when the node does not answer.
    """
    if body is None:
        body = await request.body()
    headers = {"content-type": request.headers.get("content-type")} if body else {}
    try:
        answer = await call(node_id, request.method, raw_path(request), content=body, act=acting(user), headers=headers, timeout=900)
    except httpx.HTTPError as exc:
        name = NODES.get(node_id, {}).get("name", node_id)
        raise HTTPException(status_code=503, detail=f"Node '{name}' did not answer.") from exc
    kept = {k: v for k, v in answer.headers.items() if k.lower() in ("content-type", "content-disposition")}
    return Response(content=answer.content, status_code=answer.status_code, headers=kept)


class Forwarded(Exception):
    """Carries the answer of the node a request was forwarded to out of a dependency."""

    def __init__(self, response: Response) -> None:
        """Keep the answer."""
        super().__init__("forwarded")
        self.response = response


# --- Live state ----------------------------------------------------------------


def local_status() -> dict[str, Any]:
    """Return what this node tells the others about itself: its load, its sessions, and the VPN gateways it holds for launches, without their secrets."""
    from . import vpn

    sessions = [
        {
            "session_id": session_id,
            "username": data.get("username"),
            "app_id": data.get("provider_app_id"),
            "app_name": data.get("app_name"),
            "created_at": data.get("created_at"),
            "gpu": bool(data.get("gpu_config")),
            "gpu_device": (data.get("gpu_config") or {}).get("device"),
            "gpu_exclusive": bool(data.get("gpu_exclusive")),
            "is_collaboration": bool(data.get("is_collaboration")),
            "lab": bool(data.get("lab")),
            "vpn": {"profile": data["vpn"].get("profile"), "endpoint": data["vpn"].get("endpoint")} if data.get("vpn") else None,
        }
        for session_id, data in state.sessions.items()
    ]
    return {
        "id": NODE_ID,
        "name": node_name(),
        "version": __version__,
        "roles": sorted(roles()),
        "cpus": os.cpu_count() or 1,
        "load": os.getloadavg()[0] if hasattr(os, "getloadavg") else 0.0,
        "gpus": [
            {"device": g.get("device"), "name": g.get("name") or g.get("model"), "driver": g.get("driver"), "type": g.get("type")}
            for g in state.available_gpus
        ],
        "max_sessions": settings.node_max_sessions,
        "gpu_slots": settings.node_gpu_slots,
        "store_reachable": store.is_reachable(),
        "sessions": sessions,
        "vpn": vpn.held(),
        "time": time.time(),
    }


def status_of(node_id: str) -> dict[str, Any] | None:
    """Return the last known status of a node, this one's own being current."""
    if node_id == NODE_ID:
        return local_status()
    peer = PEERS.get(node_id)
    return peer["status"] if peer else None


def is_alive(node_id: str) -> bool:
    """Whether a node answered its recent polls."""
    if node_id == NODE_ID:
        return True
    peer = PEERS.get(node_id)
    return bool(peer and peer["missed"] < MISSED_POLLS)


def members(role: str | None = None, alive: bool = True) -> list[str]:
    """Return the ids of the approved nodes, optionally those with a role and those answering."""
    found = []
    for node_id, record in NODES.items():
        if not record.get("approved"):
            continue
        status = status_of(node_id)
        held = set(status["roles"]) if status else set(record.get("roles") or [])
        if role and role not in held:
            continue
        if alive and not is_alive(node_id):
            continue
        found.append(node_id)
    return found


async def _poll_one(node_id: str, timeout: float) -> None:
    """Ask one node for its status and note whether it answered."""
    entry = PEERS.setdefault(node_id, {"seen": 0.0, "missed": MISSED_POLLS, "status": None, "error": ""})
    name = NODES.get(node_id, {}).get("name", node_id)
    try:
        answer = await call(node_id, "GET", "/peer/status", timeout=timeout)
        if answer.status_code != 200:
            try:
                reason = str(answer.json().get("detail"))
            except ValueError:
                reason = answer.text[:200]
            raise ValueError(f"{NODES[node_id]['address']} answered {answer.status_code}: {reason}")
        if entry.get("error"):
            logger.info("Node '%s' is answering again.", name)
        entry.update(seen=time.time(), missed=0, status=answer.json(), error="")
    except (httpx.HTTPError, ValueError, HTTPException, KeyError) as exc:
        reason = str(exc) or type(exc).__name__
        # Said once per reason, so a node that is away does not fill the log.
        if reason != entry.get("error"):
            logger.warning("Node '%s' is not answering: %s", name, reason)
        entry["error"] = reason
        entry["missed"] = min(entry["missed"] + 1, MISSED_POLLS)


async def refresh_peers(timeout: float = 5.0, alive: bool = False) -> None:
    """Ask every other approved node, or only those answering, for its status at once."""
    if not is_approved():
        return
    others = [n for n, record in NODES.items() if n != NODE_ID and record.get("approved") and (is_alive(n) or not alive)]
    if others:
        await asyncio.gather(*(_poll_one(node_id, timeout) for node_id in others))


async def announce(keys: list[str] | None = None) -> None:
    """Tell the other nodes the shared records changed, so they look now instead of at their next poll."""
    store_wake.set()

    async def tell(node_id: str) -> None:
        try:
            await call(node_id, "POST", "/peer/notify", json_body={"keys": keys or []}, timeout=5)
        except (httpx.HTTPError, HTTPException):
            pass

    others = [n for n in members() if n != NODE_ID]
    if others:
        await asyncio.gather(*(tell(node_id) for node_id in others))


def node_of_session(session_id: str) -> str | None:
    """Return the id of the node that runs a session, as last known."""
    if session_id in state.sessions:
        return NODE_ID
    for node_id, peer in PEERS.items():
        status = peer.get("status") or {}
        if any(s["session_id"] == session_id for s in status.get("sessions") or []):
            return node_id
    return None


async def find_session(session_id: str) -> str | None:
    """Return the node that runs a session, asking the others once when it is not known."""
    found = node_of_session(session_id)
    if found is None and is_clustered():
        await refresh_peers(timeout=3)
        found = node_of_session(session_id)
    return found


def sessions_of(username: str) -> list[dict[str, Any]]:
    """Return the sessions of a user across the cluster, each with its `node`; an App Laboratory session is not one."""
    found = []
    for node_id in members(alive=False):
        status = status_of(node_id) or {}
        found.extend(
            dict(s, node=node_id)
            for s in status.get("sessions") or []
            if s.get("username") == username and not s.get("lab")
        )
    return found


# --- Home directories ----------------------------------------------------------


def node_of_home(username: str, home_name: str) -> str | None:
    """Return the node that holds a user's home directory, when a record names one."""
    return HOMES.get(username, {}).get(home_name)


def homes_file(username: str) -> str:
    """Return the file recording where a user's home directories are, inside the cluster's records."""
    return safe_join(settings.cluster_path, "homes", f"{username}.yml")


def record_home(username: str, home_name: str, node_id: str | None) -> None:
    """Record where a home directory is, or forget it with `node_id` `None`."""
    path = homes_file(username)
    for _attempt in range(3):
        current = persistence.read_yaml(path, {}) or {}
        updated = {k: v for k, v in current.items() if k != home_name}
        if node_id:
            updated[home_name] = node_id
        if updated == current:
            break
        try:
            if updated:
                persistence.write_yaml_sync(path, updated)
            else:
                # As the record was read: another node's home written since is not removed with it.
                persistence.remove_as_read(path)
            break
        except store.Conflict:
            continue
    HOMES[username] = {str(k): str(v) for k, v in (persistence.read_yaml(path, {}) or {}).items()}


async def forget_user(username: str) -> None:
    """Remove a deleted user's home directory records, and the storage other nodes hold for the name.

    Left behind, a record offers the next user of that name a home directory
    that is gone, and another node's storage would be theirs.
    """
    elsewhere = {node_id for node_id in HOMES.get(username, {}).values() if node_id != NODE_ID}
    for node_id in sorted(elsewhere):
        name = NODES.get(node_id, {}).get("name", node_id)
        try:
            answer = await call(node_id, "DELETE", f"/peer/users/{username}", timeout=120)
            if answer.status_code >= 300:
                logger.warning("Node '%s' kept the storage of deleted user '%s': %s", name, username, answer.status_code)
        except httpx.HTTPError as exc:
            logger.warning("Node '%s' did not answer to delete the storage of '%s': %s", name, username, exc)
    try:
        persistence.remove(homes_file(username))
    except (OSError, store.StoreUnavailable) as exc:
        logger.warning("Could not remove the home directory records of '%s': %s", username, exc)
    HOMES.pop(username, None)


def adopt_local_homes() -> None:
    """Record the home directories on this node that no record places yet, or that a record places on a node that is gone.

    A home here recorded on a node the registry no longer knows is this
    node's again: the node was renamed, which changed its id, or its record
    was removed while the storage stayed.
    """
    if "runtime" not in roles() or not is_approved():
        return
    try:
        users = sorted(os.listdir(settings.storage_path))
    except OSError:
        return
    for username in users:
        if not user_manager.get_user(username):
            continue
        for home in user_manager.get_home_dirs(username):
            if home.startswith("_"):
                continue
            holder = node_of_home(username, home)
            if holder and (holder == NODE_ID or holder in NODES):
                continue
            if holder:
                logger.info("Taking over %s's home '%s', recorded on node %s, which is gone.", username, home, holder)
            record_home(username, home, NODE_ID)


# --- Placement -----------------------------------------------------------------


def _gpu_room(status: dict[str, Any], exclusive: bool, kinds: Collection[str] | None = None) -> bool:
    """Whether a node can take one more GPU session on a GPU of one of `kinds`, any when `None`.

    A GPU has room when no session holds it alone and, for an `exclusive`
    session, when no session uses it at all, as `launch.validate_gpu` decides
    on the node itself. A status that leaves out the kind of its GPUs or the
    devices of its sessions, as a node of an earlier version sends, has its
    GPUs taken as of any kind and its GPU sessions counted against all of them.
    """
    gpus = [g for g in status.get("gpus") or [] if kinds is None or g.get("type") in kinds or not g.get("type")]
    if not gpus:
        return False
    running = [s for s in status.get("sessions") or [] if s.get("gpu")]
    slots = status.get("gpu_slots") or 0
    if slots and len(running) >= slots:
        return False
    if any(not s.get("gpu_device") for s in running):
        held_alone = sum(1 for s in running if s.get("gpu_exclusive"))
        return len(running) < len(gpus) if exclusive else held_alone < len(gpus)
    using = Counter(s["gpu_device"] for s in running)
    alone = {s["gpu_device"] for s in running if s.get("gpu_exclusive")}
    return any(g.get("device") not in alone and not (exclusive and using[g.get("device")]) for g in gpus)


def choose_node(
    user: dict[str, Any],
    wants_gpu: bool = False,
    home_name: str | None = None,
    pool: str | None = None,
    node: str | None = None,
    gpu_kinds: Collection[str] | None = None,
) -> str:
    """Pick the node a new session of `user` starts on.

    A named home directory fixes the node that holds it, and a node or pool
    named against it is refused. Otherwise the
    candidates are the answering runtime nodes in pools the user may use,
    with room for the session, and the one with the lowest load per CPU wins,
    this node on a tie.

    Args:
        user: The user record `security.verify_token` returned.
        wants_gpu: The session asks for a GPU.
        gpu_kinds: The kinds of GPU (`nvidia`, `dri3`) the session can use,
            any when `None`; only nodes with room on one of them qualify.
        home_name: Home directory the session mounts, if a persistent one.
        pool: Only consider nodes of this pool.
        node: Only consider this node.

    Raises:
        HTTPException: 503 when the home's node is away or no node has room,
            403 when the pool is closed to the user, 409 when the named node
            or pool is not the home's.
    """
    held_by = node_of_home(user["username"], home_name) if home_name else None
    if held_by and held_by in NODES:
        name = NODES[held_by].get("name", held_by)
        if not is_alive(held_by):
            raise HTTPException(status_code=503, detail=f"Home directory '{home_name}' is on node '{name}', which is not answering.")
        # A choice the home contradicts is refused.
        if (node and node != held_by) or (pool and pool_of(held_by) != pool):
            raise HTTPException(
                status_code=409,
                detail=f"Home directory '{home_name}' is on node '{name}', so a session with it starts there. Pick that node, move the directory, or use another.",
            )
        return held_by
    if pool and not may_use_pool(user, pool):
        raise HTTPException(status_code=403, detail=f"Pool '{pool}' is not open to this account.")
    exclusive = not (user.get("effective_settings") or {}).get("gpu_share", True)
    candidates: list[tuple[float, int, str]] = []
    short_of_gpu = False
    for node_id in members(role="runtime"):
        if (node and node != node_id) or (pool and pool_of(node_id) != pool):
            continue
        if not may_use_pool(user, pool_of(node_id)):
            continue
        status = status_of(node_id) or {}
        running = status.get("sessions") or []
        if status.get("max_sessions") and len(running) >= status["max_sessions"]:
            continue
        if wants_gpu and not _gpu_room(status, exclusive, gpu_kinds):
            short_of_gpu = True
            continue
        candidates.append((len(running) / max(status.get("cpus") or 1, 1), 0 if node_id == NODE_ID else 1, node_id))
    if not candidates:
        if short_of_gpu:
            named = " or ".join(GPU_KINDS.get(kind, kind) for kind in sorted(gpu_kinds or ()))
            raise HTTPException(status_code=503, detail=f"No node open to this account has a free {named + ' ' if named else ''}GPU.")
        raise HTTPException(status_code=503, detail="No node open to this account has room for the session.")
    return min(candidates)[2]


# --- Leases --------------------------------------------------------------------


def _lease_key(kind: str, name: str) -> str:
    """Return the object a lease is held in."""
    return f"cluster/leases/{kind}/{name}.yml"


def _renew_lease(key: str, tag: str) -> str:
    """Write the lease `key` this node holds as version `tag` with a new expiry, and return the new tag.

    Raises:
        store.Conflict: When another node took it over.
    """
    body = persistence.dump_yaml({"node": NODE_ID, "expires": time.time() + LEASE_SECONDS}).encode()
    return store.put(key, body, if_match=tag)


def _take_lease(key: str) -> str:
    """Write the lease `key` for this node and return its entity tag, taking over one that expired.

    Raises:
        store.Conflict: While another node holds it.
    """
    body = persistence.dump_yaml({"node": NODE_ID, "expires": time.time() + LEASE_SECONDS}).encode()
    try:
        return store.put(key, body, if_absent=True)
    except store.Conflict:
        found = store.get(key)
        if found is None:
            raise
        try:
            held = yaml.safe_load(found[0]) or {}
        except yaml.YAMLError:
            held = {}
        if float(held.get("expires") or 0) > time.time():
            raise
        return store.put(key, body, if_match=found[1])


@contextlib.asynccontextmanager
async def lease(kind: str, name: str, wait: float = 15.0) -> AsyncIterator[None]:
    """Hold the cluster-wide lease `kind`/`name` for the block.

    On one node the lease is a lock in memory. In a cluster it is also an
    object in the store, written only when absent, that the other nodes wait
    on; one a node took and never gave back is taken over after
    `LEASE_SECONDS`. While the block runs the node renews the lease every
    third of that, so a block that runs longer is not taken for abandoned.

    Args:
        kind: What the lease is for, as `launch`.
        name: Which one, as the user's name.
        wait: Seconds to wait for the lease before giving up.

    Raises:
        HTTPException: 409 when the lease is held for longer than `wait`.
    """
    key = _lease_key(kind, name)
    lock = _lease_locks.setdefault(key, asyncio.Lock())
    async with lock:
        if not is_clustered():
            yield
            return
        deadline = time.monotonic() + wait
        while True:
            try:
                tag = await asyncio.to_thread(_take_lease, key)
                break
            except store.Conflict as exc:
                if time.monotonic() >= deadline:
                    raise HTTPException(
                        status_code=409, detail="Another of your launches is in progress on another node. Try again in a moment."
                    ) from exc
                await asyncio.sleep(0.5)
        held = {"tag": tag}
        done = asyncio.Event()

        async def renew() -> None:
            while True:
                try:
                    await asyncio.wait_for(done.wait(), LEASE_SECONDS / 3)
                    return
                except TimeoutError:
                    pass
                try:
                    held["tag"] = await asyncio.to_thread(_renew_lease, key, held["tag"])
                except store.Conflict:
                    logger.warning("The lease %s was taken over by another node.", key)
                    return
                except (store.StoreUnavailable, OSError) as exc:
                    logger.warning("Could not renew the lease %s: %s", key, exc)

        renewing = asyncio.create_task(renew())
        try:
            yield
        finally:
            done.set()
            await renewing
            tag = held["tag"]
            # Given back by writing it expired, on the condition that it is still the one taken:
            # a conditional write is atomic on every store, where a store's conditional delete
            # may be a look and then a delete, which could remove a lease another node took
            # over in between.
            released = persistence.dump_yaml({"node": NODE_ID, "expires": 0}).encode()
            try:
                await asyncio.to_thread(store.put, key, released, tag)
            except (store.Conflict, store.StoreUnavailable, OSError) as exc:
                logger.warning("Could not give back the lease %s: %s", key, exc)


# --- Joining -------------------------------------------------------------------


def _join_key(secret: str) -> bytes:
    """Return the key both sides of a join derive from the secret half of a join code."""
    return hashlib.sha256(f"sealskin-join {secret}".encode()).digest()


def _proof(key: bytes, record: dict[str, Any]) -> str:
    """Return the proof that the holder of `key` vouches for `record`."""
    return hmac.new(key, json.dumps(record, sort_keys=True).encode(), hashlib.sha256).hexdigest()


def create_join_code(pool: str = DEFAULT_POOL) -> dict[str, Any]:
    """Issue a join code for one node, good for `JOIN_CODE_SECONDS`.

    Returns:
        `{"code": str, "expires": float, "join_url": str}`.
    """
    code_id, secret = secrets.token_hex(6), secrets.token_urlsafe(24)
    expires = time.time() + JOIN_CODE_SECONDS
    persistence.write_yaml_sync(
        join_file(code_id),
        {"key": _join_key(secret).hex(), "expires": expires, "pool": pool or DEFAULT_POOL},
    )
    return {"code": f"{code_id}.{secret}", "expires": expires, "join_url": peer_address()}


def accept_join(code_id: str, record: dict[str, Any], proof: str) -> dict[str, Any]:
    """Admit the node a join request describes, once per code.

    Returns:
        The record of the node that keeps the shared store and the proof the
        joining node checks it with.

    Raises:
        HTTPException: 403 for an unknown, spent, or expired code or a proof
            that does not verify.
    """
    refused = HTTPException(status_code=403, detail="The join code is not valid.")
    if not code_id.isalnum():
        raise refused
    path = join_file(code_id)
    entry = persistence.read_yaml(path, None)
    if not isinstance(entry, dict):
        raise refused
    key = bytes.fromhex(entry["key"])
    node_id = str(record.get("id") or "")
    if (
        entry.get("expires", 0) < time.time()
        or not hmac.compare_digest(proof, _proof(key, record))
        or node_id_for(node_id) != node_id
        or node_id == NODE_ID
    ):
        raise refused
    persistence.remove(path)
    kept = {k: record.get(k) for k in self_record()}
    kept.update(approved=True, pool=entry.get("pool") or DEFAULT_POOL, joined_at=time.time())
    persistence.write_yaml_sync(node_file(kept["id"]), kept)
    logger.info("Node '%s' (%s) joined with a join code.", kept.get("name"), kept["id"])
    audit.record("node_joined", node=kept["id"], name=kept.get("name"), pool=kept["pool"])
    joined = persistence.read_yaml(_state_file("join.yml"), {}) or {}
    keeper = joined.get("store_node") or self_record()
    return {"store_node": keeper, "proof": _proof(key, keeper)}


def _use_store_node(keeper: dict[str, Any]) -> None:
    """Keep the shared records on the node `keeper` describes."""
    _write_trust((_trust_text.strip() + "\n" + keeper["peer_cert"].strip() + "\n").lstrip())
    store.use_peer(lambda method, path, headers=None, content=b"": call_sync(keeper["id"], method, path, headers, content))


def join() -> None:
    """Ask the cluster `join_url` names to admit this node with `join_code`.

    The code never crosses the wire: each side proves it holds it over the
    record it sends, so the first contact needs no trusted certificate.

    Raises:
        RuntimeError: When the cluster refuses or its proof does not verify.
    """
    if persistence.read_yaml(_state_file("join.yml"), None) or not (settings.join_url and settings.join_code):
        return
    if "." not in settings.join_code:
        raise RuntimeError("SEALSKIN_JOIN_CODE is not a join code.")
    code_id, secret = settings.join_code.split(".", 1)
    key = _join_key(secret)
    record = self_record()
    try:
        answer = httpx.post(
            f"https://{settings.join_url}/peer/join",
            json={"code_id": code_id, "record": record, "proof": _proof(key, record)},
            verify=False,  # noqa: S501 - the proof below authenticates the answer
            timeout=20,
        )
    except httpx.HTTPError as exc:
        raise RuntimeError(f"Could not reach {settings.join_url} to join: {exc}") from exc
    if answer.status_code != 200:
        raise RuntimeError(f"{settings.join_url} refused the join: {answer.status_code} {answer.text[:200]}")
    body = answer.json()
    keeper = body.get("store_node") or {}
    if not hmac.compare_digest(str(body.get("proof", "")), _proof(key, keeper)):
        raise RuntimeError("The answer to the join does not prove the join code; refusing it.")
    os.makedirs(settings.node_state_path, exist_ok=True, mode=0o700)
    persistence.write_yaml_sync(_state_file("join.yml"), {"store_node": keeper, "joined_at": time.time()})
    _use_store_node(keeper)
    logger.info("Joined the cluster through %s; the shared records are kept on node '%s'.", settings.join_url, keeper.get("name"))


def may_write(node: dict[str, Any], key: str) -> bool:
    """Whether a node may write a shared object on the node that keeps the store.

    A frontend writes anything. A node that only runs sessions writes its own
    record, its usage, home directory locations, and shared files.
    """
    if "frontend" in (node.get("roles") or []):
        return True
    node_id = node["id"]
    return (
        key == f"cluster/nodes/{node_id}.yml"
        or (key.startswith("cluster/usage/") and key.endswith(f"/{node_id}.yml"))
        or key.startswith(("cluster/homes/", "files/"))
    )


def trusted_proxy(address: str) -> bool:
    """Whether `address` is one of the reverse proxies `trusted_proxies` names."""
    try:
        candidate = ipaddress.ip_address(address.strip("[]"))
    except ValueError:
        return False
    for entry in settings.trusted_proxies.split(","):
        entry = entry.strip()
        if not entry:
            continue
        try:
            if candidate in ipaddress.ip_network(entry, strict=False):
                return True
        except ValueError:
            continue
    return False
