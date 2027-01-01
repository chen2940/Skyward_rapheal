#!/usr/bin/env bash
set -euo pipefail

if (( $# != 2 )); then
    echo "Usage: SKYWARD_RAPHAEL_BUILD=rN bash $0 skyward_raphael_bases.img NEW_OUTPUT_DIR" >&2
    exit 2
fi
reference=$(realpath -e -- "$1")
out=$(realpath -m -- "$2")
root=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)
revision=${SKYWARD_RAPHAEL_BUILD:-}
[[ $revision =~ ^(r|test)[1-9][0-9]{0,9}$ ]] || { echo 'Use a numbered r or test revision' >&2; exit 2; }
[[ ! -e "$out" ]] || { echo "Output directory already exists: $out" >&2; exit 2; }
cd -- "$root"
release_build=$(<devices/local/raphael-ota-build)
[[ $release_build =~ ^[1-9][0-9]{0,9}$ ]] || { echo 'Invalid Raphael release build number' >&2; exit 2; }
build_number=$release_build
if [[ $revision == test* ]]; then
    build_number=${revision#test}
    (( build_number > release_build )) || { echo "Test build number must be greater than $release_build" >&2; exit 2; }
fi
upstream=$(python3 -c 'import tomllib; print(tomllib.load(open("Cargo.toml", "rb"))["workspace"]["package"]["version"])')
export SKYWARD_BUILD_VERSION="$upstream.raphael.$revision"
export CARGO_TARGET_DIR
CARGO_TARGET_DIR=$(realpath -m -- "${CARGO_TARGET_DIR:-$root/target}")
python3 scripts/check-raphael-helium-image.py "$reference" --release-base
for helper in crates/skyward/src/raphael/{keys,radio}.sh; do
    if LC_ALL=C grep -q $'\r' "$helper"; then
        printf 'Expected LF line endings in embedded Android shell script: %s\n' "$helper" >&2
        exit 1
    fi
    bash -n "$helper"
done

browser="$CARGO_TARGET_DIR/aera-browser-jail"
bash scripts/build-aera-browser-jail.sh "$browser"
tinyplay_dir="$CARGO_TARGET_DIR/raphael-tinyplay"
tinyplay="$tinyplay_dir/skyward-tinyplay"
mkdir -p -- "$tinyplay_dir"
alsa="$tinyplay_dir/tinyalsa-2.0.0.tar.gz"
alsa_sha=573ae0b2d3480851c1d2a12503ead2beea27f92d44ed47b74b553ba947994ef1
if [[ ! -f "$alsa" ]]; then
    curl -fLSs --retry 2 https://codeload.github.com/tinyalsa/tinyalsa/tar.gz/refs/tags/v2.0.0 -o "$alsa.download"
    printf '%s  %s\n' "$alsa_sha" "$alsa.download" | sha256sum --strict -c -
    mv -- "$alsa.download" "$alsa"
fi
printf '%s  %s\n' "$alsa_sha" "$alsa" | sha256sum --strict -c -
if [[ ! -f "$tinyplay_dir/tinyalsa-2.0.0/src/pcm.c" ]]; then
    tar -xzf "$alsa" -C "$tinyplay_dir"
fi
ndk_bin="$(realpath "${ANDROID_NDK_HOME:?Set ANDROID_NDK_HOME to the Linux Android NDK}")/toolchains/llvm/prebuilt/linux-x86_64/bin"
dd_cache="$CARGO_TARGET_DIR/raphael-dd"
toybox_version=0.8.13
toybox="$dd_cache/toybox-$toybox_version"
toybox_archive="$toybox.tar.gz"
toybox_sha=fa84ca399c2a88c3d841db943052911355b817f8151cd6bfb9e0b12541e4828c
mkdir -p -- "$dd_cache"
if [[ ! -f "$toybox_archive" ]]; then
    curl -fLSs --retry 2 "https://codeload.github.com/landley/toybox/tar.gz/refs/tags/$toybox_version" -o "$toybox_archive.download"
    printf '%s  %s\n' "$toybox_sha" "$toybox_archive.download" | sha256sum --strict -c -
    mv -- "$toybox_archive.download" "$toybox_archive"
fi
printf '%s  %s\n' "$toybox_sha" "$toybox_archive" | sha256sum --strict -c -
tar -xzf "$toybox_archive" -C "$dd_cache"
(cd -- "$toybox" && CC="$ndk_bin/aarch64-linux-android30-clang" STRIP="$ndk_bin/llvm-strip -s" LDFLAGS=-static bash scripts/single.sh dd)
alsa_src="$tinyplay_dir/tinyalsa-2.0.0"
"$ndk_bin/aarch64-linux-android30-clang" -static -Os -s -I"$alsa_src/include" \
    scripts/raphael-media-pcm.c "$alsa_src/src/pcm.c" "$alsa_src/src/pcm_hw.c" \
    "$alsa_src/src/mixer.c" "$alsa_src/src/mixer_hw.c" -o "$tinyplay"
cargo build --locked --release -p skyward-pack
cargo ndk -t arm64-v8a --platform 30 build --locked --release -p skyward
# The static first program secondary systems start from, kept in the
# recovery partition's padding by the packer.
RUSTFLAGS="-C target-feature=+crt-static -C linker=$ndk_bin/aarch64-linux-android30-clang" \
    cargo build --locked --release -p skyward-system-init --target aarch64-linux-android --bin system-init

mkdir -p -- "$(dirname -- "$out")"
stage=$(mktemp -d "$(dirname -- "$out")/.raphael-release.XXXXXXXX")
trap 'rm -f -- "$stage/recovery.img" "$stage/VERSION" "$stage/BUILD_NUMBER" "$stage/SHA256SUMS" "$stage/SHA256SUMS.release" "$stage/sepolicy" "$stage/raphael-wlan-sepolicy" "$stage"/skyward-raphael-*.zip; rmdir -- "$stage"' EXIT
packer="$CARGO_TARGET_DIR/release/skyward-pack"
binary="$CARGO_TARGET_DIR/aarch64-linux-android/release/skyward"
system_init="$CARGO_TARGET_DIR/aarch64-linux-android/release/system-init"
jail="$browser/skyward-aera-browser-jail"
cc -std=c11 -O2 -Wall -Wextra -Werror scripts/raphael-wlan-sepolicy.c \
    -Wl,-Bstatic -lsepol -Wl,-Bdynamic -o "$stage/raphael-wlan-sepolicy"
"$packer" cat "$reference" sepolicy | "$stage/raphael-wlan-sepolicy" > "$stage/sepolicy"
local_options=()
if [[ -n ${SKYWARD_RAPHAEL_TEST_GPU_FIRMWARE:-} ]]; then
    [[ $revision == test* ]] || { echo 'GPU firmware override is only for local test images' >&2; exit 2; }
    local_options+=(--test-gpu-firmware "$SKYWARD_RAPHAEL_TEST_GPU_FIRMWARE")
fi
if [[ -n ${SKYWARD_RAPHAEL_TEST_ROM_BOOT:-} ]]; then
    [[ $revision == test* ]] || { echo 'ROM boot override is only for local test images' >&2; exit 2; }
    local_options+=(--test-rom-boot "$SKYWARD_RAPHAEL_TEST_ROM_BOOT")
fi
"$packer" raphael-release --reference "$reference" --sepolicy "$stage/sepolicy" --binary "$binary" \
    --aera-browser-jail "$jail" --tinyplay "$tinyplay" --toybox-dd "$toybox" --system-init "$system_init" --version "$SKYWARD_BUILD_VERSION" --build-number "$build_number" --out "$stage/recovery.img" "${local_options[@]}"
python3 scripts/check-raphael-helium-image.py "$stage/recovery.img" --ota-packer "$packer" --system-init "$system_init"
"$packer" cat "$stage/recovery.img" system/bin/recovery | cmp - "$binary"
"$packer" cat "$stage/recovery.img" system/bin/skyward-aera-browser-jail | cmp - "$jail"
"$packer" cat "$stage/recovery.img" system/bin/skyward-tinyplay | cmp - "$tinyplay"
"$packer" cat "$stage/recovery.img" system/bin/dd | cmp - "$toybox/dd"
"$packer" cat "$stage/recovery.img" sepolicy | cmp - "$stage/sepolicy"
rm -- "$stage/sepolicy" "$stage/raphael-wlan-sepolicy"
if [[ -n ${SKYWARD_RAPHAEL_TEST_GPU_FIRMWARE:-} ]]; then
    "$packer" cat "$stage/recovery.img" system/etc/firmware/a630_sqe.fw | cmp - "$SKYWARD_RAPHAEL_TEST_GPU_FIRMWARE"
fi
printf '%s\n' "$SKYWARD_BUILD_VERSION" > "$stage/VERSION"
printf '%s\n' "$build_number" > "$stage/BUILD_NUMBER"
(cd -- "$stage" && sha256sum recovery.img > SHA256SUMS)
bash scripts/package-raphael-dynamic.sh "$stage"
mv -nT -- "$stage" "$out"
[[ ! -d "$stage" ]] || { echo "Output directory already exists: $out" >&2; exit 1; }
trap - EXIT
cat -- "$out/SHA256SUMS"
