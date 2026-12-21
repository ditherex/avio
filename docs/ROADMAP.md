# Playback milestones

The initial Rust and C playback paths were first merged into `rewrite/v2`, which also keeps the architecture proposal. Active development now merges into `master`, the default branch. The prototype is retained on `main`.

## 1. Windows SDR playback and portable readers

The merged implementation's [Playback workflow](https://github.com/ditherex/avio/actions/runs/47998516062) passed on Ubuntu and Windows Server 2022. The Ubuntu job also checked the Windows MSVC target. The Windows job exercised the Media Foundation fixture and WARP rendering, including BT.601, BT.709 and BT.2020 in limited and full range. The [dependency workflow](https://github.com/ditherex/avio/actions/runs/47998515947) passed on the same commit.

WASAPI acceptance requires a default Windows render endpoint. On that host, set `MEDIA_REQUIRE_WASAPI=1` and run `cargo xtask test` from the developer shell. Verify the device-clock test and the C host's MP4 playback with audio, including pause, seek and drain. Record actual endpoint execution alongside the run result. The [hosted endpoint probe](https://github.com/ditherex/avio/actions/runs/48025603832) reported zero sound devices on both Windows Server 2022 and 2025 with the Windows audio services running. Both jobs skipped WASAPI execution.

The development baseline uses original checksummed media fixtures, a cbindgen-generated header, separate fuzz and benchmark projects, and integration tests through the public entry points.

## 2. Windows hardware video

The Windows reader and renderer can negotiate hardware decoding on a shared D3D11 device. An adapter with H.264/NV12 decoding and the required video-processor conversion is required to exercise direct presentation. Hold the decoder's texture and subresource until the renderer finishes using them. Use the existing CPU-frame path when negotiation fails. The direct route uses the decoder surface as the input to VideoProcessorBlt. Confirm this on a physical adapter and collect video-decode engine activity. Verify supported formats, seek and resize, and record physical-GPU results separately from WARP. Evaluate HDR after the SDR texture path is established.

The [Windows hardware video proposal](decisions/0003-windows-hardware-video.md) records negotiation, surface lifetime and acceptance criteria.

## 3. Linux Vulkan and macOS Metal

The Linux Vulkan adapter presented the portable Y4M fixture on Xvfb with Mesa Lavapipe. Pixel readback before and after resize verified the presented image. The PipeWire sink drained the WAV fixture through a private virtual audio route. The next acceptance run uses physical GPU and audio devices.

The macOS plugins render video in an AppKit Metal window and send PCM to CoreAudio. Rust cross-checks cover both Apple silicon and Intel. Native device playback remains to be verified.

## 4. API and release

Set the published Rust facade name, version and document the public Rust and C interfaces, and establish a compatibility baseline. Design a versioned C interface for dynamically loaded plugins. Keep in-process Rust traits within the host build.

## Development tooling evidence

The portable reader harness completed a coverage-guided smoke run on Linux x86-64 using cargo-fuzz 0.13.2, stable Rust 1.100.1, and Clang compiler-rt 19.1.7. It ran 4,096 iterations without a crash. Both committed portable fixtures seeded the run. The separate benchmark smoke run completed its four cases.

The benchmark workspace uses a standard-library harness under the project's license allowlist. The upstream Criterion dependency graph includes Unicode-3.0 terms. The compiler-based unsafe diagnostics and RustSec checks run in the dependency workflow.
