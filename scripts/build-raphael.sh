#!/usr/bin/env bash
set -euo pipefail

if (( $# < 1 || $# > 2 )); then
    echo "Usage: bash $0 STOCK_RECOVERY_IMG [NEW_OUTPUT_DIR]" >&2
    exit 2
fi
stock=$(realpath "$1")
root=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)
out=$(realpath -m "${2:-$root/target/raphael-V12.5.6.0.RFKCNXM-split}")
if [[ -e "$out" ]]; then
    echo "Output directory already exists: $out" >&2
    exit 1
fi
stock_boot="$(dirname -- "$stock")/boot.img"
build_dir=$(realpath -m "${CARGO_TARGET_DIR:-$root/target}")
export CARGO_TARGET_DIR="$build_dir"
stock_hash=4f75a633c527229d5b71603429880a595bbdb1b90ebb2eb5f94f834dd0a2a90d
printf '%s  %s\n' "$stock_hash" "$stock" | sha256sum -c -

cd -- "$root"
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
        rm -f -- "$stage/boot.img" "$stage/recovery.img" "$stage/device.toml" "$stage/SHA256SUMS"
        rmdir -- "$stage"
    fi
}
trap clean_stage EXIT
python3 scripts/pack-raphael-boot.py "$stock_boot" resources/fonts/MiSansVF.ttf \
    devices/local/raphael.toml "$stage/boot.img" "$stage/device.toml"
wlan_dir="$build_dir/raphael-wlan"
bash scripts/build-raphael-wlan.sh "$wlan_dir"
cargo build --locked --release -p skyward-pack
cargo ndk -t arm64-v8a --platform 30 build --locked --release -p skyward
"$build_dir/release/skyward-pack" recovery \
    --stock "$stock" --binary "$build_dir/aarch64-linux-android/release/skyward" \
    --config "$stage/device.toml" --font "$font" --ramdisk-lzma --keep-boot-build-properties \
    --wlan-supplicant "$wlan_dir/wpa_supplicant" "$wlan_dir/licenses.txt" \
    --mono resources/fonts/KirkMono-Regular.ttf \
    --mono-license resources/fonts/KirkMono-OFL.txt --out "$stage/recovery.img"
rm -- "$stage/device.toml"
(cd -- "$stage" && sha256sum boot.img recovery.img > SHA256SUMS)
mv -nT -- "$stage" "$out"
if [[ -d "$stage" ]]; then
    echo "Output directory already exists: $out" >&2
    exit 1
fi
cat -- "$out/SHA256SUMS"
