#!/usr/bin/env bash
set -euo pipefail

probe_dir=$(realpath -m "${1:?give the isolated output directory}")
mkdir -p "$probe_dir"/{lists/partial,archives/partial,root,keys}
chmod 700 "$probe_dir/keys"
curl -fsSL --retry 2 --max-time 40 https://ftp-master.debian.org/keys/archive-key-13.asc -o "$probe_dir/keys/archive.asc"
gpg --homedir "$probe_dir/keys" --batch --with-colons --show-keys "$probe_dir/keys/archive.asc" |
    awk -F: '$1 == "fpr" && !seen++ { print $10 }' | grep -qx 04B54C3CDCA79751B16BC6B5225629DF75B188BD
gpg --homedir "$probe_dir/keys" --batch --yes --dearmor -o "$probe_dir/keyring.gpg" "$probe_dir/keys/archive.asc"
printf 'deb [arch=arm64 signed-by=%s] https://deb.debian.org/debian sid main\n' "$probe_dir/keyring.gpg" > "$probe_dir/sources.list"
touch "$probe_dir/status"
options=(
    -o APT::Architecture=arm64 -o APT::Architectures=arm64
    -o Dir::Etc::sourcelist="$probe_dir/sources.list" -o Dir::Etc::sourceparts=-
    -o Dir::State::status="$probe_dir/status" -o Dir::State::lists="$probe_dir/lists"
    -o Dir::Cache::archives="$probe_dir/archives" -o Debug::NoLocking=1
    -o Dir::Cache::pkgcache= -o Dir::Cache::srcpkgcache=
    -o Acquire::Languages=none -o Acquire::Retries=2 -o Acquire::https::Timeout=25
)
apt-get "${options[@]}" update
apt-get "${options[@]}" -y --download-only --no-install-recommends install \
    libwpewebkit-2.0-1 libwpewebkit-2.0-dev libcap-dev fonts-dejavu-core ca-certificates gsettings-desktop-schemas
for package in "$probe_dir"/archives/*.deb; do
    dpkg-deb -x "$package" "$probe_dir/root"
done
