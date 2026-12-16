"""Write a web client export compressed as each `tarfile` mode `r:*` reads, for the Rust server's tests.

`webclient/client.tar.<kind>` (bz2, xz, and the legacy lzma) holds `selkies-dashboard/index.html` and `selkies-dashboard/app.js`
under `.`, as a pod's `tar -C <path> .` writes them; `files.json` names each file's content. Run
from the repository root with the server's Python:
`python crates/sealskin/tests/fixtures/write_webclient.py`.
"""

import io
import json
import lzma
import os
import tarfile

HERE = os.path.join(os.path.dirname(os.path.abspath(__file__)), "webclient")
FILES = {"selkies-dashboard/index.html": "<html>dashboard</html>\n", "selkies-dashboard/app.js": "console.log(1);\n" * 40}

os.makedirs(HERE, exist_ok=True)
for kind in ("bz2", "xz"):
    with tarfile.open(os.path.join(HERE, f"client.tar.{kind}"), f"w:{kind}") as archive:
        for name, text in FILES.items():
            data = text.encode()
            member = tarfile.TarInfo(f"./{name}")
            member.size, member.mode, member.mtime = len(data), 0o644, 1_700_000_000
            archive.addfile(member, io.BytesIO(data))
# The legacy `.lzma` format, which `tarfile`'s xz reader takes too.
plain = io.BytesIO()
with tarfile.open(fileobj=plain, mode="w") as archive:
    for name, text in FILES.items():
        data = text.encode()
        member = tarfile.TarInfo(f"./{name}")
        member.size, member.mode, member.mtime = len(data), 0o644, 1_700_000_000
        archive.addfile(member, io.BytesIO(data))
with open(os.path.join(HERE, "client.tar.lzma"), "wb") as handle:
    handle.write(lzma.compress(plain.getvalue(), format=lzma.FORMAT_ALONE))
with open(os.path.join(HERE, "files.json"), "w", encoding="utf-8") as handle:
    json.dump(FILES, handle, indent=1)
# Each opens as Python's own reader opens it.
for kind in ("bz2", "xz", "lzma"):
    with tarfile.open(os.path.join(HERE, f"client.tar.{kind}"), "r:*") as archive:
        assert sorted(archive.getnames()) == sorted(f"./{name}" for name in FILES)
