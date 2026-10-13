# docs/31 — Mobile (Android-first): decode, present, toolchain, product shape

DOCS-ONLY design wave. This file proposes an Android platform phase and
records the approvals it needs. It changes no code, adds no dependency,
and touches no header. Implementation starts only on user approval
(see §6 DECISION REQUESTS).

Pins: Avio `main @ 418c8b5` in this worktree. The brief expected
`3503ff9`, so the tree has moved on since the brief was written. Drift
recorded, not resolved. mpv reference `c3ac7f39514c7f45bc38a18e66887240539ee33c`
(short `c3ac7f3`, verified by `git rev-parse HEAD` on this box).
Installed FFmpeg `7.1.1-dev`
(`/nix/store/jihf202yxyav6hb03n45s725m9n5f0rp-ffmpeg-full-7.1.1-dev`).
There is no Android SDK, no NDK, and no device or emulator on this VM
(§4). Every claim about on-device behavior is marked BOX-GATED.

Reading map for this file: `docs/01-master-plan.md` phases 0 through 6
contain no mobile phase (§1 says where mobile slots in).
`docs/04-decisions.md` 2026-10 ecosystem entry sets the Tier ladder and
rejects wgpu, glow, glutin, and ANGLE (§3 respects all four).
The 2026-10-11 direction entry keeps binding suites out of scope
(§5 holds that fence). `docs/30-hw-decode-apple.md` §3 already surveys
MediaCodec as contrast. This file extends that survey into a plan and
does not repeat its tables. Stances below use the
`docs/25-mpv-lib-vs-player-map.md` convention
(MIRROR, PORT, REF, OUT). `docs/24-dual-mode-design.md` defines Mode A
(embedder owns the device and target) and Mode B (engine owns the
window from a raw handle). On mobile the engine is Mode A into the
app surface, and Mode B exists only through a harness (§5).

iOS delta pointer: iOS needs no separate design file. Decode is
VideoToolbox, already mapped in `docs/30` §1 with the texture-cache
verdict in §2. Present is Metal, already tracked as Phase 3. The one
iOS-only contrast worth keeping here is mpv
`video/out/hwdec/hwdec_ios_gl.m`, which imports through
`CVOpenGLESTextureCacheCreate` (`:99`) behind a current `EAGLContext`
(`:44`). That path is GLES, so it is REF contrast only under our
no-GLES rule, exactly like the Android GLES paths in §3.

---

## 1. Where mobile slots into the roadmap

`docs/01` §7 runs Phase 0 (skeleton) through Phase 6 (API freeze)
across Linux, macOS, and Windows. Mobile appears nowhere in it, and
`docs/05-next-steps.md`, `docs/09-master-plan-status.md`, and
`docs/02-current-state.md` contain zero Android or mobile mentions
(grep-verified on this box). So this file proposes, not records.

Proposal: mobile lands as **Phase 7 — Android**, after Phase 4
(Windows/D3D) and before or beside Phase 6 (API freeze). Rationale:
the C ABI must stay platform-shaped, not Vulkan-shaped (`docs/01`
Phase 3 lesson), and Android exercises the ABI with a second
Vulkan-surface family plus a Surface-backed decoder. Freezing 1.0
before Android would risk a shape that Android then breaks. The
alternative (mobile beside Phase 5 hardening) stays open, but Phase 7
is the recommendation because Phase 4 proves the last desktop
interop row first. Either way the phase number needs a user decision
(§6 D1).

What does NOT change with a mobile phase: the Tier ladder. Tier 0
(HW decode to zero-copy), Tier 1 (HW decode to readback to upload),
Tier 2 (SW decode to upload), and Tier 3 (CPU present) keep their
meanings. Android fills the same ladder with different arms (§2, §3).
Per-codec runtime probing selects the tier, same as desktop.

---

## 2. Decode options

Two candidate paths. The recommendation is the FFmpeg path (§2a).
The NDK-direct path (§2b) stays surveyed but unchosen.

### 2a. FFmpeg `mediacodec` hwcontext (recommended)

This path keeps the ecosystem-entry rule intact: the decode backbone
stays `ffmpeg-sys-next` on every platform. No new decode crate, no
hand-written codec logic.

Installed 7.1 header symbols (all read in full on this box):

| symbol | header | role |
|---|---|---|
| `AV_HWDEVICE_TYPE_MEDIACODEC` | `libavutil/hwcontext.h:38` | device type our future `HwAccelKind::MediaCodec` maps to |
| `AV_PIX_FMT_MEDIACODEC` | `libavutil/pixfmt.h:316` | the `get_format` offer we accept |
| `AVMediaCodecDeviceContext { surface, native_window, create_window }` | `libavutil/hwcontext_mediacodec.h` | device hwctx, Surface-backed by design |
| `AVMediaCodecContext { surface }` | `libavcodec/mediacodec.h` | per-codec Surface binding |
| `av_mediacodec_alloc_context`, `av_mediacodec_default_init`, `av_mediacodec_default_free` | `libavcodec/mediacodec.h` | context lifecycle |
| `AVMediaCodecBuffer`, `av_mediacodec_release_buffer`, `av_mediacodec_render_buffer_at_time` | `libavcodec/mediacodec.h` | output-buffer release and render, with timed-release variant |

The `create_window` field deserves one line: when both `surface` and
`native_window` are NULL the device can create a persistent input
surface itself. That is a fallback for headless encode-style use, not
our path. Our path always receives a real app surface (§5).

mpv oracle (all lines verified against `c3ac7f3` on this box):

- Autoprobe: `video/decode/vd_lavc.c:280` offers `mediacodec` with
  `HWDEC_FLAG_AUTO` and notably no whitelist, while `:289` offers
  `mediacodec-copy` with `AUTO | WHITELIST`. Direct MediaCodec is
  probed but is not `--hwdec=auto` eligible. The copy variant is.
  Contrast with VideoToolbox, which is whitelisted both ways
  (`docs/30` §1a). And `vd_lavc.c:437` names mediacodec as the
  hwaccel that historically output SW surfaces before
  `hw_device_ctx` support, which is the copy-variant rationale.
- Zero-copy hwdec: `video/out/hwdec/hwdec_aimagereader.c` (427 lines).
  It opens `libmediandk.so` with `dlopen` plus per-symbol `dlsym`
  with `RTLD_DEFAULT` fallback (`:110-130`, symbol table `:79-89`),
  builds the FFmpeg device from a JVM surface
  (`create_mediacodec_device_ref`, `:92-105`), creates a 16x16
  `AIMAGE_FORMAT_PRIVATE` reader with
  `AHARDWAREBUFFER_USAGE_GPU_SAMPLED_IMAGE` (`:162-165`), converts
  the reader window to a global surface ref (`:172-184`), and maps
  each frame by releasing the codec buffer with render set
  (`:346`), acquiring the latest image (`:369`), extracting the
  `AHardwareBuffer` (`:379`), and importing it as an EGL image
  (`:395-406`). Unmap destroys the EGL image and deletes the
  `AImage`. Driver registration is
  `ra_hwdec_aimagereader` with `device_type =
  AV_HWDEVICE_TYPE_MEDIACODEC` (`:413-417`), listed in
  `video/out/gpu/hwdec.c:76-77` under `HAVE_ANDROID_MEDIA_NDK`
  (`:39` extern) and compiled when the toolchain provides
  `AIMAGE_FORMAT_PRIVATE` (`meson.build:1418-1424`).
- Embed VO (player side): `video/out/vo_mediacodec_embed.c`
  (128 lines). `create_mediacodec_device_ref` (`:32`) takes the
  surface from `vo->opts->WinID` (`:40-41`), `flip_page` releases
  the buffer with render set (`:75`), `query_format` accepts only
  `IMGFMT_MEDIACODEC` (`:94`). This file is player shell, OUT by
  the `docs/25` row, but its device-from-surface sequence is the
  shape our harness replaces with an `ANativeWindow` pointer (§5).

Avio-side shape (no code in this wave, names only): a
`HwAccelKind::MediaCodec` variant, a `get_format` arm accepting
`AV_PIX_FMT_MEDIACODEC`, a `HwSurfaceHandle::MediaCodec` carrying
the opaque buffer pointer (macOS-gated `VideoToolbox` handle in
`decode/src/hw_frame.rs:37-39` is the pattern to imitate with an
Android gate), and a per-codec Tier 0 to 1 to 2 probe in
`open_video_decoder`, which today probes VAAPI only on Linux.

This-box note: `ffmpeg -decoders` lists zero mediacodec entries and
`ffmpeg -hwaccels` lists `vdpau cuda vaapi drm opencl vulkan` with no
mediacodec. That is expected. MediaCodec exists only in Android
FFmpeg builds. Nothing decode-side is testable here beyond header
symbol presence.

### 2b. NDK `AMediaCodec` direct (surveyed, not recommended)

Going direct means driving `AMediaCodec` from Rust with no FFmpeg in
the loop: configure the codec, dequeue output buffers, and import
the resulting `AHardwareBuffer` ourselves.

mpv record: mpv never does this. Its only NDK touch is the
`libmediandk.so` dlopen table in `hwdec_aimagereader.c:79-89`
plus `AImageReader`/`AHardwareBuffer` orchestration around an
FFmpeg-owned decoder. There is no mpv oracle for direct codec
driving, queue management, or timestamp handling. So a direct path
would be designed from NDK headers and Android docs alone, with no
usage-proven sequence to port.

BOX-GATED, stated plainly because this VM has no NDK and the brief
forbids asserting from memory:

1. The exact `NdkMediaCodec.h` API and `AMediaCodec` lifecycle on a
   real device, including dequeue timeout behavior and output-format
   change handling.
2. The Rust `ndk 0.9.0` plus `ndk-sys 0.6.0` plus `jni 0.22.4` API
   shape as direct engine deps. Those crates sit in the local
   registry cache today only as transitive deps of
   `android-activity 0.6.1` (winit path, §5). Nobody on this box has
   compiled them against an Android target.
3. Whether direct driving beats the FFmpeg path on latency or
   format coverage on any real silicon. No evidence either way.

Recommendation: reject direct driving for v1. It duplicates the
demux-to-clock plumbing FFmpeg already owns, it has no mpv oracle,
and every unknown above needs device time. Revisit only with
measured evidence that the FFmpeg path misses a shipped target
(same bar as the Windows-CUDA gate in `docs/04`).

### 2c. Lib-vs-player ruling (decode)

| mpv path | stance | reason |
|---|---|---|
| `video/decode/vd_lavc.c:280,289,437` autoprobe rows | REF | probing-order facts, not code |
| `video/out/hwdec/hwdec_aimagereader.c` device half (`:92-105`, `:110-184`) | PORT | Surface-to-device sequence the harness plus decode crate reproduce |
| `video/out/hwdec/hwdec_aimagereader.c` mapper half (`:340-406`) | REF | import ends at EGLImage, which our no-GLES rule forbids (§3) |
| `video/out/vo_mediacodec_embed.c`, `video/out/android_common.c` | OUT | player shell (`docs/25` row), JNI plus WinID plus VO driver |
| `video/out/vulkan/context_android.c` surface half (`:45-65`) | PORT | Vulkan surface sequence, §3 |
| `video/out/opengl/context_android.c`, `video/out/hwdec/hwdec_ios_gl.m` | REF | GLES contrast only, never code |

---

## 3. Present options under the no-GLES and no-ANGLE constraint

The ecosystem entry bans `glow`, `glutin`, and `ANGLE` with no raw-GL
path, and rejects wgpu as the core renderer. On Android that ban
bites harder than on desktop, because mpv on Android IS GLES: the
GL context path builds EGL display, context, and surface
(`video/out/opengl/context_android.c:62-69`) and presents with
`eglSwapBuffers` (`:36`), while the zero-copy import path hard-gates
on `ra_is_gl` plus a current EGL context plus
`EGL_ANDROID_image_native_buffer`
(`video/out/hwdec/hwdec_aimagereader.c:132-138`). None of that
transfers. The GLES half of mpv Android is REF at most. Present on
Android therefore means Vulkan, with CPU fallbacks behind it.

### 3a. Vulkan on Android: `ANativeWindow` to `VkSurfaceKHR` (recommended)

mpv oracle, verified lines: `video/out/vulkan/context_android.c`
`android_init` runs `vo_android_init` (`:45`), initializes Vulkan
with `VK_KHR_ANDROID_SURFACE_EXTENSION_NAME` (`:48`), fills
`VkAndroidSurfaceCreateInfoKHR` with `.window =
vo_android_native_window(...)` (`:51-53`), calls
`vkCreateAndroidSurfaceKHR` (`:59`), and brings up the render
context with `VK_PRESENT_MODE_FIFO_KHR` (`:65`). Reconfig reads the
size from `vo_android_surface_size` (`:77`). The window itself comes
from `ANativeWindow_fromSurface` on the JVM surface
(`video/out/android_common.c:51-52`), with getters at `:78` and
`:84-93`. All window-plus-JVM handling is player shell (OUT). The
surface-create sequence is PORT.

Fit assessment from the pinned crate versions (read, not compiled):

- `ash 0.38.0+1.3.281` (pinned in `Cargo.lock`) already ships the
  loader: `src/extensions/khr/android_surface.rs` provides
  `Instance::create_android_surface` taking
  `vk::AndroidSurfaceCreateInfoKHR`, whose `window` field is
  `*mut ANativeWindow` (`src/vk/definitions.rs:8491-8497`). No new
  Vulkan binding is needed for surface creation.
- `raw-window-handle 0.6.2` (pinned) already ships both halves of
  the pair: `AndroidNdkWindowHandle { a_native_window:
  NonNull<c_void> }` (`src/android.rs:49-52`) and
  `AndroidDisplayHandle` (re-exported at `src/lib.rs:47`, carried
  as `RawWindowHandle::AndroidNdk` at `:204`). The boundary rule
  from `docs/24` §3 (FFI surface stays `*mut c_void`, only Rust
  names the platform type) extends to Android with no new rule.
- Gap in our tree: `gpu-vulkan/src/swapchain.rs`
  `VULKAN_WSI_INSTANCE_EXTENSIONS` lists surface, xcb, xlib, and
  wayland only (`:48-52`, pinned by test at `:536-539`), and
  `create_surface_from_window` (`:265`) matches Xcb, Xlib, Wayland,
  and a macOS stub before falling through to
  `unsupported window system combination` (`:334`). The Android arm
  (Android display plus `AndroidNdk` window to
  `create_android_surface` plus `VK_KHR_android_surface` in the WSI
  list) does not exist yet. That arm is ordinary Phase-7 code. It is
  greenfield, not a port, and it needs no new crate.

Zero-copy import honesty: mpv Android import ends at EGLImage, which
is GLES and therefore dead to us. The Vulkan-native equivalent
(`AHardwareBuffer` to `VkImage` through
`VK_ANDROID_external_memory_android_hardware_buffer`) has NO mpv
oracle anywhere in the tree, because mpv Android never touches
Vulkan import. So Tier-0 import on Android is BOX-GATED design work:
sequence, plane layout, and sync need a device plus the Vulkan spec,
not a port. The plan (§6) therefore treats Tier-1 readback-to-upload
as the first Android present target and Tier-0 import as a later
step with its own proof bar. Claiming zero-copy on Android before a
device run would repeat the IOSurface-direct mistake `docs/30` §2
records on Apple. We do not repeat it.

### 3b. Tier-2 SW decode to upload (fallback, recommended as v1 present path)

Once the Vulkan surface exists, Tier-2 is the same shape as desktop:
FFmpeg SW decode, upload through the `gpu-vulkan` path, present to
the Android swapchain. No Android-specific decode work, no import
work. This is the honest v1 target: it proves the surface, the
swapchain, the harness contract, and the clock on a device before
any import work starts.

### 3c. Tier-3 `softbuffer` (no mobile role, stated plainly)

Tier-3 has no Android target. `docs/29-tier3-softbuffer-spike.md`
records that softbuffer backends cover Wayland, X11, Win32, and Web
while Android NDK and WinRT backends are absent (`:61-63`), and that
Tier-3 on mobile is out of scope (`:63`). The reason is structural,
not a version gap: softbuffer writes CPU pixels into window-server
surfaces, while Android presentation flows through `ANativeWindow`
and BufferQueue with no window-server surface of that kind. There is
nothing to fall back TO. On Android the ladder ends at Tier-2, and a
device without Vulkan present support is simply unsupported. Say so
in user docs when Phase 7 lands. Do not file it as future work.

---

## 4. Toolchain and CI

NDK components an implementation wave needs (surveyed from project
docs plus crate metadata, NOT verified on this box — see the honesty
note below):

- Android NDK with the toolchain file for CMake or standalone
  `aarch64-linux-android` clang. Target triple
  `aarch64-linux-android`, API level pinned at implementation time.
  `x86_64-linux-android` emulator ABI stays a CI-only second target.
- `cargo-ndk` as the `cargo build` driver for the Android targets,
  producing a `.so` the harness loads through `System.loadLibrary`
  or the `android-activity` bootstrap.
- `cargo-apk` or equivalent only if the harness needs a full APK.
  Prefer reusing the `android-activity` plus winit harness path the
  tree half-owns (§5) before adding packagers.
- CI: a dedicated Android job that runs `cargo-ndk` checks plus the
  headless test subset on an emulator image, with on-device runs
  manual until a device farm exists. Desktop CI stays unchanged.

Honesty note: this VM tests NONE of the above. There is no SDK
and no NDK on the box (`ANDROID_HOME` and `ANDROID_NDK_HOME` are
empty, no `sdkmanager`, no `ndk-build`, no emulator binary). `rustup`
is absent so no Android target can even be listed, let alone added.
`cargo-ndk` is not installed. The `ndk 0.9.0`, `ndk-sys 0.6.0`, and
`jni 0.22.4` crates in the registry cache arrived only as transitive
deps of `android-activity 0.6.1` and have never been compiled here
against any target. Any statement about NDK versions, `cargo-ndk`
flags, or emulator behavior in a future plan needs a recheck on a
provisioned box. Mark each BOX-GATED at that time.

Procurement implication: Phase 7 needs a Linux box with the NDK plus
either a physical ARM64 device with Vulkan or an emulator image with
SwiftShader Vulkan, plus whoever runs the on-device proof. See §6 D3.

---

## 5. Product-shape ruling: C ABI only, harness through `NativeWindow`

The scope fence from the 2026-10-11 direction entry holds on mobile
with no exception: no Java or Kotlin API surface, no binding suite,
no `android-activity` wrapper shipped as product. The product is the
same stable C ABI in `ffi/include/engine.h`, loaded as a `.so`
through JNI `System.loadLibrary` by code the app owns. Bindings stay
NEVER-scope. A returning Java or Kotlin API needs a `docs/04` entry
first, same as any other rebinding.

What the harness owns (app side, never engine code):

- The `NativeActivity` or JVM activity, the `Surface`, and the
  `ANativeWindow` derived from it. mpv derives the window from a
  JVM surface inside its own code
  (`video/out/android_common.c:51-52`, `misc/jni.h`
  `MP_JNI_GET_ENV` at `android_common.c:41` and
  `hwdec_aimagereader.c` usage). Our engine takes the
  `ANativeWindow` pointer across the C boundary instead, so the JVM
  stays on the harness side. JNI calls inside the engine stay at
  zero by construction.
- The `raw-window-handle` pair (`AndroidDisplayHandle` plus
  `AndroidNdkWindowHandle`), handed to the engine exactly like the
  X11 and Wayland pairs today (`docs/24` §3.2 sequence).
- The event loop and resize flow. `docs/24` §3.4 keeps toolkit loops
  outside the library on desktop. Same on mobile: geometry crosses
  as width plus height, never as a callback.

Mode mapping (`docs/24` §0 terms): mobile is Mode A. The app owns
the device and the surface, and the engine hands back one native
texture per acquired frame or presents into the app swapchain. Mode B
(engine-owned window from a raw handle) exists on mobile only
through a test harness, never as product behavior, because an
`ANativeWindow` always belongs to an app.

Harness reuse note: the tree half-owns the harness path already.
`ffi/Cargo.toml:76-78` carries `winit 0.30` as a dev-dependency with
the comment that winit never enters the library, and `Cargo.lock`
pins `winit 0.30.13` with `android-activity 0.6.1`. So a
`NativeActivity`-backed test harness follows existing precedent. But
it is precedent, not proof: nobody has run it, and its Android
behavior is BOX-GATED like everything else here.

Audio note (one paragraph, no design): Android audio (AAudio or
OpenSL ES) follows the same rule as every other backend. The engine
exposes it through the C ABI behind the `AudioBackend` trait shape.
`cpal` interim coverage on Android is unproven on this box. Native
audio backend selection is Phase-7 detail, not a decision for this
file.

---

## 6. Phased plan plus DECISION REQUESTS

Proposed Phase-7 steps, each sized like a desktop slice. Steps run in
order. Later steps need their step plus all approvals below.

- M1: Toolchain plus harness. Provision the NDK box, add the
  Android target, stand up a `NativeActivity` harness that lends an
  `ANativeWindow` pair, and prove Tier-2 SW decode to a Vulkan
  surface with a PNG artifact. Needs D1, D2, D3.
- M2: FFmpeg mediacodec decode. `HwAccelKind::MediaCodec`, the
  `get_format` arm, the surface handle, per-codec probing. Headless
  device test: surfaces negotiate, frames flow. Needs D1, D4.
- M3: Tier-1 readback plus upload on device. Pixel-compare against
  Tier-2 within tolerance, stall bound recorded. Needs D1.
- M4: Tier-0 `AHardwareBuffer` import design plus proof. Sequence
  from the Vulkan spec with validation layers on, profiler evidence
  for the zero-copy claim, same bar as the desktop test-against
  policy. Needs D1.
- M5: Lifecycle hardening. Pause plus resume, surface destroy and
  recreate, rotation, format change mid-stream. Needs D1.
- M6: Docs plus ABI review. Android findings folded into
  `docs/02`, `docs/09`, and the Phase-6 freeze decision. Needs D1.

### DECISION REQUESTS

The user approves or rejects each item by number. Silence on any
item blocks the steps that need it. No implementation starts on an
unapproved item.

- **D1 — Platform adoption.** Adopt Android as Phase 7 (product
  surface: C ABI `.so`, Tier ladder ending at Tier-2 fallback per
  §3c, no Java or Kotlin API). Rejecting D1 shelves this whole file
  with no further work.
- **D2 — NDK toolchain.** Approve provisioning the NDK, the
  `aarch64-linux-android` target, and `cargo-ndk` as a build
  driver. New tool, new target triple: root `AGENTS.md` ask-first
  rule applies, hence this item.
- **D3 — Device and box procurement.** Approve a provisioned NDK
  box plus a Vulkan-capable ARM64 device (or SwiftShader emulator
  image) plus whoever runs on-device proof. Without D3 every step
  above is design-only and M1 cannot start.
- **D4 — New crate deps.** Approve `ndk` plus `jni` (and
  `ndk-sys` as needed) as DIRECT engine or harness deps at
  implementation time, with versions pinned then, not now. Root
  `AGENTS.md` ask-first rule applies to new dependencies, hence
  this item. Note: their presence in `Cargo.lock` today is
  transitive only (via `android-activity`), which grants nothing.
- **D5 — Phase number.** Decide Phase 7 after Phase 4, or place
  mobile beside Phase 5 hardening instead. Default on approval of
  D1 without D5 is Phase 7 as written.

---

## 7. What only a device can prove

Numbered so a future device session can close each item. Nothing
here is asserted. Each needs the artifact named beside it.

1. `AVMediaCodecDeviceContext.surface` plus `native_window`
   handshake against a real app surface (artifact: negotiated
   device plus first decoded frame).
2. `AV_PIX_FMT_MEDIACODEC` `get_format` offer and accept on real
   silicon (artifact: per-codec probe log).
3. `av_mediacodec_release_buffer` with render set against an
   `AImageReader` window (artifact: acquired `AImage` per frame).
4. `vkCreateAndroidSurfaceKHR` from the harness `ANativeWindow`
   plus FIFO present (artifact: Tier-2 PNG on device).
5. `AHardwareBuffer` to `VkImage` import sequence plus sync
   (artifact: validation-layers log plus profiler zero-copy
   evidence).
6. `ndk` plus `jni` direct-dep compile against the Android target
   (artifact: green `cargo-ndk` check).
7. `ANativeWindow` lifecycle: destroy, recreate, rotation, format
   change (artifact: soak log with no leak).
8. `AIMAGE_FORMAT_PRIVATE` availability and reader behavior on the
   target API level (artifact: `meson.build`-style feature probe
   result recorded in-repo).

## 8. Evidence log

- `git -C ../mpv rev-parse HEAD` gives
  `c3ac7f39514c7f45bc38a18e66887240539ee33c`. Matches the brief.
- `git rev-parse HEAD` (avio worktree base) gives `418c8b5`, not
  the brief-expected `3503ff9`. Drift recorded in the pins above.
- mpv greps: `aimagereader` dlopen plus device plus map sequence
  at the `:79-184`, `:210-256`, `:343-406`, `:413-417` lines cited.
  `vo_mediacodec_embed.c` 128 lines with device ref at `:32-56`
  and release at `:75`. Autoprobe at `vd_lavc.c:280,289,437`.
  Registration at `video/out/gpu/hwdec.c:39,76-77`. Android
  feature gate at `meson.build:493-499,1418-1424`. Vulkan Android
  surface at `video/out/vulkan/context_android.c:45-65,77-81`.
  Window plumbing at `video/out/android_common.c:32,51-52,78,84-93`.
  EGL Android context at `video/out/opengl/context_android.c:36,62-69`.
  iOS GLES cache at `video/out/hwdec/hwdec_ios_gl.m:44,99`.
- FFmpeg 7.1.1-dev headers read in full
  (`hwcontext_mediacodec.h`, `libavcodec/mediacodec.h`). Enum
  lines `hwcontext.h:38` and `pixfmt.h:316` by grep.
- Avio cites re-read on this worktree: `swapchain.rs:48-52`
  (WSI list, no Android), `:265-334` (surface match, Android
  falls through), `:536-539` (WSI test pins the gap).
  `ffi/Cargo.toml:76-78` (winit dev-dep only).
  `docs/29:61-63` (no Android softbuffer backend).
  `Cargo.lock` pins read directly: `ash 0.38.0+1.3.281`,
  `raw-window-handle 0.6.2`, `winit 0.30.13`,
  `android-activity 0.6.1`, `ndk 0.9.0`, `ndk-sys 0.6.0`,
  `jni 0.22.4`, `softbuffer 0.4.8`.
- Pinned-crate sources read directly: `ash`
  `src/extensions/khr/android_surface.rs`
  (`create_android_surface`) plus `src/vk/definitions.rs:8491-8497`
  (`AndroidSurfaceCreateInfoKHR.window`). `raw-window-handle`
  `src/android.rs:49-52` (`a_native_window`) plus
  `src/lib.rs:47,204` (re-export and enum variant).
- Mobile mentions in `docs/02`, `docs/05`, `docs/09`: none
  (grep-verified). `ffmpeg -decoders` mediacodec count: 0.
  `ANDROID_HOME` plus `ANDROID_NDK_HOME`: empty. `rustup`:
  absent.
- NOT run: any `cargo` build or check (docs-only wave, and no
  Android target exists here). `ste-lint` verdict reported below,
  per brief, as report-only.
- `git status` lists exactly this one new file. Commit lands on
  `agent/mobile-design`, never `main`.
