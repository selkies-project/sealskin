"""The tags a push to main publishes the VPN gateway image under (`vpn/tags.sh`).

`curl` is a stand-in on PATH that answers as the registry does: a token, then the status of the
version's manifest. A release's tag is published once, by the push that brings its version.
"""

import os
import subprocess

import pytest

TAGS = os.path.join(os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__)))), "vpn", "tags.sh")
IMAGE = "ghcr.io/selkies-project/sealskin-vpn"
COMMIT = "6aa3d0e5b1c24f0d9a1e2b3c4d5e6f708192a3b4"
CURL = """#!/bin/sh
echo "args $*" >> "$LOG"
echo "stdin $(cat)" >> "$LOG"
case "$*" in
  *"/token?"*) echo '{"token": "registry-token"}' ;;
  *"/manifests/"*) printf '%s' "$STATUS" ;;
esac
"""


@pytest.fixture
def tags(tmp_path):
    bin_dir = tmp_path / "bin"
    bin_dir.mkdir()
    (bin_dir / "curl").write_text(CURL)
    (bin_dir / "curl").chmod(0o755)
    log = tmp_path / "log"

    def run(version, status, **env):
        environment = {"PATH": f"{bin_dir}:{os.environ['PATH']}", "LOG": str(log), "STATUS": status, **env}
        done = subprocess.run(["sh", TAGS, IMAGE, version, COMMIT], capture_output=True, text=True, env=environment, timeout=30)
        calls = log.read_text().splitlines() if log.exists() else []
        log.unlink(missing_ok=True)
        return done, calls

    return run


def test_a_version_the_registry_lacks_yet_is_published_with_latest(tags):
    done, calls = tags("0.5.4", "404")
    assert done.returncode == 0, done.stderr
    assert done.stdout.split() == [f"{IMAGE}:main", f"{IMAGE}:main-6aa3d0e", f"{IMAGE}:0.5.4", f"{IMAGE}:latest"]
    assert any("/v2/selkies-project/sealskin-vpn/manifests/0.5.4" in call for call in calls)


def test_a_version_out_already_and_latest_are_left_as_they_are(tags):
    done, _ = tags("0.5.3", "200")
    assert done.returncode == 0, done.stderr
    assert done.stdout.split() == [f"{IMAGE}:main", f"{IMAGE}:main-6aa3d0e"]


@pytest.mark.parametrize("status", ["401", "403", "429", "500", "000"])
def test_any_other_answer_of_the_registry_publishes_nothing(tags, status):
    done, _ = tags("0.5.4", status)
    assert done.returncode != 0
    assert done.stdout == ""
    assert status in done.stderr


def test_a_version_no_tag_can_carry_publishes_nothing(tags):
    done, calls = tags("0.5.4/../latest", "404")
    assert done.returncode != 0
    assert done.stdout == ""
    assert calls == []


def test_the_credentials_and_the_token_reach_curl_on_stdin_only(tags):
    _, calls = tags("0.5.4", "404", REGISTRY_USER="octocat", REGISTRY_PASSWORD="ghs_s3cret")
    arguments = "\n".join(call for call in calls if call.startswith("args "))
    stdin = "\n".join(call for call in calls if call.startswith("stdin "))
    assert "ghs_s3cret" not in arguments and "registry-token" not in arguments
    assert 'user = "octocat:ghs_s3cret"' in stdin
    assert 'header = "Authorization: Bearer registry-token"' in stdin
    assert "scope=repository:selkies-project/sealskin-vpn:pull" in arguments


def test_without_credentials_the_token_is_an_anonymous_one(tags):
    _, calls = tags("0.5.4", "404")
    assert "user = " not in "\n".join(calls)
