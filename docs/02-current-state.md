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
| libmpv parity S1–S4, 0.8-candidate (`engine_client_name/id`, `engine_event_name`; `engine_del_property`; `engine_command_argv`; `engine_get_time_us/ns`) | DONE (additive, headless-verified; `ENGINE_API_VERSION` stays 0.7 — minor bump at the 0.8 cut) | `core/src/event.rs` (`event_name` table), `core/src/clock.rs` (`monotonic_us/ns` epoch), `ffi/src/lib.rs` (8 externs, no new threads), `ffi/tests/c/smoke.c` + `props.c` extensions |
| libmpv parity S6–S8, 0.8-candidate (NODE FFI + wakeup/mask + lifecycle/OSD) | DONE (additive, headless-verified; `ENGINE_API_VERSION` stays 0.7 — minor bump at the 0.8 cut) | S6: `ENGINE_NODE_*` repr(C) mirror (mpv discriminant values) + `engine_free_node_contents` + `engine_event_to_node` (all 14 events, lossless via additive `file_loaded`/`message` union members) + `engine_command_node` (ARRAY⇒argv, MAP `_name`-only per `:948` caveat) / `engine_command_ret` (empty-MAP result); inbound copy-then-use + depth-64 gate; Q7 uniform rule, no exception. S7: wake side channel (not an event) + push-time mask (default all-ON) + callback (mpv restrictions verbatim) + Unix pipe (Q6: pipe, not eventfd); 4 externs; `eof.c` extension. S8: `START_FILE`/`PLAYBACK_RESTART`/`VIDEO_RECONFIG`/`AUDIO_RECONFIG`(defined, backend-gated no-op)/`SEEK_START` (`ENGINE_EVENT_*` 9–13) + `engine_get_property_osd_string` (Q2: `H:MM:SS`, `%.0f` volume, trimmed `%.4f` speed); Q5 left as EOF-means-EOF; `playlist.c` extension (order + 64→80 reconfig + OSD + seek chain). `node.c` NEW 38/38, `playlist.c` 45/45 |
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
| Interop matrix | 1/5 rows real code: VAAPI→Vulkan compiles; NVDEC, D3D11VA×2, VideoToolbox are skeletons (Phases 3–5) |
| Zero-copy decode→GPU and GPU→UI handoff | DESIGNED/COMPILE; runtime-unverified |
| Frame-pool reuse | NOT STARTED (hardware-gated — needs runnable libplacebo, Step 2C) |
| On-screen playback / present loop | Impossible in this VM |
| Platform audio backends (PipeWire/WASAPI/AUHAL) | Not coded (Phase 5, hardware-gated) |
| Subtitle rendering | DESIGNED (`10-subtitle-design.md`, libass via FFI); not implemented (Phase 5) |
| Write-side property API, command dispatch | DONE (ABI 0.5) |
| Typed property values, string properties | DONE (ABI 0.6) |
| macOS/Metal + Windows/D3D | Skeletons (Phases 3–4) |
| Tier-1 fallback (HW→readback→upload arm per interop row) | DESIGNED (`docs/14-tier1-fallback-design.md`); no code yet |
| Tier-2 path (SW decode→upload) | PARTIAL (`HwFrame::Software` + `render_software` exist, never executed) |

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
- **Load-flake (pre-existing, 2026-10):** `ffi::playback::session_coalesces_rapid_seeks`
  has a 5 s wall-clock deadline and FAILS under full-workspace parallel test
  load (verified identical failure on `main` without 0.7 code — not a 0.7
  regression). Passes in isolation and in per-crate runs (35/35). Mitigation:
  run `cargo test -p engine-ffi` separately, or raise/quench the deadline;
  recorded for a hardening pass, not fixed in 0.7.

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
    `command.c:4722–4728`/`3655–3660`/`4929–4931`), `engine_playlist_*` ×5,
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
