# AirPlay Everywhere

Play music from your iPhone through your computer’s speakers, on their own or in sync with a HomePod.

![A phone streaming music to a laptop and a pair of speakers](docs/receiver.jpg)

## Quick start

[Download the preview](https://github.com/HayatoKanee/airplay-everywhere/releases/tag/v0.2.0-alpha.1) for Windows x64 or Linux amd64. The receiver is a single Rust executable. Use it on a trusted home network.

**Windows** · Download the unsigned `.exe` or extract the ZIP. Open PowerShell in that folder.

```powershell
.\airplay-everywhere.exe --multiroom --name "Living Room"
```

**Debian or Ubuntu** · In the folder containing the `.deb`, run

```sh
sudo apt install ./airplay-everywhere-0.2.0-alpha.1-linux-amd64.deb
airplay-everywhere --multiroom --name "Living Room"
```

For other Linux distributions, extract the `.tar.gz` and run `./airplay-everywhere` with the same options. See [Linux permissions](docs/receiver.md#linux-permissions) if PTP cannot bind UDP ports 319 and 320.

Keep the terminal open. On your iPhone, open **Control Center → AirPlay** and select **Living Room**. Leave the other speakers selected for multiroom playback. Use the individual sliders to balance the rooms.

Multiroom playback has been tested on Windows with a HomePod. Linux and macOS are experimental.

[Setup and troubleshooting](docs/receiver.md) · [Build from source](docs/receiver.md#build-from-source) · [Original Python receiver](docs/multiroom.md) · [License](LICENSE)
