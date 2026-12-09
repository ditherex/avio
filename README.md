# Media playback library

A Rust playback library with an in-process plugin registry and an original C interface. Hosts select readers and outputs through the registry. The player owns the playback timeline, queue limits, and pause, seek, and end-of-stream state.

## Native backends

| Platform | Media input | Video output | Audio output |
| --- | --- | --- | --- |
| Windows 10 and later | Media Foundation H.264/AAC MP4, WAV, Y4M | D3D11 by default with hardware-first selection and WARP fallback. Opt-in D3D12 with hardware or WARP | WASAPI shared mode |
| Linux | WAV, Y4M | Vulkan on native Wayland or X11. Opt-in OpenGL ES on X11 | PipeWire |
| macOS | AVFoundation H.264/AAC MP4, WAV, Y4M | Metal in an AppKit window | CoreAudio Audio Queue Services |

On compatible Windows hardware, Media Foundation and the D3D11 video processor can share decoder NV12 surfaces. The processor reads the surface and writes to the swap chain without uploading decoded pixels from the CPU. The playback example reports `shared_video_device: true` when this path was selected. Unsupported configurations use the CPU-frame reader and renderer path.

Linux desktop playback defaults to Vulkan and requires a Vulkan ICD and a display server. It prefers native Wayland when `WAYLAND_DISPLAY` is set and can fall back to X11 or XWayland through `DISPLAY`. The OpenGL ES example requires EGL 1.5, OpenGL ES 3, and the EGL XCB platform extension. Audio requires a running PipeWire session with an output. macOS desktop video requires a Metal device and the process main thread. Use `--headless` to run a portable input without a display or audio endpoint.

## Build and verify

Use stable Rust from the repository root. The minimum supported Rust version is 1.88. [CONTRIBUTING.md](CONTRIBUTING.md) describes the full setup and the checks to run before opening a pull request.

```sh
cargo xtask check
cargo xtask test
cargo xtask windows-check
```

The test task runs the existing Rust integration suites and builds and runs the C example. On Windows, use an x64 Visual Studio developer shell. See the [C interface instructions](crates/media-capi/README.md) and [fixture provenance](tests/fixtures/README.md).

Run the headless Rust example with `cargo run --locked -p playback --example play -- --headless tests/fixtures/planar.y4m`. On Windows use `cargo run --locked -p playback --example play -- tests/fixtures/sample.mp4` for window and audio playback. The example accepts `pause`, `resume`, `seek SECONDS`, and `quit` from an interactive terminal.

## Design and development

`master` is the active implementation branch and GitHub's default branch. `rewrite/v2` remains working during the transition. The archived prototype is kept on `main`.

- [Architecture](docs/ARCHITECTURE.md)
- [Milestones and acceptance](docs/ROADMAP.md)
- [Decisions](docs/decisions/)
- [Pinned engineering references](refs/REFS.md)

## Contributing and project policies

- [Contributing guide](CONTRIBUTING.md)
- [Code of conduct](CODE_OF_CONDUCT.md)
- [Security policy](SECURITY.md)
- [Changelog](CHANGELOG.md)

avio is released under the [MIT License](LICENSE).

## Windows examples

Run these from the repository root in an x64 Visual Studio developer PowerShell with stable Rust. The audio example uses the default multimedia render endpoint.

```powershell
cargo run --locked -p playback --example windows_audio
cargo run --locked -p playback --example windows_video -- --warp
cargo run --locked -p playback --example windows_d3d12 -- --warp
cargo run --locked -p playback --example play -- 'C:\Videos\clip.mp4'
```

The audio example defaults to the included PCM WAV. Both video examples default to the included H.264 MP4 and render video without opening an audio endpoint. Omit `--warp` to select the default D3D12 hardware adapter or try hardware D3D11 first, depending on the example. Each example accepts a file path. For a longer clip, use the combined `play` example and enter the playback commands in the terminal.

Rust hosts can register `playback::d3d12::VideoFactory` through `PlayerBuilder::headless().registry()` to select D3D12 explicitly. The adapter presents CPU-visible SDR frames in a resizable window. See the [D3D12 adapter notes](crates/windows-d3d12/README.md) for format, ownership, and validation details.

## Interactive Windows D3D11 player

The standalone [`windows_player`](docs/WINDOWS_PLAYER.md) example has native
Open/Reload/Play/Mute/Fullscreen/Quit menu controls, keyboard and mouse input,
WASAPI sound, and a window that stays open after EOF or an unsupported file.
Start it with a native file picker or pass a Unicode path:

```powershell
cargo run --locked -p playback --example windows_player
cargo run --locked -p playback --example windows_player -- 'C:\Videos\clip.mp4'
cargo run --locked -p playback --example windows_player -- --warp
```

This is an interactive host example, not additional codec support or a claim
of libmpv/libvlc API parity. See the guide for supported formats and validation.

## Linux OpenGL ES example

Run `cargo run --locked -p playback --example gles` from the repository root with an X11 `DISPLAY` set. The example registers the `gles` renderer and opens the included Y4M fixture in a resizable window. Pass `-- FILE` to play another Y4M file. See the [OpenGL ES adapter notes](crates/linux-gl/README.md).
