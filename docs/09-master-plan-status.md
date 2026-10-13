# Master-Plan Status — Traceability Matrix (2026-08)

Every deliverable in `docs/01-master-plan.md`, its status, and where it lives.
This is the authoritative answer to "what from the master plan is left out".

Legend: **DONE** = implemented + verified (at least headless) · **COMPILE** = real
code, compile/link-verified only · **DESIGNED** = architecture fixed, not coded ·
**PARTIAL** = some subset done · **NOT STARTED** = skeleton or absent.

---

## §4 — Public C ABI (the contract)

| Deliverable | Status | Where / notes |
|---|---|---|
| `engine_create(backend, native_device)` + backend selector (`Vulkan/D3D11/D3D12/Metal`) | DONE | `ffi/src/lib.rs` |
| `engine_destroy` | DONE | interruptible (no hang on blocked I/O) |
| `engine_load_file` / `engine_play` / `engine_pause` / `engine_seek` | DONE | seek clamped, coalesced, clock-frozen |
| `engine_acquire_frame` / `engine_release_frame` | DONE | real decode→render→output queue + recycle |
| `engine_frame_native_handle` / `pts` / `width` / `height` | DONE | |
| `engine_wait_event(ctx, out, timeout)` | DONE | blocking-wait with timeout + poll; overflow-surfaced |
| Property getters (`engine_position` / `duration` / `state`) | DONE | ABI 0.3 (additive) |
| Property observe (mpv `mpv_observe_property` analog) | DONE | ABI 0.4; committed `ffi/tests/c/run.sh` props harness 32/32 PASS (was `props_test.c` ephemeral) |
| Write-side properties + command dispatch (`engine_set_property` / `get_property` / `command`) | DONE | ABI 0.5: `core/src/params.rs` (`PlaybackParams`), `PropertyKind::Volume/Speed/Mute` + mpv aliases, `ENGINE_PROPERTY_* 4–6`, `prop_set_test.c` PASS (ephemeral `/tmp` harness; fixture recipe in `archive/07-session-summary-2026-08.md`) |
| Typed values + string properties (`engine_get_property_string` / `format` / `free`) | DONE | ABI 0.6: `engine_format_t` + `ENGINE_FORMAT_*`, `PropertyKind` 7–12 + `PropertyValue`/`PropertyFormat`/`MediaInfo` (`core/src/property.rs`), `MediaInfo` filled by `engine_load_file`, `prop_str_test` (ephemeral `/tmp` harness) PASS |
| Playlist queue + EOF auto-advance (`engine_playlist_append/next/prev/clear/get`, `playlist-pos`/`playlist-count`, `playlist-*` + `loadfile` commands) | DONE | ABI 0.7: `PlaylistQueue` (`core/src/playlist.rs`), `PropertyKind` 13–14 (DOUBLE, observe-able), `load_path` refactor, advance inside `engine_wait_event` (stale-EOF guard, no new threads/events), `ENGINE_API_VERSION` 0.7, committed `ffi/tests/c/playlist.c` 33/33 PASS |
| libmpv parity S1–S4 (introspection names, `del_property`, `command_argv`, wall clock) | DONE | 0.8-candidate, additive (no version bump): `engine_client_name/id` + `engine_event_name` (`core/src/event.rs` table, unknown ⇒ NULL), `engine_del_property` (reset to `PlaybackParams` defaults, `-6`/`-100`), `engine_command_argv` (join + delegate, `-100` edges), `engine_get_time_us/ns` (`core/src/clock.rs` monotonic epoch, null ⇒ `-1`); `smoke.c` + `props.c` extensions |
| libmpv parity S6–S8, 0.8-candidate (NODE FFI + wakeup/mask + lifecycle/OSD) | DONE (additive, headless-verified; `ENGINE_API_VERSION` stays 0.7 — minor bump at the 0.8 cut) | S6: `ENGINE_NODE_*` repr(C) mirror (mpv discriminant values) + `engine_free_node_contents` + `engine_event_to_node` (all 14 events, lossless via additive `file_loaded`/`message` union members) + `engine_command_node` (ARRAY⇒argv, MAP `_name`-only per `:948` caveat) / `engine_command_ret` (empty-MAP result); inbound copy-then-use + depth-64 gate; Q7 uniform rule, no exception. S7: wake side channel (not an event) + push-time mask (default all-ON) + callback (mpv restrictions verbatim) + Unix pipe (Q6: pipe, not eventfd); 4 externs; `eof.c` extension. S8: `START_FILE`/`PLAYBACK_RESTART`/`VIDEO_RECONFIG`/`AUDIO_RECONFIG`(defined, backend-gated no-op)/`SEEK_START` (`ENGINE_EVENT_*` 9–13) + `engine_get_property_osd_string` (Q2: `H:MM:SS`, `%.0f` volume, trimmed `%.4f` speed); Q5 left as EOF-means-EOF; `playlist.c` extension (order + 64→80 reconfig + OSD + seek chain). `node.c` NEW 38/38, `playlist.c` 45/45 |
| libmpv parity S9, post-1.0 gated (hooks: `engine_hook_add/continue` + `HOOK` 14) | DONE | v1 `on_load`/`on_preloaded`/`on_loaded` on the caller thread, 5 s auto-continue + `WARNING`, priority/registration order, property-drain-first, exactly-once continue; `HOOK` S7-gated + node-covered; committed `ffi/tests/c/node.c` extension |
| libmpv parity S12a, post-1.0 gated (log tap: `engine_request_log_messages` + `LOG_MESSAGE` 15) | DONE | wire levels minus `terminal-default`, default off, 1000/10000 bound, filter-at-push, `overflow`-prefix synthesis, `try_send`-only bridge, URL redaction; committed `ffi/tests/c/node.c` extension |
| libmpv parity S12b, post-1.0 gated (custom protocols: `engine_stream_cb_add_ro` + AVIO bridge) | DONE | read-only registry, no in-tree network code, colliding-scheme rejection, decode-thread callback contract (flat no-ABI-reentry), seek-to-0 probe, drop-is-close; committed `ffi/tests/c/node.c` end-to-end |
| libmpv parity S10, post-1.0 gated (async family: 6 externs + reply events 16–18) | DONE | wake-slot dispatch, no new threads (`core/src/async_req.rs` table + `EventBus` reply-slot reservation); `engine_command_async`/`_node_async`/`set_property_async`/`get_property_async`/`abort_async_command`/`wait_async_requests`; replies S7-gated + node-covered (`AsyncReplyData`/`GetPropertyReplyData`, 64 B union intact); queue-full ⇒ `-100` (mpv `-1` collides with backend-unavailable); committed `ffi/tests/c/node.c` extension (198/198) |
| mpv test-harness ports, wave 1 (ledger `docs/16-libmpv-parity.md`, landing record §7) | DONE (leftovers closed this wave: row-2 file-form language test + audio rewire via `agent/lang`; row-4 README note + row-12a fixture recipe via `agent/ledger`, C matrix 10/10 green) | logic → `core/tests/mpv_ports_*` (22); audio/media → `audio/tests/mpv_*` (18) + `decode/tests/mpv_*` (26); libmpv-integration → `ffi/tests/c/mpv_*.c` (98 static CHECK sites across 5 binaries); sdh/encode + GPU scale tests NOT portable (ledger §NOT with evidence); `img_format`/`repack`/`lavfi_complex` landed as documented execution overrides; no media committed |
| Header generated via cbindgen; `ENGINE_API_VERSION` | DONE | `engine.h` regenerated, `check-header` green |
| Error convention (return codes + `engine_last_error`) | DONE | ratified in `04-decisions.md` |
| C/C++ consumers compile against `engine.h` | DONE | verified `-Wall -Wextra -pedantic` |

## §5 — Backend interop matrix (the core original work)

| Row | Status | Where |
|---|---|---|
| VAAPI → Vulkan (`VASurfaceID`→DRM fd→`VK_EXT_external_memory_dma_buf`) | **COMPILE + Tier-1 PARTIAL** | Import path compiles. Readback arm `readback_vaapi_to_cpu` landed with headless tests. Per-frame fallback runs in `render_vaapi`. Runtime stays unverified. |
| NVDEC → Vulkan (CUDA ext-memory fast path) | **PARTIAL** | `with_layout` import core real + `render_nvdec` wired; layout-less single-arg entry fails closed by design. Copy arm `readback_nvdec_to_cpu` landed. CUDA extraction arm and layout sidecar landed. Negotiation arm landed. Driver run stays box-gated. |
| D3D11VA → D3D11/D3D12 (native) | **CODE-COMPLETE + Tier-1 PARTIAL** | Device, swapchain, D3dFrame, import, converter, render arm, and present externs landed. Staging readback arm and classifier landed. `render_frame` wiring and box pixels stay pending. |
| D3D11VA → Vulkan (NT shared handle) | **COMPILE + audit** | `import_nt` real code (msvc-verified) with audit G1–G4 + box-gated probes; array-slice selection fix needs box proof. Runtime stays unverified. |
| VideoToolbox → Metal (texture-cache import, Mac-box rewrite pending) | **PARTIAL** | Import stays a stub. Lock arm `readback_videotoolbox_to_cpu` landed. Link-time and Mac compile checks stay box-gated. The texture-cache sequence from `hwdec_vt_pl.m` leads. Mac-box rewrite stays pending. |

## §6 — Render pipeline

| Deliverable | Status | Notes |
|---|---|---|
| v1: libplacebo FFI (`pl_renderer`, colour/scale/HDR) | **COMPILE** | `render/src/pipeline.rs` + `engine_placebo_shim.c`; `pl_renderer` never executed (no sw Vulkan ICD) |
| v2: selective shader-IR replacement | NOT STARTED | optional, deferred by design |

## §7 — Phases

| Phase | Status | Notes |
|---|---|---|
| 0 — Skeleton & contract | DONE | decode→`HwFrame` + CLI dump; ABI contract |
| 1 — Linux/Vulkan vertical slice | **COMPILE** | `gpu-vulkan/`+interop+render+present all real code; "play a file in a window" NOT achieved (headless VM) |
| 2 — Composite into UI | **PARTIAL** | C-ABI `VkImage` handoff done + headless-verified; real webcore-compositor integration not done |
| 3 — macOS/Metal | NOT STARTED | skeleton |
| 4 — Windows/D3D | **CODE-COMPLETE (box run pending)** | Tracks A+B+C+D + present tail merged; Pixels 0–2 + audible-audio proof need the Windows box (`verify.ps1` + PNG runbook) |
| 5 — NVDEC fast path | NOT STARTED | |
| 5 — HDR pass-through correctness | **COMPILE** | AV→PL colour mapping verified vs mpv; tone-mapping runtime-unverified |
| 5 — Subtitle rendering | **PARTIAL** | Design stands. Plumbing (trait, null, queue, blend) landed with 11 tests. `AssSubtitleRenderer` landed with 17 headless tests. Raster tests and system libass link stay box-gated. |
| 5 — Audio pipeline | **PARTIAL** | Core, `cpal` interim, pump, and selection wiring landed and headless-tested. PipeWire, AUHAL, and WASAPI backends landed as real code. Audible proof stays box-gated. `engine_audio_delay` stays a filed follow-up. |
| 5 — Seeking edge cases | MOSTLY DONE | clamp, coalesce, clock-freeze, EOF deferral, post-EOF resume |
| 5 — Format coverage | **DONE (headless)** | `decode/tests/format_coverage.rs`: h264/mpeg4/vp8/vp9/av1 decode+seek matrix (3 tests, 6 codecs) |
| 6 — API stabilization (freeze 1.0) | NOT STARTED | currently 0.7; roadmap 0.5→1.0 in `docs/11-abi-blueprints.md` (Part 1) |

## §8 — Open decisions (master plan said *don't defer*)

| Decision | Status |
|---|---|
| Audio backend abstraction | **DECIDED** — `docs/08-audio-design.md` |
| Subtitle rendering | **DECIDED 2026-08** — libass via FFI (recorded in `04-decisions.md`) |
| Threading model for `engine_wait_event` | **DECIDED 2026-08** — blocking-wait + poll over a bounded typed channel (ratified in `04-decisions.md`) |
| Versioning strategy for `engine.h` | DECIDED — opaque pointers + `ENGINE_API_VERSION`, additive bumps 0.1→0.2→…→0.7 |
| Error-handling convention across C boundary | **DECIDED 2026-08** — return codes + `engine_last_error`, no out-params (ratified in `04-decisions.md`) |

## §9 — Reuse vs. rewrite

| Component | Status |
|---|---|
| FFmpeg demux/decode | DONE (thin wrapper) |
| libplacebo colour/scale/HDR | COMPILE (wired, unexecuted) |
| libass subtitles | DESIGNED (decision made; `docs/10-subtitle-design.md`; FFI not wired) |
| ash / windows-rs / objc2-metal / gpu-allocator / raw-window-handle | DONE (ash + raw-window-handle used; others latent) |
| Decode↔GPU interop shims (**new core work**) | 1/5 rows real |
| GPU↔UI-compositor handoff (**new core work**) | DONE (headless-verified) |
| Orchestration, event model, C ABI design (**new**) | DONE |

## Cross-cutting

| Item | Status |
|---|---|
| Zero-copy decode→GPU and GPU→UI | DESIGNED/COMPILE; runtime-unverified |
| Tier-1 fallback (HW→readback→upload) + per-codec probing | PARTIAL — Steps 1–7 code-landed headless (carrier, upload, VAAPI readback, probing cache, D3D staging, VT lock, NVDEC copy) + NVDEC + VideoToolbox `render_frame` arms (additive, zero ABI change; VT→Metal upload helper is a Phase-3 `gpu-metal`/`interop` task). Step 8 lavapipe loop stays pending. Box runs stay pending. |
| Principle 6 ("two platforms prove the architecture first") | respected (D3D last) — but **0** platforms runtime-proven yet |
| Frame-pool reuse (Step 2C) | NOT STARTED — hardware-gated (needs runnable libplacebo) |
| A/V sync (audio buffer by PTS + delay→clock correction) | DONE (headless) | `core/sync.rs` (`PtsQueue`/`AvSync`) + `audio/tests/av_sync_roundtrip.rs` |
| CI pipeline | **DONE** | `.github/workflows/ci.yml` consumes `cargo xtask ci-matrix` + `check-header` (see note in `05-next-steps.md`) |
| Agent-ready system (layout, writing rules, lint) | DONE | `docs/23-agent-ready-system.md`; root `AGENTS.md` Strict + lint-clean; `docs-lint` CI job gates the rewritten set; crate deltas adopt on edit |
| Dead code: `core/thread_model.rs` (`ThreadSet`/`ShutdownToken`) | REMOVED (2026-08) — `playback.rs` spawns threads directly; one threading model only |

---

## What is left out (consolidated), and the plan to close it

### VM-doable now (no GPU needed)
0. **ABI 0.5 — write-side properties + command dispatch** (`engine_set_property`, unified `engine_get_property`, `engine_command`; volume/speed/mute). → **DONE**: blueprint was `docs/11-abi-blueprints.md`; `prop_set_test` (ephemeral `/tmp` harness) PASS + 15 new `engine-ffi` unit tests green.
0. **ABI 0.6 — typed values + string properties** (`engine_get_property_string` / `format` / `engine_free`; `filename`/`path`/`media-title`/`format`/`video-codec`/`audio-codec`; decode-layer metadata plumbing). → **DONE**: blueprint was `docs/11-abi-blueprints.md`; `prop_str_test` (ephemeral `/tmp` harness, titled + untitled fixtures) PASS + 6 new `engine-ffi` + 5 new `engine-core` unit tests green; `ENGINE_API_VERSION` 0.6.
0. **ABI 0.7 — playlist queue + EOF auto-advance** (`engine_playlist_append/next/prev/clear/get`; `playlist-pos`/`playlist-count` DOUBLE; `playlist-next/prev/clear` + `loadfile` commands; advance inside `engine_wait_event` with stale-EOF guard). → **DONE**: blueprint `docs/11-abi-blueprints.md` (mpv cites verified: property table `command.c:4722–4728`, empty-pos −1 at `command.c:3655–3660`, `CHANGE_PLAYLIST` table `command.c:4929–4931`, EOF→next `loadfile.c:2281–2294`); committed `ffi/tests/c/playlist.c` 33/33 PASS + 5 new `engine-ffi` + 8 new `engine-core` unit tests green; `ENGINE_API_VERSION` 0.7; no new events, no struct changes, NODE stays reserved.
1. **Ratify the remaining §8 decisions** — subtitles (libass), threading model, error convention → recorded in `04-decisions.md` (done 2026-08).
2. **Property observe/subscribe** (mpv `mpv_observe_property` analog): additive ABI — subscribe to a property, receive `ENGINE_EVENT_PROPERTY_CHANGED` on change (position ticks, state, duration). Reuses the event bus; fully headless-testable. → **DONE (2026-08, Step 2G-1)**: `engine_observe_property`/`engine_unobserve_property`, ABI 0.4, `props_test.c` 32/32 PASS (ephemeral `/tmp` harness, wiped on reset); also fixed a pre-existing seek/pacing deadlock (`seek_in_flight` gate, regression-tested).
3. **Remove/wire dead `core/thread_model.rs`** — either delete `ThreadSet`/`ShutdownToken` or migrate `playback.rs` onto them; currently two threading models live in the tree. → **DONE (2026-08, Step 2G-2)**: deleted.
4. **Frame-pool plumbing unit tests (2C, partial)** — the keyed-LRU pool logic can be unit-tested on the synthetic software path even though runtime texture reuse stays hardware-gated. → **RE-SCOPED (N/A until 2C)**: Step 2C is NOT STARTED / hardware-gated, so no pool code exists to test; writing a speculative pool would recreate the dead code 2G-2 removes.
5. **Format-coverage decode tests** — software-decode matrix (h264, mpeg4, vp8/9, av1 if libav has it) asserting demux/decode/seeks per codec. → **DONE (2026-08)**: `decode/tests/format_coverage.rs`, 3 tests / 6 codecs, all PASS headless (`cargo test -p engine-decode --features ffmpeg --test format_coverage`).
6. **Subtitle design doc + ABI sketch** (`docs/10-subtitle-design.md`) — libass lifecycle, render-thread ownership, overlay compositing, `engine_set_subtitles` surface. → **DONE (2026-08)**: doc written; no code yet (Phase 5).
7. **CI workflow** — a `.github/workflows` running `cargo xtask ci-matrix` configs + `check-header` (note: Nix store paths make this environment-specific; lowest-cost is a Linux runner with the native libs installed). → **DONE (2026-08)**: `.github/workflows/ci.yml` — fmt, headless tests ×3 OS, ffmpeg-gated decode/A-V-sync tests, `check-header`, and the `ci-matrix`-driven feature-matrix job. Workflow deletes the VM-specific `.cargo/config.toml` pins in jobs that need native deps. Status stays provisional until a runner goes green (see `02-current-state.md` known debt).

### Hardware-gated (in dependency order)
1. **Step 3** — lavapipe runtime validation (decode→import→render→acquire→release). Unblocks 2C and the only real frame-pool observation.
2. **Step 4 / Phase 1 completion** — real GPU: VAAPI→DMA-BUF→VkImage→libplacebo→swapchain present. Proves the vertical slice and zero-copy.
3. **Phase 2 completion** — wire the `VkImage` handoff into the webcore UI compositor on Linux.
4. **Phase 3** — macOS/Metal (VideoToolbox→CVMetalTextureCache→MTLTexture + present).
5. **Phase 4** — Windows/D3D (D3D11VA native + D3D11VA→Vulkan).
6. **Phase 5** — NVDEC fast path; audio backends (null→PipeWire→WASAPI→AUHAL); subtitle rendering runtime; HDR tone-mapping correctness; format coverage on real HW.
7. **Phase 6** — freeze `ENGINE_API_VERSION` 1.0 after the UI has shipped on ≥2 platforms.

Nothing else in the master plan is outstanding; the rest is either done, compile-verified, or explicitly deferred.
