# docs/28 — Waves next: three agents, three workspaces, one merge order

Objective: finish every VM-doable item from the net-work list in one
wave, then hand the box-gated remainder to hardware. Three agents run in
parallel, each alone in its workspace and branch. Each agent does deep
work: read, research against mpv, plan, delegate to its own subagents,
write code, verify, report. No agent merges. The coordinator merges
smallest-first, then updates status docs and pushes.

## Shared rules (all three agents)

- One agent, one branch, one worktree. Never share a checkout. Never
  push to `main`. Push only your own `agent/*` branch.
- Read your owned crate `AGENTS.md` files first. Follow `docs/23`
  (Strict strings, STE-flavored prose, lint new docs with
  `scripts/ste-lint.py` before committing).
- mpv is the oracle, Rust is the idiom. Cite `file:line` for every ported
  sequence. Never paste GPL code. Never hand-write what a bound crate
  owns (bind-don't-roll, `docs/04`).
- Verify with evidence: baseline, all-targets, and header runs,
  headless tests plus new tests, C harness where touched. Paste outputs
  in the final report. Mark every HW-gated assertion honestly.
- Status docs (`docs/02`, `docs/09`, `TODO.md`) stay coordinator-owned.
  Report findings. Do not edit them.
- New external crates need user approval first. System libs absent here
  (libpipewire, libass, Apple SDK) mean correct-by-construction plus
  box proof, never fake-green.
- Verify the brief against the tree before coding. Grep the tree for
  each claimed work item. The tier1-wiring brief claimed three tails
  and two had already landed (`73938ff`/`dc812d2`, see `docs/02`
  item 40).
- Cite `file:line` with pin date plus symbol name on every ported
  sequence. Re-run the audit grep set when the mpv pin bumps.

## Agent 1 — VULKAN-DATA ("Vulcan")

Workspace: `../avio-vulcan`. Branch: `agent/vulkan-data`.

Mission: complete the Vulkan data plane. The SW-decode display path ends
at a passthrough stub today. Two interop rows are stubs.

Owns (exclusive): `gpu-vulkan/src/frame.rs` (CPU→Vulkan staging upload,
mirror D3D `upload_cpu_frame` shape), `gpu-vulkan/src/device.rs` Phase-2
wrap TODO ONLY if reached without scope creep (else file it),
`interop/src/linux_nvdec_vulkan.rs` (NT-import fast path ONLY — readback
stays untouched), `interop/src/windows_d3d11va_vulkan.rs` (NT-handle row
from the 59-line stub), `render/src/pipeline.rs` (extend the
`render_software_upload` wrap path ONLY), `ffi/src/playback.rs`
(replace the `render_software` passthrough at `:599` with
to_cpu→upload→placebo. D3D11VA and VAAPI arms stay untouched).

Forbidden: `ffi/src/lib.rs`, `ffi/include/engine.h` (no new externs this
wave), `decode/`, `audio/`, any docs/.

mpv refs: `video/out/hwdec/hwdec_cuda.c` (handle→fd shape),
`video/out/vulkan/` (import + staging patterns),
`video/out/gpu_next/` (upload-then-render order),
`video/mp_image.c` (plane reads).

Phases: read the four owned files plus refs → research the NT-handle and
staging-upload shapes → plan per-row (delegate one subagent per row:
upload, NVDEC-import, NT-row) → code → verify matrix per row → report
with per-row verdicts and box needs (ICD box for upload pixels,
NVIDIA box for import compare).

## Agent 2 — ABI-SURFACE ("Facade")

Workspace: `../avio-facade`. Branch: `agent/abi-surface`.

Mission: close the export surface. Three additive externs plus one
confirmation, all headless-provable.

Owns (exclusive): `ffi/src/lib.rs` (sole writer this wave:
`engine_audio_delay` extern reading the pump counter. Per-frame color
getters for transfer/primaries/matrix/range beside the crop/rotation
pattern. Tier-1 probing-cache verify-or-add with mock-opener tests),
`ffi/include/engine.h` ONLY through `cargo xtask gen-header` (signatures
stay additive. Keep `check-header` green).

Forbidden: `ffi/src/playback.rs`, `decode/`, `interop/`, `gpu-*/`,
`audio/`, `render/`, any docs/.

mpv refs: `include/mpv/client.h` (property/getter conventions),
`video/out/gpu/video.c` (colorspace-report points),
`audio/out/buffer.c:295` (delay-report shape for the delay extern).

Phases: read the pump counter + color metadata sources + prober state →
research getter conventions → plan (delegate: externs slice, probing
slice) → code with null-safe defaults matching the `color_*` pattern →
verify (baseline, all-targets, header, headless + new tests, C harness)
→ report per-extern verdicts.

## Agent 3 — BACKENDS-PROOF ("Anvil")

Workspace: `../avio-anvil`. Branch: `agent/backends-proof`.

Mission: backends depth plus proof tails. Four independent slices, one
owner. Split them across your own subagents.

Owns (exclusive):
- `audio/`: PipeWire registry-enumeration follow-up + AUHAL
  explicit-device HAL follow-up (mpv `ao_pipewire.c:836-889`,
  `ao_coreaudio.c:291-292`). Selection stays as built.
- `decode/src/subtitle.rs` (NEW) + feed spec: libavcodec subtitle
  packet decode into `SubtitleEvent`s (mpv `sub/dec_sub.c`). Demux
  already classifies. The `playback.rs` call-site handoff stays a
  written spec for the coordinator (playback is Agent 1's file).
- `.github/workflows/ci.yml` + `scripts/`: lavapipe job per `docs/18`
  §8 + license enforce-mode flip per `docs/26` (flip only with the LGPL
  source pinned. Record either way).
- Flakes: stream-dispatch stall repro (TODO filed) + seek-flake status
  probe under parallel load. Report first, then change code only with evidence.

Forbidden: `ffi/`, `interop/`, `gpu-*/`, `render/`, any docs/ except
nothing (status stays coordinator-owned).

Phases: read each slice's owner doc (`docs/08`, `docs/10`, `docs/18`,
`docs/26`) → research → plan per slice (delegate one subagent each:
audio-followups, subtitle-decode, ci-tails, flakes) → code → verify
(headless suites per slice, with box-gated marks) → report
per-slice verdicts.

## Merge order (coordinator, after all three report green)

1. Agent 3 (no hotspot files, smallest blast radius first).
2. Agent 1 (touches `playback.rs` hotspot alone).
3. Agent 2 (touches `lib.rs` + header hotspot alone).
Full matrix per merge. Status docs + push at wave close. Branches delete
after merge, local and remote.

## Explicitly not assigned (stays boxed or out)

- Pixels, Tier forced runs, audible proofs, lavapipe L1 run, Metal
  present, HDR runtime, OSD eyeball (`docs/18` owns the list).
- D3D12/Metal requirements and wraps, S11 render parity, CLI,
  scripting, IPC, config (NEVER list, `docs/04` fence).
- Any new external crate or system-lib demand goes to the user first.
