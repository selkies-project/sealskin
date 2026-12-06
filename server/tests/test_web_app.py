"""The web app as served: isolation headers, the manifest, and the OpenSearch description."""

import pytest
from fastapi import FastAPI
from fastapi.testclient import TestClient

from app import config_store
from app.models import InstalledAppRecord
from app.routers import ui
from app.settings import settings

pytestmark = pytest.mark.filterwarnings("ignore::DeprecationWarning")


@pytest.fixture
def http(tmp_path, monkeypatch):
    dist = tmp_path / "ui"
    dist.mkdir()
    for name in ("receive.html", "popup.html", "sw.js", "app.ABCD2345.js", "i18n/en.0A1B2C3D.js", "icons/icon128.png", "vendor/fa.0A1B2C3D/css/all.css"):
        (dist / name).parent.mkdir(parents=True, exist_ok=True)
        (dist / name).write_text(name)
    (dist / "index.html").write_text('<link rel="manifest" href="manifest.webmanifest"><script src="app.ABCD2345.js"></script>')
    monkeypatch.setattr(settings, "ui_path", str(dist))
    app = FastAPI()
    app.include_router(ui.router)
    ui.mount_ui(app)
    return TestClient(app)


def test_the_web_app_lives_at_the_root_and_its_old_address_leads_there(http):
    page = http.get("/")
    assert page.status_code == 200 and 'src="/ui/app.ABCD2345.js"' in page.text and 'href="/ui/manifest.webmanifest"' in page.text
    assert page.headers["Cross-Origin-Opener-Policy"] == "same-origin-allow-popups"
    assert page.headers["Content-Security-Policy"].startswith("frame-ancestors 'none'; script-src 'self'")
    moved = http.get("/ui/?q=terms", follow_redirects=False)
    assert moved.status_code == 308 and moved.headers["location"] == "/?q=terms"
    assert http.get("/ui/index.html", follow_redirects=False).headers["location"] == "/"


def test_only_the_app_page_is_isolated(http):
    page = http.get("/ui/index.html", follow_redirects=False)
    assert page.status_code == 308
    page = http.get("/")
    assert page.headers["Cross-Origin-Opener-Policy"] == "same-origin-allow-popups"
    assert page.headers["Content-Security-Policy"].startswith("frame-ancestors 'none'; script-src 'self'")
    assert page.headers["Cache-Control"] == "no-cache"
    # Served pages stay frameable by the extension and the mobile app, and run their own scripts alone.
    framed = http.get("/ui/popup.html")
    assert "Cross-Origin-Opener-Policy" not in framed.headers
    assert framed.headers["Content-Security-Policy"] == "script-src 'self'; object-src 'none'; base-uri 'self'"
    # The pick bookmarklet's receive page keeps the opener that hands it the
    # file, so it carries the script CSP but not the opener policy.
    receive = http.get("/ui/receive.html")
    assert "Cross-Origin-Opener-Policy" not in receive.headers
    assert receive.headers["Content-Security-Policy"].startswith("frame-ancestors 'none'; script-src 'self'")
    assert http.get("/ui/sw.js").headers["Cache-Control"] == "no-cache"
    # Only a name that carries the build's content hash outlives a new build in the browser.
    for hashed in ("app.ABCD2345.js", "i18n/en.0A1B2C3D.js", "vendor/fa.0A1B2C3D/css/all.css"):
        assert "immutable" in http.get(f"/ui/{hashed}").headers["Cache-Control"]
    # A language file is a module the pages import, which a browser runs only under a JavaScript type.
    assert http.get("/ui/i18n/en.0A1B2C3D.js").headers["Content-Type"].split(";")[0] in ("text/javascript", "application/javascript")
    assert http.get("/ui/icons/icon128.png").headers["Cache-Control"] == "no-cache"


def test_every_page_runs_its_own_scripts_alone_and_a_widget_frame_is_sandboxed(tmp_path, monkeypatch):
    (tmp_path / "room").mkdir()
    for name in ("home.html", "widget-frame.html", "options.html", "room/room.html"):
        (tmp_path / name).write_text("<!DOCTYPE html><html><head><title>SealSkin</title></head><body></body></html>")
    monkeypatch.setattr(settings, "ui_path", str(tmp_path))
    app = FastAPI()
    ui.mount_ui(app)
    http = TestClient(app)
    assert http.get("/ui/home.html").headers["content-security-policy"] == "script-src 'self'; object-src 'none'; base-uri 'self'"
    frame = http.get("/ui/widget-frame.html").headers["content-security-policy"]
    assert frame.startswith("sandbox allow-scripts ") and "allow-same-origin" not in frame and "allow-top-navigation" not in frame
    assert http.get("/ui/options.html").headers["content-security-policy"] == "script-src 'self'; object-src 'none'; base-uri 'self'"
    assert http.get("/ui/room/room.html").headers["content-security-policy"].startswith("script-src 'self' blob:; worker-src 'self' blob:")


def test_manifest_opens_what_installed_apps_open(http, store_with_firefox):
    assert "file_handlers" not in http.get("/ui/manifest.webmanifest").json()
    config_store.set_record(InstalledAppRecord(id="app-1", source="Test Store", source_app_id="firefox"))
    config_store.set_record(
        InstalledAppRecord(
            id="app-2",
            source="Test Store",
            source_app_id="firefox",
            overrides={"provider_config": {"extensions": [".PDF", "unknownext", ""]}},
        )
    )
    resp = http.get("/ui/manifest.webmanifest")
    assert resp.headers["content-type"] == "application/manifest+json"
    manifest = resp.json()
    assert manifest["file_handlers"] == [
        {"action": "/", "accept": {"text/html": [".htm", ".html"], "application/pdf": [".pdf"]}}
    ]
    assert manifest["start_url"] == "/" and manifest["scope"] == "/"
    assert manifest["share_target"]["action"] == "share"
    assert manifest["share_target"]["params"]["files"][0]["name"] == "file"
    assert manifest["protocol_handlers"] == [{"protocol": "web+sealskin", "url": "/?url=%s"}]
    assert {icon["sizes"] for icon in manifest["icons"]} == {"192x192", "1024x1024"}


def test_opensearch_template_names_the_address_the_browser_used(http):
    resp = http.get("/ui/opensearch.xml", headers={"Host": "sealskin.example:8443"})
    assert resp.headers["content-type"].startswith("application/opensearchdescription+xml")
    assert 'template="http://sealskin.example:8443/?q={searchTerms}"' in resp.text
    assert "http://sealskin.example:8443/ui/icons/icon128.png" in resp.text
