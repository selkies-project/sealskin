"""Put the server's `app` package on the path and its storage in a temporary directory."""

from __future__ import annotations

import os
import sys

import pytest

sys.path.insert(0, os.path.dirname(os.path.dirname(os.path.abspath(__file__))))

from app.settings import settings  # noqa: E402


@pytest.fixture(autouse=True)
def storage(tmp_path, monkeypatch):
    """Point the paths the benchmarks touch at `tmp_path`."""
    monkeypatch.setattr(settings, "storage_path", str(tmp_path / "storage"))
    monkeypatch.setattr(settings, "keys_base_path", str(tmp_path / "keys"))
    os.makedirs(tmp_path / "storage", exist_ok=True)
    return tmp_path
