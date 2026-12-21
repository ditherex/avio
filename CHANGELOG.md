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
- Windows Media Foundation probing (#19): local inputs are probed through the
  installed container handlers instead of `.mp4` only, selecting at most one
  video stream and one audio stream that negotiate to NV12 and PCM16
  respectively and pass the reader's format validation. Unsupported video color
  matrices or nominal ranges are rejected. Portable WAV and Y4M
  readers keep priority. Unsupported inputs return `Error::Unsupported`, so the
  registry falls back to the next reader.
- Threaded decode worker (#20): each `Player` session decodes on its own
  `media-decode` thread, with seek flush and a join on close.
- Player events, speed and media info in the Rust API (#20): `PlayerEvent`
  through `next_event()` and `drain_events()`, `set_speed` and `speed` within
  `SPEED_RANGE` (0.25 to 4.0), `media_info()`, `duration()`, and `Error::kind()`.
- C API properties and events (#20): `media_set_volume`, `media_get_volume`,
  `media_set_muted`, `media_get_muted`, `media_set_speed`, `media_get_speed`,
  `media_get_state`, `media_get_position`, `media_get_duration`,
  `media_get_media_info` and `media_next_event`.

### Changed

- The repository's default branch is now `master`. The archived prototype stays
  on `main`.
