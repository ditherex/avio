# Spec 02 — Data plane (decode → GPU → screen)

## Pipeline shape

`decode/` (ffmpeg-sys-next thin wrapper → `HwFrame` + `HwSurfaceHandle` per
platform) → `interop/` (one module per surface×GPU pair) → `render/`
(libplacebo via `engine_placebo_shim.c` C shim — struct-building in C, never
re-derived) → `present/` (swapchain per OS, `raw-window-handle`) → native
handle out of `engine_acquire_frame`.

## Tier ladder (the runs-anywhere guarantee — `docs/14-tier1-fallback-design.md`)

- **Tier 0** HW→zero-copy: VAAPI→Vulkan real code (compile-only); NVDEC,
  D3D11VA×2, VideoToolbox = skeletons (`E_NOTIMPL`/`NotBuilt`). Native handles
  are raw decoded textures (NV12) — conversion is the OS video processor
  (`VideoProcessorBlt` on D3D11), never a hand-rolled shader.
- **Tier 1** HW→readback→upload: DONE steps 1–2 (`CpuFrame` carrier +
  `HwFrame::to_cpu_frame` in `decode/`; `render_software_upload` +
  `engine_pl_upload_sw_frame` + shared render tail in `render/`, headless-
  tested). Readback arms (VAAPI/D3D11/VT/NVDEC) + probing slot = steps 3–7,
  not started.
- **Tier 2** SW decode→upload: carrier + entry exist, headless-tested.
- **Tier 3** CPU present (`softbuffer`): not started.

## Sync story (as built + as extended for D3D11)

- Vulkan: `sem_in`/`sem_out` plumbing in tex release/hold-for-blit — written,
  unproven. Bounded output queue + recycle channel = frames-in-flight.
  Single-device ordering covers decode-write→embedder-read (no fences by habit).

- D3D11 (`docs/22-d3d11-full-path-plan.md`, in progress): device's own
  `Enter/Leave` lock (no second mutex), `SetMultithreadProtected` disclosed as
  a borrowed-device side effect, `SINGLETHREADED` devices rejected (WARP-
  testable anywhere), pool sized by formula
  (refs + queue depth + embedder-held, named constants), `SHADER_RESOURCE`
  bind flags or fail closed, per-plane NV12 views, per-frame format/color/
  crop/rotation getters beside `engine_frame_pts/width/height`.

## What is proven

Nothing with pixels. Tier-1 steps 1–2 and Tier-2 entry are headless-tested;
Tier-0 compiles. First-pixels branch (`agent/d3d11-phase4`, Intel HD 2500,
H.264 native path) is the active proof attempt — transcript-or-it-didn't-happen.

## Review ask

Handoff sync per backend, pool sizing, bind flags/views, metadata completeness
for sampling, anything that yields black screen / starvation / corruption.
Cite `file:line`.
