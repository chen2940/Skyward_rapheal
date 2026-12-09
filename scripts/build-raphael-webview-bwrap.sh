#!/usr/bin/env bash
set -euo pipefail

root=$(realpath -e -- "${1:?Debian ARM64 sysroot with libcap-dev}")
archive=$(realpath -e -- "${2:?upstream bubblewrap-0.13.1.tar.xz}")
output=$(realpath -m -- "${3:?test build directory}")
llvm=${ANDROID_NDK_HOME:?Android NDK not set}/toolchains/llvm/prebuilt/linux-x86_64/bin
arch_lib=$root/usr/lib/aarch64-linux-gnu
version=0.13.1
printf '%s  %s\n' 0e85c8702248b8dd64144f594147553650cdd0e4c951690345faace79c217c4d "$archive" |
    sha256sum --strict -c -
mkdir -p "$output"
work=$(mktemp -d "$output/bwrap-build.XXXXXXXX")
tar -xf "$archive" -C "$work"
printf '%s\n' \
    '[binaries]' \
    "c = ['$llvm/clang', '--target=aarch64-linux-gnu', '--sysroot=$root']" \
    "pkg-config = 'pkg-config'" \
    '[host_machine]' "system = 'linux'" "cpu_family = 'aarch64'" "cpu = 'aarch64'" "endian = 'little'" \
    '[properties]' 'needs_exe_wrapper = true' \
    '[built-in options]' \
    "c_link_args = ['-fuse-ld=lld', '-nostdlib', '-B$arch_lib', '-L$arch_lib', '-Wl,-rpath-link,$arch_lib', '-Wl,--no-as-needed', '-Wl,-dynamic-linker,/lib/ld-linux-aarch64.so.1', '$arch_lib/Scrt1.o', '$arch_lib/crti.o', '$arch_lib/crtn.o', '-lc']" \
    > "$work/aarch64.ini"
export PKG_CONFIG_PATH= PKG_CONFIG_LIBDIR="$arch_lib/pkgconfig" PKG_CONFIG_SYSROOT_DIR="$root"
"${MESON:-meson}" setup "$work/build" "$work/bubblewrap-$version" --cross-file "$work/aarch64.ini" \
    --buildtype=release -Dassume_kernel=5.4.0 -Dtests=false -Dman=disabled \
    -Dbash_completion=disabled -Dzsh_completion=disabled -Dselinux=disabled
"${MESON:-meson}" compile -C "$work/build" bwrap
install -m 755 "$work/build/bwrap" "$output/bwrap"
