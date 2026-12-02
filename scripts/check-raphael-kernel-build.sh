#!/usr/bin/env bash
set -euo pipefail

if (( $# != 1 )); then
    echo "Usage: bash $0 KERNEL_BUILD_DIR" >&2
    exit 2
fi
root=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)
kernel=$(realpath -e -- "$1")
fdtget=${FDTGET:-fdtget}

[[ -s "$kernel/DRIVER_SOURCES" && -f "$kernel/missing-features.txt" && ! -s "$kernel/missing-features.txt" ]] || {
    echo 'Expected a complete Skyward kernel build, not the baseline' >&2
    exit 1
}
bash "$root/scripts/build-raphael-kernel.sh" --check-config "$kernel/kernel.config"
(cd -- "$kernel" && sha256sum --strict -c SHA256SUMS)
artifacts="$kernel/artifacts"
gzip -t -- "$artifacts/Image.gz"
[[ $("$fdtget" -t x "$artifacts/sm8150-v2.dtb" / qcom,msm-id) == '153 20000' ]] || {
    echo 'Incorrect MSM ID in the Raphael base DTB' >&2
    exit 1
}
[[ $("$fdtget" -t x "$artifacts/raphael-sm8150-overlay.dtbo" / qcom,board-id) == '28 0' ]] || {
    echo 'Incorrect board ID in the Raphael DT overlay' >&2
    exit 1
}
