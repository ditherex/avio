# D3D11 Parallel Completion Plan — full video + audio, end to end

> **Goal:** on the baseline Windows box, a window plays an H.264 file with
> moving decoded video **and** audible audio — the first complete playback,
> libmpv-complete in the playback-core sense (not libmpv-cloned: §6 scope).
> Blueprint `docs/19` stays the technical spec; this doc is the **work
> decomposition** for parallel delegates. Coordinator (Neo) owns sequencing
> and merges; delegates own tracks. One delegate = one branch = one worktree
> (`E:\avio-d3d11-<track>`, cut from current `origin/main`).
>
> **Standing context delegates must read first:** `docs/19` (all sections incl.
> §6 resolutions), `docs/20` (traps + Part 7 crate-first workflow), `docs/13`
> (hotspot/merge discipline), `docs/08-audio-design.md` §5 (audio surface).

---

## Track A — Swapchain + window + Pixel 0 (independent, start now)

- **Files:** `gpu-d3d/src/swapchain.rs`, new `ffi/examples/d3d11_window.rs`
  (`winit` dev-dep for the test window; library takes `raw-window-handle`).
- **Work:** `DxgiSwapchain::create_or_resize` (`CreateDXGIFactory2` →
  `CreateSwapChainForHwnd`, `ResizeBuffers`) with the research-verified
  signatures (`DESC1` struct, `Result<IDXGISwapChain1>`, bare-`HRESULT`
  `Present`); manual `HWND` conversion (windows-rs bridges nothing).
- **Acceptance (Pixel 0):** window clears to solid color through the swapchain
  on the Intel box. Transcript in the PR.
- **Verify:** `verify.ps1` green + Pixel-0 transcript. No other track's files.

## Track B — Frames + import + Blockers A/B (independent, start now)

- **Files:** `gpu-d3d/src/frame.rs`, `interop/src/windows_d3d11va_d3d.rs`,
  `decode/src/decoder.rs` (`get_format` match only),
  `decode/src/hw_accel.rs` (D3D11VA device path only). One delegate across
  these — the import path is one logical unit; splitting it across agents
  would fork the lifetime argument.
- **Work:** `D3dFrame` with `Drop` (holds the AVFrame/buffer ref until
  `engine_release_frame`; slice index exposed; per-plane NV12 views);
  Blocker A (`get_format` matches `AV_PIX_FMT_D3D11`, no silent software
  fallthrough); Blocker B (device injection via `av_hwdevice_ctx_alloc` +
  set + init so the decoder uses **our** device); mpv derivation for every
  interop line (`../mpv` clone required — `video/out/d3d11/` paths verified,
  stub-header cites already corrected).
- **Acceptance:** headless unit tests (Drop/release ordering, error mapping,
  pool-bound formula asserted) + `CheckFormatSupport` gates. No pixels yet —
  pixels come in Track C.
- **Verify:** `verify.ps1` green; no `ffi/` touched (if `ffi/` becomes
  unavoidable, stop and escalate — hotspot).

## Track C — Converter + FFI wiring + present + Pixels 1–2 (starts after A+B land)

- **Files:** `gpu-d3d` converter (new module), `ffi/src/lib.rs` (**sequenced
  hotspot — sole writer while inside**), present tail, metadata getters.
- **Work:** `VideoProcessorBlt` converter (decoder slice → backbuffer; OS API,
  not a shader — the ban-compliant answer to Tier-0 raw NV12); `1e` wiring
  (`engine_create(D3D11)` → real device, SINGLETHREADED rejection +
  CheckFormatSupport + OS probe calling the Track-B helpers);
  additive per-frame getters (format/color/crop/rotation beside
  `engine_frame_pts/width/height`); Pixel 1 (Tier-2 SW → `UpdateSubresource`
  → present) then Pixel 2 (native D3D11VA → converter → present).
- **Acceptance:** Pixel-1 transcript (moving `testsrc2`), Pixel-2 transcript
  (1080p H.264, 1088-row crop via getters), clean debug-layer log or explicit
  "layers unavailable", AddRef-only evidence (no `Map`/memcpy in path).
- **Verify:** `verify.ps1` green + `check-header` (ABI surface changed) +
  both transcripts in the PR.

## Track D — Audible audio on Windows (independent, start now)

- **Scope is the interim, not native WASAPI.** `cpal-output` (`cpal`+`rubato`,
  default off) already links on Windows — cpal's WASAPI host is the sound
  path. Native WASAPI stays Phase 5 (`docs/08`); this track proves *audible*,
  not *native*.
- **Files:** `audio/` (cpal backend selection) + whatever FFI playback wiring
  selects the backend (if that wiring lands in `ffi/src/lib.rs`, sequence it
  with Track C — same hotspot rule, never parallel).
- **Work:** link `cpal-output` on the box, select it as the playback backend,
  prove A/V sync against the real sink (`av_sync_roundtrip` shape — lipsync
  within the 40 ms design tolerance, not sample-exact).
- **Acceptance:** an H.264+AAC file plays with synchronized audible audio;
  transducer-level proof (recorded output or measured PTS-vs-wallclock), not
  "no error returned".
- **Verify:** `verify.ps1` green; audio tests executed, not skipped.

## Sequencing & merges (coordinator owns this)

1. A + B + D run parallel now (disjoint files; D's FFI touch, if any, waits).
2. C starts when A lands (needs the swapchain) and B's import API is frozen;
   C is the only writer of `ffi/src/lib.rs` until it merges.
3. Merge order, smallest first: B (headless) → A (Pixel 0) → D (audio) → C
   (Pixels 1–2). Each merge re-runs `verify.ps1` on the merged tree —
   trust-but-verify, no exceptions.
4. Push branches when staged pixels clear, not per commit.

## §6. What "fully end to end" means here (and doesn't)

- **Means:** windowed H.264 video (decoded → converted → presented) with
  synchronized interim audio, on the Intel box, via the stable C ABI —
  the playback core complete like libmpv's, shaped like avio's.
- **Doesn't mean:** libmpv-cloned (no render-into-FBO, no scripting/IPC/config,
  no option layer, no display-resample — all stand per `docs/04`/`docs/16` §3);
  no native WASAPI; no D3D12/Vulkan-on-Windows; no HDR correctness claim
  (SDR box); no profiler-grade zero-copy proof yet (construction evidence only).
