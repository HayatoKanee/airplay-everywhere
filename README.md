# AirPlay Everywhere

Play music from your iPhone through your computer’s speakers, alone or in sync with a HomePod.

![An iPhone streaming music to a laptop and speakers](docs/receiver.jpg)

## Quick start

[Download the latest release](https://github.com/HayatoKanee/airplay-everywhere/releases/latest) for Windows x64 or Linux amd64. The receiver is a single Rust executable. Use a trusted home network. There is no access PIN.

**Windows** · Download the unsigned `.exe` or extract the ZIP. In that folder, run

```console
.\airplay-everywhere.exe --name "Living Room"
```

**Debian or Ubuntu** · Download the `.deb` and run

```sh
sudo apt install ./airplay-everywhere-0.3.0-linux-amd64.deb
airplay-everywhere --name "Living Room"
```

On other Linux distributions with glibc and ALSA, extract the Linux archive and run `./airplay-everywhere` with the same options. See [Linux permissions](docs/receiver.md#linux-permissions) if the receiver cannot open UDP ports 319 and 320.

Keep the terminal open. In **Control Center → AirPlay** on your iPhone, select **Living Room**. Leave your HomePod selected to play in both rooms. Use the individual sliders to balance the volume.

Multiroom is on by default. Windows has been tested with a HomePod. Linux and macOS hardware playback remain experimental.

[APT and WinGet](docs/packages.md) · [Run at login](docs/receiver.md#run-at-login) · [Troubleshooting](docs/receiver.md) · [Build from source](docs/receiver.md#build-from-source) · [Licensing](docs/receiver.md#licensing)
