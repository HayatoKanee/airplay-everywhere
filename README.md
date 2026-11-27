# AirPlay Everywhere

Turn a Windows PC and its speakers into an AirPlay 2 audio receiver. Select **书房** (Study) on your iPhone to play music through the PC, or select it alongside another AirPlay 2 speaker for multiroom playback.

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

On your iPhone, start a song, open **Control Center**, tap **AirPlay** in the playback controls and select **书房**. To add the PC to music already playing elsewhere, keep the first speaker selected and tap **书房** as well. [Apple’s AirPlay audio guide](https://support.apple.com/en-us/105068)

### Launch options

| To do this | Use this option |
| --- | --- |
| Change the name in the AirPlay picker | Add `-Name 'Living Room'`. |
| Try single-speaker playback with Python and PyAudio | Omit `-SharedClock`. This mode runs without Rust. |
| Choose a specific Python 3.12 installation | On first setup, pass `-Python` with the full path to `python.exe`. |
| Prepare the shared-clock receiver and exit | Run `.\Start.ps1 -SharedClock -PrepareOnly`. |

## Timing and troubleshooting

Shared-clock mode follows the sender’s Precision Time Protocol (PTP) clock. When you add a speaker, the receiver can switch immediately to a clock it has already observed. If the old clock expires while the group is changing, the sound device can keep playing buffered audio for up to three seconds while the new clock locks. The receiver compares both clocks at the same point in the music. When their targets agree within 15 ms, the Rust audio callback keeps the sample position continuous and gradually corrects the difference. A pause, a seek, or a gap in incoming audio can still interrupt playback.

| What you see or hear | What to check |
| --- | --- |
| **书房** is missing from the AirPlay picker | Verify `-InterfaceAlias` is the adapter on the iPhone’s LAN. The receiver advertises on that adapter using Bonjour (mDNS). |
| The receiver reports `PTP could not bind UDP 319/320` | Run `Get-NetUDPEndpoint -LocalPort 319,320` and check `OwningProcess`. The shared-clock receiver needs both ports during playback. |
| Music takes a moment to start | AirPlay buffers ahead for grouped playback. In one iPhone session the sender requested 1.75 seconds. The default `-RealtimeCorrectionMs 250` brought the realtime target to about two seconds. |
| The receiver connects but is silent | Check the default Windows output device and look for `PTP: shared clock acquired` in the receiver terminal. |
| Audio cuts out during a speaker change | `clock handoff kept the PCM cursor` means the receiver continued from the next sample. The five-second reports count `missing PCM frames` when audio data ran out and `unscheduled output frames` when no playback timing covered the output. The latter also counts startup and pauses. |

Listening tests covered Apple Lossless (ALAC) and an iPhone playing to the PC and a second AirPlay 2 speaker together. In a logged iPhone session the Rust receiver converted 44.1 kHz audio for a 48 kHz Windows output. Across ten reporting intervals and 5,010 device callbacks it reported zero missing PCM frames. The receiver reacquired the shared clock after one loss of lock. Measuring the audible offset between rooms requires an acoustic recording.

## Development and tests

The complete receiver runs on Windows. CI builds and tests the Rust audio module on Windows, macOS and Linux, and runs the receiver integration tests on Windows. [GitHub Actions](https://github.com/HayatoKanee/airplay-everywhere/actions/workflows/test.yml)

With Python 3.12 and Cargo on your path, run the headless tests from the repository root. They cover RTP timestamp wraparound, resampling, queue backpressure, clock loss and recovery, and session handoff.

```powershell
cargo test --locked --manifest-path native/Cargo.toml
.\Start.ps1 -SharedClock -PrepareOnly
.\.runtime\venv\Scripts\python.exe -m unittest -v test_sync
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

The MIT license applies to this project’s original code and documentation. Setup downloads the OpenAirplay receiver at commit `6c343d3679ddb561c61566985acaaf587d0a3bd3` and the timing helpers and Windows fixes from Airplay2PC v0.1.1. `prepare.py` verifies both source archives by SHA-256 before `integrate.py` applies the local changes. The pinned OpenAirplay revision has no license file. Third-party material, including patch context, retains its original terms. [MIT license](LICENSE) · [Airplay2PC](https://github.com/mrk1987/Airplay2PC/tree/v0.1.1) · [OpenAirplay receiver](https://github.com/openairplay/airplay2-receiver/tree/6c343d3679ddb561c61566985acaaf587d0a3bd3)
