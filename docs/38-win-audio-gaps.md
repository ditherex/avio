# Windows audio gaps — research survey (RESEARCH-ONLY, no code)

> Scope: Windows audible-audio path. Video plays on D3D11VA; audio runs
> through `NullBackend` on this box (AAC decodes, pump wired, no audible
> sink). `WasapiBackend` exists (shared primary + exclusive plumbed,
> `wasapi` feature default-off). `engine_audio_delay` exists. The ≤40 ms
> A/V-sync assertion is unproven on any audible backend.
>
> Surveyed at main `e5d0d72`, mpv ref `c3ac7f3` (clean, `master`).
> Oracle shapes: `audio/out/ao_wasapi.c` (share/exclusive feed branches,
> `get_device_delay`, `opt_exclusive`), `ao_wasapi_utils.c` (format search),
> `ao_wasapi_changenotify.c` (hotplug).
> Engine sources: `audio/src/wasapi.rs`, `audio/src/cpal_backend.rs`,
> `audio/src/pump.rs`, `audio/src/lib.rs`, `ffi/src/lib.rs`
> (`open_audio_pump`, `engine_audio_delay`), `ffi/src/playback.rs`
> (`service_audio`), `docs/08-audio-design.md`, `docs/18-live-environment-tests.md`
> §7 A1 + §12 V6/V10, `audio/tests/cpal_probe.rs`, `audio/tests/cpal_sync.rs`,
> `audio/tests/av_sync_roundtrip.rs`, `scripts/windows/verify.ps1`.

## 1. Per-item table

Status key: **complete** = code + headless tests landed, only box proof
missing · **stub** = compiles, graceful-unavailable path only on this box ·
**missing** = no code behind the name.

| # | Item | Status | Evidence / trace | Exact box test (command + fixture + PASS + artifact) |
|---|---|---|---|---|
| 1 | WASAPI shared-mode audible path wired to the pump | **Stub (backend complete, wiring missing)** — `WasapiBackend` shared-mode bring-up, feed worker, and delay accounting are code-complete behind `cfg(windows)` (`audio/src/wasapi.rs:659-1485`); every pure-logic layer (negotiation, `plan_feed`, delay, staging) is unit-tested headless. But **nothing selects it**: `ffi/Cargo.toml:80` depends on `engine-audio` with **no features**, so `open_default_backend()` (`audio/src/lib.rs:350-390`) compiles with every native arm `cfg`'d out and always returns `NullBackend` in any ffi build. No `wasapi` feature enablement, no Windows selection plumbing, no opt-in flag exists anywhere in `ffi/`. | Who calls what **today**: `EngineCtx::load_path` → `open_audio_pump` (`ffi/src/lib.rs:2207`) → `AudioDecoder::open` + `open_default_backend()` (= `NullBackend`, always, in ffi builds) → `AudioPump::new` → `session.attach_audio` (`ffi/src/playback.rs:2151`) → decode thread `service_audio` (`ffi/src/playback.rs:1512`: `sync_playing` → bounded `feed` drain → `poll_delay`) → `engine_audio_delay` reads the shared `delay_handle` cell (`ffi/src/lib.rs:3045`). The full call chain works — it just always terminates at `"null"`. First audio frame negotiates via `AudioPump::feed` → `backend.init` (`audio/src/pump.rs:143`). | `cargo run -p engine-ffi --example d3d11_player --features d3d11,wasapi -- "%TEMP%\av_sync.mp4"` (fixture: regen below). PASS: log line `audio pump wired backend=wasapi` (emitted by `open_audio_pump`, `ffi/src/lib.rs:2223`); `engine_audio_delay > 0` while playing; audible sine. Artifact: transcript + audio capture/PTS log. **Fails today** at the feature flag (no such wiring). Depends on gap W-1. |
| 2a | `engine_audio_delay` > 0 while playing | **Complete (null) / unproven (audible)** — extern landed (`ffi/src/lib.rs:3045`): shared `delay_us` cell refreshed on every `AudioPump::poll_delay`; `-1.0` when no audio, `0.0` fresh at load. Unit-pinned against `NullBackend` (`ffi/src/lib.rs:10646`). On an audible backend the delay is `staged + committed − played` (WASAPI, `wasapi.rs:1722`) or `queued + device quantum` (cpal estimate, `cpal_backend.rs:755`). Audible `delay > 0` shapes exist box-gated in-tree (`cpal_probe.rs:86 a1_audible_delay_shape_gated_on_box_env`, `av_sync_roundtrip.rs:253 audible_backend_reports_positive_delay_while_playing`) — both SKIP-clean here. | Same chain as item 1 + poll `engine_audio_delay` after `engine_play`. Today on any box without feature wiring it reports the null-sink delay (real math, silent sink). | C-harness extension or box command: load fixture, play, poll `engine_audio_delay` at 1 s intervals × 5. Fixture `%TEMP%\av_sync.mp4` (regen §2). PASS: all five samples `> 0.0` and `< 2.0` s (plausible buffering, not a stuck counter); reset/seek returns it toward 0. Artifact: delay time-series in transcript. Depends on W-1; assertion shape already in tree. |
| 2b | ≤40 ms A/V assertion on an audible backend | **Missing (assertion) / complete (math)** — `SYNC_TOLERANCE_US` (40 ms, mpv `--audio-sync` window) + `AvSync::correct_clock` are unit-proven against `NullBackend` and `OutputPipeline` (`cpal_sync.rs:78-188`, three tests, all headless-green). No test anywhere feeds a **live device delay** back into `AvSync` and asserts `desync ≤ 40 ms`; `docs/18` §12 V6 marks exactly this EXPECT-REVALIDATION. `WasapiBackend` delay includes staged-frames + QPC-corrected clock terms mpv adds in `thread_feed`; the QPC staleness correction is explicitly unmodeled (`wasapi.rs:376-378`) — box-tunable. | Trace: `service_audio → poll_delay → backend.get_state().delay_seconds → AvSync::set_sink_delay + correct_clock` (`pump.rs:236`). | **The single test that proves audible A/V sync** (see §3): play `%TEMP%\av_sync.mp4` with audio-master clock, sample `playing_audio_pts` vs video PTS each second, assert `|desync| ≤ 40 ms` on ≥ 90% of samples + transducer-level capture. Artifact: PTS log + capture. Depends on W-1, W-2. |
| 3 | cpal-interim path on the box | **Complete (code) / box-unrun** — `CpalBackend` + rubato resampling + `OutputPipeline` landed and headless-tested; `verify.ps1:197-207` only runs `cargo check -p engine-audio --features cpal-output` (links, never enumerates/plays) and its own NOTE still says native WASAPI is "unwritten Phase-5 work" (stale: `wasapi.rs` has since landed — doc debt, not code debt). Headers question: cpal needs no system audio headers on Windows (WASAPI host is built into cpal); the ALSA-headers gate in `docs/18` §1 Audio-build is Linux-only. Default-off enablement: `--features cpal-output` on the box command line; nothing enables it by default (by design, `audio/AGENTS.md`). | `open_default_backend` arm 4 selects `CpalBackend` when `probe_output_devices()` is non-empty. In ffi builds the arm is compiled out (see item 1) — so even on a Windows box with speakers, an ffi consumer gets silence today. | `AVIO_BOX_AUDIBLE=1 cargo test -p engine-audio --features cpal-output --test cpal_probe` + regen fixture playback via `d3d11_player` with cpal enabled (needs the same ffi feature wiring as W-1, or a direct harness). PASS per `docs/18` §7 A1: audible sync play, delay plausible, exactly one default flagged. Artifact: transcript + capture. |
| 4 | Exclusive-mode opt-in run | **Complete (code) / box-unrun / unwired** — `WasapiShareMode::Exclusive` negotiation (4-tier search mirroring `find_formats_exclusive`), whole-buffer feed + catch-up planner, period-based `Initialize` + align-hack retry all landed (`wasapi.rs:167-369, 817-1007`); headless unit tests pin every tier. No selection surface exposes it: `wasapi_backend()` constructs shared mode only (`wasapi.rs:1651`); `open_default_backend` never picks exclusive; no property/option/opt-in flag exists. Audible proof box-gated by module docs. | Constructor: `WasapiBackend::with_mode(WasapiShareMode::Exclusive)` — reachable only from Rust tests today. | Box test (after W-1 + an opt-in surface, W-3): same player command + exclusive flag, fixture `%TEMP%\av_sync.mp4`. PASS: `adopted` format logged at init; audible play with no underrun storm (feed-worker `tracing::debug underrun` lines absent); `GetBufferSize` period sane. Artifact: transcript + init-format line. Lower priority than shared (opt-in path by design). |
| 5 | Device hotplug event on add/remove | **Missing** — `list_devs` re-enumerates on demand (WASAPI: `list_render_endpoints`, friendly names deferred, endpoint ids as names); there is **no** `ao_wasapi_changenotify.c` analog, **no** `ENGINE_EVENT_AUDIO_DEVICE_CHANGED` constant, and `ENGINE_EVENT_AUDIO_RECONFIG` exists but is documented as "stays a documented no-op until the audio backend ships" (`ffi/src/lib.rs:2630`). `docs/18` §7 A1 lists "hotplug event observed" as PASS — unobservable today by construction. | `AudioBackend::list_devs` is the only source; nothing polls it, nothing emits. | Box test (after W-5): play fixture, disable/enable the playback device mid-play (Sound panel), assert an `AUDIO_DEVICE_CHANGED`-class event arrives via `engine_wait_event` and playback recovers or fails honestly (no hang, no panic). PASS: event observed + documented recovery. Artifact: event log + transcript. Requires new ABI event constant (widening — ask-before-acting scope). |
| 6 | AAC overshoot/padding behavior end-to-end | **Complete (decode) / unproven (audible timing)** — AAC decodes on this box through `AudioDecoder` (first-audio-stream select, `decode/src/audio.rs:194`); pump stages by PTS and drains front-first; short-data tails pad silence, overlong truncates (`cpal_backend.rs:64`, `wasapi.rs:393`); mid-stream format change re-inits. What is **not** handled anywhere: AAC encoder-delay/priming compensation (no priming-sample trim in `audio.rs`, `pump.rs`, or staging) — first-frame PTS is trusted as-is, so a constant ~2112-sample (~44 ms @ 48 kHz) offset vs video is plausible and would alone bust the 40 ms budget. No gapless/trim bookkeeping exists. | Trace: demux → `AudioDecoder` → `pump.feed` (PTS stage) → backend staging (no trim). | Box test: `%TEMP%\av_sync.mp4` with a known A/V impulse (e.g. 1 kHz blip aligned to a white flash frame); capture both, measure first-audible vs first-visible delta. PASS: `|offset| ≤ 40 ms` after any trim fix; before the fix, record the raw offset as the sizing number for W-4. Artifact: capture + offset measurement. |
| 7 | Multi-stream / audio-only behavior | **Partially stub** — `AudioDecoder::open` picks the **first** audio stream only (mpv best-stream heuristic not ported); second audio streams, dispositions, and language selection are ignored (track-selection SKIP probes cover counts only). Audio-only file (0 video streams): `load_path` wires the pump whenever `audio_streams > 0` and `PlaybackSession` is video-tolerant in construction, but the decode loop, EOF reporting, and clock master are video-first (`MediaClock` follows video; audio-master correction only re-anchors when audio is master) — an audio-only session's play/EOF/clock behavior is untested at every level (no test loads a 0-video file). | `ffi/src/lib.rs:2599 if audio_streams > 0` (pump attach); `decode/src/audio.rs:194 find first !is_video`. | Box tests: (a) dual-audio fixture (`-map 0:v -map 0:a -map 0:a` regen), play, record which stream sounds + what `audio-codec` reports; (b) audio-only fixture (sine → AAC `.m4a`), load+play, assert audible output, sane `engine_position` advance, and clean EOF. PASS today is undefined — first record behavior, then specify (W-6). Artifact: transcripts. |
| 8 | What `verify.ps1` covers vs misses | **Covers**: stub check, pure-Rust tests, decode-ffmpeg execute-vs-skip acceptance (the anti-false-green SKIP counter), cpal **link-only** check, header drift. **Misses for audio**: everything audible — no device enumeration assert (R7 `cpal_probe` not run), no `cpal_sync`/`av_sync_roundtrip` audible halves, no `wasapi` feature check at all (`wasapi` never appears in `verify.ps1`; its NOTE predates `wasapi.rs`), no `engine_audio_delay` poll, no fixture-based A/V play, no hotplug probe. A green `verify.ps1` proves audio compiles, never that it sounds. | `verify.ps1:197-207` (cpal note + check); §5 header check. | N/A (meta-item). Fix: W-7 adds box-only audio section without breaking the headless baseline. |

## 2. Shared box fixture + commands

Fixture regen (on the box, `%TEMP%`, never committed — same family as
`run.sh trackAV.mp4` and the `cpal_probe.rs:64` recipe):

```powershell
ffmpeg -hide_banner -loglevel error -y `
  -f lavfi -i "testsrc2=size=320x240:rate=30:duration=10" `
  -f lavfi -i "sine=frequency=440:sample_rate=48000:duration=10" `
  -c:v libx264 -pix_fmt yuv420p -c:a aac -shortest `
  "$env:TEMP\av_sync.mp4"
ffmpeg -hide_banner -loglevel error -y `
  -f lavfi -i "sine=frequency=440:sample_rate=48000:duration=5" `
  -c:a aac "$env:TEMP\audio_only.m4a"
```

Box preconditions (`docs/18` §1 Windows baseline): Intel GPU in Device
Manager, `dxdiag` sound tab clean, one enabled playback device, OS/WDDM on
record; oracle transcripts first (`mpv --hwdec=d3d11va` + `ffmpeg -hwaccel
d3d11va` on the fixture).

## 3. The single test that proves audible A/V sync

Play `%TEMP%\av_sync.mp4` on the Windows baseline box through the wired
shared-mode WASAPI backend with the A/V-sync path active; while playing,
each second record `(video_pts, playing_audio_pts = written − delay)` and
the loopback-captured sine phase; assert `|video_pts − audio_pts| ≤ 40 ms`
(`SYNC_TOLERANCE_US`) on ≥ 90% of samples AND `engine_audio_delay > 0` on
every sample. PASS = audible sync play within tolerance with transducer
evidence (capture or PTS-vs-wallclock log), never "no error returned"
(`docs/18` §7 proof rule). This one test closes items 1, 2a, 2b together;
it is currently blocked on W-1 (wiring).

## 4. Ordered work list with dependencies

| ID | Work | Closes | Depends on | Notes |
|---|---|---|---|---|
| W-1 | Wire `wasapi` feature into ffi builds on Windows + select shared-mode WASAPI in `open_default_backend` (or a coordinator flag); log `backend=` at pump wire-up (already emitted). | Item 1 (audible path) | None (first) | Narrowest slice: feature enablement only, no API change. Unblocks every audible test. |
| W-2 | Box-run A1 shared-mode: audible play + `delay > 0` + delay time-series artifact (§3 minus the tolerance assert). | Items 2a, 3 | W-1 | Run the in-tree gated shapes (`a1_audible_delay_shape_gated_on_box_env`, `audible_backend_reports_positive_delay_while_playing`) on the box first — they already assert the delay half. |
| W-3 | Assert ≤40 ms A/V on the live shared-mode delay (§3 full test). Tune/record the QPC staleness term mpv applies on top of `device_delay_seconds`. | Item 2b | W-2 | V6 EXPECT-REVALIDATION closes here. |
| W-4 | Measure AAC priming offset end-to-end (item 6 box test); implement trim if it busts tolerance. | Item 6 | W-2 (needs audible timing) | Sizing number first, code second. Affects the 40 ms budget directly (~44 ms suspect). |
| W-5 | Hotplug: port `ao_wasapi_changenotify.c` analog (poll `list_devs` or MMNotificationClient) + new `ENGINE_EVENT_AUDIO_DEVICE_CHANGED` + recovery policy. | Item 5 | W-1 | ABI widening — per repo rules, ask + `docs/04-decisions.md` entry before implementing; header regen via `cargo xtask gen-header`. |
| W-6 | Specify then implement multi-stream pick (best-stream heuristic) + audio-only session behavior (clock master, EOF). | Item 7 | W-1 | Behavior-recording box tests first; spec before code. |
| W-7 | Extend `verify.ps1` with a box-only audio section (R7 probe, gated audible halves, delay poll); fix the stale "WASAPI unwritten" NOTE. | Item 8 | W-1, W-2 | Must keep headless baseline green: gate on device presence, SKIP-clean otherwise. |
| W-8 | Exclusive-mode opt-in surface + box run (item 4). | Item 4 | W-3 | Last: opt-in path by design; shared is the primary. |

Smallest-first merge order: W-1 → W-2 → W-4 (measurement only) → W-3 →
W-7 → W-6 → W-5 → W-8. W-4's measurement can run in parallel with W-3
(same fixture, same session); W-5 and W-6 are independent of each other
once W-1 lands (non-overlapping files: event/ABI vs decoder/pump).
