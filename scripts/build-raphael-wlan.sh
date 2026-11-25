#!/usr/bin/env bash
set -euo pipefail

out=$(realpath -m "$1")
ndk=$(realpath "${ANDROID_NDK_HOME:?Set ANDROID_NDK_HOME to the Linux Android NDK}")/toolchains/llvm/prebuilt/linux-x86_64/bin
mkdir -p -- "$out/sources"
get() {
    local file="$out/sources/$1" url="$2" hash="$3"
    if ! printf '%s  %s\n' "$hash" "$file" | sha256sum --status -c -; then
        curl -fLsS --connect-timeout 15 --max-time 180 --retry 2 "$url" -o "$file.tmp"
        printf '%s  %s\n' "$hash" "$file.tmp" | sha256sum -c - >&2
        mv -- "$file.tmp" "$file"
    fi
    printf '%s\n' "$file"
}
libnl=$(get libnl-3.11.0.tar.gz \
    https://github.com/thom311/libnl/releases/download/libnl3_11_0/libnl-3.11.0.tar.gz \
    2a56e1edefa3e68a7c00879496736fdbf62fc94ed3232c0baba127ecfa76874d)
wpa=$(get wpa_2.11.orig.tar.xz \
    https://deb.debian.org/debian/pool/main/w/wpa/wpa_2.11.orig.tar.xz \
    4bc22d37533b53f0e9dfc4788cd7798457908dfb57e08ab5894a721061e66247)

stage=$(mktemp -d)
trap 'rm -rf -- "$stage"' EXIT
tar -xf "$libnl" -C "$stage"
tar -xf "$wpa" -C "$stage"
printf '#include <stdint.h>\ntypedef uint32_t in_addr_t;\n' > "$stage/android-in-addr.h"
jobs=${JOBS:-8}
(
    cd "$stage/libnl-3.11.0"
    CC="$ndk/aarch64-linux-android28-clang" AR="$ndk/llvm-ar" RANLIB="$ndk/llvm-ranlib" \
        ./configure --host=aarch64-linux-android --disable-shared --enable-static --disable-cli --disable-pthreads
    make -j"$jobs" CPPFLAGS="-include $stage/android-in-addr.h" lib/libnl-3.la lib/libnl-genl-3.la
)
(
    cd "$stage/wpa-2.11/wpa_supplicant"
    # Bionic supplies clock_gettime in libc.
    sed -i '/^LIBS\(_[cp]\)\? += -lrt$/d' Makefile
    cat > .config <<EOF
CONFIG_DRIVER_NL80211=y
CONFIG_LIBNL32=y
CONFIG_CTRL_IFACE=y
CONFIG_TLS=internal
CONFIG_CRYPTO=internal
CONFIG_INTERNAL_LIBTOMMATH=y
CONFIG_NO_CONFIG_WRITE=y
LIBNL_INC = $stage/libnl-3.11.0/include
CFLAGS += -include $stage/android-in-addr.h
LIBS += -L$stage/libnl-3.11.0/lib/.libs
LDFLAGS += -static
EOF
    make -j"$jobs" CC="$ndk/aarch64-linux-android28-clang" wpa_supplicant
    "$ndk/llvm-strip" -o "$out/wpa_supplicant" wpa_supplicant
)
{
    printf 'wpa_supplicant 2.11\n\n'
    cat "$stage/wpa-2.11/COPYING"
    printf '\nlibnl 3.11.0\n\n'
    cat "$stage/libnl-3.11.0/COPYING"
} > "$out/licenses.txt"
