#!/usr/bin/env bash
set -euo pipefail

if (( $# != 1 )); then
    echo "Usage: bash $0 BUILD_OUTPUT_DIR" >&2
    exit 2
fi
out=$(realpath "$1")
root=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)
packer="${CARGO_TARGET_DIR:-$root/target}/release/skyward-pack"
test -x "$packer"

python3 - "$root" "$out" "$packer" <<'PYTHON'
import hashlib
import re
from pathlib import Path
import subprocess
import sys
import tomllib
import zipfile

root, out, packer = map(Path, sys.argv[1:])
image = out / "recovery.img"
with image.open("rb") as source:
    if image.stat().st_size != 64 * 1024 * 1024:
        raise SystemExit("Expected a 64 MiB Raphael recovery image")
    digest = hashlib.file_digest(source, "sha256").hexdigest()
if (out / "SHA256SUMS").read_text().splitlines() != [f"{digest}  recovery.img"]:
    raise SystemExit("Recovery SHA-256 does not match the build output")
config = tomllib.loads(subprocess.check_output([packer, "cat", image, "skyward/device.toml"], text=True, encoding="utf-8"))
if config["device"]["codename"] != "raphael" or config["device"]["ab"] or not config.get("raphael_retrofit"):
    raise SystemExit("Expected a single-slot Raphael retrofit image")
upstream = tomllib.loads((root / "Cargo.toml").read_text(encoding="utf-8"))["workspace"]["package"]["version"]
version = (out / "VERSION").read_text(encoding="utf-8").strip()
if not re.fullmatch(rf"{re.escape(upstream)}\.raphael\.(?:r|test)[1-9][0-9]{{0,9}}", version):
    raise SystemExit("Invalid Raphael build version")
name = f"skyward-v{version}-raphael-dynamic-helium"
asset = out / f"{name}.zip"
with zipfile.ZipFile(asset, "x", compression=zipfile.ZIP_DEFLATED, compresslevel=9) as archive:
    archive.write(image, f"{name}.img")
with asset.open("rb") as source:
    print(f"{hashlib.file_digest(source, 'sha256').hexdigest()}  {asset}")
PYTHON
