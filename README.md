# AirPlay Everywhere

Play music from your iPhone through your computer’s speakers, on their own or in sync with a HomePod.

![A phone streaming music to a laptop and a pair of speakers](docs/receiver.jpg)

The receiver runs as a single Rust executable. AirPlay 2 multiroom playback has been tested on Windows. Linux and macOS support is experimental.

## Quick start

Install [Rust](https://rustup.rs/) 1.94 or later, Git and tar. On Debian and Ubuntu, also install `libasound2-dev` and `pkg-config`. Run from the repository root.

```sh
cargo run --locked --example prepare_multiroom
cargo --config .cargo/multiroom.toml run --release --locked --target-dir target/multiroom -- --multiroom --name "Living Room"
```

On your iPhone, open **Control Center → AirPlay** and select **Living Room**. For multiroom playback, leave the other speakers selected. Use the individual sliders to balance the rooms.

Keep the terminal open while listening. The executable is in `target/multiroom/release/`. Run it with `--list` to choose a network adapter or `--classic` for single-speaker playback.

[Setup and troubleshooting](docs/receiver.md) · [Original Python receiver](docs/multiroom.md) · [License](LICENSE)
