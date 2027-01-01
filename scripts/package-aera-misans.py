"""Build a local unsigned AERA font extension from the original MiSans VF."""

import argparse
from pathlib import Path

from package_aera_font import OUTPUT_DIR, ROOT, build_package

FONT_SHA256 = "0ddef90648998900175cfdca9a6f087a2544c182f130b0ad4f7e94a03a115e79"


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--font", type=Path, default=ROOT / "resources/fonts/MiSansVF.ttf")
    parser.add_argument("--out", type=Path, default=OUTPUT_DIR / "MiSans-VF-1.0.0.aerap")
    args = parser.parse_args()
    try:
        build_package(
            args.font, args.out, plugin_id="font-misans-vf", name="MiSans VF", family="MiSans",
            description="Original Xiaomi MiSans variable font, without subsetting.",
            expected_sha256=FONT_SHA256,
        )
    except (OSError, ValueError) as error:
        parser.error(str(error))
    print(args.out)


if __name__ == "__main__":
    main()
