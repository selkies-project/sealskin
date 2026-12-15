"""Write the user, administrator, and group files the Python server writes, and what it makes of them.

`records/` becomes a keys and groups directory as `user_manager` writes them,
`records/users.json` the settings each user file was written from, and
`records/effective.json` what `get_effective_settings` and `held` answer for
each user with the groups an identity provider might name. Run from the
repository root with the server's Python: `python crates/sealskin/tests/fixtures/write_records.py`.
"""

import json
import os
import shutil
import sys

HERE = os.path.join(os.path.dirname(os.path.abspath(__file__)), "records")
os.environ["SEALSKIN_KEYS_BASE_PATH"] = os.path.join(HERE, "keys")
os.environ["SEALSKIN_GROUPS_BASE_PATH"] = os.path.join(HERE, "groups")
os.environ["SEALSKIN_SSO_ADMIN_GROUP"] = "/staff"
sys.path.insert(0, os.path.join(os.path.dirname(HERE), "..", "..", "..", "..", "server"))

from app import persistence, user_manager  # noqa: E402

PEM = "-----BEGIN PUBLIC KEY-----\nMIIBIjANBgkqhkiG9w0BAQEFAAOCAQ8AMIIBCgKCAQEAjGNCvR+OSvcEQCnlbhgu\nKwIDAQAB\n-----END PUBLIC KEY-----\n"

USERS = {
    "alice": (PEM, {"active": True, "groups": ["engineers", "night"], "storage_limit": 50, "pools": ["east"],
                    "application_key_clients": ["chrome", "android", "ios"], "proot_catalog": None}),
    "bob": ("", {"active": True, "group": "engineers", "auth": {"via": "oidc", "subject": "b-1"},
                 "provider_groups": ["/support"], "approved": False, "web_sign_in": {"until": 1797327049.5}}),
    "carol": ("", {"active": True, "approved": False, "provider_groups": []}),
    "dave": (PEM, {"active": False, "admin": False, "session_cpus": 2.5, "collaboration_profile": "quiet",
                   "allowance_hours": 10, "allowance_period": "week", "pools_denied": ["west"], "note": "café"}),
}
GROUPS = {
    "engineers": {"gpu": False, "storage_limit": 20, "session_limit": 3, "pools": ["gpu"], "pools_denied": ["east"],
                  "proot_catalog": "tools", "application_key_clients": ["chrome", "firefox", "android"],
                  "allowance_hours": 5, "allowance_period": "day"},
    "night": {"harden_container": True, "storage_limit": -1, "collaboration_profile": "loud", "session_hours": 8.5},
    "support": {"sso_groups": ["support", "/helpdesk"], "vpn": False, "admin": True},
}
PROVIDER_GROUPS = [None, [], ["support"], ["/staff"], ["helpdesk", "night"]]


def main() -> None:
    """Write the files, then what the server makes of them."""
    for directory in ("keys", "groups"):
        shutil.rmtree(os.path.join(HERE, directory), ignore_errors=True)
    os.makedirs(os.path.join(HERE, "keys", "admins"))
    persistence.write_bytes(os.path.join(HERE, "keys", "admins", "root"), PEM.encode())
    for name, (key, values) in USERS.items():
        user_manager.write_user_file(name, key, values)
    for name, values in GROUPS.items():
        persistence.write_yaml_sync(os.path.join(HERE, "groups", name), values)
    user_manager.load_users_and_groups()
    effective = {
        name: [
            {
                "provider_groups": groups,
                "effective": user_manager.get_effective_settings(name, groups),
                "held": user_manager.held(name, groups),
                "groups": user_manager.groups_of(name, groups),
            }
            for groups in PROVIDER_GROUPS
        ]
        for name in [*USERS, "root", "admin", "nobody"]
    }
    with open(os.path.join(HERE, "users.json"), "w", encoding="utf-8") as handle:
        json.dump({name: {"public_key": key, "settings": values} for name, (key, values) in USERS.items()}, handle, indent=1, ensure_ascii=False)
        handle.write("\n")
    with open(os.path.join(HERE, "effective.json"), "w", encoding="utf-8") as handle:
        json.dump(effective, handle, indent=1, ensure_ascii=False)
        handle.write("\n")


if __name__ == "__main__":
    main()
