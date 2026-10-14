# Windows system gaps — what `verify.ps1` green does NOT prove

Status: **research-only survey**, 2026-10-14. No code changed.
Scope: box-validation gaps only. The product shape is unchanged; harness-only
items are marked HARNESS and must never become product features
(`docs/04-decisions.md` 2026-10-13 harness entry).

Baseline this surveys: `verify.ps1` 6/6 green, `d3d11_player` runs, pool fix
proven on iron (`docs/02` item 48), Pixel-0 PASS with artifacts (`77db5bd`).
mpv reference is `../mpv` @ `c3ac7f3` where cited.

Conventions: **COMPLETE** = code-complete + box- or CI-run with a PASS line
quoted. **MISSING** = otherwise. Every MISSING row names the exact box/CI
test that would close it and the PASS line to look for.

## Per-item table

| # | Item | State | Evidence / exact gap | Closing test + PASS line |
|---|---|---|---|---|
| 1 | Windows CI cross-compile job (compile smoke detector, `docs/35`) | MISSING — specced below, not implemented | `ci.yml` `headless` runs Windows stub (`--no-default-features`) only; nothing compiles `cfg(windows)` + `d3d11` code. The `9726a15` class would still land silently. | New job `windows-cross` (spec §A): box test = push a branch that breaks a `cfg(windows)` arm, job goes red. PASS = green job + red-on-purpose trial run recorded |
| 2 | FFmpeg 7.1-vs-8.1.2 API coverage | COMPLETE (narrow) + MISSING (diff audit) | COMPLETE: zero `postproc`/`pp_*` refs anywhere in `decode/`/`interop/` (grep-empty); `ffmpeg-sys-next 8.1.0` bindgen is per-machine self-consistent (`docs/03` version-matrix note). MISSING: no 7↔8 diff audit of the ~60 `av_*` entry points our code actually calls (top: `av_frame_*`, `av_hw_device_ctx_*`, `avcodec_*`, `av_hwframe_*`) against real 8.1.2 headers from Linux; CI's `ffmpeg-gated` job tests a *third* header tree (apt's, version unpinned), not 7.1.1 or 8.1.2 | Box test: on the Windows box, `cargo check -p engine-decode --features ffmpeg` green (already in `verify.ps1` check 3 — that IS the per-machine proof) + a recorded `avcodec_version()` major==8 line in the transcript. Linux-side: pin the apt FFmpeg version in `ci.yml` or record it via `check-ffmpeg-buildconf.sh` output |
| 3 | Validation-layers green runs for P0/P1/P2 | MISSING for all three | "Graphics Tools" status never checked on the box (archive `11-windows-workstation.md` §2: "not available"; `77db5bd`: "no debug-layer log (Graphics Tools feature not checked)"). `docs/22` §2 item 5 requires a clean D3D11 debug-layer log OR an explicit "layers unavailable" line — neither exists for any Pixel stage. P0 passed without it; P1 is unimplementable as specified (no SW→D3D11 upload arm, `77db5bd` BUG 3); P2 has playback evidence (item 48: 300/300 + 6 files) but formal sign-off per `docs/18` §9 still wants PNG + debug-layer log | Box test: `Get-WindowsCapability -Online \| Where-Object Name -like 'Tools.Graphics*'`; if present, re-run P0/P2 with `D3D11_CREATE_DEVICE_DEBUG` and attach the clean transcript. PASS = "debug-layer log clean" or the explicit "layers unavailable" line committed to the runbook report |
| 4 | Device-lost path (`DXGI_ERROR_DEVICE_REMOVED`) | MISSING — absent, quoted | Zero refs to `GetDeviceRemovedReason` / `REMOVED` anywhere in Rust code (grep-empty across the tree). The only mention is the negative comment in `gpu-d3d/src/device.rs:448`: "no `DeviceRemoved`-style reset". `swapchain.rs:present` maps a failed `Present` HRESULT to `GpuD3dError::Swapchain` and the harness exits on it (`main.rs:245-249`) — report-only, no recreate path | Box test: force-lost drill (driver disable/enable or `dxcap`-style removal) + sleep/wake cycle, harness must report `REMOVED` distinctly instead of a generic present failure. PASS = transcript line naming the removal reason. Design first: `docs/04` entry before code (new recovery surface = widened scope) |
| 5 | Subtitle PGS/bitmap path on Windows | MISSING (both halves) | Decode half (`decode/src/subtitle.rs`, `avcodec_decode_subtitle2` + `avsubtitle_free`) compiles under the `ffmpeg` feature on Windows but has never been fed a real PGS/DVB packet on the box — no fixture (media never committed), no box run. Text half: libass has NO Windows link story at all — `scripts/windows/` provisions MSVC + FFmpeg 8.1.2 only; `render/src/ass.rs:51` documents "This VM has no system libass" and the real-raster tests are `#[ignore]`d box-gated tests with no Windows runner | Box test (bitmap): demux one PGS packet from a Blu-ray clip on the box, `decode_one_event` returns a composited canvas, PASS = rect count + canvas dims in transcript. Box test (text): decide the Windows libass source (vcpkg build vs prebuilt) in a `docs/04` entry first, then `cargo test -p engine-render --features libass -- --ignored` green on the box |
| 6 | High-DPI / resize behavior | COMPLETE (resize) + MISSING (DPI) | COMPLETE: `Resized` → re-attach recreates the swapchain (`main.rs:326-360`); `swapchain.rs:resize` clamps to ≥1 so minimize (0×0) cannot feed `ResizeBuffers(0,0)`; initial size fixed 1280×720. MISSING: `ScaleFactorChanged` / `WM_DPICHANGED` is unhandled (`_ => {}` catch-all, grep-empty for `DpiChanged`/`ScaleFactor` in both harnesses); no per-monitor-DPI move test; no HDR/10-bit output probe beyond the `docs/22` driver-blocklist plan item (unrun) | Box test: drag the player window across monitors with different scale factors, record presented size vs window size. PASS = transcript shows re-attach at the new size with no stretch. HARNESS scope: fixed initial size stays |
| 7 | Sleep/wake handling | MISSING | No `Suspended`/`Resumed` power handling — winit `resumed()` only inits once (`main.rs:294-304`); post-wake device state unknown; overlaps item 4 (wake via device-lost path is the likely mechanism) | Box test: sleep/wake mid-playback, PASS = playback resumes or harness exits with the `REMOVED`-distinct line from item 4. No separate design — covered by item 4's drill |
| 8 | `d3d11_player` harness gaps (HARNESS scope only) | MISSING — all four confirmed absent | No fullscreen (DXGI Alt+Enter hook deliberately disabled, `swapchain.rs:456`); no drag-drop file open (single CLI arg, `main.rs:111-116`); present failure = `exit(1)`, no transcript PNG (`main.rs:245-249`); no MSVC warning-hygiene gate for the example (`verify.ps1` counts pass/fail/skip only, warnings never fail a check) | Box tests, each HARNESS-only: (a) fullscreen toggle iff the runbook needs it — default NO, record the refusal; (b) drag-drop iff runbook needs it — default NO; (c) warning sweep: `cargo build -p engine-ffi --example d3d11_player` transcript with zero warnings, re-checked when the example changes; (d) failure artifact:dump last-error + frame count on exit (cheap, do it) |
| 9 | `run.ps1` vs `run.sh` parity | COMPLETE (corrected) | The prompt's "472/470" is stale: actual is **472 Windows / 474 Unix**, pinned in `run.ps1:186-193` — the 2-assert delta is `eof.c:197-222` (`#ifdef __unix__` runs 3 pipe CHECKs, `#else` runs 1). Same 10-harness list both sides (`run.sh:414`, `run.ps1:128-130`); fixture recipes copied verbatim (`run.ps1:95-117`, `testsrc2` recipe matches `docs/20` §6 rule 6). No drift found | Guard: any `eof.c` or fixture-recipe change must diff both runners' totals. PASS = both runners print ALL GREEN with the 472/474 split unchanged or re-pinned in the same commit |
| 10 | D3D12 on baseline iron | COMPLETE (as "cannot run here") | Baseline box has no D3D12 at all (`docs/20` §5.4; archive doc §2); D3D12 tests are `#[ignore]`d box-gated (`device_tests.rs:452`, `frame.rs:1127`, "needs newer-than-HD2500 HW or D3D12 WARP"). `EngineBackend::D3D12` is compile-only on this box — correctly marked, not a gap to fix here | Needs newer-than-HD2500 iron or D3D12-WARP on a Win10+ box. PASS = ignored tests run green there. Do not attempt on the baseline box |
| 11 | WARP-vs-hardware discipline | COMPLETE (mechanism) + MISSING (Pixel-2 assertion) | COMPLETE: `AdapterSelector` records the real adapter, HW→WARP fallback exactly once (`device.rs:265-298`), `adapter()` queryable (`:340`), P0 recorded `adapter=Hardware` (`77db5bd`), HW-decode oracle PASS via `ffmpeg -hwaccel d3d11va` → nv12. MISSING: no standing rule that a "hardware decode proved" claim must cite the adapter line — the discipline lives in one commit message, not in a doc | One-line rule in `docs/22` or `docs/20`: every HW-decode claim cites `adapter=Hardware` + the `nv12`-not-`yuv420p` oracle line. PASS = P2 sign-off contains both lines |

## §A — Windows CI cross-compile job spec (item 1)

Purpose strictly `docs/35`: a compile smoke detector for the platform×feature
`cfg` class, not proof of anything runnable. Precedent: `7dfef03`
(Linux→`x86_64-pc-windows-msvc` cross-check done by hand).

```yaml
  windows-cross:
    runs-on: ubuntu-latest
    steps:
      - uses: actions/checkout@v4
      - run: rustup target add x86_64-pc-windows-msvc
      - run: rm -f .cargo/config.toml # VM-only Nix pins would override the runner env
      # Stub axis (what headless-on-windows already does, but as a target check):
      - run: cargo check --workspace --no-default-features --target x86_64-pc-windows-msvc
      # Feature axis (the actual smoke detector — catches the 9726a15 class):
      - run: cargo check -p engine-gpu-d3d --features d3d11 --target x86_64-pc-windows-msvc
      - run: cargo check -p engine-ffi --features d3d11 --target x86_64-pc-windows-msvc
```

Notes: check-only (no link, no run — MSVC libs absent on the runner, which
is fine for `check`). Keep the per-push cost minimal; if CI minutes matter,
run on PR only. When CI itself is re-enabled is a coordinator decision
(`docs/35` status: deferred) — this spec waits for that decision.

## Ordered work list (cheapest confidence first)

1. **Item 11** — one-line WARP-vs-hardware citation rule (doc-only, minutes).
2. **Item 9** — no work; the 472/474 pin is correct. Correct the "472/470"
   figure wherever it appears outside this doc.
3. **Item 3, cheap half** — run the `Tools.Graphics.DirectX` capability query
   on the box; commit either "layers unavailable" or the clean-log requirement
   into the runbook. Unblocks honest P2 sign-off.
4. **Item 2, cheap half** — record `avcodec_version()` major in the box
   transcript; pin or record CI's apt FFmpeg version. Closes the "which tree
   proved what" question.
5. **Item 8(d)+8(c)** — harness failure artifact + warning sweep (HARNESS-only,
   small, no design needed).
6. **Item 5, bitmap half** — one PGS packet through `decode_one_event` on the
   box (needs a Blu-ray clip on the box only, never committed).
7. **Item 1** — land the §A job when CI is re-enabled (coordinator decision).
8. **Items 4+7** — device-lost design entry first (`docs/04`), then the
   force-lost + sleep/wake drill on the box.
9. **Item 6, DPI half** — cross-monitor scale-factor drag test on the box.
10. **Item 5, libass half** — Windows libass source decision (`docs/04`), then
    provisioning + ignored-test run. Most expensive; last.
11. **Item 10** — newer-than-HD2500 iron for D3D12. Procurement, not engineering.
12. **Item 8(a)+8(b)** — default NO; only if a future runbook demands
    fullscreen or drag-drop. Record refusals, not code.

## Highest-risk untested area

**Item 4 — the device-lost path.** It is the only item where the failure mode
is both *certain to occur in normal use* (sleep/wake, driver update, dock/undock
on a laptop) and *entirely absent from the code* (grep-empty for
`GetDeviceRemovedReason`/`REMOVED`; the sole comment disclaims it). Every other
gap degrades to a known-bad transcript line; this one turns a routine OS event
into an unexplained present failure with no recovery. The force-lost drill
(items 4+7) should precede any claim that the Windows path is robust, and it
costs one box session.
