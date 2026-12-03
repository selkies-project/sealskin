"""Every route takes a credential but those listed public, and the proxy keeps its own and the nodes' routes from clients.

A route anyone may call is in `PUBLIC` with the reason it may be: a new route
that takes no credential fails here until it is listed, and a listed one that
is gone or takes one fails until it leaves the list. A route the proxy alone
calls (`through_proxy`) or the other nodes alone (`peer`, `streaming_peer`)
sits under a prefix of its own that `Caddyfile.tpl` refuses to clients.
"""

import re

import pytest
from fastapi.routing import APIWebSocketRoute, iter_route_contexts
from starlette.routing import Mount, WebSocketRoute

from app import security
from app.routers.internal import through_proxy
from app.routers.peer import peer, streaming_peer
from app.settings import settings
from tests.test_proxy_lanes import TEMPLATE, _block

#: The dependencies that take a credential: a user's (`verify_token`, which every role check builds on), the proxy's, a node's.
GUARDS = {security.verify_token, through_proxy, peer, streaming_peer}
PEER_GUARDS = {peer, streaming_peer}

_SESSION_PAGE = "checks the session's cookie or a collaborator's itself"
_SIGN_IN = "a step of a sign-in, which checks the provider's answer or the browser's binding itself"
_SAML_LOGOUT = "checks the provider's signed logout request itself"

#: `(method, path)` of every route that takes no credential, and why. `MOUNT` is a mounted app, `WS` a WebSocket.
PUBLIC = {
    ("POST", "/api/handshake/initiate"): "opens the encrypted lane a key-file client signs in over",
    ("POST", "/api/handshake/exchange"): "opens the encrypted lane a key-file client signs in over",
    ("GET", "/api/logos/{name}"): "this node's copies of the logos stores name, by a hash it handed out",
    ("GET", "/room/{session_id:uuid}"): "checks the session's, the controller's, a viewer's, or an invite token itself",
    ("WS", "/ws/room/{session_id:uuid}"): "checks the controller's or a viewer's token itself",
    ("GET", "/{session_id:uuid}/"): "exchanges the session's one-time access token itself",
    ("GET", "/{session_id:uuid}/manifest.json"): _SESSION_PAGE,
    ("GET", "/{session_id:uuid}/icon.png"): _SESSION_PAGE,
    ("GET", "/{session_id:uuid}/icon-512.png"): _SESSION_PAGE,
    ("GET", "/{session_id:uuid}/favicon.ico"): _SESSION_PAGE,
    ("GET", "/public/{share_id}"): "a public share, or the password prompt of a protected one",
    ("POST", "/public/{share_id}"): "checks a protected share's password itself",
    ("GET", "/public/download/{token}"): "checks the one-time token a share's password bought itself",
    ("GET", "/api/ui/template_schema"): "the template editor's setting definitions, the same for everyone",
    ("GET", "/api/ui/version"): "the server's version, for a client to check it speaks the same protocol",
    ("GET", "/"): "the web app's page, which signs in itself",
    ("GET", "/ui/"): "sends the web app's old address to `/`",
    ("GET", "/ui/index.html"): "sends the web app's old address to `/`",
    ("GET", "/ui/manifest.webmanifest"): "the web app's manifest, for installing it",
    ("GET", "/ui/opensearch.xml"): "the web app's search engine description",
    ("MOUNT", "/ui"): "the web app's files",
    ("GET", "/app/{app_id}"): "sends an application's address to the one with its trailing slash",
    ("GET", "/app/{app_id}/"): "an application's page, which signs in itself",
    ("GET", "/app/{app_id}/icon.png"): "an application's icon, which an installing browser asks for without the sign-in",
    ("GET", "/api/auth/config"): "the sign-ins this server offers",
    ("GET", "/api/auth/proxy"): "what a request carried, for the check of the reverse proxy in front",
    ("GET", "/api/auth/oidc/login"): _SIGN_IN,
    ("GET", "/api/auth/oidc/callback"): _SIGN_IN,
    ("POST", "/api/auth/oidc/backchannel-logout"): "checks the provider's signed logout token itself",
    ("GET", "/api/auth/oidc/frontchannel-logout"): "ends the sign-ins of the session the provider's issuer and session id name",
    ("GET", "/api/auth/saml/login"): _SIGN_IN,
    ("POST", "/api/auth/saml/acs"): _SIGN_IN,
    ("GET", "/api/auth/saml/done"): _SIGN_IN,
    ("GET", "/api/auth/saml/metadata"): "the metadata an administrator registers this server with",
    ("GET", "/api/auth/saml/slo"): _SAML_LOGOUT,
    ("POST", "/api/auth/saml/slo"): _SAML_LOGOUT,
    ("POST", "/api/auth/register"): "starts the sign-in a provider's grant names, in the browser that went through it",
    ("POST", "/api/auth/key"): "checks the root key itself",
    ("POST", "/api/auth/signout"): "ends the sign-in the caller's own cookie names",
    ("GET", "/api/branding/logo"): "the brand's logo, which the sign-in page shows",
    ("GET", "/api/branding/wallpaper"): "the brand's wallpaper, which the sign-in page shows",
    ("GET", "/api/dashboard/icons/{name}"): "an uploaded dashboard icon, which an `<img>` loads",
    ("POST", "/peer/join"): "checks the peer listener and the proof of an administrator's join code itself",
}


def _calls(dependant):
    """Yield every dependency a route runs, those of its dependencies included."""
    for dependency in dependant.dependencies:
        yield dependency.call
        yield from _calls(dependency)


def _walk(api):
    """Yield `(method, path, calls)` for every route of `api` at its full path, with the dependencies it runs."""
    for route in iter_route_contexts(api.routes):
        original = route.original_route
        dependant = getattr(route, "dependant", None)
        calls = set(_calls(dependant)) if dependant else set()
        if isinstance(original, Mount):
            methods = ["MOUNT"]
        elif isinstance(original, (APIWebSocketRoute, WebSocketRoute)):
            methods = ["WS"]
        else:
            methods = sorted(route.methods)
        for method in methods:
            yield method, route.path, calls


@pytest.fixture
def routes(tmp_path, monkeypatch):
    # Importing the application loads the server's key, which a test has none of.
    monkeypatch.setattr(security, "init_server_keys", lambda: None)
    from app import api

    # The web app's files are mounted where they exist.
    monkeypatch.setattr(settings, "ui_path", str(tmp_path))
    built = api.create_app()
    # FastAPI matches a frontend route after every other, and `iter_route_contexts` leaves it out.
    assert not list(built.router._iter_low_priority_routes())
    return list(_walk(built))


@pytest.fixture
def caddyfile():
    with open(TEMPLATE, encoding="utf-8") as handle:
        return handle.read()


def test_every_route_takes_a_credential_but_the_public_ones(routes):
    public = {(method, path) for method, path, calls in routes if not calls & GUARDS}
    unlisted = sorted(public - PUBLIC.keys())
    assert not unlisted, f"Routes anyone may call that PUBLIC does not list: {unlisted}"
    stale = sorted(PUBLIC.keys() - public)
    assert not stale, f"PUBLIC lists routes the server does not answer without a credential: {stale}"


def _prefixes(routes, guards):
    """Return the first path segment of every route one of `guards` guards."""
    return {"/" + path.split("/")[1] for _method, path, calls in routes if calls & guards}


def _assert_refused(block, prefix, where):
    """Assert that a Caddyfile block answers every path under `prefix` with 403, and routes none of it elsewhere."""
    lines = [line for line in block.splitlines() if not line.strip().startswith("#")]
    text = "\n".join(lines)
    refusal = re.search(rf'^( *)handle {re.escape(prefix)}/\* {{\n *respond "Forbidden" 403\n\1}}$', text, re.M)
    assert refusal, f"{where} does not refuse {prefix}/* to clients."
    # The catch-all at the refusal's own level; Caddy also tries a single path matcher before any other.
    assert refusal.start() < text.rindex(f"\n{refusal.group(1)}handle {{\n"), f"{where} refuses {prefix}/* after its catch-all."
    # A longer path under the prefix would be tried before the refusal.
    others = [line.strip() for line in lines if prefix + "/" in line]
    assert others == [f"handle {prefix}/* {{"], f"{where} routes paths under {prefix}/: {others}"


def _site(caddyfile, address):
    """Return the body of the site the Caddyfile serves at `address`."""
    return caddyfile.split(f"\n{address} {{\n", 1)[1].split("\n}\n", 1)[0]


def test_the_proxy_refuses_clients_every_prefix_of_the_proxys_and_the_nodes_routes(routes, caddyfile):
    proxy_only = _prefixes(routes, {through_proxy})
    peer_only = _prefixes(routes, PEER_GUARDS)
    assert proxy_only and peer_only

    entrance = _block(caddyfile, "entrance")
    for prefix in proxy_only | peer_only:
        _assert_refused(entrance, prefix, "The entrance")
    # Clients reach the API through the entrance alone, on every listener but the peer one; the HTTP
    # listener a reverse proxy calls is written in by `main`.
    from app import main

    assert "{{HTTP_SITE}}" in caddyfile and "import entrance" in main.HTTP_SITE and "reverse_proxy" not in main.HTTP_SITE
    sites = re.findall(r"^([^\s(].*) \{$", caddyfile, re.M)
    peer_sites = [site for site in sites if 'request_header X-SealSkin-Listener "peer"' in _site(caddyfile, site)]
    assert len(peer_sites) == 1, sites
    for site in set(sites) - set(peer_sites):
        body = _site(caddyfile, site)
        assert "import entrance" in body and "reverse_proxy" not in body and "import session_routes" not in body, site
    # The peer listener stamps the proxy's mark too, and passes the nodes' routes on.
    for prefix in proxy_only:
        _assert_refused(_site(caddyfile, peer_sites[0]), prefix, "The peer listener")
