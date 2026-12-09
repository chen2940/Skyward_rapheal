#!/usr/bin/env bash
set -euo pipefail

repo=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)
revision=c50effadd8f6cfc012f1af15daf05967a90dbe91
config_only=false
if [[ ${1:-} == --config-only ]]; then
    config_only=true
    shift
fi
if (( $# != 2 )); then
    echo "Usage: LLVM_BIN=/path/to/llvm/bin $0 [--config-only] HELIUM_SOURCE NEW_OUTPUT_DIR" >&2
    exit 2
fi
source_tree=$(realpath -e -- "$1")
output=$(realpath -m -- "$2")
[[ $(git -C "$source_tree" rev-parse HEAD) == "$revision" && -z $(git -C "$source_tree" status --porcelain) ]] || {
    echo "Use a clean HeliumStudio checkout at $revision" >&2
    exit 2
}
case "$output/" in
    "$source_tree/"*) echo 'Use an out-of-tree output directory' >&2; exit 2 ;;
esac
[[ "$source_tree$output" != *[[:space:]]* ]] || { echo 'Use kernel paths without spaces' >&2; exit 2; }
export PATH="$(realpath -e -- "${LLVM_BIN:?Set LLVM_BIN to the Linux LLVM toolchain directory}"):$PATH"
command -v clang ld.lld llvm-ar >/dev/null
mkdir -p -- "$output"
export KCONFIG_CONFIG="$output/.config"
kernel_make=(make -C "$source_tree" "KBUILD_OUTPUT=$output" ARCH=arm64 LLVM=1 LLVM_IAS=1)
if [[ -n ${HOST_OPENSSL:-} ]]; then
    ssl=$(realpath -e -- "$HOST_OPENSSL")
    host_arch=$(gcc -print-multiarch)
    kernel_make+=("HOSTCFLAGS=-O2 -I$ssl/include -I$ssl/include/$host_arch"
        "HOSTLDFLAGS=-L$ssl/lib/$host_arch")
fi
"${kernel_make[@]}" raphael_defconfig
[[ -s "$KCONFIG_CONFIG" ]] || { echo 'Missing Raphael defconfig output' >&2; exit 1; }
fragment="$repo/devices/local/raphael-helium-webview.config"
KCONFIG_CONFIG="$output/.config" bash "$source_tree/scripts/kconfig/merge_config.sh" \
    -m -O "$output" "$output/.config" "$fragment"
"${kernel_make[@]}" olddefconfig
while IFS= read -r setting; do
    grep -Fxq -- "$setting" "$output/.config" || { printf 'Missing required feature: %s\n' "$setting" >&2; exit 1; }
done < "$fragment"
for driver in CONFIG_QCA_CLD_WLAN CONFIG_SCSI_UFS_QCOM CONFIG_TOUCHSCREEN_GOODIX_GTX8 CONFIG_F2FS_FS CONFIG_EROFS_FS; do
    grep -Fxq "$driver=y" "$output/.config" || { printf 'Missing built-in Raphael feature: %s\n' "$driver" >&2; exit 1; }
done
cp -- "$output/.config" "$output/kernel.config"
printf '%s\n' "$revision" > "$output/SOURCE_COMMIT"
clang --version > "$output/COMPILER"
if ! $config_only; then
    command -v cpio >/dev/null || { echo 'Install host cpio before compiling the kernel' >&2; exit 1; }
    legacy_ice_patch="$repo/devices/local/raphael-helium-legacy-ice.patch"
    git -C "$source_tree" apply --check "$legacy_ice_patch"
    git -C "$source_tree" apply "$legacy_ice_patch"
    trap 'git -C "$source_tree" apply -R "$legacy_ice_patch"' EXIT
    "${kernel_make[@]}" -j"${JOBS:-$(nproc)}" Image.gz dtbs
    boot="$output/arch/arm64/boot"
    mkdir -p -- "$output/artifacts"
    cp -- "$boot/Image.gz" "$boot/dts/qcom/sm8150-v2.dtb" "$boot/dts/qcom/raphael-sm8150-overlay.dtbo" "$output/artifacts/"
    cp -- "$legacy_ice_patch" "$output/LEGACY_ICE.patch"
    bash "$repo/scripts/check-raphael-helium-kernel.sh" --unsealed "$output"
    (cd "$output" && sha256sum SOURCE_COMMIT COMPILER kernel.config LEGACY_ICE.patch artifacts/* > SHA256SUMS)
fi
