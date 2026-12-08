# Linux OpenGL ES output

Register `linux_gl::VideoFactory` with the playback registry to present frames in an X11 window using EGL 1.5 and OpenGL ES 3. The factory identifier is `gles`. The Linux `gles` example shows registration through the public Rust API.

The renderer uploads CPU-visible YUV420p, NV12, RGBA8, and BGRA8 planes. Its fragment shader converts YUV using the stream's BT.601, BT.709, or BT.2020 matrix and full or limited range. The picture retains its aspect ratio as the window resizes. The thread that opens playback owns the EGL context and XCB connection and services resize, expose, and close events.

The adapter loads `libEGL.so.1` and `libxcb.so.1` at runtime. EGL must expose `EGL_EXT_platform_xcb`. The optional `libGLESv2.so.2` loader supplies client entry points if EGL does not resolve them.

The EGL setup follows the Khronos EGL 1.5 and EGL_EXT_platform_xcb specifications. The pinned wgpu EGL backend was consulted for context and surface ownership. The X11 window code follows the repository's Vulkan adapter's event handling. See the [Khronos EGL specification](https://registry.khronos.org/EGL/specs/eglspec.1.5.pdf), [XCB platform extension](https://registry.khronos.org/EGL/extensions/EXT/EGL_EXT_platform_xcb.txt), and [engineering references](../../refs/REFS.md).

## Validation

The example presented all four frames of the committed Y4M fixture on Debian 13.7 x86_64 using Xvfb 21.1.16 and Mesa 25.0.7 llvmpipe via native EGL and X11. X11 pixel readback verified all four pixel formats with padded rows and odd dimensions, and verified the black bars before and after resizing. The sandbox required Xvfb's MIT-SHM extension to be disabled for pixel presentation.
