# macOS Metal video output

Register `apple_video::VideoFactory::new(width, height, title)` in a playback
registry. Open the player and poll it on the macOS main thread in a GUI session.
The window starts at the requested content size in backing pixels. AppKit
events drive user resizing, and `Player::resize` changes the content size in
pixels. The renderer updates the Metal drawable for the current display scale
and keeps the most recent image available for resize while paused.

Metal shaders sample CPU-visible RGBA8, BGRA8, YUV420p and NV12 frames. For
YUV frames, they apply the BT.601, BT.709 or BT.2020 SDR matrix at full or
limited range. The window treats the resulting RGB as sRGB and scales the
image to fit with black bars. The player supplies the presentation timing.
The renderer accepts CPU frames with SDR metadata. One command buffer is
submitted at a time and completes before upload textures can be reused.
This crate has no audio backend or source-primaries and transfer-function
conversion.

The APIs require macOS 10.15 or later and a Metal-capable GPU. Validation
used Rust 1.100.1 on Linux. Both `aarch64-apple-darwin` and
`x86_64-apple-darwin` passed cross-target Cargo checks and Clippy. Linux
does not load the Apple frameworks. Native linking, shader compilation, and
playback in a macOS GUI session still need a native Apple runner.

## Safety audit

The factory owns only Rust configuration. AppKit work requires an
`objc2::MainThreadMarker`, and the retained AppKit objects keep the renderer
thread-affine. Rust owns the NSWindow, so AppKit's release-on-close behavior is
disabled. The delegate notification records a close without calling the player
reentrantly. The renderer dispatches at most 64 queued AppKit events per poll
and defers to the host's event loop when one is already running. A standalone
polling host uses the shared macOS application and activates it when opening
the playback window.

The renderer validates every CPU plane before constructing upload pointers.
Each pending Metal command holds its drawable, pipeline and texture resources.
The renderer waits for completion before it updates or drops any active
texture. Framework calls borrow temporary Rust memory only when the framework
copies the bytes before returning. Each unsafe call documents its local
preconditions.

## References

Makepad at `15cf31c3a0f67f762acf7c382b8322554b6415d3` informed drawable
ownership and submission sequencing. Inspected
`platform/hal/src/backend/apple/metal/layers.rs` and
`platform/hal/src/backend/apple/metal/frame.rs`. Rune at
`d0c63fe0c1cc113fa5f2d42e98ffd751a62c241b` describes runtime versus
precompiled shader libraries in `crates/rune/src/render/metallib.rs`.
This renderer compiles its own Metal source with the platform API and copies
no reference code or shader assets.
