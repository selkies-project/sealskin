"""The session limits an application's template sets, in place of its users' own."""

import time

import pytest
from fastapi import HTTPException

from app import bakery, config_store, launch, persistence, presence, quota, user_manager, webclient
from app.models import AppTemplate, InstalledApp
from app.routers import admin
from app.settings import settings
from app.state import state


class _Provider:
    """A backend that starts every instance it is asked for."""

    def __init__(self, *_args):
        pass

    async def launch(self, **_kwargs):
        return {"instance_id": f"c{len(state.sessions)}", "ip": "10.0.0.1", "port": 3000}

    async def stop(self, _instance_id):
        return None


async def _nothing(*_args, **_kwargs):
    return None


async def _no_storage(*_args):
    return None, None


def _app(app_id, template):
    return InstalledApp(
        id=app_id,
        name=app_id,
        logo="x",
        url="x",
        source="Test Store",
        source_app_id=app_id,
        provider="docker",
        home_directories=False,
        users=["all"],
        groups=[],
        app_template=template,
        provider_config={
            "image": "img:latest",
            "port": 3000,
            "nvidia_support": False,
            "dri3_support": False,
            "type": "app",
            "url_support": False,
            "open_support": False,
            "extensions": [],
        },
    )


@pytest.fixture
def timed(monkeypatch):
    """`ann` is in a group that ends a session after 2 hours, or 10 minutes with nobody connected."""
    user_manager.write_group_file("timed", {"session_hours": 2, "session_idle_minutes": 10})
    user_manager.write_user_file("ann", "", dict(user_manager.DEFAULT_USER_SETTINGS, groups=["timed"]))
    user_manager.write_user_file("cy", "", dict(user_manager.DEFAULT_USER_SETTINGS))
    user_manager.write_user_file("root", "", dict(user_manager.DEFAULT_USER_SETTINGS, groups=["timed"], admin=True))
    user_manager.load_users_and_groups()
    monkeypatch.setattr(launch, "_resolve_storage", _no_storage)
    monkeypatch.setattr(launch, "get_provider", _Provider)
    monkeypatch.setattr(bakery, "image_for", _nothing)
    monkeypatch.setattr(webclient, "root_for_session", _nothing)
    monkeypatch.setattr(presence, "_SEEN", {})


async def _launch(username="ann", **limits):
    """Start a session of an app whose template `Kiosk` sets `limits`, and return its id."""
    state.app_templates["Kiosk"] = {"name": "Kiosk", "settings": {"TITLE": "Kiosk"}, **limits}
    state.installed_apps["kiosk"] = _app("kiosk", "Kiosk")
    effective = user_manager.get_effective_settings(username)
    started = await launch.launch_application("kiosk", username, effective, None, {}, None, None)
    return started["session_id"]


def _age(session_id, hours):
    state.sessions[session_id]["created_at"] = time.time() - hours * 3600


def _limits(session_id):
    """The limits a session's shown app's template held as its container started."""
    data = state.sessions[session_id]
    return data["container_registry"][data["provider_app_id"]]["template_limits"]


async def test_a_templates_hours_end_a_session_sooner_than_its_groups(timed):
    session = await _launch(session_hours=1)
    _age(session, 0.5)
    assert quota.overdue() == []
    _age(session, 1.5)
    assert quota.overdue() == [(session, "it reached the session length of 1.0 hour(s)")]


async def test_a_templates_hours_outlast_its_groups(timed):
    session = await _launch(session_hours=4)
    _age(session, 3)
    assert quota.overdue() == []
    _age(session, 4.5)
    assert quota.overdue() == [(session, "it reached the session length of 4.0 hour(s)")]


async def test_a_templates_idle_minutes_reach_the_watch_list(timed):
    session = await _launch("cy", session_idle_minutes=5)
    # `cy` has no limit of their own: the template's alone has the session watched and ended.
    assert quota.watched() == [session]
    presence._SEEN[session] = time.time() - 4 * 60
    assert quota.overdue() == []
    presence._SEEN[session] = time.time() - 6 * 60
    assert quota.overdue() == [(session, "nobody was connected to it for 5.0 minute(s)")]


async def test_an_unset_template_leaves_the_session_its_users_and_groups_limits(timed):
    session = await _launch()
    assert _limits(session) == {}
    assert quota.watched() == [session]
    _age(session, 1.5)
    assert quota.overdue() == []
    presence._SEEN[session] = time.time() - 11 * 60
    assert quota.overdue() == [(session, "nobody was connected to it for 10 minute(s)")]
    _age(session, 2.5)
    assert quota.overdue() == [(session, "it reached the session length of 2 hour(s)")]


async def test_a_negative_template_limit_is_no_limit_where_the_group_sets_one(timed):
    session = await _launch(session_hours=-1, session_idle_minutes=-1)
    assert quota.watched() == []
    _age(session, 100)
    presence._SEEN[session] = time.time() - 100 * 3600
    assert quota.overdue() == []


async def test_an_administrators_session_stays_under_no_limit(timed):
    session = await _launch("root", session_hours=1, session_idle_minutes=1)
    assert _limits(session) == {"session_hours": 1.0, "session_idle_minutes": 1.0}
    _age(session, 5)
    presence._SEEN[session] = time.time() - 5 * 3600
    assert quota.watched() == [] and quota.overdue() == []


async def test_a_session_keeps_the_limits_its_template_held_when_it_started(timed):
    session = await _launch(session_hours=1)
    assert _limits(session) == {"session_hours": 1.0}
    state.app_templates["Kiosk"]["session_hours"] = 8
    _age(session, 1.5)
    assert quota.overdue() == [(session, "it reached the session length of 1.0 hour(s)")]


async def test_a_room_is_held_to_the_limits_of_the_app_it_shows(timed):
    session = await _launch()
    state.app_templates["Short"] = {"name": "Short", "settings": {}, "session_hours": 1}
    state.installed_apps["short"] = _app("short", "Short")
    _age(session, 1.5)
    assert quota.overdue() == []
    # What a room's swap does: start the other app's container and show it.
    await launch.ensure_container_for_session(session, "short")
    state.sessions[session]["provider_app_id"] = "short"
    assert _limits(session) == {"session_hours": 1.0}
    assert quota.overdue() == [(session, "it reached the session length of 1.0 hour(s)")]
    state.sessions[session]["provider_app_id"] = "kiosk"
    assert quota.overdue() == []


async def test_a_templates_limits_are_saved_and_loaded_and_unset_ones_left_out():
    await config_store.save_app_template(AppTemplate(name="Kiosk", settings={"TITLE": "Kiosk"}, session_hours=3))
    path = state.template_files["Kiosk"]
    assert persistence.read_yaml(path) == {"name": "Kiosk", "settings": {"TITLE": "Kiosk"}, "session_hours": 3.0}
    assert state.app_templates["Kiosk"] == {"name": "Kiosk", "settings": {"TITLE": "Kiosk"}, "session_hours": 3.0}
    # A hand-edited file's limit that is not a number is left out, so the user's own applies.
    persistence.write_yaml_sync(f"{settings.app_templates_path}/odd.yml", {"name": "Odd", "settings": {}, "session_hours": "two", "session_idle_minutes": "15"})
    config_store.load_app_templates()
    assert state.app_templates["Odd"] == {"name": "Odd", "settings": {}, "session_idle_minutes": 15.0}


async def test_only_an_administrator_sets_changes_or_deletes_a_templates_limits():
    editor = {"username": "ed", "is_admin": False}
    stored = {"name": "Kiosk", "settings": {}, "session_hours": 2.0}
    kept = AppTemplate(name="Kiosk", settings={"TITLE": "New"})
    admin.keep_limits(stored, kept, administrator=False)
    assert (kept.session_hours, kept.session_idle_minutes) == (2.0, None)
    same = AppTemplate(name="Kiosk", settings={}, session_hours=2, session_idle_minutes=None)
    admin.keep_limits(stored, same, administrator=False)
    assert same.session_hours == 2.0
    for change in ({"session_hours": -1}, {"session_hours": None}, {"session_idle_minutes": 30}):
        with pytest.raises(HTTPException) as refused:
            admin.keep_limits(stored, AppTemplate(name="Kiosk", settings={}, **change), administrator=False)
        assert refused.value.status_code == 403 and "administrator" in refused.value.detail, change
    with pytest.raises(HTTPException) as refused:
        admin.keep_limits({}, AppTemplate(name="New", settings={}, session_hours=-1), administrator=False)
    assert refused.value.status_code == 403
    # An administrator changes and clears them; a limit a request leaves out keeps its value for anyone.
    changed = AppTemplate(name="Kiosk", settings={}, session_hours=None, session_idle_minutes=15)
    admin.keep_limits(stored, changed, administrator=True)
    assert (changed.session_hours, changed.session_idle_minutes) == (None, 15.0)
    left_out = AppTemplate(name="Kiosk", settings={}, session_idle_minutes=15)
    admin.keep_limits(stored, left_out, administrator=True)
    assert (left_out.session_hours, left_out.session_idle_minutes) == (2.0, 15.0)

    root = {"username": "root", "is_admin": True}
    await admin.save_app_template({"name": "Kiosk", "settings": {}, "session_idle_minutes": -1}, root)
    with pytest.raises(HTTPException) as refused:
        await admin.save_app_template({"name": "Kiosk", "settings": {}, "session_idle_minutes": None}, editor)
    assert refused.value.status_code == 403
    await admin.save_app_template({"name": "Kiosk", "settings": {"TITLE": "Edited"}}, editor)
    assert state.app_templates["Kiosk"] == {"name": "Kiosk", "settings": {"TITLE": "Edited"}, "session_idle_minutes": -1.0}
    with pytest.raises(HTTPException) as refused:
        await admin.delete_app_template("Kiosk", editor)
    assert refused.value.status_code == 403 and "Kiosk" in state.app_templates
    await admin.delete_app_template("Kiosk", root)
    assert "Kiosk" not in state.app_templates
