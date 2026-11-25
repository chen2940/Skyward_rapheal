"""Pair the original raphael boot image with the recovery's variable font."""

import argparse
from hashlib import sha256
from pathlib import Path
from struct import unpack_from

BOOT_SIZE = 128 * 1024 * 1024
BOOT_SHA256 = "a7577d1df492027894a96c27c03331d0d8b73b20c518709f1fead0023c396ca6"
FONT_SHA256 = "0ddef90648998900175cfdca9a6f087a2544c182f130b0ad4f7e94a03a115e79"


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("stock_boot", "font", "config", "boot_out", "config_out"):
        parser.add_argument(name, type=Path)
    args = parser.parse_args()
    image = args.stock_boot.read_bytes()
    if len(image) != BOOT_SIZE or sha256(image).hexdigest() != BOOT_SHA256:
        parser.error("expected the original V12.5.6.0.RFKCNXM boot.img")
    font = args.font.read_bytes()
    if sha256(font).hexdigest() != FONT_SHA256:
        parser.error("expected the original Xiaomi MiSansVF.ttf")

    footer = len(image) - 64
    magic, major, minor, boot_size, vbmeta, vbmeta_size = unpack_from(
        ">4sIIQQQ", image, footer
    )
    if (magic, major, minor) != (b"AVBf", 1, 0):
        parser.error("unexpected boot AVB footer")
    if not 0 < boot_size <= vbmeta < vbmeta + vbmeta_size <= footer:
        parser.error("invalid boot/vbmeta range")
    if image[vbmeta:vbmeta + 4] != b"AVB0":
        parser.error("invalid boot vbmeta header")
    offset = (vbmeta + vbmeta_size + 4095) // 4096 * 4096
    end = offset + len(font)
    if end > footer or image[offset:end] != bytes(len(font)):
        parser.error("font does not fit the zero padding before the boot AVB footer")

    with args.boot_out.open("xb") as out:
        out.write(memoryview(image)[:offset])
        out.write(font)
        out.write(memoryview(image)[end:])
    config = args.config.read_text(encoding="utf-8")
    with args.config_out.open("x", encoding="utf-8") as out:
        out.write(config)
        out.write(f'\n[display.boot_font]\noffset = {offset}\nsize = {len(font)}\nsha256 = "{FONT_SHA256}"\n')


if __name__ == "__main__":
    main()
