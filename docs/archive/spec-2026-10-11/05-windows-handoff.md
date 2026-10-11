# Spec 05 — Windows handoff (machine, proven, next)

## Machine envelope (baseline box)

i5-3470 · Intel HD Graphics 2500 (dev `0152`, 2015-era driver — last available,
treat as fixed) · Windows 10 Insider 10.0.26100 (video decode/processing need
Win8+ — OS build + WDDM probed at `engine_create`) · 8 GB · 1680×1050 SDR
(no HDR validation possible here) · D3D11 FL 11.0 real (request explicitly;
WARP answers nothing about Intel limits) · D3D12 absent · Vulkan loader
present, **no ICD registered** · H.264/MPEG-2/VC-1 HW decode only (HEVC/VP9/AV1
= software fallback; Pixel-2 fixture = 1080p 8-bit 4:2:0 H.264, whose 1088-row
coding exercises the crop getters).

## Proven on it (branches merged to `main`)

- Full workspace build + headless suites green (`scripts/windows/verify.ps1`,
  exit 0 after the sync-flake fix landed underneath).
- FFmpeg 8.1.2 shared (FFMPEG_DIR discovery; per-env bindgen is
  self-consistent — `docs/03` matrix note; VM stays 7.1.1, both supported).
- C matrix: 470 asserts green incl. **smoke 37/37 real MPEG-4** through
  demux → decode → paced queue → acquire (seek→0.480 on the `run.sh` GOP-12
  recipe). Control plane proven on a second OS.

## NOT proven on it (unchanged by setup)

Zero pixels, zero sound. `gpu-d3d` returns `E_NOTIMPL`; no render path built;
`cpal-output` links only.

## Next: `agent/d3d11-phase4` per `docs/22-d3d11-full-path-plan.md`

Device (create-or-wrap + `Enter/Leave` lock + disclosed protection +
`SINGLETHREADED` rejection, WARP-testable) → swapchain (`winit` dev-dep
example window) → `D3dFrame` owner → native import (AddRef, slice index,
per-plane views, formula-sized pool, `SHADER_RESOURCE` or fail closed) →
`engine_create(D3D11)` wiring (sequenced hotspot) → present. Acceptance =
visible moving H.264 with transcript in the PR; per-frame format/color/crop/
rotation getters ride along (additive).

## Review ask

Anything in this envelope that invalidates the plan (driver capability,
loader behavior, WARP fidelity), or any cheaper path to first pixels on
this exact silicon. Cite sources, not vibes.
