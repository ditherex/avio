# Linux Vulkan presentation

Register `linux_video::VideoFactory::new(width, height, title)` in a playback
registry to create one owned, resizable X11 window for the session. The renderer
uses the system Vulkan loader and libxcb, both loaded at runtime. It requires a
working X11 `DISPLAY` and a Vulkan adapter with XCB WSI, a graphics queue that
can present to the surface, and an eight-bit swapchain format with transfer
destination and blit support.

The adapter converts CPU-visible YUV420p and NV12 with the frame's BT.601,
BT.709, or BT.2020 SDR matrix and range. It also accepts packed RGBA8 and BGRA8.
Vulkan uploads the result, scales the image to fit the window with black bars,
and presents through a FIFO swapchain. The most recent frame can be redrawn
after a resize or expose event while playback is paused.

Native Wayland, GPU-frame imports, HDR, and a user-supplied window are outside
this adapter's current scope. An XWayland server can expose the same X11 API.
On Windows, the platform renderer is the separate D3D11 adapter.

## Validation

A local Debian 13 x86-64 run used Xvfb 21.1.16, Mesa Lavapipe 25.0.7 and the
Khronos Vulkan validation layer 1.4.309 with synchronization validation enabled.
The checked-in `planar.y4m` fixture opened through the Rust player, presented,
paused, resized, resumed and drained. X11 pixel readback from a padded 3×3
BT.601 limited-range frame measured RGB `(254, 0, 0)` in the center and
`(0, 0, 0)` in a letterbox region before and after the resize from 160×100 to
320×180. The final run emitted no validation diagnostics. A physical GPU and
an XWayland session remain unverified.

## References and licenses

The pinned [engineering references](../../refs/REFS.md) informed the design.
The Makepad swapchain retains a last image, the wgpu DXGI helpers isolate
native presentation, and Dawn retires old back buffers before resizing. Rune's
headless primitives show how to keep platform presentation separate from public
behavior. The X11 and Vulkan implementation is original and incorporates no
copied upstream source. The direct Rust dependencies are `ash` 0.38 and
`x11rb` 0.14, both under MIT or Apache-2.0.
