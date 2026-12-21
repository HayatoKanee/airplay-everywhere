# AirPlay Everywhere

Play music from your iPhone through your computer’s speakers.

![A phone streaming music to a laptop and a pair of speakers](docs/receiver.jpg)

The standalone Rust receiver plays classic AirPlay audio without Python. For synchronized speakers, use the [original multiroom receiver](docs/multiroom.md) or try the [Rust AirPlay 2 preview](docs/receiver.md#experimental-airplay-2).

## Quick start

Install [Rust](https://rustup.rs/) 1.94 or later. On Debian and Ubuntu, also install `libasound2-dev` and `pkg-config`.

Run this command from the repository root.

```sh
cargo run --release --locked -- --classic --name "Living Room"
```

On the same trusted network, play a song on your iPhone. Open **Control Center → AirPlay → Living Room**. Keep the terminal open while listening. Press **Ctrl+C** to stop.

## Troubleshooting

- **Speaker missing?** Run `airplay-everywhere --list` and select your network adapter with `--interface`. Check that the firewall allows the receiver on your home network.
- **No sound?** Run `airplay-everywhere --check` to test the default output silently.

The executable is in `target/release/`. See [startup and compatibility](docs/receiver.md) for login settings, platform tests and limitations.

[MIT license](LICENSE) · [Protocol library](https://github.com/metaneutrons/shairplay-rust)
