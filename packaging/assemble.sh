#!/usr/bin/env bash
# Run on Ubuntu with the two release binaries in target/bin.
set -euo pipefail
export LC_ALL=C
app=airplay-everywhere
version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml)
prefix="$app-$version"
work=$(mktemp -d)
trap 'rm -rf -- "$work"' EXIT
out="$work/dist"
src="$work/$prefix-source"
mkdir -p "$src" "$out"
git ls-files -z -- Cargo.toml Cargo.lock LICENSE src vendor/shairplay \
    .github/workflows/release.yml packaging | tar --null -T - -cf - | tar -C "$src" -xf -
cp packaging/BUILD.md "$src/"
bash packaging/sources.sh "$src" "$out/THIRD-PARTY.txt"
tar -C "$work" -czf "$out/$prefix-source.tar.gz" "$prefix-source"

portable="$work/portable"
mkdir "$portable"
cp LICENSE "$out/THIRD-PARTY.txt" "$portable/"
cp packaging/QUICKSTART.txt "$portable/README.txt"
install -m 755 "target/bin/$app.exe" "$out/"
bash packaging/winget.sh "$version" "$out/$app.exe" "$work/winget"
zip -qj "$out/$prefix-winget.zip" "$work/winget/"*.yaml
zip -qj "$out/$prefix-windows-x64.zip" "$out/$app.exe" "$portable/"*
install -m 755 "target/bin/$app" "$portable/"
test "$("$portable/$app" --version)" = "$app $version"
"$portable/$app" --help | grep -F -- '--single-room'
tar -C "$portable" -czf "$out/$prefix-linux-amd64.tar.gz" .

# Generate dependency bounds from the ELF symbol versions on the build OS.
root="$work/debian/$app"
install -Dm755 "$portable/$app" "$root/usr/bin/$app"
doc="$root/usr/share/doc/$app"
install -Dm644 "$portable/THIRD-PARTY.txt" "$doc/copyright"
install -m644 "$portable/README.txt" "$doc/"
touch "$work/debian/control"
depends=$(cd "$work" && dpkg-shlibdeps -O "debian/$app/usr/bin/$app")
[[ "$depends" == shlibs:Depends=*libc6* ]]
mkdir "$root/DEBIAN"
cat > "$root/DEBIAN/control" <<END
Package: $app
Version: ${version/-/\~}
Architecture: amd64
Section: sound
Priority: optional
Maintainer: HayatoKanee <114685557+HayatoKanee@users.noreply.github.com>
Homepage: https://github.com/HayatoKanee/airplay-everywhere
Depends: ${depends#shlibs:Depends=}
Description: AirPlay audio receiver for a trusted LAN
 Play music on the default sound device, alone or in a multiroom group.
END
dpkg-deb --root-owner-group -Zxz --build "$root" "$out/$prefix-linux-amd64.deb"
(cd "$out" && sha256sum * > SHA256SUMS && sha256sum -c SHA256SUMS)
# Refuse to mix assets from separate builds.
mkdir target/dist
cp "$out/"* target/dist/
