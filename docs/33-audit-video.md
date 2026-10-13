# docs/33 — Video audit: mpv `video/` vs Avio video side

Pins: Avio `main @ c531cc9` (verified `git rev-parse HEAD` in this worktree).
mpv reference `/home/runner/workspace/mpv @ c3ac7f3` (verified `git -C ../mpv
rev-parse HEAD`). Baseline `cargo check --workspace` in this worktree: zero
errors, warnings only. Scope: mpv `video/` entirely, per the brief. Method:
one-line role per group from the files, docs/25 ruling confirm or dispute
with file and line evidence, every Avio mpv cite in the area re-verified at
the pin, video-side stub inventory with LEGIT or STALE verdicts, top-3
behavior re-verdicts with lines on both sides.

Conventions: `mpv:` means the sibling checkout at the pin. `avio:` means
this worktree. Line numbers are pin-accurate unless marked otherwise.

## 1. mpv `video/` group catalogue and docs/25 ruling verdicts

### 1a. Top-level frame and format core

| mpv path | One-line role | docs/25 ruling | Verdict |
|---|---|---|---|
| `video/mp_image.c` (`:1402` ln), `mp_image.h` | Reference-counted frame struct plus crop, rotate, display-matrix and ICC propagation (`:1112-1115` crop, `:1157-1168` matrix) | PORT tables as test data | CONFIRM. Avio `decode/src/hw_frame.rs:194-237` ports crop and rotation shapes with exact cites. Both verified at the pin |
| `video/img_format.c`, `img_format.h` | `mp_imgfmt` table plus bytes-per-pixel and plane helpers | PORT tables as test data, done for formats | CONFIRM. `interop/tests/tier1_readback_box.rs:47` revalidates against the table. No contrary evidence |
| `video/csputils.c`, `csputils.h` | Color-space plumbing: equalizer state, `va_get_colorspace_flag` sibling, `pl_color_space` bridging into libplacebo | PORT tables as test data | CONFIRM in shape. Avio `render/src/engine_placebo_shim.c:517-604` fills `pl_color_space.hdr` directly and `decode/src/decoder.rs:21` names `va_get_colorspace_flag` as a reference. Avio never ports the equalizer UI state, which is correct since options are OUT |
| `video/mp_image_pool.c`, `mp_image_pool.h` | Fixed-size recyclable frame pool | PORT as Step 2C reference | CONFIRM. `docs/02-current-state.md:56` records pool reuse as NOT STARTED and hardware-gated. No Avio pool code claims otherwise |
| `video/hwdec.c`, `video/hwdec.h` | Decode-side device registry plus six-entry `hwcontext_fns` table with no Vulkan member | PORT the converter recipe | CONFIRM. `docs/30-hw-decode-linux.md` §8 check log records the no-Vulkan-member negative result by grep. Re-verified: `video/decode/` holds only `vd_lavc.c` |
| `video/vaapi.c` (`va_initialize :109`, `va_get_colorspace_flag :70`), `video/cuda.c`, `video/drmprime.c`, `video/vdpau.c`, `video/vdpau_mixer.c` | Per-API standalone device creation plus guards consumed through `hwcontext_fns` | REF for Tier fallback shape | CONFIRM. Avio `decode/src/hw_accel.rs:265-392` mirrors standalone creation per API and cites the vaapi-conf default and the VDPAU X11 rule. No code taken |
| `video/d3d.c` (`d3d11_check_decoding :73-83`, `d3d11_refine_hwframes :144-156`, `d3d11_wrap_device_ref :158-174`) | Windows device wrap plus refine plus capability gate | PORT sequences, never compile | CONFIRM. All three functions cited and ported (`decode/src/hw_accel.rs:46-55,441-495`, `gpu-d3d/src/frame.rs:225`). Relocation precedent stays fixed: no cite to `out/d3d11/d3d.c` remains anywhere (grep-empty) |
| `video/repack.c`, `video/sws_utils.c`, `video/zimg.c`, `video/fmt-conversion.c` | CPU pixel repacking, swscale wrappers, zimg wrappers, format conversion helpers | OUT by silence plus `docs/02:198` non-portable list (`swscale-display`, `zimg` named) | CONFIRM. Zero Avio cites to any of the four (grep-empty across all video-side crates). Avio uploads planar bytes directly with explicit row pitch instead |
| `video/image_loader.c`, `video/image_writer.c` | Screenshot and image I/O for the player | OUT (`docs/25` player table: screenshots never build) | CONFIRM. Zero Avio cites. Correct fence: no screenshot path exists in Avio |

### 1b. `video/decode/`

Single file `vd_lavc.c` (`:1554` ln): FFmpeg decode negotiation
(`init_avctx :727`, `init_generic_hwaccel :975`, `get_format_hwdec
:1052-1089`, `get_buffer2_direct`, `hwdec_get_extra_frames :956-973`,
`HWDEC_EXTRA_FRAMES :73`, `HWDEC_EXTRA_INFLIGHT_FRAMES :76`). No per-API
decoder files exist. docs/25 says PORT as recipes. CONFIRM. The
fabrication precedent (`video/decode/d3d11va.c`, `docs/20` §5.1,
`docs/30-hw-decode-windows.md` §0.1) stays fixed: zero cites to any
`video/decode/<api>.c` path remain (grep-empty). Every Avio cite in this
file group verified: `:73`, `:955-973`, `:975`, `:997-999` pool-cache
branch, `:1052-1088`, `:1075-1086` `hwdec_failed` all resolve.

### 1c. `video/filter/`

`refqueue.c` (reference-frame queue for filters), `vf_d3d11vpp.c` (sole
`VideoProcessorBll` caller in the VO path, `:621-622`), `vf_vavpp.c`,
`vf_vdpaupp.c`, `vf_format.c`, `vf_sub.c`, `vf_gpu*.c`, `vf_amf.c`,
`vf_fingerprint.c`, `vf_vapoursynth.c`. docs/25 maps `vf_d3d11vpp.c` to
PORT the converter recipe and the graph to REF with no filter graph in
v1. CONFIRM with a recorded divergence. `gpu-d3d/src/converter.rs:10-17`
names the oracle and the delta (mpv uses the video processor as a
pre-VO deint and scale filter, Avio uses it as the Tier-0 NV12 to BGRA
converter because hand-written shaders are banned). Cites `:279-287`
enumerator and `:771-782` device-context acquisition both resolve.
`docs/22` §1 step 5 states `VideoProcessorBlt` is NOT in mpv's VO path,
which the single-caller grep confirms. No other `vf_*` file is cited or
ported. Correct fence.

### 1d. `video/out/` root: VO framework and drivers

`vo.c` (`:1549` ln) plus `vo.h`: driver registry, `preinit`, `reconfig`,
`control`, `draw_frame`, `flip_page`, `vo_get_num_frame_refs :1355`.
`vo_gpu.c`: legacy GL renderer driver struct (`:327-341`) with the
three-entry split `docs/24` cites (`preinit :293-307`, `reconfig
:119-143`, `control :188-234`, all resolve). `vo_gpu_next.c` (`:3012`
ln): libplacebo renderer with `map_frame :979`, `hwdec_acquire :840`,
`.map` and `.unmap` registration `:1428-1429`, `upload_overlay_tex
:325-358`. `vo_libmpv.c`: libmpv render-target VO. `present_sync.c`
plus `.h`: ust and msc presentation-feedback stats. `aspect.c`: panscan
and aspect math. `libmpv_sw.c`, `dr_helper.c`, `win_state.c`,
`terminal_swapchain.c`, platform commons (`w32_common.c`,
`wayland_common.c`, `x11_common.c`), `android_common.c`.

docs/25 stances: VO framework is player-side OUT with semantics
compared, `gpu_next` plus `placebo` are CONSUMED through libplacebo not
ported, terminal and kitty and sixel and legacy DRM VOs are OUT, mac and
cocoa and android shells are OUT. CONFIRM on all counts:

- Avio ports no VO driver. The only `vo_gpu.c` cites are `docs/24`
  structural references for the dual-mode split, never code.
- `vo_gpu_next.c` cites (`docs/14 :331-337, :343-353`, `gpu-metal
  upload.rs:13`, `docs/30-linux :840-848, :979-1113, :1428-1429`) all
  resolve. Avio consumes the same two upload facts (fresh staging bytes
  plus explicit row pitch) without porting the renderer.
- No Avio cite to any terminal VO (`vo_caca`, `vo_sixel`, `vo_kitty`,
  `vo_tct`), `vo_drm`, `vo_xv`, `vo_x11`, `vo_wlshm`, `vo_direct3d`,
  `vo_mediacodec_embed`, `android_common`, cocoa, `terminal_swapchain`,
  `wldmabuf`, `drm_atomic`, `win_state`, `x11_common`,
  `wayland_common`, `libmpv_sw`, `dr_helper` (grep-empty in
  production code). The `mac/` swift shells and `cocoa_cb_common.swift`
  have zero Avio references. Correct fences throughout.
- Gap, not fence breach: `present_sync.h` ust and msc stats have no
  Avio equivalent anywhere. See re-verdict R3.

### 1e. `video/out/gpu/` (legacy GL renderer, 22 files)

`video.c` plus `video_shaders.c` (GLSL scale, deband, tone-map option
table `:400-492`), `ra.c`, `hwdec.c` plus `hwdec.h` (mapper driver
table), `spirv.c`, `shader_cache.c`, `user_shaders.c`, `osd.c`,
`lcms.c`, `dither.c`, `error_diffusion.c`, `d3d11_helpers.c`
(swapchain creation `:638-700` flip model, factory derivation
`:897-921`, window-association lock `:952-954`, all resolve),
`utils.c`, `formats.c`, `libmpv_gpu.c`. docs/25 says GL shim never
builds and `gpu_next` is consumed not ported. CONFIRM. The only Avio
touches are `docs/24` cites to `d3d11_helpers.c` lines (all resolve)
and the `ra_d3d11.c:300-342` SRV-wrap cite in `gpu-d3d/src/frame.rs:275`
(resolves: explicit SRV format plus `array_slice` handling at `:300-310`).
No shader, LUT, ICC, dither, or user-shader code is ported, which
matches the bind-don't-roll rule.

### 1f. `video/out/hwdec/` (zero-copy mapper drivers)

`hwdec_cuda.c` (`check_cu :34-56`, `cuInit :97`, `mapper_map :230-284`
with `cuMemcpy2DAsync :256-262` plus `cuStreamSynchronize`,
`cuCtxPopCurrent` eret `:279-283`), `hwdec_cuda_vk.c`
(`cuda_ext_vk_init :49-190`, fd-ownership `:108-112`, `CUarray_format`
switch `:115-126`, Win32 external-memory branch `:97-107`, semaphore
ownership note `:171-172`), `hwdec_cuda_gl.c`, `hwdec_cuda.h`
(`dynlink_loader.h` import, resolves), `hwdec_vaapi.c`,
`hwdec_drmprime.c` plus overlay, `hwdec_vulkan.c`
(`ra_vk_ctx_get :62`), `hwdec_vt.c` (init `:59-140` resolves),
`hwdec_vt.h`, `hwdec_vt_pl.m` (cache create `:118-123`, pixel-buffer
slot `planes[3] :220`, plane assert `:225` exact,
`CreateTextureFromImage :238-250`), `hwdec_mac_gl.c` (IOSurface path
`planes[3] :92`, `CGLTexImageIOSurface2D :113-119`),
`hwdec_aimagereader.c` (MediaCodec wrap `:92-105`, `planes[3]
:343-345`), `hwdec_drmprime_overlay.c`, `dmabuf_interop_*.c`,
`hwdec_ios_gl.m`. docs/25 says PORT the converter recipe and the
sequences. CONFIRM. Every Avio cite in this group resolves except the
`vulkan/utils.c` cluster, which is defect D1 and D2 below. The
`docs/30-linux` check log already records the negative result "no CUDA
text in `video/out/vulkan/utils.c`", which makes the surviving code
cites to that file for CUDA-adjacent symbols worse: the doc authors
knew, the code comments were never fixed.

### 1g. `video/out/d3d11/`, `video/out/vulkan/`, `video/out/opengl/`

`d3d11/`: `hwdec_d3d11va.c` (format table `:34-53`, 11.1 gate
`:120-126`, `mapper_map :247-282` with `mp_require` dims gate
`:257-258`), `hwdec_dxva2dxgi.c` (staging probe `:195-230` with the
16x16 driver-bug dodge `:212-216`, `QueryInterface :232-236`,
`GetSharedHandle :241`, copy `:324-330`, Map-block `:333-336`,
`surf_wait_idle9 :348-356`), `ra_d3d11.c` (SRV bind fail `:646-649`),
`context.c` (backbuffer `:139`, flush plus free `:254-262`, present
`:290-292`, AddRef handoff `:589-597`, swapchain build `:535-574`).
`vulkan/`: `context.c` (the real home of `ra_vk_ctx_get :155`,
`ra_vk_ctx_init :481`, `ra_vk_ctx_resize :526`), `utils.c` (47 lines:
`mpvk_init` placebo-instance creation plus `mpvk_uninit` only).
`opengl/`: GL contexts plus `hwdec_vdpau.c` (`ra_hwdec_vdpau :239-242`
resolves, name `vdpau-gl` at `:239`).

docs/25 says PORT the d3d11 sequences and OUT for the GL shim.
CONFIRM, with line-level defects D4 through D6 below. The Vulkan
wrong-file cites are defects D1 and D2. `docs/22` and `docs/24` cites
to `context.c` and `d3d11_helpers.c` all resolve.

### 1h. Remaining `video/out/` platform dirs

`mac/` swift shells, `cocoa/` (does not exist at the pin: only
`cocoa_cb_common.swift` at `out/` root), `win32/`, `w32_common.*`,
`x11_common.*`, `wayland_common.*`, `wldmabuf/`, `d3d11/`,
`placebo/`, `android_common.*`, `vo_*.c` platform drivers
(`vo_x11`, `vo_xv`, `vo_wlshm`, `vo_dmabuf_wayland`,
`vo_mediacodec_embed`, `vo_android` family, `vo_caca`, `vo_sixel`,
`vo_kitty`, `vo_tct`, `vo_drm`, `vo_vaapi`, `vo_vdpau`, `vo_xv`,
`vo_sdl`, `vo_null`, `vo_image`, `vo_lavc`, `vo_direct3d`,
`vo_vaapi`, `vo_tct`). All OUT per `docs/25` lines 55 to 56.
CONFIRM: no Avio production cite touches any of them except the three
legitimate oracle or contrast cites (`vo_vaapi.c` derive sequence,
`hwdec_mac_gl.c` legacy contrast, `hwdec_vdpau.c` GL-gate contrast).
`video/out/cocoa/` as a directory does not exist at `c3ac7f3`, so the
brief's parenthetical is slightly stale geography, but the ruling
(player shell, never build) is unaffected.

## 2. Cite verification: every Avio mpv cite in the area

Clean cites (spot-verified at the pin, Avio location then mpv
resolution): `interop/src/windows_d3d11va_d3d.rs:25,42-51,327,631-632,680`
to `hwdec_dxva2dxgi.c:212-230`, `hwdec_d3d11va.c:247-282,257-258`,
`video/d3d.c:160-174`; `interop/src/windows_d3d11va_vulkan.rs:38,44-45,49,55,208,233`
to `hwdec_dxva2dxgi.c:232-241`, `hwdec_cuda_vk.c:171-172`,
`hwdec_d3d11va.c:249-252`; `interop/src/linux_nvdec_vulkan.rs`
`hwdec_cuda.c:34-56,97,230-284,238,248-258,260`,
`hwdec_cuda_vk.c:49-190,97-112,115-126` (one stale TODO correction
note at `:728` is itself accurate); `interop/src/linux_vaapi_vulkan.rs`
`vo_vaapi.c:258-335,265-289,271-272` (derive then create-plus-get
sequence exact); `interop/src/macos_videotoolbox_metal.rs`
`hwdec_vt.c`, `hwdec_vt.h`, `hwdec_vt_pl.m:115-123,220,225,238-250`,
`hwdec_mac_gl.c:92`; `gpu-metal/src/device.rs:35,80,143-144`
(`hwdec_vt_pl.m:162-165` format rows resolve inside the table at
`:155-170`); `gpu-metal/src/upload.rs:13,28` (`vo_gpu_next.c:330-358`
`upload_overlay_tex` exact, `hwdec_mac_gl.c:92,114` exact);
`gpu-d3d/src/frame.rs:41-49,70,155,202,225-227,245,275,798`
(`hwdec_d3d11va.c:34-52,247-282,249-252`, `video/d3d.c:144-156,149-151`,
`ra_d3d11.c:300-342,646-649` all resolve); `gpu-d3d/src/converter.rs`
`vf_d3d11vpp.c:279-287,621-622,771-782` (all resolve);
`gpu-d3d/src/device.rs:218` (standalone-decode shape);
`gpu-d3d/src/swapchain.rs:525` (explicit no-oracle statement for D3D12,
verified: zero `ID3D12` references under `../mpv/video/`);
`decode/src/hw_accel.rs` `video/d3d.c:74-82,144-156,160-174`,
`hwdec_aimagereader.c:92-105`; `decode/src/hw_frame.rs`
`mp_image.c:1112-1115,1157-1168`, `hwdec_vdpau.c:239`,
`hwdec_aimagereader.c:343-346`; `decode/src/decoder.rs`
`vd_lavc.c:73,955-973,975-1050,1052-1088,1075-1086`,
`video/vaapi.c`, `video/out/opengl/hwdec_vdpau.c:239-242`;
`ffi/src/playback.rs:699-701` (`hwdec_cuda.c:238-283,260`),
`:813` (`hwdec_d3d11va.c:247-282`), `:992-994`
(`hwdec_vt_pl.m:118-123,238-250`, `hwdec_vt.c:59-140`); `docs/14`
`hwdec_dxva2dxgi.c:212-337`, `vo_gpu_next.c:331-337,343-353`;
`docs/22` `video/d3d.c:158-203`, `vd_lavc.c:975-1088`,
`hwdec_d3d11va.c:46-48`, `d3d11/context.c:139,254-262,290-292,535-574,589-597`,
`d3d11_helpers.c:638-700,897-921,952-954`, `vo_gpu.c:119-143,188-234,295-307,327-341`;
`docs/24` same context and helpers ranges; `docs/30` series per-file
ranges including `vo_gpu_next.c:840-848,979-1113,1428-1429` and
`mp_image.c:1105-1108` (all resolve).

### 2a. Defects (wrong, drifted, or ambiguous cites)

D1 — Wrong symbols, wrong file (highest cite defect in the area).
`interop/src/linux_vaapi_vulkan.rs:27-29` attributes
`ra_vk_ctx_acquire_next_image` and `vk_external_mem_*` to mpv
`video/out/vulkan/utils.c`. Neither symbol exists anywhere in the mpv
tree (tree-wide grep-empty at the pin). `utils.c` is 47 lines holding
only `mpvk_init` (placebo instance creation) and `mpvk_uninit`. A doc
header cite only, but it is the same class as the withdrawn
`utils_win32.c` cite that file already documents at its own `:14`.

D2 — Wrong file (two sites, one root cause). Real symbols attributed to
the wrong file: `gpu-vulkan/src/device.rs:21` credits `utils.c` with
device and queue setup, and `gpu-vulkan/src/swapchain.rs:29` credits
`utils.c` with `ra_vk_ctx_resize`. Both live in
`video/out/vulkan/context.c` (`ra_vk_ctx_init :481`,
`ra_vk_ctx_resize :526`). `utils.c:mpvk_init` only creates the placebo
instance, it never touches device or queue setup. Fix is a two-line
path correction in each file.

D3 — Ambiguous cite crossing the lib-player fence.
`ffi/src/playback.rs:1479` cites `video.c:1092-1121` for the
`STATUS_DRAINING` to `STATUS_EOF` transition. Inside `video/` the only
`video.c` is `video/out/gpu/video.c`, which contains no
`STATUS_DRAINING` at all. The lines resolve to `player/video.c:1092-1121`
(verified: `VD_EOF` then `STATUS_DRAINING` assignment in that range).
The semantics use is allowed (`docs/25` player table: `player/video.c`
semantics compared), but the bare `video.c` form fails grep
verification against this audit area and misleads the next reader into
the renderer file. Fix is a path prefix, owned by whoever owns
`playback.rs` (another agent per the brief).

D4 — Off-by-nine lines. `interop/src/windows_d3d11va_vulkan.rs:17`
cites `hwdec_dxva2dxgi.c:232-233` for `IDXGIResource_GetSharedHandle`.
Lines 232 to 233 are the preceding `QueryInterface`. The call is at
`:241`. The same file uses the correct `:232-241` range at `:38`.
One-line fix.

D5 — Wrong function for the blocking claim. `docs/14:140,350` cites
`hwdec_dxva2dxgi.c:354` for "Map blocks until CopySubresourceRegion
completes". Line 354 sits inside `surf_wait_idle9` (the D3D9
`StretchRect` path) with the ISurfaceQueue comment. The D3D11
Map-blocks comment is at `:333` ("Block until the surface becomes idle
(see surf_wait_idle9())") above the Map call at `:334-336`. The design
claim is true, the pin is wrong. Fix to `:333-336`.

D6 — Off-by-ten lines (hedged). `interop/src/windows_d3d11va_vulkan.rs:56`
says "copies the exact subresource, `hwdec_dxva2dxgi.c:334` region".
Line 334 is the Map call; the copy is at `:324-330`. The word
"region" softens it, but the pin still points at the wrong call. Fix
to `:324-330`.

Re-verified clean precedents: no `video/decode/<api>.c` cite exists
anywhere (fabrication stays fixed), and no `video/out/d3d11/d3d.c`
cite exists anywhere (relocation stays fixed, `video/d3d.c` confirmed
as the real path).

## 3. Avio video-side stub inventory

Feature and box gates first. `NotBuilt` across `interop`, `render`,
`present`, `gpu-vulkan`, `gpu-d3d`, `gpu-metal`, `decode` is the
fail-closed design from `docs/04` (reported fallbacks instead of
silent ones): stub configs return typed errors before touching any
handle, and headless tests assert exactly that shape
(`linux_nvdec_vulkan.rs:1803-1836,2007-2036`,
`linux_vaapi_vulkan.rs:1421-1439`, `gpu-vulkan/device.rs:987-1009`,
`render/pipeline.rs:854-866`). Verdict LEGIT throughout. No
`unimplemented!` or `todo!` macro exists in any video-side source
file. `TODO(Phase 3, Mac box)` in `macos_videotoolbox_metal.rs:77-104`,
`TODO(Phase 2)` external `VkDevice` in `gpu-vulkan/device.rs:185`,
and the kept probe-alternative note in
`windows_d3d11va_vulkan.rs:270` are all honest deferrals with named
boxes. Verdict LEGIT. Every `#[ignore]`d test in the area names its
hardware (NVIDIA box, D3D11 plus Vulkan win32 import driver, libass
dev plus fonts, lavapipe, X11 VDPAU, NDK surface). Verdict LEGIT.

STALE items (wording behind the code, no behavior change):

S1 — `present/src/presenter.rs:21` calls the blit path "a skeleton
ready for Phase 1 on Linux". The Vulkan presenter behind the `vulkan`
feature is code-complete: `init_vulkan`, semaphore plus fence sync,
acquire, barrier, blit record, `queue_present` (`presenter.rs:89-260`).
"skeleton" understates landed code. The header needs a rewrite, not
the code.

S2 — `docs/02-current-state.md:54` says "D3D11VA to Vulkan stays a
stub". `interop/src/windows_d3d11va_vulkan.rs` (538 lines) carries a
real NT import (`import_nt`, handle export, `GetDesc` dims, format
gate) behind the `windows-d3d11va-vulkan` feature with box-gated
`#[ignore]`d proofs. Correct status is code-complete and
Windows-box-gated, never executed here. The one-line status is stale
(this file is outside the audit write set, flagged for the docs
owner).

LEGIT skeletons: `gpu-metal/src/device.rs:3` "Skeleton (Phase 3)"
matches `docs/02:62` "Metal stays a stub". `render` without
`libplacebo` and `gpu-d3d` converter off-Windows are true stub builds,
not stale labels.

## 4. Top-3 behavior re-verdicts

R1 — Zero-copy import sequences: MATCH with documented deltas. mpv
D3D11VA `mapper_map` reads `planes[0]` plus subresource index and
either wraps (`ra_d3d11_wrap_tex_video`) or copies
(`hwdec_d3d11va.c:247-282`), with the dims gate at `:257-258`. Avio
`gpu-d3d/src/frame.rs:190-250` performs the same wrap (borrow plus one
owned clone, dims and format from `GetDesc` never `AVFrame` w and h,
subresource range check, `SHADER_RESOURCE` fail-closed mirroring
`ra_d3d11.c:646-649`), and `interop/src/windows_d3d11va_vulkan.rs`
exports via `GetSharedHandle` (`hwdec_dxva2dxgi.c:232-241` lineage)
into an NT import. Tier-1 staging (`windows_d3d11va_d3d.rs:631-680`)
follows the 16x16-probe lineage at full frame size, stated as a
deliberate delta. CUDA: mpv `cuMemcpy2DAsync` plus stream sync
(`hwdec_cuda.c:256-270`) against Avio sync `cuMemcpy2D`
(`linux_nvdec_vulkan.rs:1158-1181`), declared in the file header, not
hidden. VAAPI derive-then-create-plus-get matches `vo_vaapi.c:258-289`
exactly, including the fourcc and dims gate. VT texture-cache Tier-0
matches `hwdec_vt_pl.m:118-123,238-250` on paper but is box-gated stub:
MATCH on sequence, UNPROVEN on pixels.

R2 — Color and HDR mapping: MATCH in shape, UNPROVEN in pixels. mpv
routes color through `csputils.c` into libplacebo (`video.c:400-492`
tone-map option table) and never hand-rolls tone mapping. Avio does
the same: `RenderParams{color, hdr_tonemapping, deband,
scale_filter}` (`render/src/params.rs:7-29`) feeds the C shim, which
fills `pl_color_space.hdr` per libplacebo v7 `pl_map_hdr_metadata`
(`engine_placebo_shim.c:517-604`), and crop plus rotation follow
`mp_image.c:1112-1115,1157-1168`. No hand-written GPU color math
exists anywhere on the video side, consistent with bind-don't-roll.
The whole path returns `NotBuilt` without the `libplacebo` feature,
so this MATCH is compile-level only in this VM.

R3 — Sync and present rules: MATCH on D3D11, DELTA on Vulkan, GAP on
feedback. mpv D3D11 orders on one immediate context with no fence,
presents with the chosen sync interval, and hands the swapchain out
with an added reference (`context.c:254-262,290-292,589-597`; `docs/24`
§2). Avio mirrors all three (`docs/22` §2.4, `DxgiSwapchain`
AddRef discipline, single-device no-fence). Vulkan differs by design:
Avio owns its swapchain with an in-flight fence plus two semaphores
per present (`present/src/presenter.rs:186-260`), while mpv delegates
Vulkan presentation to libplacebo (`vo_gpu_next.c`, `gpu_next/context.c`).
The fence is standard Vulkan practice for an engine-owned swapchain,
so this is a DELTA not a defect. The GAP is `present_sync.h` ust and
msc statistics: mpv feeds vsync info back into the VO after every
swap, Avio has no present-feedback telemetry on any backend. Arguably
player-side, but `docs/24` never rules it OUT explicitly, so it sits
as an unowned gap.

## 5. Defects by severity

Serious (fix before the area can be called cite-clean):

- D1: fabricated mpv symbols in `linux_vaapi_vulkan.rs:27-29`
  (`ra_vk_ctx_acquire_next_image`, `vk_external_mem_*` in a 47-line
  file that holds neither, and nowhere else in the tree).

Minor (pin corrections, no behavior change):

- D2: two wrong-file cites to `vulkan/utils.c` (`gpu-vulkan/device.rs:21`,
  `gpu-vulkan/swapchain.rs:29`; both belong to `vulkan/context.c`).
- D3: ambiguous `video.c:1092-1121` in `ffi/src/playback.rs:1479`
  (resolves to `player/video.c`; needs the prefix).
- D4: `:232-233` versus `:241` for `GetSharedHandle`.
- D5: `:354` versus `:333-336` for the D3D11 Map-blocks comment.
- D6: `:334` versus `:324-330` for the subresource copy.
- S1: stale "skeleton" header in `present/src/presenter.rs:21`.
- S2: stale "stays a stub" status in `docs/02:54` for D3D11VA to Vulkan.

No dead-link defects beyond D1 through D3. No scope-fence breaches:
nothing on the `docs/25` OUT list is built, ported, or re-entering
through a side door.

## 6. Fix list with owners

| Fix | Owner | Change |
|---|---|---|
| D1 | interop owner | Replace the `utils.c` cite in `linux_vaapi_vulkan.rs:27-29` with the real precedents (`vulkan/context.c` for context lifecycle, FFmpeg `hwcontext_vulkan.c` for the map shape already cited) or drop the mpv half and mark the Vulkan wrap engine-owned |
| D2 | gpu-vulkan owner | Repoint both cites to `video/out/vulkan/context.c` (`:481` init, `:526` resize) |
| D3 | playback owner (another agent per brief) | Prefix to `player/video.c:1092-1121` |
| D4, D6 | interop owner | `:232-233` to `:241`; `:334 region` to `:324-330` |
| D5 | docs/14 owner | `:354` to `:333-336` |
| S1 | present owner | Rewrite the Phase-1 header to code-complete behind `vulkan`, box-gated on Linux |
| S2 | docs owner | "stays a stub" to "code-complete, Windows-box-gated" |

## 7. Box-gated unknowns (this VM cannot resolve)

- D3D11VA zero-copy import plus converter pixels: needs a Windows box
  with D3D11 and the debug layer (`docs/20` Tier 3, `docs/22` Pixel 2).
- D3D11VA to Vulkan NT import: needs D3D11 plus a Vulkan
  win32-external-memory driver (three `#[ignore]`d proofs pending).
- VAAPI derive plus NVDEC copy: needs Intel and NVIDIA Linux boxes
  (ignored proofs pending, Tier-1 lavapipe loop unwired).
- VT texture-cache Tier-0 and Metal upload: needs a Mac box (Phase 3
  rewrite pending, composition unproven by the file's own account).
- libplacebo render plus HDR tone map: needs the feature plus any GPU
  or lavapipe ICD (every render call here reports `NotBuilt`).
- Vulkan present loop: needs a Linux GPU or lavapipe ICD
  (`tier1_lavapipe_box.rs` stays ignored).
- VDPAU plus MediaCodec rows: documented no-oracle or no-box paths in
  `decode/src/decoder.rs:798,859-883`; behavior unknown by construction.
- Upstream posture past the pin (VDPAU removal, mpv Vulkan wrapper
  drift): unchecked beyond `c3ac7f3` by design.

## 8. Check log

- `git rev-parse HEAD` in this worktree: `c531cc9` (matches expected main).
- `git -C ../mpv rev-parse HEAD`: `c3ac7f3` (matches expected pin).
- Worktree `../avio-audit-video` on branch `agent/audit-video` at `c531cc9`.
- Baseline `cargo check --workspace`: zero errors, warnings only.
- mpv paths read or grepped: `video/mp_image.c`, `img_format.c`,
  `csputils.c`, `d3d.c`, `hwdec.c`, `vaapi.c`, `cuda.c`, `drmprime.c`,
  `vdpau.c`, `decode/vd_lavc.c`, `filter/vf_d3d11vpp.c`,
  `out/vo.c`, `vo.h`, `vo_gpu.c`, `vo_gpu_next.c`, `present_sync.h`,
  `out/gpu/d3d11_helpers.c`, `out/gpu/video.c`, `out/hwdec/hwdec_cuda.c`,
  `hwdec_cuda_vk.c`, `hwdec_cuda.h`, `hwdec_vt.c`, `hwdec_vt_pl.m`,
  `hwdec_mac_gl.c`, `hwdec_aimagereader.c`, `hwdec_vdpau.c` (via
  `out/opengl/`), `out/d3d11/hwdec_d3d11va.c`, `hwdec_dxva2dxgi.c`,
  `ra_d3d11.c`, `context.c`, `out/vulkan/utils.c`, `out/vulkan/context.c`,
  `out/vo_vaapi.c`. Tree-wide negative greps: `STATUS_DRAINING` (only
  under `player/`), `acquire_next_image` plus `vk_external_mem`
  (nowhere), `ID3D12` under `video/` (nowhere), `video/decode/<api>.c`
  and `out/d3d11/d3d.c` cites in Avio (nowhere).
- `video/out/cocoa/` does not exist at the pin (only
  `out/cocoa_cb_common.swift`); brief geography noted in §1h.
