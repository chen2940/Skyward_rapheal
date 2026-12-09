#!/usr/bin/env bash
set -euo pipefail

vendor=$(realpath -e -- "${1:?usage: stage-raphael-media-firmware.sh VENDOR_RAW_IMAGE NON_HLOS_BIN OUTPUT_DIR}")
modem=$(realpath -e -- "${2:?missing official NON-HLOS.bin}")
output=$(realpath -m -- "${3:?missing new output directory}")
mkdir -- "$output"
debugfs -R 'cat /firmware/tfa98xx.cnt' "$vendor" > "$output/tfa98xx.cnt"
test -s "$output/tfa98xx.cnt"
for file in adsp.mdt adsp.b{00..13}; do
    mcopy -i "$modem" "::/image/$file" "$output/$file"
    test -s "$output/$file"
done
(cd -- "$output" && sha256sum tfa98xx.cnt adsp.mdt adsp.b{00..13} > SHA256SUMS)
