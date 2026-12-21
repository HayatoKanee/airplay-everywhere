# Standalone receiver

Build from the repository root with `cargo build --release --locked`. The commands below assume that `target/release/airplay-everywhere` is on your path. On Windows the filename ends in `.exe`.

## Run at login

Place the executable in a permanent location first. Registration saves its path and the selected speaker options for your next login.

```sh
airplay-everywhere install --classic --name "Living Room"
airplay-everywhere status
```

Windows uses the current user’s Run key, Linux uses a systemd user unit, and macOS uses a LaunchAgent. The receiver uses that user’s default sound device. It retries when the audio device or network is unavailable. A sender may need to reconnect after an interruption.

`status` reports the login registration, current listener, cumulative audio counters and the last 16 control events in UTC. It omits client addresses, headers, request bodies and media. These details reset when the process exits.

If a speaker appears but cannot connect, check `status` immediately after selecting it. A new connection shows that the sender reached the control port. For AirPlay 2, check for `Encrypted RTSP transport activated` after the pairing requests. An HTTP 200 alone cannot confirm pairing. Look for `SETUP` next. Rising rendered frame counts mean audio reached the output callback. Only a listening test can confirm audible playback.

To stop playback and remove startup registration, run

```sh
airplay-everywhere stop
airplay-everywhere uninstall
```

Neither command deletes the executable. To change startup settings, uninstall the entry and install it again.

## Network and playback

Use a trusted home network. There is no access PIN. The receiver automatically selects a single active private IPv4 address. If several are active, run `--list`. Use `--interface "Ethernet"` with the adapter name shown to follow DHCP changes, or `--bind 192.168.1.12` to require a specific address. Pass the same option to `install` to save that choice.

The receiver keeps a random public speaker ID in `~/.airplay-everywhere/speaker-id`. Classic and AirPlay 2 share this ID so a restart or profile change preserves the speaker’s identity in discovery. The file contains no pairing keys.

The control listener and Bonjour advertisements use the selected interface. The protocol library manages additional media and timing sockets. It may listen for timing packets on UDP 319 and 320. Keep the receiver off public networks. Setting the `CI` environment variable disables Bonjour in the protocol library.

| Feature | Verification |
| --- | --- |
| Windows | Release build, silent 48 kHz device callbacks, local discovery of both service records, Bonjour resolution and RTSP control from a separate Mac |
| Classic audio | An iPhone connected to the Windows receiver and delivered non-silent audio to the output callback. Synthetic tests cover 44.1 kHz playback and resampling to 48 kHz |
| AirPlay 2 | In an iPhone test, discovery worked and the connection closed after two pairing requests, before audio setup. The cause remains under investigation. |
| Linux x86-64 | Both Rust builds passed their functional tests on Ubuntu 26.04. The 48 kHz output check used an ALSA null device. Physical playback unverified |
| Linux ARM64 and macOS | CI targets. Hardware playback unverified |
| Multiroom | Tested on Windows with the [original receiver](multiroom.md). The Rust preview passed local RTSP and simulated clock tests on Windows and Linux |
| Video and screen mirroring | Unsupported |

## Experimental AirPlay 2

The standard build uses [shairplay 0.13.0](https://docs.rs/crate/shairplay/0.13.0) for AirPlay 2 when you omit `--classic`. It plays a single stream. Pairing state is in memory. FairPlay and video are disabled. Senders requiring FairPlay cannot connect.

For the standalone **multiroom preview**, install Git and tar alongside Rust. Run these commands from the repository root.

```sh
cargo run --locked --example prepare_multiroom
cargo --config .cargo/multiroom.toml test --locked
cargo --config .cargo/multiroom.toml build --release --locked --target-dir target/multiroom
target/multiroom/release/airplay-everywhere --multiroom --name "Living Room"
```

The preparation step verifies the published crate, unpacks a private copy under `.runtime/` and applies [our changes](../multiroom.patch). It leaves the Cargo registry untouched. Repeat it after updating the patch. The preview uses the original Rust renderer and runs without Python. Run one receiver at a time.

The preview needs UDP ports 319 and 320 for the shared clock. It joins the PTP multicast group on the selected interface and accepts timing data from the sender and its listed peers on the local IPv4 subnet. Check the host firewall and local port permissions. The receiver leaves the system clock alone.

To test with an iPhone, select this receiver alone first, then add a HomePod. Run `airplay-everywhere status`. Look for `PTP`, `locked` and increasing rendered frame counts. Listen for an echo as you add or remove a speaker, pause, resume and seek. A clock lock alone cannot confirm acoustic alignment.

The tests exercise RTSP setup, realtime and buffered timing, clock changes and expiry. The preview treats a buffered flush as a full queue reset. Sample-accurate seeking and playback with an actual HomePod remain unverified.

## Development

```sh
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
```

The tests run without a sound card. For a device check, run `airplay-everywhere --check`. For an end-to-end test, use a separate sender to verify discovery, music playback, volume, pause, seek and reconnect. Record the sender OS, receiver OS, output device and mode.

Original project code is [MIT licensed](../LICENSE). The [shairplay library](https://github.com/metaneutrons/shairplay-rust/blob/main/LICENSE) is LGPL-3.0-or-later. The changes in `multiroom.patch` are provided under the same LGPL-3.0-or-later terms as the library. Third-party code retains its own terms.
