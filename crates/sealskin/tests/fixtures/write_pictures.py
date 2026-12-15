"""Write uploaded pictures and the PNG the Python server keeps of each, for the Rust server's tests.

Each picture under `pictures/` is drawn here in a format an upload may be;
`pngs.json` names, per picture, the length and SHA-256 of what
`logos.to_png(data, 192)` returns for it with this Python's Pillow and zlib.
Run from the repository root with the server's Python:
`python crates/sealskin/tests/fixtures/write_pictures.py`.
"""

import hashlib
import io
import json
import os
import sys

HERE = os.path.join(os.path.dirname(os.path.abspath(__file__)), "pictures")
sys.path.insert(0, os.path.join(os.path.dirname(HERE), "..", "..", "..", "..", "server"))

from PIL import Image  # noqa: E402

from app import logos  # noqa: E402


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


if __name__ == "__main__":
    main()
