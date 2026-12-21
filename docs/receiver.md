# Standalone receiver

[Download a release](../README.md#quick-start) or [build from source](#build-from-source). The examples below assume `airplay-everywhere` is on your path. For a portable build, use `./airplay-everywhere` in the extracted folder or `.\airplay-everywhere.exe` in PowerShell.

## Run at login

Place the executable in a permanent location first. Registration saves its path and the selected speaker options for your next login.

```sh
airplay-everywhere install --multiroom --name "Living Room"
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
| Linux x86-64 | Both Rust builds passed their functional tests on Ubuntu 26.04. The 48 kHz output check used an ALSA null device. Physical playback unverified |
| Linux ARM64 and macOS | CI targets. Hardware playback unverified |
| Multiroom | An iPhone played to Windows and a HomePod together. The listener confirmed sync, volume control and the speaker icon. No acoustic offset was measured. |
| Android TV | No Android application or device test yet |
| Video and screen mirroring | Unsupported |

## Linux permissions

If `--multiroom` reports **Permission denied** for UDP 319 or 320, the system may restrict low ports. For the root-owned Debian package executable, an administrator can grant [permission to bind privileged ports](https://man7.org/linux/man-pages/man7/capabilities.7.html) with `sudo setcap cap_net_bind_service=ep /usr/bin/airplay-everywhere`. This allows the program to bind other privileged ports too. Run the receiver as your normal desktop user.

Use [`sudo setcap -r /usr/bin/airplay-everywhere`](https://man7.org/linux/man-pages/man8/setcap.8.html) to remove the grant. Recheck after a package upgrade. Alternatively, use `--classic` without PTP. If the error is **Address already in use**, check whether a different PTP service is running.

Run `airplay-everywhere stop` and `airplay-everywhere uninstall` before removing a registered receiver with `sudo apt remove airplay-everywhere`. The package leaves per-user settings alone.

## Multiroom playback

Multiroom mode uses the default audio profile of [shairplay 0.13.0](https://docs.rs/crate/shairplay/0.13.0) with AirPlay 2 enabled. The preparation command verifies the published crate and applies [the receiver adapter](../multiroom.patch) to a private copy under `.runtime/`. The Cargo registry stays untouched. Repeat preparation after updating the adapter. Pairing state is in memory.

On hosts that restrict low ports, the receiver must be able to bind both PTP ports. It joins the PTP multicast group on the selected interface and accepts timing data only from the sender and its listed peers on the local IPv4 subnet. It leaves the system clock alone.

For a listening test, start music from an iPhone on a HomePod, then select the computer as a second speaker. Run `airplay-everywhere status`. Look for `PTP realtime locked` or `PTP buffered locked` and rising rendered frame counts. A brief handoff can occur when the speaker group changes. The missing-frame count can rise during startup before the first scheduled samples arrive. Watch for continued increases during playback. Buffered flushes currently reset the entire audio queue. Sample-accurate buffered seeking is unverified.

### Volume

The individual AirPlay slider controls this receiver. The group slider adjusts the group through the sender. The receiver never changes the Windows master volume. On first use it starts at −18 dB. It saves the last requested level, including mute, to `~/.airplay-everywhere/volume-db`. A sender can request a new level when connecting.

### Classic playback

Use `airplay-everywhere --classic --name "Living Room"` for a single speaker. A smaller build is available with `cargo build --release --locked`. That build in `target/release/` lacks the multiroom adapter and has limited AirPlay 2 compatibility. Use `--classic` with it.

## Build from source

Install [Rust](https://rustup.rs/) 1.94 or later, Git and tar. On Debian or Ubuntu, also install `libasound2-dev` and `pkg-config`. Run from the repository root.

```sh
cargo run --locked --example prepare_multiroom
cargo --config .cargo/multiroom.toml run --release --locked --target-dir target/multiroom -- --multiroom --name "Living Room"
```

The executable is in `target/multiroom/release/`. For offline builds, use the `-source.tar.gz` release asset and follow its `BUILD.md`.

## Development

```sh
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
cargo run --locked --example prepare_multiroom
cargo --config .cargo/multiroom.toml clippy --locked --all-targets -- -D warnings
cargo --config .cargo/multiroom.toml test --locked
```

The tests run without a sound card. For a device check, run `airplay-everywhere --check`. For an end-to-end test, use a separate sender to verify discovery, music playback, volume, pause, seek and reconnect. Record the sender OS, receiver OS, output device and mode.

Original project code is [MIT licensed](../LICENSE). The [shairplay crate](https://docs.rs/crate/shairplay/0.13.0) declares LGPL-3.0-or-later. Modified third-party files in `multiroom.patch` retain their upstream license notices, including file-specific SPDX identifiers.
