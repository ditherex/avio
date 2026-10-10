# TODO — agentic work index

> Index, not source of truth. On any conflict, `docs/09-master-plan-status.md` wins — update both when work lands.

## DONE-checked (proof in parentheses)

- [x] ABI 0.3–0.4: property poll + observe (`engine_observe_property`; `ffi/tests/c/run.sh` props 32/32 PASS; `core/src/property.rs`, `ffi/src/lib.rs`) — sequenced hotspot, landed.
- [x] ABI 0.5: write-side props + command dispatch (`engine_set_property`/`get_property`/`command`; `core/src/params.rs`; ephemeral `prop_set_test` PASS + 15 `engine-ffi` unit tests) — sequenced hotspot, landed.
- [x] ABI 0.6: typed values + string props + metadata plumbing (`engine_format_t`, `engine_free`, `MediaInfo`; `decode/src/demux.rs` tags/format/codec names; `prop_str_test` PASS + 6 `engine-ffi` + 5 `engine-core` tests) — sequenced hotspot, landed.
- [x] Threading/event core: two-thread model, paced presentation, EOF deferral, overflow surfacing (`ffi/src/playback.rs`, `core/src/event.rs`; C harnesses smoke 18 + eof 19 PASS) — landed.
- [x] Dead-code removal: `core/thread_model.rs` deleted (2G-2) — landed.
- [x] Audio decode + A/V sync core (`decode/src/audio.rs`, `core/src/sync.rs`, `audio/` trait + `NullBackend`; `cargo test -p engine-decode --features ffmpeg --test format_coverage`, `av_sync_roundtrip`) — landed.
- [x] Interim audible `CpalBackend` (`cpal-output`, default off; 21+1 tests green headless) — one-agent-sized, landed.
- [x] Committed C harnesses (`ffi/tests/c/run.sh`: smoke + props + eof ALL GREEN) — one-agent-sized, landed.
- [x] ABI 0.7 blueprint (playlist + EOF auto-advance) — plan doc `docs/15-playlist-0-7.md` landed (mpv refs verified in-branch: `command.c:4722–4728`, `loadfile.c:2281–2294`).
- [x] ABI 0.7 implementation (`agent/0-7-impl`): `PlaylistQueue` + kinds 13–14 + 5 externs + 4 commands + wait_event advance; `ENGINE_API_VERSION` 0.7; `ffi/tests/c/playlist.c` 33/33 + full §7 matrix green — sequenced hotspots, landed.
- [x] libmpv parity S1–S4 (`agent/s1s4`, `docs/16-libmpv-parity.md` §2): introspection names + `del_property` + `command_argv` + wall clock (`core/src/event.rs` table, `core/src/clock.rs` epoch, 8 `engine-ffi` externs; Rust unit per slice + `smoke.c`/`props.c` extensions; full §7 matrix green) — sequenced hotspots, landed; S5+ open.
- [x] libmpv parity S6–S8 (`agent/s6s8`, `docs/16-libmpv-parity.md` §2): NODE FFI + wakeup/mask + lifecycle/OSD (14 `engine-ffi` externs; Rust unit per slice + NEW `node.c` 38/38 + `eof.c`/`playlist.c` extensions 38/38 + 45/45; full §7 matrix green; §4 Q2/Q5/Q6/Q7 resolved with evidence) — sequenced hotspots, landed; S9+ post-1.0 gated.
- [x] CI workflow (`.github/workflows/ci.yml` + `cargo xtask ci-matrix`; not yet run on a runner) — one-agent-sized, landed.
- [x] libmpv parity S9/S12a/S12b, post-1.0 gated (`agent/s9s12`): hooks (`engine_hook_add/continue` + `HOOK` 14; `node.c` 69/69) + log tap (`engine_request_log_messages` + `LOG_MESSAGE` 15; `node.c` 95/95) + custom protocols (`engine_stream_cb_add_ro` + AVIO bridge; `node.c` 117/117) — full §7 matrix green per slice; `ENGINE_API_VERSION` stays 0.7.
- [x] libmpv parity S10, post-1.0 gated (`agent/s9s12`, gate `04-decisions.md` 2026-10-10 async): 6 externs + reply events 16–18 (`core/src/async_req.rs` + `EventBus` reservation + `AsyncReplyData`/`GetPropertyReplyData`); Rust unit per layer + `node.c` +81 (198/198); full §7 matrix green.
- [x] Design docs: audio (`08`), subtitles (`10`), Tier-1 fallback (`14`), ecosystem verdicts (`04-decisions.md` 2026-10) — landed, no code.

## IN PROGRESS

- None — no open branches with unmerged work at the time of writing. Claim via `.github/ISSUE_TEMPLATE/agent-task.md` before starting.

## NEXT (in order)

1. **Tier-1 implementation, `docs/14` steps 1–4 (Linux, VM-testable)** — `CpuFrame` carrier (`decode/src/hw_frame.rs`) → upload entry (`render/src/pipeline.rs` + shim) → VAAPI readback (`interop/src/linux_vaapi_vulkan.rs`) → probing middle slot (`ffi/src/lib.rs`, `ffi/src/playback.rs`). Steps 1–2 sequenced; step 3 parallel-safe after 1–2. Headless tests per `14` §10.1–10.5.
2. **Tier-1 rows, `docs/14` steps 5–7 (OS-gated, parallel)** — D3D staging (`interop/src/windows_d3d11va_d3d.rs`), VT lock (`interop/src/macos_videotoolbox_metal.rs`), NVDEC copy (`interop/src/linux_nvdec_vulkan.rs`). One row per agent, each with its `gpu-*` backend owner.
3. **Lavapipe runtime validation (`docs/05-next-steps.md` Step 3)** — needs a machine with a software-Vulkan ICD; unblocks frame-pool 2C. One-agent-sized, hardware-gated.
4. **Platform backends (Phases 3–4)** — Metal present (`gpu-metal/`), D3D present (`gpu-d3d/`), then Phase 2 compositor wiring on real hardware. One backend per agent.
5. **1.0 freeze** — criteria in `docs/12-master-plan-0-6.md` Part 1 (stable shape ×2 releases, ≥2 platforms, no headless-testable gaps, frozen errors, compositor consumer builds). Coordinator-owned.

## NEVER (per `docs/04-decisions.md` — reopen there with new evidence, not in code)

- Player frontends, scripting/IPC/config/terminal/multi-client, OSD, full option layer.
- wgpu / naga / GStreamer / libmpv-wrappers / direct codec crates as engine deps.
- Hand-written GPU algorithms (tone mapping, allocators, bindings, codecs) — bind, don't roll.
- On-screen / VAAPI validation in this VM; claiming GPU paths proven without layers + profiler evidence.
