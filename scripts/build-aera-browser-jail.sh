#!/usr/bin/env bash
set -euo pipefail

if (( $# != 1 )); then
    echo "Usage: $0 OUTPUT_DIRECTORY" >&2
    exit 2
fi
ndk=${ANDROID_NDK_HOME:?Set ANDROID_NDK_HOME to the Android NDK}
source_dir=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
mkdir -p -- "$1"
out=$(realpath -- "$1")
policy="$out/jail_policy.hpp"
commit=1cabc50919d2587ba986f679f946f52963130fc1
sha256=0fd0810119458730be6613b6ea4e29e5a199e89bedde5e66fc3d9118f48cbebc
if [[ ! -f "$policy" ]]; then
    curl --fail --location --silent --show-error --connect-timeout 10 --max-time 60 \
        "https://raw.githubusercontent.com/AERA-Recovery/android_bootable_recovery/$commit/aeraui/features/browser/jail_policy.hpp" -o "$policy"
fi
printf '%s  %s\n' "$sha256" "$policy" | sha256sum --strict -c -
"$ndk/toolchains/llvm/prebuilt/linux-x86_64/bin/aarch64-linux-android30-clang++" \
    -std=c++17 -Os -Wall -Wextra -Werror -static -Wl,--strip-all -I"$out" "$source_dir/aera-browser-jail.cpp" -o "$out/skyward-aera-browser-jail"
