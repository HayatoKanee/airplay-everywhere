#!/usr/bin/env bash
# Generate the three WinGet manifests from the exact portable release binary.
set -euo pipefail
version=$1
exe=$2
dest=$3
[[ "$version" =~ ^[0-9]+\.[0-9]+\.[0-9]+(-[a-zA-Z0-9.-]+)?$ ]]
id=HayatoKanee.AirPlayEverywhere
repo=https://github.com/HayatoKanee/airplay-everywhere
hash=$(sha256sum "$exe" | cut -d' ' -f1 | tr a-f A-F)
mkdir -p "$dest"
write_manifest() {
    local kind=$1 file=$2
    {
        echo "# yaml-language-server: \$schema=https://aka.ms/winget-manifest.$kind.1.10.0.schema.json"
        echo
        echo "PackageIdentifier: $id"
        echo "PackageVersion: $version"
        cat
        echo "ManifestType: $kind"
        echo "ManifestVersion: 1.10.0"
    } > "$dest/$id$file.yaml"
}
write_manifest version "" <<END
DefaultLocale: en-US
END
write_manifest installer .installer <<END
InstallerType: portable
Commands:
- airplay-everywhere
Installers:
- Architecture: x64
  InstallerUrl: $repo/releases/download/v$version/airplay-everywhere.exe
  InstallerSha256: $hash
END
write_manifest defaultLocale .locale.en-US <<END
PackageLocale: en-US
Publisher: HayatoKanee
PublisherUrl: https://github.com/HayatoKanee
PublisherSupportUrl: $repo/issues
PackageName: AirPlay Everywhere
PackageUrl: $repo
License: GPL-3.0-only
LicenseUrl: $repo/releases/download/v$version/THIRD-PARTY.txt
ShortDescription: Play AirPlay audio through a computer's speakers on a trusted local network.
ReleaseNotesUrl: $repo/releases/tag/v$version
END
