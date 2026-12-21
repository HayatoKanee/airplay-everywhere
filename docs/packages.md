# Install AirPlay Everywhere

[Releases](https://github.com/HayatoKanee/airplay-everywhere/releases) include Windows x64 and Linux amd64 binaries, the matching source archive, license notices and SHA-256 hashes. Version 0.3 is a preview.

## Windows

Download the unsigned executable or extract the Windows ZIP. Run `.\airplay-everywhere.exe --name "Living Room"` from that folder.

The WinGet ZIP contains manifests for the same portable executable. Extract it to a folder named `winget`. On systems where local manifests are already permitted, run

```console
winget validate --manifest .\winget
winget install --manifest .\winget
```

The package is outside the Microsoft community catalog. If local manifests are disabled, use the portable ZIP. See [Microsoft’s installation guide](https://learn.microsoft.com/windows/package-manager/winget/install).

## Debian and Ubuntu

For a one-time install, download the amd64 package and run `sudo apt install ./airplay-everywhere-*-linux-amd64.deb` in its folder.

### Signed preview repository

On amd64 hosts with `curl` and `gpg`, verify the public signing key before adding the preview channel. The key is scoped to this source with [Signed-By](https://manpages.debian.org/stable/apt/apt-secure.8.en.html).

```sh
(
    set -eu
    repo=https://raw.githubusercontent.com/HayatoKanee/airplay-everywhere
    key=$(mktemp)
    trap 'rm -f "$key"' EXIT
    curl -fsSL "$repo/main/packaging/airplay-everywhere.asc" -o "$key"
    fingerprint=$(gpg --show-keys --with-colons "$key" | awk -F: '$1=="fpr" {print $10}')
    test "$fingerprint" = 27817A38180D4402ECFA99CA1856771A002CE472
    sudo install -d -m 0755 /etc/apt/keyrings
    sudo install -m 0644 "$key" /etc/apt/keyrings/airplay-everywhere.asc
    echo "deb [arch=amd64 signed-by=/etc/apt/keyrings/airplay-everywhere.asc] $repo/apt preview main" |
        sudo tee /etc/apt/sources.list.d/airplay-everywhere.list
    sudo apt update
    sudo apt install airplay-everywhere
)
```

Run `airplay-everywhere --name "Living Room"` as your desktop user. Check [Linux permissions](receiver.md#linux-permissions) if PTP cannot bind.

To remove a registered receiver, first run `airplay-everywhere stop` and `airplay-everywhere uninstall`. Then run `sudo apt remove airplay-everywhere`. To stop receiving previews, remove the source list and keyring files created above and run `sudo apt update`.

## Other platforms

Linux amd64 users with glibc and ALSA can extract the portable archive. For macOS and Linux ARM64, [build from source](receiver.md#build-from-source). Physical playback on those systems is unverified.
