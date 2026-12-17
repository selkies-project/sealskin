"""Write uploaded pictures and the PNG the Python server keeps of each, for the Rust server's tests.

Each picture under `pictures/` is drawn here in a format an upload may be;
`pngs.json` names, per picture (three of them carrying an ICC profile), the
length and SHA-256 of what `logos.to_png(data, 192)` returns for it with this
Python's Pillow and zlib;
`shrunk.json` the same for pictures more than twice the box they are shrunk
to, wide and tall, at a small box; `checks.json` holds PNG files broken in the
ways Pillow's `verify` notices or passes over (a chunk's checksum, its type,
truncation, what follows `IEND`) and what `branding._inspect` and
`logos.to_png` answer for each; `jpegs.json` JPEG files of every layout an
upload comes in and broken ones, with what `logos.to_png` keeps of each (or its
refusal) and `branding._inspect`'s answer; `thumbnails.json` what
`screenshots._shrink` makes of desktop screenshots of three shapes and of
PNGs in the other modes Pillow opens (palette, one bit, sixteen-bit gray and
colour, a transparent colour), or the error it raises.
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

from app import branding, logos, screenshots  # noqa: E402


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
    # An ICC profile Pillow keeps from a PNG, JPEG, or WebP and writes into the PNG it makes.
    profile = bytes(range(256)) * 2 + b"a profile Pillow carries but does not read"
    made.update(
        {
            "icc.png": (base.convert("RGB"), "PNG"),
            "icc.jpg": (base.convert("RGB"), "JPEG"),
            "icc.webp": (base.convert("RGB"), "WEBP"),
        }
    )
    kept = {}
    for name, (picture, kind) in made.items():
        buffer = io.BytesIO()
        picture.save(buffer, format=kind, **({"icc_profile": profile} if name.startswith("icc.") else {}))
        with open(os.path.join(HERE, name), "wb") as handle:
            handle.write(buffer.getvalue())
        png = logos.to_png(buffer.getvalue(), 192)
        kept[name] = {"length": len(png), "sha256": hashlib.sha256(png).hexdigest()}
    with open(os.path.join(HERE, "pngs.json"), "w", encoding="utf-8") as handle:
        json.dump(kept, handle, indent=2, sort_keys=True)
        handle.write("\n")
    shrunk = {}
    for name, (picture, kind, edge) in {
        "wide.png": (drawn(200, 30), "PNG", 48),
        "tall.png": (drawn(25, 300), "PNG", 48),
        "square.gif": (drawn(150, 150).convert("RGB"), "GIF", 32),
    }.items():
        buffer = io.BytesIO()
        picture.save(buffer, format=kind)
        with open(os.path.join(HERE, name), "wb") as handle:
            handle.write(buffer.getvalue())
        png = logos.to_png(buffer.getvalue(), edge)
        shrunk[name] = {"edge": edge, "length": len(png), "sha256": hashlib.sha256(png).hexdigest()}
    with open(os.path.join(HERE, "shrunk.json"), "w", encoding="utf-8") as handle:
        json.dump(shrunk, handle, indent=2, sort_keys=True)
        handle.write("\n")
    with open(os.path.join(HERE, "checks.json"), "w", encoding="utf-8") as handle:
        json.dump(checks(), handle, indent=1)
        handle.write("\n")
    with open(os.path.join(HERE, "jpegs.json"), "w", encoding="utf-8") as handle:
        json.dump(jpegs(), handle, indent=1)
        handle.write("\n")
    thumbnails = {}
    gray16 = Image.new("I;16", (700, 60))
    gray16.putdata([(x * 3 + y * 5) % 320 for y in range(60) for x in range(700)])
    wide16 = Image.new("I;16", (2600, 10))
    trns = drawn(700, 60).convert("RGB").quantize(32).convert("RGB")
    for name, (picture, options) in {
        "screen-wide.png": (drawn(1300, 24).convert("RGB"), {}),
        "screen-alpha.png": (drawn(700, 60), {}),
        "screen-tall.png": (drawn(20, 2700).convert("RGB"), {}),
        "screen-palette.png": (drawn(1300, 24).convert("RGB").quantize(64), {"transparency": 3}),
        "screen-bits.png": (drawn(700, 60).convert("1"), {}),
        "screen-gray16.png": (gray16, {}),
        "screen-gray16-wide.png": (wide16, {}),
        "screen-transparent-color.png": (trns, {"transparency": trns.getpixel((0, 0))}),
        "screen-rgb16.png": (drawn(700, 60).convert("RGB"), {"rgb16": True}),
    }.items():
        buffer = io.BytesIO()
        if options.pop("rgb16", False):
            # Sixteen bits a sample, each low byte unlike its high one; Pillow writes no such PNG.
            data = picture.tobytes()
            rows = b"".join(
                b"\0" + b"".join(bytes([value, (value * 7 + x) % 256]) for x, value in enumerate(data[y * 2100 : (y + 1) * 2100]))
                for y in range(60)
            )
            header = struct.pack(">IIBBBBB", 700, 60, 16, 2, 0, 0, 0)
            buffer.write(assembled([(b"IHDR", header), (b"IDAT", zlib.compress(rows)), (b"IEND", b"")]))
        else:
            picture.save(buffer, format="PNG", **options)
        with open(os.path.join(HERE, name), "wb") as handle:
            handle.write(buffer.getvalue())
        try:
            shrunk = screenshots._shrink(buffer.getvalue())
        except ValueError as exc:
            thumbnails[name] = {"error": str(exc)}
            continue
        jpeg = base64.b64decode(shrunk["image"].split(",", 1)[1])
        thumbnails[name] = {"width": shrunk["width"], "height": shrunk["height"], "sha256": hashlib.sha256(jpeg).hexdigest()}
    with open(os.path.join(HERE, "thumbnails.json"), "w", encoding="utf-8") as handle:
        json.dump(thumbnails, handle, indent=2, sort_keys=True)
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


def jpegs() -> list[dict[str, object]]:
    """JPEG files as uploads come, broken ones, and what `logos.to_png` and `branding._inspect` answer for each."""
    picture = drawn(97, 61).convert("RGB")

    def saved(image: Image.Image, **options: object) -> bytes:
        buffer = io.BytesIO()
        image.save(buffer, format="JPEG", **options)
        return buffer.getvalue()

    exif = Image.Exif()
    exif[0x0112] = 6
    plain = saved(picture, quality=85, subsampling=2)
    progressive = saved(picture, quality=85, progressive=True)
    scan = plain.index(b"\xff\xda")
    flipped = bytearray(plain)
    for at in range(scan + 40, len(plain) - 40, 97):
        flipped[at] ^= 0x10
    cases = {
        "4:4:4": saved(picture, quality=85, subsampling=0),
        "4:2:2": saved(picture, quality=85, subsampling=1),
        "4:2:0": plain,
        "progressive": progressive,
        "optimized": saved(picture, quality=60, optimize=True),
        "grayscale": saved(picture.convert("L"), quality=85),
        "CMYK, Adobe's inverted": saved(picture.convert("CMYK"), quality=85),
        "restart markers": saved(picture, quality=85, restart_marker_blocks=2),
        "EXIF orientation 6, not applied": saved(picture, quality=85, exif=exif),
        "no end of image": plain[:-2],
        "cut in the scan": plain[: scan + 300],
        "progressive, cut before its last scan": progressive[: progressive.rindex(b"\xff\xda")],
        "scan data with flipped bits": bytes(flipped),
        "markers and no scan": plain[:scan],
        "a frame of two components": plain.replace(b"\xff\xc0\x00\x11\x08\x00\x3d\x00\x61\x03", b"\xff\xc0\x00\x11\x08\x00\x3d\x00\x61\x02", 1),
        "a JFIF segment too short": plain[:2] + b"\xff\xe0\x00\x06JFIF" + plain[2:],
        "a header of 65535 by 65535": plain.replace(b"\x00\x3d\x00\x61\x03", b"\xff\xff\xff\xff\x03", 1),
    }
    answers = []
    for name, data in cases.items():
        try:
            extension, media_type, width, height = branding._inspect(data)
            inspected: object = [extension, media_type, width, height]
        except ValueError as exc:
            inspected = str(exc)
        except Image.DecompressionBombError:
            inspected = "a 500"
        try:
            png = logos.to_png(data, 192)
            icon: dict[str, object] = {"length": len(png), "sha256": hashlib.sha256(png).hexdigest()}
        except ValueError as exc:
            icon = {"refused": str(exc)}
        answers.append({"name": name, "data": base64.b64encode(data).decode(), "inspect": inspected, "icon": icon})
    return answers


if __name__ == "__main__":
    main()
