# Standalone receiver

[Download a release](../README.md#quick-start) or [build from source](#build-from-source). The examples below assume `airplay-everywhere` is on your path. For a portable build, use `./airplay-everywhere` in the extracted folder or `.\airplay-everywhere.exe` in Windows Terminal.

## Run at login

Place the executable in a permanent location first. Registration saves its path and the selected speaker options for your next login.

```sh
airplay-everywhere install --name "Living Room"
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

Multiroom mode advertises one AirPlay 2 speaker on the selected interface. The preferred control port is TCP 7000. Classic uses TCP 5000. Additional media ports are negotiated per session. PTP uses UDP 319 and 320. Keep the receiver off public networks. Setting the `CI` environment variable disables Bonjour in the protocol library.

| Feature | Verification |
| --- | --- |
| Windows | Release build, silent 48 kHz device callbacks, Bonjour discovery and RTSP control from a separate Mac |
| Classic audio | An iPhone connected to the Windows receiver and delivered non-silent audio to the output callback. Synthetic tests cover 44.1 kHz playback and resampling to 48 kHz |
| AirPlay 2 | The multiroom build completed pairing with an iPhone, received realtime ALAC and played through a Windows sound device. |
| Linux x86-64 | Ubuntu CI builds the package, tests an offline build and checks installation and removal. The 48 kHz output check used an ALSA null device. Physical playback unverified |
| Linux ARM64 and macOS | CI targets. Hardware playback unverified |
| Multiroom | On Windows, the 0.3.0 release candidate played alongside a HomePod from an iPhone. The listener confirmed sync, volume control and seeking. No acoustic offset was measured. |
| Android TV | No Android application or device test yet |
| Video and screen mirroring | Unsupported |

## Linux permissions

If the receiver reports **Permission denied** for UDP 319 or 320, the system may restrict low ports. For the root-owned Debian package executable, an administrator can grant [permission to bind privileged ports](https://man7.org/linux/man-pages/man7/capabilities.7.html) with `sudo setcap cap_net_bind_service=ep /usr/bin/airplay-everywhere`. This allows the program to bind other privileged ports too. Run the receiver as your normal desktop user.

Use [`sudo setcap -r /usr/bin/airplay-everywhere`](https://man7.org/linux/man-pages/man8/setcap.8.html) to remove the grant. Recheck after a package upgrade. Use `--single-room` for AirPlay 2 without PTP, or `--classic` for legacy senders. If the error is **Address already in use**, check whether a different PTP service is running.

Run `airplay-everywhere stop` and `airplay-everywhere uninstall` before removing a registered receiver with `sudo apt remove airplay-everywhere`. The package leaves per-user settings alone.

## Multiroom playback

AirPlay 2 with PTP synchronization is the default in 0.3. Pass `--multiroom` explicitly for compatibility with the previous preview. The [versioned shairplay library](../vendor/shairplay/VENDOR.md) delivers timestamped audio to the receiver. Pairing state is in memory.

On hosts that restrict low ports, the receiver must be able to bind both PTP ports. It joins the PTP multicast group on the selected interface and accepts timing data only from the sender and its listed peers on the local IPv4 subnet. It leaves the system clock alone.

For a listening test, start music from an iPhone on a HomePod, then select the computer as a second speaker. Run `airplay-everywhere status`. Look for `PTP realtime locked` or `PTP buffered locked` and rising rendered frame counts. A brief handoff can occur when the speaker group changes. The missing-frame count can rise during startup before the first scheduled samples arrive. Watch for continued increases during playback. Buffered seeks discard the requested RTP range when timestamps are available. Incomplete timing data triggers a full flush. The Windows listening test covered seeking during realtime playback. The buffered path has automated coverage only.

### Volume

The individual AirPlay slider controls this receiver. The group slider adjusts the group through the sender. The receiver never changes the Windows master volume. On first use it starts at −18 dB. It saves the last requested level, including mute, to `~/.airplay-everywhere/volume-db`. A sender can request a new level when connecting.

### Single-speaker playback

Use `--single-room` for AirPlay 2 without PTP, or `--classic` for classic AirPlay. Both modes use the same executable.

## Build from source

Install [Rust](https://rustup.rs/) 1.94 or later. Debian and Ubuntu also need `libasound2-dev` and `pkg-config`. In the repository root, run

```sh
cargo build --release --locked
cargo run --release --locked -- --name "Living Room"
```

The binary is in `target/release/`. To install it in Cargo’s bin directory, run `cargo install --locked --path .`. For offline builds, extract the matching `-source.tar.gz` release asset and follow `BUILD.md`.

## Development

```sh
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
```

Tests cover RTSP callbacks, PTP timing, timestamp wrap, seeks, audio quality and 30 hours of simulated device clock drift. The simulation measures software timing. Actual speaker offsets depend on the network, operating system and output hardware.

Run `airplay-everywhere --check` for a silent device check. Use a separate sender to verify discovery, grouped playback, volume, pause, seek and reconnect.

## Licensing

Original project code is [MIT licensed](../LICENSE). The [bundled library](../vendor/shairplay/VENDOR.md) declares LGPL-3.0-or-later and includes GPL-3.0-only code. Combined binaries are distributed under GPL version 3. Each release includes matching source, dependency archives, notices and rebuild instructions.
