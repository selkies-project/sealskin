"""The web client taken out of an image once and served by the node."""

import io
import os
import tarfile

import pytest
from fastapi import HTTPException

from app import docker_utils, webclient
from app.settings import settings
from app.state import state


def archive(files: dict[str, str], mode: str = "w:gz") -> bytes:
    """A tar of `files`, as the throwaway instance writes one."""
    buffer = io.BytesIO()
    with tarfile.open(fileobj=buffer, mode=mode) as tar:
        for name, content in files.items():
            data = content.encode()
            info = tarfile.TarInfo(name)
            info.size = len(data)
            tar.addfile(info, io.BytesIO(data))
    return buffer.getvalue()


class FakeProvider:
    """Answers the image questions the export asks."""

    def __init__(self, data: bytes, digest: str | None = "sha256:abc123"):
        self.data = data
        self.digest = digest
        self.exports = 0
        self.pulls = 0

    async def get_local_image_info(self, image):
        return {"id": self.digest, "short_id": "abc123", "digests": []} if self.digest else None

    async def pull_image(self, image):
        self.pulls += 1
        self.digest = self.digest or "sha256:pulled"

    async def export_web_client(self, image, path):
        self.exports += 1
        return self.data


@pytest.fixture
def provider(monkeypatch):
    fake = FakeProvider(archive({"./selkies-dashboard/index.html": "<html>", "./selkies-dashboard-wish/index.html": "<wish>"}))
    monkeypatch.setattr("app.providers.get_provider", lambda *_args, **_kwargs: fake)
    monkeypatch.setattr(webclient, "_locks", {})
    return fake


async def test_the_client_is_exported_once_per_image_and_served_by_dashboard(provider):
    bundle = await webclient.ensure("img:latest")
    assert bundle == os.path.join(settings.node_state_path, "web", "abc123")
    assert open(os.path.join(bundle, "selkies-dashboard", "index.html")).read() == "<html>"
    assert await webclient.ensure("img:latest") == bundle and provider.exports == 1
    assert webclient.dashboard_dir(bundle, {"DASHBOARD": "selkies-dashboard-wish"}).endswith("-wish")
    assert webclient.dashboard_dir(bundle, {}).endswith("selkies-dashboard")
    assert webclient.dashboard_dir(bundle, {"DASHBOARD": "missing"}).endswith("selkies-dashboard")
    root = await webclient.root_for_session("img:latest", {"DASHBOARD": "selkies-dashboard-wish"}, required=True)
    assert root == os.path.join(bundle, "selkies-dashboard-wish")


async def test_a_copy_of_the_directory_itself_is_taken_as_its_contents(provider):
    # Docker's copy API names the exported directory, uncompressed; the Kubernetes pod writes its contents.
    provider.data = archive({"selkies/selkies-dashboard/index.html": "<html>", "selkies/www/icon.png": "x"}, mode="w")
    bundle = await webclient.ensure("img:latest")
    assert sorted(os.listdir(bundle)) == ["selkies-dashboard", "www"]
    assert webclient.dashboard_dir(bundle, {}) == os.path.join(bundle, "selkies-dashboard")


async def test_the_single_client_is_found_beside_other_directories(provider):
    provider.data = archive({"selkies/web/index.html": "<html>", "selkies/aaa/index.html": "<other>"}, mode="w")
    bundle = await webclient.ensure("img:latest")
    assert webclient.dashboard_dir(bundle, {}) == os.path.join(bundle, "web")


async def test_an_image_without_a_digest_is_pulled_first(provider):
    provider.digest = None
    await webclient.ensure("img:latest")
    assert provider.pulls == 1 and os.path.isdir(webclient.bundle_dir("sha256:pulled"))


async def test_an_export_that_escapes_the_bundle_is_refused(provider):
    provider.data = archive({"../outside.html": "x", "./selkies-dashboard/index.html": "<html>"})
    with pytest.raises(RuntimeError, match="outside the bundle"):
        await webclient.ensure("img:latest")
    assert not os.path.exists(os.path.join(settings.node_state_path, "outside.html"))
    assert not os.path.isdir(webclient.bundle_dir("sha256:abc123"))


async def test_a_session_that_needs_the_client_fails_without_it(provider):
    provider.data = archive({"./readme.txt": "no client here"})
    with pytest.raises(HTTPException) as refused:
        await webclient.root_for_session("img:latest", {}, required=True)
    assert refused.value.status_code == 500 and "no web client" in refused.value.detail
    # A key-file session, or one on its own origin, falls back to the container's page.
    assert await webclient.root_for_session("img:latest", {}, required=False) is None


async def test_an_update_keeps_the_client_of_an_installed_image(provider, monkeypatch):
    monkeypatch.setattr(state, "image_metadata", {})
    bundle = await webclient.ensure("img:latest")
    await docker_utils.get_and_cache_image_metadata("img:latest", force_refresh=True)
    webclient.prune(webclient.digests_in_use())
    assert os.path.isdir(bundle)


def test_prune_keeps_the_digests_in_use(tmp_path):
    root = webclient.bundles_root()
    for name in ("aaa", "bbb", ".export-tmp"):
        os.makedirs(os.path.join(root, name))
    webclient.prune({"sha256:aaa"})
    assert sorted(os.listdir(root)) == [".export-tmp", "aaa"]


async def test_cached_image_metadata_keeps_the_exported_client_across_prunes(provider):
    # A legacy cached entry carrying `sha` without `id` is refreshed even when force_refresh is False.
    state.image_metadata["img:latest"] = {"sha": "stale", "digests": []}
    await docker_utils.get_and_cache_image_metadata("img:latest")
    assert state.image_metadata["img:latest"]["id"] == "sha256:abc123"
    assert state.image_metadata["img:latest"]["sha"] == "abc123"

    bundle = await webclient.ensure("img:latest")
    webclient.prune(webclient.digests_in_use())
    assert os.path.isdir(bundle)
    await webclient.ensure("img:latest")
    assert provider.exports == 1

    # Repeated scheduled pulls keep the exported bundle and do not re-export while the digest stays the same.
    for _ in range(2):
        await docker_utils.pull_and_cache_image("img:latest")
        webclient.prune(webclient.digests_in_use())
    assert os.path.isdir(bundle) and provider.exports == 1

    # When a pull brings a new digest, the new bundle is kept while the old one is kept only while a session uses it.
    state.sessions["live"] = {"web_root": os.path.join(bundle, "selkies-dashboard")}
    provider.digest = "sha256:def456"
    await docker_utils.pull_and_cache_image("img:latest")
    new_bundle = webclient.bundle_dir("sha256:def456")
    webclient.prune(webclient.digests_in_use())
    assert os.path.isdir(bundle) and os.path.isdir(new_bundle) and provider.exports == 2

    state.sessions.clear()
    webclient.prune(webclient.digests_in_use())
    assert not os.path.exists(bundle) and os.path.isdir(new_bundle)

    provider.digest = None
    await docker_utils.get_and_cache_image_metadata("missing:latest", force_refresh=True)
    assert state.image_metadata["missing:latest"]["id"] is None
    assert state.image_metadata["missing:latest"]["sha"] is None


async def test_ensure_and_prune_track_installed_apps_and_drop_removed_ones(provider, monkeypatch):
    from app.models import InstalledApp

    app = InstalledApp(
        id="app-1",
        name="Firefox",
        logo="x",
        url="x",
        source="Test Store",
        source_app_id="firefox",
        provider="docker",
        auto_update=False,
        home_directories=True,
        users=["all"],
        groups=[],
        app_template="Default",
        provider_config={
            "image": "img:latest",
            "port": 3000,
            "nvidia_support": False,
            "dri3_support": True,
            "type": "browser",
            "url_support": True,
            "open_support": False,
            "extensions": [],
        },
    )
    state.installed_apps[app.id] = app
    state.image_metadata["img:latest"] = {"id": None, "sha": None, "digests": []}
    state.image_metadata["removed:latest"] = {"id": "sha256:stale", "sha": "stale", "digests": []}
    os.makedirs(webclient.bundle_dir("sha256:stale"), exist_ok=True)

    # First launch pulls a missing non-auto-updating image and records its id so prune spares the bundle.
    provider.digest = None
    bundle = await webclient.ensure("img:latest")
    assert provider.pulls == 1
    assert state.image_metadata["img:latest"]["id"] == "sha256:pulled"

    # Exporting a non-installed (e.g. baked) tag does not add it to image_metadata.
    baked_bundle = await webclient.ensure("sealskin-bakery/app-1:key")
    assert "sealskin-bakery/app-1:key" not in state.image_metadata
    assert baked_bundle == bundle

    await webclient.prune_unused()
    assert os.path.isdir(bundle)
    assert not os.path.exists(webclient.bundle_dir("sha256:stale"))
    assert "removed:latest" not in state.image_metadata

    # An installed app whose metadata still lacks an id (for example after a config reload) is refreshed locally before prune.
    state.image_metadata["img:latest"] = {"id": None, "sha": None, "digests": []}
    await webclient.prune_unused()
    assert state.image_metadata["img:latest"]["id"] == "sha256:pulled"
    assert os.path.isdir(bundle)

    # On Kubernetes, a newly pinned digest takes precedence over a stale id.
    state.image_metadata["img:latest"] = {"id": "sha256:old", "pinned": "sha256:pinned-new"}
    assert "sha256:pinned-new" in webclient.digests_in_use()
    assert "sha256:old" not in webclient.digests_in_use()

    # A transient provider error skips pruning without raising or deleting existing bundles.
    state.image_metadata["img:latest"] = {"id": None, "sha": None, "digests": []}

    async def fail_info(_image):
        raise RuntimeError("Failed to connect to Docker daemon.")

    monkeypatch.setattr(provider, "get_local_image_info", fail_info)
    await webclient.prune_unused()
    assert os.path.isdir(bundle)

    # An in-flight pull skips pruning before and after inspecting images so nothing races it.
    orphan = webclient.bundle_dir("sha256:orphan")
    os.makedirs(orphan, exist_ok=True)
    state.pull_status["img:latest"] = "pulling"
    try:
        await webclient.prune_unused()
        assert os.path.isdir(orphan)
    finally:
        state.pull_status.clear()

    async def start_pull_mid_inspect(_image):
        state.pull_status["img:latest"] = "pulling"
        return {"id": "sha256:pulled", "short_id": "pulled", "digests": []}

    monkeypatch.setattr(provider, "get_local_image_info", start_pull_mid_inspect)
    try:
        await webclient.prune_unused()
        assert os.path.isdir(orphan)
    finally:
        state.pull_status.clear()
