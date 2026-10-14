use std::os::raw::c_void;
use std::sync::Arc;

use engine_core::EngineError;
use engine_decode::HwFrame;
use engine_gpu_d3d::{D3d12Device, D3dDevice};
/// `D3dFrame` is named only by the Windows D3D11 arms below; gate the import
/// with them so other configs stay warning-free.
#[cfg(all(target_os = "windows", feature = "d3d11"))]
use engine_gpu_d3d::D3dFrame;
#[cfg(target_os = "macos")]
use engine_gpu_metal::MetalDevice;

use super::OutputFrame;
/// Gated exactly like the Tier-3 code below that names these: without
/// `cpu-present` nothing in this module references them (tests reach the
/// helpers through the crate-root re-export instead).
#[cfg(feature = "cpu-present")]
use super::present::{
    PresentTier, Tier3Format, probe_present_tier, tier3_present_args, tier3_upload_format,
};

// ── Renderer ────────────────────────────────────────────────────────────────

/// Turns a decoded [`HwFrame`] into an [`OutputFrame`]. Owned by the render
/// thread; in a libplacebo build it holds the pipeline, so the pipeline is
/// dropped on the render thread at shutdown.
pub(crate) struct Renderer {
    /// libplacebo render pipeline + owning Vulkan device. Moved into the
    /// render thread by `engine_play`; dropped there on shutdown.
    #[cfg(feature = "libplacebo")]
    pipeline: Option<Box<crate::RenderPipelineHandle>>,
    /// Windows D3D11 shared device, moved into the render thread at spawn
    /// (mirrors `attach_pipeline`). The `render_d3d11va` arm imports through
    /// it; `None` off the D3D11 path. `D3dDevice` is `Clone` (COM AddRef),
    /// so the `EngineCtx` copy stays alive independently.
    d3d11_device: Option<D3dDevice>,
    /// Windows D3D12 wrapped device, moved into the render thread at spawn
    /// (mirrors `attach_d3d11_device`). The `render_d3d11va` D3D12 Tier-1
    /// arm uploads through it; `None` off the D3D12 path. `D3d12Device` is
    /// `Clone` (COM AddRef), so the `EngineCtx` copy stays alive
    /// independently. `allow(dead_code)`: on configs without the D3D12
    /// Tier-1 arm the field is written but never read — same convention as
    /// the `EngineCtx` device fields.
    #[allow(dead_code)]
    d3d12_device: Option<D3d12Device>,
    /// macOS Metal device, moved into the render thread at spawn (mirrors
    /// `attach_d3d11_device`). The `render_videotoolbox` arm imports through
    /// it; `None` off the VideoToolbox path. `MetalDevice` is `Send + Sync`,
    /// so sharing it here is thread-safe. Always `None` until the Phase-3
    /// `engine_metal_wrap_device` spawn wiring lands (see
    /// `attach_metal_device`) — until then VT frames fail clean, never silent.
    ///
    /// COMPILE-UNVERIFIABLE-HERE: macOS-only field; compiled out on Linux.
    #[cfg(target_os = "macos")]
    metal_device: Option<MetalDevice>,
    /// Tier-3 CPU presenter, moved into the render thread at spawn (mirrors
    /// `attach_pipeline`). The `render_software` Tier-3 branch presents
    /// through it when no GPU pipeline took the frame (docs/29 §2a); `None`
    /// on every config until the Mode-B window wiring in `ffi/src/lib.rs`
    /// (sequenced hotspot, no call site yet) attaches one — until then
    /// software frames without a pipeline keep the legacy CPU passthrough
    /// below, never silent.
    ///
    /// Feature-gated on `cpu-present` (default OFF, so stub builds never
    /// link `softbuffer`): the whole Tier-3 branch compiles out without it.
    #[cfg(feature = "cpu-present")]
    cpu_presenter: Option<engine_present::CpuPresenter>,
    /// Warn about the software passthrough at most once.
    pub(crate) warned_software: bool,
}

impl Renderer {
    pub(crate) fn new() -> Self {
        Self {
            #[cfg(feature = "libplacebo")]
            pipeline: None,
            d3d11_device: None,
            d3d12_device: None,
            #[cfg(target_os = "macos")]
            metal_device: None,
            #[cfg(feature = "cpu-present")]
            cpu_presenter: None,
            warned_software: false,
        }
    }

    /// Attach the render pipeline created by `engine_init_renderer`. Called
    /// once when the threads spawn.
    #[cfg(feature = "libplacebo")]
    pub(crate) fn attach_pipeline(&mut self, pipeline: Option<Box<crate::RenderPipelineHandle>>) {
        self.pipeline = pipeline;
    }

    /// Attach the shared D3D11 device (cloned at spawn; the context copy
    /// stays alive). Called once when the threads spawn.
    pub(crate) fn attach_d3d11_device(&mut self, device: Option<D3dDevice>) {
        self.d3d11_device = device;
    }

    /// Attach the wrapped D3D12 device (cloned at spawn; the context copy
    /// stays alive). Called once when the threads spawn, mirroring
    /// `attach_d3d11_device`.
    pub(crate) fn attach_d3d12_device(&mut self, device: Option<D3d12Device>) {
        self.d3d12_device = device;
    }

    /// Attach the shared Metal device (Phase-3 follow-up wires
    /// `engine_metal_wrap_device` through at spawn, mirroring the D3D11
    /// path in `ffi/src/lib.rs`). Called once when the threads spawn.
    /// Until then the field stays `None` and VideoToolbox frames fail clean
    /// (never silent).
    ///
    /// COMPILE-UNVERIFIABLE-HERE: macOS-only; compiled out on Linux.
    /// `allow(dead_code)`: no `lib.rs` call site exists yet (that wiring is
    /// the Phase-3 step) — remove the attribute when the spawn call lands.
    #[cfg(target_os = "macos")]
    #[allow(dead_code)]
    pub(crate) fn attach_metal_device(&mut self, device: Option<MetalDevice>) {
        self.metal_device = device;
    }

    /// Attach the Tier-3 CPU presenter (moved into the render thread at
    /// spawn, mirroring `attach_pipeline`). Called once when the threads
    /// spawn — the future Mode-B window wiring in `ffi/src/lib.rs` owns the
    /// call site (sequenced hotspot); until it lands the slot stays `None`
    /// and the Tier-3 branch below stays unreachable, so software frames
    /// without a GPU pipeline keep the legacy passthrough exactly as before.
    ///
    /// `allow(dead_code)`: no `lib.rs` call site exists yet (same convention
    /// as `attach_metal_device`) — remove the attribute when the spawn call
    /// lands.
    #[cfg(feature = "cpu-present")]
    #[allow(dead_code)]
    pub(crate) fn attach_cpu_presenter(&mut self, presenter: Option<engine_present::CpuPresenter>) {
        self.cpu_presenter = presenter;
    }

    pub(crate) fn render_frame(&mut self, frame: HwFrame) -> Result<OutputFrame, EngineError> {
        // Dispatch by `matches!` (which does not borrow) so `frame` can move
        // into the per-surface renderer.
        if matches!(
            frame.handle,
            engine_decode::HwSurfaceHandle::Software { .. }
        ) {
            return self.render_software(frame);
        }
        // `D3d11va` exists only on Windows (per-OS handle gating in
        // `decode/src/hw_frame.rs`, same as `Vaapi` on Linux).
        #[cfg(target_os = "windows")]
        if matches!(frame.handle, engine_decode::HwSurfaceHandle::D3d11va { .. }) {
            return self.render_d3d11va(frame);
        }
        #[cfg(all(
            feature = "linux-vaapi-vulkan",
            feature = "libplacebo",
            target_os = "linux"
        ))]
        {
            if matches!(frame.handle, engine_decode::HwSurfaceHandle::Vaapi { .. }) {
                return self.render_vaapi(frame);
            }
        }
        #[cfg(all(
            feature = "linux-nvdec-vulkan",
            feature = "libplacebo",
            target_os = "linux"
        ))]
        {
            if matches!(frame.handle, engine_decode::HwSurfaceHandle::Nvdec { .. }) {
                return self.render_nvdec(frame);
            }
        }
        // `VideoToolbox` exists only on macOS (per-OS handle gating in
        // `decode/src/hw_frame.rs`, same as `Vaapi`/`Nvdec` on Linux and
        // `D3d11va` on Windows).
        //
        // COMPILE-UNVERIFIABLE-HERE: macOS-only arm; the Linux VM compiles
        // it out entirely. macOS CI must check it.
        #[cfg(target_os = "macos")]
        if matches!(
            frame.handle,
            engine_decode::HwSurfaceHandle::VideoToolbox { .. }
        ) {
            return self.render_videotoolbox(frame);
        }
        Err(EngineError::InvalidState(format!(
            "unsupported surface type {:?}",
            frame.handle
        )))
    }

    /// VA-API → Vulkan → libplacebo path (Linux, both features on). The DMA-BUF
    /// import is zero-copy; the libplacebo `RenderOutput` is returned and freed
    /// on the render thread.
    #[cfg(all(
        feature = "linux-vaapi-vulkan",
        feature = "libplacebo",
        target_os = "linux"
    ))]
    fn render_vaapi(&mut self, frame: HwFrame) -> Result<OutputFrame, EngineError> {
        let pipeline = self.pipeline.as_mut().ok_or_else(|| {
            EngineError::InvalidState(
                "VAAPI frame but no render pipeline — call engine_init_renderer first".into(),
            )
        })?;

        let params = engine_render::RenderParams {
            output_width: frame.width,
            output_height: frame.height,
            color: frame.color_metadata.clone(),
            hdr_tonemapping: false,
            deband: true,
            scale_filter: String::new(),
        };

        // Tier-1 middle slot (docs/14 §7 rule 2): a failed zero-copy import
        // falls back per-frame to readback + software upload on the same
        // render thread (§8 — blocking calls stay here, no new threads).
        // The fallback stays silent: `tracing::debug` only, never a bus
        // warning (docs/14 §10.5). Readback errors propagate as `Err` into
        // the existing warned-once render-loop path — no new warning state.
        let vk_frame = match engine_interop::linux_vaapi_vulkan::import_vaapi_to_vulkan(
            &frame,
            &pipeline.device,
        ) {
            Ok(vk_frame) => vk_frame,
            Err(import_err) => {
                tracing::debug!(
                    error = %import_err,
                    "vaapi zero-copy import failed; falling back to readback upload"
                );
                let cpu = engine_interop::linux_vaapi_vulkan::readback_vaapi_to_cpu(&frame)
                    .map_err(EngineError::from)?;
                let out = pipeline
                    .pipeline
                    .render_software_upload(&cpu, &params)
                    .map_err(|e| EngineError::GpuError {
                        backend: "render".into(),
                        msg: e.to_string(),
                    })?;
                return Ok(OutputFrame {
                    native_handle: out.vk_image as *mut c_void,
                    width: out.width,
                    height: out.height,
                    pts_seconds: frame.pts_seconds(),
                    color: frame.color_metadata.clone(),
                    crop: frame.crop,
                    orientation: frame.orientation,
                    sar: frame.sar,
                    d3d_frame: None,
                    recycle_drop: Some(Box::new(move || drop(out))),
                });
            }
        };

        // `vk_frame` drops here, before `frame` returns its surface to the
        // decoder pool — the DMA-BUF fd chain must outlive the import.
        let out =
            pipeline
                .pipeline
                .render(&vk_frame, &params)
                .map_err(|e| EngineError::GpuError {
                    backend: "render".into(),
                    msg: e.to_string(),
                })?;

        Ok(OutputFrame {
            native_handle: out.vk_image as *mut c_void,
            width: out.width,
            height: out.height,
            pts_seconds: frame.pts_seconds(),
            color: frame.color_metadata.clone(),
            crop: frame.crop,
            orientation: frame.orientation,
            sar: frame.sar,
            d3d_frame: None,
            recycle_drop: Some(Box::new(move || drop(out))),
        })
    }

    /// NVDEC → Vulkan → libplacebo path (Linux, both features on). Tier 0 is
    /// the CUDA-external-memory import with the decode-provided plane layout
    /// (`HwFrame::nvdec_layout` — chroma pointer, device pitches, pixel
    /// format, CUDA context; mpv `video/out/hwdec/hwdec_cuda.c:238-283`
    /// `mapper_map`); Tier 1 is the synchronous `cuMemcpy2D` readback arm
    /// (mpv `hwdec_cuda.c:260`) into the shared `render_software_upload`
    /// tail — the same entry point as [`render_vaapi`](Self::render_vaapi)
    /// and Tier 2 (docs/14 §4d, §6: Tier 1 and Tier 2 differ only in where
    /// the bytes came from).
    ///
    /// Tier-1 middle slot (docs/14 §7 rule 2), same shape as `render_vaapi`:
    /// a failed zero-copy import falls back per-frame to readback + software
    /// upload on the same render thread (§8 — blocking calls stay here, no
    /// new threads). The fallback stays silent: `tracing::debug` only, never
    /// a bus warning (docs/14 §10.5). Readback errors propagate as `Err` into
    /// the existing warned-once render-loop path — no new warning state.
    ///
    /// Without the decode-owned layout neither tier can run (both need the
    /// chroma pointer, pitches, and context — the plain entries fail closed
    /// rather than guess), so a layout failure returns before touching the
    /// driver or device.
    #[cfg(all(
        feature = "linux-nvdec-vulkan",
        feature = "libplacebo",
        target_os = "linux"
    ))]
    fn render_nvdec(&mut self, frame: HwFrame) -> Result<OutputFrame, EngineError> {
        let pipeline = self.pipeline.as_mut().ok_or_else(|| {
            EngineError::InvalidState(
                "NVDEC frame but no render pipeline — call engine_init_renderer first".into(),
            )
        })?;

        let params = engine_render::RenderParams {
            output_width: frame.width,
            output_height: frame.height,
            color: frame.color_metadata.clone(),
            hdr_tonemapping: false,
            deband: true,
            scale_filter: String::new(),
        };

        let layout = frame.nvdec_layout().map_err(EngineError::from)?;
        let rb_layout = engine_interop::linux_nvdec_vulkan::NvdecReadbackLayout {
            pix_fmt: layout.pix_fmt,
            chroma_device_ptr: layout.chroma_device_ptr,
            src_pitches: layout.src_pitches,
            cuda_context: layout.cuda_context,
        };

        let vk_frame = engine_interop::linux_nvdec_vulkan::import_nvdec_to_vulkan_with_layout(
            &frame,
            &pipeline.device,
            &rb_layout,
        );
        let vk_frame = match vk_frame {
            Ok(vk_frame) => vk_frame,
            Err(import_err) => {
                tracing::debug!(
                    error = %import_err,
                    "nvdec zero-copy import failed; falling back to readback upload"
                );
                let cpu = engine_interop::linux_nvdec_vulkan::readback_nvdec_to_cpu_with_layout(
                    &frame, &rb_layout,
                )
                .map_err(EngineError::from)?;
                let out = pipeline
                    .pipeline
                    .render_software_upload(&cpu, &params)
                    .map_err(|e| EngineError::GpuError {
                        backend: "render".into(),
                        msg: e.to_string(),
                    })?;
                return Ok(OutputFrame {
                    native_handle: out.vk_image as *mut c_void,
                    width: out.width,
                    height: out.height,
                    pts_seconds: frame.pts_seconds(),
                    color: frame.color_metadata.clone(),
                    crop: frame.crop,
                    orientation: frame.orientation,
                    sar: frame.sar,
                    d3d_frame: None,
                    recycle_drop: Some(Box::new(move || drop(out))),
                });
            }
        };

        // `vk_frame` drops here, before `frame` returns its surface to the
        // decoder pool — the CUDA/Vulkan handle chain must outlive the import.
        let out =
            pipeline
                .pipeline
                .render(&vk_frame, &params)
                .map_err(|e| EngineError::GpuError {
                    backend: "render".into(),
                    msg: e.to_string(),
                })?;

        Ok(OutputFrame {
            native_handle: out.vk_image as *mut c_void,
            width: out.width,
            height: out.height,
            pts_seconds: frame.pts_seconds(),
            color: frame.color_metadata.clone(),
            crop: frame.crop,
            orientation: frame.orientation,
            sar: frame.sar,
            d3d_frame: None,
            recycle_drop: Some(Box::new(move || drop(out))),
        })
    }

    /// D3D11VA → D3D11 (Windows + `d3d11` feature). Tier 0 is the zero-copy
    /// native import: the import `AddRef`s the decoder texture and the
    /// resulting [`D3dFrame`] rides in the [`OutputFrame`] until release, so
    /// the pool slot stays pinned exactly as long as the texture is reachable
    /// (mpv `video/out/d3d11/hwdec_d3d11va.c:247-282`; docs/19 §1d).
    ///
    /// Tier 1 (docs/14 §7 rule 2): when the native import fails with a
    /// stageable error (see `should_stage_after_import_error` — share,
    /// format, and other row-scoped failures), the frame falls back
    /// per-frame to staging readback + `UpdateSubresource` re-upload on the
    /// same render thread (§8 — blocking calls stay here, no new threads).
    /// Non-stageable import errors (wrong handle kind, not-compiled) return
    /// unchanged. The fallback stays silent: `tracing::debug` only, never a
    /// bus warning (docs/14 §10.5). Readback/upload errors propagate as `Err`
    /// into the existing warned-once render-loop path — no new warning state.
    ///
    /// The re-uploaded frame flows through the SAME `OutputFrame` /
    /// `D3dFrame` / present tail as native (single construction below — no
    /// second present tail): the upload texture is single-slice at container
    /// dims with the same per-plane SRVs, so the converter `blt` and the
    /// embedder sample it identically.
    ///
    /// Probing note: prober selection stays VAAPI-only for now (a later
    /// step). The trigger that future D3D prober will use is the per-codec
    /// Tier-1 pin: repeated per-frame stage engagements on one codec (or an
    /// explicit Tier-1 force for the Pixel-2 run) promote the codec to open
    /// Tier-1-first; this branch stays per-frame regardless, so a pinned
    /// Tier-1 codec and an unpinned one take the same code path here.
    #[cfg(all(target_os = "windows", feature = "d3d11"))]
    fn render_d3d11va(&mut self, frame: HwFrame) -> Result<OutputFrame, EngineError> {
        // D3D12 v1 (2026-10-12 decision): a context carrying the wrapped
        // D3D12 device takes the Tier-1-only path below — no native import,
        // no readback heap, no native decode interop. A D3D11 context falls
        // through to the Tier-0/1 shape that follows.
        #[cfg(feature = "d3d12")]
        if let Some(d3d12) = self.d3d12_device.clone() {
            return self.render_d3d11va_to_d3d12(frame, &d3d12);
        }

        let device = self.d3d11_device.as_ref().ok_or_else(|| {
            EngineError::InvalidState(
                "D3D11VA frame but no shared device — engine_create(D3D11) was not used".into(),
            )
        })?;

        let d3d_frame =
            match engine_interop::windows_d3d11va_d3d::import_d3d11va_to_d3d(&frame, device) {
                Ok(native) => native,
                Err(import_err) => {
                    if !engine_interop::windows_d3d11va_d3d::should_stage_after_import_error(
                        &import_err,
                    ) {
                        return Err(EngineError::from(import_err));
                    }
                    tracing::debug!(
                        error = %import_err,
                        "d3d11va zero-copy import failed; falling back to staging readback upload"
                    );
                    let cpu = engine_interop::windows_d3d11va_d3d::readback_d3d11va_to_cpu(
                        &frame, device,
                    )
                    .map_err(EngineError::from)?;
                    // `frame` (and its decoder-pool surface) releases when it
                    // drops at function end — the synchronous copy above already
                    // holds no reference, so Tier 1 pins the slot for less time
                    // than Tier 0 holds the import (docs/14 §5).
                    D3dFrame::upload_cpu_frame(device, &cpu).map_err(EngineError::from)?
                }
            };

        Ok(OutputFrame {
            native_handle: d3d_frame.resource_ptr,
            width: d3d_frame.width,
            height: d3d_frame.height,
            pts_seconds: frame.pts_seconds(),
            color: frame.color_metadata.clone(),
            crop: frame.crop,
            orientation: frame.orientation,
            sar: frame.sar,
            d3d_frame: Some(d3d_frame),
            // No closure needed: the `d3d_frame` field drops (COM release,
            // thread-safe) with the `OutputFrame` wherever that happens.
            recycle_drop: None,
        })
    }

    /// D3D11VA → D3D12 (Windows + `d3d11` + `d3d12` features, D3D12 device
    /// attached). Tier 1 only — there is no native D3D12 decode interop in
    /// v1 (2026-10-12 decision): D3D11 staging readback
    /// (`readback_d3d11va_to_cpu`) → `CpuFrame` → committed-resource upload
    /// (`D3dFrame::upload_cpu_frame_d3d12`), all on the same render thread
    /// (§8 — blocking calls stay here, no new threads). No D3D12 readback
    /// heap (docs/14 §4b).
    ///
    /// Same warning discipline as the arms above (docs/14 §10.5): no bus
    /// warning here — readback/upload errors propagate as `Err` into the
    /// existing warned-once render-loop path, so no new warning state. The
    /// uploaded frame flows through the same `OutputFrame` / `D3dFrame`
    /// shape as native (single construction below): the upload resource is
    /// single-slice at container dims, and `native_handle` is the borrowed
    /// `ID3D12Resource *` view the embedder samples (docs/24 §2.1).
    ///
    /// `frame` (and its decoder-pool surface) releases when it drops at
    /// function end — the synchronous readback + upload above already hold
    /// no reference, so Tier 1 pins the slot for less time than a native
    /// import would hold it (docs/14 §5).
    ///
    /// Box-gated: the baseline box has no D3D12 (docs/20 §5.4), so this arm
    /// is compile-checked only (msvc target) until a newer-than-HD2500
    /// Windows box runs it. Nothing here is validated or profiled on Linux.
    #[cfg(all(target_os = "windows", feature = "d3d11", feature = "d3d12"))]
    fn render_d3d11va_to_d3d12(
        &mut self,
        frame: HwFrame,
        d3d12: &D3d12Device,
    ) -> Result<OutputFrame, EngineError> {
        let d3d11 = self.d3d11_device.as_ref().ok_or_else(|| {
            EngineError::InvalidState(
                "D3D11VA frame on a D3D12 context but no shared D3D11 device for staging readback"
                    .into(),
            )
        })?;
        let cpu = engine_interop::windows_d3d11va_d3d::readback_d3d11va_to_cpu(&frame, d3d11)
            .map_err(EngineError::from)?;
        let d3d_frame = D3dFrame::upload_cpu_frame_d3d12(d3d12, &cpu).map_err(EngineError::from)?;

        Ok(OutputFrame {
            native_handle: d3d_frame.resource_ptr,
            width: d3d_frame.width,
            height: d3d_frame.height,
            pts_seconds: frame.pts_seconds(),
            color: frame.color_metadata.clone(),
            crop: frame.crop,
            orientation: frame.orientation,
            sar: frame.sar,
            d3d_frame: Some(d3d_frame),
            // No closure needed: the `d3d_frame` field drops (COM release,
            // thread-safe) with the `OutputFrame` wherever that happens.
            recycle_drop: None,
        })
    }

    /// D3D11VA frames on Windows builds without the `d3d11` feature cannot
    /// be presented yet (same dual-definition pattern as `render_vaapi`).
    #[cfg(all(target_os = "windows", not(feature = "d3d11")))]
    fn render_d3d11va(&mut self, frame: HwFrame) -> Result<OutputFrame, EngineError> {
        let _ = frame;
        Err(EngineError::InteropError(
            "D3D11VA rendering requires Windows + the 'd3d11' feature".into(),
        ))
    }

    /// VA-API frames on builds without the full render stack (interop +
    /// libplacebo) cannot be presented yet.
    #[cfg(not(all(
        feature = "linux-vaapi-vulkan",
        feature = "libplacebo",
        target_os = "linux"
    )))]
    fn render_vaapi(&mut self, _frame: HwFrame) -> Result<OutputFrame, EngineError> {
        Err(EngineError::InteropError(
            "VAAPI→Vulkan rendering requires the 'linux-vaapi-vulkan' + 'libplacebo' features"
                .into(),
        ))
    }

    /// NVDEC frames on builds without the full render stack (interop +
    /// libplacebo) cannot be presented yet (same dual-definition pattern as
    /// `render_vaapi`).
    #[cfg(not(all(
        feature = "linux-nvdec-vulkan",
        feature = "libplacebo",
        target_os = "linux"
    )))]
    fn render_nvdec(&mut self, _frame: HwFrame) -> Result<OutputFrame, EngineError> {
        Err(EngineError::InteropError(
            "NVDEC→Vulkan rendering requires the 'linux-nvdec-vulkan' + 'libplacebo' features"
                .into(),
        ))
    }

    /// VideoToolbox → Metal (macOS). Tier 0 is the zero-copy texture-cache
    /// import (`import_videotoolbox_to_metal`: `CVMetalTextureCache` per
    /// mpv `video/out/hwdec/hwdec_vt_pl.m:118-123` create, `:238-250`
    /// per-plane textures, `:266` get; Mac-box rewrite pending, see
    /// docs/30-hw-decode-apple.md; mpv `video/out/hwdec/hwdec_vt.c:59-140`
    /// map/unmap orchestration via `interop_map`/`interop_unmap`,
    /// `:225` plane-count assert).
    ///
    /// Tier 1 (docs/14 §7 rule 2, §4c): when the import fails, the frame
    /// falls back per-frame to `readback_videotoolbox_to_cpu` (Apple lock
    /// contract: `CVPixelBufferLockBaseAddress(ReadOnly)` blocks until decode
    /// completes — the row's entire sync story, §8 — then per-plane memcpy +
    /// unlock) on the same render thread (no new threads). The fallback stays
    /// silent: `tracing::debug` only, never a bus warning (docs/14 §10.5).
    /// Readback errors propagate as `Err` into the existing warned-once
    /// render-loop path — no new warning state.
    ///
    /// PHASE-3 GAP (explicit): the Metal CPU-upload helper
    /// (`newBufferWithBytes` + blit into the texture-cache-imported texture,
    /// docs/14 §6) lives in the Metal backend crate (`gpu-metal/src/upload.rs`
    /// per §9 steps 5–6) and is WIRED here: a successful readback flows into
    /// [`upload_readback_to_metal`](Self::upload_readback_to_metal) below
    /// (`CpuFrame` pix_fmt gate → `upload_plan_for_frame` → per-plane
    /// `upload_plane_to_texture`). The per-plane calls fail closed until the
    /// Phase-3 device/cache wiring provides live handles, and the
    /// destination-gap terminator names the missing piece — fail-clean into
    /// the warned-once path, never a silently skipped frame. The readback
    /// still runs on hardware: it validates the lock/copy arm end to end
    /// where the stub Tier 0 cannot. Helper ≠ import: the Tier-0
    /// texture-cache import above stays a stub (`NotBuilt`) until the Mac box
    /// lands it (docs/30 §6 row 1); closing the destination gap is a
    /// `gpu-metal`/cache task, and this arm's shape (import → readback →
    /// upload tail) does not change when it lands.
    ///
    /// COMPILE-UNVERIFIABLE-HERE: macOS-only (`target_os = "macos"`).
    /// Nothing in this arm compiles on the Linux VM (the `VideoToolbox`
    /// handle variant, the `macos_videotoolbox_metal` module, and the
    /// `metal_device` field are all macOS-gated). macOS CI must run
    /// `cargo check -p engine-ffi` plus the `videotoolbox_*` test below.
    /// The macOS box enables the readback row explicitly with
    /// `--features engine-interop/macos-videotoolbox-metal` (same deliberate
    /// non-coupling as the Windows `d3d11` + `windows-d3d11va-d3d` pair: no
    /// FFI feature implies the FFmpeg-linked row); without it the module
    /// stubs fail loud (`NotBuilt`), never silent.
    #[cfg(target_os = "macos")]
    fn render_videotoolbox(&mut self, frame: HwFrame) -> Result<OutputFrame, EngineError> {
        let device = self.metal_device.as_ref().ok_or_else(|| {
            EngineError::InvalidState(
                "VideoToolbox frame but no Metal device — engine_metal_wrap_device was not used"
                    .into(),
            )
        })?;

        let metal_frame =
            engine_interop::macos_videotoolbox_metal::import_videotoolbox_to_metal(&frame, device);
        let metal_frame = match metal_frame {
            Ok(metal_frame) => metal_frame,
            Err(import_err) => {
                tracing::debug!(
                    error = %import_err,
                    "videotoolbox zero-copy import failed; falling back to readback upload"
                );
                let cpu =
                    engine_interop::macos_videotoolbox_metal::readback_videotoolbox_to_cpu(&frame)
                        .map_err(EngineError::from)?;
                // `frame` (and its retained `CVPixelBuffer`) releases when it
                // drops at function end — the synchronous lock/copy above
                // already holds no reference, so Tier 1 pins the surface for
                // less time than Tier 0 holds the texture (docs/14 §5).
                return Self::upload_readback_to_metal(&frame, &cpu);
            }
        };

        Ok(OutputFrame {
            native_handle: metal_frame.mtl_texture as *mut c_void,
            width: metal_frame.width,
            height: metal_frame.height,
            pts_seconds: frame.pts_seconds(),
            color: frame.color_metadata.clone(),
            crop: frame.crop,
            orientation: frame.orientation,
            sar: frame.sar,
            d3d_frame: None,
            // No `MetalFrame` field on `OutputFrame`: the retained texture
            // is released when this closure runs wherever the `OutputFrame`
            // itself drops. Tier 0 never succeeds while the import is a
            // stub, so this tail is construction-verified only until Phase 3.
            recycle_drop: Some(Box::new(move || drop(metal_frame))),
        })
    }

    /// Tier-1 VideoToolbox→Metal upload tail (macOS only): owned `CpuFrame`
    /// → per-plane `MTLTexture`s via the Metal upload helper
    /// (`upload_plan_for_frame` + per-plane `upload_plane_to_texture`,
    /// docs/14 §6 and §9 step 6, `gpu-metal/src/upload.rs`).
    ///
    /// Wiring shape (the softbuffer-arm pattern): read the `CpuFrame`, build
    /// an upload plan, call the helper per plane into the cached textures.
    /// The `CpuFrame` pix_fmt gates first (anything outside NV12/P010 is
    /// `UnsupportedFormat` — the Tier-2-fallthrough spelling, docs/14 §4c);
    /// the plan then validates the dims/geometry; each plane's staging length
    /// is re-checked against its `BlitCopy` before the call. Helper errors
    /// propagate as `Err` into the existing warned-once render-loop path — no
    /// new warning state (docs/14 §10.5).
    ///
    /// LIVE-IMPORT GAP (explicit, unchanged): the destination textures live
    /// in the Tier-0 texture cache, whose import is still a stub
    /// (`import_videotoolbox_to_metal` returns `NotBuilt`) — helper ≠ import.
    /// No live device/queue/texture handles exist yet (device wrapper +
    /// cache wiring are Phase-3, docs/30 §6 rows 1/4), so the per-plane calls
    /// below pass nulls, which BOTH helper arms reject via their null guard
    /// before any dereference — fail-clean into the warned-once path, never
    /// silent, never UB (see SAFETY). When the cache wiring lands, only the
    /// three nulls become live handles and the destination-gap terminator
    /// becomes the cached-texture `OutputFrame`; this tail's shape (readback
    /// → plan → helper per plane) does not change.
    ///
    /// COMPILE-UNVERIFIABLE-HERE: macOS-only; the Linux VM compiles it out
    /// entirely (same pattern as `render_videotoolbox`). macOS CI must check
    /// it. The Linux-run contract test `metal_upload_helper_nulls_fail_closed`
    /// below pins the exact property this tail relies on (nulls → clean
    /// `Metal` error, never success, never a panic) against the stub arm,
    /// whose signature is identical to the live one.
    #[cfg(target_os = "macos")]
    fn upload_readback_to_metal(
        frame: &HwFrame,
        cpu: &engine_decode::CpuFrame,
    ) -> Result<OutputFrame, EngineError> {
        use engine_gpu_metal::upload::{
            blit_copy_for_plane, upload_plan_for_frame, upload_plane_to_texture, UploadPixelFormat,
        };

        let format = match cpu.pix_fmt {
            engine_decode::CpuFrame::PIX_FMT_NV12 => UploadPixelFormat::Nv12,
            engine_decode::CpuFrame::PIX_FMT_P010 => UploadPixelFormat::P010,
            other => {
                return Err(EngineError::InteropError(format!(
                    "VideoToolbox Tier-1 upload: unsupported pixel format {other} (v1: NV12/P010 only)"
                )));
            }
        };
        let plan =
            upload_plan_for_frame(format, cpu.width, cpu.height).map_err(EngineError::from)?;
        for plane in 0..2 {
            let copy = blit_copy_for_plane(&plan, plane).map_err(EngineError::from)?;
            if cpu.planes[plane].len() != copy.source_bytes_per_image {
                return Err(EngineError::InteropError(format!(
                    "VideoToolbox Tier-1 upload: plane {plane} holds {} bytes, plan stages {}",
                    cpu.planes[plane].len(),
                    copy.source_bytes_per_image
                )));
            }
            // SAFETY: `src` points at `copy.source_bytes_per_image` readable
            // bytes (length-checked just above; the `CpuFrame` outlives the
            // call). `device`/`queue`/`texture` are null — deliberately: no
            // live handles exist yet (see gap note above). Both helper arms
            // null-guard all four pointers before any dereference, so the
            // call fails closed with a diagnostic and performs no Metal work;
            // no UB occurs on any config. Replace the three nulls with the
            // borrowed handles (docs/24 §1.4 borrow rule — never
            // retained/released here) when the device/cache wiring lands.
            unsafe {
                upload_plane_to_texture(
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    &copy,
                    cpu.planes[plane].as_ptr(),
                )
            }
            .map_err(EngineError::from)?;
        }
        // Destination textures live in the Phase-3 texture cache (Tier-0
        // import, still a stub — helper ≠ import). Without them there is no
        // `MTLTexture` to hand the embedder: fail clean with the precise
        // missing piece named, never a fabricated handle, never silent.
        Err(EngineError::InteropError(format!(
            "VideoToolbox Tier-1 upload: no cached MTLTexture destination for {}x{} frame (Phase-3 texture-cache wiring)",
            frame.width, frame.height
        )))
    }

    // ── Tier-3 engage path (methods; the pure probe + mapping live at ──────
    // module level above `Renderer` — Rust forbids enums in `impl` blocks) ──

    /// Whether a GPU upload pipeline is attached (Tier-2 sink available).
    /// `false` on builds without the render stack (no pipeline field exists).
    #[cfg(feature = "cpu-present")]
    fn gpu_pipeline_attached(&self) -> bool {
        #[cfg(feature = "libplacebo")]
        {
            self.pipeline.is_some()
        }
        #[cfg(not(feature = "libplacebo"))]
        {
            false
        }
    }

    /// Materialise the owned Tier-3 `CpuFrame` from a software frame.
    ///
    /// FFmpeg-linked builds copy the NV12/P010 planes (with native strides)
    /// out of the live `AVFrame`, exactly like the Tier-2 path above. Builds
    /// without FFmpeg decode have no live bytes to copy — fail clean so the
    /// caller falls back to passthrough (same dual-definition pattern as the
    /// `render_vaapi` stub above). The `any(...)` proxy is exact:
    /// `engine-decode/ffmpeg` is enabled in this crate only through
    /// `linux-vaapi-vulkan` / `linux-nvdec-vulkan`.
    #[cfg(all(
        feature = "cpu-present",
        any(feature = "linux-vaapi-vulkan", feature = "linux-nvdec-vulkan")
    ))]
    fn materialize_tier3_cpu(frame: &HwFrame) -> Result<engine_decode::CpuFrame, EngineError> {
        frame.to_cpu_frame().map_err(EngineError::from)
    }

    /// Stub for `cpu-present` builds without FFmpeg decode (mirrors the
    /// `render_vaapi` stub above): no live `AVFrame` exists, so there are no
    /// Tier-3 bytes — fail clean into the passthrough, never silent.
    #[cfg(all(
        feature = "cpu-present",
        not(any(feature = "linux-vaapi-vulkan", feature = "linux-nvdec-vulkan"))
    ))]
    fn materialize_tier3_cpu(frame: &HwFrame) -> Result<engine_decode::CpuFrame, EngineError> {
        let _ = frame;
        Err(EngineError::InteropError(
            "Tier-3 CPU present needs software frame bytes (build without FFmpeg decode)".into(),
        ))
    }

    /// Tier-3 engage attempt: present the software frame through the attached
    /// CPU presenter. `Ok(())` = pixels reached the OS surface (the caller
    /// still queues the passthrough payload below so queue/acquire/release
    /// keep working — single `OutputFrame` construction, no second tail).
    /// `Err` = debug-logged by the caller, which falls back to passthrough:
    /// fail-clean, never a dropped frame, never a bus warning from here (the
    /// render-loop warned-once path covers observability, docs/14 §10.5).
    #[cfg(feature = "cpu-present")]
    fn present_tier3(&mut self, frame: &HwFrame) -> Result<(), EngineError> {
        let presenter = self.cpu_presenter.as_mut().ok_or_else(|| {
            EngineError::InvalidState(
                "Tier-3 CPU present selected but no presenter attached".into(),
            )
        })?;
        let cpu = Self::materialize_tier3_cpu(frame)?;
        let (y_plane, y_stride, uv_plane, uv_stride, width, height) = tier3_present_args(&cpu);
        // `PresentError` has no `EngineError` conversion (no inter-crate
        // edge for a fallback path) — map it at this boundary with the
        // Tier-3 label intact.
        let present = |e: engine_present::PresentError| {
            EngineError::InteropError(format!("Tier-3 CPU present failed: {e}"))
        };
        match tier3_upload_format(cpu.pix_fmt)? {
            Tier3Format::Nv12 => {
                presenter
                    .present_nv12(y_plane, y_stride, uv_plane, uv_stride, width, height)
                    .map_err(present)?;
            }
            Tier3Format::P010 => {
                presenter
                    .present_p010(y_plane, y_stride, uv_plane, uv_stride, width, height)
                    .map_err(present)?;
            }
        }
        tracing::debug!(width, height, "Tier-3 CPU present engaged");
        Ok(())
    }

    /// Software frames: Tier-2 upload when the render stack is present,
    /// CPU passthrough otherwise.
    ///
    /// With `linux-vaapi-vulkan` + `libplacebo` (which implies
    /// `engine-decode/ffmpeg`, so [`HwFrame::to_cpu_frame`] exists) and an
    /// attached pipeline, the software bytes are materialised to a
    /// [`CpuFrame`](engine_decode::CpuFrame) and run through the shared
    /// [`RenderPipeline::render_software_upload`](engine_render::RenderPipeline::render_software_upload)
    /// tail — the same entry point as the Tier-1 per-frame fallback in
    /// [`render_vaapi`](Self::render_vaapi) (docs/14 §6: Tier 1 and Tier 2
    /// differ only in where the bytes came from). The resulting `VkImage`
    /// rides in the [`OutputFrame`] exactly like a VAAPI render.
    ///
    /// Without the render stack (stub builds, or no `engine_init_renderer`
    /// yet — including every headless harness), the Tier-3 branch below gets
    /// the first chance when the `cpu-present` fallback is built and a
    /// presenter is attached; otherwise the frame passes through
    /// with a CPU-side payload: `native_handle` is NOT a GPU texture until
    /// the upload lands (Step 3 of docs/05-next-steps.md). This keeps the
    /// queue/acquire/release plumbing testable headlessly. A `to_cpu_frame`
    /// failure (non-NV12/P010 software format, no live AVFrame) also falls
    /// back to passthrough — `tracing::debug`, never a second warning.
    ///
    /// On a D3D11 context (Windows + `d3d11`, device attached) the Tier-2
    /// D3D11 arm at the top of the body runs first: `to_cpu_frame` (retrying
    /// planar YUV420P via `cpu_frame_from_software`) →
    /// `D3dFrame::upload_cpu_frame` → `D3dFrame` (Bug-3 fix, docs/38 item
    /// 1). It mirrors the Tier-1 tail in
    /// [`render_d3d11va`](Self::render_d3d11va): the uploaded texture rides
    /// in the [`OutputFrame`] with `d3d_frame: Some`, so the converter `blt`
    /// and the embedder sample it identically to a native import. No
    /// device, no uploadable bytes, or a failed upload all fall closed
    /// into the existing passthrough below.
    pub(crate) fn render_software(&mut self, frame: HwFrame) -> Result<OutputFrame, EngineError> {
        // Tier-2 SW decode → D3D11 upload arm (Bug-3 fix, docs/38 item 1).
        //
        // Shape: `to_cpu_frame` materialises the owned NV12/P010 bytes out
        // of the live `AVFrame` — or, when it rejects planar YUV420P
        // (MPEG-4 SW decode), the `cpu_frame_from_software` retry repacks
        // those bytes to NV12 first — `D3dFrame::upload_cpu_frame` re-uploads
        // them with `UpdateSubresource` into a single-slice texture at
        // container dims, and the frame flows through the SAME `OutputFrame`
        // / `D3dFrame` / present tail as a native import (single
        // construction below — no second present tail), exactly like the
        // Tier-1 staging tail in `render_d3d11va` (docs/14 §6: Tier 1 and
        // Tier 2 differ only in where the bytes came from; mpv
        // `video/out/vo_gpu_next.c:979-1113` `map_frame` falls through to
        // the plain software-upload path with the same frame construction
        // when there is no hwdec mapper).
        //
        // Warning discipline (docs/14 §10.5): the engagement stays silent
        // (`tracing::debug` only, never a bus warning); failures propagate
        // nowhere new — they fall closed into the passthrough below, and
        // the existing warned-once paths (`warned_software` here, the
        // render-loop path for the downstream present refusal) cover
        // observability. No new warning state.
        //
        // cfg rationale: `to_cpu_frame` lives behind
        // `engine-decode/ffmpeg`, which in this crate is enabled through
        // `linux-vaapi-vulkan` / `linux-nvdec-vulkan` or, on the Windows
        // box that owns a FFmpeg sysroot, `d3d11-sw-upload` (same proxy
        // as `materialize_tier3_cpu` below). The `d3d11` feature
        // deliberately does NOT imply it (see `[features]` in
        // `ffi/Cargo.toml`: coupling it would force a Windows FFmpeg
        // sysroot onto the sysroot-free msvc cross-check). Every new line
        // below compiles out off this triple, so Linux/stub/msvc-alone
        // builds behave byte-identically to before.
        #[cfg(all(
            target_os = "windows",
            feature = "d3d11",
            any(
                feature = "linux-vaapi-vulkan",
                feature = "linux-nvdec-vulkan",
                feature = "d3d11-sw-upload"
            )
        ))]
        if let Some(device) = self.d3d11_device.as_ref() {
            // MPEG-4 gap (docs/38 item 1): software decode vends planar
            // YUV420P, which `to_cpu_frame` rejects (NV12/P010 gate) — retry
            // through the YUV420P→NV12 repack before falling to passthrough.
            // NV12/P010 frames take the first arm exactly as before (the
            // retry never runs for them); anything the repack also rejects
            // keeps the same debug + passthrough spelling below.
            let cpu = match frame.to_cpu_frame() {
                Ok(cpu) => Ok(cpu),
                Err(_) => frame.cpu_frame_from_software(),
            };
            match cpu {
                Ok(cpu) => match D3dFrame::upload_cpu_frame(device, &cpu) {
                    Ok(d3d_frame) => {
                        return Ok(OutputFrame {
                            native_handle: d3d_frame.resource_ptr,
                            width: d3d_frame.width,
                            height: d3d_frame.height,
                            pts_seconds: frame.pts_seconds(),
                            color: frame.color_metadata.clone(),
                            crop: frame.crop,
                            orientation: frame.orientation,
                            sar: frame.sar,
                            d3d_frame: Some(d3d_frame),
                            // No closure needed: the `d3d_frame` field drops
                            // (COM release, thread-safe) with the
                            // `OutputFrame` wherever that happens — same as
                            // the Tier-1 tail in `render_d3d11va`.
                            recycle_drop: None,
                        });
                    }
                    Err(e) => {
                        tracing::debug!(
                            error = %e,
                            "software d3d11 upload failed; falling back to CPU passthrough"
                        );
                    }
                },
                Err(e) => {
                    tracing::debug!(
                        error = %e,
                        "software to_cpu_frame failed; falling back to CPU passthrough"
                    );
                }
            }
        }

        #[cfg(all(feature = "linux-vaapi-vulkan", feature = "libplacebo"))]
        if let Some(pipeline) = self.pipeline.as_mut() {
            match frame.to_cpu_frame() {
                Ok(cpu) => {
                    let params = engine_render::RenderParams {
                        output_width: frame.width,
                        output_height: frame.height,
                        color: frame.color_metadata.clone(),
                        hdr_tonemapping: false,
                        deband: true,
                        scale_filter: String::new(),
                    };
                    let out = pipeline
                        .pipeline
                        .render_software_upload(&cpu, &params)
                        .map_err(|e| EngineError::GpuError {
                            backend: "render".into(),
                            msg: e.to_string(),
                        })?;
                    return Ok(OutputFrame {
                        native_handle: out.vk_image as *mut c_void,
                        width: out.width,
                        height: out.height,
                        pts_seconds: frame.pts_seconds(),
                        color: frame.color_metadata.clone(),
                        crop: frame.crop,
                        orientation: frame.orientation,
                        sar: frame.sar,
                        d3d_frame: None,
                        recycle_drop: Some(Box::new(move || drop(out))),
                    });
                }
                Err(e) => {
                    tracing::debug!(
                        error = %e,
                        "software to_cpu_frame failed; falling back to CPU passthrough"
                    );
                }
            }
        }

        // Tier-3 CPU-present sink (docs/29 §2a): the frame cannot take a GPU
        // path (no pipeline took it above — including every headless
        // harness). When the `cpu-present` fallback is built AND a presenter
        // is attached, the already-materialised Tier-3 `CpuFrame` goes to the
        // present-side `present_nv12` / `present_p010` entries instead of
        // libplacebo. Exactly ONE transition warning per session through the
        // existing warned-once path (docs/14 §10.5) — per-frame presents stay
        // silent. Any failure falls through to the legacy passthrough below:
        // fail-clean, never a dropped frame. Default builds compile this
        // block out and behave exactly as before.
        #[cfg(feature = "cpu-present")]
        if probe_present_tier(self.gpu_pipeline_attached(), self.cpu_presenter.is_some())
            == PresentTier::CpuPresent
        {
            if !self.warned_software {
                self.warned_software = true;
                tracing::warn!(
                    "no GPU path available, using CPU present (Tier-3 softbuffer fallback)"
                );
            }
            if let Err(e) = self.present_tier3(&frame) {
                tracing::debug!(
                    error = %e,
                    "Tier-3 CPU present failed; falling back to CPU passthrough"
                );
            }
        }

        if !self.warned_software {
            self.warned_software = true;
            tracing::warn!(
                w = frame.width,
                h = frame.height,
                "software frame CPU passthrough (no render pipeline — call engine_init_renderer for GPU upload)"
            );
        }

        let payload = Arc::new(SoftFramePayload {
            width: frame.width,
            height: frame.height,
            pts_seconds: frame.pts_seconds(),
        });
        let keep_alive = Arc::clone(&payload);

        Ok(OutputFrame {
            native_handle: Arc::as_ptr(&payload) as *mut c_void,
            width: frame.width,
            height: frame.height,
            pts_seconds: frame.pts_seconds(),
            color: frame.color_metadata.clone(),
            crop: frame.crop,
            orientation: frame.orientation,
            sar: frame.sar,
            d3d_frame: None,
            recycle_drop: Some(Box::new(move || {
                drop(keep_alive);
            })),
        })
    }
}

impl Default for Renderer {
    fn default() -> Self {
        Self::new()
    }
}

/// CPU-side payload backing a software-passthrough `OutputFrame`.
struct SoftFramePayload {
    width: u32,
    height: u32,
    pts_seconds: f64,
}
