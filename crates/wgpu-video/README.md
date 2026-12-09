# wgpu video presentation

This optional Rust adapter uses wgpu's Vulkan backend on Linux. Enable the
`vulkan` feature and register `wgpu_video::VideoFactory::new(window, width,
height)` with the playback registry. Supply an `Arc` to a window that
implements the raw display and window handle traits. The dimensions are in
physical pixels. Keep the host window and display valid during playback and
forward nonzero size changes to `Player::resize`. This lets the renderer redraw
its last frame while paused. The factory creates a device and surface for each
session. Device loss or a surface loss detected during texture acquisition
requires reopening playback. Surface loss during presentation is reported
when a later texture acquisition detects it.

The renderer uploads CPU-visible YUV420p, NV12, RGBA8, and BGRA8 planes
using their row strides. A WGSL shader applies the BT.601, BT.709, or BT.2020 SDR
matrix and full or limited range for YUV. The renderer scales the frame to fit
the window with black bars and uses FIFO presentation. This backend has no GPU
frame import or HDR support.

A zero-sized, outdated, timed-out or occluded surface defers submission.
Only the newest CPU frame is retained, and uploads occur only after successful
surface acquisition. Each player poll makes at most one retry, including while
paused. Pending submission keeps the session alive through EOF; completion is
reported by `PollOutcome::video_presented` only after platform submission, not
display scanout. Continue polling and restore the surface, or explicitly close
or seek to cancel pending work. No compatible Vulkan adapter is `Unsupported`,
so the registry can select another registered renderer.

`Player::resize` accepts nonzero sizes; forward the restored size after
minimization. A zero initial factory size or direct renderer resize suppresses
drawing until a nonzero size is supplied. If `Player::close` fails while
flushing a lost output, it still releases the old session and leaves the
player `Closed`. Likewise a replacement `open` reports that cleanup error
without opening the next input; handle it and call `open` again to retry.

Direct renderer resize rejects dimensions above the selected device limit
before mutating the surface. Through `Player::resize`, any renderer error,
including that `Unsupported` rejection, follows the player's common terminal
output-error policy: the session is released and becomes `Failed`. Reopen
playback after handling the error. The generic player cannot assume that an
`Unsupported` error from an arbitrary adapter is failure-atomic.

## Run the X11 example

A working X11 display and a Vulkan driver with window presentation support are
required. The example uses the portable reader and custom video renderer, with
audio output disabled.

```sh
cargo run --locked -p wgpu-video --features vulkan --example play_wgpu -- tests/fixtures/planar.y4m
```

Press Space to pause or resume. Press Escape or close the window to exit. You
can resize the window while paused.

## Validation

On Debian 13 x86-64, the example presented all four frames of the checked-in
Y4M fixture and reached EOF using Xvfb 21.1.16, Mesa Lavapipe 25.0.7, and the
Khronos Vulkan validation layer 1.4.309 with synchronization validation. X11
readback of an odd-sized BT.601 limited-range frame measured RGB `(254, 0, 0)`
in the image and `(0, 0, 0)` in the bars at 640×360, 320×180, and 230×390
while paused. Playback resumed and reached EOF. Additional window readback
verified red pixels in padded NV12, RGBA8, and BGRA8 uploads. A probe sent 48
720p frames while the surface size was zero. After restoring the size, window
readback confirmed the newest frame appeared. The runs emitted no validation
diagnostics. Physical GPUs and native Wayland remain unverified.

## Automated regression coverage

On Debian/Ubuntu, install `xvfb xauth libxkbcommon-x11-0 mesa-vulkan-drivers
vulkan-tools imagemagick`, then run from the workspace root:

```sh
bash scripts/test-wgpu-x11.sh
```

The Linux CI job runs this strict feature-enabled path. The wrapper and
generated fixtures require a real root-owned `/tmp` (sticky if group/other-writable) and ignore inherited
temporary roots when creating their private directories. It selects Lavapipe,
verifies the software Vulkan device, creates real X11 surfaces and compares
window pixels with an independent RGB reference. Missing display, driver or
capture tools fail instead of counting as a successful test. Coverage includes
padded odd-sized YUV420p/NV12 at all three matrices and both ranges, RGBA/BGRA,
latest deferred frame recovery, flush, paused resize, seek, final-frame drain,
EOF/reopen, registry fallback with an invalid ICD, and the graphical example.
Portable player tests separately inject deferred completion and terminal errors.
This is software Vulkan coverage, not physical-GPU, native Wayland or injected
device/surface-loss validation.

## References and licenses

The [pinned wgpu DXGI helper](../../refs/REFS.md) informed the separation
between window ownership and presentation configuration. The adapter and WGSL
shader are original, with no upstream source copied. The direct dependencies
are wgpu 31.0 and pollster 1.0 under MIT or Apache-2.0. The example uses winit
0.30 under Apache-2.0.
