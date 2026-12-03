"""Every route takes a credential but those listed public.

A route anyone may call is in `PUBLIC` with the reason it may be: a new route
that takes no credential fails here until it is listed, and a listed one that
is gone or takes one fails until it leaves the list.
"""

import pytest
from fastapi.routing import APIWebSocketRoute, iter_route_contexts
from starlette.routing import Mount, WebSocketRoute

from app import security
from app.routers.internal import through_proxy
from app.routers.peer import peer, streaming_peer
from app.settings import settings

#: The dependencies that take a credential: a user's (`verify_token`, which every role check builds on), the proxy's, a node's.
GUARDS = {security.verify_token, through_proxy, peer, streaming_peer}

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


def test_every_route_takes_a_credential_but_the_public_ones(routes):
    public = {(method, path) for method, path, calls in routes if not calls & GUARDS}
    unlisted = sorted(public - PUBLIC.keys())
    assert not unlisted, f"Routes anyone may call that PUBLIC does not list: {unlisted}"
    stale = sorted(PUBLIC.keys() - public)
    assert not stale, f"PUBLIC lists routes the server does not answer without a credential: {stale}"

