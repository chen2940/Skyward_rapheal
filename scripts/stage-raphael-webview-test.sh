#!/usr/bin/env bash
set -euo pipefail

if (( $# != 2 )); then
    echo "Usage: ADB=/path/to/adb $0 SERIAL TRUSTED_LOCAL_BROWSER_BUILD" >&2
    exit 2
fi
adb=("${ADB:-adb}" -s "$1")
bundle=$(realpath -e -- "$2")
cd -- "$bundle"
manifest=$(awk '$2 == "runtime.tar.gz" || $2 == "launch-session"' SHA256SUMS)
test "$(awk '$2 == "runtime.tar.gz" { count++ } END { print count+0 }' <<< "$manifest")" -eq 1
test "$(awk '$2 == "launch-session" { count++ } END { print count+0 }' <<< "$manifest")" -eq 1
printf '%s\n' "$manifest" | sha256sum --strict -c -
test "$("${adb[@]}" get-state | tr -d '\r')" = recovery
online=/skyward/webview-online
stage=/skyward/webview-stage
"${adb[@]}" shell 'umask 077; test "$(id -u)" = 0 && test ! -e /skyward/webview-online && mkdir /skyward/webview-stage'
"${adb[@]}" push runtime.tar.gz launch-session "$stage/"
printf '%s\n' "$manifest" | "${adb[@]}" shell -T '
    set -e
    cd /skyward/webview-stage
    toybox sha256sum -c -
    chmod 700 launch-session
    mkdir root
    toybox tar -xzf runtime.tar.gz -C root
    chmod 755 root
    chmod 700 root/tmp root/tmp/runtime root/dev/shm
    chown 65534:65534 root/tmp root/tmp/runtime root/dev/shm
    mknod -m 666 root/dev/null c 1 3
    mknod -m 666 root/dev/zero c 1 5
    mknod -m 666 root/dev/full c 1 7
    mknod -m 666 root/dev/random c 1 8
    mknod -m 666 root/dev/urandom c 1 9
    mknod -m 666 root/dev/tty c 5 0
    mkdir -p root/sys/block root/sys/bus root/sys/class root/sys/dev root/sys/devices
    rm runtime.tar.gz
    cd /skyward
    test ! -e webview-online
    mv webview-stage webview-online'
printf 'Trusted local test runtime staged at %s for this recovery boot.\n' "$online"
