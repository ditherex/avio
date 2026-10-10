# Master Plan: A Modern Media Engine (libmpv Rewrite in Rust, Stable C ABI)

> **Status tracker:** live completion status of every deliverable below is in
> `docs/09-master-plan-status.md`; "what next" is `docs/05-next-steps.md`.

## 0. Vision

Build a from-scratch media engine — decode, GPU-accelerated processing, and presentation — implemented in Rust internally, but with **the actual public API surface being a stable C ABI**, exactly like libmpv today. Rust is the implementation language; C is the contract. Every other language (your own UI framework, Python, Qt, .NET, whatever comes later) binds against the C ABI, never against Rust directly. The engine will genuinely expose every backend it uses internally (Vulkan, D3D11/D3D12, Metal) instead of mpv's current situation, where the internals support many backends but the public Render API is effectively OpenGL-only.

The immediate consumer is your own cross-platform UI library (webcore-based). The engine must let that UI composite video as a first-class texture in its own scene graph, on every platform, with zero-copy handoff in both directions — decoder → GPU, and GPU → your UI compositor.

No unifying "one API to rule them all" abstraction. Each backend gets real, first-class treatment. The cost of this is a matrix of interop shims instead of one clever layer; that cost is accepted deliberately.

---

## 1. Non-negotiable architectural principles

1. **C ABI is the product.** The Rust code is an implementation detail behind `extern "C"` boundaries. Design the C headers first, conceptually, the way you'd design libmpv's `render.h` — then implement them in Rust.
2. **No lowest-common-denominator abstraction.** Vulkan, D3D11/D3D12, and Metal are each exposed with their real capabilities, not squashed into a shared subset. A caller asks for a specific backend and gets that backend's native handles back.
3. **Interop is explicit and per-pair.** Every (decoder surface type) × (GPU backend) combination is its own small, tested module. This is treated as core work, not a glue afterthought — this is where mpv/libplacebo currently bleed correctness bugs.
4. **Zero-copy in both directions.** Decode → GPU texture, and processed frame → UI compositor texture, both avoid CPU round-trips wherever the platform allows it.
5. **Don't re-derive color science.** Tone-mapping, debanding, chroma reconstruction, HDR handling are hard-won correctness work that already exists (libplacebo). Reuse it via FFI rather than reinventing it, at least for v1.
6. **Two platforms prove the architecture before a third is attempted.** Linux/Vulkan and macOS/Metal have the cleanest, most direct interop stories (DMA-BUF, IOSurface). Windows/D3D is the messiest and comes after the architecture is validated elsewhere.

---

## 2. High-level architecture

```
                    ┌─────────────────────────────┐
                    │   Stable C ABI (the API)     │   ← what every consumer binds to
                    └───────────────┬─────────────┘
                                    │
                    ┌───────────────▼─────────────┐
                    │   Rust core (orchestrator)   │   clock, threading, event bus
                    └───────────────┬─────────────┘
                                    │
        ┌───────────────────────────┼───────────────────────────┐
        ▼                                                        ▼
┌───────────────┐                                        ┌───────────────┐
│  decode/       │  FFmpeg via ffmpeg-sys-next            │  present/      │
│  demux+decode  │  extracts native hw surface handles    │  swapchain per │
│  → hw frame    │  (VASurfaceID / ID3D11Texture2D /      │  OS, via       │
└───────┬────────┘   CVPixelBufferRef)                    │  raw-window-   │
        │                                                  │  handle        │
        ▼                                                  └───────▲───────┘
┌───────────────────────────────────────────────────────────────────┐
│                      GPU abstraction layer                        │
│  ┌─────────────┐   ┌─────────────────────┐   ┌──────────────────┐ │
│  │ interop/     │→ │ render/               │→ │ gpu-vulkan/      │ │
│  │ per-pair     │   │ shader passes         │   │ gpu-d3d/         │ │
│  │ zero-copy    │   │ (FFI into libplacebo  │   │ gpu-metal/       │ │
│  │ import       │   │  for color/scale/HDR) │   │ (native handles) │ │
│  └─────────────┘   └─────────────────────┘   └──────────────────┘ │
└───────────────────────────────────────────────────────────────────┘
                                    │
                                    ▼
                    processed frame as native texture handle
                    (VkImage / ID3D12Resource / MTLTexture)
                                    │
                                    ▼
                    consumer's UI compositor binds it directly
```

---

## 3. Workspace layout

```
core/            orchestrator: clock, threading model, event bus, playback state
decode/          ffmpeg-sys-next wrapper — demux, decode, hw_frames_ctx extraction only
                 (not the full libavfilter graph; you don't need it)
audio/           audio decode + backend layer (NullBackend today; PipeWire/WASAPI/CoreAudio)
gpu-vulkan/       ash-based backend: device/queue mgmt, command buffers, swapchain
gpu-d3d/          windows-rs based backend: D3D11 + D3D12, DXGI swapchain
gpu-metal/        objc2-metal based backend: device/queue mgmt, drawable presentation
interop/          per-(decode-source, gpu-backend) pair, feature-gated by platform:
                   - linux_vaapi_vulkan.rs   (DMA-BUF + VK_EXT_external_memory_dma_buf)
                   - linux_nvdec_vulkan.rs   (CUDA/Vulkan external memory, optional fast path)
                   - windows_d3d11va_d3d.rs  (native, no cross-API hop needed)
                   - windows_d3d11va_vulkan.rs (NT shared handle → VK_KHR_external_memory_win32)
                   - macos_videotoolbox_metal.rs (CVPixelBuffer → IOSurface → MTLTexture)
render/           shader pass pipeline; v1 = FFI shim into libplacebo (pl_renderer, pl_shader)
present/          native swapchain/surface per OS, raw-window-handle based
ffi/              extern "C" boundary: the actual public API, cbindgen-generated header
xtask/            build tooling, header generation, CI matrix
```

Each backend crate (`gpu-*`, and the platform-specific files in `interop/`) is feature-gated so a build only pulls in what the target OS needs.

---

## 4. The public C ABI

Modeled on libmpv's render API in spirit, corrected in the one place libmpv got wrong: backend selection is explicit and first-class from day one, not retrofitted onto an OpenGL-shaped API.

Sketch of the shape (not final signatures, just the contract):

```c
// engine.h — the only header consumers ever include

typedef enum {
    ENGINE_BACKEND_VULKAN,
    ENGINE_BACKEND_D3D11,
    ENGINE_BACKEND_D3D12,
    ENGINE_BACKEND_METAL,
} engine_backend_t;

typedef struct engine_ctx engine_ctx;      // opaque
typedef struct engine_frame engine_frame;  // opaque handle to a presentable texture

engine_ctx *engine_create(engine_backend_t backend, void *native_device /* VkDevice, ID3D11Device*, MTLDevice, ... */);
void engine_destroy(engine_ctx *ctx);

int engine_load_file(engine_ctx *ctx, const char *path);
int engine_play(engine_ctx *ctx);
int engine_seek(engine_ctx *ctx, double seconds);

// The core of the zero-copy handoff: caller gets a native texture handle back,
// typed per the backend they opened the context with.
engine_frame *engine_acquire_frame(engine_ctx *ctx);
void *engine_frame_native_handle(engine_frame *frame);   // VkImage / ID3D12Resource / MTLTexture
void engine_release_frame(engine_ctx *ctx, engine_frame *frame);

// Event/property system, same spirit as mpv_wait_event / mpv_observe_property
int engine_wait_event(engine_ctx *ctx, engine_event *out, double timeout);
```

Header is generated via `cbindgen` from the `ffi/` crate so the C contract and the Rust implementation can never drift silently. Version the header (`ENGINE_API_VERSION`) from the start — you will change this shape as you learn.

---

## 5. Backend interop matrix (the real engineering work)

| Decode surface | Target GPU backend | Path |
|---|---|---|
| VAAPI (Linux) | Vulkan | `VASurfaceID` → DRM fd → `VK_EXT_external_memory_dma_buf` + `VK_EXT_image_drm_format_modifier` |
| NVDEC (Linux, Nvidia) | Vulkan | Direct CUDA↔Vulkan external memory interop (optional fast path, skip DMA-BUF hop) |
| D3D11VA (Windows) | D3D11 / D3D12 | Native — no cross-API hop, just texture handoff within DXGI |
| D3D11VA (Windows) | Vulkan | `ID3D11Texture2D` → NT shared handle → `VK_KHR_external_memory_win32` |
| VideoToolbox (macOS) | Metal | `CVPixelBufferRef` → `IOSurfaceRef` → wrapped directly as `MTLTexture` |

Each row is a self-contained module with its own unit tests (create a decode surface, import it, verify pixel content round-trips, verify no CPU copy occurred via profiling). Treat each row as a deliverable, not a subtask.

---

## 6. Render pipeline strategy

- **v1: FFI into libplacebo.** Link `pl_renderer` / `pl_shader` for color management, scaling, debanding, HDR tone-mapping. Your Rust code owns getting a texture *into* and *out of* libplacebo's `pl_tex` — libplacebo owns the pixels while they're being processed.
- **v2 (optional, later): selective replacement.** Once the interop layer and API are stable, consider reimplementing specific passes in your own shader IR if you want tighter integration with your UI compositor's render graph (e.g. sharing a single command buffer/frame graph between video processing and UI compositing instead of two separate submissions). Don't do this in v1 — it's a large surface area and not where your differentiation is.

---

## 7. Phased roadmap

**Phase 0 — Skeleton & contract**
Define `engine.h` (even if incomplete), stand up the workspace, get `core/` and `decode/` producing hw frames on Linux with no rendering yet (dump frame metadata to stdout).

**Phase 1 — Linux/Vulkan vertical slice**
`gpu-vulkan/` + `interop/src/linux_vaapi_vulkan.rs` + `render/` (libplacebo FFI) + `present/` on Linux. Goal: play a file, zero-copy decode→render→present, in a bare window. This is the proof that the architecture works end to end.

**Phase 2 — Composite into your UI**
Expose the processed frame as a `VkImage` through the C ABI, consume it from your webcore-based UI library on Linux. This proves the *actual* differentiator — video as a first-class texture in your own compositor — before you spend effort on more platforms.

**Phase 3 — macOS/Metal**
Repeat Phase 1+2 on macOS with `gpu-metal/` + `interop/src/macos_videotoolbox_metal.rs`. Cleanest interop story of the three; should mostly validate that your C ABI shape is actually platform-agnostic and not accidentally Vulkan-shaped.

**Phase 4 — Windows/D3D**
`gpu-d3d/` + both `windows_d3d11va_d3d.rs` (native) and `windows_d3d11va_vulkan.rs` (if you still want a Vulkan path on Windows for consistency). Messiest of the three; done last on purpose.

**Phase 5 — Hardening**
NVDEC fast path, HDR pass-through correctness, subtitle rendering, audio pipeline (not covered above — you'll need an equivalent decision tree for audio backends: WASAPI/CoreAudio/PulseAudio-or-PipeWire), seeking edge cases, format coverage.

**Phase 6 — API stabilization**
Freeze `ENGINE_API_VERSION` 1.0 once your own UI has shipped against it across all three platforms and the shape has stopped changing.

**Tiers — runs-anywhere ladder (added 2026-10):** Tier 0 HW decode → zero-copy
(Phases 1–4); Tier 1 HW decode → readback → upload (fallback arm in each
`interop/` row — design pending); Tier 2 SW decode → upload (`HwFrame::Software`
path, half-built); Tier 3 CPU present (`softbuffer`, last resort). Per-codec
runtime probing selects the tier. Binding rationale: `04-decisions.md` (2026-10
ecosystem entry).

---

## 8. Open decisions to make early (don't defer these)

- **Audio backend abstraction** — same "expose real backends, no lowest common denominator" principle applies: WASAPI (Windows), CoreAudio (macOS), PipeWire/PulseAudio (Linux). Decide this alongside the video architecture, not after.
- **Subtitle rendering** — libass via FFI is the pragmatic choice (same reasoning as libplacebo: don't re-derive correctness-heavy text shaping/rendering).
- **Threading model for `engine_wait_event`** — callback-based vs. poll-based vs. async channel exposed through a C-compatible mechanism. This shapes how naturally your Rust-based UI can integrate it later even though the ABI is C.
- **Versioning strategy for `engine.h`** — semantic version the struct layouts and function signatures from day one; opaque pointers + accessor functions everywhere so you can add fields without breaking ABI.
- **Error handling convention across the C boundary** — pick one pattern (return codes + `engine_last_error(ctx)` string, or out-parameters) and apply it uniformly; inconsistency here is a classic C-ABI wrapper pain point for every consuming language.

---

## 9. What reuse vs. rewrite looks like, summarized

| Component | Decision |
|---|---|
| Demux/decode | Reuse: FFmpeg via `ffmpeg-sys-next`, thin wrapper |
| Color/scale/HDR shader passes | Reuse: libplacebo via FFI |
| Subtitle rendering | Reuse: libass via FFI |
| GPU backend bindings | Reuse: `ash` (Vulkan), `windows-rs` (D3D), `objc2-metal` (Metal) |
| GPU memory allocation | Reuse: `gpu-allocator` (Vulkan + D3D12) |
| Windowing/surface bridge | Reuse: `raw-window-handle` |
| Decode↔GPU interop shims | **New — this is the core original work** |
| GPU↔UI-compositor handoff | **New — this is the other core original work** |
| Orchestration, event model, C ABI design | **New — Rust, designed by you** |

The honest scope of "new work that doesn't already exist anywhere" is the interop matrix and the API design around it. Everything else is standing on mature, correct existing libraries via FFI. That's not a smaller project — it's the right allocation of 2B tokens toward the part nobody else has solved well, instead of re-deriving HDR tone-mapping math that already works.
