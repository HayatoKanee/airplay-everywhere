#!/usr/bin/env bash
# Build a source bundle and an attribution file for the two published targets.
set -euo pipefail
export LC_ALL=C
src=$1
notices=$2
registry=${CARGO_HOME:-$HOME/.cargo}/registry
index=index.crates.io-1949cf8c6b5b557f
cache="$src/cargo-home/registry/cache/$index"
sparse="$src/cargo-home/registry/index/$index"
mkdir -p "$cache" "$sparse"

# Use the published crate before patching. The adapter preserves its dependencies.
for target in x86_64-pc-windows-msvc x86_64-unknown-linux-gnu; do
    RUSTFLAGS="--cfg airplay_timed" cargo metadata --locked --format-version 1 --filter-platform "$target" |
        jq -r '.packages[] | select(.source != null) | "\(.name) v\(.version)|\(.license)"'
done | sort -u > "$src/CRATES.txt"

# Include only the public sparse index records Cargo needs to resolve Cargo.lock.
printf '%s\n' '{"dl":"https://static.crates.io/crates","api":"https://crates.io"}' > "$sparse/config.json"
while read -r name; do
    case ${#name} in
        1|2) dir=${#name} ;;
        3) dir=3/${name:0:1} ;;
        *) dir=${name:0:2}/${name:2:2} ;;
    esac
    mkdir -p "$sparse/.cache/$dir"
    cp "$registry/index/$index/.cache/$dir/$name" "$sparse/.cache/$dir/"
done < <(sed -n 's/^name = "\(.*\)"/\1/p' Cargo.lock | tr '[:upper:]' '[:lower:]' | sort -u | grep -vx airplay-everywhere)

cat > "$notices" <<'END'
AirPlay Everywhere

The original receiver code is MIT licensed. These builds include shairplay
0.13.0 with multiroom.patch applied. The library declares LGPL-3.0-or-later.
Its src/raop/config.rs carries GPL-3.0-only and copyright (C) 2026 Fabian
Schmieder. The combined binaries are distributed under GNU GPL version 3.
The upstream license notices remain in the corresponding source.

The matching source archive, including the library, patch, build instructions
and Cargo dependencies, is available alongside each binary at
https://github.com/HayatoKanee/airplay-everywhere/releases
You can rebuild with a modified library as described in BUILD.md.

END
cat LICENSE /usr/share/common-licenses/{GPL-3,LGPL-3,Apache-2.0} >> "$notices"
shopt -s nullglob nocaseglob
while IFS=' |' read -r name version license; do
    crate="$name-${version#v}"
    cp "$registry/cache/$index/$crate.crate" "$cache/"
    dir="$registry/src/$index/$crate"
    printf '\n\n===== %s (%s) =====\n' "$crate" "$license" >> "$notices"
    for file in "$dir"/{LICENSE*,LICENCE*,NOTICE*,COPYING*,COPYRIGHT*,UNLICENSE*}; do
        if [[ -f "$file" ]]; then
            cat "$file" >> "$notices"
            printf '\n' >> "$notices"
        fi
    done
    case "$name" in
        audio-core|dasp_sample) grep '^authors = ' "$dir/Cargo.toml" >> "$notices" ;;
    esac
done < "$src/CRATES.txt"
