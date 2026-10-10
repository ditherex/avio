# Project Context — Avio in one page

> Composed by reference; details live behind the links. On any conflict, `09-master-plan-status.md` wins.

## What / why

mpv's `libmpv` couples a stable C ABI to a full player (scripting, config, IPC ship *inside* the library — `04-decisions.md` 2026-10 survey). Avio fills the **render-API gap**: a from-scratch Rust engine exposing a **libmpv-style stable C ABI** (`ffi/include/engine.h`, cbindgen-generated) for embedders that own their frontend. Product shape = library only; player frontends are consumers' job (`README.md` Philosophy, `01-master-plan.md`, `04-decisions.md` product-shape entry).

## Scope cuts (deliberate, not missing)

- No scripting / IPC / config / terminal / multi-client / OSD / explicit hwdec selection (`04-decisions.md` 2026-10 entries).
- No async request/reply plumbing — post-1.0 call (`04-decisions.md` libmpv-diff entry).
- No `metadata`-map / NODE values until playlist/track-list needs them (`12-master-plan-0-6.md` §2.8).

## Tier ladder (the runs-anywhere guarantee)

Tier 0 HW→zero-copy → Tier 1 HW→readback→upload → Tier 2 SW decode→upload → Tier 3 CPU present (`softbuffer`, last resort). Per-codec probing selects; Tier 2, not Tier 0, is the "any device" answer (`04-decisions.md` 2026-10 ecosystem entry; arms spec: `14-tier1-fallback-design.md`).

## Ecosystem verdicts (one line each)

- Renderer: libplacebo v1 via the C-shim pattern; WGSL rewrite v2; wgpu rejected (`04-decisions.md`).
- Decode: `ffmpeg-sys-next` thin wrapper; dav1d via the FFmpeg build; direct codec crates / GStreamer / wrappers rejected.
- GPU bindings: `ash` + `gpu-allocator` (Vulkan), `windows-rs` (D3D), `objc2-metal` (Metal), `raw-window-handle` for surfaces.
- Audio interim: `cpal` + `rubato` (`cpal-output`, default off); native backends Phase 5 (`08-audio-design.md`).
- Subtitles: libass via FFI — designed, not coded (`10-subtitle-design.md`).

## Current version: ABI 0.6

- DONE (mirror of `09` / `02-current-state.md`): contract→0.6 incl. typed values + string props + metadata plumbing; observe; audio-decode + A/V sync core; format coverage; C harnesses green; CI written (not yet run).
- NEXT (order: `05-next-steps.md`): 0.7 playlist blueprint (write first — none exists) → Tier-1 rows per `14` steps 1–8 → lavapipe runtime → platform backends → 1.0 freeze (`12` Part 1 criteria).
- GATE: this VM validates compile/link + headless tests only — no GPU, display, or lavapipe (`03-environment.md`).

## Start here

Root `AGENTS.md` → this page → `02-current-state.md` → `09-master-plan-status.md` → nearest crate `AGENTS.md` delta before editing.
