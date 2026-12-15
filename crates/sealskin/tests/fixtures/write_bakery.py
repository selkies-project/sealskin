"""Write what the Python server's Bakery renders, for the Rust server's tests.

`bakery/render.json` pairs recipes (as `BakeRecipe.model_dump()`, every field present) with the
image, family, `portable` and `distro` they were rendered for and what `bakery.render` made of them;
`bakery/scripts.json` holds `join_script` cases, `os-release` texts with `parse_os_release` and
`family_of`, and `bakekits.offers` per family and distribution; `bakery/packages.json` what each
family's index script prints with `parse_index` of it, and searches with `search_index`. Run from the
repository root with the server's Python: `python crates/sealskin/tests/fixtures/write_bakery.py`.
"""

import json
import os
import sys

sys.path.insert(0, os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "..", "..", "..", "server"))

from app import bakekits, bakery  # noqa: E402
from app.models import BakeRecipe  # noqa: E402

HERE = os.path.join(os.path.dirname(os.path.abspath(__file__)), "bakery")
IMAGE = "lscr.io/linuxserver/firefox:latest"
FILES = [{"name": "tool", "hash": "a" * 64, "size": 3}, {"name": "ca.pem", "hash": "b" * 64, "size": 3},
         {"name": "fonts.tar.gz", "hash": "c" * 64, "size": 3}, {"name": "my icon.PNG", "hash": "d" * 64, "size": 3},
         {"name": "two words.txt", "hash": "e" * 64, "size": 3}]


def step(index, kind, **fields):
    return {"id": f"s{index:02d}", "kind": kind, **fields}


def every_kind(family):
    """One recipe with each kind of step, as an administrator would fill them in."""
    steps = [
        step(1, "packages", packages=["vim", " htop ", "vim", "curl"]),
        step(2, "packages", note="Tools & more!", packages=["git"]),
        step(3, "app", options={"app": "chromium"}),
        step(4, "app", options={"app": "firefox", "default": False, "menu": False}),
        step(5, "app", options={"app": "vscode"}),
        step(6, "ppa", options={"ppas": ["ppa:mozillateam/ppa", "deadsnakes/ppa"]}, packages=["python3.13"]),
        step(7, "download", url="https://example.com/tool.tar.gz", dest="/opt/tool", action="extract",
             sha256="ab" * 32),
        step(8, "download", url="https://example.com/bin/thing", dest="/usr/local/bin/", executable=True),
        step(9, "download", url="https://example.com/pkg.deb?x=1", action="install"),
        step(10, "download", url="https://example.com/App.AppImage", dest="/opt/app", action="appimage"),
        step(11, "desktop", options={"name": "My Tool", "command": "/opt/tool/run --flag", "category": "Development",
                                     "terminal": True}, files=["my icon.PNG"]),
        step(12, "desktop", options={"name": "Web <&> \"x\" 'y'", "command": "firefox a&b", "icon": "web",
                                     "sandbox": True}),
        step(13, "files", files=["tool"], dest="/usr/local/bin/tool", executable=True),
        step(14, "files", files=["tool", "two words.txt"], dest="/opt/x", executable=True),
        step(15, "files", files=["fonts.tar.gz"], dest="/opt/fonts", extract=True, note="unpack"),
        step(16, "fonts", options={"packs": ["office", "cjk", "office"]}, files=["fonts.tar.gz"]),
        step(17, "fonts", options={"packs": ["microsoft"], "eula": True}),
        step(18, "certificates", files=["ca.pem"]),
        step(19, "env", env=[{"name": "A", "value": "1"}, {"name": "B_2", "value": 'say "hi" $HOME \\x'}]),
        step(20, "proxy", options={"proxy": "http://proxy:3128", "no_proxy": " .corp, 10.0.0.0/8 ,,x  y",
                                   "pip": "https://pypi.corp/simple", "npm": "https://npm.corp/"}),
        step(21, "proxy", options={"npm": "https://npm.corp/"}),
        step(22, "docker", options={}),
        step(23, "docker", options={"version": "28.5.1", "buildx": False}),
        step(24, "docker", options={"buildx": False, "compose": False}),
        step(25, "devkit", options={"kit": "python"}, packages=["requests", "numpy==2.1"]),
        step(26, "devkit", options={"kit": "node"}, packages=["typescript"]),
        step(27, "devkit", options={"kit": "go"}, packages=["golang.org/x/tools/gopls", "example.com/x@v1"]),
        step(28, "devkit", options={"kit": "java"}),
        step(29, "devkit", options={"kit": "rust"}, packages=["ripgrep"]),
        step(30, "launch", script="firefox --kiosk https://example.com\n\n"),
        step(31, "launch", script="xterm &\r\nsleep 1", options={"placement": "before"}),
        step(32, "startup", script="echo hi\nchown abc /x", options={"name": "Fix Owner"}),
        step(33, "startup", script="#!/bin/sh\nwhile true; do sleep 60; done", options={"mode": "service"}, note="Keeper"),
        step(34, "startup", script="true"),
        step(35, "run", script="# comment\nif [ -d /x ]; then\n  echo yes\nfi\nfor a in 1 2; do\n  echo $a\ndone\n"
             "apt-get update &&\n  apt-get install -y x\ncurl a \\\n  -o b\ncase $x in\n  a) echo a ;;\nesac\n{ echo a; echo b; }\n"),
        step(36, "raw", text="\r\nLABEL a=b\nRUN echo hi \\\n  && echo there\n"),
        step(37, "packages", packages=["ignored"], enabled=False),
    ]
    return {"app_id": "firefox", "family": family, "steps": steps, "files": FILES}


def problems():
    """Steps each of whose fields make no instruction, one problem of `STEP_PROBLEMS` each."""
    steps = [
        step(1, "files", files=["tool"], dest="relative"),
        step(2, "files", dest="/x"),
        step(3, "files", files=["nothing"], dest="/x"),
        step(4, "packages", packages=["a"]),
        step(5, "packages", packages=[" "]),
        step(6, "download", url="ftp://example.com/x"),
        step(7, "download", url="https://example.com/x", sha256="nothex"),
        step(8, "download", url="https://example.com/x", action="appimage", dest="/opt"),
        step(9, "desktop", options={"name": "a\nb", "command": "x"}),
        step(10, "ppa", options={"ppas": ["a\nb"]}, packages=["x"]),
        step(11, "proxy", options={"proxy": "socks5://x"}),
        step(12, "run", script="# only a comment\n"),
        step(13, "packages", packages=["bad name!"]),
        step(14, "fonts", options={}),
        step(15, "fonts", options={"packs": ["microsoft"]}),
        step(16, "fonts", options={"packs": ["microsoft"], "eula": False}),
        step(17, "env", env=[]),
        step(18, "env", env=[{"name": "1BAD", "value": "x"}]),
        step(19, "env", env=[{"name": "OK", "value": "a\nb"}]),
        step(20, "proxy", options={}),
        step(21, "ppa", options={"ppas": []}, packages=["x"]),
        step(22, "ppa", options={"ppas": ["Not/Valid!"]}, packages=["x"]),
        step(23, "ppa", options={"ppas": ["a/b"]}),
        step(24, "app", options={"app": "nothing"}),
        step(25, "app", options={"app": "chrome"}),
        step(26, "desktop", options={"name": "x"}),
        step(27, "desktop", options={"name": "x", "command": "y", "category": "Nope"}),
        step(28, "docker", options={"version": "28.5"}),
        step(29, "devkit", options={"kit": "cobol"}),
        step(30, "devkit", options={"kit": "java"}, packages=["x"]),
        step(31, "devkit", options={"kit": "python"}, packages=["bad name"]),
        step(32, "raw", text="\n \n"),
        step(33, "raw", text="FROM alpine\nRUN x"),
        step(34, "launch", script="  \n\n"),
        step(35, "certificates", files=["ca.pem"]),
        step(36, "fonts", options={"packs": ["unknown"]}),
    ]
    return steps


DOCKERFILES = [
    "ARG BASE_IMAGE\nFROM ${BASE_IMAGE}\nRUN echo hi\n",
    "FROM ${BASE_IMAGE}\nRUN x",
    "RUN echo no from\n",
    "ARG BASE_IMAGE\nFROM golang AS build\nRUN go build\nFROM $BASE_IMAGE\nCOPY --from=build /x /y\nCOPY files/tool files/gone /usr/bin/\n"
    "ADD [\"files/tool\", \"files/missing\", \"/opt/\"]\nRUN --mount=type=cache,target=/x make\nRUN <<EOF\necho\nEOF\n"
    "USER abc\nCMD [\"x\"]\nENTRYPOINT x\nWORKDIR /config/x\nCOPY files/tool /config\n",
    "ARG BASE_IMAGE\nFROM ${BASE_IMAGE} AS base\nFROM base\nUSER root\n",
    "ARG BASE_IMAGE\nFROM alpine\n# comment\nRUN a \\\n  b \\\n",
    "ARG BASE_IMAGE\r\nFROM lscr.io/linuxserver/firefox:latest\r\nUSER 0:0\r\nADD --chmod=755 x /y",
]


def rendered(case):
    recipe = BakeRecipe(**case["recipe"])
    result = bakery.render(recipe, case["image"], case["family"], case["portable"], case["distro"])
    return {
        **case,
        "recipe": recipe.model_dump(),
        "rendered": {"dockerfile": result.dockerfile, "buildargs": result.buildargs, "blocks": result.blocks,
                     "problems": result.problems},
    }


cases = []
for family, distros in (("alpine", [""]), ("arch", [""]), ("debian", ["debian", "ubuntu", "kali", ""]), ("fedora", [""])):
    for distro in distros:
        for portable in (False, True):
            cases.append({"recipe": every_kind(family), "image": IMAGE, "family": "", "portable": portable, "distro": distro})
cases.append({"recipe": {**every_kind(""), "family": ""}, "image": IMAGE, "family": "", "portable": False, "distro": ""})
cases.append({"recipe": {**every_kind(""), "family": ""}, "image": IMAGE, "family": "debian", "portable": False, "distro": "ubuntu"})
for family in ("debian", "alpine", ""):
    cases.append({"recipe": {"app_id": "firefox", "family": family, "steps": problems(), "files": FILES}, "image": IMAGE,
                  "family": "", "portable": False, "distro": ""})
for text in DOCKERFILES:
    cases.append({"recipe": {"app_id": "firefox", "mode": "dockerfile", "dockerfile": text, "files": FILES[:1]},
                  "image": IMAGE, "family": "debian", "portable": False, "distro": ""})

SCRIPTS = [
    "echo a\necho b",
    "if true\nthen\n  echo a\nelse\n  echo b\nfi",
    "x=1 ;\necho $x |\n  cat",
    "while read l; do\necho $l\ndone < f",
    "f() {\n  echo a\n}",
    "(\n cd /x\n)",
    "a \\",
    "trailing &&",
    "  # only\n\n",
    "case a in\n  a) x;;\nesac;\necho done",
]
RELEASES = [
    'NAME="Ubuntu"\nID=ubuntu\nID_LIKE=debian\nVERSION_ID="24.04"\n',
    "ID=alpine\nVERSION_ID=3.22.0\nPRETTY_NAME=\"Alpine Linux v3.22\"\n",
    'ID="rocky"\nID_LIKE="rhel centos fedora"\n',
    "ID=arch\n",
    "ID=cachyos\nID_LIKE=arch\n",
    "ID=nixos\n",
    "# comment\nID='weird \\\"x\nNAME=a b c\nBROKEN\n",
    "ID=Debian\n",
]

os.makedirs(HERE, exist_ok=True)
with open(os.path.join(HERE, "render.json"), "w", encoding="utf-8") as handle:
    json.dump([rendered(case) for case in cases], handle, indent=1)
    handle.write("\n")
with open(os.path.join(HERE, "scripts.json"), "w", encoding="utf-8") as handle:
    json.dump(
        {
            "join_script": [{"script": script, "commands": bakery.join_script(script)} for script in SCRIPTS],
            "os_release": [
                {"text": text, "fields": bakery.parse_os_release(text), "family": bakery.family_of(bakery.parse_os_release(text))}
                for text in RELEASES
            ],
            "offers": [
                {"family": family, "distro": distro, "offers": bakekits.offers(family, distro)}
                for family, distro in (("debian", "ubuntu"), ("debian", "debian"), ("debian", "mint"), ("alpine", ""),
                                       ("arch", ""), ("fedora", ""), ("", ""))
            ],
        },
        handle,
        indent=1,
    )
    handle.write("\n")
INDEXES = {
    "debian": "jq - lightweight and flexible command-line JSON processor\nvim - Vi IMproved - enhanced vi editor\n"
              "vim-tiny - Vi IMproved - enhanced vi editor - compact version\nlibjq1 - lightweight JSON library\n"
              "jq - a second line for jq\nbad name! - refused\nno separator here\n\r\npython3-jq - Python bindings for jq\n"
              "g++ - GNU C++ compiler\x0clibc6:amd64 - GNU C Library\u2028caf\u00e9 - an \u00c9clair of a package\n",
    "alpine": "jq-1.7.1-r0 - A lightweight and flexible command-line JSON processor\nvim-9.1.0-r1 - Improved vi-style text editor\n"
              "py3-foo-2.0_rc1-r3 - foo for Python\nbusybox-1.36.1-r29 - Size optimized toolbox\nodd - not versioned\n",
    "arch": "extra/jq 1.7.1-1 [installed]\n    Command-line JSON processor\ncore/vim 9.1-1\n    Vi Improved, a text editor\n"
            "extra/vim 9.1-2\n    another description\n\tA tab-led line\nmultilib/lib32-glibc 2.40-1\n"
            "    GNU C Library (32-bit)\nlonely\n",
    "fedora": "jq - Command-line JSON processor\nvim-enhanced - A version of the VIM editor which includes recent enhancements\n"
              "vim-minimal - A minimal version of the VIM editor\nperl(Foo::Bar) - not a package name\n",
}
QUERIES = ["jq", "vim", "VI editor", "json proc", "", "   ", "zzz", "\u00e9clair", "lib", "e"]
with open(os.path.join(HERE, "packages.json"), "w", encoding="utf-8") as handle:
    indexes = {family: bakery.parse_index(family, output) for family, output in INDEXES.items()}
    json.dump(
        {
            "indexes": [{"family": family, "output": output, "entries": indexes[family]} for family, output in INDEXES.items()],
            "searches": [
                {"family": family, "query": query, "results": bakery.search_index(indexes[family], query)}
                for family in INDEXES
                for query in QUERIES
            ],
        },
        handle,
        indent=1,
    )
    handle.write("\n")
