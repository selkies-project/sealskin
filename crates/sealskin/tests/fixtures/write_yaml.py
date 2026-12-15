"""Write the YAML the Python server writes, for the Rust server's tests to hold its own to.

Each case is a document as JSON (`<name>.json`, its order kept) beside what
`persistence.dump_yaml` writes of it (`<name>.yml`) and what the user files'
`yaml.safe_dump` without `allow_unicode` writes (`<name>.ascii.yml`);
`floats.json` pairs floats with the text PyYAML gives each. Run from the
repository root with the server's Python: `python crates/sealskin/tests/fixtures/write_yaml.py`.
"""

import json
import os
import sys

import yaml

HERE = os.path.join(os.path.dirname(os.path.abspath(__file__)), "yaml")
sys.path.insert(0, os.path.join(os.path.dirname(HERE), "..", "..", "..", "..", "server"))

from app.persistence import dump_yaml  # noqa: E402

PEM = "-----BEGIN PUBLIC KEY-----\n" + "\n".join("MIIBIjANBgkqhkiG9w0BAQEFAAOCAQ8AMIIBCgKCAQEAjGNCvR+OSvcEQCnlbhgu" for _ in range(6)) + "\nKwIDAQAB\n-----END PUBLIC KEY-----\n"
WORDS = "the quick brown fox jumps over the lazy dog and keeps running far beyond the edge of the line"

CASES = {
    "records": {
        "keys": {
            "e0ce01ca91a74b53": {
                "user": "admin",
                "name": "first start",
                "hash": "2b0628453bd4f21f091c173e84052e731321b95180d3106008a94682ff1f68d0",
                "created": 1797327049.581989,
                "expires": None,
                "last_used": None,
                "client": "",
            }
        }
    },
    "node": {
        "id": "parity",
        "public_key": PEM,
        "peer_cert": PEM + PEM,
        "address": "localhost:40701",
        "public_url": "https://localhost:46697",
        "session_domain": "",
        "roles": ["frontend", "runtime"],
        "version": "0.5.3",
        "max_sessions": 0,
        "approved": True,
        "joined_at": 1797327049.5835228,
    },
    "stores": [{"name": "SealSkin Apps", "url": "http://127.0.0.1:36997/store/apps.yml"}],
    "nesting": {
        "empty_list": [],
        "empty_map": {},
        "lists": [[1, 2], [], [[3]], {}, {"a": [1, {"b": []}]}],
        "maps": [{"x": 1, "y": {"z": None}}, {"only": [True, False]}],
        "deep": {"one": {"two": {"three": ["four", {"five": 5}]}}},
    },
    "scalars": {
        "ambiguous": ["yes", "No", "ON", "off", "true", "False", "null", "Null", "~", "", "123", "-7", "0x1F", "0o7", "017",
                      "1_000", "1.5", ".5", "1e5", "1.0e+5", ".inf", ".NaN", "2026-01-01", "2026-1-1 10:00:00", "12:30",
                      "1:20:30.5", "<<", "=", "!", "&", "*", "y", "n", "yes\n"],
        "indicators": ["- x", "-x", "x -", "? q", "?q", ": c", ":c", "a: b", "a:b", "#c", "a #b", "a#b", "[x]", "x]", "{x}",
                       "x,y", "&a", "*a", "!t", "|", ">", "'q'", '"q"', "%p", "@at", "`t", "---", "--- x", "...", "...x",
                       "a ,b", "x?", "x:"],
        "whitespace": [" lead", "trail ", "two  spaces", "tab\there", "line\nbreak", "end\n", "\nstart", "a\n\nb", "a \nb",
                       "a\n b", "crlf\r\nx", " sep", "nel\x85x"],
        "quotes": ["it's", "'", "''", 'say "hi"', "back\\slash", "mix 'a' \"b\""],
        "unicode": ["café", "naïve ✓", "日本語", "emoji 😀", "﻿bom", " nbsp", "\x07bell", "\x1besc", "\x00nul",
                    "퟿", "\x7f", "\x9f"],
        "long": [WORDS, WORDS + " " + WORDS, "x" * 120, "a: " + WORDS, WORDS + "\n" + WORDS, "it's " + WORDS,
                 " " + WORDS, "\x07" + WORDS + " " + WORDS, "é" * 30 + " " + WORDS],
        "numbers": [0, -1, 9007199254740993, 1.5, -0.0, 100.0, 1e16, 1.5e-05],
        "flags": [True, False, None],
    },
    "keys": {
        "a: b": 1,
        "yes": 2,
        "": 3,
        "multi\nline": 4,
        "k" * 130: 5,
        "naïve": 6,
        "it's": 7,
        "- dash": 8,
        "x" * 127: 9,
    },
    "root_list": ["a", "b"],
    "root_scalar": "plain words",
    "root_quoted": "yes",
    "root_empty": {},
}

FLOATS = [0.0, -0.0, 1.0, 0.1, 1.5, 100.0, 123.456, 1e15, 1e16, 1.234e17, 1e-4, 1e-5, 1.5e-5, 5e-324, 1.7976931348623157e308,
          2.5e-7, 1797327049.581989, 0.30000000000000004, 12345678901234567.0, -3.25e-10]


def main() -> None:
    """Write every case and the floats."""
    for name, document in CASES.items():
        with open(os.path.join(HERE, f"{name}.json"), "w", encoding="utf-8") as handle:
            json.dump(document, handle, ensure_ascii=False, indent=1)
            handle.write("\n")
        with open(os.path.join(HERE, f"{name}.yml"), "w", encoding="utf-8", newline="") as handle:
            handle.write(dump_yaml(document))
        with open(os.path.join(HERE, f"{name}.ascii.yml"), "w", encoding="utf-8", newline="") as handle:
            handle.write(yaml.safe_dump(document, default_flow_style=False, sort_keys=False))
    with open(os.path.join(HERE, "floats.json"), "w", encoding="utf-8") as handle:
        json.dump([[value, yaml.safe_dump(value)] for value in FLOATS], handle, indent=1)
        handle.write("\n")


if __name__ == "__main__":
    main()
