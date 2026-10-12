# docs/24 — Dual-mode design: embedder target plus engine window

> Status: design. This file implements the 2026-10-11 dual-mode entry in `docs/04`.
> Mode A lends textures to the embedder. Mode B drives a window from raw handles.

## 0. Terms

Each term keeps one meaning through this file.

- **Mode A.** The embedder owns the device and the target. The engine hands out one native texture per acquired frame.
- **Mode B.** The engine owns the window from a raw window handle. The engine drives its own swapchain.
- **Embedder.** The calling toolkit or app. It owns windows, devices, and threads.
- **Target.** The texture or surface that shows video.
- **Raw handle.** A `raw-window-handle` pair. No toolkit type crosses the library boundary.

## 1. mpv oracle

`../mpv/` states what is right. Headers state what is legal. Each part below names the mpv sequence first and the avio delta second.

### 1.1 Window ownership: `video/out/w32_common.c`

mpv runs the window on its own GUI thread. `vo_w32_init` starts the thread and waits at a rendezvous barrier (`w32_common.c:2203-2229`). The thread reads the embed id. Zero means the desktop wallpaper parent. A positive id means a parent `HWND` (`w32_common.c:2076-2086`). A set parent means a child window sized to the parent client rect plus a hook that tracks parent resizes (`w32_common.c:2088-2102`, `w32_common.c:1825-1855`). No parent means a top-level window. The message loop runs on the GUI thread (`w32_common.c:1876-1906`). Destroy order is parent-first safe (`w32_common.c:1488-1493`).

avio delta: the library never creates an OS window. The library never pumps messages. The embed id stays a number at the boundary. Only Rust names `HWND`. Resize flows in through resize entries. No window callback enters the engine.

### 1.2 VO split: `video/out/vo_gpu.c`

mpv splits context work into three entries. `preinit` builds the render context and asserts that a swapchain exists (`vo_gpu.c:295-307`). `reconfig` resizes through the context entry (`vo_gpu.c:119-143`). `control` forwards requests to the context (`vo_gpu.c:188-234`). The driver struct lists the three entries side by side (`vo_gpu.c:327-341`).

avio delta: create, attach or resize, and present stay separate calls. No call does two of these jobs.

### 1.3 D3D11 attach: `video/out/d3d11/context.c`, `video/out/gpu/d3d11_helpers.c`

mpv builds the swapchain from the shared device and the window. Init runs device, then render context, then window, then swapchain from device plus `HWND` (`d3d11/context.c:535-574`). The factory derives from the device (`d3d11_helpers.c:897-921`). Creation picks the flip model (`d3d11_helpers.c:638-700`). The factory then locks the window association flags (`d3d11_helpers.c:952-954`). Each frame takes the backbuffer (`d3d11/context.c:139`), flushes and frees it (`d3d11/context.c:254-262`), and presents with the chosen sync interval (`d3d11/context.c:290-292`). Ordering comes from one immediate context. No fence appears.

avio delta: `DxgiSwapchain::create_or_resize` takes the device and the raw `HWND`. Backbuffer wrappers never outlive the frame. `Present` carries the vsync choice. The single-device rule holds, so no fence appears.

### 1.4 Borrow instead of create

mpv hands the swapchain out with an added reference (`d3d11/context.c:589-597`). The gpu-next layer borrows the device and the swapchain the same way (`docs/22` §2.4). avio delta: the added-reference rule already lives in the device wrap (`docs/19` §1a). The engine never releases more than it added.

## 2. Mode-A export audit

Mode A means the embedder owns the device and the target. The engine exposes every internal GPU API as an external render target.

### 2.1 What `engine_frame_native_handle` covers today

| Backend | Handle today | Device import | Swapchain tail |
|---|---|---|---|
| D3D11 | `ID3D11Texture2D` plus slice plus format getters | Wrap with added reference, fail-closed gates | Attach plus present externs live |
| D3D12 | Name only (`ID3D12Resource`) | Stub | Not built (`E_NOTIMPL` arm) |
| Vulkan | Name only (`VkImage`) | Stub (pointer ignored) | Pair-based surface only |
| Metal | Name only (`MTLTexture`) | Stub | Stub |

### 2.2 Requirements query: D3D11 and Vulkan landed

The engine never tells the embedder what it needs before device creation. The list includes D3D11 creation flags, format support gates, the feature-level floor, the Vulkan surface extensions, and the Metal pixel formats. D3D11 and Vulkan publish their needs. D3D12 and Metal stay silent. Follow-up: one query entry per backend. It runs before device creation. D3D11 and Vulkan queries exist. D3D12 and Metal queries stay deferred. They had no source.

### 2.3 Embedder-device import: all four entries exist

`engine_create` wraps an embedder D3D11 device with an added reference. It rejects single-threaded devices. It probes video support at create time. Vulkan, D3D12, and Metal reject early with diagnostics. Only D3D11 wraps a live device. Follow-up: one wrap entry per backend with the same reject-early shape. D3D11 wraps a live device. Vulkan, D3D12, and Metal entries reject early with a fail-closed shape.

### 2.4 Sync contract: rules written, runs pending

Vulkan semaphore plumbing exists, but no hardware run proves it. D3D11 follows the single-device rule. One shared device orders all work. `Present` stays thread-safe. No fence appears. D3D12 and Metal state no rule. Frames-in-flight ties landed with the pool formula. Follow-up: write the per-backend rule down before hardware runs. Vulkan plumbing and the D3D11 single-device rule stand. Frames-in-flight ties landed with the pool formula. Hardware runs stay pending.

### 2.5 Color contract: per-frame getters landed

Frames carry width, height, PTS, slice, format, color, crop, rotation, and flip. The transfer, primaries, matrix, and range getters landed beside the geometry getters. `docs/22` §6 names the remaining per-frame work. Follow-up: add them beside `engine_frame_subresource` with no layout break. Color, crop, rotation, and flip getters sit beside `engine_frame_subresource`. No layout broke.

## 3. Mode-B design

### 3.1 Ownership

`present/` owns window-derived state from raw handles. The library never creates an OS window. The library never depends on a toolkit. The embedder or a harness creates the window and lends the raw pair. `Surface` already holds the pair (`present/src/surface.rs`). New in this step: `window.rs` holds a borrowed window with its size and names the platform pointer.

### 3.2 Sequence

1. The harness creates the window with any toolkit.
2. The harness builds a `BorrowedWindow` from the raw pair plus the inner size.
3. The harness passes the platform pointer plus the size to the swapchain entry.
4. Resize repeats steps 2 and 3. No callback enters the engine.

```rust
let win = BorrowedWindow::from_toolkit(&window, size.width, size.height)?;
let hwnd = win.expect_hwnd_ptr()?;
let swapchain = DxgiSwapchain::create_or_resize(&device, hwnd, win.width(), win.height())?;
```

### 3.3 Per-platform notes

- Windows: the pair carries a Win32 `HWND`. The swapchain derives from the shared device. Association flags follow `d3d11_helpers.c:952-954`. First instance: `ffi/examples/d3d11_window.rs`.
- Linux: the pair carries X11 or Wayland handles. The ash surface entry already takes the pair (`gpu-vulkan/src/swapchain.rs:120-138`). No new code in this step.
- macOS: the pair would carry an `NSView`. The metal backend stays a stub until Phase 3. Notes only, no code.
- Boundary rule on all three: the FFI surface stays `*mut c_void`. Only Rust names the platform type (`docs/22` §3).

### 3.4 Event-loop rule

mpv pumps messages on the GUI thread (`w32_common.c:1876-1906`). avio keeps toolkit loops outside the library. The harness owns the loop. The engine owns the swapchain. Resize crosses the boundary as a size, never as a callback.

## 4. What stays out

This step adds no externs and changes no header. Window creation stays in harnesses, never in the library. The scope fence from the 2026-10-11 entry holds. No CLI player, no scripting, no IPC, no bindings, no disc work. New backends still land through their own phase plans.

## 5. Box-run needs

The Linux VM has no screen and runs no Windows code. It checks the stub build, the two Windows cross checks, the headless tests, and this file against the linter. The Windows box runs the `d3d11_window` harness and records Pixel-0 proof. The proof is a transcript plus a PNG plus a clean layer log (`docs/19` §2).

```sh
cargo check --workspace --features linux-vaapi-vulkan,libplacebo
cargo check -p engine-present --target x86_64-pc-windows-msvc
cargo check -p engine-ffi --example d3d11_window --features engine-gpu-d3d/d3d11 --target x86_64-pc-windows-msvc
cargo test --workspace --no-default-features
python3 scripts/ste-lint.py docs/24-dual-mode-design.md
```
