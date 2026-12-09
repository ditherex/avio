# Changelog

All notable changes to this project are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project does not yet publish versioned releases.

## [Unreleased]

### Added

- Windows playback: Media Foundation reader for MP4 with H.264 and AAC, D3D11
  presentation with WARP fallback, and WASAPI shared-mode audio.
- Windows D3D12 renderer behind an opt-in path, and NV12 surface sharing with the
  D3D11 video processor when the adapter supports it.
- Linux playback: Vulkan presentation on Wayland and X11, opt-in OpenGL ES on
  X11, and PipeWire audio loaded at runtime.
- Optional wgpu Vulkan video adapter.
- macOS playback: AVFoundation reader, Metal presentation in an AppKit window,
  and CoreAudio Audio Queue output.
- Software video renderer for Linux and Windows.
- Portable `raw-media` readers for RIFF/WAVE PCM and YUV4MPEG2 planar video.
- `playback-core` runtime `Registry` and `Player`, with capability-based
  component selection and per-session snapshots of the registry.
- `playback` Rust facade (`PlayerBuilder`) and runnable examples.
- C interface `media-capi` with the `media` library and `include/media.h`.
- `xtask` automation for `check`, `test`, and `windows-check`, and a dependency
  policy in `deny.toml`.

### Changed

- The repository's default branch is now `master`. The archived prototype stays
  on `main`.
