"""The object store: conditional writes on files, S3 request signing, and routing through persistence."""

import httpx
import pytest

from app import persistence, store
from app.settings import settings


def test_file_store_keeps_objects_where_the_settings_say_and_writes_conditionally():
    files = store.FileStore()
    tag = files.put("keys/users/alice", b"one", if_absent=True)
    with open(f"{settings.keys_base_path}/users/alice", "rb") as handle:
        assert handle.read() == b"one"
    with pytest.raises(store.Conflict):
        files.put("keys/users/alice", b"two", if_absent=True)
    newer = files.put("keys/users/alice", b"two", if_match=tag)
    with pytest.raises(store.Conflict):
        files.put("keys/users/alice", b"three", if_match=tag)
    with pytest.raises(store.Conflict):
        files.delete("keys/users/alice", if_match=tag)
    assert files.get("keys/users/alice") == (b"two", newer)
    files.put("installed_apps.yml", b"[]")
    assert set(files.list("")) == {"keys/users/alice", "installed_apps.yml"}
    assert set(files.list("keys/")) == {"keys/users/alice"}
    files.delete("keys/users/alice", if_match=newer)
    assert files.get("keys/users/alice") is None


@pytest.mark.parametrize("key", ["../etc/passwd", "keys/../../x", "sessions.yml", "keys/users/.tmp-x", "keys//x"])
def test_keys_outside_the_shared_objects_are_refused(key):
    with pytest.raises(ValueError):
        store.path_for(key)


def test_paths_map_to_keys_and_back():
    path = f"{settings.groups_base_path}/staff"
    assert store.key_for(path) == "groups/staff"
    assert store.path_for("groups/staff") == path
    assert store.key_for(settings.sessions_db_path) is None


class Bucket:
    """A stand-in S3 service that honors the conditional headers, unless told to ignore them."""

    def __init__(self, conditional=True):
        self.objects = {}
        self.requests = []
        self.conditional = conditional

    def handle(self, request):
        self.requests.append(request)
        key = request.url.path.removeprefix("/bucket/")
        if request.method == "GET" and request.url.path == "/bucket":
            prefix = request.url.params["prefix"]
            items = "".join(
                f"<Contents><Key>{k}</Key><ETag>&quot;{len(v)}&quot;</ETag></Contents>"
                for k, v in sorted(self.objects.items())
                if k.startswith(prefix)
            )
            return httpx.Response(200, text=f"<ListBucketResult><IsTruncated>false</IsTruncated>{items}</ListBucketResult>")
        current = self.objects.get(key)
        tag = f'"{len(current)}"' if current is not None else None
        if request.method == "PUT":
            if self.conditional and request.headers.get("if-none-match") == "*" and current is not None:
                return httpx.Response(412)
            if self.conditional and "if-match" in request.headers and request.headers["if-match"] != tag:
                return httpx.Response(412)
            self.objects[key] = request.content
            return httpx.Response(200, headers={"etag": f'"{len(request.content)}"'})
        if current is None:
            return httpx.Response(404)
        if request.method == "DELETE":
            if self.conditional and "if-match" in request.headers and request.headers["if-match"] != tag:
                return httpx.Response(412)
            del self.objects[key]
            return httpx.Response(204)
        return httpx.Response(200, content=current if request.method == "GET" else b"", headers={"etag": tag})


@pytest.fixture
def bucket(monkeypatch):
    service = Bucket()
    remote = store.S3Store(
        "https://s3.example", "bucket", "prod", "AKIDEXAMPLE", "secret", transport=httpx.MockTransport(service.handle)
    )
    monkeypatch.setattr(store, "_store", store.MirroredStore(remote))
    return service


def test_s3_requests_are_signed_and_conditional(bucket):
    tag = store.put("groups/staff", b"gpu: false\n", if_absent=True)
    sent = bucket.requests[-1]
    assert sent.url.path == "/bucket/prod/groups/staff"
    assert sent.headers["authorization"].startswith("AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/")
    assert "SignedHeaders=host;if-none-match;x-amz-content-sha256;x-amz-date" in sent.headers["authorization"]
    with pytest.raises(store.Conflict):
        store.put("groups/staff", b"x", if_absent=True)
    with pytest.raises(store.Conflict):
        store.put("groups/staff", b"changed", if_match='"999"')
    assert store.put("groups/staff", b"changed", if_match=tag)
    assert store.list_keys("groups/") == {"groups/staff": '"7"'}


def test_a_remote_store_takes_shared_paths_and_is_mirrored_for_when_it_is_away(bucket, monkeypatch):
    path = f"{settings.groups_base_path}/staff"
    persistence.write_yaml_sync(path, {"gpu": False})
    assert b"gpu: false" in bucket.objects["prod/groups/staff"]
    assert persistence.read_yaml(path) == {"gpu": False}
    assert persistence.list_names(settings.groups_base_path) == ["staff"]
    bucket.objects["prod/groups/staff"] = b"gpu: true\n"
    with pytest.raises(store.Conflict):
        persistence.write_yaml_sync(path, {"gpu": False, "active": True})
    assert persistence.read_yaml(path) == {"gpu": True}
    persistence.write_yaml_sync(path, {"gpu": True, "active": True})

    def down(request):
        raise httpx.ConnectError("unreachable")

    monkeypatch.setattr(store.get_store().remote, "_client", httpx.Client(transport=httpx.MockTransport(down)))
    store.get_store()._tags.clear()
    assert persistence.read_yaml(path) == {"gpu": True, "active": True}
    assert not store.is_reachable()
    with pytest.raises(store.StoreUnavailable):
        persistence.write_yaml_sync(path, {"gpu": False})


def test_changed_reports_what_another_node_wrote_and_not_this_one(bucket):
    assert store.changed() == set()
    store.put("groups/mine", b"a: 1\n")
    bucket.objects["prod/groups/theirs"] = b"b: 2\n"
    store.get_store()._listed.clear()
    assert store.changed() == {"groups/theirs"}
    del bucket.objects["prod/groups/theirs"]
    store.get_store()._listed.clear()
    assert store.changed() == {"groups/theirs"}
    assert store.changed() == set()


def test_a_remote_store_is_proven_to_honor_conditions_and_leaves_nothing_behind(bucket, monkeypatch):
    store.verify()
    assert not bucket.objects
    assert store.changed() == set()
    careless = Bucket(conditional=False)
    remote = store.S3Store("https://s3.example", "bucket", "prod", "AKID", "secret", transport=httpx.MockTransport(careless.handle))
    monkeypatch.setattr(store, "_store", store.MirroredStore(remote))
    with pytest.raises(store.Unsafe):
        store.verify()
    assert not careless.objects


def test_leases_and_probes_are_not_reported_as_changes(bucket):
    assert store.changed() == set()
    bucket.objects["prod/cluster/leases/launch/alice.yml"] = b"node: bravo\n"
    bucket.objects["prod/cluster/pools/gpu.yml"] = b"cost: 2\n"
    store.get_store()._listed.clear()
    assert store.changed() == {"cluster/pools/gpu.yml"}


def test_a_deleted_template_leaves_the_shared_store_too(bucket):
    from app import config_store, persistence
    from app.settings import settings
    from app.state import state

    config_store.ensure_config_dir()
    path = f"{settings.app_templates_path}/gaming.yml"
    persistence.write_yaml_sync(path, {"name": "Gaming", "settings": {}})
    config_store.load_app_templates()
    key = store.key_for(path)
    assert key in store.list_keys(key)
    config_store.delete_app_template("Gaming")
    assert key not in store.list_keys(key), "the template is gone from the store, not only from the mirror"
    config_store.load_app_templates()
    assert "Gaming" not in state.app_templates


def test_forgetting_the_last_home_keeps_one_another_node_recorded_meanwhile(bucket, monkeypatch):
    from app import cluster, persistence

    path = cluster.homes_file("alice")
    persistence.write_yaml_sync(path, {"games": "node-a"})
    read = persistence.read_yaml
    raced = []

    def read_then_race(p, default=None):
        found = read(p, default)
        if p == path and not raced:
            raced.append(True)
            store.put(store.key_for(path), b"games: node-a\nmusic: node-b\n", if_match=store.list_keys(store.key_for(path))[store.key_for(path)])
        return found

    monkeypatch.setattr(persistence, "read_yaml", read_then_race)
    cluster.record_home("alice", "games", None)
    assert persistence.read_yaml(path, {}) == {"music": "node-b"}, "the home recorded meanwhile stays"


def test_a_conditional_delete_leaves_a_version_written_after_its_look(bucket):
    tag = store.put("cluster/leases/launch/alice.yml", b"node: a\n", if_absent=True)
    handle = bucket.handle

    def write_between(request):
        answer = handle(request)
        if request.method == "HEAD":
            bucket.objects[request.url.path.removeprefix("/bucket/")] = b"node: bb\n"
        return answer

    bucket.handle = write_between
    store.get_store().remote._client = httpx.Client(transport=httpx.MockTransport(write_between))
    with pytest.raises(store.Conflict):
        store.get_store().remote.delete("cluster/leases/launch/alice.yml", if_match=tag)
    assert bucket.objects["prod/cluster/leases/launch/alice.yml"] == b"node: bb\n"
