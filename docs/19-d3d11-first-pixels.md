# D3D11 First Pixels — Phase-4 Implementation Blueprint (Windows)

> **Purpose:** executable plan for the first-ever pixels out of avio, on the
> baseline Windows box (i5-3470 / HD 2500 / FL 11.0 / 1680×1050 — see
> `archive/11-windows-workstation.md` §2). Same blueprint pattern as
> `15-playlist-0-7.md`: an agent executes top to bottom without extra research.
>
> **Baseline:** `agent/windows-setup` merged. Branch `agent/d3d11-phase4`
> (worktree `E:\avio-d3d11`), claimed via `.github/ISSUE_TEMPLATE/agent-task.md`.
> Sequenced files (`ffi/src/lib.rs` wiring) coordinate with the main checkout —
> `13-parallel-agents.md` hotspot rules apply.
>
> **mpv reference:** `../mpv/` sibling checkout (Git Bash: `./scripts/setup-mpv.sh`).
> Key files verified 2026-10-11: `video/out/d3d11/hwdec_dxva2dxgi.c`
> (staging texture `:205-225`, `CopySubresourceRegion` `:324` — Tier-1 pattern,
> NOT needed for the native path), `video/out/d3d11/context.c` (swapchain idioms).

---

## 0. Goal and non-goals

**Goal:** a bare window on the Intel box shows moving decoded video —
H.264 via D3D11VA → native `ID3D11Texture2D` → swapchain present. First pixels
in project history; proves the Windows half of principle #2 (no LCD) and #4
(zero-copy decode→present).

**Non-goals (separate branches, do not bundle):**
- libplacebo render on Windows (tone-mapping/scale come later; first pixels
  are *decoded frames presented*, which needs no render step).
- D3D12, Vulkan-on-Windows, VideoToolbox, NVDEC.
- FFI soundness hardening (`TODO.md` NEXT 1) and lavapipe extension policy
  (moot on the D3D11 route — no conditional-exts change needed here).
- C-harness Windows extension beyond what `run.ps1` already covers.

**Codec scope:** H.264 only (Ivy Bridge D3D11VA profiles: H.264/MPEG-2/VC-1;
H.264 is the test target). HEVC/VP9/AV1 go through software decode — wire
them to the same present tail if cheap, otherwise record as follow-up.

## 1. Steps (in order — each compiles before the next)

### 1a. `D3dDevice::create_d3d11` (`gpu-d3d/src/device.rs`)

- `D3D11CreateDevice` (default adapter, `D3D11_CREATE_DEVICE_BGRA_SUPPORT`,
  feature levels `{11_0}`, out device + immediate context). Wrap path: when
  `engine_create` passes non-NULL `native_device`, `AddRef` and adopt it
  (never release a borrowed device — document ownership).
- Failure → `GpuD3dError::DeviceCreate` with the real `HRESULT` (keep the
  `E_NOTIMPL` variant for genuinely unbuilt paths only).
- mpv study: `video/out/d3d11/context.c` device-creation idioms.

### 1b. `DxgiSwapchain::create_or_resize` (`gpu-d3d/src/swapchain.rs`)

- `CreateDXGIFactory2` → `IDXGIFactory2::CreateSwapChainForHwnd`
  (R8G8B8A8_UNORM, double-buffered, the test window's `HWND`) +
  `ResizeBuffers` path. Present path needs a window: use `winit` as a
  **dev-dependency harness** (`04-decisions.md`: winit is dev-only; the library
  takes `raw-window-handle` surfaces) — a small `examples/d3d11_window.rs`
  that owns the window and hands its handle over.
- `present/src/` stays the swapchain-per-OS owner long-term; this step may
  live in `gpu-d3d` first and migrate — note the decision in the PR.

### 1c. `D3dFrame` (`gpu-d3d/src/frame.rs`)

- Owns an `ID3D11Texture2D` (ComPtr/`windows-rs` owned handle) + width/height/pts.
  Drop releases on the creating thread (D3D11 is thread-safe for releases;
  unlike the Vulkan path there is no render-thread-teardown constraint —
  state the reasoning in a comment).

### 1d. `import_d3d11va_to_d3d` (`interop/src/windows_d3d11va_d3d.rs`)

- From the decoded `AVFrame`'s D3D11VA hwframes context: extract
  `ID3D11Texture2D*` + subresource index, `AddRef`, wrap in `D3dFrame`.
  **No copy, no staging texture** — that is the native path's whole point
  (staging + `Map` is the Tier-1 fallback pattern per
  `hwdec_dxva2dxgi.c:205-225,324` — later branch, not this one).
- Anything else (unsupported subresource layout, lost device) →
  `InteropError` variant, never a silent skip.

### 1e. Wire `engine_create(D3D11, device)` (`ffi/src/lib.rs` — sequenced hotspot)

- Route backend `D3D11` to the real device (create-or-wrap from 1a) instead of
  the current stub; unknown/NULL-device semantics documented on the extern.
  Coordinate the exact lines with the main checkout (one writer at a time).

### 1f. Present the decoded frame

- Decode thread → `D3dFrame` → output queue → `engine_acquire_frame` hands the
  native handle → example presents via the 1b swapchain → `engine_release_frame`.
  Reuse the existing pacing/output-queue machinery untouched.

## 2. Acceptance (all must hold on the Intel box)

1. `examples/d3d11_window.rs <h264-file>` opens a window showing **moving**
   video (use the `run.ps1` fixture family: `testsrc2` MPEG-4, then a 720p
   H.264 file in `%TEMP%` — never commit media).
2. First presented frame has the file's dims; `engine_acquire_frame` width/height
   agree with the container.
3. Seek-while-playing presents post-seek frames (lower-bound PTS rule, same as
   `smoke.c` — no proximity asserts).
4. No CPU round-trip on the H.264 path (AddRef-only by construction — state the
   evidence: no `Map`/memcpy in the path, not a profiler claim yet).
5. `verify.ps1` still fully green (regression gate); D3D11 debug layer clean if
   the "Graphics Tools" feature is installed (optional, note the result).

## 3. Tests

- **Headless (CI-able):** device-create failure paths (bad adapter index,
  NULL handle semantics), `D3dFrame` drop-order unit tests, import error
  mapping table — all runnable without a GPU.
- **Hardware (manual checklist, §2):** recorded run transcript in the PR
  (present output described + acquire dims + exit code). On-screen results
  can't run in CI — the transcript *is* the proof (`04-decisions.md`
  test-against policy: layers on where available, profiler evidence for any
  zero-copy performance claim beyond construction).
- **C harness:** extend `run.ps1` only if a headless-assertable seam exists;
  do not contort on-screen checks into asserts.

## 4. Verification (from the worktree root)

```powershell
.\scripts\windows\verify.ps1          # must be fully green (flake fixed on main)
.\scripts\windows\bootstrap.ps1       # idempotent re-run, still green
cargo xtask check-header              # green (only if FFI surface changed)
```

Plus the §2 hardware transcript attached to the PR per
`PULL_REQUEST_TEMPLATE.md` (`13-parallel-agents.md` evidence rule).

## 5. What this does NOT cover (homes)

| Item | Home |
|---|---|
| libplacebo render/scale/HDR on Windows | follow-up (needs the Windows libplacebo build — vcpkg overlay or meson) |
| Tier-1 D3D11 staging + `Map` readback | `docs/14` step 5 (this branch proves Tier 0; Tier 1 reuses `hwdec_dxva2dxgi.c:205-225,324`) |
| D3D11→Vulkan NT-handle row | needs Vulkan HW — not this box |
| WASAPI backend | Phase 5 (`08-audio-design.md`), separate branch |
| FFI soundness / lavapipe policy | `TODO.md` NEXT 1 / deferred with lavapipe |
