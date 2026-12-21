# shairplay 0.13.0-ae.1

This directory contains the Rust library from [shairplay 0.13.0](https://github.com/metaneutrons/shairplay-rust/tree/6a5aa82fb9dad8a5c5e4b5a1277e676c0283f8b2) with the audio integration used by AirPlay Everywhere. The upstream README describes the full upstream project.

The import includes the library, bundled assets, test fixtures, license and provenance note. The manifest omits upstream workspace tooling, examples, dev dependencies and release settings. Cargo resolves the library as a pinned path dependency. No preparation step modifies the registry cache.

## Local changes

- `src/net/mdns.rs` and `src/raop/config.rs` provide the audio-only discovery profile.
- `src/raop/{connection,rtsp,server,types}.rs` carry the sender identity and optional timed audio session.
- `src/raop/{handlers_ap1,handlers_ap2}.rs` forward control events and session lifecycle changes.
- `src/raop/{buffered_audio,realtime_audio}.rs` deliver timestamped PCM and timing packets, with backpressure on buffered streams.

The library declares LGPL-3.0-or-later. File-specific notices remain in place, including GPL-3.0-only in `src/raop/config.rs`. See [LICENSE](LICENSE) and the upstream [provenance note](docs/fairplay-provenance.md).

## Updating

Compare against the exact upstream commit above. Review the ten integration files separately from the unmodified library. Preserve new upstream fixes and notices, advance the local version and the root dependency pin together, and refresh Cargo.lock. Run the root tests, including the RTSP loopback and timing tests, then repeat the grouped playback check in [the receiver guide](../../docs/receiver.md#multiroom-playback). Prefer a registry release once upstream exposes equivalent timing callbacks.
