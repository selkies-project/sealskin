"""Write the brand's pages and palettes as the Python server dresses them, for the Rust server's tests.

`palettes.json` pairs accent colors with the rule `branding.accent_css`
derives; `pages.json` pairs records (a `Branding` and a picture or none) with
the page `branding.brand_page` returns for each brand id of it. Run from the
repository root with the server's Python:
`python crates/sealskin/tests/fixtures/write_branding.py`.
"""

import base64
import json
import os
import sys
import tempfile

HERE = os.path.join(os.path.dirname(os.path.abspath(__file__)), "branding")
sys.path.insert(0, os.path.join(os.path.dirname(HERE), "..", "..", "..", "..", "server"))

from app import branding  # noqa: E402
from app.models import Branding  # noqa: E402
from app.settings import settings  # noqa: E402

PAGE = (
    '<!DOCTYPE html><html><head><title>SealSkin home</title><link rel="icon" href="/ui/icons/icon128.png"></head>'
    '<body><a class="project-link"><img class="rail-logo" src="icons/icon128.png" alt="SealSkin"></a>'
    '<span class="wordmark">SealSkin</span><h1 class="x">SealSkin</h1><p>SealSkin</p></body></html>'
)
ACCENTS = ["#8b7cf6", "#FF8800", "#00aa55", "#000000", "#ffffff", "#808080", "#7f7f7f", "#123456", "#fedcba", "#0a0b0c", "#336699", "#aa3300", "#e04fb0"]
RECORDS = [
    {},
    {"name": "Acme Desk", "logo_link": "", "accent": "#336699"},
    {"name": "Café <Ünïcode> & 'quotes' \"dq\" ✓ 🦭", "accent": "#FFEE00", "apps": [{"client": "ios", "enabled": False}]},
    {"name": "Acme", "variants": [{"id": "school", "label": "School", "hosts": ["portal.school.example"], "name": "Campus <Desk>", "accent": "#00aa55"}]},
]
LOGO = os.path.join(os.path.dirname(HERE), "..", "..", "..", "..", "tests", "parity", "fixtures", "logo.png")


def main() -> None:
    os.makedirs(HERE, exist_ok=True)
    palettes = {accent: branding.accent_css(accent) for accent in ACCENTS}
    with open(os.path.join(HERE, "palettes.json"), "w", encoding="utf-8") as handle:
        json.dump(palettes, handle, indent=1, ensure_ascii=False)
    with open(LOGO, "rb") as handle:
        logo = base64.b64encode(handle.read()).decode()
    pages = []
    with tempfile.TemporaryDirectory() as directory:
        settings.branding_path = directory
        for record in RECORDS:
            for with_logo in (False, True):
                branding.reset()
                branding.save(Branding.model_validate(record))
                if with_logo:
                    branding.save_image("logo", logo)
                for brand in ["", *(variant["id"] for variant in record.get("variants", []))]:
                    pages.append({"record": record, "logo": with_logo, "brand": brand, "page": branding.brand_page(PAGE, brand)})
    with open(os.path.join(HERE, "pages.json"), "w", encoding="utf-8") as handle:
        json.dump({"page": PAGE, "cases": pages}, handle, indent=1, ensure_ascii=False)


if __name__ == "__main__":
    main()
