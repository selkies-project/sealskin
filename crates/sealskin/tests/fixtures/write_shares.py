"""Write a share password as the Python server hashes it, for the Rust server's tests.

`shares/password.json` holds a random password and the `scrypt$<salt>$<hash>` that `app.security`'s
`hash_share_password` stored for it. Run from the repository root with the server's Python:
`python crates/sealskin/tests/fixtures/write_shares.py`.
"""

import json
import os
import secrets
import sys

HERE = os.path.join(os.path.dirname(os.path.abspath(__file__)), "shares")
sys.path.insert(0, os.path.join(os.path.dirname(HERE), "..", "..", "..", "..", "server"))

from app import security  # noqa: E402

password = secrets.token_urlsafe(12)
stored = security.hash_share_password(password)
assert security.verify_share_password(password, stored)
os.makedirs(HERE, exist_ok=True)
with open(os.path.join(HERE, "password.json"), "w", encoding="utf-8") as handle:
    json.dump({"password": password, "stored": stored}, handle, indent=1)
    handle.write("\n")
