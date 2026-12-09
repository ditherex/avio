# Native renderer integration tests

All tests use the public `RendererFactory` and `Renderer` APIs. Headless
factory/format tests run in `cargo xtask test`. Native lifecycle tests are
explicitly ignored by default: they require a desktop and sometimes a driver.
An explicitly selected native test fails if its capability is missing; it does
not report success after silently skipping initialization.

Each lifecycle test creates and drops native renderers on its test thread.
It submits all four CPU pixel formats at odd dimensions with padded strides
and an unpadded final row, for BT.601/709/2020 and full/limited range. It checks
resize, event pumping, flush before/after presentation, rejection of malformed
planes and foreign GPU resources, and valid presentation after rejected input.
These are API/lifetime smoke tests, **not pixel-readback color assertions**,
physical-GPU acceptance, or end-to-end playback/pause/seek tests.
Generated frame data is original and in memory; no fixture assets are added.

## Linux X11

Use an existing X11 desktop, or Xvfb with a 24-bit TrueColor screen. Vulkan
requires an ICD with XCB WSI (Mesa Lavapipe is sufficient); GLES requires EGL
1.5 with `EGL_EXT_platform_xcb` and OpenGL ES 3. On Mesa/Xvfb, disabling
MIT-SHM avoids unsupported shared-memory image presentation.

```sh
env -u WAYLAND_DISPLAY cargo test --locked -p software-video --test public_api \
  native_renderer_lifecycle -- --ignored --exact --test-threads=1
env -u WAYLAND_DISPLAY cargo test --locked -p linux-gl --test public_api \
  native_renderer_lifecycle -- --ignored --exact --test-threads=1
env -u WAYLAND_DISPLAY cargo test --locked -p linux-video --test public_api \
  x11_renderer_lifecycle -- --ignored --exact --test-threads=1
```

For a disposable headless run, prefix each command with
`xvfb-run -a -s '-screen 0 640x480x24 -extension MIT-SHM'`.

## Linux native Wayland

Use an existing compositor, or a headless Weston/Pixman session, and set
`XDG_RUNTIME_DIR` and `WAYLAND_DISPLAY` to its runtime directory and socket.
The Vulkan ICD must support Wayland WSI. `DISPLAY` must be absent so the
renderer cannot silently satisfy this test through its X11 fallback.

```sh
env -u DISPLAY cargo test --locked -p linux-video --test public_api \
  wayland_renderer_lifecycle -- --ignored --exact --test-threads=1
```

## Windows

From a Windows SDK-enabled developer PowerShell with a desktop:

```powershell
cargo test --locked -p software-video --test public_api -- --include-ignored --test-threads=1
cargo test --locked -p windows-d3d12 --test public_api -- --include-ignored --test-threads=1
```

The D3D12 lifecycle explicitly uses WARP, not a physical adapter. Its hardware
and WARP factory contracts run without opening a window. Linux
`cargo xtask windows-check` only type-checks these tests; it cannot execute
Windows GDI/D3D12. The lifecycle tests remain opt-in on Windows CI too.
