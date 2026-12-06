"""A session is served from the first origin its token is exchanged on, its own or the shared one.

A web sign-in's session on the shared origin is served by the node's copy
of its web client; with session isolation it is not served there at all.
"""

import pytest
from fastapi import FastAPI
from fastapi.testclient import TestClient

from app import sso
from app.routers import internal, sessions
from app.settings import settings
from app.state import state
from tests.conftest import PROXY_SECRET

#: What Caddy's forward_auth sub-request carries.
INTERNAL = {"X-SealSkin-Secret": PROXY_SECRET}

SID = "3487533d-0e2d-47e1-a1a9-9620aee90512"
SHARED = "https://sealskin.example:8443"
OWN = f"https://{SID}.sealskin.example:8443"


@pytest.fixture
def app_client():
    app = FastAPI()
    app.include_router(sessions.proxy_router)
    app.include_router(internal.router)
    state.sessions.clear()
    state.sessions[SID] = {"access_token": "tok", "ip": "10.0.0.2", "port": 3000, "custom_user": "u", "password": "p"}
    yield lambda base: TestClient(
        app, base_url=base, follow_redirects=False, cookies={f"{settings.session_cookie_name}_{SID}": "tok"}, client=("127.0.0.1", 50000)
    )
    state.sessions.clear()


def exchange(client):
    return client.get(f"/{SID}/?access_token=tok")


def resolve(client):
    return client.get(f"/internal/resolve_session/{SID}", headers=INTERNAL)


@pytest.mark.parametrize("first,other", [(OWN, SHARED), (SHARED, OWN)])
def test_the_first_exchange_settles_the_origin(app_client, first, other):
    assert exchange(app_client(first)).status_code == 303
    assert state.sessions[SID]["own_origin"] is (first == OWN)
    assert resolve(app_client(first)).status_code == 200
    assert exchange(app_client(other)).status_code == 403
    assert resolve(app_client(other)).status_code == 403


def test_the_exchange_redirects_within_the_origin_the_browser_used(app_client):
    # A reverse proxy in front need not pass the browser's port on, so the redirect names none.
    assert exchange(app_client(OWN)).headers["location"] == f"/{SID}/"


def test_the_cookie_is_scoped_to_the_origin_it_was_set_on(app_client):
    cookie = exchange(app_client(OWN)).headers["set-cookie"]
    assert f"{settings.session_cookie_name}_{SID}=tok" in cookie
    assert "domain" not in cookie.lower()


def test_a_room_stays_on_the_shared_origin(app_client):
    state.sessions[SID]["is_collaboration"] = True
    assert exchange(app_client(OWN)).status_code == 403
    assert "own_origin" not in state.sessions[SID]
    assert exchange(app_client(SHARED)).status_code == 303
    assert state.sessions[SID]["own_origin"] is False


def test_a_web_sign_in_session_opens_on_its_own_origin_by_default(app_client, tmp_path):
    from app.security import OWN_ORIGIN_NEEDED

    assert settings.session_isolation is True, "isolated unless the administrator turns it off"
    state.sessions[SID]["native"] = True
    client_dir = tmp_path / "web" / "abc" / "selkies-dashboard"
    client_dir.mkdir(parents=True)
    (client_dir / "index.html").write_text("<html>")
    state.sessions[SID]["web_root"] = str(client_dir)
    refused = exchange(app_client(SHARED))
    assert refused.status_code == 403 and refused.json()["detail"] == OWN_ORIGIN_NEEDED, "the image's script never runs here"


def test_a_web_sign_in_session_needs_the_exported_client_on_the_shared_origin(app_client, tmp_path, monkeypatch):
    monkeypatch.setattr(settings, "session_isolation", False)
    state.sessions[SID]["native"] = True
    refused = exchange(app_client(SHARED))
    assert refused.status_code == 403 and "web client" in refused.json()["detail"]
    client_dir = tmp_path / "web" / "abc" / "selkies-dashboard"
    client_dir.mkdir(parents=True)
    (client_dir / "index.html").write_text("<html>")
    state.sessions[SID]["web_root"] = str(client_dir)
    assert exchange(app_client(SHARED)).status_code == 303
    assert state.sessions[SID]["own_origin"] is False
    resolved = resolve(app_client(SHARED))
    assert resolved.status_code == 200 and resolved.headers["X-Web-Root"] == str(client_dir)


def test_a_container_served_session_does_not_open_for_a_web_sign_in_on_the_shared_origin(app_client, monkeypatch):
    # A key-file client's session without an exported client: its container serves the page.
    assert resolve(app_client(SHARED)).status_code == 200
    signed_in = app_client(SHARED)
    signed_in.cookies.set(sso.SESSION_COOKIE, "anything")
    assert resolve(signed_in).status_code == 403
    monkeypatch.setattr(settings, "proxy_auth_user_header", "Remote-User")
    named = app_client(SHARED).get(f"/internal/resolve_session/{SID}", headers={**INTERNAL, "Remote-User": "bob"})
    assert named.status_code == 403
    # On its own origin no web sign-in travels with the request, and none is looked for.
    state.sessions[SID]["own_origin"] = True
    own = app_client(OWN)
    own.cookies.set(sso.SESSION_COOKIE, "anything")
    assert resolve(own).status_code == 200
    # A web sign-in's session whose exported client went missing is not handed to its container either.
    state.sessions[SID].update(native=True, own_origin=False, web_root="/nowhere")
    assert resolve(app_client(SHARED)).status_code == 403


def test_with_isolation_a_web_sign_in_session_stays_off_the_shared_origin(app_client, monkeypatch):
    monkeypatch.setattr(settings, "session_isolation", True)
    state.sessions[SID]["native"] = True
    state.sessions[SID]["web_root"] = "/nowhere"
    refused = exchange(app_client(SHARED))
    assert refused.status_code == 403 and "own origin" in refused.json()["detail"]
    assert exchange(app_client(OWN)).status_code == 303
    # A client this node has none of leaves the container to serve its page.
    assert "X-Web-Root" not in resolve(app_client(OWN)).headers


def test_a_stopped_session_page_closes_its_tab(app_client, tmp_path, monkeypatch):
    (tmp_path / "i18n").mkdir()
    (tmp_path / "i18n" / "en.0000.js").write_text('export default {"options": {"status": {"sessionStopped": "Stopped."}}};\n')
    (tmp_path / "i18n" / "de.1111.js").write_text('export default {"options": {"status": {"sessionStopped": "Beendet <b>."}}};\n')
    # A file that is not the build's module is passed over for the next language.
    (tmp_path / "i18n" / "fr.2222.js").write_text('{"options": {"status": {"sessionStopped": "Arrêtée."}}}', encoding="utf-8")
    monkeypatch.setattr(settings, "ui_path", str(tmp_path))
    state.sessions.clear()
    client = app_client(SHARED)
    page = client.get(f"/internal/resolve_session/{SID}", headers={**INTERNAL, "Sec-Fetch-Dest": "document", "Accept-Language": "fr, de-DE;q=0.8"})
    assert page.status_code == 404
    assert "<script>close()</script>" in page.text and "Beendet &lt;b&gt;." in page.text
    fallback = client.get(f"/internal/resolve_session/{SID}", headers={**INTERNAL, "Sec-Fetch-Dest": "document", "Accept-Language": "../../x"})
    assert "<p>Stopped.</p>" in fallback.text
    assert client.get(f"/internal/resolve_session/{SID}", headers=INTERNAL).json() == {"detail": "Session not found."}
