# Tier-3 `softbuffer` Spike — CPU Present as Last Resort (PROPOSAL, docs-only)

Status: proposal. No code written, no dependency added, no runtime proof
claimed. This document is the Tier-3 design input for the user to approve
or reject. The dependency decision belongs to the user; nothing here
authorises a `Cargo.toml` edit.

Context: per the 2026-10 ecosystem entry in `docs/04-decisions.md`, the
runs-anywhere guarantee is a Tier ladder — Tier 0 HW zero-copy, Tier 1
HW readback plus upload (`docs/14-tier1-fallback-design.md`), Tier 2 SW
decode plus upload, Tier 3 CPU present via `softbuffer` as last resort —
with `softbuffer` named the default Tier-3 candidate and `wgpu` rejected
except for narrow Tier-3 evaluation. This spike fills in what "Tier 3"
concretely means. It consumes the `CpuFrame` carrier defined in `docs/14`
§5 (`decode/src/hw_frame.rs:318`, NV12/P010, explicit strides), which has
since landed.

`softbuffer` is absent from `Cargo.lock` (verified: no match; only
`raw-window-handle 0.6.2` and `winit 0.30.13` are pinned). The survey below
is therefore against latest stable, not a pinned version.

---

## 1. `softbuffer` API survey (latest stable 0.4.8, 2025-12-13)

Sources: crates.io API (version, features, license, MSRV) plus
docs.rs for 0.4.6 (API shape; the 0.4.x line is stable across 0.4.1–0.4.8
per the changelog policy — the `Context`/`Surface`/`Buffer`/`Rect`
surface below is unchanged in 0.4.8). Where 0.4.8 specifics could differ,
the doc says so.

- Latest stable: **0.4.8**, published 2025-12-13. License **MIT OR
  Apache-2.0**, matching the workspace. MSRV 1.71. Crate size ~65 KB
  source. ~27.5M all-time downloads; the 0.4.x line is the maintained one
  (0.3.x ended at 0.3.4).
- Maintainer line: rust-windowing org (same org family as
  `raw-window-handle` and `winit`), which is a fit signal, not a proof.
- Dependency footprint (normal deps): `raw-window-handle ^0.6`
  (exactly our pinned 0.6.2 — no version-skew risk), `log`, plus
  platform backends. Windows pulls `windows-sys`; macOS pulls
  `objc2`/`core-graphics`; Linux backends are feature-gated (below).
  No GPU, no shader compiler, no async runtime in the tree.

### 1a. Context creation from `raw-window-handle`

The crate takes the same handle pair our `present/` crate already
carries. `present/src/window.rs` (`BorrowedWindow`) holds a
`RawDisplayHandle` plus a `RawWindowHandle` plus the inner size, and
`present/src/surface.rs` (`Surface`) wraps the same pair. The crate's
documented construction shape is: build a `Context` from something
exposing the display handle, then build a `Surface` from the context plus
something exposing the window handle — the canonical example passes a
`winit` window (which implements both handle traits) to each constructor
in turn. Our `BorrowedWindow` exposes both handles through the same
`raw-window-handle` traits, so Tier-3 construction reuses the existing
Mode-B handle plumbing (`docs/24-dual-mode-design.md`): no new handle
type, no toolkit dependency in the library (`winit` stays a
dev-dependency for harnesses, per the ecosystem entry).

Platform coverage (crate docs): Win32, AppKit, UIKit, XCB, Xlib,
Wayland, Orbital, Web are present; Android NDK and WinRT are absent.
That covers our three desktop OSes through the backends our embedders
already use. Gaps to note: no Android/iOS-mobile path (out of scope
anyway) and WinRT absent (our Windows target is Win32/D3D11, so no
conflict).

### 1b. Buffer age / damage API

- After an optional resize to the window inner size (dimensions passed as
  non-zero values; zero-size surfaces are already rejected by our own
  `Surface::new`), each frame borrows a CPU-writable buffer from the
  surface, fills it, and presents it. The buffer derefs to a plain
  `[u32]` slice, one element per pixel, row-major, top-left first.
- `age()` reports how many frames ago the buffer content was last
  presented (1 means identical to the last frame, 0 means unspecified
  contents). `present_with_damage()` takes a slice of `Rect` damage
  regions and is honoured on Wayland, X-with-XShm, Win32, and Web;
  everywhere else it degrades to full `present()`.
- Proposal position: **v1 always presents full frames and ignores age.**
  Video is the worst case for damage tracking (every pixel changes every
  frame at 24–60 fps); carrying a damage-accumulation cache buys nothing
  until subtitles/OSD compositing arrives, and that work belongs to the
  subtitle design (`docs/10-subtitle-design.md`), not to Tier 3 v1. Age
  handling is a documented non-goal for the spike implementation.

### 1c. Pixel format vs our `CpuFrame` (XRGB8888 vs NV12/P010)

- The `softbuffer` buffer format is fixed: one `u32` per pixel, top byte
  zero, then 8-bit R, G, B in descending byte order (XRGB8888 /
  XRGB32). There is no planar-YUV entry point and no format negotiation.
- Our `CpuFrame` is planar NV12 or P010 with explicit strides
  (`docs/14` §5). Somebody must convert NV12/P010 to packed XRGB8888 on
  the CPU before filling the buffer. That somebody is **not** the
  existing `render_software_upload` tail: that tail ends on a GPU
  `pl_tex` via libplacebo (`render/src/pipeline.rs:589`) and assumes a
  GPU device exists. Tier 3 exists precisely for machines where no GPU
  path is available, so routing through the GPU upload and reading back
  would defeat the purpose.
- Named converter: **CPU `libswscale` via the already-linked FFmpeg**,
  i.e. the same primitive mpv uses for its software output
  (`video/out/libmpv_sw.c`, which allocates an `mp_sws_context` at
  `:30-31` and converts every supported input into `IMGFMT_RGB0` at
  `:45`). The proposed home is a small conversion helper owned by the
  Tier-3 present path (exact module TBD at implementation time; the
  candidate is `present/` beside the softbuffer surface wrapper, since
  the XRGB layout is a present-side concern, not a decode-side one).
  Colour correctness comes from FFmpeg's scaler plus the
  `ColorMetadata` already carried on `CpuFrame` — the same metadata the
  Tier-1/2 GPU path consumes — not from a hand-rolled YUV-to-RGB loop
  (bind-don't-roll, `docs/04-decisions.md` 2026-10 entry). P010
  (10-bit) converts through the same scaler with dithering left to
  swscale defaults in v1; HDR fidelity on a CPU/XRGB path is
  best-effort SDR approximation and must be documented as such, never
  presented as tone-mapping parity with the libplacebo path.

---

## 2. Integration sketch (words only, no code)

### 2a. Tier-3 entry beside `render_software_upload`

Tier 3 sits beside, not inside, the Tier-0/1/2 render dispatch. Today
`render_frame` (`ffi/src/playback.rs:270`) dispatches `Software` frames
to `render_software` (`:752`), which converges Tier-1 readback output
and Tier-2 SW bytes onto the shared `render_software_upload`
(`render/src/pipeline.rs:589`) — the GPU upload entry point. The Tier-3
entry is a second, CPU-sinked exit from the same dispatch region:
when the session is in Tier-3 mode (no GPU pipeline attached — the
`pipeline: None` state that `render_software_upload` today reports as
`NotBuilt`), the already-materialised `CpuFrame` goes to the swscale
converter (§1c) and then to the softbuffer surface instead of to
libplacebo. Tier selection stays per-codec sticky with per-frame
resilience per `docs/14` §7; Tier 3 is simply the bottom of that
ordered probe list, reached only when every GPU route is unavailable,
and the transition warning reuses the existing `Warning` event path
(`docs/14` §9) with Tier-3-distinguishing text.

### 2b. Present-loop ownership

No new thread. The render thread (the single owner of all presentation
per `ffi/src/playback.rs`, the one-threading-model rule) owns the
`softbuffer::Context`, the `Surface`, and the per-frame borrow-fill-
present sequence. The `Context`/`Surface` lifetimes tie to the borrowed
window exactly like the existing swapchain objects: created when the
embedder lends the window in Mode B, torn down on the render thread
before the window borrow ends. Resize is driven by the embedder's size
reports (the `BorrowedWindow` width/height), not by passive detection.
Blocking behaviour: on backends where present copies (Web, AppKit,
UIKit per the crate docs) the copy happens inside the present call on
the render thread — acceptable because the render thread already paces
frames (`pace_frame`) and Tier 3 is a fallback path, not the
throughput path. Decode-thread behaviour is unchanged: it still emits
`HwFrame`s; a Tier-3 session opens the SW decoder directly (Tier 2
decode feeding a Tier-3 sink), so no readback arm is involved.

### 2c. Per-frame cost model at 1080p (arithmetic, not measurement)

Frame geometry: 1920 by 1080, 2,073,600 pixels.

- Source bytes (NV12): 1.5 bytes per pixel, 3,110,400 bytes, ~3.0 MiB.
- Destination bytes (XRGB8888): 4 bytes per pixel, 8,294,400 bytes,
  ~7.9 MiB.
- Conversion (swscale, SIMD): video scalers sustain roughly 1–3 CPU
  cycles per output pixel for a colorspace-only convert; 2.07M pixels
  gives roughly 2–6M cycles, i.e. **~1–2 ms** on a 3 GHz core. Scalar
  fallback (no SIMD): order of 15–25 operations per pixel, ~40–50M
  operations, i.e. **~10–20 ms** — marginal at 60 fps, comfortable at
  24/30 fps. These are estimates for sizing, explicitly not claims.
- Destination fill plus present: writing 7.9 MiB at typical main-memory
  bandwidth (~10–20 GB/s) costs **~0.4–0.8 ms**; on zero-copy present
  backends (Wayland, X-with-XShm, Win32) that store write lands
  directly in the shared-memory mapping and no second copy occurs,
  while on copying backends one further ~7.9 MiB copy is added
  (~another ~0.5 ms).
- Total per-frame CPU budget on the SIMD path: **~2–5 ms**, inside the
  16.7 ms 60-fps budget with headroom for pacing jitter. Memory
  footprint: one ~7.9 MiB XRGB buffer (plus whatever double-buffering
  the backend holds internally) plus the transient ~3.0 MiB `CpuFrame`.
- Scaling note: cost grows linearly with pixel count, so 4K (~8.3M
  pixels) quadruples the convert to ~4–8 ms SIMD — still inside budget
  but with less headroom, which is fine for a last-resort path and must
  be stated in user docs rather than fixed with threading in v1.

---

## 3. Scope-fence check

- **No ABI change.** Tier 3 is an internal fallback exactly like Tier 1
  (`docs/14` §9 analogue): `engine_load_file`, `engine_acquire_frame`,
  and the present path behave identically from the embedder's side; the
  caller cannot distinguish which tier produced a presented frame. No
  new `engine_*` function, no struct layout change, no
  `ENGINE_API_VERSION` bump.
- **No new externs.** The softbuffer surface is owned inside `present/`
  behind the existing Mode-B window attachment; the C boundary keeps
  seeing only raw window handles plus the inner size, exactly as today
  (`present/src/window.rs` doc comment: the FFI boundary still sees
  only opaque pointers).
- **Scope fence holds** (`docs/04-decisions.md` 2026-10-11 direction
  entry): no player binary, no scripting, no IPC, no config surface, no
  binding suites — Tier 3 adds a sink inside the library, nothing
  around it. The no-LCD principle (`docs/08-audio-design.md` §1, audio
  analogue) is respected in the video direction too: Tier 3 exposes
  what the backend actually is (a CPU fallback with SDR-approximation
  colour, §1c) rather than a fictional universal GPU-equivalent path;
  user docs must say HDR is best-effort here.
- Files a future implementation may touch (for the record, not an
  authorisation): `present/` (surface wrapper plus converter helper),
  `ffi/src/playback.rs` (Tier-3 dispatch branch), `decode/` (nothing —
  `CpuFrame` already exists). Forbidden to that implementation: every
  item in the NEVER list, any hand-rolled YUV math, any claim of GPU
  parity.

---

## 4. DEPENDENCY-APPROVAL REQUEST (for the user to decide)

The spike agent does not add dependencies. Approval is requested for:

- **Crate:** `softbuffer`
- **Version:** `0.4.8` (latest stable at time of writing, 2025-12-13;
  not in `Cargo.lock` — this would be a new dependency).
- **Feature flags:** default features (`kms`, `x11`, `x11-dlopen`,
  `wayland`, `wayland-dlopen` on Linux). Rationale: the dlopen
  variants load the X11/Wayland client libraries at runtime rather than
  link time, keeping the link set small on machines without those
  libraries installed; the non-dlopen `x11`/`wayland` features exist
  for static-link environments and are not requested. No `kms` use is
  planned (Tier 3 is windowed present, not KMS-direct), but `kms` rides
  with defaults and splitting it off buys nothing while diverging from
  the upstream-tested feature set — flag it only if the license audit
  (`docs/26-license-posture.md`) objects to the `drm`/`rustix` pull.
  Recommended `Cargo.toml` shape: `softbuffer = { version = "0.4", 
  default-features = true }` scoped as an optional dependency behind a
  `cpu-present` feature on `engine-present`, so stub builds and
  headless CI never link it.
- **License:** MIT OR Apache-2.0 — matches the workspace
  (MIT OR Apache-2.0); no GPL component in its normal-dependency tree
  (`raw-window-handle`, `log`, platform bindings, X11/Wayland client
  libs). Final clearance belongs to the license-posture owner, not to
  this spike.
- **Binary-size note:** ~65 KB of crate source; compiled contribution
  is the crate plus its platform-backend deps (X11/Wayland client code
  on Linux, mostly dlopen'd at runtime under the requested features).
  Order-of-magnitude expectation is low hundreds of KB, not MB — but
  that is an estimate, and the license/build owner should record the
  measured delta at implementation time. No GPU stack, no shader
  compiler, no new system service dependency.
- **Why not wgpu, in one paragraph:** `wgpu` was evaluated and rejected
  as a renderer in the binding 2026-10 ecosystem entry for reasons that
  apply with full force to Tier 3: it is a lowest-common-denominator
  GPU abstraction that still requires a working GPU stack (useless on
  exactly the driverless/VM/misconfigured machines Tier 3 exists for),
  its HAL-only texture import breaks the Tier-0 story, it has no D3D11
  backend while our Windows target is D3D11/FL 11.0, its fast API churn
  is a maintenance liability, and it would yield `wgpu::Texture` where
  the compositor contract needs native handles. `softbuffer` is the
  opposite trade on every axis: no GPU requirement at all (pure CPU
  writes into OS-provided shared buffers), the same `raw-window-handle`
  version we already pin, a three-decade-stable OS-present concept
  rather than a churning abstraction, and a dependency tree measured in
  kilobytes. Narrow `wgpu` evaluation remains permitted by the entry,
  but nothing in this spike outweighs the default-candidate verdict.

---

## 5. Acceptance (headless-doable vs box-gated)

Nothing below has been run; this is the test plan a future
implementation inherits. Split follows the headless-vs-hardware-gated
policy (`docs/04-decisions.md` process entry).

Headless-doable in this VM (pure Rust, no window, no GPU):

1. Converter vectors: synthetic NV12/P010 `CpuFrame`s (black, white,
   primary ramps, padded strides) through the swscale converter with a
   stub XRGB sink; assert exact XRGB values for black/white and
   tolerance-banded values for chroma ramps; stride-independence and
   odd-dimension rejection mirror the `docs/14` §10.1–10.3 pattern.
2. Damage-math unit tests: full-frame damage rect construction from
   `(width, height)`; `Rect` bounds arithmetic (no negative origins, no
   overflow past surface size) — pure functions, no `softbuffer` link
   needed.
3. Tier-probe unit tests: scripted Tier-0/1/2 unavailability sequences
   select Tier 3 with a mock opener, reusing the `docs/14` §10.4 prober
   pattern; cached-tier stickiness asserted per `(accel, codec)`.
4. Warning discipline: exactly one Tier-transition warning per session
   naming Tier 3 ("no GPU path available, using CPU present"), silent
   per-frame operation thereafter, asserted via the `EventBus`
   directly (`docs/14` §10.5 pattern).
5. `cargo check --workspace` (stub, Tier-3 feature off) and
   `cargo check -p engine-present --features cpu-present` both green;
   `cargo xtask check-header` green (no ABI surface touched).

Box-gated (real OS window, never this VM):

6. Visible-window pixels: `winit` harness lends a window, Tier-3
   presents a known test frame (e.g. solid primaries plus a gradient),
   harness asserts non-black pixels on screen or via screenshot;
   resize mid-playback re-sizes the surface without panic or stale
   stride.
7. A/V-paced soak: 60-second playback through Tier 3 on each desktop
   OS (Win32, X11/XCB, Wayland, AppKit) with no present-error abort and
   frame pacing inside the §2c budget on the SIMD path; failure of any
   single backend gates only that backend, never the design.
8. Tier-3 vs Tier-0/1 pixel-compare on one machine with a working GPU:
   same file forced through Tier 0 and Tier 3, screenshot-compare with
   tolerance for the SDR-approximation documented in §1c (not
   bit-exact, by design).

---

## 6. mpv honesty section

**mpv has no `softbuffer` equivalent.** A full-tree filename and content
search for softbuffer variants across `../mpv/` (C, headers, build
files, docs) returns nothing — there is no CPU-framebuffer present
backend to mirror, and this document invents no cite for one. The
nearest oracles, each cited only for what was actually inspected:

- `video/out/libmpv_sw.c` — mpv's software render backend: initialises
  only for `MPV_RENDER_API_TYPE_SW` (`:27`), allocates an
  `mp_sws_context` (`:30-31`), and accepts any input convertible to
  packed `IMGFMT_RGB0` (`:45`), with source/destination params plus
  rects wired per frame (`:138-142`). This is the precedent for the §1c
  converter choice (swscale into packed RGB-family output) and for
  nothing else — it renders into libmpv's caller-provided buffers, not
  into an OS window.
- `video/out/vo_gpu_next.c` — the GPU software-upload shape Tier 1
  already mirrors (`host_writable` tex at `:335`, `pl_tex_upload` at
  `:353`; full cites in `docs/14` §2/§6). Relevant here only as the
  contrast: Tier 3 is the path taken when there is no `pl_tex` to
  upload into.
- Colour-metadata handling follows the `docs/14` §2 lifecycle fact
  (identical metadata construction across tiers), not any mpv CPU-
  present path, because no such path exists.

Deliberate divergence from mpv, stated plainly: mpv assumes a GPU (or
at minimum a GL/Vulkan-capable `vo`) for every real output path and
leaves driverless machines to `--vo=null` plus external rendering. Our
Tier 3 goes one step further than mpv by putting pixels in an OS window
with no GPU stack at all. That is product differentiation at the
fallback tier, justified by the runs-anywhere guarantee — and its
correctness burden (converter vectors §5.1, per-backend soaks §5.7) is
ours alone, with no upstream to diff against.
