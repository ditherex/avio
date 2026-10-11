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
  feature levels `{11_0}`, out device + immediate context). Request FL 11.0
  explicitly in code and tests — WARP can satisfy creation paths but answers
  nothing about Intel FL 11.0 limits, NV12 views, or decoder profiles
  (a WARP pass is never pixel evidence).
- **OS probe (acceptance):** D3D11 video decode/processing interfaces need
  Windows 8+. Record the OS build + WDDM version in the envelope and probe at
  `engine_create` — fail closed with a clear error elsewhere.
- Wrap path: when `engine_create` passes non-NULL `native_device`, `AddRef`
  and adopt it. FFmpeg releases a supplied device on hwctx free, so the rule
  is precisely: **never release more than we `AddRef`'d** (adopt = `AddRef`
  first, then own exactly that reference).
- At `engine_create`, call `CheckFormatSupport` for NV12 + the per-plane
  formats and fail closed with a clear error — never a black screen.
- Failure → `GpuD3dError::DeviceCreate` with the real `HRESULT` (keep the
  `E_NOTIMPL` variant for genuinely unbuilt paths only).
- mpv study: `video/out/d3d11/context.c` device-creation idioms.
- **Multithreading (acceptance):** the decode thread touches the same device
  through FFmpeg's D3D11VA path, so the render-thread mutex alone does not
  protect the immediate context. Use the device's **own lock**:
  `ID3D11Multithread::Enter/Leave` around every avio immediate-context call
  (with `SetMultithreadProtected(TRUE)` enabled at creation) — one lock, no
  lock-ordering problem, and the embedder can take the same lock for its own
  context work. Wire FFmpeg's recursive lock/unlock callbacks to the same
  lock and test nested calls. If a separate mutex is ever kept instead, its
  order relative to the device lock is written down here first.
- **Device mutation is disclosed:** enabling multithread protection modifies a
  device the embedder owns (small overhead on the embedder's own calls). The
  blueprint states it here and the `engine_create` API docs repeat it — no
  silent side effects on borrowed devices.
- A borrowed device created with `D3D11_CREATE_DEVICE_SINGLETHREADED` is
  **rejected** at `engine_create` (fail closed — single-threaded + two threads
  is silent corruption). **Headless-testable:** create a WARP/software device
  with that flag on any Windows machine (including CI) and assert clean
  failure — one passing test before any pixels exist.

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
- **Zero-copy, no staging texture** — this is `01-master-plan.md` principle #4
  (zero-copy in both directions) and it is not negotiable: mpv, Chromium and
  Firefox copy by default, but copying is *their* tradeoff, not ours — the
  engine's differentiation is the zero-copy handoff, and Pixel 2 proves it or
  proves nothing. (Staging + `Map` is the Tier-1 fallback pattern per
  `hwdec_dxva2dxgi.c:205-225,324` — later branch `docs/14` step 5, never the
  Pixel-2 path. mpv's own `d3d11va-zero-copy` opt-in at
  `video/out/d3d11/hwdec_d3d11va.c:64,70` confirms the shape exists upstream;
  we make it the default, not the option.)
- Anything else (unsupported subresource layout, lost device) →
  `InteropError` variant, never a silent skip.
- **Array slices (acceptance):** D3D11VA decoder surfaces are texture *arrays*;
  the frame is a subresource index (`HwSurfaceHandle::D3d11va.subresource`
  already carries it). The embedder-facing handle exposes the slice index
  beside the texture pointer, and sampling needs per-plane views (NV12 → R8 +
  R8G8 SRVs) — build them at import, not in the embedder.
- **Frame-reference ownership (acceptance):** `AddRef` pins the texture, not
  the pool slot — the slot returns when the *frame's buffer reference* drops.
  `D3dFrame` therefore holds the source `AVFrame` reference (extends the
  `_drop_guard` lifetime rule from `04-decisions.md` seek entry) until
  `engine_release_frame`. Fixed-size pool + mid-stream resolution changes get
  an explicit plan (re-create frames context on reconfigure, fail closed while
  old frames are still held), not hope.
- **Pool sizing (acceptance):** holding a frame pins a decoder surface until
  release, so the frames context must be sized for decoder reference frames
  *plus* frames in flight (`extra_hw_frames`), or the decoder starves while
  the embedder holds frames. Size it as an explicit formula tied to named
  constants — `decoder reference frames + output-queue depth + max
  embedder-held frames` — so it cannot silently drift when someone changes
  the queue depth. Assert the bound in a unit test.
- **Bind flags (acceptance):** set `SHADER_RESOURCE` once at device init (the
  device-context field applies to every frames context made from it); the
  frames context must include it, or the embedder cannot sample the texture
  at all. Verify at creation; fail closed with `InteropError`, not a black
  screen. Second chance, same branch: if `SHADER_RESOURCE` fails closed on
  the 2015 driver, the named converter below needs decoder bind flags only.

### 1e. Wire `engine_create(D3D11, device)` (`ffi/src/lib.rs` — sequenced hotspot)

- Route backend `D3D11` to the real device (create-or-wrap from 1a) instead of
  the current stub; unknown/NULL-device semantics documented on the extern.
  Coordinate the exact lines with the main checkout (one writer at a time).

### 1f. Present the decoded frame

- Decode thread → `D3dFrame` → output queue → `engine_acquire_frame` hands the
  native handle → example presents via the 1b swapchain → `engine_release_frame`.
  Reuse the existing pacing/output-queue machinery untouched.
- **Ordering note:** decode-thread writes and embedder reads stay on the one
  shared device, whose runtime orders them — no fence needed. That is one more
  reason everything stays single-device; do not add fences here out of habit.
- **Converter (named before code, acceptance):** Tier 0 hands out a raw NV12
  texture and hand-written shaders are banned (`04-decisions.md` bind-don't-roll),
  so conversion is the D3D11 video processor (`VideoProcessorBlt` from the
  decoder slice into the backbuffer — OS API, not a hand-rolled shader).
- **Staged acceptance (one failure can't hide another):**
  - **Pixel 0:** window clears to solid color through the swapchain (window +
    swapchain + present proven, no decode).
  - **Pixel 1:** Tier-2 software decode → upload → present (`testsrc2` moving
    on screen proves pacing/PTS/present with no D3D11VA; needs the small D3D11
    `UpdateSubresource` upload from `docs/14` §6 — in-scope for this branch).
  - **Pixel 2:** native D3D11VA path with slice import + the converter.

## 2. Acceptance (all must hold on the Intel box)

0. **Oracle first (one hour, before 1d):** run mpv `--hwdec=d3d11va` and
   `ffmpeg -hwaccel d3d11va` on the Pixel-2 fixture. Frames = box and driver
   can do it, proceed. Failure = a box limit found cheaply, not a month of
   debugging our code. Record both transcripts as the PR's first evidence.

1. `examples/d3d11_window.rs <h264-file>` opens a window showing **moving**
   video (use the `run.ps1` fixture family: `testsrc2` MPEG-4, then a 720p
   H.264 file in `%TEMP%` — never commit media).
2. First presented frame has the file's dims; `engine_acquire_frame` width/height
   agree with the container.
3. Fixture: 8-bit 4:2:0 **H.264** (the box HW-decodes H.264/MPEG-2/VC-1 only —
   the MPEG-4 smoke fixture proves software decode, not this path). 1080p is
   coded at 1088 rows + crop, so it exercises the crop getters; verify the
   Windows FFmpeg build has an H.264 encoder for regen, else record the gap.
3. Seek-while-playing presents post-seek frames (lower-bound PTS rule, same as
   `smoke.c` — no proximity asserts).
4. No CPU round-trip on the H.264 path (AddRef-only by construction — state the
   evidence: no `Map`/memcpy/copy in the path, not a profiler claim yet).
5. Debug layer: require a clean D3D11 debug-layer log in the transcript, or an
   explicit "layers unavailable" line (`04-decisions.md` test-against policy —
   GPU claims without it don't count).
6. Visual proof is a file, not a sighting: every Pixel stage saves its output
   (cleared color, presented frame) to a PNG artifact committed nowhere but
   attached to the PR — remote/SSH sessions run outside the visible desktop,
   so "I saw it" is not evidence. Transcript + PNG or it didn't happen.
6. Driver blocklist: probe the fixed 2015 driver once (NV12 views, decoder
   profiles, format support) and record what works in the PR — Firefox-style
   probe-and-record, not assume. Re-probe only when the driver changes.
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

## 6. Design-review resolutions (external review, 2026-10-11 — verdicts)

An external review of the pull-model design raised five objections. Verdicts,
recorded so the branch doesn't relitigate them:

1. **`pace_frame` sleep vs vsync-driven "best frame for T" — PARTLY TRUE, LATER.**
   The objection misreads our split: pacing sleeps govern *production* (decode
   → queue), while *presentation* is already pull-side — `engine_acquire_frame`
   takes the newest ready frame whenever the embedder asks, which is
   "best frame for T=now" in practice. What's genuinely missing is swap-timing
   *feedback* (`report_swap` analog) and display-resample. Both need real HW +
   a real consumer clock to validate, so they wait for S11 evidence like the
   rest of render parity — not this branch. No pacing redesign here.
2. **Explicit sync on the handoff — TRUE, SPECIFIED NOW.** Vulkan already has
   `sem_in`/`sem_out` plumbing (`tex_release`/`hold_for_blit`) — written,
   unproven. D3D11 has nothing yet, so this branch defines it: all avio
   immediate-context calls happen on the render thread behind one mutex;
   the embedder may `Present()` freely (thread-safe) but must not issue
   context work concurrently with avio calls; if a shared texture ever needs
   cross-queue/device sharing, keyed mutex/fence goes in then, not before.
   Frames-in-flight already exists (bounded output queue + recycle channel).
3. **Raw texture isn't enough — TRUE, MINIMAL NOW.** The native handle needs
   format + color metadata beside it or the embedder can't sample correctly.
   Getters are **per-frame** (color/size/crop change mid-stream — engine-level
   getters would lie): `engine_frame_format` + color matrix/range/transfer/
   primaries + crop/rotation beside the existing per-frame
   `engine_frame_pts/width/height` (`ffi/src/lib.rs:3113-3134`) — same additive
   pattern as every 0.x bump, no layout breaks. Document
   `engine_acquire_frame` as "returns a current frame, selection policy
   unspecified" so a future `acquire_frame_for(time)` contradicts nothing
   (24 fps on 60 Hz judders under any newest-ready policy — display-resample
   owns that fix, later). Full libplacebo-RGB-before-handoff stays a later
   conversion decision. Subtitles/OSD: **neither** baked nor handed over in
   this branch — recorded, not silently dropped; ownership decision waits for
   the sub slice (`10-subtitle-design.md`).
4. **Render-thread-owns-GPU vs embedder-owned device — TRUE NUANCE, RULE NOW.**
   D3D11 immediate context is not thread-safe; the blanket "render thread owns
   everything" rule gets its D3D11 codicil from item 2's mutex + the `AddRef`
   ownership documented in 1a/1d. Borrowed devices are never released by us.
5. **Framing — AGREED.** No "better than libmpv" claims until one platform
   plays end to end; this vertical slice *is* that proof. Internal codenames
   stay in internal docs; anything shared externally gets plain language first.

## 7. Reference shelf (for every D3D11 decision — cite before coding)

mpv `video/out/d3d11/hwdec_d3d11va.c` (copy-to-SRV default, zero-copy opt-in,
padding handling — verified in-tree 2026-10-11); Chromium
`media/gpu/windows/d3d11_texture_wrapper.*` (slice handoff),
`d3d11_copying_texture_wrapper.*` (video-processor conversion),
`d3d11_video_decoder.cc` (keyed mutex = cross-device only); Firefox
`dom/media/platforms/wmf/DXVA2Manager.cpp` (vendor/driver gating);
Moonlight-qt D3D11VA renderer (FFmpeg + own device); FFmpeg
`libavutil/hwcontext_d3d11va.h` (array texture, lock, device release).
Verify each by opening the file — the Win7 `hwdec_d3d11egl.c` cite from
research did not exist at that path in this checkout, so stale paths are real.
Read for behavior; do not paste code without a license check (mpv LGPL-2.1+,
Chromium BSD-style, Firefox MPL-2.0 — and this instruction is not legal advice).
