#!/usr/bin/env bash
set -euo pipefail

if (( $# != 3 )); then
    echo "Usage: bash $0 KERNEL_BUILD_DIR TEST33_REFERENCE_IMG OUTPUT_IMG" >&2
    exit 2
fi
root=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)
kernel=$(realpath -e -- "$1")
reference=$(realpath -e -- "$2")
out=$(realpath -m -- "$3")
packer=${SKYWARD_PACK:-${CARGO_TARGET_DIR:-$root/target}/release/skyward-pack}
bash "$root/scripts/check-raphael-kernel-build.sh" "$kernel"
"$packer" raphael-kernel --reference "$reference" --artifacts "$kernel/artifacts" --out "$out"
sha256sum -- "$out"
