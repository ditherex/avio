# Linux Vulkan presentation

Register `linux_video::VideoFactory::new(width, height, title)` in a playback
registry to create an owned window for the session. The renderer uses the
system Vulkan loader and loads libwayland-client or libxcb at runtime. When
`WAYLAND_DISPLAY` is set, it tries a native Wayland window using stable
xdg-shell and `VK_KHR_wayland_surface`. A relative socket name is resolved in
`XDG_RUNTIME_DIR`. If native Wayland is unavailable and `DISPLAY` is set, it
tries X11 using `VK_KHR_xcb_surface`. XWayland can provide that X11 connection.
Both paths require a graphics queue that can present to the surface and an
eight-bit swapchain format with transfer destination and blit support.

The adapter converts CPU-visible YUV420p and NV12 with the frame's BT.601,
BT.709, or BT.2020 SDR matrix and range. It also accepts packed RGBA8 and BGRA8.
Vulkan uploads the result, scales the image to fit the window with black bars,
and presents through a FIFO swapchain. The most recent frame can be redrawn
after a resize or expose event while playback is paused.

The Wayland adapter handles compositor configure and close events. Window
decorations depend on the compositor.

## Validation

Debian 13 x86-64 validation used Weston 14.0.2 with the headless Pixman backend,
Xvfb 21.1.16, Mesa Lavapipe 25.0.7 and the Khronos Vulkan validation layer
1.4.309 with synchronization validation enabled. The Rust example presented
all four frames of `planar.y4m` on Weston with `DISPLAY` unset and on Xvfb
through either normal X11 selection or fallback from an invalid Wayland socket.

The player also paused, resized, resumed and drained the fixture on Weston.
Wayland compositor capture and X11 pixel readback from a padded 3×3 BT.601
limited-range frame measured RGB `(254, 0, 0)` in the center and `(0, 0, 0)`
in a letterbox region before and after resizing from 160×100 to 320×180. The
runs completed without Vulkan validation diagnostics using a software Vulkan
device.

## References and licenses

The Makepad swapchain retains a last image, the wgpu DXGI helpers isolate
native presentation, and Dawn retires old back buffers before resizing. Rune's
headless primitives show how to keep platform presentation separate from public
behavior. [Pinned engineering references](../../refs/REFS.md)

The X11 and Vulkan implementation is original. The direct Rust dependencies
are `ash` 0.38, `libloading` 0.8, `rustix` 1.1, `wayland-sys` 0.31, and `x11rb`
0.14. Their licenses are available under MIT, Apache-2.0, or ISC.

The Wayland interface metadata follows version one of the MIT-licensed stable
xdg-shell protocol. [Protocol source](https://gitlab.freedesktop.org/wayland/wayland-protocols/-/blob/1.31/stable/xdg-shell/xdg-shell.xml)

```text
Copyright © 2008-2013 Kristian Høgsberg
Copyright © 2013      Rafael Antognolli
Copyright © 2013      Jasper St. Pierre
Copyright © 2010-2013 Intel Corporation
Copyright © 2015-2017 Samsung Electronics Co., Ltd
Copyright © 2015-2017 Red Hat Inc.

Permission is hereby granted, free of charge, to any person obtaining a
copy of this software and associated documentation files (the "Software"),
to deal in the Software without restriction, including without limitation
the rights to use, copy, modify, merge, publish, distribute, sublicense,
and/or sell copies of the Software, and to permit persons to whom the
Software is furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice (including the next
paragraph) shall be included in all copies or substantial portions of the
Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT.  IN NO EVENT SHALL
THE AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING
FROM, OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER
DEALINGS IN THE SOFTWARE.
```
