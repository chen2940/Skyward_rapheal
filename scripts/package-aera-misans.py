"""Build a local unsigned AERA font extension from the original MiSans VF."""

import argparse
from hashlib import sha256
import json
from pathlib import Path
from zipfile import ZipFile, ZipInfo


ROOT = Path(__file__).resolve().parents[1]
FONT_SHA256 = "0ddef90648998900175cfdca9a6f087a2544c182f130b0ad4f7e94a03a115e79"


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--font", type=Path, default=ROOT / "resources/fonts/MiSansVF.ttf")
    parser.add_argument("--out", type=Path, default=ROOT / "target/aera-plugins/MiSans-VF-1.0.0.aerap")
    args = parser.parse_args()
    font = args.font.read_bytes()
    if sha256(font).hexdigest() != FONT_SHA256:
        parser.error("expected the original, complete Xiaomi MiSansVF.ttf used by Skyward")

    manifest = {
        "schema": 1,
        "id": "font-misans-vf",
        "name": "MiSans VF",
        "version": "1.0.0",
        "description": "Original Xiaomi MiSans variable font, without subsetting.",
        "type": "theme-extension",
        "entry": "font",
        "font_family": "MiSans",
        "min_host_api": 2,
        "protocol_version": 1,
        "icon": "font",
        "permissions": [],
        "payload": "font.ttf",
        "payload_size": len(font),
        "payload_sha256": FONT_SHA256,
    }
    args.out.parent.mkdir(parents=True, exist_ok=True)
    with ZipFile(args.out, "w") as package:
        package.writestr(ZipInfo("plugin.json"), json.dumps(manifest, indent=2) + "\n")
        package.writestr(ZipInfo("font.ttf"), font)
    print(args.out)


if __name__ == "__main__":
    main()
