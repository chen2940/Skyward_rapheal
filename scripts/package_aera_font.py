"""Build an unsigned AERA theme extension from a single TTF or OTF font."""

import argparse
from hashlib import sha256
import json
from pathlib import Path
import re
from struct import unpack_from
from tempfile import NamedTemporaryFile
from unicodedata import category
from zipfile import ZipFile, ZipInfo


ROOT = Path(__file__).resolve().parents[1]
OUTPUT_DIR = ROOT / "target/aera-plugins"
FONT_LIMIT = 32 << 20


def font_member(font):
    signature = font[:4]
    if signature in (b"\x00\x01\x00\x00", b"true"):
        member = "font.ttf"
    elif signature == b"OTTO":
        member = "font.otf"
    else:
        raise ValueError("expected a standalone TrueType or OpenType font (.ttf or .otf)")

    if len(font) < 12:
        raise ValueError("truncated font header")
    table_count, = unpack_from(">H", font, 4)
    directory_end = 12 + table_count * 16
    if directory_end > len(font):
        raise ValueError("truncated font table directory")

    tables = {}
    for record in range(12, directory_end, 16):
        tag, _, offset, length = unpack_from(">4sIII", font, record)
        if tag in tables or offset + length > len(font) or (length and offset < directory_end):
            raise ValueError(f"invalid font table {tag!r}")
        tables[tag] = length

    for tag, minimum in ((b"head", 54), (b"hhea", 36), (b"maxp", 6), (b"name", 6), (b"cmap", 4)):
        if tables.get(tag, 0) < minimum:
            raise ValueError(f"missing or incomplete font table {tag.decode('ascii')}")
    return member


def validate_label(value, field, limit, allow_newlines=False):
    if not value.strip() or len(value.encode("utf-8")) > limit:
        raise ValueError(f"{field} must be non-blank and at most {limit} UTF-8 bytes")
    if any(category(char) == "Cc" and not (allow_newlines and char == "\n") for char in value):
        raise ValueError(f"{field} contains an unsupported control character")


def build_package(font_path, output, *, plugin_id, name, version="1.0.0", description="",
                  family=None, expected_sha256=None):
    if not re.fullmatch(r"[a-z0-9][a-z0-9.-]{0,62}[a-z0-9]", plugin_id):
        raise ValueError("plugin ID must be 2–64 lowercase ASCII letters, digits, dots or hyphens, "
                         "with a letter or digit at each end")
    validate_label(name, "name", 192)
    validate_label(version, "version", 64)
    if description:
        validate_label(description, "description", 512, allow_newlines=True)
    if family is not None:
        validate_label(family, "font family", 64)
    if font_path.resolve() == output.resolve():
        raise ValueError("output must differ from the input font")

    if not font_path.is_file():
        raise ValueError(f"font is not a regular file: {font_path}")
    with font_path.open("rb") as source:
        font = source.read(FONT_LIMIT + 1)
    if len(font) > FONT_LIMIT:
        raise ValueError("font exceeds the AERA limit of 32 MiB")
    digest = sha256(font).hexdigest()
    if expected_sha256 is not None and digest != expected_sha256:
        raise ValueError("expected the original, complete Xiaomi MiSansVF.ttf used by Skyward")
    payload = font_member(font)

    manifest = {
        "schema": 1,
        "id": plugin_id,
        "name": name,
        "version": version,
        "description": description,
        "type": "theme-extension",
        "entry": "font",
    }
    if family is not None:
        manifest["font_family"] = family
    manifest.update({
        "min_host_api": 2,
        "protocol_version": 1,
        "icon": "font",
        "permissions": [],
        "payload": payload,
        "payload_size": len(font),
        "payload_sha256": digest,
    })

    output.parent.mkdir(parents=True, exist_ok=True)
    temporary = NamedTemporaryFile(dir=output.parent, prefix=".aera-font-", delete=False)
    temporary_path = Path(temporary.name)
    try:
        with temporary, ZipFile(temporary, "w") as package:
            package.writestr(ZipInfo("plugin.json"), json.dumps(manifest, indent=2) + "\n")
            package.writestr(ZipInfo(payload), font)
        temporary_path.replace(output)
    finally:
        temporary_path.unlink(missing_ok=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--font", required=True, type=Path, help="source TTF or OTF file")
    parser.add_argument("--id", required=True, help="stable lowercase plugin ID, for example font-example")
    parser.add_argument("--name", help="display name (default: source filename without extension)")
    parser.add_argument("--version", default="1.0.0", help="plugin version (default: 1.0.0)")
    parser.add_argument("--description", default="", help="description shown in Recovery")
    parser.add_argument("--family", help="font family shown in Recovery")
    parser.add_argument("--out", type=Path, help="output .aerap file (default: target/aera-plugins/<id>.aerap)")
    args = parser.parse_args()
    output = args.out if args.out is not None else OUTPUT_DIR / f"{args.id}.aerap"
    if output.suffix.lower() != ".aerap":
        parser.error("output must have an .aerap extension")
    try:
        build_package(
            args.font, output, plugin_id=args.id, version=args.version,
            name=args.name if args.name is not None else args.font.stem,
            description=args.description, family=args.family,
        )
    except (OSError, ValueError) as error:
        parser.error(str(error))
    print(output)


if __name__ == "__main__":
    main()
