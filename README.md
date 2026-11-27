# AirPlay Everywhere

AirPlay to the devices you already own. This first version turns a Windows PC and its speakers into an AirPlay 2 audio receiver. It appears on an iPhone as **书房** (Study) and can join a multiroom playback group.

## Run on Windows

Use 64-bit Python 3.12 and a Windows audio output device. Shared-clock mode also needs stable Rust and a linker for the first build. On a standard Windows installation, rustup uses the Microsoft C++ Build Tools. Connect the PC and the sender to the same local network. [Rust installation](https://www.rust-lang.org/tools/install)

```powershell
git clone https://github.com/HayatoKanee/airplay-everywhere.git
cd airplay-everywhere
Get-NetAdapter -Physical
.\Start.ps1 -SharedClock -InterfaceAlias 'Ethernet'
```

Replace `Ethernet` with the adapter name printed on your PC, such as `Wi-Fi` or `以太网`. Open the AirPlay picker on the iPhone and select **书房**. For multiroom playback, select a second AirPlay 2 speaker in the same picker.

The first run downloads the pinned receiver sources and installs the Python dependencies in `.runtime`. Shared-clock mode builds the Rust extension and reuses it on subsequent launches. The receiver uses the default Windows audio output. Keep the terminal open while playing and press Ctrl+C to stop. To change the advertised name, add `-Name 'Living Room'`. If you have multiple Python installations, pass the path to Python 3.12 with `-Python`.

## Playback and synchronization

`-SharedClock` follows the sender's PTP clock and RTP anchors. Python handles the AirPlay session and hands decoded PCM to a bounded Rust queue. The Rust callback schedules and resamples audio against the sound device's reported playback time. An expired clock mapping mutes output until timing returns. Omit `-SharedClock` to use the baseline playback path.

A Windows hardware test received 44.1 kHz ALAC from an iPhone, played it through a 48 kHz output, and joined a second AirPlay 2 speaker. The sender requested a 1.75-second buffer. The default `-RealtimeCorrectionMs 250` brought the target delay to about two seconds in that session. Absolute acoustic alignment between speakers still needs a microphone measurement.

## Development

The Rust tests exercise RTP wraparound, resampling, buffer pressure, packet gaps, flushes and clock drift. Install Python 3.12 on the system path for the PyO3 test executable. The receiver integration suite uses the prepared Windows runtime.

```powershell
cargo test --locked --manifest-path native/Cargo.toml
.\Start.ps1 -SharedClock -PrepareOnly
.\.runtime\venv\Scripts\python.exe -m unittest -v test_sync
```

To exercise the default sound device, run the opt-in test below. It queues half a second of silent stereo PCM at 44.1 kHz and checks the device actually rendered it. The release benchmark measures the PCM queue and renderer with synthetic input.

```powershell
$env:AIRPLAY_TEST_DEVICE = '1'
.\.runtime\venv\Scripts\python.exe -m unittest -v test_sync.DeviceTests
cargo test --locked --release --manifest-path native/Cargo.toml time_stereo_pcm -- --ignored --nocapture
```

`receiver.py` selects the interface and loads the receiver identity. `windows_sync.py` manages sessions, follows PTP and maps the local monotonic clock to the device clock. `native/src/playout.rs` contains the PCM queue, interpolation and phase correction. `native/src/lib.rs` connects the renderer to CPAL and exposes it to Python. GitHub Actions exercises the native module on Windows, macOS and Linux and the receiver integration on Windows.

`prepare.py` verifies both source archives by SHA-256 and applies the changes in `integrate.py`. The virtual environment, downloaded sources, logs and pairing data live under `.runtime`.

## Credits and license

The MIT license applies to this project's original code and documentation. The runtime uses the timing helpers and Windows fixes from Airplay2PC v0.1.1 and downloads the OpenAirplay receiver at commit `6c343d3679ddb561c61566985acaaf587d0a3bd3`. The upstream receiver has no license file at that revision. Third-party material, including patch context, retains its original terms. [MIT license](LICENSE) · [Airplay2PC](https://github.com/mrk1987/Airplay2PC/tree/v0.1.1) · [OpenAirplay receiver](https://github.com/openairplay/airplay2-receiver/tree/6c343d3679ddb561c61566985acaaf587d0a3bd3)
