#!/usr/bin/env bash
set -euo pipefail

dynamic=false
stock_reference=
kernel_build=
kernel_flavor=official
if [[ ${1:-} == --dual ]]; then
    if (( $# < 3 )); then
        echo 'Use --dual STOCK_RECOVERY_IMG HELIUM_BASE_IMG [NEW_OUTPUT_DIR]' >&2
        exit 2
    fi
    dynamic=true
    stock_reference=$(realpath -e -- "$2")
    shift 2
elif [[ ${1:-} == --dynamic ]]; then
    dynamic=true
    shift
fi
if [[ ${1:-} == --official-kernel || ${1:-} == --helium-kernel ]]; then
    if ! $dynamic || (( $# < 3 )); then
        echo 'Use --dynamic or --dual before a kernel override' >&2
        exit 2
    fi
    if [[ $1 == --helium-kernel ]]; then kernel_flavor=helium; fi
    kernel_build=$(realpath -e -- "$2")
    shift 2
fi
if (( $# < 1 || $# > 2 )); then
    echo "Usage: bash $0 [--dynamic | --dual STOCK_RECOVERY_IMG] [--official-kernel KERNEL_BUILD_DIR | --helium-kernel KERNEL_BUILD_DIR] RECOVERY_BASE_IMG [NEW_OUTPUT_DIR]" >&2
    exit 2
fi
stock=$(realpath "$1")
root=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)
profile=devices/local/raphael.toml
default_out=raphael-V12.5.6.0.RFKCNXM-split
unset SKYWARD_BUILD_VERSION
base_hash=4f75a633c527229d5b71603429880a595bbdb1b90ebb2eb5f94f834dd0a2a90d
if $dynamic; then
    profile=devices/local/raphael-dynamic.toml
    revision=${SKYWARD_RAPHAEL_BUILD:-}
    if [[ ! "$revision" =~ ^(r|test)[1-9][0-9]{0,9}$ ]]; then
        echo 'Set SKYWARD_RAPHAEL_BUILD to a numbered revision, for example test18 or r1' >&2
        exit 2
    fi
    upstream=$(python3 -c 'import sys,tomllib; print(tomllib.load(open(sys.argv[1], "rb"))["workspace"]["package"]["version"])' "$root/Cargo.toml")
    export SKYWARD_BUILD_VERSION="${upstream}.raphael.$revision"
    if [[ "$SKYWARD_BUILD_VERSION" == '0.5.2.raphael.r71' ]]; then
        export SKYWARD_BUILD_VERSION=0.5.2.raphael.r7.1
    fi
    default_out="raphael-dynamic-$revision"
    if [[ -n "$stock_reference" ]]; then
        default_out="raphael-dual-$revision"
    fi
    base_hash=4161f9f59b510d5dac34d1e21138e9f904aab0f9ad4b86664ff908ec8e84b8bf
fi
out=$(realpath -m "${2:-$root/target/$default_out}")
if [[ -e "$out" ]]; then
    echo "Output directory already exists: $out" >&2
    exit 1
fi
stock_boot="$(dirname -- "$stock")/boot.img"
build_dir=$(realpath -m "${CARGO_TARGET_DIR:-$root/target}")
export CARGO_TARGET_DIR="$build_dir"
printf '%s  %s\n' "$base_hash" "$stock" | sha256sum -c -
if [[ -n "$kernel_build" ]]; then
    if [[ $kernel_flavor == helium ]]; then
        [[ "$revision" == test* ]] || { echo 'Helium kernel images are test-only' >&2; exit 2; }
        bash "$root/scripts/check-raphael-helium-kernel.sh" "$kernel_build"
    else
        bash "$root/scripts/check-raphael-kernel-build.sh" "$kernel_build"
    fi
fi

cd -- "$root"
for helper in crates/skyward/src/raphael_{keys,radio}.sh; do
    if LC_ALL=C grep -q $'\r' "$helper"; then
        printf 'Expected LF line endings in embedded Android shell script: %s\n' "$helper" >&2
        exit 1
    fi
    bash -n "$helper"
done
font_dir="$build_dir/raphael-font"
mkdir -p -- "$font_dir" "$(dirname -- "$out")"
font_source=https://hyperos.mi.com/font-download/MiSans.zip
font_hash=9c120f0a849bc0aa5048daae2a3c0f6eecd828b5b33fce682a9622833f5feea6
font="$font_dir/MiSans-Regular.ttf"
check_font() {
    [[ -f "$1" ]] && printf '%s  %s\n' "$font_hash" "$1" | sha256sum --status -c -
}
if ! check_font "$font"; then
    tmp_dir=$(mktemp -d "$font_dir/official.XXXXXXXX")
    clean_font() {
        rm -f -- "$tmp_dir/MiSans.zip" "$tmp_dir/MiSans-Regular.ttf"
        rmdir -- "$tmp_dir"
    }
    trap clean_font EXIT
    curl -fLsS --connect-timeout 15 --max-time 120 --retry 2 "$font_source" -o "$tmp_dir/MiSans.zip"
    unzip -p "$tmp_dir/MiSans.zip" 'MiSans/ttf/MiSans-Regular.ttf' > "$tmp_dir/MiSans-Regular.ttf"
    if ! check_font "$tmp_dir/MiSans-Regular.ttf"; then
        echo "Unexpected SHA-256 for MiSans-Regular.ttf from Xiaomi" >&2
        exit 1
    fi
    mv -- "$tmp_dir/MiSans-Regular.ttf" "$font"
    clean_font
    trap - EXIT
fi

stage=$(mktemp -d "$(dirname -- "$out")/.raphael.XXXXXXXX")
clean_stage() {
    if [[ -d "$stage" ]]; then
        rm -f -- "$stage/boot.img" "$stage/recovery.img" "$stage/device.toml" "$stage/SHA256SUMS" "$stage/VERSION"
        rmdir -- "$stage"
    fi
}
trap clean_stage EXIT
pack_options=()
if [[ -n "$stock_reference" ]]; then
    printf 'raphael_dual_layout = true\n' > "$stage/device.toml"
    sed -e 's/\r$//' -e '/^raphael_radio = true$/a raphael_standalone_radio = true' \
        -e 's@/vendor/etc/wifi/WCNSS_qcom_cfg.ini@/skyward/raphael-radio/etc/wifi/WCNSS_qcom_cfg.ini@' \
        "$profile" >> "$stage/device.toml"
    profile="$stage/device.toml"
    radio_runtime=$(realpath -e -- "${SKYWARD_RAPHAEL_RADIO_RUNTIME:?Set the local Raphael WLAN runtime directory}")
    (cd -- "$radio_runtime" && sha256sum --strict -c SHA256SUMS)
    pack_options+=(--raphael-stock-recovery "$stock_reference" --raphael-radio-runtime "$radio_runtime")
fi
if [[ -n "$kernel_build" ]]; then
    pack_options+=(--raphael-kernel-artifacts "$kernel_build/artifacts")
    if [[ $kernel_flavor == helium ]]; then
        pack_options+=(--ramdisk-lzma)
    fi
fi
images=(recovery.img)
if ! $dynamic; then
    python3 scripts/pack-raphael-boot.py "$stock_boot" resources/fonts/MiSansVF.ttf \
        "$profile" "$stage/boot.img" "$stage/device.toml"
    profile="$stage/device.toml"
    pack_options+=(--ramdisk-lzma --keep-boot-build-properties)
    images=(boot.img recovery.img)
fi
wlan_dir="$build_dir/raphael-wlan"
bash scripts/build-raphael-wlan.sh "$wlan_dir"
pack_options+=(--wlan-supplicant "$wlan_dir/wpa_supplicant" "$wlan_dir/licenses.txt")
if [[ "${SKYWARD_RAPHAEL_AERA_BROWSER:-0}" == 1 ]]; then
    browser_dir="$build_dir/aera-browser-jail"
    bash scripts/build-aera-browser-jail.sh "$browser_dir"
    pack_options+=(--aera-browser-jail "$browser_dir/skyward-aera-browser-jail")
fi
if [[ "${SKYWARD_RAPHAEL_MEDIA:-1}" == 1 ]]; then
    media_dir="$build_dir/raphael-media"
    media_firmware=$(realpath -e -- "${SKYWARD_RAPHAEL_MEDIA_FIRMWARE:?Stage stock Raphael media firmware first}")
    (cd -- "$media_firmware" && sha256sum --strict -c SHA256SUMS)
    bash scripts/build-raphael-media.sh "$media_dir"
    pack_options+=(--media-decoder "$media_dir/skyward-ffmpeg" "$media_dir/ffmpeg-LGPL-2.1.txt"
        "$media_dir/skyward-tinyplay" "$media_dir/tinyalsa-LICENSE.txt" "$media_dir/skyward-ffprobe"
        --raphael-media-firmware "$media_firmware")
fi
cargo build --locked --release -p skyward-pack
cargo ndk -t arm64-v8a --platform 30 build --locked --release -p skyward --no-default-features
"$build_dir/release/skyward-pack" recovery \
    --stock "$stock" --binary "$build_dir/aarch64-linux-android/release/skyward" \
    --config "$profile" --font "$font" "${pack_options[@]}" \
    --mono resources/fonts/KirkMono-Regular.ttf \
    --mono-license resources/fonts/KirkMono-OFL.txt --out "$stage/recovery.img"
if [[ $kernel_flavor == helium && -n "$kernel_build" ]]; then
    python3 scripts/check-raphael-helium-image.py "$stage/recovery.img"
fi
if $dynamic; then
    printf '%s\n' "$SKYWARD_BUILD_VERSION" > "$stage/VERSION"
    if [[ -n "$stock_reference" ]]; then
        rm -- "$stage/device.toml"
    fi
else
    rm -- "$stage/device.toml"
fi
(cd -- "$stage" && sha256sum "${images[@]}" > SHA256SUMS)
mv -nT -- "$stage" "$out"
if [[ -d "$stage" ]]; then
    echo "Output directory already exists: $out" >&2
    exit 1
fi
cat -- "$out/SHA256SUMS"
