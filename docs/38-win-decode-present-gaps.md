# docs/38 — Windows decode/present gaps: code status + box proof per item

Research-only. No code edited. Pins: avio `main @ e5d0d72`, mpv ref
`/home/runner/workspace/mpv @ c3ac7f3`.

Box context (all verified in-tree, none re-derived here): P0 proven on
Intel HD 2500 (i5-3470 / FL 11.0 / driver 10.18.10.4252, `docs/20` §5.4);
Tier-0 D3D11VA decode+present plays full files; pool fix proven
(`docs/02-current-state.md` items 45–48). Mid-file decode death fixed
via frames-context; resize re-attach hardened but soak-limited.

Status vocabulary: **CODE-COMPLETE** = real code landed, compiles
(incl. msvc cross-checks where applicable), headless-tested where
possible, box proof pending. **PARTIAL** = some sub-paths landed, a
named piece missing. **STUB** = signature/`NotBuilt` only.
**MISSING** = no code, or a manual procedure with no binary.

Fixtures below are the `docs/18` §4 regen family (`%TEMP%`, never
committed): `pixel1.mp4` (MPEG-4 `testsrc2` 320x240, SW decode),
`pixel2.mp4` (H.264 `testsrc2` 1280x720, D3D11VA), `pixel2_1080.mp4`
(H.264 1920x1080, codes at 1088 rows + crop). Runner for P1/P2 is
`ffi/examples/d3d11_player/` (public C ABI driver); P0 uses
`d3d11_window.rs`. Proof protocol everywhere is `docs/18` §9:
transcript + PNG artifact + envelope line (OS build, driver, WDDM),
or it didn't happen.

---

## Per-item table

| # | Item | Status | Box test (command + fixture + PASS + artifact) |
|---|---|---|---|
| 1 | Tier-2 SW decode → D3D11 upload arm (Bug 3) | **MISSING (dispatch); primitive CODE-COMPLETE** — `D3dFrame::upload_cpu_frame` (UpdateSubresource + NV12/P010 gate + plane views, `gpu-d3d/src/frame.rs:343-496`) is landed. But `render_frame` (`ffi/src/playback.rs:551-559`) routes **every** `Software` frame to `render_software`, whose only GPU upload is Vulkan/libplacebo-gated (`playback.rs:1272-1310`); on a D3D11 context the frame falls to CPU passthrough (`:1340-1360`, `native_handle` = Arc-payload pointer, `d3d_frame: None`). `engine_d3d11_present_frame` then fails closed with "frame is not a D3D11 frame" (`ffi/src/lib.rs:1665-1670`). No `to_cpu_frame → upload_cpu_frame → D3dFrame` arm exists on the D3D11 path. | `cargo run -p engine-ffi --example d3d11_player --features d3d11,engine-interop/windows-d3d11va-d3d -- "$env:TEMP\pixel1.mp4"` — fixture `pixel1.mp4`. **PASS today (pre-fix):** clean `-1` with `engine_last_error` = "frame is not a D3D11 frame", exit nonzero, transcript in PR (proves the gap, not the feature). **PASS post-fix (P1-as-specified):** moving `testsrc2` on screen, acquire dims = container dims, PNG of one presented frame + transcript in PR (`docs/18` §4 P1). |
| 2 | Tier-1 staging readback forced-run + pixel-compare + stall bound | **CODE-COMPLETE, box proof pending** — `readback_d3d11va_to_cpu` via `readback_d3d11va_with_source` (`interop/src/windows_d3d11va_d3d.rs:423-506`), `should_stage_after_import_error` classifier (`:387`), per-frame Tier-0→1 wiring in `render_d3d11va` (`ffi/src/playback.rs:848-871`), upload tail = item-1 primitive. Headless-tested through the trait seam; live-download asserts box-gated by the module's own docs. | Forced Tier-1 run of `d3d11_player` on `pixel2.mp4` with the import-disabling override (env/flag named by the implementing PR — no such flag exists yet; the test *requires* one, cf. `docs/18` §5 T1 VAAPI shape): decode H.264 via D3D11VA → force staging+Map → `upload_cpu_frame` → present, capture PNG, pixel-compare vs unforced Tier-0 PNG. **PASS:** compare within 8-bit rounding (NOT bit-exact), frame time < 2× Tier-0 median, no `ENGINE_EVENT_WARNING` tier-fallback on the unforced path. Artifact: compare log + frame-time line + transcript + both PNGs. |
| 3 | P010/HDR10 output path | **PARTIAL** — Tier-0 import gates P010/P016 (per-plane R16/R16G16 SRVs, `gpu-d3d/src/frame.rs:239-252`; mpv format table `hwdec_d3d11va.c:34-52` concurs). But the output path is 8-bit-only: converter is "NV12 decode slice → BGRA backbuffer" (`gpu-d3d/src/converter.rs:1,133,176,316`); swapchain creation is BGRA8 with 10-bit explicitly deferred (`gpu-d3d/src/swapchain.rs:58-78`, "a second creation format" for 10-bit output). No P010→10-bit-backbuffer or HDR10 metadata (transfer/primaries) path exists on Windows. | Regen 10-bit fixture on the box (`testsrc2` → `-c:v libx264 -pix_fmt yuv420p10le`, 720p/10s family) — note: Ivy Bridge D3D11VA H.264 profile is 8-bit-only, so this fixture decodes via Tier-2/1 SW bytes by design; the test exercises `upload_cpu_frame(P010)` → converter/swapchain. **PASS (current):** fail-closed with a named `UnsupportedFormat`/converter error, never a black screen or wrong-color present; transcript records which stage refused. **PASS (full path, post-work):** presented frame + PNG with correct 10-bit ramp (compare vs FFmpeg SW reference within 10-bit rounding). |
| 4 | Resize/re-attach soak | **CODE-COMPLETE, soak-limited** — `resize()` keeps creation format/buffer-count via `ResizeBuffers(0,w,h,UNKNOWN,0)` (`gpu-d3d/src/swapchain.rs:140-162`, mpv `context.c:152-165` shape); no-stored-backbuffer-at-resize invariant holds by construction (`swapchain.rs:201`); present tail rebuilds the converter on geometry drift, fail-closed never stretched (`ffi/src/lib.rs:1688-1700`). Hardened, not soaked. | `d3d11_player "$env:TEMP\pixel2.mp4"` with a scripted resize driver (24+ `WM_SIZE` resizes across ≥3 aspect ratios during playback, incl. minimize/restore). **PASS:** zero `ResizeBuffers` failures, no stale-converter stretch (PNG per geometry, dims match window client area), transcript holds all 24+ resize lines + exit 0. Still open after that (no code, scoping only): fullscreen-exclusive transition, multi-monitor move (adapter change), DPI-change (`WM_DPICHANGED`) — each needs its own box session and is NOT covered by the 24-resize soak. |
| 5 | Seek-while-playing PTS lower-bound asserts | **CODE-COMPLETE (surface-independent), HW-path proof pending** — seek clamp/coalesce/clock-freeze + post-seek PTS lower-bound rule live in generic `playback.rs` (post-seek frames only, no proximity asserts — the `smoke.c` rule, `docs/18` §9–§10); nothing in the rule touches D3D11 surfaces, so the HW path inherits it by construction. Headless-proven via `smoke.c` seek rows. | Inside the P1 and P2 runs: issue ≥3 seeks mid-play (start/middle/near-EOF) via the player runner, log first post-seek PTS per seek. **PASS:** every presented post-seek frame has PTS ≥ seek target (lower bound only, no proximity window), playback continues without stall, transcript holds the PTS lines. A post-seek PTS-proximity assert or an inverted-drain hang is a real bug — stop and file (`docs/18` §10). |
| 6 | EOF/post-EOF resume on HW path | **CODE-COMPLETE (surface-independent), HW-path proof pending** — decode loop survives EOF parked for seek/shutdown (`ffi/src/playback.rs:1387-1472`), EOF reported only after all frames drain (mpv `STATUS_DRAINING → STATUS_EOF` shape), seek un-EOFs audio+video sides (`:1595-1613`). Headless-proven via `eof.c` (full play-through, `ENDED`, resume). D3D11 pool interplay (frames-context re-create while old frames held, `docs/22` §1d) is the only HW-specific risk and is already the tested pool-fix path. | `d3d11_player "$env:TEMP\pixel2.mp4"` played to `ENDED`, then seek-to-0 (or mid-file) and resume to second `ENDED`. **PASS:** first `ENDED` fires once, post-EOF seek restarts presentation (moving video again, no pool-exhaustion error, `recycle_backlog` bounded per the pool-fix telemetry), transcript holds both `ENDED` lines + resume PTS lines. |
| 7 | 2015-driver probe matrix (NV12 views, decoder profiles, format support) | **MISSING (no probe binary; manual runbook entry only)** — `CheckFormatSupport` gates (`gpu-d3d/src/device.rs:383` `check_required_formats`, FL 11.0 floor) fail closed per device, but nothing enumerates + records the fixed 2015 driver (10.18.10.4252) matrix: NV12 `BIND_DECODER`/`SHADER_SAMPLE` support, H.264/MPEG-2/VC-1 decoder profiles present, P010 view support (expected absent on HD 2500), `ID3D11Device1` QI (11.1 gate, `hwdec_d3d11va.c:120-126`). `docs/18` §4 P-box extras and `docs/22` §2.5 request it; no code implements it. | Throwaway probe binary (deleted after, per `docs/20` rule) on the baseline box printing: `CheckFormatSupport` bits for NV12/P010/R8G8B8A8, `ID3D11VideoDevice::GetVideoDecoderProfileCount/ stranger` profile GUID list, `ID3D11Device1` QI result, OS build + WDDM version. **PASS:** transcript with the full matrix committed to the PR (probe-and-record, Firefox-style — re-probe only on driver change), plus `verify.ps1` green on the same tree. |
| 8 | `UpdateSubresource` claim measurement | **CODE-COMPLETE, measurement MISSING** — the upload calls `UpdateSubresource` on the shared device under the device lock with the "queue-synchronous, no fence" comment (`gpu-d3d/src/frame.rs:439-462`); the no-staging-needed design claim is `docs/14` §6, explicitly flagged "measure that claim on box, never assume it" (`docs/30` §8.4). No timing data exists. | Micro-bench on the baseline box: N=300 `upload_cpu_frame` calls (NV12 720p + 1080p, plus P010 720p) timed on the render thread, with and without decoder pressure (concurrent D3D11VA decode of `pixel2.mp4`). **PASS:** median/p99 upload time recorded in PR, no frame-time regression vs native-import path beyond the documented copy cost, no debug-layer warnings during the run; numbers either confirm the §6 claim or reopen it with evidence. Depends on item 1 (needs the Tier-2 arm callable) — or drive `upload_cpu_frame` directly from the probe binary. |
| 9 | NT-handle Vulkan row (D3D11VA→Vulkan) | **CODE-COMPLETE + audit, scoping only** — `interop/src/windows_d3d11va_vulkan.rs` (420 lines, `CreateSharedHandle` + `VK_KHR_external_memory_win32`) compiles under msvc verification; open probes G1–G4 recorded in module docs `:30-40` (handle type `D3D11_TEXTURE` vs `_KMT`, dedicated-alloc necessity, ownership transfer, array-slice selection). Runtime needs a D3D12-capable + Vulkan-ICD Windows box; the baseline Intel box has neither (`docs/20` §5.4). NOT Phase 4 (`docs/22` §5). | No box test on the baseline box — out of scope by hardware. Scoping test (when a D3D12+Vulkan Windows box exists): shared-handle import of a D3D11VA frame into Vulkan + PNG compare vs D3D11-native present within 8-bit rounding + handle-lifetime audit (no leak over 300 frames). **PASS line for *this* doc:** row stays compile-gated and documented; no baseline-box session is scheduled for it. |

---

## Ordered work list with dependencies

Execution order, smallest-first, one writer per hotspot (`docs/13` rules;
`ffi/src/lib.rs` + `playback.rs` sequenced, never parallel).

1. **Item 1 — Tier-2 D3D11 dispatch arm** (the Bug-3 fix, unblocks
   P1-as-specified). Files: `ffi/src/playback.rs` only (`render_software`
   gains a `#[cfg(all(target_os = "windows", feature = "d3d11"))]`
   branch: `to_cpu_frame → D3dFrame::upload_cpu_frame → OutputFrame`
   with `d3d_frame: Some`, mirroring the Tier-1 tail at `:861-871`;
   non-NV12/P010 or no-device stays fail-closed into the existing
   passthrough). No ABI change, no header regen. Verify: `verify.ps1`
   green + P1-as-specified box run (item-1 row). **This is the sole
   code dependency for P1-as-specified.**
2. **Item 7 — driver probe matrix.** No production code (throwaway
   probe, deleted after); unblocks nothing but de-risks everything
   below by pinning what the 2015 driver actually supports
   (esp. P010 absence → item-3 expectations, profile list → item-2
   fixture validity). Do it in the same box session as item 1.
3. **Items 5 + 6 — seek + EOF/resume evidence.** No code (runbook
   assertions inside the item-1 P1/P2 sessions). They ride the same
   box time; failure here is a real bug, not a gap (file an issue,
   `docs/18` §10).
4. **Item 2 — Tier-1 forced run.** Code dependency: item 1 (shares the
   upload tail) + a new import-disabling override (flag/env, named by
   the implementing PR — small `playback.rs`/`interop` change,
   sequenced after item 1 merges). Then the box compare per the row.
5. **Item 8 — `UpdateSubresource` measurement.** Depends on item 1
   (callable upload path). Same box or next; numbers confirm or reopen
   `docs/14` §6 with evidence.
6. **Item 4 — resize soak (24+).** No code dependency; needs a scripted
   resize driver (new test-runner code, Windows-only, kept out of the
   product path). Schedulable any time after item 1; fullscreen /
   multi-monitor / DPI sessions follow as separate box bookings.
7. **Item 3 — P010/HDR10 output path.** Depends on items 1–2 (upload
   tail proven first). Work: P010-capable converter input view +
   10-bit swapchain creation format (mpv `d3d11/context.c` format-fixup
   via `ResizeBuffers` after output probe is the oracle) + HDR10
   metadata plumbing; `docs/04` entry first if it widens API surface.
   Note the box caveat: HD 2500 cannot HW-decode 10-bit, so this path
   is proven via SW-bytes upload, never native 10-bit decode.
8. **Item 9 — NT-handle Vulkan row.** No dependency, no baseline-box
   action. Waits for D3D12+Vulkan iron + a `docs/04` scheduling entry.
   Explicitly last.

## Which items unblock P1-as-specified

**Item 1 alone.** P1-as-specified (`pixel1.mp4` SW decode → upload →
present, dims agree, PNG + transcript) needs only the Tier-2 dispatch
arm; the upload primitive, swapchain, converter, pacing, and
acquire/release machinery all exist. Items 5 and 7 are *evidence
collected during* the P1 session (seek PTS lines, driver matrix), not
blockers. Items 2, 4, 6, 8 use the P1-capable tree but are follow-up
proof, not gates. Items 3 and 9 are independent future paths
(10-bit output; Vulkan interop) and never gate P1.
