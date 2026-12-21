# Multiroom audio

This guide covers the original Python receiver and the Rust shared-clock renderer. For the standalone Rust receiver, see the [main README](../README.md).

Turn a computer and its speakers into an AirPlay 2 audio receiver. Play music from your iPhone through the computer alone or in sync with other AirPlay 2 speakers.

**End-to-end audio playback and multiroom sync have only been tested on Windows.** macOS and Linux support is experimental.

## Play music on Windows

Connect the PC and iPhone to the same local network. The PC can use Ethernet or Wi-Fi. Select the speakers you want under **Settings → System → Sound → Output** in Windows.

Install Git and 64-bit Python 3.12. For multiroom playback, also install stable Rust with Cargo. On the default Windows MSVC toolchain, select **Desktop development with C++** in the Microsoft C++ Build Tools installer. [Rust setup on Windows](https://learn.microsoft.com/en-us/windows/dev-environment/rust/setup)

Open PowerShell, clone the project and list your network adapters.

```powershell
git clone https://github.com/HayatoKanee/airplay-everywhere.git
cd airplay-everywhere
Get-NetAdapter -Physical | Format-Table Name, Status
```

Start the receiver with the `Name` of the connected adapter. This example uses `Wi-Fi`.

```powershell
.\Start.ps1 -SharedClock -InterfaceAlias 'Wi-Fi'
```

The first launch downloads the pinned receiver sources, installs Python dependencies in `.runtime` and builds the Rust audio module. Later launches reuse the build. Keep PowerShell open while listening. Press **Ctrl+C** to stop the receiver.

On your iPhone, start a song, open **Control Center** and tap **AirPlay** in the playback controls. Select your Windows computer name, or the name you chose with `-Name`. If another speaker is already playing, leave it selected when you add the PC. [Apple’s AirPlay audio guide](https://support.apple.com/en-us/105068)

### Launch options

| To do this | Use this option |
| --- | --- |
| Change the name in the AirPlay picker | Add `-Name 'Living Room'`. Room names can include spaces and Unicode characters, up to 63 UTF-8 bytes. [DNS-SD naming](https://www.rfc-editor.org/rfc/rfc6763.html#section-4.1.1) |
| Try single-speaker playback with Python and PyAudio | Omit `-SharedClock`. This mode runs without Rust. |
| Choose a specific Python 3.12 installation | On first setup, pass `-Python` with the full path to `python.exe`. |
| Prepare the shared-clock receiver and exit | Run `.\Start.ps1 -SharedClock -PrepareOnly`. |

## Try it on macOS or Linux

Clone the repository and open its directory. Install Python 3.12, a C compiler and stable Rust. On macOS, install PortAudio with `brew install portaudio`. On Debian or Ubuntu, install the development packages with `sudo apt install libasound2-dev portaudio19-dev pkg-config`. [PyAudio installation](https://people.csail.mit.edu/hubert/pyaudio/) · [CPAL platform requirements](https://github.com/RustAudio/cpal)

```sh
python3.12 -m venv .runtime/venv
. .runtime/venv/bin/activate
python prepare.py --native
python receiver.py en0 --shared-clock
```

Replace `en0` with the interface connected to your iPhone’s network. On macOS, `networksetup -listallhardwareports` lists interface names. On Linux, use `ip -brief address`. AirPlay shows the computer’s hostname by default. To choose a room name, run `python receiver.py en0 'Living Room' --shared-clock`.

Multiroom playback needs permission to bind UDP ports 319 and 320. On Linux systems that reserve low ports, the receiver process needs `CAP_NET_BIND_SERVICE`. For single-speaker playback, omit `--shared-clock`. [Linux networking documentation](https://www.kernel.org/doc/html/latest/networking/ip-sysctl.html#ip-unprivileged-port-start-integer)

## Timing and troubleshooting

Shared-clock mode follows the sender’s Precision Time Protocol (PTP) clock. When you add a speaker, the receiver can switch immediately to a clock it has already observed. If the old clock expires while the group is changing, the sound device can keep playing buffered audio for up to three seconds while the new clock locks. The receiver compares both clocks at the same point in the music. When their targets agree within 15 ms, the Rust audio callback keeps the sample position continuous and gradually corrects the difference. A pause, a seek, or a gap in incoming audio can still interrupt playback.

| What you see or hear | What to check |
| --- | --- |
| The receiver is missing from the AirPlay picker | Choose the interface on the iPhone’s LAN. Pass it with `-InterfaceAlias` on Windows or as the first argument to `receiver.py` on macOS and Linux. |
| The receiver reports `PTP could not bind UDP 319/320` | Check bind permissions and whether another PTP service owns either port. On Windows, `Get-NetUDPEndpoint -LocalPort 319,320` shows `OwningProcess`. |
| Music takes a moment to start | AirPlay buffers ahead for grouped playback. In one iPhone session the sender requested 1.75 seconds. The default `-RealtimeCorrectionMs 250` brought the realtime target to about two seconds. |
| The receiver connects but is silent | Check the default audio output device and look for `PTP: shared clock acquired` in the receiver terminal. |
| Audio cuts out during a speaker change | `clock handoff kept the PCM cursor` means the receiver continued from the next sample. The five-second reports count `missing PCM frames` when audio data ran out and `unscheduled output frames` when no playback timing covered the output. The latter also counts startup and pauses. |

Listening tests covered Apple Lossless (ALAC) and an iPhone playing to the PC and a second AirPlay 2 speaker together. In a logged iPhone session the Rust receiver converted 44.1 kHz audio for a 48 kHz Windows output. Across ten reporting intervals and 5,010 device callbacks it reported zero missing PCM frames. The receiver reacquired the shared clock after one loss of lock. Measuring the audible offset between rooms requires an acoustic recording.

## Development and tests

CI builds the Rust audio module, prepares the receiver and runs the headless tests on Windows, macOS and Linux. The hardware test below exercises the default sound device. [GitHub Actions](https://github.com/HayatoKanee/airplay-everywhere/actions/workflows/test.yml)

With Python 3.12 and Cargo on your path, run the headless tests from the repository root. They cover receiver naming and startup, RTP timestamp wraparound, resampling, clock loss and recovery, and session handoff. On macOS or Linux, use the activated environment from setup to run `python -m unittest -v test_sync test_startup`. On Windows, run the following commands.

```powershell
cargo test --locked --manifest-path native/Cargo.toml
.\Start.ps1 -SharedClock -PrepareOnly
.\.runtime\venv\Scripts\python.exe -m unittest -v test_sync test_startup
```

The opt-in device tests send silent stereo PCM through the default sound device. They also feed the receiver two simulated PTP clocks, switch to a clock that needs to lock, then switch back to a ready clock. They check that every output frame in the handoff interval was scheduled and rendered.

```powershell
$env:AIRPLAY_TEST_DEVICE = '1'
.\.runtime\venv\Scripts\python.exe -m unittest -v test_sync.DeviceTests
```

The release benchmark times the PCM queue and renderer on synthetic stereo input.

```powershell
cargo test --locked --release --manifest-path native/Cargo.toml time_stereo_pcm -- --ignored --nocapture
```

`receiver.py` selects the LAN interface and loads the receiver identity. `windows_sync.py` follows the PTP clock and sends decoded PCM and timing updates to Rust. `native/src/playout.rs` owns the bounded queue and the resampler. `native/src/lib.rs` connects them to the audio device through CPAL. Pairing data and downloaded dependencies stay under `.runtime`.

## Credits and license

The MIT license applies to this project’s original code and documentation. Setup downloads the OpenAirplay receiver at commit `6c343d3679ddb561c61566985acaaf587d0a3bd3` and the timing helpers and Windows fixes from Airplay2PC v0.1.1. `prepare.py` verifies both source archives by SHA-256 before `integrate.py` applies the local changes. The pinned OpenAirplay revision has no license file. Third-party material, including patch context, retains its original terms. [MIT license](../LICENSE) · [Airplay2PC](https://github.com/mrk1987/Airplay2PC/tree/v0.1.1) · [OpenAirplay receiver](https://github.com/openairplay/airplay2-receiver/tree/6c343d3679ddb561c61566985acaaf587d0a3bd3)
