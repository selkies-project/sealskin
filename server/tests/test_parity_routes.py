"""The route list the parity harness counts against (`tests/parity/routes.json`) is the application's."""

import json
import os
import sys

from cryptography.hazmat.primitives import serialization
from cryptography.hazmat.primitives.asymmetric import rsa

from app.settings import settings

sys.path.insert(0, os.path.join(os.path.dirname(os.path.dirname(os.path.abspath(__file__))), "scripts"))

import dump_routes  # noqa: E402


def test_the_parity_harness_lists_every_route(tmp_path, monkeypatch):
    """A route added or removed changes the list in the same commit, so the harness drives it or says why not."""
    key = rsa.generate_private_key(public_exponent=65537, key_size=2048)
    path = tmp_path / "server_key.pem"
    path.write_bytes(key.private_bytes(serialization.Encoding.PEM, serialization.PrivateFormat.PKCS8, serialization.NoEncryption()))
    monkeypatch.setattr(settings, "server_private_key_path", str(path))
    with open(dump_routes.ROUTES, encoding="utf-8") as handle:
        listed = json.load(handle)
    assert listed == dump_routes.routes(), "run python server/scripts/dump_routes.py"
