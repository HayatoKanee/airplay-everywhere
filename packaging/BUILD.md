# Rebuilding the release

This archive includes the receiver source, the versioned protocol library under `vendor/shairplay`, the locked Cargo archives for Windows x64 and Linux amd64, and the matching registry index entries. See `CRATES.txt` for the package list. The separate `THIRD-PARTY.txt` release asset contains notices and license texts.

Install stable Rust 1.94 or newer and a native linker. Linux builds also require ALSA development headers and pkg-config. On Windows use the x64 MSVC toolchain. In Bash or Git Bash, start in the extracted folder.

```bash
export CARGO_HOME="$PWD/cargo-home" CARGO_NET_OFFLINE=true
export CARGO_PROFILE_RELEASE_STRIP=symbols
target=$(rustc -vV | sed -n 's/^host: //p')
if [[ "$target" == x86_64-pc-windows-msvc ]]; then
    export RUSTFLAGS="-C target-feature=+crt-static"
fi
cargo build --release --locked --target "$target"
cargo test --release --locked --target "$target"
```

To relink the receiver with changes to the protocol library, edit `vendor/shairplay` and repeat the build. The binary is in `target/<target>/release/`. See `.github/workflows/release.yml` for the build environments and packaging steps. Rebuilding with a different compiler or SDK may change the file hash.
