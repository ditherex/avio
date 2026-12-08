# Media playback library

A Rust playback library with an in-process plugin registry and an original C interface. Hosts select readers and outputs through the registry. The player owns the playback timeline, queue limits, and pause, seek, and end-of-stream state.

## Playback today

- Portable Rust readers support integer PCM in RIFF/WAVE and progressive 8-bit 4:2:0 Y4M. Linux can exercise both formats with the headless Rust and C APIs.
- The Windows reader uses Media Foundation for H.264 and AAC in MP4. D3D11 presents SDR frames in a resizable window and uses WARP when requested or when hardware initialization fails. The renderer converts video into BGRA on the CPU and uploads it to the swap chain.
- WASAPI implements shared-mode output and supplies the audio clock. Native acceptance requires a Windows render endpoint. The hosted CI job can report a skip when its runner has no endpoint.

## Build and verify

Use stable Rust from the repository root. In the cloud, activate the rewrite toolchain with `source /workspace/.media-tools/env.sh`.

```sh
cargo xtask check
cargo xtask test
cargo xtask windows-check
```

The test task runs the existing Rust integration suites and builds and runs the C example. On Windows, use an x64 Visual Studio developer shell. See the [C interface instructions](crates/media-capi/README.md) and [fixture provenance](tests/fixtures/README.md).

Run the headless Rust example with `cargo run --locked -p playback --example play -- --headless tests/fixtures/planar.y4m`. On Windows use `cargo run --locked -p playback --example play -- tests/fixtures/sample.mp4` for window and audio playback. The example accepts `pause`, `resume`, `seek SECONDS`, and `quit` from an interactive terminal.

## Design and development

The architecture and first implementation live on `rewrite/v2`. The prototype history remains accessible from `main`.

- [Architecture](docs/ARCHITECTURE.md)
- [Milestones and acceptance](docs/ROADMAP.md)
- [Decisions](docs/decisions/)
- [Pinned engineering references](refs/REFS.md)

## Windows examples

Run these from the repository root in an x64 Visual Studio developer PowerShell with stable Rust. The audio example uses the default multimedia render endpoint.

```powershell
cargo run --locked -p playback --example windows_audio
cargo run --locked -p playback --example windows_video -- --warp
cargo run --locked -p playback --example play -- 'C:\Videos\clip.mp4'
```

The audio example defaults to the included PCM WAV. The video example defaults to the included H.264 MP4 and renders video without opening an audio endpoint. Omit `--warp` to try hardware D3D11 first. Either example also accepts a file path. For a longer clip, use the combined `play` example and enter the playback commands in the terminal.
