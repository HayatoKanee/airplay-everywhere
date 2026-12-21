# Standalone receiver

Build from the repository root with `cargo build --release --locked`. The commands below assume that `target/release/airplay-everywhere` is on your path. On Windows the filename ends in `.exe`.

## Run at login

Place the executable in a permanent location first. Registration saves its path and the selected speaker options for your next login.

```sh
airplay-everywhere install --name "Living Room"
airplay-everywhere status
```

Windows uses the current user’s Run key, Linux uses a systemd user unit, and macOS uses a LaunchAgent. The receiver uses that user’s default sound device. It retries when the audio device or network is unavailable. A sender may need to reconnect after an interruption.

`status` reports the login registration, current listener, cumulative audio counters and the last 16 control events in UTC. It omits client addresses, headers, request bodies and media. These details reset when the process exits.

If a speaker appears but cannot connect, check `status` immediately after selecting it. A new connection shows that the sender reached the control port. A successful `SETUP` shows that the receiver accepted the session. Rising rendered frame counts mean audio reached the output callback. Only a listening test can confirm audible playback.

To stop playback and remove startup registration, run

```sh
airplay-everywhere stop
airplay-everywhere uninstall
```

Neither command deletes the executable. To change startup settings, uninstall the entry and install it again.

## Network and playback

Use a trusted home network. There is no access PIN. The receiver automatically selects a single active private IPv4 address. If several are active, run `--list`. Use `--interface "Ethernet"` with the adapter name shown to follow DHCP changes, or `--bind 192.168.1.12` to require a specific address. Pass the same option to `install` to save that choice.

The control listener and Bonjour advertisements use the selected interface. The protocol library manages additional media and timing sockets. It may listen for timing packets on UDP 319 and 320. Keep the receiver off public networks. Setting the `CI` environment variable disables Bonjour in the protocol library.

| Feature | Verification |
| --- | --- |
| Windows | Release build, silent 48 kHz device callbacks, local discovery of both service records, Bonjour resolution and RTSP control from a separate Mac |
| Classic audio | Synthetic stereo PCM over loopback at 44.1 kHz, with a second test resampling to 48 kHz |
| AirPlay 2 | Experimental. Pairing and audio from a current iPhone need device testing |
| Linux x86-64 | Ubuntu 26.04 passed the tests and a 48 kHz callback check with an ALSA null device. Physical playback unverified |
| Linux ARM64 and macOS | CI targets. Hardware playback unverified |
| Multiroom | Available through the [original receiver](multiroom.md) on Windows |
| Video and screen mirroring | Unsupported |

The standalone build uses [shairplay](https://docs.rs/crate/shairplay/0.13.0) with only its `ap2` feature enabled. Sessions and pairing state are in memory. The library can advertise capabilities that are unavailable with FairPlay disabled. Senders requiring that negotiation cannot connect. Its PCM callbacks do not supply the shared clock needed for synchronized playback.

## Development

```sh
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
```

The tests run without a sound card. For a device check, run `airplay-everywhere --check`. For an end-to-end test, use a separate sender to verify discovery, music playback, volume, pause, seek and reconnect. Record the sender OS, receiver OS, output device and mode. Test grouped playback separately with the original receiver.

Original project code is [MIT licensed](../LICENSE). The [shairplay library](https://github.com/metaneutrons/shairplay-rust/blob/main/LICENSE) is LGPL-3.0-or-later. Third-party code retains its own terms.
