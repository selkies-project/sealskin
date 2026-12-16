"""Process-wide runtime state.

All mutable in-memory state lives on the single `state` instance so that
routers, the collaboration module, and the launch logic can share it without
importing each other.
"""

from __future__ import annotations

import asyncio
import time
from collections import deque
from collections.abc import Coroutine
from dataclasses import dataclass, field
from typing import Any

from .models import (
    AppStore,
    BakeRecipe,
    Branding,
    BrowserPolicy,
    CollaborationProfile,
    InstalledApp,
    InstalledAppRecord,
    ProotCatalog,
    PublicShareMetadata,
    Recipe,
)


@dataclass
class CryptoSession:
    """An established end-to-end encryption session.

    Attributes:
        key: Raw AES-256-GCM key bytes negotiated during the handshake.
        last_used: Unix timestamp of the last request that used the key.
    """

    key: bytes
    last_used: float = field(default_factory=time.time)


@dataclass
class PendingHandshake:
    """A second-version E2EE handshake waiting for its exchange (`app.e2ee`).

    Attributes:
        nonce: The nonce the server signed for it.
        kem_seed: The seed of its ML-KEM-768 key, empty when the client offered none.
        created: `time.monotonic()` when it began.
    """

    nonce: bytes
    kem_seed: bytes
    created: float = field(default_factory=time.monotonic)


@dataclass
class RuntimeState:
    """Container for everything the server keeps in memory.

    Attributes:
        sessions: Live application sessions keyed by session id. Persisted to
            `sessions.yml`.
        sessions_lock: Guards writes of the sessions file.
        crypto_sessions: E2EE sessions keyed by session id.
        pending_handshakes: Second-version E2EE handshakes waiting for their
            exchange, keyed by handshake id, oldest first.
        installed_records: Installed app records (reference plus overrides)
            keyed by app id, exactly as stored on disk.
        installed_apps: Resolved installed apps keyed by app id.
        app_stores: Configured app stores.
        store_entries: Processed store entries keyed by store name then app id.
        app_templates: App templates keyed by template name.
        template_files: On-disk path of every loaded template keyed by name.
        available_gpus: GPUs detected on the host.
        public_shares: Public share metadata keyed by share id.
        metadata_lock: Guards writes of the public shares file.
        image_metadata: Cached image digests keyed by image name.
        deletion_tasks: Background deletion task status keyed by task id.
        pull_status: Images currently being pulled keyed by image name.
        proot_catalogs: PRoot Apps catalogs keyed by id, as shared.
        proot_status: This node's sync state of each catalog keyed by id.
        browser_policies: Browser policies keyed by id, as shared (`app.browser_policies`).
        collaboration_profiles: Collaboration profiles keyed by id, as shared (`app.collaboration_profiles`).
        vpn_profiles: VPN profiles keyed by id, as shared (`app.vpn`).
        bake_recipes: What each baked application is built from, keyed by application id, as shared (`app.bakery`).
        recipes: The Bakery's recipes keyed by id, as shared.
        bake_status: This node's state of each recipe's image keyed by application id.
        system_stats_cache: Cached CPU and disk statistics.
        cpu_model: CPU model string read from `/proc/cpuinfo`.
        path_prefix_map: Container mount path to host path mapping.
        discovered_api_port: Externally mapped API port.
        discovered_session_port: Externally mapped session port.
        discovered_network: Docker network the server container is attached to.
        host_address: The host's address as this server reaches it, where a session on the
            host's network listens: loopback where the server shares that network, else its
            network's gateway.
        instance_name: Name that labels this server's session instances: its
            container's, or its Kubernetes Deployment's or StatefulSet's.
        download_tokens: One-shot public download tokens.
        share_password_failures: Recent failed password tries keyed by share id.
        proxy_secret: Value the proxy adds to every request it passes on, which tells
            them from requests made to the API port directly.
        server_private_key: The server's RSA private key object.
        server_public_key_pem: PEM encoding of the server's public key.
        branding: The brand the web app wears (`app.branding`).
    """

    sessions: dict[str, dict[str, Any]] = field(default_factory=dict)
    sessions_lock: asyncio.Lock = field(default_factory=asyncio.Lock)
    crypto_sessions: dict[str, CryptoSession] = field(default_factory=dict)
    pending_handshakes: dict[str, PendingHandshake] = field(default_factory=dict)
    installed_records: dict[str, InstalledAppRecord] = field(default_factory=dict)
    installed_apps: dict[str, InstalledApp] = field(default_factory=dict)
    app_stores: list[AppStore] = field(default_factory=list)
    store_entries: dict[str, dict[str, dict[str, Any]]] = field(default_factory=dict)
    app_templates: dict[str, dict[str, Any]] = field(default_factory=dict)
    template_files: dict[str, str] = field(default_factory=dict)
    available_gpus: list[dict[str, Any]] = field(default_factory=list)
    public_shares: dict[str, PublicShareMetadata] = field(default_factory=dict)
    metadata_lock: asyncio.Lock = field(default_factory=asyncio.Lock)
    image_metadata: dict[str, dict[str, Any]] = field(default_factory=dict)
    deletion_tasks: dict[str, dict[str, Any]] = field(default_factory=dict)
    pull_status: dict[str, str] = field(default_factory=dict)
    proot_catalogs: dict[str, ProotCatalog] = field(default_factory=dict)
    proot_status: dict[str, dict[str, Any]] = field(default_factory=dict)
    browser_policies: dict[str, BrowserPolicy] = field(default_factory=dict)
    collaboration_profiles: dict[str, CollaborationProfile] = field(default_factory=dict)
    vpn_profiles: dict[str, dict[str, Any]] = field(default_factory=dict)
    bake_recipes: dict[str, BakeRecipe] = field(default_factory=dict)
    recipes: dict[str, Recipe] = field(default_factory=dict)
    bake_status: dict[str, dict[str, Any]] = field(default_factory=dict)
    system_stats_cache: dict[str, Any] = field(
        default_factory=lambda: {"data": None, "timestamp": 0.0}
    )
    cpu_model: str = "Unknown"
    path_prefix_map: dict[str, str] = field(default_factory=dict)
    discovered_api_port: int = 0
    discovered_session_port: int = 0
    discovered_network: str | None = None
    host_address: str = "127.0.0.1"
    instance_name: str = ""
    download_tokens: dict[str, dict[str, Any]] = field(default_factory=dict)
    share_password_failures: dict[str, deque[float]] = field(default_factory=dict)
    proxy_secret: str = ""
    server_private_key: Any = None
    server_public_key_pem: str = ""
    branding: Branding = field(default_factory=Branding)
    background: set[asyncio.Task[Any]] = field(default_factory=set)

    def spawn(self, work: Coroutine[Any, Any, Any]) -> asyncio.Task[Any]:
        """Run a coroutine no caller awaits, holding its task until it ends.

        The event loop keeps only a weak reference to a task, so one nothing else holds could be
        collected before it finishes.

        Args:
            work: The coroutine to run.

        Returns:
            Its task.
        """
        task = asyncio.create_task(work)
        self.background.add(task)
        task.add_done_callback(self.background.discard)
        return task


state = RuntimeState()
