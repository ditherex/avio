# Media Engine

A from-scratch media engine — decode, GPU-accelerated processing, and
presentation — implemented in Rust internally, with a **stable C ABI** as the
public contract.

## Philosophy

* **C ABI is the product.** Rust is an implementation detail. Every consumer
  (your UI framework, Python, Qt, .NET) binds against `ffi/include/engine.h`.
* **No lowest-common-denominator abstraction.** Each GPU backend (Vulkan,
  D3D11/12, Metal) is first-class. No OpenGL shim.
* **Zero-copy in both directions.** Decode → GPU texture, and processed frame →
  UI compositor texture, both avoid CPU round-trips wherever the platform allows.
* **Reuse correctness-critical libraries.** FFmpeg, libplacebo, libass — each
  via thin FFI. The original work is the interop matrix and the API design.

## Workspace layout

```
./  (flat at the repo root — no `engine/` dir; older archive docs still use that prefix)
├── core/            Orchestrator: clock, threading, event bus, state machine
├── decode/          FFmpeg wrapper (demux + decode + hw_frames_ctx extraction)
├── audio/           Audio decode + backend layer (NullBackend today)
├── gpu-vulkan/      ash-based Vulkan backend
├── gpu-d3d/         windows-rs D3D11/D3D12 backend (Windows only)
├── gpu-metal/       objc2-metal Metal backend (macOS only)
├── interop/src/     ★ The core original work: per-(decode×GPU) zero-copy shims
│   ├── linux_vaapi_vulkan.rs        VASurfaceID → DMA-BUF → VkImage
│   ├── linux_nvdec_vulkan.rs        NVDEC CUdeviceptr → Vulkan ext memory
│   ├── windows_d3d11va_d3d.rs       D3D11VA → D3D11 (native, no hop)
│   ├── windows_d3d11va_vulkan.rs    D3D11VA → NT shared handle → Vulkan
│   └── macos_videotoolbox_metal.rs  CVPixelBuffer → IOSurface → MTLTexture
├── render/          Shader pass pipeline (v1: libplacebo FFI)
├── present/         Native swapchain per OS (raw-window-handle based)
├── ffi/             extern "C" boundary + cbindgen-generated engine.h
└── xtask/           Build tooling (cargo xtask gen-header, ci-matrix)
```

## Building

From the repo root (all `cargo` commands run with CWD = workspace root):

```sh
# Stub build (no GPU deps, confirms the Rust skeleton compiles)
cargo build

# Linux — Vulkan + VA-API path (Phase 1)
cargo build -p engine-interop --features linux-vaapi-vulkan

# macOS — Metal + VideoToolbox (Phase 3)
cargo build -p engine-interop --features macos-videotoolbox-metal

# Windows — D3D11VA native (Phase 4)
cargo build -p engine-interop --features windows-d3d11va-d3d

# Regenerate engine.h from Rust source
cargo xtask gen-header

# Verify checked-in engine.h is up to date
cargo xtask check-header
```

## Phased roadmap

| Phase | Goal |
|-------|------|
| 0 | Skeleton & contract: `engine.h` + `core/` + `decode/` producing hw frame metadata on Linux |
| 1 | Linux/Vulkan vertical slice: zero-copy decode → render → present in a bare window |
| 2 | Composite into UI: expose `VkImage` via C ABI, consume from webcore-based compositor |
| 3 | macOS/Metal: repeat Phase 1+2 on macOS, validate C ABI is not Vulkan-shaped |
| 4 | Windows/D3D: both `d3d11va_d3d` and `d3d11va_vulkan` paths |
| 5 | Hardening: NVDEC fast path, HDR pass-through, subtitles, audio backends |
| 6 | API stabilisation: freeze `ENGINE_API_VERSION` 1.0 |

Full phased detail: `docs/01-master-plan.md` §7. Freeze criteria:
`docs/12-master-plan-0-6.md` Part 1 (authoritative).

## Reuse vs. new work

| Component | Decision |
|-----------|----------|
| Demux/decode | Reuse: `ffmpeg-sys-next` |
| Color/scale/HDR | Reuse: libplacebo via FFI |
| Subtitle rendering | Reuse: libass via FFI |
| Vulkan bindings | Reuse: `ash` |
| D3D bindings | Reuse: `windows-rs` |
| Metal bindings | Reuse: `objc2-metal` |
| GPU memory alloc | Reuse: `gpu-allocator` |
| Windowing bridge | Reuse: `raw-window-handle` |
| **Decode↔GPU interop** | **New — core original work** |
| **GPU↔UI handoff** | **New — core original work** |
| **Orchestration + C ABI** | **New** |
