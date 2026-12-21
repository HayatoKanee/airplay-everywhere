#!/usr/bin/env bash
# Prepare an unsigned preview index in an isolated checkout of the apt branch.
# Sign Release on the publishing machine before committing any changes.
set -euo pipefail
export LC_ALL=C
deb=$(realpath "$1")
root=$2
app=airplay-everywhere
[[ $(dpkg-deb -f "$deb" Package) == "$app" ]]
[[ $(dpkg-deb -f "$deb" Architecture) == amd64 ]]
version=$(dpkg-deb -f "$deb" Version)
[[ "$version" =~ ^[0-9][0-9a-z.+~-]*$ ]]
pool=pool/main/a/$app
dir=dists/preview/main/binary-amd64
mkdir -p "$root/$pool" "$root/$dir"
cd "$root"
file="$pool/${app}_${version}_amd64.deb"
if [[ -e "$file" ]]; then
    cmp "$file" "$deb"
else
    install -m644 "$deb" "$file"
fi
dpkg-scanpackages --hash sha256 --multiversion pool > "$dir/Packages"
gzip -n -9 -c "$dir/Packages" > "$dir/Packages.gz"
cd dists/preview
{
    echo 'Origin: AirPlay Everywhere'
    echo 'Label: AirPlay Everywhere'
    echo 'Suite: preview'
    echo 'Codename: preview'
    echo "Date: $(date -Ru)"
    echo 'Architectures: amd64'
    echo 'Components: main'
    echo 'Acquire-By-Hash: yes'
    echo 'SHA256:'
    for path in main/binary-amd64/Packages{,.gz}; do
        hash=$(sha256sum "$path" | cut -d' ' -f1)
        printf ' %s %s %s\n' "$hash" "$(stat -c %s "$path")" "$path"
        install -Dm644 "$path" "$(dirname "$path")/by-hash/SHA256/$hash"
    done
} > Release
