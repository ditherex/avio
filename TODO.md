# TODO — agentic work index

> Index, not source of truth. On any conflict, `docs/09-master-plan-status.md` wins — update both when work lands.

## DONE-checked (proof in parentheses)

- [x] Agent-ready system (`docs/23-agent-ready-system.md`): root `AGENTS.md`
  Strict rewrite (lint 0) + `CLAUDE.md` import file + re-indexed
  `docs/README.md` + vendored `ste-lint.py` + CI `docs-lint` job — landed.
- [x] mpv library-vs-player map (`docs/25-mpv-lib-vs-player-map.md`):
  every mpv dir ruled MIRROR/PORT/REF/OUT; player side stays out with a
  no-side-door rule — landed.
- [x] Docs consolidation: ABI blueprints 11+12+15 → `docs/11-abi-blueprints.md`,
  test ledger 17 → `docs/16`, D3D11 plans 19+21 → `docs/22` history,
  license audit → `docs/26`, spec pack → `archive/spec-2026-10-11`,
  `docs/05` rewritten as pointer — 32 active docs down to 21, refs retargeted.
- [x] ABI 0.3–0.4: property poll + observe (`engine_observe_property`; `ffi/tests/c/run.sh` props 32/32 PASS; `core/src/property.rs`, `ffi/src/lib.rs`) — sequenced hotspot, landed.
- [x] ABI 0.5: write-side props + command dispatch (`engine_set_property`/`get_property`/`command`; `core/src/params.rs`; ephemeral `prop_set_test` PASS + 15 `engine-ffi` unit tests) — sequenced hotspot, landed.
- [x] ABI 0.6: typed values + string props + metadata plumbing (`engine_format_t`, `engine_free`, `MediaInfo`; `decode/src/demux.rs` tags/format/codec names; `prop_str_test` PASS + 6 `engine-ffi` + 5 `engine-core` tests) — sequenced hotspot, landed.
- [x] Threading/event core: two-thread model, paced presentation, EOF deferral, overflow surfacing (`ffi/src/playback.rs`, `core/src/event.rs`; C harnesses smoke 18 + eof 19 PASS) — landed.
- [x] Dead-code removal: `core/thread_model.rs` deleted (2G-2) — landed.
- [x] Audio decode + A/V sync core (`decode/src/audio.rs`, `core/src/sync.rs`, `audio/` trait + `NullBackend`; `cargo test -p engine-decode --features ffmpeg --test format_coverage`, `av_sync_roundtrip`) — landed.
- [x] Interim audible `CpalBackend` (`cpal-output`, default off; 21+1 tests green headless) — one-agent-sized, landed.
- [x] Committed C harnesses (`ffi/tests/c/run.sh`: smoke + props + eof ALL GREEN) — one-agent-sized, landed.
- [x] ABI 0.7 blueprint (playlist + EOF auto-advance) — plan doc `docs/11-abi-blueprints.md` landed (mpv refs verified in-branch: `command.c:4722–4728`, `loadfile.c:2281–2294`).
- [x] ABI 0.7 implementation (`agent/0-7-impl`): `PlaylistQueue` + kinds 13–14 + 5 externs + 4 commands + wait_event advance; `ENGINE_API_VERSION` 0.7; `ffi/tests/c/playlist.c` 33/33 + full §7 matrix green — sequenced hotspots, landed.
- [x] libmpv parity S1–S4 (`agent/s1s4`, `docs/16-libmpv-parity.md` §2): introspection names + `del_property` + `command_argv` + wall clock (`core/src/event.rs` table, `core/src/clock.rs` epoch, 8 `engine-ffi` externs; Rust unit per slice + `smoke.c`/`props.c` extensions; full §7 matrix green) — sequenced hotspots, landed; S5+ open.
- [x] libmpv parity S6–S8 (`agent/s6s8`, `docs/16-libmpv-parity.md` §2): NODE FFI + wakeup/mask + lifecycle/OSD (14 `engine-ffi` externs; Rust unit per slice + NEW `node.c` 38/38 + `eof.c`/`playlist.c` extensions 38/38 + 45/45; full §7 matrix green; §4 Q2/Q5/Q6/Q7 resolved with evidence) — sequenced hotspots, landed; S9+ post-1.0 gated.
- [x] CI workflow (`.github/workflows/ci.yml` + `cargo xtask ci-matrix`; not yet run on a runner) — one-agent-sized, landed.
- [x] libmpv parity S9/S12a/S12b, post-1.0 gated (`agent/s9s12`): hooks (`engine_hook_add/continue` + `HOOK` 14; `node.c` 69/69) + log tap (`engine_request_log_messages` + `LOG_MESSAGE` 15; `node.c` 95/95) + custom protocols (`engine_stream_cb_add_ro` + AVIO bridge; `node.c` 117/117) — full §7 matrix green per slice; `ENGINE_API_VERSION` stays 0.7.
- [x] libmpv parity S10, post-1.0 gated (`agent/s9s12`, gate `04-decisions.md` 2026-10-10 async): 6 externs + reply events 16–18 (`core/src/async_req.rs` + `EventBus` reservation + `AsyncReplyData`/`GetPropertyReplyData`); Rust unit per layer + `node.c` +81 (198/198); full §7 matrix green.
- [x] Tier-1 steps 1–2 (`docs/14`): `CpuFrame` carrier + `HwFrame::to_cpu_frame()` (`decode/src/hw_frame.rs`, `decode/src/decoder.rs`; 11 tests incl. lavfi fixture) + `render_software_upload` + `engine_pl_upload_sw_frame` shim + shared render tail (`render/`; 7 §10.2 tests) — canonical `CpuFrame` shared, step-2 mirror removed; full §7 matrix green on the merged tree.
- [x] Chapter/track lists (kinds 15–17 `chapter-list`/`track-list`/`track-count`, `PropertyFormat::Node`, `engine_get_property_node`; media-view pump, None-view render pump, no fabrication; `ENGINE_API_VERSION` stays 0.7) — `ffi/tests/c/mpv_track_selection.c` rows 18/23 re-pinned to the new contract (24/24); full C matrix 10/10 green.
- [x] Design docs: audio (`08`), subtitles (`10`), Tier-1 fallback (`14`), ecosystem verdicts (`04-decisions.md` 2026-10) — landed, no code.

## IN PROGRESS

- Native audio real (`agent/native-audio-real`) MERGED locally (push
  queued): PipeWire real (`pipewire` 0.10, `pipewire-output`) + AUHAL
  real (objc2-audio 0.3.2, `auhal-output`, darwin check 0) + selection
  wiring (AUHAL→PipeWire→WASAPI→cpal→Null, bounded probes). pipewire
  feature needs system libpipewire (absent here, recorded). Matrix
  451/451 + darwin/msvc zero.
- libass-real (`agent/libass-real`) MERGED locally (push queued):
  hand-declared minimal FFI (no new crate — crates.io libass-sys stale)
  + `AssSubtitleRenderer` + 17 headless tests + 3 box-gated raster tests.
  Feature link needs system libass (absent here, recorded).
- Known flake (unrelated, filed 2026-10-12): full-feature `engine-ffi`
  `--lib` stalls 60s+ in `stream_load_dispatch_reaches_the_handler`
  (custom-protocol dispatch); outside CI's headless matrix. Investigate
  separately from the coalesce-seeks flake.
- Wave 2026-10-12c (negotiation + wasapi, merged locally, PUSH QUEUED):
  CUDA/VT negotiation arms + crop/rotation sources + 6 geometry getters
  (header regen, no break) + WASAPI shared+exclusive backend (msvc 0,
  box-gated audible proof). Matrix 418/418 + C 10/10. Branches
  `agent/negotiation`, `agent/wasapi` merge locally, push when auth returns.
- Wave 2026-10-12b (audio/subs, coordinator-merged locally, PUSH QUEUED
  on token): pipewire stub + auhal stub (both wired, darwin cross-check
  exit 0 for auhal) + subtitle plumbing (trait/null/queue/blend) +
  boxproof (`docs/18` executable runbook + lavapipe CI job, 0 hard).
  Matrix 411/411. Branches `agent/pipewire-stub`, `agent/auhal-stub`,
  `agent/subtitles-plumbing` merge locally, push when auth returns.
- Wasapi/negotiation/boxproof relaunched after the restart killed their
  sessions (worktrees were clean). Running now.
- Audio pump (`agent/audio-pump`) MERGED: `AudioPump` (decode-thread
  driven, S10 zero-deviation, bounded drain, EOF tail drain) + session
  wiring (select/feed/delay→AvSync/reset-on-seek) + video-only degrade.
  Follow-up filed: `engine_audio_delay` extern for the ≤40ms assertion.
- Tier-1 NVDEC/CUDA follow-up, PART 1 MERGED (`agent/nvdec-decode-arm`):
  CUDA extraction arm + `NvdecFrameLayout` sidecar (variant ungrown to
  protect interop destructuring); CUDA fmt-117 software-shadow bug fixed.
  PART 2 (decode-owned): `get_format_cuda` negotiation arm — extract is
  reachable only once negotiation selects CUDA.
- Tier-1 step 5 (`agent/tier1-d3d-staging`) MERGED: `readback_d3d11va_to_cpu`
  (staging texture + copy + Map + row-copy → `CpuFrame`, NV12/P010 gates,
  1088-row crop handled) + `should_stage_after_import_error` classifier +
  16 Windows-gated tests. Wiring into `render_frame` is the sequenced
  follow-up (ffi-owned). Matrix 341/341.
- Mode-A gaps MERGED (`agent/mode-a`): requirements query (D3D11/Vulkan,
  D3D12/Metal deferred), wrap entries (fail-closed), sync tie + rules,
  color getters (crop/rotation deferred, no source). Matrix 341/341.
- Tier-1 Part 2 (`agent/tier1-part2`) MERGED — see item 29. Mode-A ran
  after it as the sole `ffi/src/lib.rs` writer.
- Wave 2026-10-12 (4 parallel, all green at merge): FFI soundness
  (`agent/ffi-soundness`: panic contract over 65 externs + seek/EOF/Send/
  validation/union-init, C harness 10/10) + Tier-1 VAAPI arm Part 1
  (`agent/tier1-vaapi`: `readback_vaapi_to_cpu` + 14 tests) + license CI
  follow-ups (`agent/license-ci`: LGPL pin + buildconf gate + taint
  label + `docs/27`) + lint adoption (`agent/lint-deltas`: 43 hard → 0).
  All merged, branches deleted. Matrix at merge: 325/325 + C 10/10.
- Tier-1 Part 2 (`agent/tier1-part2`, worktree `../avio-tier1b`):
  per-frame fallback in `render_vaapi` + probing slot + §10.4/10.5 tests.
  Spec delivered by Part 1. Merges after review.
- Mode-A gaps queued after Part 2 (both need `ffi/src/lib.rs`):
  requirements query → device import → sync contract → color getters.
- License posture (`agent/license-posture`) MERGED: dev FFmpeg is
  GPLv3-effective (buildconf verified), dynamic link verified three ways,
  rule recorded in `docs/04` (LGPL-only FFmpeg for distributed builds, no
  relicense). Open checks: pin LGPL source, CI buildconf gate, `docs/03`
  dev-build label, embedder notice.
- Windows setup: `agent/windows-setup` MERGED (build + `run.ps1` C matrix 470/472, accounting resolved via the `eof.c` pipe branch).
- D3D11 full path code-complete on main (Tracks A+B+C+D + `playback.rs`
  present-tail follow-up; matrix green — see `docs/02` items 22–23).
  Next: Windows-box Pixel 0/1/2 runbook — `verify.ps1`, `d3d11_window`
  Pixel-0 run, Pixel-1 SW-upload + Pixel-2 zero-copy runs with
  `--features d3d11,engine-interop/windows-d3d11va-d3d`, PNG artifacts +
  transcripts, debug-layer log. Deferred (designed, not started):
  demux-audio pump feeding `open_default_backend` (no dead objects wired).
- Branch hygiene 2026-10-11: all agent branches verified merged/contained and deleted — only `main` remains locally and on remote; workspace-root zips removed (copies in `attached_assets/`).
- Tier-1 next (`docs/14` steps 3–4): VAAPI readback arm (`interop/src/linux_vaapi_vulkan.rs` + per-frame fallback in `ffi/src/playback.rs`) → probing middle slot (`ffi/src/lib.rs`). Steps 5–7 OS-gated after.
- Claim via `.github/ISSUE_TEMPLATE/agent-task.md` before starting new work.

## NEXT (in order)

1. **FFI soundness hardening (own branch, own review — NOT inside setup slices).** Reviewer findings from the Windows-setup wave, verified headline first: `ffi/src/lib.rs:13` documents panic-catching but `ffi/` has zero `catch_unwind` (only two in `decode/src/demux.rs`); since Rust 1.81 escape aborts the host and profiles keep default unwind, `catch_unwind` works once added — never set `panic = "abort"` without revisiting the contract; `engine_seek`/`engine_wait_event` need finite-and-range validation (`Duration::from_secs_f64` panics on NaN/negative/INF); zero-initialize the event union; `handle_seek_flush` drain may swallow `EndOfStream` (seek-near-EOF parks in Playing); `unsafe impl Send for OutputFrame` SAFETY comment false on `SendError` path; 63/64 event-union bytes uninitialized per `wait_event`; `engine_create` ignores backend/device args (stale Phase-0 TODO). Order: panic contract first (soundness), then EOF-swallow + Send, then the rest. Gating flake FIXED: `core/src/sync.rs` live-clock asserts now use 5 ms bands (proven 5/5 + full workspace); CI Phase 4 unblocked on this item.
2. **Tier-1 steps 3–4, `docs/14` (Linux, VM-testable)** — steps 1–2 DONE (merged): `CpuFrame` carrier → upload entry. Next: VAAPI readback (`interop/src/linux_vaapi_vulkan.rs` + per-frame fallback in `ffi/src/playback.rs`) → probing middle slot (`ffi/src/lib.rs`, `ffi/src/playback.rs`). Headless tests per `14` §10.3–10.5.
3. **Test-ledger leftovers, `docs/17`** — DONE this wave (`agent/lang`: file-form `core/tests/mpv_ports_language.rs` + audio rewire; `agent/ledger`: README row-4 note + `run.sh` §3b matrix, full C matrix 10/10 green). No open ledger file work.
4. **Tier-1 rows, `docs/14` steps 5–7 (OS-gated, parallel)** — D3D staging (`interop/src/windows_d3d11va_d3d.rs`), VT lock (`interop/src/macos_videotoolbox_metal.rs`), NVDEC copy (`interop/src/linux_nvdec_vulkan.rs`). One row per agent, each with its `gpu-*` backend owner.
5. **Lavapipe runtime validation (`docs/05-next-steps.md` Step 3)** — needs a machine with a software-Vulkan ICD; unblocks frame-pool 2C. One-agent-sized, hardware-gated.
6. **Platform backends (Phases 3–4)** — Metal present (`gpu-metal/`), D3D present (`gpu-d3d/`), then Phase 2 compositor wiring on real hardware. One backend per agent.
7. **1.0 freeze** — criteria in `docs/11-abi-blueprints.md` Part 1 (stable shape ×2 releases, ≥2 platforms, no headless-testable gaps, frozen errors, compositor consumer builds). Coordinator-owned.

## NEVER (per `docs/04-decisions.md` — reopen there with new evidence, not in code)

- Player frontends, scripting/IPC/config/terminal/multi-client, OSD, full option layer.
- wgpu / naga / GStreamer / libmpv-wrappers / direct codec crates as engine deps.
- Hand-written GPU algorithms (tone mapping, allocators, bindings, codecs) — bind, don't roll.
- On-screen / VAAPI validation in this VM; claiming GPU paths proven without layers + profiler evidence.
