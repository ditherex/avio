# TODO — agentic work index

> Index, not source of truth. On any conflict, `docs/09-master-plan-status.md` wins — update both when work lands.

## DONE-checked (proof in parentheses)

- [x] Wave 2026-10-12d (native audio real + libass-real + negotiation +
  wasapi + boxproof): PipeWire/AUHAL real backends + selection, hand FFI
  `AssSubtitleRenderer`, CUDA/VT negotiation + crop sources + geometry
  getters, WASAPI backend, runbook + lavapipe CI — full matrix green.
- [x] Wave 2026-10-12c (Tier-1 completion: D3D wiring + VT lock + NVDEC
  copy + present Surface): all Tier-1 arms code-landed headless.
- [x] Wave 2026-10-12b (soundness + VAAPI Part 1 + license CI + lint):
  panic contract, readback arm, LGPL pin + gate + notice, 43 hard → 0.
- [x] License posture outcomes (`docs/26:105-130` + `docs/27`): LGPL pin,
  buildconf gate (report mode), dev-build label, embedder notice.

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
- [x] ABI 0.7 blueprint (playlist + EOF auto-advance) — plan doc `docs/11-abi-blueprints.md` landed (mpv refs verified in-branch: `command.c:4723–4734`, `loadfile.c:2281–2294`).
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

- Vulkan follow-up (`agent/vulkan-followup`) MERGED: `wrap_external`
  (embedder-owned Vulkan device adopt, disclosed no-teardown Drop) +
  win32 ext loader/accessor + `InvalidExternalHandle`. FFI wiring
  (`engine_create` surface for wrap) left to the Mode-A owner.
  P010 Vulkan format settled G10X6 (VAAPI Tier-0 mapping is the
  tree standard). Box-gated remainder: live-handle wrap proof, NT
  import pixels + debug-layer log, NVDEC import compare, staged-upload
  pixels + validation layers, lavapipe Tier-2 loop.
- Three-way wave MERGED (Anvil + Vulcan + Facade, coordinator-merged):
  audio follow-ups, subtitle decode, CI tails, Vulkan upload, NVDEC/NT
  imports, `engine_audio_delay`. Matrix 485/485 + C 10/10. Only `main`
  remains, local and remote.
- Known flake (filed 2026-10-12): full-feature `engine-ffi`
  `--lib` stalls 60s+ in `stream_load_dispatch_reaches_the_handler`
  (custom-protocol dispatch); outside CI's headless matrix. Investigate
  separately from the coalesce-seeks flake.
- Audio pump (`agent/audio-pump`) MERGED: `AudioPump` (decode-thread
  driven, S10 zero-deviation, bounded drain, EOF tail drain) + session
  wiring (select/feed/delay→AvSync/reset-on-seek) + video-only degrade.
- Windows setup: `agent/windows-setup` MERGED (build + `run.ps1` C matrix 470/472, accounting resolved via the `eof.c` pipe branch).
- D3D11 full path code-complete on main (Tracks A+B+C+D + `playback.rs`
  present-tail follow-up; matrix green — see `docs/02` items 22–23).
  Next: Windows-box Pixel 0/1/2 runbook — `verify.ps1`, `d3d11_window`
  Pixel-0 run, Pixel-1 SW-upload + Pixel-2 zero-copy runs with
  `--features d3d11,engine-interop/windows-d3d11va-d3d`, PNG artifacts +
  transcripts, debug-layer log.
- Claim via `.github/ISSUE_TEMPLATE/agent-task.md` before starting new work.

## NEXT (in order)

1. **FFI soundness — DONE** (panic guard over all externs, float saturation, union zero-init, EOS-safe flush, Send comment, create-args audit. C 10/10).
2. **Tier-1 tails (docs/14 step 8 remainder)** — all `render_frame` arms landed (VAAPI/D3D pre-existing, NVDEC + VT this wave); left: VT→Metal upload helper (Phase-3 task) + lavapipe loop. VM-testable remainder is thin.
3. **Tier-1 box proofs (D3D staging, VT lock, NVDEC copy)** — code landed headless. Driver runs stay box-gated.
4. **`engine_audio_delay` extern** — filed follow-up for the ≤40 ms A/V-sync assertion. Additive, VM-doable.
5. **Lavapipe runtime validation (`docs/05-next-steps.md` Step 3)** — needs a machine with a software-Vulkan ICD; unblocks frame-pool 2C. One-agent-sized, hardware-gated.
6. **Platform backends** — Metal present (`gpu-metal/`), then Phase 2 compositor wiring on real hardware. One backend per agent. (D3D present landed.)
7. **1.0 freeze** — criteria in `docs/11-abi-blueprints.md` Part 1 (stable shape ×2 releases, ≥2 platforms, no headless-testable gaps, frozen errors, compositor consumer builds). Coordinator-owned.
8. **Windows compile coverage** — see `docs/35-windows-coverage.md`. CI is currently disabled; `main` sat red on Windows for several waves (NVDEC/VDPAU arms, D3D11VA import, both D3D11 examples) while every Linux check stayed green. Cheapest durable guard is `scripts/windows/verify.ps1` run before push (~2 min); a CI matrix entry compiling `--target x86_64-pc-windows-msvc` is the belt to that braces. Deferred: costs CI minutes and needs the coordinator's call on re-enabling CI.

## NEVER (per `docs/04-decisions.md` — reopen there with new evidence, not in code)

- Player frontends, scripting/IPC/config/terminal/multi-client, OSD, full option layer.
- wgpu / naga / GStreamer / libmpv-wrappers / direct codec crates as engine deps.
- Hand-written GPU algorithms (tone mapping, allocators, bindings, codecs) — bind, don't roll.
- On-screen / VAAPI validation in this VM; claiming GPU paths proven without layers + profiler evidence.
