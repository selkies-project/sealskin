"""Write uploaded pictures and the PNG the Python server keeps of each, for the Rust server's tests.

Each picture under `pictures/` is drawn here in a format an upload may be;
`pngs.json` names, per picture, the length and SHA-256 of what
`logos.to_png(data, 192)` returns for it with this Python's Pillow and zlib;
`checks.json` holds PNG files broken in the ways Pillow's `verify` notices or
passes over (a chunk's checksum, its type, truncation, what follows `IEND`) and
what `branding._inspect` and `logos.to_png` answer for each.
Run from the repository root with the server's Python:
`python crates/sealskin/tests/fixtures/write_pictures.py`.
"""

import base64
import hashlib
import io
import json
import os
import struct
import sys
import zlib

HERE = os.path.join(os.path.dirname(os.path.abspath(__file__)), "pictures")
sys.path.insert(0, os.path.join(os.path.dirname(HERE), "..", "..", "..", "..", "server"))

from PIL import Image  # noqa: E402

from app import branding, logos  # noqa: E402


def drawn(width: int, height: int) -> Image.Image:
    """An RGBA picture with gradients, stripes of partial alpha, and a noisy column."""
    picture = Image.new("RGBA", (width, height))
    pixels = picture.load()
    for y in range(height):
        for x in range(width):
            alpha = (x + y * 2) % 256 if (x // 20) % 2 else 255
            pixels[x, y] = ((x * 7 + y) % 256, (y * 3) % 256, (x * 31 + y * 17) % 256 if x % 17 == 0 else (x ^ y) % 256, alpha)
    return picture


def main() -> None:
    """Write the pictures and what the server keeps of each."""
    os.makedirs(HERE, exist_ok=True)
    base = drawn(241, 139)
    made = {
        "rgba.png": (base, "PNG"),
        "small.png": (drawn(150, 90), "PNG"),
        "palette.png": (base.convert("P", palette=Image.Palette.ADAPTIVE), "PNG"),
        "gray-alpha.png": (base.convert("LA"), "PNG"),
        "rgb.gif": (base.convert("RGB"), "GIF"),
        "rgb.bmp": (base.convert("RGB"), "BMP"),
        "thin.png": (Image.new("RGBA", (1000, 37), (1, 2, 3, 4)), "PNG"),
    }
    kept = {}
    for name, (picture, kind) in made.items():
        buffer = io.BytesIO()
        picture.save(buffer, format=kind)
        with open(os.path.join(HERE, name), "wb") as handle:
            handle.write(buffer.getvalue())
        png = logos.to_png(buffer.getvalue(), 192)
        kept[name] = {"length": len(png), "sha256": hashlib.sha256(png).hexdigest()}
    with open(os.path.join(HERE, "pngs.json"), "w", encoding="utf-8") as handle:
        json.dump(kept, handle, indent=2, sort_keys=True)
        handle.write("\n")
    with open(os.path.join(HERE, "checks.json"), "w", encoding="utf-8") as handle:
        json.dump(checks(), handle, indent=1)
        handle.write("\n")


def chunks(data: bytes) -> list[tuple[bytes, bytes]]:
    """The chunks of a PNG as (type, data)."""
    found, at = [], 8
    while at < len(data):
        (length,) = struct.unpack(">I", data[at : at + 4])
        found.append((data[at + 4 : at + 8], data[at + 8 : at + 8 + length]))
        at += 12 + length
    return found


def assembled(found: list[tuple[bytes, bytes]], broken: int | None = None) -> bytes:
    """A PNG of `found`, the checksum of the chunk at index `broken` off by one bit."""
    out = b"\x89PNG\r\n\x1a\n"
    for index, (kind, data) in enumerate(found):
        crc = zlib.crc32(kind + data) ^ (1 if index == broken else 0)
        out += struct.pack(">I", len(data)) + kind + data + struct.pack(">I", crc)
    return out


def checks() -> list[dict[str, object]]:
    """PNG files broken in the ways Pillow's open and verify notice or pass over, and `branding._inspect`'s answer."""
    buffer = io.BytesIO()
    Image.new("RGBA", (5, 3), (1, 2, 3, 4)).save(buffer, format="PNG")
    plain = buffer.getvalue()
    found = chunks(plain)
    text = (b"tEXt", b"Comment\0hello")
    data = next(data for kind, data in found if kind == b"IDAT")
    split = [found[0], (b"IDAT", data[:5]), (b"IDAT", data[5:]), found[-1]]
    before, after = [found[0], text, *found[1:]], [*found[:-1], text, found[-1]]
    cases = {"plain": plain}
    cases.update({f"checksum of {kind.decode()} off": assembled(found, index) for index, (kind, _) in enumerate(found)})
    cases.update(
        {
            "text before the image data": assembled(before),
            "checksum of a text before the image data off": assembled(before, 1),
            "checksum of a text after the image data off": assembled(after, len(after) - 2),
            "image data in two chunks": assembled(split),
            "checksum of the second image data chunk off": assembled(split, 2),
            "private chunk's checksum off": assembled([found[0], (b"prIv", b"data"), *found[1:]], 1),
            "no IEND": assembled(found[:-1]),
            "bytes after IEND": plain + b"junk",
            "cut in the image data": plain[:-20],
            "cut in IEND's checksum": plain[:-2],
            "chunk type that is no name": assembled([*found[:-1], (b"a-b!", b"x"), found[-1]]),
            "chunk type with an underscore": assembled([*found[:-1], (b"ab_c", b"x"), found[-1]]),
            "length past the end": assembled(found[:-1]) + struct.pack(">I", 1000) + b"tEXtabc",
        }
    )
    answers = []
    for name, picture in cases.items():
        try:
            extension, media_type, width, height = branding._inspect(picture)
            answer = {"kept": [extension, media_type, width, height]}
        except ValueError as exc:
            answer = {"refused": str(exc)}
        try:
            logos.to_png(picture, 192)
            icon = "kept"
        except ValueError:
            icon = "refused"
        answers.append({"name": name, "data": base64.b64encode(picture).decode(), **answer, "icon": icon})
    return answers


if __name__ == "__main__":
    main()
