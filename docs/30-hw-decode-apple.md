# docs/30 — HW decode on Apple (+ mobile contrast): VideoToolbox, MediaCodec, MMAL

DOCS-ONLY research wave. No code conclusions beyond what is cited; every
path/symbol carries a `file:line` verified by grep on this box.

Pins: Avio `main @ 0a55177` (clean); mpv reference
`c3ac7f39514c7f45bc38a18e66887240539ee33c` (short `c3ac7f3` — matches the
brief); installed FFmpeg `7.1.1-dev`
(`/nix/store/jihf202yxyav6hb03n45s725m9n5f0rp-ffmpeg-full-7.1.1-dev`).

Scope: Apple + mobile-contrast only. The FFmpeg framework core
(`av_hwframe_transfer_data`, `av_hwdevice_ctx_*`, `AVHWFramesContext`
pool mechanics) belongs to the Linux agent — see `docs/30-hw-decode-linux.md`
(sibling; this file does not duplicate it). Stances use the
`docs/25-mpv-lib-vs-player-map.md` convention (MIRROR/PORT/REF/OUT), and the
mpv-model tables imitate the shape of `docs/10-subtitle-design.md` §2
(piece | file | role, then lifecycle facts).

Headline answers:

1. mpv's shipped Metal import path is the **`CVMetalTextureCache` variant**
   (`hwdec_vt_pl.m`), not IOSurface-direct. It never calls
   `CVPixelBufferGetIOSurface` and never locks the pixel buffer.
2. IOSurface-direct (`CVPixelBufferGetIOSurface` → texture) is real mpv code
   but lives on the **legacy OpenGL path** (`hwdec_mac_gl.c:92`), not Metal.
3. Our interop row's doc comment (`IOSurface` → `MTLTexture` via
   `newTextureWithDescriptor:iosurface:plane:`) therefore describes **neither**
   shipped path exactly — verdict and fix in §2.
4. The Apple lock/base-address contract is a **Tier-1 (CPU-readback)**
   mechanism only. mpv never uses it on the VT row (grep-empty); it comes
   from Apple's CoreVideo contract, which this Linux box cannot verify
   first-hand (no Apple SDK) — box-gated (§7).

---

## 1. VideoToolbox (macOS)

### 1a. mpv side — decode selection + hwdec files

Decode selection is FFmpeg-driven, not hwdec-driven. mpv's autoprobe table
(`video/decode/vd_lavc.c:281,290`):

| entry | flags | meaning |
|---|---|---|
| `videotoolbox` (`vd_lavc.c:281`) | `HWDEC_FLAG_AUTO \| HWDEC_FLAG_WHITELIST` | zero-copy VT is probed automatically and is `--hwdec=auto` eligible |
| `videotoolbox-copy` (`vd_lavc.c:290`) | `AUTO \| WHITELIST` | copy variant, same eligibility |
| ordering (`vd_lavc.c:294-312` `hwdec_compare`) | non-copy before copy | `--hwdec=auto` takes the zero-copy arm first |

The hwdec (mapping) half — the mpv model, in `docs/10` §2 shape:

| piece | file | role |
|---|---|---|
| `ra_hwdec_videotoolbox` driver | `video/out/hwdec/hwdec_vt.c:128-140` | orchestration only: `init` picks an interop flavor, creates the FFmpeg device (`av_hwdevice_ctx_create`, `:69`), mapper vtable dispatches to `interop_map/unmap` |
| flavor table | `video/out/hwdec/hwdec_vt.c:39-47` | tries `vt_gl_init` (GL, `:41`), then `vt_pl_init` (placebo/Metal, `:44`); fails closed when neither applies (`:58-61` "only works with OpenGL or Vulkan backends") |
| device type | `video/out/hwdec/hwdec_vt.c:131-132` | `imgfmts = {IMGFMT_VIDEOTOOLBOX}`, `device_type = AV_HWDEVICE_TYPE_VIDEOTOOLBOX` |
| generic re-description | `video/out/hwdec/hwdec_vt.c:101-103` | `dst_params.imgfmt = src_params.hw_subfmt` — the SW-visible format comes from FFmpeg's sub-format, no VT-specific color handling here |
| Metal flavor (SHIPPED) | `video/out/hwdec/hwdec_vt_pl.m` (312 lines) | `CVMetalTextureCache` per-plane import into libplacebo (`PL_HANDLE_MTL_TEX`); full stage walk in §2 |
| legacy GL flavor | `video/out/hwdec/hwdec_mac_gl.c` | IOSurface → `CGLTexImageIOSurface2D` (`:92`, `:114`); the ONLY shipped path that calls `CVPixelBufferGetIOSurface` |
| GLES flavor (iOS) | `video/out/hwdec/hwdec_ios_gl.m` | `CVOpenGLESTextureCache` (`:99`); mobile, not macOS |
| shared shapes | `video/out/hwdec/hwdec_vt.h` | `priv_owner` (flavor function pointers), `priv` (`mtl_texture_cache`, `mtl_planes[]`), `vt_gl_init` / `vt_pl_init` decls |
| driver registration | `video/out/gpu/hwdec.c:29`, `:60-61` | extern + list entry, gated on `HAVE_VIDEOTOOLBOX_GL || HAVE_IOS_GL || HAVE_VIDEOTOOLBOX_PL` |
| build flags | `meson.build:1549-1568` | `videotoolbox-gl` needs `gl-cocoa` or `ios-gl`; `videotoolbox-pl` needs `vulkan` + CoreVideo; `hwdec_vt.c` compiles when any of the three flavors is on |

Key lifecycle facts the design must mirror:

- **One texture cache per mapper, created from the densest device.**
  `mapper_init` re-uses the Vulkan-exported `MTLDevice` via
  `vkExportMetalObjectsEXT` when present (`hwdec_vt_pl.m:85-112`), else
  `MTLCreateSystemDefaultDevice()` (`:115`) — one device, one queue.
  `CVMetalTextureCacheCreate` once at init (`:118-123`); device released
  right after (`:125`).
- **Per frame, per plane, no lock.** `mapper_map` retains the
  `CVPixelBuffer` from `planes[3]` (`:220`), asserts plane coverage
  (`:225`), sizes each plane from `GetWidth/HeightOfPlane` (`:238-239`),
  instantiates via `CVMetalTextureCacheCreateTextureFromImage` (`:241-250`),
  and wraps `CVMetalTextureGetTexture` (`:266`) as `PL_HANDLE_MTL_TEX`
  (`:263`). There is NO `CVPixelBufferLockBaseAddress` anywhere on this
  path (grep §2).
- **Format gate is UNORM-only.** `mapper_init` rejects non-`RA_CTYPE_UNORM`
  planes (`:78-83`); the video rows of `mtl_fmts[]` (`:150-199`) are
  NV12 → `R8Unorm` + `RG8Unorm`, P010 → `R16Unorm` + `RG16Unorm`
  (`:162-165`).
- **Unmap releases + flushes.** Plane refs released, `ra_tex` freed,
  `CVMetalTextureCacheFlush(cache, 0)` (`:139-147`).

Lib-vs-player ruling (`docs/25` convention):

| mpv path | stance | reason |
|---|---|---|
| `video/out/hwdec/hwdec_vt.c` (orchestration) | PORT | engine-side sequence (flavor pick → device → mapper); cite `file:line` |
| `video/out/hwdec/hwdec_vt_pl.m` (cache sequence) | PORT | THE Metal import oracle; rewrite in Rust, never compile ObjC |
| `video/out/hwdec/hwdec_vt.h` (`priv`/`priv_owner` shapes) | REF | lifetime/ownership facts (cache owned by device wrapper, per-plane retain rule) |
| `video/out/hwdec/hwdec_mac_gl.c`, `hwdec_ios_gl.m` | REF | contrast only (where IOSurface-direct actually ships; GLES mobile shape) |
| `video/out/mac/`, `cocoa_*`, `mac_common.swift` | OUT | player shell (`docs/25`: "Platform shells of a player") — Metal backend is ours separately |
| `video/decode/vd_lavc.c` autoprobe row | REF | probing-order facts, not code |

### 1b. FFmpeg / OS side — installed 7.1 symbols + the lock contract

All paths below are in
`/nix/store/jihf202yxyav6hb03n45s725m9n5f0rp-ffmpeg-full-7.1.1-dev/include/`.

Device + pixel-format plumbing (FFmpeg owns it; we only call/select):

| symbol | header | role |
|---|---|---|
| `AV_HWDEVICE_TYPE_VIDEOTOOLBOX` | `libavutil/hwcontext.h:34` | enum value our `HwAccelKind::VideoToolbox` maps to |
| `AV_PIX_FMT_VIDEOTOOLBOX` | `libavutil/pixfmt.h:305` | the `get_format` offer we accept; `data[3]` carries the `CVPixelBufferRef` |
| `AVVTFramesContext { color_range }` | `libavutil/hwcontext_videotoolbox.h` | the ONLY VT-specific frames-context field; `AVHWDeviceContext.hwctx` is always NULL (stated in the header's own doc comment) |
| `av_map_videotoolbox_format_to_pixfmt` / `…_from_pixfmt` / `…_from_pixfmt2` | same header | CV OSType ↔ `AVPixelFormat` maps (our `420v`/`x420` gate literals must agree with these) |
| `av_map_videotoolbox_chroma_loc_from_av`, `…_color_matrix_from_av`, `…_color_primaries_from_av`, `…_color_trc_from_av` | same header | HDR/color attachment vocabulary (see §5) |
| `av_vt_pixbuf_set_attachments(log_ctx, pixbuf, frame)` | same header | stamps CV attachments from `AVFrame` metadata; *unsets* unmatched properties (call-then-override order) |
| `AVVideotoolboxContext` | `libavcodec/videotoolbox.h:57` | per-codec VT context (decode side) |

The Apple lock/base-address contract — whose header states it:

- **Apple states it** in `CoreVideo/CVPixelBuffer.h`
  (`CVPixelBufferLockBaseAddress` / `…Unlock…` /
  `GetBaseAddressOfPlane` / `GetBytesPerRowOfPlane`, `kCVPixelBufferLock_ReadOnly`).
  This Linux box has no Apple SDK, so the header itself is **not verifiable
  here** — recorded as box-gated (§7), not as fact-checked.
- **Our tree pins the contract second-hand** (machine-translated Apple
  headers + Apple docs, per the module's own citations) in
  `interop/src/macos_videotoolbox_metal.rs:357-414` (`cv_ffi`): lock/unlock
  decls (`:380-385`), `KCV_PIXEL_BUFFER_LOCK_READ_ONLY = 0x1` (`:374`) passed
  to BOTH lock and unlock (`:465-470`, `LockGuard :417-432`), gate-before-lock
  via `GetPixelFormatType` (`:458`), plane queries (`:480-498`). The
  `objc2-core-video 0.3.2` OSType spellings are pinned by test
  (`:579-594`).
- **mpv is NOT the source** for this contract: `LockBaseAddress` /
  `GetBaseAddress` grep **empty** across `video/out/hwdec/` (verified).
  mpv never does CPU readback on the VT row. Per the root rule (headers say
  legal, usage says correct): the lock sequence is correct because Apple's
  API contract says so, and our Tier-1 arm is the only consumer — it must
  never be presented as "the mpv pattern" the way the D3D11 staging arm is.

### 1c. Avio side — negotiation arms, import stub + lock-arm status, skeleton

Negotiation (decode side, all on `main`):

| stage | Avio location | status |
|---|---|---|
| kind | `decode/src/lib.rs:112-113` (`HwAccelKind::VideoToolbox`), `:125` display `"videotoolbox"` | landed |
| device | `decode/src/hw_accel.rs:252` → `AV_HWDEVICE_TYPE_VIDEOTOOLBOX`; doc table `:11` | landed (generic create; VT needs no refine — matches mpv registering none) |
| `get_format` | `decode/src/decoder.rs:609-641` (`get_format_videotoolbox`), wired at `:659`; shape comment `:436-443` (mpv `init_generic_hwaccel`, `vd_lavc.c:975-1050`) | landed, headless-tested (`:2221-2239`: not-offered and offered-without-device both fall back loud) |
| extraction | `decode/src/decoder.rs:1269-1289` (`data[3]` → `HwSurfaceHandle::VideoToolbox`, macOS-gated; null fails closed; non-macOS fails closed) | landed; cites mpv `hwdec_vt_pl.m:220` |
| handle | `decode/src/hw_frame.rs:37-39` (`VideoToolbox { cv_pixel_buffer }`, `target_os = "macos"` only) | landed |

Render (all macOS-gated, COMPILE-UNVERIFIABLE on this VM — stated at each site):

| stage | Avio location | status |
|---|---|---|
| dispatch | `ffi/src/playback.rs:445-450` (VideoToolbox → `render_videotoolbox`) | landed (`agent/tier1-wiring`) |
| device slot | `ffi/src/playback.rs:358-359` (`metal_device: Option<MetalDevice>`), `attach_metal_device` `:398-401` | landed; stays `None` until `engine_metal_wrap_device` spawn wiring lands — VT frames fail clean, never silent |
| Tier-0 import | `interop/src/macos_videotoolbox_metal.rs:49-81` (`import_videotoolbox_to_metal`) | **STUB**: TODO(Phase 3), returns `NotBuilt`. Doc comment `:1-12` describes IOSurface-direct — see verdict §2 |
| Tier-1 readback | same file: gate `:124-145`, dims `:148-155`, pure assembly `:225-282`, seam `:303-327`, real `CoreVideoLock` `:443-536`, feature-gated entry `:338-341` / stub `:344-350` | **LANDED** (logic + headless seam tests `:553-918`; real lock HW-gated, `#[ignore]` `:916-918`) |
| Tier-1 upload | `ffi/src/playback.rs:774-810` doc + `render_videotoolbox` `:811-850` | **GAP (explicit)**: successful readback ends in a clean `InteropError` (`:839`) — Metal `newBufferWithBytes`+blit helper does not exist yet (`docs/14` §9 step 6) |
| probing | `ffi/src/lib.rs` | **ABSENT for VT**: grep for videotoolbox is empty — `open_video_decoder` probes VAAPI-only on Linux; per-codec Tier 0→1→2 for VT is Phase-3 work |
| Metal backend | `gpu-metal/src/device.rs` (Phase-3 plan `:33-118`), `METAL_REQUIRED_IMPORT_PIXEL_FORMATS` `:143-144`, deferred `metal_requirements` `:155-162`, `create` `:175` / `wrap` `:211` stubs | skeleton; `metal` feature = `objc2 0.6.4` + `objc2-metal 0.3.2` + `objc2-foundation 0.3.2` (workspace `Cargo.toml:56-58`) |

Row wiring: `interop/src/lib.rs:12` (matrix row), `:45-46` (macOS gate),
`:68-69` (`InteropError::IoSurface`); feature
`macos-videotoolbox-metal = [engine-gpu-metal/metal, engine-decode/ffmpeg]`
(`interop/Cargo.toml:45-48`).

---

## 2. VERDICT: IOSurface-direct vs texture-cache on the Metal path

Question: our interop row says `CVPixelBuffer → IOSurface → MTLTexture`
(`interop/src/lib.rs:12`, `macos_videotoolbox_metal.rs:1-12`, `ffi/src/playback.rs:774-776`,
`docs/09:46`, `gpu-metal/AGENTS.md` "Cleanest interop story (IOSurface)");
mpv's Metal file is a texture-cache path. Which is shipped, and what stands?

Grep record (mpv @ `c3ac7f3`):

| grep | result |
|---|---|
| `IOSurface\|GetIOSurface\|newTextureWithDescriptor` in `hwdec_vt.c` + `hwdec_vt_pl.m` + `hwdec_vt.h` | **NO MATCH** (verified) |
| `LockBaseAddress\|GetBaseAddress` in `video/out/hwdec/` | **NO MATCH** (verified) |
| `CVMetalTextureCache\|CVMetalTextureGetTexture` in `hwdec_vt_pl.m` | `:118` create, `:147` flush, `:241` create-from-image, `:266` get-texture (verified) |
| `CVPixelBufferGetIOSurface` in `hwdec_mac_gl.c` | `:92` (+ `CGLTexImageIOSurface2D` `:114`, `vt_gl_init` `:158`) — legacy GL flavor (verified) |

**Verdict: the texture-cache variant is the shipped Metal path; the
IOSurface-direct description of our Metal row is wrong and must be
reconciled on the Mac box before hardware runs.** Concretely:

- SHIPPED (Metal): `CVMetalTextureCacheCreate` → per-plane
  `CVMetalTextureCacheCreateTextureFromImage` → `CVMetalTextureGetTexture`
  → `PL_HANDLE_MTL_TEX` (`hwdec_vt_pl.m:118,241,266,263`). No `GetIOSurface`.
  No lock. Avio must PORT this sequence (it is the proven one).
- SHIPPED (legacy GL only): `CVPixelBufferGetIOSurface` (`hwdec_mac_gl.c:92`).
  This is where the IOSurface vocabulary in our tree most plausibly leaked
  from — right API family, wrong backend generation. It is REF contrast, not
  the Metal plan.
- Our `newTextureWithDescriptor:iosurface:plane:` doc: the selector is a real
  `objc2-metal` API (audited in `gpu-metal/src/device.rs:15-18`) and
  `CVPixelBufferGetIOSurface` is a real CoreVideo C function — but their
  *composition* as the Tier-0 path is proven nowhere in mpv. It stays a
  hypothesis until a Mac box proves it independently; it must not be the
  default plan.

Required follow-ups (Mac box, Phase 3 — not this wave):

1. Rewrite the Tier-0 doc comments (`macos_videotoolbox_metal.rs:1-12`,
   `interop/src/lib.rs:12`, `playback.rs:774-776`) to the texture-cache
   sequence with `hwdec_vt_pl.m` cites; implement the import arm against it.
2. Retire or re-scope the IOSurface-direct composition (separate proof or
   delete). `docs/09:46` ("CVPixelBuffer→IOSurface→MTLTexture … PARTIAL")
   and `gpu-metal/AGENTS.md` ("Cleanest interop story (IOSurface)") repeat
   the stale description and need the same correction — flagged here, not
   edited (this wave writes one file only).
3. The metal3-prep reconcile flag (`gpu-metal/src/device.rs:73-80`,
   `docs/02:391-394`) is hereby resolved as a *decision*: texture-cache
   first, IOSurface-direct only with its own proof. What remains is the
   code + doc work above, not further investigation.

---

## 3. MediaCodec / Android — contrast only (mpv status; Avio has no mobile phase)

mpv status (grep-verified, @ `c3ac7f3`):

| piece | file | role |
|---|---|---|
| autoprobe | `video/decode/vd_lavc.c:280` (`mediacodec`, `HWDEC_FLAG_AUTO` — notably NO whitelist) and `:289` (`mediacodec-copy`, `AUTO \| WHITELIST`) | direct MediaCodec is probed but not `--hwdec=auto` eligible; the copy variant is. Contrast with VT (`:281`, whitelisted both ways) |
| decode-side note | `video/decode/vd_lavc.c:437` | mediacodec named as the hwaccel that outputs SW surfaces before `hw_device_ctx` support — the "copy-variant" rationale in one line |
| zero-copy hwdec | `video/out/hwdec/hwdec_aimagereader.c` (427 lines) | `AImageReader` → `AImage` → `AHardwareBuffer` → EGLImage import; `libmediandk.so` dlopen'd with per-symbol resolve (`:108-130` `load_lib_functions`, symbol table `:79-89`); device ref via `AV_HWDEVICE_TYPE_MEDIACODEC` + `surface` (`:92-105`) |
| player VO | `video/out/vo_mediacodec_embed.c` (128 lines) | embed path: device ref from `vo->opts->WinID` as surface (`:36-50`); VO = player side |
| registration | `video/out/gpu/hwdec.c:39` (extern), `:76-77` (list, gated `HAVE_ANDROID_MEDIA_NDK`) | |
| build | `meson.build:499` (`vo_mediacodec_embed.c` in Android sources), `:1418-1421` (`android-media-ndk` feature) | |

FFmpeg 7.1 side (installed dev headers):

| symbol | header | role |
|---|---|---|
| `AV_HWDEVICE_TYPE_MEDIACODEC` | `libavutil/hwcontext.h:38` | device type |
| `AV_PIX_FMT_MEDIACODEC` | `libavutil/pixfmt.h:316` | HW pixfmt |
| `AVMediaCodecDeviceContext { surface, native_window, create_window }` | `libavutil/hwcontext_mediacodec.h` | device hwctx — Surface-backed by design |
| `AVMediaCodecContext { surface }`, `av_mediacodec_alloc_context`, `av_mediacodec_default_init` | `libavcodec/mediacodec.h` | per-codec Surface binding |

Lib-vs-player ruling: `hwdec_aimagereader.c` would be PORT *if* Avio had an
Android phase; `vo_mediacodec_embed.c` + `video/out/android_common.c` are OUT
(player shell, `docs/25` row). There is no `video/out/android/mediacodec`
Metal-equivalent — the Android zero-copy story ends at EGLImage, which is
exactly why it does not transfer to our libplacebo-Metal future.

Why Avio has no mobile phase (short, per brief): the product is a desktop
libmpv-style library (Linux/Windows/macOS, `docs/01` §5 matrix has no
mobile row); MediaCodec needs a JVM `Surface`/`ANativeWindow` embedder
contract plus NDK symbol loading that has no desktop analogue; MMAL (below)
is already dead upstream. No Avio code references MediaCodec (no `decode/`
variant, no interop row, no `HwAccelKind`) — nothing to port,
nothing to stub.

## 4. MMAL / Raspberry Pi — contrast only (one section)

Status: effectively dead upstream. The entire mpv footprint is one enum
value — `IMGFMT_MMAL` (`video/img_format.h:277`, "MMAL_BUFFER_HEADER_T").
No hwdec driver (`video/out/hwdec/` has no mmal file), no `meson.build`
option, no `vd_lavc.c` entry (grep all empty — verified). Ruling: OUT
without further thought; no Avio analogue exists or is wanted. (The Pi
story moved to DRM-PRIME/V4L2-request, which is the Linux agent's territory.)

## 5. VideoToolbox HDR / metadata path

- **mpv: no VT-specific HDR path.** `hwdec_vt.c` / `hwdec_vt_pl.m` contain
  zero HDR/metadata/color handling (grep for
  `hdr|metadata|color|primaries|transfer|matrix|dovi` in both files: only
  the generic `dst_params` re-description `:101-103` / `:64-66`). Color
  flows through the generic `mapper->src_params` → libplacebo pipeline
  (`vo_gpu_next.c` color options `:166-244`, overlay `:384-398`) identically
  for mapped and software frames — the same tier-independence our `docs/14`
  §2 lifecycle fact mirrors.
- **FFmpeg 7.1: the vocabulary is real.** `AVVTFramesContext.color_range`
  + the four `av_map_videotoolbox_color_{matrix,primaries,trc}_from_av` /
  `chroma_loc` converters + `av_vt_pixbuf_set_attachments` (all in
  `libavutil/hwcontext_videotoolbox.h`, §1b). These matter at *attachment*
  time (decode/surface creation), not at import time — our Tier-0 arm takes
  planes as sized, and `ColorMetadata` crosses tiers untouched
  (`decode/src/hw_frame.rs`, `docs/14` §2).
- **Avio implication:** no HDR-specific import work. The 10-bit path is the
  P010 gate (`420v`→NV12, `x420`→P010 in `macos_videotoolbox_metal.rs:124-145`)
  plus the `R16Unorm`/`RG16Unorm` import formats
  (`gpu-metal/src/device.rs:143-144`, mpv `:164-165`); tone mapping stays
  libplacebo's job. HDR10 end-to-end proof is a Mac-box pixel-compare
  (§7), not a design gap.

---

## 6. Avio gap / Phase-3 table

Ordered; each row is one Mac-box work item. Nothing here changes `engine.h`
(Tier work is internal, `docs/14` §9).

| # | item | lands in | proof |
|---|---|---|---|
| 1 | Texture-cache Tier-0 import arm (rewrite `:49-81` stub to the §2 sequence: export-or-create device → `CVMetalTextureCacheCreate` → per-plane create-from-image → wrap; fix the IOSurface doc comments at `:1-12`, `lib.rs:12`, `playback.rs:774-776`) | `interop/src/macos_videotoolbox_metal.rs` | Mac compile + H.264 still-image import → `MTLTexture`, PNG artifact |
| 2 | `objc2-quartz-core` dependency (for `CAMetalLayer`) | `gpu-metal/Cargo.toml` + workspace | **ask-first** (root `AGENTS.md`; flagged `docs/02:393`, `device.rs:22-26`); darwin check green |
| 3 | `metal_requirements` numerics (pin `MTLPixelFormat` values vs `objc2-metal` 0.3.2 `MTLPixelFormat.rs`, lift out of `Deferred`) | `gpu-metal/src/device.rs:155-162` | Mac-box test |
| 4 | `MetalDevice::create/wrap` live arms (`MTLCreateSystemDefaultDevice` + retain rule, single queue) | `gpu-metal/src/device.rs:175,211` | Mac-box test; no-teardown Drop per D3D11 `adopt_device` analogue |
| 5 | Tier-1 Metal upload helper (`newBufferWithBytes` + blit; closes the `playback.rs:839` fail-clean gap) | `interop` Metal row (`docs/14` §9 step 6) | §10.9 pixel-compare Tier-1 vs Tier-0 (8-bit tolerance), stall bound |
| 6 | Per-codec Tier 0→1→2 probing for VT in `open_video_decoder` (today VT-absent: `ffi/src/lib.rs` grep empty) + `engine_metal_wrap_device` spawn wiring (`attach_metal_device`, `playback.rs:398-401`) | `ffi/` | macOS CI `cargo check -p engine-ffi` + `videotoolbox_*` tests (`playback.rs:2210+`) |
| 7 | `CVPixelBuffer.h` first-hand audit (lock symmetry, `ReadOnly` on unlock, plane-count/biplanar guarantees) + OSType cross-check vs `av_map_videotoolbox_*` | this doc's §1b | Mac-box note; `leaks`-clean 10k-frame lock/unlock loop |
| 8 | Present via `CAMetalLayer` (`nextDrawable` → render → `presentDrawable:` on the shared queue; `drawableSize` owned by engine, `context_mac.m:113-134` oracle) | `gpu-metal` | on-screen proof, PNG + transcript (`docs/19` §2 pattern) |

Stale-description clean-up bundled with row 1: `docs/09:46`, `gpu-metal/AGENTS.md`
"(IOSurface)", and the `interop/src/lib.rs:12` matrix row.

## 7. Box-gated unknowns (need a Mac box; honestly unverifiable here)

1. `CoreVideo/CVPixelBuffer.h` lock contract first-hand (this box: no Apple
   SDK; §1b is second-hand pinning).
2. `CVMetalTextureCache*` link + runtime behavior (Linux links nothing;
   `macos-videotoolbox-metal` feature never compiles here — `target_os`
   gates in `interop/src/lib.rs:45-46`, `decoder.rs:1270/1282`,
   `playback.rs:358/811`).
3. `objc2-metal 0.3.2` numeric `MTLPixelFormat` values + `drawableSize`
   ownership (deferred by design, `device.rs:130-132`).
4. `engine_metal_wrap_device` FFI shape (Mode-A owner; `wrap` backend stub
   exists, wiring does not).
5. Pixel proofs: Tier-0 import, Tier-1-vs-Tier-0 compare incl. P010 HDR
   clip, `CAMetalLayer` present, lock/unlock leak loop (all named in the
   `#[ignore]` test at `macos_videotoolbox_metal.rs:916-918`).
6. Whether `CVPixelBufferGetIOSurface`-backed `MTLTexture`s are even
   realloc-safe for decode pools (the hypothesis dies here if the cache
   path covers everything — likely).

## 8. Verify log

- `git -C ../mpv rev-parse HEAD` → `c3ac7f39514c7f45bc38a18e66887240539ee33c` ✓
- `git rev-parse HEAD` (avio) → `0a55177` ✓
- mpv greps: IOSurface-in-VT-metal = empty; Lock-in-hwdec = empty;
  cache symbols at `hwdec_vt_pl.m:118,147,241,266`; `GetIOSurface` at
  `hwdec_mac_gl.c:92`; autoprobe at `vd_lavc.c:280-281,289-290`;
  `aimagereader` at `hwdec.c:39,76-77`; `vo_mediacodec_embed.c` 128 lines;
  `IMGFMT_MMAL` at `img_format.h:277` ✓
- FFmpeg 7.1.1-dev headers read in full (`hwcontext_videotoolbox.h`,
  `hwcontext_mediacodec.h`); enum lines `hwcontext.h:34,38`;
  `pixfmt.h:305,316`; `libavcodec/mediacodec.h` context fns;
  `libavcodec/videotoolbox.h:57` ✓
- Avio cites re-grepped on `main @ 0a55177` (decoder, hw_frame, hw_accel,
  interop lib + Cargo, playback, gpu-metal device, docs/02, docs/09);
  `ffi/src/lib.rs` videotoolbox-grep empty ✓
- NOT run (docs-only wave, and most targets are macOS-gated): `cargo
  check`, ste-lint — reported, per brief, not executed. `git status` shows
  exactly this one new file; commit on `agent/hwdec-apple`, never `main`.
