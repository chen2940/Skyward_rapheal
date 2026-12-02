#!/usr/bin/env bash
set -euo pipefail

root=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)
profile="$root/devices/local/raphael-skyward-kernel"
official_commit=663db50e195a8a54c8565ac4ab0c6d9ba7d80db0

check_config() {
    local config=$1 required missing=0
    [[ -s "$config" ]] || { echo "No kernel configuration: $config" >&2; return 2; }
    while IFS= read -r required || [[ -n "$required" ]]; do
        [[ -z "$required" || "$required" == '#'* ]] && continue
        if ! grep -Fxq -- "$required" "$config"; then
            printf 'Missing built-in feature: %s\n' "$required"
            missing=1
        fi
    done < "$profile.required"
    return "$missing"
}

usage() {
    echo "Usage: RAPHAEL_KERNEL_DONOR=/path/to/donor-git CROSS_COMPILE=/path/to/aarch64-linux- bash $0 [--baseline] [--config-only] KERNEL_SOURCE NEW_BUILD_DIR" >&2
    echo "       Set RAPHAEL_KERNEL_CLANG=/path/to/clang to keep GCC binutils but use Clang for target code" >&2
    echo "       bash $0 --check-config KERNEL_CONFIG" >&2
    exit 2
}

if [[ ${1:-} == --check-config ]]; then
    [[ $# == 2 ]] || usage
    check_config "$2"
    exit
fi
config_only=false
baseline=false
while [[ ${1:-} == --* ]]; do
    case $1 in
        --config-only) config_only=true ;;
        --baseline) baseline=true ;;
        *) usage ;;
    esac
    shift
done
[[ $# == 2 ]] || usage

official_tree=$(realpath -e -- "$1")
out=$(realpath -m -- "$2")
case "$out/" in
    "$official_tree/"*) echo 'Use an out-of-tree build directory' >&2; exit 2 ;;
esac
[[ "$out" != *[[:space:]]* ]] || { echo 'The build directory cannot contain whitespace' >&2; exit 2; }
[[ $(git -C "$official_tree" rev-parse HEAD) == "$official_commit" ]] || {
    echo "Expected Xiaomi raphael-p-oss commit $official_commit" >&2
    exit 2
}
[[ -z $(git -C "$official_tree" status --porcelain) ]] || {
    echo 'Use a clean checkout of the Xiaomi kernel tree' >&2
    exit 2
}
cross=${CROSS_COMPILE:-aarch64-linux-gnu-}
compiler=$(command -v "${cross}gcc") || { echo "Cross compiler not found: ${cross}gcc" >&2; exit 2; }
cross=$(realpath -s -- "${compiler%gcc}")
compiler_version=$("${cross}gcc" -dumpfullversion -dumpversion)
[[ $compiler_version == 8.* ]] || { echo "Expected a GCC 8 cross toolchain; found $compiler_version" >&2; exit 2; }
kernel_cc=${cross}gcc
compiler_args=()
if [[ -n ${RAPHAEL_KERNEL_CLANG:-} ]]; then
    kernel_cc=$(command -v -- "$RAPHAEL_KERNEL_CLANG") || {
        echo "Clang not found: $RAPHAEL_KERNEL_CLANG" >&2; exit 2;
    }
    kernel_cc=$(realpath -e -- "$kernel_cc")
    clang_version=$("$kernel_cc" --version)
    [[ $clang_version == *'clang version '* ]] || { echo 'RAPHAEL_KERNEL_CLANG must name Clang' >&2; exit 2; }
    compiler_args+=("CLANG_TRIPLE=$(basename -- "$cross")")
    export PATH="$(dirname -- "$cross"):$PATH"
fi
if ! $config_only; then
    dtc=$(command -v "${DTC:-dtc}") || { echo 'Install an overlay-capable dtc, or set DTC to its path' >&2; exit 2; }
    dtc=$(realpath -e -- "$dtc")
    fdtoverlay=$(command -v "${FDTOVERLAY:-$(dirname -- "$dtc")/fdtoverlay}") || {
        echo 'Install fdtoverlay alongside dtc, or set FDTOVERLAY to its path' >&2
        exit 2
    }
    fdtoverlay=$(realpath -e -- "$fdtoverlay")
fi

mkdir -p -- "$(dirname -- "$out")"
mkdir -- "$out"
source_root="$out/kernel-source"
build="$out/build"
git clone --quiet --shared -- "$official_tree" "$source_root"
[[ $(git -C "$source_root" rev-parse HEAD) == "$official_commit" ]]
git -C "$source_root" apply "$profile-gcc.patch"
if ! $baseline; then
    bash "$root/scripts/import-raphael-kernel-drivers.sh" "${RAPHAEL_KERNEL_DONOR:-}" "$source_root" > "$out/DRIVER_SOURCES"
    git -C "$source_root" apply "$profile-drivers.patch"
    git -C "$source_root" apply --unidiff-zero "$profile-driver-compat.patch"
fi
mkdir -- "$build"
export KCONFIG_CONFIG="$build/.config" KBUILD_BUILD_USER=skyward KBUILD_BUILD_HOST=recovery KBUILD_BUILD_VERSION=1
export KBUILD_BUILD_TIMESTAMP=$(git -C "$source_root" show -s --format=%cD "$official_commit")
printf '%s\n' '#include <sys/socket.h>' '#undef PF_MAX' '#define PF_MAX 44' > "$out/host-socket.h"
kernel_make=(make -C "$source_root" "O=$build" ARCH=arm64 "CROSS_COMPILE=$cross" "CC=$kernel_cc" "${compiler_args[@]}"
    "HOSTCFLAGS=-std=gnu11 -O2 -Wall -fcommon -include $out/host-socket.h"
    'CFLAGS_dp_display.o=-std=gnu99 -fgnu89-inline' 'CFLAGS_sde_hdcp_2x.o=-std=gnu99 -fgnu89-inline')
"${kernel_make[@]}" raphael_user_defconfig
(
    cd -- "$build"
    cp -- "$profile.config" skyward.config
    bash "$source_root/scripts/kconfig/merge_config.sh" -m .config skyward.config
)
"${kernel_make[@]}" olddefconfig
if ! check_config "$KCONFIG_CONFIG" > "$out/missing-features.txt"; then
    cat -- "$out/missing-features.txt"
    $baseline || exit 1
    echo 'This is a kernel baseline, not a flashable Skyward recovery.' >&2
fi
printf '%s\n' "$official_commit" > "$out/SOURCE_COMMIT"
"$kernel_cc" --version > "$out/COMPILER"
if [[ ${#compiler_args[@]} != 0 ]]; then
    "${cross}ld" --version >> "$out/COMPILER"
fi
cp -- "$KCONFIG_CONFIG" "$out/kernel.config"
if ! $config_only; then
    "${kernel_make[@]}" -j"${JOBS:-$(nproc)}" Image.gz
    "${kernel_make[@]}" -j"${JOBS:-$(nproc)}" dtbs "DTC_EXT=$dtc" dtbo-y=raphael-sm8150-overlay.dtbo
    "$dtc" --version > "$out/DTC_VERSION"
    boot="$build/arch/arm64/boot"
    base_dtbs=("$boot"/dts/qcom/{sm8150,sm8150-v2,sm8150p,sm8150p-v2}.dtb)
    overlay="$boot/dts/qcom/raphael-sm8150-overlay.dtbo"
    artifacts=("$boot/Image.gz" "${base_dtbs[@]}" "$overlay")
    for artifact in "${artifacts[@]}"; do
        [[ -s "$artifact" ]] || { echo "Missing build output: $artifact" >&2; exit 1; }
    done
    gzip -t -- "$boot/Image.gz"
    for dtb in "${base_dtbs[@]}"; do
        "$fdtoverlay" -i "$dtb" -o "$build/raphael-$(basename -- "$dtb")" "$overlay"
    done
    mkdir -- "$out/artifacts"
    cp -- "${artifacts[@]}" "$out/artifacts/"
    manifest=(kernel.config SOURCE_COMMIT COMPILER DTC_VERSION)
    if ! $baseline; then
        manifest+=(DRIVER_SOURCES)
    fi
    (cd -- "$out" && sha256sum "${manifest[@]}" artifacts/* > SHA256SUMS)
fi
