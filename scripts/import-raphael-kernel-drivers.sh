#!/usr/bin/env bash
set -euo pipefail

[[ $# == 2 && -n $1 ]] || {
    echo 'Set RAPHAEL_KERNEL_DONOR to a Git repository containing the pinned LineageOS trees.' >&2
    exit 2
}
donor=$(realpath -e -- "$1")
source_tree=$(realpath -e -- "$2")
older=9695abe891c892075e21993db5ecc239b2a89bb3
filesystems=fa00de56d5046b389aa5460d89b1517e28fe37eb
for commit in "$older" "$filesystems"; do
    git -C "$donor" cat-file -e "$commit^{commit}" || {
        echo "Pinned driver source not found: $commit" >&2
        exit 2
    }
done

import() {
    local commit=$1 path
    shift
    git -C "$donor" archive "$commit" -- "$@" | tar -xf - -C "$source_tree"
    for path in "$@"; do
        printf '%s %s %s\n' "$commit" "$(git -C "$donor" rev-parse "$commit:$path")" "$path"
    done
}

printf '%s\n' 'https://github.com/LineageOS/android_kernel_xiaomi_sm8150.git'
import "$older" drivers/android include/uapi/linux/android/binder.h include/uapi/linux/android/binderfs.h \
    drivers/staging/qcacld-3.0 drivers/staging/qca-wifi-host-cmn drivers/staging/fw-api
import "$filesystems" fs/erofs fs/exfat include/trace/events/erofs.h lib/lz4
