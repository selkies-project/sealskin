"""Write the server's routes as the parity harness reads them (`tests/parity/routes.json`).

Each route is its method, or `WS` for a WebSocket, its path template, and the
module under `app/routers` that holds it, in the order the server matches
them; the built UI under `/ui/` is one route for all its files. The harness
counts the routes its scenarios drive against this list, so the list changes
in the commit that adds or removes a route, which `tests/test_parity_routes.py`
checks.

Usage: `python server/scripts/dump_routes.py [--check]`
"""

from __future__ import annotations

import json
import os
import sys
import tempfile

SERVER = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
ROUTES = os.path.join(os.path.dirname(SERVER), "tests", "parity", "routes.json")


def routes() -> list[dict[str, str]]:
    """Return every route of the application, in matching order."""
    sys.path.insert(0, SERVER)
    from fastapi.routing import APIRoute, APIWebSocketRoute

    from app.api import create_app

    found: list[dict[str, str]] = []

    def walk(items: list) -> None:
        for route in items:
            if isinstance(route, APIRoute):
                router = route.endpoint.__module__.rsplit(".", 1)[-1]
                found.extend({"method": method, "path": route.path, "router": router} for method in sorted(route.methods))
            elif isinstance(route, APIWebSocketRoute):
                found.append({"method": "WS", "path": route.path, "router": route.endpoint.__module__.rsplit(".", 1)[-1]})
            elif getattr(route, "original_router", None) is not None:
                walk(route.original_router.routes)
            elif hasattr(route, "routes"):
                walk(route.routes)

    walk(create_app().routes)
    found.append({"method": "GET", "path": "/ui/{path:path}", "router": "ui"})
    return found


def main() -> int:
    """Write the list, or with `--check` compare it with the file and return 1 where they differ."""
    # Importing the application reads the server's key; the list needs none of the node's state.
    with tempfile.TemporaryDirectory() as scratch:
        from cryptography.hazmat.primitives import serialization
        from cryptography.hazmat.primitives.asymmetric import rsa

        key = os.path.join(scratch, "server_key.pem")
        with open(key, "wb") as handle:
            handle.write(
                rsa.generate_private_key(public_exponent=65537, key_size=2048).private_bytes(
                    serialization.Encoding.PEM, serialization.PrivateFormat.PKCS8, serialization.NoEncryption()
                )
            )
        os.environ["SEALSKIN_SERVER_PRIVATE_KEY_PATH"] = key
        os.environ["SEALSKIN_UI_PATH"] = scratch
        text = json.dumps(routes(), indent=2) + "\n"
    if "--check" in sys.argv[1:]:
        with open(ROUTES, encoding="utf-8") as handle:
            if handle.read() == text:
                return 0
        print(f"{ROUTES} is not the server's routes: run python server/scripts/dump_routes.py", file=sys.stderr)
        return 1
    with open(ROUTES, "w", encoding="utf-8") as handle:
        handle.write(text)
    return 0


if __name__ == "__main__":
    sys.exit(main())
