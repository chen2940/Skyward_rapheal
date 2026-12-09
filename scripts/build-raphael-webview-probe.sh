#!/usr/bin/env bash
set -euo pipefail
script_dir=$(cd -- "$(dirname -- "$0")" && pwd)
root=$(realpath "${1:?Debian ARM64 staging root}")
output=$(realpath -m "${2:?test output directory}")
llvm=${ANDROID_NDK_HOME:?Android NDK not set}/toolchains/llvm/prebuilt/linux-x86_64/bin
arch_lib=$root/usr/lib/aarch64-linux-gnu
mkdir -p "$output"
ln -sfn usr/lib "$root/lib"
export PKG_CONFIG_PATH= PKG_CONFIG_LIBDIR="$arch_lib/pkgconfig:$root/usr/share/pkgconfig" PKG_CONFIG_SYSROOT_DIR="$root"
read -ra cflags <<< "$(pkg-config --cflags wpe-webkit-2.0 wpe-platform-headless-2.0)"
"$llvm/clang" --target=aarch64-linux-gnu --sysroot="$root" -fuse-ld=lld \
    -B"$arch_lib" -L"$arch_lib" -Wl,-rpath-link,"$arch_lib" -nostdlib \
    -Wall -Wextra -Werror -O2 "${cflags[@]}" "$arch_lib/Scrt1.o" "$arch_lib/crti.o" \
    "$script_dir/probe-raphael-webview.c" -lWPEWebKit-2.0 -lgobject-2.0 -lglib-2.0 -lc \
    "$arch_lib/crtn.o" -o "$root/usr/bin/skyward-webview-probe"
"$llvm/clang" --target=aarch64-linux-gnu --sysroot="$root" -fuse-ld=lld \
    -B"$arch_lib" -L"$arch_lib" -Wl,-rpath-link,"$arch_lib" -nostdlib \
    -Wall -Wextra -Werror -O2 "${cflags[@]}" "$arch_lib/Scrt1.o" "$arch_lib/crti.o" \
    "$script_dir/raphael-webview-session.c" -lWPEWebKit-2.0 -lgobject-2.0 -lglib-2.0 -lc \
    "$arch_lib/crtn.o" -o "$root/usr/bin/skyward-webview-session"
"$llvm/aarch64-linux-android30-clang" -Wall -Wextra -Werror -O2 -static \
    "$script_dir/probe-raphael-webview-launch.c" -o "$output/launch"
cp "$root/usr/bin/skyward-webview-probe" "$output/probe"
cp "$root/usr/bin/skyward-webview-session" "$output/session"
if [[ ${SKYWARD_WPE_BUILD_ONLY:-0} == 1 ]]; then
    exit 0
fi
test -x "$root/usr/bin/xdg-dbus-proxy"
bash "$script_dir/build-raphael-webview-bwrap.sh" "$root" \
    "${SKYWARD_WPE_BWRAP_SOURCE:?Set to upstream bubblewrap-0.13.1.tar.xz for Linux 5.4 compatibility}" "$output"
install -m 755 "$output/bwrap" "$root/usr/bin/bwrap"
schemas=usr/share/glib-2.0/schemas
glib-compile-schemas --strict "$root/$schemas"
test -s "$root/$schemas/gschemas.compiled"
shopt -s nullglob
certificates=("$root"/usr/share/ca-certificates/mozilla/*.crt)
((${#certificates[@]} > 0)) || { echo 'Missing Debian CA certificates' >&2; exit 1; }
mkdir -p "$root/dev/shm" "$root/tmp/runtime" "$root/proc" "$root/etc/ssl/certs" "$output/browser"
awk '1' "${certificates[@]}" > "$root/etc/ssl/certs/ca-certificates.crt"
printf 'passwd: files\ngroup: files\nhosts: files dns\n' > "$root/etc/nsswitch.conf"
printf 'root:x:0:0:root:/root:/bin/false\nnobody:x:65534:65534:nobody:/tmp:/bin/false\n' > "$root/etc/passwd"
printf 'root:x:0:\nnogroup:x:65534:\n' > "$root/etc/group"
printf '127.0.0.1 localhost\n::1 localhost\n' > "$root/etc/hosts"
tar -C "$root" -czf "$output/browser/runtime.tar.gz" --owner=0 --group=0 --mode='go-w' \
    --exclude='*.a' --exclude='*.o' --exclude='pkgconfig' \
    lib dev tmp proc usr/bin/bwrap usr/bin/xdg-dbus-proxy \
    usr/bin/skyward-webview-probe usr/bin/skyward-webview-session usr/lib/ld-linux-aarch64.so.1 usr/lib/aarch64-linux-gnu \
    usr/share/fonts usr/share/glvnd "$schemas/gschemas.compiled" etc/fonts etc/passwd etc/group etc/hosts etc/nsswitch.conf etc/ssl/certs/ca-certificates.crt
cp "$output/launch" "$output/browser/launch-session"
(cd "$output/browser" && sha256sum runtime.tar.gz launch-session > SHA256SUMS)
