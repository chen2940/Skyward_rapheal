#!/usr/bin/env bash
set -euo pipefail
export LC_ALL=C

if (( $# != 2 )); then
    echo "Usage: bash $0 SOURCE_SNAPSHOT NEW_BUNDLE_DIRECTORY" >&2
    exit 2
fi
source=$(realpath -e -- "$1")
output=$(realpath -m -- "$2")
vendor="$source/vendor"
system="$source/system"
programs=(qrtr-ns pd-mapper tftp_server rmt_storage pm-service pm-proxy cnss-daemon)
pending=()
declare -A libraries=()
for program in "${programs[@]}"; do
    pending+=("$vendor/bin/$program")
done

for ((i=0; i<${#pending[@]}; i++)); do
    elf=${pending[i]}
    entries=$(readelf -dW "$elf")
    while IFS= read -r soname; do
        if [[ ! "$soname" =~ ^lib[A-Za-z0-9_.+-]+\.so$ ]]; then
            echo "Unsupported library name $soname in $elf" >&2
            exit 1
        fi
        if [[ -f "$vendor/lib64/$soname" ]]; then
            if [[ ! -v 'libraries[$soname]' ]]; then
                libraries["$soname"]=1
                pending+=("$vendor/lib64/$soname")
            fi
        elif [[ ! -f "$system/lib64/$soname" ]]; then
            echo "Missing $soname required by $elf" >&2
            exit 1
        fi
    done < <(sed -n 's/.*(NEEDED).* \[\([^]]*\)\].*/\1/p' <<< "$entries")
done

mkdir -- "$output"
mkdir -- "$output/bin" "$output/lib64" "$output/firmware"
for program in "${programs[@]}"; do
    install -m 0755 -- "$vendor/bin/$program" "$output/bin/$program"
done
for soname in "${!libraries[@]}"; do
    install -m 0644 -- "$vendor/lib64/$soname" "$output/lib64/$soname"
done
install -m 0644 -- "$vendor/firmware/"{ipa_fws.{mdt,b00,b01,b02,b03,b04},ipa_uc.{mdt,b00,b01,b02}} "$output/firmware/"
install -m 0644 -- "$vendor/etc/wifi/WCNSS_qcom_cfg.ini" "$output/"
install -m 0644 -- "$vendor/etc/selinux/vndservice_contexts" "$output/"
(cd -- "$output" && sha256sum bin/* lib64/* firmware/* WCNSS_qcom_cfg.ini vndservice_contexts > SHA256SUMS)
