# Current State

> What the code is *right now*, at a glance. For "why", see `04-decisions.md`; for
> the live gap list, see `09-master-plan-status.md`; for the session-by-session
> history behind this state, see `archive/07-session-summary-2026-08.md`.

## Verified build baseline

```sh
cargo check --workspace --features linux-vaapi-vulkan,libplacebo
```

→ **zero errors, warnings only.** This is the canonical baseline. If a fresh
session's first check does not match this, something regressed or the
environment differs — investigate before assuming new work broke it.

Also expected clean: `cargo check --workspace` (default),
`cargo check --workspace --all-targets --features linux-vaapi-vulkan,libplacebo`,
and `cargo test --workspace --no-default-features`.

## What is real today (headless-verified)

| Capability | Status | Where |
|---|---|---|
| C ABI contract (`engine.h`, cbindgen-generated, opaque pointers, versioned) | DONE | `ffi/src/lib.rs`, `xtask` (`check-header` green) |
| Backend selector (`engine_backend_t`): Vulkan / D3D11 / D3D12 / Metal | DONE | `ffi/src/lib.rs` |
| create / destroy (interruptible shutdown, `AVIOInterruptCB`) | DONE | `ffi/src/lib.rs`, `decode/src/demux.rs` |
| load / play / pause / seek (clamped, coalesced, clock-frozen) | DONE | `ffi/src/lib.rs` |
| Two-thread model (decode + render), paced presentation, EOF deferral | DONE | `ffi/src/playback.rs` |
| acquire / release frame (bounded evict-oldest output queue + recycle) | DONE | `ffi/src/playback.rs` |
| Property poll + observe (`engine_position/duration/state`, `engine_observe_property`) | DONE | `ffi/src/lib.rs`, `core/src/property.rs` |
| Property write + unified getter + commands (`engine_set_property`, `engine_get_property`, `engine_command`; volume/speed/mute) | DONE (ABI 0.5, headless-verified) | `core/src/params.rs`, `ffi/src/lib.rs` (`do_play`/`do_pause`/`do_seek` internals, no extern re-entry) |
| Typed property values + string properties (`engine_get_property_string` / `format` / `set_property_string` / `free`; `filename`/`path`/`media-title`/`format`/`video-codec`/`audio-codec`) | DONE (ABI 0.6, headless-verified) | `core/src/property.rs` (`PropertyValue`/`PropertyFormat`/`MediaInfo`), `ffi/src/lib.rs` (`engine_format_t`, `libc::malloc` strings, `MediaInfo` filled by `engine_load_file`) |
| Playlist queue + EOF auto-advance (`engine_playlist_append/next/prev/clear/get`; `playlist-pos`/`playlist-count`; `playlist-next/prev/clear`, `loadfile` commands; advance inside `engine_wait_event`) | DONE (ABI 0.7, headless-verified) | `core/src/playlist.rs` (`PlaylistQueue`), `core/src/property.rs` (kinds 13–14, DOUBLE), `ffi/src/lib.rs` (`load_path` refactor, five externs, four command arms, stale-EOF guard), `ffi/tests/c/playlist.c` 33/33 |
| Chapter/track lists (`chapter-list`/`track-list` NODE via `engine_get_property_node` + `track-count` DOUBLE/counts on the double channel; converters from decode `ChapterEntry`/`TrackEntry`; render-thread pump skips list observers, no fabrication) | DONE (additive, headless-verified; `ENGINE_API_VERSION` stays 0.7 — minor bump at the 0.8 cut) | `core/src/property.rs` (kinds 15–17, `PropertyFormat::Node`), `core/src/node.rs` (name map), `ffi/src/lib.rs` (`property_node`, extern, media-view pump), `ffi/src/playback.rs` (None-view pump), `ffi/tests/c/mpv_track_selection.c` rows 18/23 re-pinned (24/24) |
| libmpv parity S1–S4, 0.8-candidate (`engine_client_name/id`, `engine_event_name`; `engine_del_property`; `engine_command_argv`; `engine_get_time_us/ns`) | DONE (additive, headless-verified; `ENGINE_API_VERSION` stays 0.7 — minor bump at the 0.8 cut) | `core/src/event.rs` (`event_name` table), `core/src/clock.rs` (`monotonic_us/ns` epoch), `ffi/src/lib.rs` (8 externs, no new threads), `ffi/tests/c/smoke.c` + `props.c` extensions |
| libmpv parity S6–S8, 0.8-candidate (NODE FFI + wakeup/mask + lifecycle/OSD) | DONE (additive, headless-verified; `ENGINE_API_VERSION` stays 0.7 — minor bump at the 0.8 cut) | S6: `ENGINE_NODE_*` repr(C) mirror (mpv discriminant values) + `engine_free_node_contents` + `engine_event_to_node` (all 14 events, lossless via additive `file_loaded`/`message` union members) + `engine_command_node` (ARRAY⇒argv, MAP `_name`-only per `:948` caveat) / `engine_command_ret` (empty-MAP result); inbound copy-then-use + depth-64 gate; Q7 uniform rule, no exception. S7: wake side channel (not an event) + push-time mask (default all-ON) + callback (mpv restrictions verbatim) + Unix pipe (Q6: pipe, not eventfd); 4 externs; `eof.c` extension. S8: `START_FILE`/`PLAYBACK_RESTART`/`VIDEO_RECONFIG`/`AUDIO_RECONFIG`(defined, backend-gated no-op)/`SEEK_START` (`ENGINE_EVENT_*` 9–13) + `engine_get_property_osd_string` (Q2: `H:MM:SS`, `%.0f` volume, trimmed `%.4f` speed); Q5 left as EOF-means-EOF; `playlist.c` extension (order + 64→80 reconfig + OSD + seek chain). `node.c` NEW 38/38, `playlist.c` 45/45 |
| libmpv parity S9, post-1.0 gated (hooks: `engine_hook_add/continue` + `HOOK` 14) | DONE (additive, headless-verified; `ENGINE_API_VERSION` stays 0.7) | v1 `on_load`/`on_preloaded`/`on_loaded` on the caller thread, 5 s auto-continue + `WARNING` (mpv blocks indefinitely — documented), priority/registration order, property-drain-first, exactly-once continue; `HOOK` S7-gated + node-covered; `node.c` +31 |
| libmpv parity S12a, post-1.0 gated (log tap: `engine_request_log_messages` + `LOG_MESSAGE` 15) | DONE (additive, headless-verified; `ENGINE_API_VERSION` stays 0.7) | wire levels minus `terminal-default`, default off, 1000/10000 bound, filter-at-push, overflow synthesizes `prefix=overflow`, `try_send`-only bridge, URL redaction; producers = demux-open failure + hook auto-continue; `node.c` +26 |
| libmpv parity S12b, post-1.0 gated (custom protocols: `engine_stream_cb_add_ro` + AVIO bridge) | DONE (additive, headless-verified; `ENGINE_API_VERSION` stays 0.7) | read-only registry, no in-tree network code, colliding schemes rejected, decode-thread callback contract (flat no-ABI-reentry), seek-to-0 probe, drop-is-close; `node.c` +22 end-to-end |
| libmpv parity S10, post-1.0 gated (async family: 6 externs + replies 16–18) | DONE (additive, headless-verified; `ENGINE_API_VERSION` stays 0.7) | wake-slot dispatch, no new threads: validate + reserve-first (`reply_userdata`-keyed `core/src/async_req.rs` table), execute synchronously in the `wait_event` pump, command-only abort (in-flight runs to completion, reply suppressed), no ordering, sync stays fast path; replies S7-gated + node-covered; queue-full ⇒ `-100` (mpv `-1` collides with backend-unavailable); `node.c` +81 |
| Event bus with overflow surfacing (`ENGINE_EVENT_QUEUE_OVERFLOW`) | DONE | `core/src/event.rs` |
| Audio decode (`AudioDecoder`) | DONE | `decode/src/audio.rs` |
| `AudioBackend` trait + `NullBackend` + negotiation types | DONE | `audio/` |
| Core A/V sync (`PtsQueue`/`AudioSync`/`AvSync`, delay→clock correction) | DONE | `core/src/sync.rs` |
| Format coverage (h264/mpeg4/vp8/vp9/av1 decode+seek) | DONE | `decode/tests/format_coverage.rs` |
| CI workflow | DONE (not yet run on a runner) | `.github/workflows/ci.yml` |

## What is NOT real yet

| Item | Status |
|---|---|
| GPU runtime (Vulkan device, libplacebo pipeline, swapchain, present) | Compiles; never executed — headless VM, no GPU, no software-Vulkan ICD |
| Interop matrix | Import: 2 rows compile (VAAPI→Vulkan, D3D11VA→D3D11). Readback: 4 arms landed headless (VAAPI, D3D staging, VT lock, NVDEC copy). D3D11VA→Vulkan compiles behind its feature (audited, box-gated). Runtime stays unverified. |
| Zero-copy decode→GPU and GPU→UI handoff | DESIGNED/COMPILE; runtime-unverified |
| Frame-pool reuse | NOT STARTED (hardware-gated — needs runnable libplacebo, Step 2C) |
| On-screen playback / present loop | Impossible in this VM |
| Platform audio backends (PipeWire/WASAPI/AUHAL) | Real code landed with selection wiring. Contract tests green. Audible proof stays box-gated. |
| Subtitle rendering | Plumbing plus `AssSubtitleRenderer` landed headless. Raster proof stays box-gated. |
| Write-side property API, command dispatch | DONE (ABI 0.5) |
| Typed property values, string properties | DONE (ABI 0.6) |
| macOS/Metal + Windows/D3D | D3D11 path is code-complete on main. Present tail and converter landed. Metal stays a stub. Box pixels stay pending. |
| Tier-1 fallback (HW→readback→upload arm per interop row) | PARTIAL (steps 1–7 code-landed headless: carrier, upload, VAAPI readback, probing cache, D3D staging, VT lock, NVDEC copy; lavapipe loop and wiring tails pending; full spec `docs/14-tier1-fallback-design.md`) |
| Tier-2 path (SW decode→upload) | PARTIAL (`HwFrame::Software` + `to_cpu_frame` + `render_software_upload` exist, headless-tested; lavapipe and full-loop runtime stay unverified) |

## Known debt

- **Runtime validation is impossible here** (headless VM): verify at
  compile/link level only; do not attempt on-screen presentation.
- **CI workflow committed but not yet run** — `.github/workflows/ci.yml` is
  written against `cargo xtask ci-matrix` + `check-header` and validated
  command-by-command in this VM, but no runner has executed it yet.
- **Null-ctx handling is inconsistent across the ABI.** Most functions
  `.expect()` on a null `ctx` (panics across FFI); `engine_state` and the
  frame/event getters guard null gracefully. The unified
  `engine_get_property` (ABI 0.5) is null-safe from the start, and the ABI 0.5
  work also made `engine_play`/`engine_pause`/`engine_seek`,
  `engine_set_property`, and `engine_command` return `-100` on null ctx
  instead of panicking (mpv returns `MPV_ERROR_INVALID_PARAMETER`).
  `engine_load_file` / `engine_observe_property` and the
  frame getters still `.expect()`. `engine_wait_event` joined the null-safe
  set in ABI 0.7 (returns `-100` on null ctx/out instead of panicking).
  Tighten the rest
  in a future hardening pass.
- **Doc-layout drift:** the workspace was flattened (crates live at the repo
  root, not under `engine/`); older archive docs still use the `engine/`
  prefix and `attached_assets/mpv` — treat `../mpv/` as the reference path.
- **Seek-flake fixed (2026-10):** `ffi::playback::session_coalesces_rapid_seeks`
  now uses a thread rendezvous with a 120 s failsafe. It survives parallel load.
  Run per-crate suites for signal. Run the full workspace for proof.

## 2026-08 work history (one line per slice)

Detailed narratives and verification logs are in `archive/07-session-summary-2026-08.md`;
decisions and mpv references in `04-decisions.md`. Older full-state snapshots:
`archive/02-current-state-v0.4.md`, `archive/05-next-steps-v0.4.md`.

1. Phase-1 vertical slice: decode→render→output queue + end-to-end seek.
2. Clock pacing, seek hardening (clamp/coalesce), EOF deferral, audio design.
3. Property/state queries, event-queue overflow, seek clock-freeze (ABI 0.3).
4. Master-plan gap analysis + §8 decisions ratified.
5. Product shape ratified: libmpv-only library; frontends are consumers' job.
6. Property observe, seek/pacing deadlock fix, dead-code removal (ABI 0.4).
7. Audio decode + A/V sync core + format coverage + subtitle doc + CI.

## 2026-10 work history (one line per slice)

1. Agent infrastructure: `AGENTS.md` (+`CLAUDE.md`), `scripts/` bootstrap
   (proven green from a wiped box), `docs/13-parallel-agents.md`, `.github/`
   CI + templates; mpv reference cloned to `../mpv`.
2. Env lessons corrected: channel-pinned nix installs, both pkg-config vars
   (crate forwards plain `PKG_CONFIG_PATH` only), bindgen header discovery.
3. Ecosystem fit mapped (binding, in `04-decisions.md`): Tier ladder, no-wgpu,
   libplacebo-shim confirmed, cpal+rubato interim, study list.
4. Docs hygiene sweep: fixed stale prefixes/paths/versions/scopes across
   `README.md` + `docs/` (see `04-decisions.md` process note below).
5. ABI 0.5: write-side properties + command dispatch (`engine_set_property`,
   `engine_get_property`, `engine_command`; volume/speed/mute;
   `core/src/params.rs`; `do_play`/`do_pause`/`do_seek` internals).
6. Decode metadata plumbing (0.6 §2.5, `agent/decode-meta`): codec/format/tags
   extraction + test, additive only; core/ffi readers pending.
7. Interim audible `CpalBackend` (cpal 0.18 + rubato 5, `agent/audio-cpal`):
   `cpal-output` feature default-off, 21+1 tests green headless; ALSA env
   folded into `setup-cargo-config.sh`; native backends still Phase 5.
8. ABI 0.6: typed property values + string properties (`engine_format_t`,
   `engine_get_property_string` / `format` / `set_property_string` /
   `engine_free`; `filename`/`path`/`media-title`/`format`/`video-codec`/
   `audio-codec`; `MediaInfo` filled by `engine_load_file`; `ENGINE_API_VERSION`
   0.5→0.6; `prop_str_test` (ephemeral `/tmp` harness) PASS).
9. Committed C ABI harnesses (`ffi/tests/c/run.sh`: smoke 18 + props 32 +
   eof 19, ALL GREEN; `agent/c-harness` finished by coordinator incl. POSIX,
   native-link, and sampling-race fixes).
10. ABI 0.7: playlist queue + EOF auto-advance (`agent/0-7-impl`):
    `core/src/playlist.rs` (`PlaylistQueue` + unit tests), `PropertyKind`
    13–14 (`playlist-pos`/`playlist-count`, DOUBLE, mpv cites verified at
    `command.c:4723–4734`/`3655–3660`/`4935–4936`), `engine_playlist_*` ×5,
    `playlist-next/prev/clear` + `loadfile` commands, `load_path` refactor
    (no behaviour change — smoke/props/eof still green), advance inside
    `engine_wait_event` with stale-EOF guard, `ENGINE_API_VERSION` 0.6→0.7;
    `ffi/tests/c/playlist.c` 33/33, full §7 matrix green.
11. libmpv parity S1–S4 (`agent/s1s4`, `docs/16-libmpv-parity.md` §2): S1
    introspection names (`engine_client_name` static `"avio-engine"`,
    `engine_client_id` constant 1, `engine_event_name` kebab-case table over
    the 9 `ENGINE_EVENT_*` codes in `core/src/event.rs`, unknown ⇒ NULL);
    S2 `engine_del_property` (writable DOUBLE/FLAG reset to
    `PlaybackParams` defaults, read-only/unknown/`pause` ⇒ `-6`, null
    ctx ⇒ `-100`); S3 `engine_command_argv` (space-join + delegate to
    `command` internals, null/empty/null-element ⇒ `-100`, Q1 pinned);
    S4 `engine_get_time_us/ns` (process-wide `OnceLock<Instant>` epoch in
    `core/src/clock.rs`, null ctx ⇒ `-1` divergence documented). Additive
    only — no struct breaks, no new threads, no version bump (0.8 cut owns
    it); `smoke.c` + `props.c` extensions, full §7 matrix green.
12. libmpv parity S6–S8 (`agent/s6s8`, `docs/16-libmpv-parity.md` §2): S6 NODE
    FFI (`ENGINE_NODE_*` mirror, `engine_free_node_contents`,
    `engine_event_to_node` lossless via additive union members,
    `engine_command_node`/`engine_command_ret` with empty-MAP results,
    copy-then-use + depth-64 gate, Q7 uniform/no-exception; NEW
    `ffi/tests/c/node.c` 38/38); S7 wakeup side channel + push-time mask +
    callback + Unix pipe (Q6 pipe-not-eventfd) with 4 externs and `eof.c`
    extension (38/38); S8 five lifecycle events (`ENGINE_EVENT_*` 9–13,
    `START_FILE` pre-open, `PLAYBACK_RESTART` on play + first post-seek
    frame, per-configure `VIDEO_RECONFIG` with dims, backend-gated
    `AUDIO_RECONFIG` no-op, sync `SEEK_START`; Q5 EOF-means-EOF) +
    `engine_get_property_osd_string` (Q2 source-grounded `H:MM:SS`/`%.0f`/
    trimmed-`%.4f` rules) with `playlist.c` extension (45/45). Additive
    only — no struct breaks (union grows within 64 B), no new threads, no
    version bump (`ENGINE_API_VERSION` stays 0.7); full §7 matrix green.
13. libmpv parity S9 (`agent/s9s12`, `docs/16-libmpv-parity.md` §2 + gate
    `04-decisions.md` 2026-10-10 hooks): `engine_hook_add/continue` + `HOOK`
    (14); v1 points on the caller thread, 5 s auto-continue + `WARNING`,
    priority/registration order, drain-first, exactly-once; S7-gated +
    node-covered; `node.c` +31 (69/69), full §7 matrix green.
14. libmpv parity S12a (`agent/s9s12`, gate 2026-10-10 log):
    `engine_request_log_messages` + `LOG_MESSAGE` (15); wire levels minus
    `terminal-default`, default off, 1000/10000 bound, filter-at-push,
    `overflow`-prefix synthesis, non-blocking bridge, URL redaction;
    `node.c` +26 (95/95), full §7 matrix green.
15. libmpv parity S12b (`agent/s9s12`, gate 2026-10-10 stream-protocols):
    `engine_stream_cb_add_ro` + AVIO bridge; read-only table, no network
    code, colliding-scheme rejection, decode-thread contract, seek-to-0
    probe; `node.c` +22 end-to-end (117/117), full §7 matrix green.
16. libmpv parity S10 (`agent/s9s12`, gate 2026-10-10 async):
    `engine_command_async` / `_node_async` / `set_property_async` /
    `get_property_async` / `abort_async_command` / `wait_async_requests` +
    `COMMAND_REPLY` (16) / `SET_PROPERTY_REPLY` (17) / `GET_PROPERTY_REPLY`
    (18); wake-slot dispatch (no new threads), reserve-first on the
    `reply_userdata`-keyed `core/src/async_req.rs` table, synchronous
    execution in the `wait_event` pump, command-only abort, no ordering;
    S7-gated + node-covered (`AsyncReplyData`/`GetPropertyReplyData` union
    members, 64 B intact); queue-full ⇒ `-100` (mpv `-1` collides with
    backend-unavailable — documented); `node.c` +81 (198/198), full §7
    matrix green.
17. mpv test-harness ports, wave 1 (`agent/portlogic` + `agent/portmedia` + `agent/portinteg`, ledger `docs/16-libmpv-parity.md`):
    pure-logic → `core/tests/mpv_ports_{json,format,collections,clock,paths}.rs` (22 tests; json 22-row matrix incl. 6 fail + 5 extension rows verified by recount);
    audio/media → `audio/tests/mpv_{chmap,language,swresample}.rs` (18) + `decode/tests/mpv_{img_format,repack}.rs` (26, ffmpeg-gated tables);
    libmpv-integration → `ffi/tests/c/mpv_{lifetime,file_loading,lavfi_complex,options,track_selection}.c`
    (97 static CHECK sites / 116 dynamic asserts incl. 5 idempotency rows; sdh_filter/encode NOT portable, documented).
    Non-portable by evidence: gl_video/scale/swscale-display/coeff-tables/palette/zimg. No src/ production changes (test-only wave); no media committed.
18. Audit wave (4 read-only audits + closures): logic/media/harness verdicts SOUND with minor findings closed
    (`agent/auditfix`: citations, weak asserts, wording; json alnum-tail divergence documented+tested);
    engine defect fixed (`agent/idem`): pause-on-Paused / play-on-Playing now idempotent 0 per documented no-op contract
    (mpv `set_pause_state` evidence; `can_play/can_pause` guards unchanged so `cycle pause` still toggles).
19. Tier-1 steps 1–2 + chapter/track lists + lang + ledger merge wave (coordinator, smallest-first):
    `agent/cpuframe` (CpuFrame + `to_cpu_frame`, 11 tests) → `agent/upload`
    (upload entry + shared tail, mirror dropped for the canonical type, 7 §10.2
    tests) → `agent/chapters` (kinds 15–17 + `engine_get_property_node` +
    header regen + `mpv_track_selection` rows 18/23 re-pinned, C matrix 10/10).
    Env reset mid-session: full `bootstrap.sh` re-provision (toolchain + nix
    profile wiped), per-worktree configs regenerated, orphan `s10-wip` stash
    verified superseded by 64927b0 and dropped, `CLAUDE.md` symlinks restored.
20. Windows setup merged (`agent/windows-setup`): cfg-gated Unix wake-pipe
    types, `scripts/windows/` provisioning (FFMPEG_DIR + BtbN 7.1/8.1 matrix
    note in `docs/03`), `run.ps1` C matrix green on the Intel box (470/472 —
    per-binary accounting owed), `common.h` QPC/nanosleep + pthread shims.
    Sync 1µs flake fixed on main (5 ms bands, 5/5 + full workspace) to unblock
    `verify.ps1` green on rebase. Next: `agent/d3d11-phase4` per
    `docs/22-d3d11-full-path-plan.md` (first pixels, H.264 native path).
21. D3D11 phase4 merged (`agent/d3d11-phase4`, steps 1a+1a′, 2026-10-11):
    real `D3D11CreateDevice` in `gpu-d3d/src/device.rs` (explicit FL 11.0,
    AddRef-adopt rule, `CheckFormatSupport` fail-closed, device lock +
    FFmpeg lock callbacks, SINGLETHREADED reject) + `device_tests.rs`
    (343 ln); `docs/20-d3d11-windows-traps.md` (five measured wrong
    assumptions) is now mandatory pre-read for Windows code (root
    AGENTS.md item 7); `docs/22-d3d11-full-path-plan.md` (tracks A–D to
    end-to-end windowed H.264 + interim cpal audio); `docs/19`
    Pixel-2 refinements (copy-default mpv-verified, zero-copy
    non-negotiable per principle 4, visual proof = PNG artifact +
    transcript). Branch hygiene: all agent branches verified
    merged/contained and deleted — only `main` remains locally and on
    remote; workspace-root zips removed. Next: tracks A+B+D parallel,
    then C (converter + FFI wiring + Pixels 1–2).
22. D3D11 tracks A+B+D merged (2026-10-11, order B→A→D, all green):    B (`frame.rs` D3dFrame + zero-copy import + `get_format_d3d11`/wrap
    Blockers A/B + pool formula `codec + max(6,queue+held+1) − 1` + drift
    test) → A (`swapchain.rs` 1b + VIDEO_SUPPORT flag fix + BGRA verdict
    + `d3d11_window.rs` example) → D (`open_default_backend` + sync-proof
    `cpal_sync` tests). Merged-tree matrix: baseline 0 errors,
    all-targets 0, header ✓, msvc gpu-d3d/audio 0, headless 301/301 +
    audio+cpal 45/45. Cross-check limits recorded: ffmpeg-sys-next build
    script refuses cross-compilation (cfg(windows) decode arms need
    `verify.ps1`); example-without-feature on windows target fails
    against stubs by design (box command always passes the feature).
    Next: Track C (converter + `ffi/src/lib.rs` 1e wiring, sequenced).
23. D3D11 Track C merged + `playback.rs` present-tail follow-up landed on
    main (2026-10-11, coordinator): `VideoConverter` + `engine_create(D3D11)`
    (merged) then `render_d3d11va` arm (dual-cfg like `render_vaapi`) +
    `D3dDevice::Clone` + `DxgiSwapchain::present_frame` (backbuffer never
    stored) + `OutputFrame.d3d_frame`/`EngineFrame.subresource,dxgi_format`
    (opaque-type fields, no ABI break) + 4 additive externs
    (`engine_d3d11_attach_window`, `engine_d3d11_present_frame`,
    `engine_frame_subresource`, `engine_frame_dxgi_format`; header regen,
    no ABI change) + null-clean tests. Deliberate non-coupling: ffi `d3d11`
    does NOT imply the interop import row (ffmpeg sysroot would kill the
    Linux→Windows cross-check); box enables both features explicitly and a
    missing row fails loud, never silent. Audio NOT wired: no audio frame
    pump exists in playback (metadata only), so a backend object would be
    dead — audio feed needs a designed demux-audio pump first. Matrix:
    baseline/all-targets 0 errors, header ✓, msvc (gpu-d3d, ffi+d3d11,
    audio) 0, headless 303/303 + audio+cpal 45/45, warning parity.
    Next: Windows-box Pixel 0/1/2 runbook (see item 24 / Track C report).
24. Agent-ready system refresh (2026-10-11, coordinator, docs/infra only):
    root `AGENTS.md` rewritten Strict (170 lines, lint 0 violations);
    `CLAUDE.md` symlink replaced with `@AGENTS.md` import (Windows-safe);
    `docs/README.md` re-indexed (all docs + spec/ + writing conventions);
    new `docs/23-agent-ready-system.md` (layout, template, writing rules,
    lint, CI-over-file, maintenance); `scripts/ste-lint.py` vendored (MIT,
    selftest OK); CI `docs-lint` job gates the rewritten set at baseline
    0; crate deltas adopt on edit (43 hard violations logged, no flag
    day). `verify.sh` confirmed as the session-gate script (no duplicate
    written).
25. License audit merged (`agent/license-posture`, docs-only): nix
    ffmpeg-full 7.1.1 is GPLv3-effective (`--enable-gpl --enable-version3
    --enable-libsmbclient --enable-libx264 --enable-libx265`, buildconf
    re-verified at merge); dynamic linkage proven three ways (build
    script lines, zero `.a` archives, DT_NEEDED + `ldd` to the GPL store
    path). Rule in `docs/04`: distributed builds need LGPL-only FFmpeg
    over dynamic link; dev build is non-distributable; no relicense.
    Open: LGPL source pin, CI gate, `docs/03` label, embedder notice.
26. mpv library-vs-player map (`docs/25`, coordinator): every mpv dir
    ruled MIRROR (contract), PORT (oracle→Rust), REF (facts), or OUT
    (player side, never). Superpowered deltas restated (all-APIs export,
    dual-mode, typed ABI, reported fallbacks, multi-instance, headless).
    Side-door rule: no OUT item returns via example, helper, or
    "temporary" port without a `docs/04` entry first.
27. Docs consolidation (2026-10-11, coordinator): ABI blueprints 11+12+15
    merged to `docs/11-abi-blueprints.md`; ledger 17 merged into `docs/16`;
    D3D11 plans 19+21 merged into `docs/22` as history; license audit
    renamed `docs/24` → `docs/26` (collision fix); spec pack archived to
    `archive/spec-2026-10-11` (zero inbound refs); `docs/05` rewritten as
    a pointer (old edition called landed ABI work current). 32 active
    docs down to 21. All inbound refs retargeted and verified zero.
28. VM-doable wave 2026-10-12 (coordinator): soundness (panic contract
    over 65 externs + 6 more findings, C 10/10), Tier-1 Part 1 (readback
    arm) + Part 2 (fallback + probing, 3 reasoned deviations), license CI
    (LGPL pin + gate + notice), lint adoption (43 hard → 0), Mode-A gaps
    (requirements query D3D11/Vulkan + wrap entries + sync tie + color
    getters; D3D12/Metal query + crop/rotation deferred for no source).
    Matrix: 341/341 + C 10/10 + msvc ×3 zero. Env notes: two box resets
    this session, both recovered via `bootstrap.sh`; toolchain reinstalls
    wipe the msvc target component (re-add documented in
    `gpu-d3d/AGENTS.md`).
29. Tier-1 step 5 merged (`agent/tier1-d3d-staging`): D3D staging readback
    arm beside the native path (lock → borrow → GetDesc → gate → staging
    copy → blocking Map → row-copy → Unmap, surface never pooled) +
    fallthrough classifier (stages on share/format/other failures, never
    on type-mismatch/not-built) + Import mapping preserves
    `UnsupportedFormat`. Caveats kept: tests Windows-gated (module is
    target-gated; Linux suite unchanged), feature-enabled msvc check
    needs the box (ffmpeg sysroot), `render_frame` wiring is sequenced
    follow-up.
30. Dual-mode merged (`agent/dual-mode`): `docs/24-dual-mode-design.md`
    (mpv windowing oracle cites; Mode-A gaps: requirements query, device
    import beyond D3D11, sync contract, color contract) +
    `present/src/window.rs` (`BorrowedWindow` from any toolkit handle +
    3 headless tests) + example rewire (Win32→HWND match removed).
    Rule kept: library never creates windows or pumps loops.
31. Tier-1 completion wave (coordinator): D3D wiring (fallthrough +
    `upload_cpu_frame`, shared tail, no pool), VT lock arm (gate-before-
    lock + RAII unlock, C-only CoreVideo decls, shadow-harness proven),
    NVDEC copy arm (dlopen design, full feature compile without driver,
    per-plane descriptors), present `Surface::from_window` (Mode-B path
    complete). Findings kept honest: NVDEC handle never constructed in
    decode (CUDA-arm follow-up filed in TODO), VT link-time + Mac compile
    box-gated, D3D feature-msvc needs the box (ffmpeg sysroot). Matrix:
    367/367 + C 10/10 + msvc zero (stub/feature-max).
32. Audio pump merged (`agent/audio-pump`): decode-thread-driven `AudioPump`
    (bounded drain, EOF tail drain, seek reset + AvSync re-base per
    playloop rule), session wiring with video-only degrade, NullBackend
    behavior identical. S10 zero-deviation (no new threads). Thrown-away
    real-media proof: 87 AAC frames reached NullBackend with sane timing.
    Follow-up filed: `engine_audio_delay` extern for the ≤40 ms assertion.
    Audible proof stays box-gated.
33. Audio/subs wave (coordinator): pipewire + auhal honest stubs (wired,
    contract tests; auhal darwin cross-check exit 0, no SDK needed for
    check) + subtitle plumbing (trait/null/queue/blend, 11 tests).
    Dependency proposals filed (pipewire-rs, objc2-audio, libass) — new
    external crates need user approval before any Cargo.toml edit.
    Matrix 411/411. Push queued: server restarts wiped git auth twice;
    merges + wave-close commit locally, remote sync on token return.
34. Negotiation + WASAPI merged (coordinator): `get_format_cuda` /
    `get_format_videotoolbox` arms (mpv init_generic_hwaccel shape) +
    crop/rotation sourced from linked FFmpeg 7.1 (presence proven by
    bindings build) + 6 additive geometry getters (null-safe) +
    WASAPI shared (primary) + exclusive (plumbed, box-gated) backend
    with `wasapi` feature (workspace-windows reuse, default off).
    Matrix 418/418 + C 10/10 + msvc zero.
35. libass-real merged (coordinator, push queued): hand-declared minimal
    libass FFI (no new crate; crates.io libass-sys stale 2020) +
    `AssSubtitleRenderer` (mpv draw_ass_rgba math, one documented
    premultiply deviation) + 17 headless + 3 box-gated raster tests.
    Feature link needs system libass (absent here). Matrix 436/436.
36. Native audio real merged (coordinator, push queued): PipeWire real
    backend (`pipewire` 0.10, SPA format map, thread-loop worker,
    latency handshake) + AUHAL real backend (pull callback drain,
    delay math, darwin cross-check 0 with 4 bugs fixed pre-merge) +
    selection wiring with bounded probes. pipewire-output needs system
    libpipewire (absent here). Matrix 451/451 + darwin/msvc zero.
37. Three-way merge wave (external agents, coordinator-merged): Anvil
    (audio follow-ups + subtitle decode + CI tails), Vulcan (Vulkan
    upload + NVDEC/NT imports), Facade (`engine_audio_delay` + shared
    pump delay). Matrix 485/485 + C 10/10. Post-merge run.sh link
    failure was environmental (degraded post-reset lib dirs), fixed by
    hardening `setup-cargo-config.sh` (out-fallback queries + runtime
    lib dirs) — code was never at fault.
38. Vulkan follow-up merged (`agent/vulkan-followup`, coordinator-merged):
    `VulkanDevice::wrap_external` (embedder-owned instance/physical/
    device adopt, D3D AddRef-rule analogue with disclosed no-teardown
    Drop, `owned` flag; FFI wiring left to the Mode-A owner) + win32
    ext-function loader/accessor (cfg-windows, Linux codegen untouched)
    + `InvalidExternalHandle` error variant. gpu-vulkan 10/10 stub +
    12/12 vulkan-feature tests; msvc cross-checks green. P010 Vulkan
    format settled as G10X6 (tree-consistent with the VAAPI Tier-0
    `drm_fourcc_to_vk_format` mapping; the G16 view alternative stays a
    box-probe note, not a second path). Box-gated: live-handle wrap,
    win32 loader on hardware, NT msvc compile (ffmpeg sysroot gate).
39. Four-way wave merged (coordinator, smallest-first, mid-session box
    reset recovered via full re-provision): `agent/lavapipe-ci` (1-line
    `ci-matrix` cover for the landed lavapipe job's `libplacebo` inputs)
    → `agent/pixel-prep` (docs/18 oracle-first commands + 1080p regen +
    R11 no-CMake fix, docs/22 VIDEO_SUPPORT-landed marks, ASCII scripts;
    stale 470/472 counts in docs/20:325 + docs/13:109 + ffi AGENTS.md:12
    flagged, truth is 474 Unix / 472 Windows) → `agent/boxproof-scaff`
    (tests-only A1/T0/T1/T2/V9/HDR gated scaffolding, 8 files, no src)
    → `agent/tier1-tails` (NVDEC `render_nvdec` arm in `ffi/src/playback.rs`
    + `linux-nvdec-vulkan` ffi feature, additive-only, zero ABI change;
    warning-discipline test pins §10.5). Matrix on the merged tree:
    stub/baseline/nvdec-combo/all-targets 0 errors, header ✓, headless
    505/505, full-feature lib 117/117 (known
    `stream_load_dispatch_reaches_the_handler` stall skipped per filed
    flake), C 10/10. Only `main` remains. Left: VAAPI/D3D/VT `render_frame`
    wiring tails + lavapipe loop (step 8 remainder) + box runs.
40. Second wave merged (coordinator, smallest-first): `agent/metal3-prep`
    (Metal backend-side Mode-A stubs + Phase-3 plan in `gpu-metal/src`
    only; darwin check green no-SDK; follow-ups: `objc2-quartz-core` dep
    needs user approval, VT texture-cache-vs-IOSurface reconcile on Mac
    box) → `agent/d3d12-wrap` (real `D3d12Device` wrap + `CpuFrame`
    committed-resource upload v1 in `gpu-d3d/src` only; msvc
    d3d11+d3d12+tests 0 errors; D3D12 pixels need newer-than-HD2500 iron;
    stale `create_d3d12`-NotBuilt text at ffi `lib.rs:4234` flagged for
    the FFI wiring wave) → `agent/softbuf-spike` (docs/29 proposal) →
    `agent/softbuf-impl` (`softbuffer =0.4.8` behind `cpu-present`,
    `present/`-only converter + `CpuPresenter`, 20+24 tests; dispatch
    hook deferred, dep approved by user) → `agent/tier1-wiring`
    (`render_videotoolbox` macOS arm + VAAPI gate test, +190/-0
    `playback.rs`-only; VAAPI/D3D tails verified already-landed
    `73938ff`/`dc812d2`, untouched). Key correction this wave: brief
    was stale on two of three tails. Merged-tree matrix: stub/baseline/
    nvdec-combo/all-targets 0 errors, header ✓, headless 522/522, C
    10/10 (474 Unix, matching corrected counts). Only `main` remains.
41. HW-decode research wave merged (coordinator, docs-only, smallest-first):
    `docs/30-hw-decode-linux.md` (FFmpeg framework core + VAAPI/VDPAU/
    CUDA/PRIME/vk-video rulings; link-architecture verdict: everything
    surveyed links into libmpv) → `docs/30-hw-decode-apple.md`
    (VideoToolbox map + explicit IOSurface verdict: mpv ships the
    texture-cache variant `hwdec_vt_pl.m`, IOSurface-direct is legacy-GL
    only — our row must be rewritten on the Mac box; stale text flagged
    in `docs/09:46`, `gpu-metal/AGENTS.md`, `lib.rs:12`) →
    `docs/30-hw-decode-windows.md` (D3D11VA live map + binding-gap
    confirmation, DXVA2/D3D12 deliberate absences, CUDA-Windows hole
    with a `docs/04` gate entry below). Wave-close drift fixes: NVDEC
    header cite → `hwdec_cuda_vk.c`, `decode/AGENTS.md` `get_format`
    line (4 arms), `interop/AGENTS.md` row-status line, index rows for
    29 + 30x3. No code touched; baselines untouched (docs-only).
42. Mobile design merged (`agent/mobile-design`, docs-only): Android-first
    Phase 7 proposal (`docs/31`) — FFmpeg `mediacodec` hwcontext for
    decode (7.1 symbols read), Vulkan via `ANativeWindow` for present
    (`ash`/`rwh` already ship the shapes; Tier-1 readback is the honest
    first target — Tier-0 `AHardwareBuffer` import has no mpv oracle),
    C ABI `.so` only with no Java/Kotlin surface. Decision requests
    D1–D5 pending (adoption, NDK toolchain, device box, `ndk`/`jni`
    deps, phase number) — silence blocks, nothing starts unapproved.
43. Backend-completion wave merged (coordinator, smallest-first):
    `agent/metal-full` (VT upload helper + Tier-0 texture-cache rewrite,
    darwin-checked; hooks deferred) → `agent/vulkan-full` (wrap gates,
    NVDEC layout validation, NT audit with silent-slice G1 recorded;
    `docs/09` NT/NVDEC rows corrected) → `agent/d3d12-full` (EngineCtx
    `d3d12_device` + wrap routing + Tier-1 upload arm + swapchain tail
    replacing `E_NOTIMPL`; pre-existing `expect_err` E0277 fixed in
    passing; macOS twin left for macOS CI). Merge incident: stale
    worktree metadata left the checkout on the rebased branch — caught
    by `worktree list` before merging, `main` ref verified intact via
    `show-ref`, checked out, merged normally. Zero mpv-oracle gaps
    taken on trust (D3D12 has no mpv oracle — marked box-gated in code).
    Merged-tree matrix: stub/baseline/nvdec-combo/all-targets/msvc-ffi
    0 errors, header ✓, headless 534/534, C 10/10. Only `main` remains.
48. Pool fix proven on iron (Windows box, Intel HD 2500): synthetic 720p
    H.264 300/300 + 6 real-world files (one with AAC) all play through on
    D3D11VA with the gap pinned at 2 and `recycle_backlog` 0–1 — bounded
    retention as modeled, pool 33 never pressured. One garbage input
    (misnamed non-video) correctly rejected fail-clean with tier-trial
    diagnostics. Formal P2 sign-off still wants the PNG + debug-layer log
    per `docs/18` §9.
46. Cite leftovers applied (coordinator): video-audit D3 (`player/video.c`
    prefix ×4) + staged lib.rs/docs/08/docs/09 refreshes from the cites
    wave (cmd_stop `:6644`, time-pos `:573-586`, property table
    `:4653–4888`, command table `:7566`, seek-reset `:420-422`, playlist
    `:4723–4734`/`:4935–4936`; header regen doc-only). One bare
    `video.c:107-110` (`reset_video_state`, playback.rs:1913) left
    unverified — not inferred. docs/04:556/563 history prose left per
    append-only convention.
47. D3D11VA pool-exhaustion debug (coordinator, Windows P2 failure
    `Static surface pool size exceeded`, pool 27): retention audit proved
    the formula undercounted — it budgeted channel(8)+embedder(2) but the
    pipeline also pins render-held-across-pace(1) + output queue(3), so
    worst-case demand exceeded the pool by 4 while legitimately in
    flight (mpv's VO holds only 2+3; ours retains more by design).
    Fixed: formula counts every pinning stage (pool 27→31 for the same
    codec baseline; mpv-identical shape), send-EAGAIN packet loss fixed
    with pending-packet retry (dropped input = decoder gaps), EAGAIN
    made per-OS (macOS is 35, was hardcoded -11), pipeline telemetry
    added (pushed/recycled/channel/output depths per 120 frames).
    mpv `vd_lavc.c:953-1004` re-read: identical formula shape, so ours
    was a retention bug, not a sizing-model bug. Threading ruled out
    (thread_count=1 both sides for HW). If exhaustion recurs, the
    telemetry gap (pushed-minus-recycled growth vs steady pressure)
    distinguishes leak from sizing. Decode racing-ahead + paced output
    is why failure lands seconds in, not at fill time.
45. Audio-misc audit merged + findings applied (coordinator): `docs/34`
    landed; P2/P3 doc fixes applied after re-verification at the pin
    (`aocontrol` members, WASAPI `share_mode` shape, audio/decode home,
    audio/filter explicit OUT, OSD math-without-chrome boundary). P1
    (~30 downmix-coefficient rows, ledger D13) queued as a downmix-slice
    code task — spec-vs-port divergence stands until then. Player-core
    + video audits still out.
44. Mobile + hooks wave merged (coordinator, smallest-first):
    approvals (`docs/04`: Android D1–D5 all, `objc2-quartz-core`,
    VDPAU Tier-1-style) → `agent/android-decode1` (MediaCodec kind,
    handle, `get_format` arm, probing in `decode/src` only; NDK-backed
    code waits for the toolchain wave) → `agent/vdpau-arm`
    (readback-first, zero GL/X11/EGL code or deps; `GetBitsYCbCr`
    stopped correctly) → `agent/hooks-wire` (Tier-3 dispatch behind
    `cpu-present` + VT-upload tail, +550/-17 `playback.rs`-only; no new
    externs). Server restart mid-close: merge commit survived, env
    re-provisioned, matrix re-run from scratch. Merged-tree proof: stub/
    baseline 0 errors, header ✓, headless 547/547, C 10/10. Only `main`
    remains. Next: NDK toolchain wave (D2), VDPAU Nouveau proof, Tier-3
    live-present + VT cache wiring on boxes.
50. Audio-null + aspect waves merged (coordinator, smallest-first):
    `agent/audio-null` (root cause proven: winit's `OleInitialize` makes
    the event-loop thread STA, our MTA `CoInitializeEx` fails with
    `RPC_ECHANGED_MODE` → empty list → null; fix: COM-guest mode + worker
    apartment-balance fix; mpv never hits it — owns its threads) →
    `agent/aspect-sar` (verdict: code gap, SAR read nowhere; SAR plumbed
    demux→frame→output with frame→container fallback per mpv
    `f_decoder_wrapper`, DAR rect computed at converter rebuild, no new
    externs; VP9 leaves frame SAR 0:0, handled). Merged-tree matrix: stub/
    all-targets/msvc-d3d11+d3d12 0 errors, header ✓, headless 568/568,
    decode incl. sar_coverage 2/2, C 10/10. Only `main` remains. Next:
    audible A1 + 40 ms assert, webm SAR-vs-window verdict + PNG compare.
49. Audit wave merged (coordinator, smallest-first): `docs/32` (player-core:
    all rulings confirmed, 22 drifted cites + 1 dead symbol, 0 mismatches)
    → `docs/33` (video: 1 serious fabricated `utils.c` cite killed + 6
    minors + 2 stale wordings, all applied after pin-verification) →
    `docs/34` (audio-misc: P2/P3 doc fixes applied; P1 downmix rows queued
    as code task) → `docs/36` + `docs/37` (retention censuses: mpv holds 6,
    ours 14, delta priced into pool 33). Cite-fix wave applied F1–F6 +
    staged leftovers (header regen doc-only). Process lessons: future
    briefs must force tree-grep before coding (stale-brief repeat), every
    new mpv cite needs a grep line at review (third fabricated-cite
    class), subagents get explicit worktree+branch names (shared-checkout
    tangle this wave — repaired mid-flight, no loss). `docs/README.md`
    index was found clobbered to 2 lines; rebuilt complete with all rows.
    Only `main` remains.
51. WASAPI guest-mode proven on iron (Windows box): winit-owned STA thread
    detected (`continuing as guest`), 1 endpoint + default visible,
    `backend="wasapi"` wired, single negotiation
    (`requested=2ch/FloatPlanar @ 44100Hz adopted=2ch/Float @ 48000Hz`, no
    re-init storm) on a real AAC file. Audible proof + 40 ms assert still
    need ears (W-2/W-3).
52. WASAPI port + flat-meter triage merged (coordinator): `wasapi` crate
    0.26.0 re-base (map in module header; trait, tiers, guest mode,
    diagnostics, apartment balance all preserved; regression tests
    unadapted) + worker-state telemetry (Start ack, feed/heartbeat
    counters, send liveness, silent-path logs) for the flat-meter case
    (live session, silent sink, no worker logs). Merged-tree matrix:
    stub/baseline/msvc-audio+ffi 0 errors, header ✓, headless 574/574,
    audio 110/110. Only `main` remains. Next: audible A1 read through
    the telemetry lines (Start ack → first feed → heartbeat).
53. Skills auto-provisioning + full re-provision (coordinator): box was
    fully wiped (no toolchain, profile, cargo config, or mpv) and rebuilt
    via `bootstrap.sh` green; `../ffmpeg` cloned depth-1 as decode
    reference. New `scripts/setup-skills.sh` (git-only, no npm) provisions
    project `.opencode/skills/` (27 rust skills) + global
    `~/.config/opencode/skills` (719 loadable: 7 packs + STE100 + pstack)
    + default `opencode.json`; wired into `bootstrap.sh` + `verify.sh`
    gate, gitignored, ste-lint 0 hard. pstack installs file-copy style
    (no node build for its `index.js` plugin tools): 49 skills + the 2
    `agents/` subagents; plain `reflect`/`tdd` IDs belong to poteto-mode
    routing (incumbents kept as `reza-*`). Upstream repos ship ~450
    dangling `SKILL.md` symlinks — script prunes unloadable dirs every
    run. Full matrix on the merged tree: stub/baseline/all-targets 0
    errors, header ✓, headless 0 failed, format_coverage 3/3, C 10/10
    ALL GREEN. Uncommitted: `setup-skills.sh`, `opencode.json`,
    AGENTS.md/scripts docs, `.gitignore`.
