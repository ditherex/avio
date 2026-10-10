# Next Steps — Remaining Work, In Order

> What is **left to do**. Everything resolved before ABI 0.4 is marked DONE below
> and archived (`archive/05-next-steps-v0.4.md`, `archive/07-session-summary-2026-08.md`);
> the authoritative gap list is `09-master-plan-status.md`.

**Constraints that shape the order:**
- This VM is headless: no GPU, no display server, no software-Vulkan ICDs.
  Work is compile/link-verified here; runtime validation happens on real hardware later.
- Ordering rationale: cheap confidence first (headless ABI work), then the
  hardware-dependent validation, then the later phases.

---

## Step 0 — Confirm the baseline (5 min, every session)

```sh
cargo check --workspace --features linux-vaapi-vulkan,libplacebo
```
Must be zero errors, warnings only. If not, the environment differs or something
regressed — diagnose before writing new code (see `03-environment.md`).

---

## Resolved (2026-08) — do not redo

Steps 1, 2, 2B, 2D, 2E, 2F, 2G of the original `05-next-steps.md` are **DONE**:
cbindgen reconciliation, decode→render→output queue + seek, clock pacing, seek
hardening, EOF deferral, audio design, property/state queries, event-queue
overflow, property observe, dead-code removal, format coverage, subtitle design
doc, CI workflow. Full records: `archive/07-session-summary-2026-08.md`,
`04-decisions.md`, `archive/02-current-state-v0.4.md`.

Step 2C (render-output frame pool) is **HARDWARE-GATED** — texture reuse is only
observable through the runnable libplacebo path (`RenderOutput::create_output_tex`
+ the C shim), which this VM cannot run. Deferred until Step 3's lavapipe
runtime exists (mpv model: `video/mp_image_pool.c` LRU reuse, `:122-187`).

---

## Current headless work — ABI 0.5 and beyond

- **ABI 0.5** (write-side properties + command dispatch): `docs/11-next-feature-plan.md`.
- **ABI 0.6** (format-aware/string properties + media-metadata plumbing): `docs/12-master-plan-0-6.md` (playlist is ABI 0.7).
- **Tier-1 fallback spec** (HW decode→readback→upload arm per interop row +
  per-codec tier probing): design doc, headless-designable, highest
  robustness-per-effort item on the board (`04-decisions.md` 2026-10 entry).

These are the only headless-testable surface left before hardware is required.

---

## Step 3 — Runtime smoke test via software decode + software Vulkan (lavapipe)

**What:** run the decode→import→render→acquire→release round trip *logically*
end to end using a `Software` decode frame and a software Vulkan implementation
(lavapipe), no screen involved. Exercises the real code paths (queue,
`pl_renderer`, frame pool) that compile but have never executed.

**Why it's next (and why conditional):** it is the only runtime validation ever
feasible in this VM — but this VM has no lavapipe ICDs (verified), so it must
run on a machine where `vulkaninfo` reports a software device. It unblocks
frame-pool observation (Step 2C). "Present a pixel on screen" is reframed as
this structural runtime test.

**mpv reference:** `video/out/vo_gpu_next.c` map/draw path; the software path is
running without an hwdec (`video/hwdec/`, or a `software` frame variant).

**Verification:** the example binary exits 0 and acquires/releases N frames;
`vulkaninfo` on that machine shows `lavapipe`; validation layers report zero
errors (run once with layers forced on — wire the debug toggle at that time).

---

## Step 4 — Validate Phase 1/2 on real hardware (first opportunity)

**What:** on a machine with an Intel/AMD GPU (VAAPI) and a display server, run
`ffi/examples/phase1_import.rs` to a bare window: decode → VAAPI surface →
DMA-BUF → VkImage → libplacebo render → swapchain present. This completes the
Phase 1 vertical slice and proves the Phase 2 C-ABI frame handoff.

**Verification:** visible correct image in the window; `vainfo`/`vulkaninfo`
both functional; validation layers clean; zero-copy proven via profiling
(DMA-BUF/import path shows no CPU round-trip — required, not optional).
Do not attempt this in the headless VM.

---

## Step 5 — Phase 3: macOS/Metal

Repeat Phase 1+2 with `gpu-metal/` + `interop/src/macos_videotoolbox_metal.rs`
(currently a skeleton). Cleanest interop story (IOSurface); validates that the
C ABI shape is genuinely platform-agnostic. Requires a macOS machine.

---

## Step 6 — Phase 4: Windows/D3D

`gpu-d3d/` + `windows_d3d11va_d3d.rs` (native, `interop/src/`) and
`windows_d3d11va_vulkan.rs` (`interop/src/`). Messiest of the three, done last on purpose. A
probed target machine + install list + work plan is in
`archive/11-windows-workstation.md`.

---

## Step 7 — Phases 5–6: Hardening and API stabilization

Freeze criteria: per `docs/12-master-plan-0-6.md` Part 1 (authoritative).

Audio backends (PipeWire/WASAPI/AUHAL), subtitle rendering (libass via FFI),
NVDEC fast path, HDR pass-through correctness, seeking edge cases, format
coverage — then freeze `ENGINE_API_VERSION` 1.0 (criteria: shipped against ≥2
platforms and the ABI shape stopped changing).

---

## Do NOT do in this VM

- Attempt on-screen presentation or VAAPI hardware decode (impossible here; dead end).
- Re-install or re-verify native libraries (`03-environment.md`).
- Re-derive colour struct-filling logic from libplacebo headers alone — always
  diff against `../mpv/` first.
