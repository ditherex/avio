//! Linux: NVDEC decode surface → Vulkan via CUDA↔Vulkan external memory (fast path).
//!
//! # Import path
//!
//! 1. The NVDEC decoder exposes a `CUdeviceptr` for each decoded surface.
//! 2. Use `VK_NV_external_memory_capabilities` + `VK_NV_external_memory` (or
//!    the `KHR` equivalents on newer drivers) to import the CUDA device pointer
//!    directly as a `VkDeviceMemory` — no DMA-BUF hop required.
//!
//! This path is optional: when unavailable, fall back to DMA-BUF via
//! [`super::linux_vaapi_vulkan`].
//!
//! # References (to be filled in from mpv source)
//!
//! * mpv: `video/out/vulkan/utils.c` — cuda interop helpers
//! * CUDA-Vulkan interop spec: `VK_KHR_external_memory` + cudaExternalMemoryHandleType
//!
//! # Tier-1 readback arm (docs/14 §4d)
//!
//! [`readback_nvdec_to_cpu`] downloads an NVDEC surface to owned CPU bytes
//! (`CpuFrame`) for the per-frame Tier-0→Tier-1 fallback. Sequence (mpv
//! oracle `video/out/hwdec/hwdec_cuda.c:230-284` `mapper_map`, ported
//! device→host instead of device→array):
//!
//! 1. `cuCtxPushCurrent` (render thread blocks in the sync copy — §8).
//! 2. Synchronous `cuMemcpy2D` per plane (v1; mpv uses `cuMemcpy2DAsync`
//!    + `cuStreamSynchronize` — the async variant is a later optimisation).
//! 3. `cuCtxPopCurrent` on every path (mpv's `eret` pattern).
//!
//! `srcPitch` (device) and `dstPitch` (host) are never assumed equal.

use crate::InteropError;
use engine_decode::hw_frame::{CpuFrame, HwFrame, HwSurfaceHandle};
use engine_gpu_vulkan::VulkanDevice;

/// Import an NVDEC surface into Vulkan via CUDA external memory (zero-copy).
pub fn import_nvdec_to_vulkan(
    frame: &HwFrame,
    device: &VulkanDevice,
) -> Result<engine_gpu_vulkan::VulkanFrame, InteropError> {
    let HwSurfaceHandle::Nvdec { cu_device_ptr } = &frame.handle else {
        return Err(InteropError::SurfaceTypeMismatch {
            expected: "nvdec".into(),
            got: format!("{:?}", frame.handle),
        });
    };

    tracing::debug!(
        cu_device_ptr,
        "importing NVDEC surface into Vulkan via CUDA ext memory"
    );

    // ── Step 1: cuMemGetHandleForAddressRange (CUDA 11.1+) ────────────────
    // TODO(Phase 5 / NVDEC fast path):
    //   cuMemGetHandleForAddressRange → HANDLE (Windows) or fd (Linux POSIX fd)
    //   VkImportMemoryFdInfoKHR / VkImportMemoryWin32HandleInfoKHR

    let _ = (cu_device_ptr, device);

    Err(InteropError::NotBuilt(
        "linux_nvdec_vulkan not yet implemented".into(),
    ))
}

// ── Tier-1 NVDEC readback arm (docs/14 §4d) ─────────────────────────────────
//
// `readback_nvdec_to_cpu` downloads an NVDEC surface to owned CPU bytes
// (`CpuFrame`). Oracle: mpv `video/out/hwdec/hwdec_cuda.c:242-270`
// (`mapper_map` — per-plane `CUDA_MEMCPY2D` + context push/pop discipline),
// ported device→host with the synchronous `cuMemcpy2D` (v1; the async +
// stream-sync variant is a deferred optimisation, not a correctness need).
//
// Cross-crate contract (decode-owned, read-only from here): the FFmpeg CUDA
// frame behind `HwSurfaceHandle::Nvdec` carries two plane device pointers
// (`data[0]` luma, `data[1]` chroma) plus per-plane pitches (`linesize`)
// — the same shape mpv reads as `mapper->src->planes[n]` / `stride[n]`
// (`hwdec_cuda.c:250-251`) and FFmpeg's own `cuda_transfer_data_from`
// (`libavutil/hwcontext_cuda.c`) consumes. The handle today exposes only
// the luma pointer (`decode/src/hw_frame.rs`), so the remaining copy inputs
// travel in [`NvdecReadbackLayout`], supplied by the caller that owns the
// decode-side knowledge. The §3 single-arg entry fails closed with an
// actionable message until decode extends the handle; the
// `*_with_layout` core is fully drivable (and box-provable) today.

// ── Decode-provided plane layout ───────────────────────────────────────────

/// Per-plane copy inputs the `Nvdec` handle does not carry.
///
/// `cu_device_ptr` (luma) comes from the frame handle; everything here must
/// come from the decode side (`AVFrame::data[1]`, `linesize[0..2]`, format,
/// and the `CUcontext` FFmpeg decodes with — `AVCUDADeviceContext.cuda_ctx`):
///
/// * `pix_fmt` — `AV_PIX_FMT_*` value (v1: NV12/P010 only, gated).
/// * `chroma_device_ptr` — `CUdeviceptr` for plane 1 (must be nonzero).
/// * `src_pitches` — device row stride in bytes per plane (never assumed
///   equal to each other or to the host stride).
/// * `cuda_context` — decode CUDA context to push around the copies (mpv
///   `hwdec_cuda.c:238`). `None` fails closed (a context-less copy would
///   only produce a loud driver error on the render thread).
#[derive(Debug, Clone, Copy)]
pub struct NvdecReadbackLayout {
    /// `AV_PIX_FMT_*` value (v1: NV12 and P010 only).
    pub pix_fmt: i32,
    /// `CUdeviceptr` for the chroma plane (plane 1).
    pub chroma_device_ptr: u64,
    /// Device row stride in bytes per plane.
    pub src_pitches: [usize; 2],
    /// Decode CUDA context (`CUcontext` as `u64`) for push/pop.
    pub cuda_context: Option<u64>,
}

// ── Pure gates (Linux; all builds) ──────────────────────────────────────────

/// §5 even-dimension rule, checked before touching the driver (headless).
#[cfg(all(target_os = "linux", any(test, feature = "linux-nvdec-vulkan")))]
fn validate_nvdec_dims(width: u32, height: u32) -> Result<(), InteropError> {
    if width == 0 || height == 0 || width % 2 != 0 || height % 2 != 0 {
        return Err(InteropError::UnsupportedFormat(format!(
            "NVDEC readback: invalid dimensions {width}x{height} (must be nonzero even)"
        )));
    }
    Ok(())
}

/// NV12/P010-only gate over decode pixel formats (§4d + §5).
///
/// Returns bytes-per-pixel for accepted formats; anything else is
/// `InteropError::UnsupportedFormat` so the caller falls through to Tier 2.
#[cfg(all(target_os = "linux", any(test, feature = "linux-nvdec-vulkan")))]
fn nvdec_pix_fmt_gate(pix_fmt: i32) -> Result<usize, InteropError> {
    match pix_fmt {
        CpuFrame::PIX_FMT_NV12 => Ok(1),
        CpuFrame::PIX_FMT_P010 => Ok(2),
        other => Err(InteropError::UnsupportedFormat(format!(
            "NVDEC readback: unsupported pixel format {other} (v1: NV12/P010 only)"
        ))),
    }
}

// ── Minimal CUDA driver-API shapes ──────────────────────────────────────────
//
// Shapes verified against the CUDA Driver API reference
// (`docs.nvidia.com/cuda/cuda-driver-api`, `CUDA_MEMCPY2D` field order +
// `CUmemorytype` values) and the mpv oracle's own loader contract
// (`video/out/hwdec/hwdec_cuda.h` → ffnvcodec `dynlink_loader.h`:
// `cuCtxPushCurrent/PopCurrent`, `cuMemcpy2DAsync`, `cuStreamSynchronize`,
// `cuGetErrorName/String`). `CUDA_MEMCPY2D` layout is stable since CUDA 3;
// the `*_pins` test pins our `repr(C)` spelling (size + key offsets).
//
// Symbols are resolved at runtime via `dlopen("libcuda.so.1")`, so neither
// `cargo check` nor the test link needs an NVIDIA driver or `-lcuda` —
// absence of the driver is a runtime `Other` error, never a build break.

/// `CUresult` — a plain `int` in `cuda.h`; `CUDA_SUCCESS == 0`.
#[cfg(all(target_os = "linux", any(test, feature = "linux-nvdec-vulkan")))]
type CuResult = i32;

/// `CUdeviceptr` — `unsigned long long` in `cuda.h` (an integer, not a pointer).
#[cfg(all(target_os = "linux", any(test, feature = "linux-nvdec-vulkan")))]
type CuDevicePtr = u64;

/// `CUcontext` — opaque handle; carried as `*mut c_void`, `u64` at the boundary.
#[cfg(all(target_os = "linux", any(test, feature = "linux-nvdec-vulkan")))]
type CuContext = *mut std::ffi::c_void;

/// `CUDA_SUCCESS` (`cuda.h`, stable ABI).
#[cfg(all(target_os = "linux", any(test, feature = "linux-nvdec-vulkan")))]
const CUDA_SUCCESS: CuResult = 0;

/// `CUmemorytype` values (`cuda.h`, stable ABI). `ARRAY` is pinned by tests
/// and kept for descriptor audit — v1 copies device→host only.
#[cfg(all(target_os = "linux", any(test, feature = "linux-nvdec-vulkan")))]
const CU_MEMORYTYPE_HOST: u32 = 0x01;
#[cfg(all(target_os = "linux", any(test, feature = "linux-nvdec-vulkan")))]
const CU_MEMORYTYPE_DEVICE: u32 = 0x02;
#[cfg(all(target_os = "linux", any(test, feature = "linux-nvdec-vulkan")))]
#[allow(dead_code)]
const CU_MEMORYTYPE_ARRAY: u32 = 0x03;

/// 2D copy descriptor (`CUDA_MEMCPY2D` in `cuda.h` / ffnvcodec
/// `dynlink_cuda.h` — field order pinned by the `memcpy2d_layout_pins` test).
#[cfg(all(target_os = "linux", any(test, feature = "linux-nvdec-vulkan")))]
#[repr(C)]
#[derive(Debug, Clone, Copy)]
struct CudaMemcpy2D {
    src_x_in_bytes: usize,
    src_y: usize,
    src_memory_type: u32,
    _src_pad: u32,
    src_host: *const std::ffi::c_void,
    src_device: CuDevicePtr,
    src_array: *const std::ffi::c_void,
    src_pitch: usize,
    dst_x_in_bytes: usize,
    dst_y: usize,
    dst_memory_type: u32,
    _dst_pad: u32,
    dst_host: *mut std::ffi::c_void,
    dst_device: CuDevicePtr,
    dst_array: *mut std::ffi::c_void,
    dst_pitch: usize,
    width_in_bytes: usize,
    height: usize,
}

// ── Per-plane copy plan (pure) ──────────────────────────────────────────────

/// One validated device→host plane copy: the `cuMemcpy2D` inputs for a
/// single NV12/P010 plane with fully independent src/dst pitches.
#[cfg(all(target_os = "linux", any(test, feature = "linux-nvdec-vulkan")))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct NvdecCopyPlane {
    /// Source `CUdeviceptr` (plane base).
    src_ptr: u64,
    /// Source (device) row stride in bytes — never assumed equal to dst.
    src_pitch: usize,
    /// Destination (host) row stride in bytes.
    dst_stride: usize,
    /// Content bytes per row (`width * bpp`).
    row_bytes: usize,
    /// Content rows (`height` luma, `height/2` chroma).
    rows: usize,
}

#[cfg(all(target_os = "linux", any(test, feature = "linux-nvdec-vulkan")))]
impl NvdecCopyPlane {
    /// Build the `cuMemcpy2D` descriptor: device→host, full plane from
    /// origin (`srcX/Y == dstX/Y == 0`, mpv `hwdec_cuda.c:248-258` shape).
    ///
    /// `dst` must point at `dst_stride * rows` writable bytes (checked by
    /// the caller — the mock asserts bounds, the real arm allocates exact
    /// buffers before copying).
    fn descriptor(&self, dst: *mut u8) -> CudaMemcpy2D {
        CudaMemcpy2D {
            src_x_in_bytes: 0,
            src_y: 0,
            src_memory_type: CU_MEMORYTYPE_DEVICE,
            _src_pad: 0,
            src_host: std::ptr::null(),
            src_device: self.src_ptr,
            src_array: std::ptr::null(),
            src_pitch: self.src_pitch,
            dst_x_in_bytes: 0,
            dst_y: 0,
            dst_memory_type: CU_MEMORYTYPE_HOST,
            _dst_pad: 0,
            dst_host: dst as *mut std::ffi::c_void,
            dst_device: 0,
            dst_array: std::ptr::null_mut(),
            dst_pitch: self.dst_stride,
            width_in_bytes: self.row_bytes,
            height: self.rows,
        }
    }
}

/// Validate + plan both plane copies (pure; headless-testable).
///
/// * Gates `pix_fmt` (NV12/P010) and nonzero-even dims.
/// * Rejects null device pointers (fail closed — never hand null to CUDA).
/// * Rejects `src_pitch < row_bytes` per plane independently (a lying or
///   misreported pitch must error, never shear).
/// * `dst_strides` are the host strides (compact in the orchestrator);
///   checked nonzero and `>= row_bytes` — equality with src is never assumed.
#[cfg(all(target_os = "linux", any(test, feature = "linux-nvdec-vulkan")))]
fn plan_nvdec_copies(
    width: u32,
    height: u32,
    pix_fmt: i32,
    src_ptrs: [u64; 2],
    src_pitches: [usize; 2],
    dst_strides: [usize; 2],
) -> Result<[NvdecCopyPlane; 2], InteropError> {
    let bpp = nvdec_pix_fmt_gate(pix_fmt)?;
    validate_nvdec_dims(width, height)?;
    let row_bytes = (width as usize)
        .checked_mul(bpp)
        .ok_or_else(|| InteropError::Other("NVDEC readback: width*bpp overflow".into()))?;
    let mut planes = [NvdecCopyPlane {
        src_ptr: 0,
        src_pitch: 0,
        dst_stride: 0,
        row_bytes: 0,
        rows: 0,
    }; 2];
    for plane in 0..2 {
        if src_ptrs[plane] == 0 {
            return Err(InteropError::Other(format!(
                "NVDEC readback: plane {plane} device pointer is null"
            )));
        }
        if src_pitches[plane] < row_bytes {
            return Err(InteropError::Other(format!(
                "NVDEC readback: plane {plane} device pitch {} narrower than row content {row_bytes}",
                src_pitches[plane]
            )));
        }
        if dst_strides[plane] < row_bytes {
            return Err(InteropError::Other(format!(
                "NVDEC readback: plane {plane} host stride {} narrower than row content {row_bytes}",
                dst_strides[plane]
            )));
        }
        let rows = CpuFrame::plane_height(height, plane).ok_or_else(|| {
            InteropError::Other(format!("NVDEC readback: bad plane index {plane}"))
        })? as usize;
        // Checked span guards: the driver (or a stale layout) must not cause
        // a wrapping copy window.
        src_pitches[plane]
            .checked_mul(rows)
            .ok_or_else(|| InteropError::Other("NVDEC readback: src_pitch*rows overflow".into()))?;
        dst_strides[plane].checked_mul(rows).ok_or_else(|| {
            InteropError::Other("NVDEC readback: dst_stride*rows overflow".into())
        })?;
        planes[plane] = NvdecCopyPlane {
            src_ptr: src_ptrs[plane],
            src_pitch: src_pitches[plane],
            dst_stride: dst_strides[plane],
            row_bytes,
            rows,
        };
    }
    Ok(planes)
}

// ── Download source seam (Linux) ────────────────────────────────────────────

/// HW-gated source of the plane copies: one synchronous download.
///
/// The trait is the headless test seam — `readback_nvdec_with_source` runs
/// the full orchestration (handle check → dims → gate → plan → download →
/// assemble) against scripted mocks, while the real `CudaDownload` needs an
/// NVIDIA driver (feature-gated below). No per-row prober lives here: tier
/// selection stays in `ffi/src/lib.rs` (this module's `AGENTS.md` boundary).
///
/// Implementations must write exactly `dst[plane].len()` bytes planned by
/// [`plan_nvdec_copies`] (compact `row_bytes`-wide content is NOT required —
/// the orchestrator allocates `dst_stride * rows` buffers and `CpuFrame::new`
/// revalidates them, so stride padding flows through intact).
#[cfg(all(target_os = "linux", any(test, feature = "linux-nvdec-vulkan")))]
trait NvdecDownload {
    fn download(
        &self,
        luma_ptr: u64,
        width: u32,
        height: u32,
        layout: &NvdecReadbackLayout,
        dst: &mut [Vec<u8>; 2],
    ) -> Result<(), InteropError>;
}

/// Shared orchestration for the real arm and the mock tests.
#[cfg(all(target_os = "linux", any(test, feature = "linux-nvdec-vulkan")))]
fn readback_nvdec_with_source(
    frame: &HwFrame,
    layout: &NvdecReadbackLayout,
    src: &dyn NvdecDownload,
) -> Result<CpuFrame, InteropError> {
    let luma_ptr = match &frame.handle {
        HwSurfaceHandle::Nvdec { cu_device_ptr } => *cu_device_ptr,
        other => {
            return Err(InteropError::SurfaceTypeMismatch {
                expected: "nvdec".into(),
                got: format!("{other:?}"),
            });
        }
    };
    // Pure checks first: bad input must never touch the driver (probed by
    // `seam_skips_driver_on_bad_input` asserting zero driver calls).
    validate_nvdec_dims(frame.width, frame.height)?;
    let bpp = nvdec_pix_fmt_gate(layout.pix_fmt)?;
    let row_bytes = frame.width as usize * bpp;
    let strides = [row_bytes, row_bytes];
    let src_ptrs = [luma_ptr, layout.chroma_device_ptr];
    // Plan validates pointers + pitches before any copy runs.
    plan_nvdec_copies(
        frame.width,
        frame.height,
        layout.pix_fmt,
        src_ptrs,
        layout.src_pitches,
        strides,
    )?;
    let mut dst = [
        vec![0u8; strides[0] * frame.height as usize],
        vec![0u8; strides[1] * frame.height as usize / 2],
    ];
    src.download(luma_ptr, frame.width, frame.height, layout, &mut dst)?;
    CpuFrame::new(
        frame.width,
        frame.height,
        layout.pix_fmt,
        dst,
        strides,
        frame.color_metadata.clone(),
        frame.pts_us,
    )
    .map_err(|e| InteropError::UnsupportedFormat(e.to_string()))
}

/// Tier-1 readback core with explicit decode-provided layout.
///
/// Runs synchronously on the render thread; the decoder surface is released
/// back to the pool when `frame` drops (the copies above hold no reference).
/// Error contract for the per-frame call site (`render_frame`):
/// * `SurfaceTypeMismatch` — wrong handle kind (programming error, no retry).
/// * `UnsupportedFormat` — NV12/P010 or dims gate (fall to Tier 2).
/// * `Other` — null pointers, pitch violations, or CUDA/driver failure
///   (skip the frame; the existing render-thread once-per-session warning
///   covers observability).
#[cfg(all(feature = "linux-nvdec-vulkan", target_os = "linux"))]
pub fn readback_nvdec_to_cpu_with_layout(
    frame: &HwFrame,
    layout: &NvdecReadbackLayout,
) -> Result<CpuFrame, InteropError> {
    readback_nvdec_with_source(frame, layout, &CudaDownload)
}

/// Stub for non-Linux / non-feature builds (mirrors the `import_*` stub).
#[cfg(not(all(feature = "linux-nvdec-vulkan", target_os = "linux")))]
pub fn readback_nvdec_to_cpu_with_layout(
    frame: &HwFrame,
    layout: &NvdecReadbackLayout,
) -> Result<CpuFrame, InteropError> {
    let _ = (frame, layout);
    Err(InteropError::NotBuilt(
        "readback_nvdec_to_cpu requires feature 'linux-nvdec-vulkan' on Linux".into(),
    ))
}

/// Tier-1 readback: NVDEC surface → owned `CpuFrame` (docs/14 §3 shape).
///
/// The `Nvdec` handle carries only the luma `CUdeviceptr`; chroma pointer,
/// device pitches, pixel format, and CUDA context are decode-owned (see the
/// module notes). Until decode extends the handle, this entry validates what
/// it can (handle kind, dims) and fails closed with an actionable message —
/// it never guesses pitches or formats. Callers that own the decode-side
/// knowledge use [`readback_nvdec_to_cpu_with_layout`].
#[cfg(all(feature = "linux-nvdec-vulkan", target_os = "linux"))]
pub fn readback_nvdec_to_cpu(frame: &HwFrame) -> Result<CpuFrame, InteropError> {
    match &frame.handle {
        HwSurfaceHandle::Nvdec { .. } => {}
        other => {
            return Err(InteropError::SurfaceTypeMismatch {
                expected: "nvdec".into(),
                got: format!("{other:?}"),
            });
        }
    }
    validate_nvdec_dims(frame.width, frame.height)?;
    Err(InteropError::Other(
        "NVDEC readback: plane layout unavailable (need decode-provided chroma \
         device pointer, device pitches, pixel format, and CUDA context); call \
         readback_nvdec_to_cpu_with_layout"
            .into(),
    ))
}

/// Stub for non-Linux / non-feature builds (mirrors the `import_*` stub).
#[cfg(not(all(feature = "linux-nvdec-vulkan", target_os = "linux")))]
pub fn readback_nvdec_to_cpu(frame: &HwFrame) -> Result<CpuFrame, InteropError> {
    let _ = frame;
    Err(InteropError::NotBuilt(
        "readback_nvdec_to_cpu requires feature 'linux-nvdec-vulkan' on Linux".into(),
    ))
}

// ── Real CUDA download (Linux + feature; HW-gated) ──────────────────────────
//
// Runtime-loaded `libcuda.so.1` (no link-time `-lcuda`, so feature builds and
// feature unit tests link and run on driverless boxes — the driver is only
// needed to *succeed*). Sequence mirrors mpv `mapper_map`
// (`hwdec_cuda.c:238-283`): push → sync `cuMemcpy2D` per plane → pop always.

/// `dlopen`/`dlsym`/`dlclose` (POSIX, stable ABI) — declared directly so no
/// new dependency is needed; `libc` is always linked.
#[cfg(all(feature = "linux-nvdec-vulkan", target_os = "linux"))]
mod dl {
    use std::ffi::c_void;
    use std::os::raw::{c_char, c_int};

    pub const RTLD_NOW: c_int = 2;

    unsafe extern "C" {
        pub fn dlopen(filename: *const c_char, flags: c_int) -> *mut c_void;
        pub fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
        pub fn dlclose(handle: *mut c_void) -> c_int;
    }
}

/// Resolved CUDA driver entry points used by the v1 copy path.
///
/// Sync `cuMemcpy2D` only — `cuMemcpy2DAsync` + `cuStreamSynchronize` (mpv's
/// shape) is the deferred optimisation (§4d). `cuInit` is resolved and
/// called (idempotent; FFmpeg inits first — mpv `hwdec_cuda.c:97` calls it
/// too); context creation is NOT done here — the decode context comes from
/// the layout (creating a second context would split the address space).
#[cfg(all(feature = "linux-nvdec-vulkan", target_os = "linux"))]
struct CudaFns {
    _lib: *mut std::ffi::c_void,
    cu_init: unsafe extern "C" fn(u32) -> CuResult,
    cu_ctx_push: unsafe extern "C" fn(CuContext) -> CuResult,
    cu_ctx_pop: unsafe extern "C" fn(*mut CuContext) -> CuResult,
    cu_memcpy_2d: unsafe extern "C" fn(*const CudaMemcpy2D) -> CuResult,
    cu_err_name: unsafe extern "C" fn(CuResult, *mut *const std::os::raw::c_char) -> CuResult,
    cu_err_string: unsafe extern "C" fn(CuResult, *mut *const std::os::raw::c_char) -> CuResult,
}

// SAFETY: function pointers + a dlopen handle are thread-safe to share for
// synchronous calls from the render thread (the only caller).
#[cfg(all(feature = "linux-nvdec-vulkan", target_os = "linux"))]
unsafe impl Send for CudaFns {}
#[cfg(all(feature = "linux-nvdec-vulkan", target_os = "linux"))]
unsafe impl Sync for CudaFns {}

#[cfg(all(feature = "linux-nvdec-vulkan", target_os = "linux"))]
impl Drop for CudaFns {
    fn drop(&mut self) {
        if !self._lib.is_null() {
            // SAFETY: handle came from our own `dlopen`.
            unsafe {
                dl::dlclose(self._lib);
            }
        }
    }
}

#[cfg(all(feature = "linux-nvdec-vulkan", target_os = "linux"))]
impl CudaFns {
    /// `dlopen("libcuda.so.1")` (fall back to `"libcuda.so"`) + `dlsym` the
    /// six v1 symbols. Missing driver/library/symbol → `Other` (never a
    /// build or link break — this is the box gate).
    fn load() -> Result<Self, InteropError> {
        // SAFETY: NUL-terminated literals; `dlopen`/`dlsym` take valid
        // pointers; null returns are checked before use.
        unsafe {
            let mut lib: *mut std::ffi::c_void = std::ptr::null_mut();
            for soname in [c"libcuda.so.1", c"libcuda.so"] {
                lib = dl::dlopen(soname.as_ptr(), dl::RTLD_NOW);
                if !lib.is_null() {
                    break;
                }
            }
            if lib.is_null() {
                return Err(InteropError::Other(
                    "NVDEC readback: libcuda.so.1 not loadable (no NVIDIA driver on this box)"
                        .into(),
                ));
            }
            macro_rules! sym {
                ($name:expr) => {{
                    let p = dl::dlsym(lib, ($name).as_ptr());
                    if p.is_null() {
                        dl::dlclose(lib);
                        return Err(InteropError::Other(format!(
                            "NVDEC readback: libcuda missing symbol {}",
                            ($name).to_string_lossy()
                        )));
                    }
                    p
                }};
            }
            Ok(Self {
                _lib: lib,
                cu_init: std::mem::transmute(sym!(c"cuInit")),
                cu_ctx_push: std::mem::transmute(sym!(c"cuCtxPushCurrent")),
                cu_ctx_pop: std::mem::transmute(sym!(c"cuCtxPopCurrent")),
                cu_memcpy_2d: std::mem::transmute(sym!(c"cuMemcpy2D")),
                cu_err_name: std::mem::transmute(sym!(c"cuGetErrorName")),
                cu_err_string: std::mem::transmute(sym!(c"cuGetErrorString")),
            })
        }
    }

    /// Best-effort `CUresult` → message (mpv `check_cu`, `hwdec_cuda.c:34-56`):
    /// error string, else error name, else the numeric code. Never fails.
    fn describe(&self, code: CuResult) -> String {
        // SAFETY: `cuGetErrorString/Name` write a valid or null pointer;
        // null is checked before `CStr::from_ptr`.
        unsafe {
            let mut ptr: *const std::os::raw::c_char = std::ptr::null();
            if (self.cu_err_string)(code, &mut ptr) == CUDA_SUCCESS && !ptr.is_null() {
                let s = std::ffi::CStr::from_ptr(ptr).to_string_lossy();
                if !s.is_empty() {
                    return format!("CUDA error {code}: {s}");
                }
            }
            let mut ptr: *const std::os::raw::c_char = std::ptr::null();
            if (self.cu_err_name)(code, &mut ptr) == CUDA_SUCCESS && !ptr.is_null() {
                let s = std::ffi::CStr::from_ptr(ptr).to_string_lossy();
                if !s.is_empty() {
                    return format!("CUDA error {code} ({s})");
                }
            }
            format!("CUDA error {code}")
        }
    }
}

/// Real [`NvdecDownload`]: push → sync `cuMemcpy2D` per plane → pop always.
///
/// BOX-GATED: needs `libcuda.so.1` + a live decode context + real device
/// pointers. Every failure maps to `InteropError::Other` with the driver's
/// own message (mpv `check_cu` shape).
#[cfg(all(feature = "linux-nvdec-vulkan", target_os = "linux"))]
struct CudaDownload;

#[cfg(all(feature = "linux-nvdec-vulkan", target_os = "linux"))]
impl NvdecDownload for CudaDownload {
    fn download(
        &self,
        luma_ptr: u64,
        width: u32,
        height: u32,
        layout: &NvdecReadbackLayout,
        dst: &mut [Vec<u8>; 2],
    ) -> Result<(), InteropError> {
        let ctx_raw = layout.cuda_context.ok_or_else(|| {
            InteropError::Other(
                "NVDEC readback: no CUDA context in layout (need the decode \
                 CUcontext for cuCtxPushCurrent; refusing to copy context-less)"
                    .into(),
            )
        })?;
        // Non-strided host layout: the orchestrator allocated compact
        // buffers (`stride == width * bpp`); re-derive + re-plan here so the
        // real path enforces the same invariants as the tested plan (the
        // orchestrator's plan call is the pre-copy gate; this is defense in
        // depth at the unsafe boundary). Dims first: the stride division
        // below must never see a zero height.
        validate_nvdec_dims(width, height)?;
        let bpp = nvdec_pix_fmt_gate(layout.pix_fmt)?;
        let row_bytes = width as usize * bpp;
        let strides = [
            dst[0].len() / height as usize,
            dst[1].len() / (height as usize / 2),
        ];
        let plans = plan_nvdec_copies(
            width,
            height,
            layout.pix_fmt,
            [luma_ptr, layout.chroma_device_ptr],
            layout.src_pitches,
            strides,
        )?;
        if strides[0] != row_bytes || strides[1] != row_bytes {
            return Err(InteropError::Other(
                "NVDEC readback: host buffers are not compact (internal invariant)".into(),
            ));
        }

        let cu = CudaFns::load()?;
        // SAFETY: every driver call below takes validated arguments —
        // nonzero device pointers, checked pitches/strides, live host
        // buffers (borrowed `dst`), and a caller-provided context. Each
        // `unsafe` block covers one call (`#![deny(unsafe_op_in_unsafe_fn)]`).
        unsafe {
            let st = (cu.cu_init)(0);
            if st != CUDA_SUCCESS {
                return Err(InteropError::Other(format!(
                    "NVDEC readback: cuInit failed: {}",
                    cu.describe(st)
                )));
            }
            let ctx = ctx_raw as CuContext;
            let st = (cu.cu_ctx_push)(ctx);
            if st != CUDA_SUCCESS {
                return Err(InteropError::Other(format!(
                    "NVDEC readback: cuCtxPushCurrent failed: {}",
                    cu.describe(st)
                )));
            }
            // Abort on the first failing plane (mpv `goto error`), but ALWAYS
            // pop the context (mpv's `eret` pattern at `:279`).
            let mut first_err: Option<InteropError> = None;
            for plane in 0..2 {
                if first_err.is_some() {
                    break;
                }
                let desc = plans[plane].descriptor(dst[plane].as_mut_ptr());
                let st = (cu.cu_memcpy_2d)(&desc);
                if st != CUDA_SUCCESS {
                    // Sync `cuMemcpy2D` returns after the copy — this IS the
                    // sync story (§8 table: "CUDA driver signals; render
                    // thread waits by calling").
                    first_err = Some(InteropError::Other(format!(
                        "NVDEC readback: cuMemcpy2D plane {plane} failed: {}",
                        cu.describe(st)
                    )));
                }
            }
            let mut dummy: CuContext = std::ptr::null_mut();
            let pop_st = (cu.cu_ctx_pop)(&mut dummy);
            if let Some(e) = first_err {
                return Err(e);
            }
            if pop_st != CUDA_SUCCESS {
                return Err(InteropError::Other(format!(
                    "NVDEC readback: cuCtxPopCurrent failed: {}",
                    cu.describe(pop_st)
                )));
            }
            Ok(())
        }
    }
}

// ── Tier-1 readback tests (docs/14 §10.1/§10.3 headless slice) ───────────────
//
// Everything here runs without a GPU/driver: param validation, the NV12/P010
// gate matrix, pitch math, and scripted driver-outcome sequences through the
// `NvdecDownload` seam. The real transfer (`CudaDownload`) needs an NVIDIA
// driver; its box-gated proof is the `#[ignore]`d test at the bottom
// (honestly gated — run on an NVIDIA box with `-- --ignored nvdec_box`).

#[cfg(all(test, target_os = "linux"))]
mod nvdec_readback_tests {
    use super::*;
    use engine_decode::hw_frame::ColorMetadata;
    use std::cell::Cell;

    /// Fill `len` bytes with position-dependent content (`(i*7+1)%256`), the
    /// same readable pattern decode's `CpuFrame` tests use.
    fn patterned(len: usize) -> Vec<u8> {
        (0..len).map(|i| ((i * 7 + 1) % 256) as u8).collect()
    }

    fn nvdec_frame(ptr: u64, w: u32, h: u32) -> HwFrame {
        HwFrame::new(
            HwSurfaceHandle::Nvdec { cu_device_ptr: ptr },
            1234,
            0,
            w,
            h,
            0,
            ColorMetadata::default(),
        )
    }

    fn nv12_layout(chroma: u64, pitches: [usize; 2]) -> NvdecReadbackLayout {
        NvdecReadbackLayout {
            pix_fmt: CpuFrame::PIX_FMT_NV12,
            chroma_device_ptr: chroma,
            src_pitches: pitches,
            cuda_context: Some(0xC0FFEE),
        }
    }

    /// Mock device memory: strided plane buffers (padding filled with 0xAA
    /// garbage so tests prove padding is dropped, not copied).
    struct MockCuda {
        device: [Vec<u8>; 2],
        src_pitches: [usize; 2],
        calls: Cell<usize>,
    }

    impl MockCuda {
        fn nv12(device_pitches: [usize; 2]) -> Self {
            let mut luma = patterned(device_pitches[0] * 4);
            let mut chroma = patterned(device_pitches[1] * 2);
            // Poison row padding: content rows are 8 wide; anything past that
            // in a wider stride must never reach the CpuFrame.
            for y in 0..4 {
                for x in 8..device_pitches[0] {
                    luma[y * device_pitches[0] + x] = 0xAA;
                }
            }
            for y in 0..2 {
                for x in 8..device_pitches[1] {
                    chroma[y * device_pitches[1] + x] = 0xAA;
                }
            }
            Self {
                device: [luma, chroma],
                src_pitches: device_pitches,
                calls: Cell::new(0),
            }
        }
    }

    impl NvdecDownload for MockCuda {
        fn download(
            &self,
            _luma: u64,
            width: u32,
            height: u32,
            layout: &NvdecReadbackLayout,
            dst: &mut [Vec<u8>; 2],
        ) -> Result<(), InteropError> {
            self.calls.set(self.calls.get() + 1);
            let bpp = nvdec_pix_fmt_gate(layout.pix_fmt)?;
            let row_bytes = width as usize * bpp;
            for plane in 0..2 {
                let rows = CpuFrame::plane_height(height, plane).expect("plane < 2") as usize;
                let src_pitch = self.src_pitches[plane];
                if src_pitch < row_bytes {
                    return Err(InteropError::Other(
                        "mock: device pitch narrower than row".into(),
                    ));
                }
                let dev = &self.device[plane];
                let end = src_pitch
                    .checked_mul(rows)
                    .ok_or_else(|| InteropError::Other("mock: span overflow".into()))?;
                if end > dev.len() {
                    return Err(InteropError::Other(format!(
                        "mock: plane {plane} device range end {end} exceeds device len {}",
                        dev.len()
                    )));
                }
                let dst_stride = dst[plane].len() / rows;
                if dst_stride < row_bytes {
                    return Err(InteropError::Other(
                        "mock: host stride narrower than row".into(),
                    ));
                }
                // Emulate `cuMemcpy2D` device→host with independent pitches.
                for y in 0..rows {
                    let s = y * src_pitch;
                    let d = y * dst_stride;
                    dst[plane][d..d + row_bytes].copy_from_slice(&dev[s..s + row_bytes]);
                }
            }
            Ok(())
        }
    }

    // ── CUDA ABI pins (verified vs docs.nvidia.com/cuda-driver-api) ──

    #[test]
    fn memorytype_consts_match_cuda_abi() {
        assert_eq!(CU_MEMORYTYPE_HOST, 0x01);
        assert_eq!(CU_MEMORYTYPE_DEVICE, 0x02);
        assert_eq!(CU_MEMORYTYPE_ARRAY, 0x03);
        assert_eq!(CUDA_SUCCESS, 0);
    }

    #[test]
    fn memcpy2d_layout_pins() {
        // `CUDA_MEMCPY2D` on 64-bit: 14 `size_t` slots (112 B) + 2 `u32`
        // tags with 4 B pad each (16 B) = 128 B. Field ORDER is the
        // load-bearing property (a swapped src/dst pitch would shear every
        // frame on the box, silently) — pinned slot by slot against the
        // driver-API reference + ffnvcodec `dynlink_cuda.h` order.
        assert_eq!(std::mem::offset_of!(CudaMemcpy2D, src_x_in_bytes), 0);
        assert_eq!(std::mem::offset_of!(CudaMemcpy2D, src_y), 8);
        assert_eq!(std::mem::offset_of!(CudaMemcpy2D, src_memory_type), 16);
        assert_eq!(std::mem::offset_of!(CudaMemcpy2D, src_host), 24);
        assert_eq!(std::mem::offset_of!(CudaMemcpy2D, src_device), 32);
        assert_eq!(std::mem::offset_of!(CudaMemcpy2D, src_array), 40);
        assert_eq!(std::mem::offset_of!(CudaMemcpy2D, src_pitch), 48);
        assert_eq!(std::mem::offset_of!(CudaMemcpy2D, dst_x_in_bytes), 56);
        assert_eq!(std::mem::offset_of!(CudaMemcpy2D, dst_y), 64);
        assert_eq!(std::mem::offset_of!(CudaMemcpy2D, dst_memory_type), 72);
        assert_eq!(std::mem::offset_of!(CudaMemcpy2D, dst_host), 80);
        assert_eq!(std::mem::offset_of!(CudaMemcpy2D, dst_device), 88);
        assert_eq!(std::mem::offset_of!(CudaMemcpy2D, dst_array), 96);
        assert_eq!(std::mem::offset_of!(CudaMemcpy2D, dst_pitch), 104);
        assert_eq!(std::mem::offset_of!(CudaMemcpy2D, width_in_bytes), 112);
        assert_eq!(std::mem::offset_of!(CudaMemcpy2D, height), 120);
        assert_eq!(std::mem::size_of::<CudaMemcpy2D>(), 128);
        // CUdeviceptr is an integer, never a pointer (cuda.h).
        assert_eq!(std::mem::size_of::<CuDevicePtr>(), 8);
    }

    // ── Gate matrix (§10.3) ──

    #[test]
    fn gate_accepts_nv12_p010() {
        assert_eq!(nvdec_pix_fmt_gate(CpuFrame::PIX_FMT_NV12).expect("NV12"), 1);
        assert_eq!(nvdec_pix_fmt_gate(CpuFrame::PIX_FMT_P010).expect("P010"), 2);
    }

    #[test]
    fn gate_rejects_matrix() {
        // Planar triples, packed YUV, swapped-chroma and RGB `pix_fmt`
        // values plus zero/negative/garbage — none fit the 2-plane carrier.
        for pix_fmt in [0, 25, 28, 1, -1, 999] {
            let err = nvdec_pix_fmt_gate(pix_fmt).expect_err("must reject");
            assert!(
                matches!(err, InteropError::UnsupportedFormat(_)),
                "pix_fmt={pix_fmt}: wrong variant: {err}"
            );
            assert!(err.to_string().contains("unsupported"), "msg: {err}");
        }
    }

    #[test]
    fn dims_validation() {
        assert!(validate_nvdec_dims(1920, 1080).is_ok());
        assert!(validate_nvdec_dims(3840, 2160).is_ok());
        assert!(validate_nvdec_dims(2, 2).is_ok());
        for (w, h) in [
            (0, 1080),
            (1920, 0),
            (0, 0),
            (1920, 1081),
            (1921, 1080),
            (7, 5),
        ] {
            let err = validate_nvdec_dims(w, h).expect_err("must reject");
            assert!(
                matches!(err, InteropError::UnsupportedFormat(_)),
                "{w}x{h}: wrong variant: {err}"
            );
        }
    }

    // ── Plan math: pitches never assumed equal (§10.1) ──

    #[test]
    fn plan_equal_pitches_descriptor() {
        let plans = plan_nvdec_copies(
            8,
            4,
            CpuFrame::PIX_FMT_NV12,
            [0x1000, 0x2000],
            [8, 8],
            [8, 8],
        )
        .expect("compact plan");
        assert_eq!(plans[0].row_bytes, 8);
        assert_eq!(plans[0].rows, 4);
        assert_eq!(plans[1].rows, 2);
        let mut dst = [0u8; 8];
        let d = plans[0].descriptor(dst.as_mut_ptr());
        assert_eq!(d.src_memory_type, CU_MEMORYTYPE_DEVICE);
        assert_eq!(d.dst_memory_type, CU_MEMORYTYPE_HOST);
        assert_eq!(d.src_device, 0x1000);
        assert_eq!(d.src_pitch, 8);
        assert_eq!(d.dst_pitch, 8);
        assert_eq!(d.width_in_bytes, 8);
        assert_eq!(d.height, 4);
        assert_eq!(d.src_x_in_bytes, 0);
        assert_eq!(d.dst_x_in_bytes, 0);
    }

    #[test]
    fn plan_padded_unequal_pitches() {
        // Device pitches padded AND different per plane (12 vs 16); host
        // compact (8). The descriptor must carry each pitch independently.
        let plans = plan_nvdec_copies(
            8,
            4,
            CpuFrame::PIX_FMT_NV12,
            [0x1000, 0x2000],
            [12, 16],
            [8, 8],
        )
        .expect("padded plan");
        assert_eq!((plans[0].src_pitch, plans[0].dst_stride), (12, 8));
        assert_eq!((plans[1].src_pitch, plans[1].dst_stride), (16, 8));
        let mut host = [0u8; 64];
        let d1 = plans[1].descriptor(host.as_mut_ptr());
        assert_eq!(d1.src_pitch, 16);
        assert_eq!(d1.dst_pitch, 8);
        assert_eq!(d1.height, 2);
    }

    #[test]
    fn plan_p010_widths() {
        // 8-wide P010: content row = 16 bytes, device stride 24.
        let plans = plan_nvdec_copies(
            8,
            4,
            CpuFrame::PIX_FMT_P010,
            [0x1000, 0x2000],
            [24, 24],
            [16, 16],
        )
        .expect("p010 plan");
        assert_eq!(plans[0].row_bytes, 16);
        assert_eq!(plans[0].rows, 4);
        assert_eq!(plans[1].rows, 2);
    }

    #[test]
    fn plan_rejects_bad_inputs() {
        // Null device pointers fail closed.
        assert!(
            plan_nvdec_copies(8, 4, CpuFrame::PIX_FMT_NV12, [0, 0x2000], [8, 8], [8, 8]).is_err()
        );
        assert!(
            plan_nvdec_copies(8, 4, CpuFrame::PIX_FMT_NV12, [0x1000, 0], [8, 8], [8, 8]).is_err()
        );
        // Device pitch narrower than content (per-plane independent).
        assert!(plan_nvdec_copies(8, 4, CpuFrame::PIX_FMT_NV12, [1, 2], [7, 8], [8, 8]).is_err());
        assert!(plan_nvdec_copies(8, 4, CpuFrame::PIX_FMT_NV12, [1, 2], [8, 4], [8, 8]).is_err());
        // Host stride narrower than content.
        assert!(plan_nvdec_copies(8, 4, CpuFrame::PIX_FMT_NV12, [1, 2], [8, 8], [8, 7]).is_err());
        // Bad format / dims surface as UnsupportedFormat.
        let e = plan_nvdec_copies(8, 4, 999, [1, 2], [8, 8], [8, 8]).expect_err("fmt");
        assert!(matches!(e, InteropError::UnsupportedFormat(_)));
        let e = plan_nvdec_copies(7, 4, CpuFrame::PIX_FMT_NV12, [1, 2], [8, 8], [8, 8])
            .expect_err("dims");
        assert!(matches!(e, InteropError::UnsupportedFormat(_)));
    }

    // ── End-to-end through the seam (mock device) ──

    #[test]
    fn mock_end_to_end_nv12_padded() {
        let mock = MockCuda::nv12([12, 16]);
        let frame = nvdec_frame(0x1000, 8, 4);
        let layout = nv12_layout(0x2000, [12, 16]);
        let cpu = readback_nvdec_with_source(&frame, &layout, &mock).expect("readback");
        assert_eq!(mock.calls.get(), 1);
        assert_eq!((cpu.width, cpu.height), (8, 4));
        assert_eq!(cpu.pix_fmt, CpuFrame::PIX_FMT_NV12);
        // Host buffers are compact (padding dropped at the copy).
        assert_eq!(cpu.strides, [8, 8]);
        assert_eq!(cpu.planes[0].len(), 32);
        assert_eq!(cpu.planes[1].len(), 16);
        assert_eq!(cpu.pts_us, 1234);
        // Content rows match the device pattern; 0xAA pad never leaks.
        assert!(!cpu.planes[0].contains(&0xAA) && !cpu.planes[1].contains(&0xAA));
        let row3 = cpu.row(0, 3).expect("luma row 3");
        assert_eq!(row3, &patterned(12 * 4)[36..44]);
        let crow1 = cpu.row(1, 1).expect("chroma row 1");
        assert_eq!(crow1, &patterned(16 * 2)[16..24]);
    }

    #[test]
    fn mock_end_to_end_p010() {
        // 8-wide P010: content 16 B/row, device stride 32 (padded), host compact.
        let mock = MockCuda {
            device: [patterned(32 * 4), patterned(32 * 2)],
            src_pitches: [32, 32],
            calls: Cell::new(0),
        };
        let frame = nvdec_frame(0x1000, 8, 4);
        let layout = NvdecReadbackLayout {
            pix_fmt: CpuFrame::PIX_FMT_P010,
            chroma_device_ptr: 0x2000,
            src_pitches: [32, 32],
            cuda_context: Some(1),
        };
        let cpu = readback_nvdec_with_source(&frame, &layout, &mock).expect("readback");
        assert_eq!(cpu.strides, [16, 16]);
        assert_eq!(cpu.planes[0].len(), 64);
        assert_eq!(cpu.planes[1].len(), 32);
        assert_eq!(cpu.row(0, 1).expect("row"), &patterned(32 * 4)[32..48]);
    }

    #[test]
    fn mock_short_device_fails() {
        // Device buffer smaller than pitch*rows → clean error, no panic.
        let mock = MockCuda {
            device: [patterned(10), patterned(16)],
            src_pitches: [12, 16],
            calls: Cell::new(0),
        };
        let frame = nvdec_frame(0x1000, 8, 4);
        let layout = nv12_layout(0x2000, [12, 16]);
        assert!(readback_nvdec_with_source(&frame, &layout, &mock).is_err());
    }

    // ── Seam discipline: bad input never touches the driver ──

    #[test]
    fn seam_skips_driver_on_bad_input() {
        let mock = MockCuda::nv12([12, 12]);
        // Wrong handle kind.
        let sw = HwFrame::new(
            HwSurfaceHandle::Software {
                width: 8,
                height: 4,
                pix_fmt: CpuFrame::PIX_FMT_NV12,
            },
            0,
            0,
            8,
            4,
            0,
            ColorMetadata::default(),
        );
        let err =
            readback_nvdec_with_source(&sw, &nv12_layout(1, [12, 12]), &mock).expect_err("handle");
        assert!(matches!(err, InteropError::SurfaceTypeMismatch { .. }));
        // Odd dims.
        let odd = nvdec_frame(0x1000, 7, 4);
        let err =
            readback_nvdec_with_source(&odd, &nv12_layout(1, [12, 12]), &mock).expect_err("dims");
        assert!(matches!(err, InteropError::UnsupportedFormat(_)));
        // Null chroma pointer.
        let frame = nvdec_frame(0x1000, 8, 4);
        let err = readback_nvdec_with_source(&frame, &nv12_layout(0, [12, 12]), &mock)
            .expect_err("null chroma");
        assert!(matches!(err, InteropError::Other(_)));
        // Null luma pointer.
        let frame = nvdec_frame(0, 8, 4);
        let err = readback_nvdec_with_source(&frame, &nv12_layout(1, [12, 12]), &mock)
            .expect_err("null luma");
        assert!(matches!(err, InteropError::Other(_)));
        // Rejected format.
        let frame = nvdec_frame(0x1000, 8, 4);
        let bad_fmt = NvdecReadbackLayout {
            pix_fmt: 999,
            ..nv12_layout(1, [12, 12])
        };
        assert!(readback_nvdec_with_source(&frame, &bad_fmt, &mock).is_err());
        assert_eq!(mock.calls.get(), 0, "driver must never run on bad input");
    }

    // ── Public entry contracts ──

    /// Stub builds: both entries report `NotBuilt` (nothing linked).
    #[cfg(not(feature = "linux-nvdec-vulkan"))]
    #[test]
    fn stub_entries_report_not_built() {
        let frame = nvdec_frame(0x1000, 8, 4);
        let err = readback_nvdec_to_cpu(&frame).expect_err("stub");
        assert!(matches!(err, InteropError::NotBuilt(_)));
        let err =
            readback_nvdec_to_cpu_with_layout(&frame, &nv12_layout(1, [8, 8])).expect_err("stub");
        assert!(matches!(err, InteropError::NotBuilt(_)));
    }

    /// Feature builds: the §3 single-arg entry validates handle+dims, then
    /// fails closed naming the missing decode-provided layout (no driver).
    #[cfg(feature = "linux-nvdec-vulkan")]
    #[test]
    fn wrapper_fails_closed_without_layout() {
        let frame = nvdec_frame(0x1000, 8, 4);
        let err = readback_nvdec_to_cpu(&frame).expect_err("no layout");
        assert!(
            matches!(err, InteropError::Other(_)),
            "wrong variant: {err}"
        );
        assert!(err.to_string().contains("with_layout"), "msg: {err}");
        // Handle/dims gates still fire first.
        let sw = HwFrame::new(
            HwSurfaceHandle::Software {
                width: 8,
                height: 4,
                pix_fmt: CpuFrame::PIX_FMT_NV12,
            },
            0,
            0,
            8,
            4,
            0,
            ColorMetadata::default(),
        );
        assert!(matches!(
            readback_nvdec_to_cpu(&sw).expect_err("handle"),
            InteropError::SurfaceTypeMismatch { .. }
        ));
    }

    /// Feature builds, driverless box: the real arm rejects a missing CUDA
    /// context BEFORE `dlopen` (deterministic headless pass), and maps a
    /// missing `libcuda` to `Other` (passes on an NVIDIA box too — the bogus
    /// context fails loudly at push; either way it is `Err(Other)`).
    #[cfg(feature = "linux-nvdec-vulkan")]
    #[test]
    fn real_impl_error_contract_headless() {
        let frame = nvdec_frame(0x1000, 8, 4);
        // No context → pre-dlopen refusal.
        let no_ctx = NvdecReadbackLayout {
            cuda_context: None,
            ..nv12_layout(0x2000, [8, 8])
        };
        let err = readback_nvdec_to_cpu_with_layout(&frame, &no_ctx).expect_err("no ctx");
        assert!(
            matches!(err, InteropError::Other(_)),
            "wrong variant: {err}"
        );
        assert!(err.to_string().contains("context"), "msg: {err}");
        // Bogus context → driver/load failure mapped to Other (never a panic).
        let bogus = NvdecReadbackLayout {
            cuda_context: Some(0xDEAD_BEEF),
            ..nv12_layout(0x2000, [8, 8])
        };
        let err = readback_nvdec_to_cpu_with_layout(&frame, &bogus).expect_err("bogus ctx");
        assert!(
            matches!(err, InteropError::Other(_)),
            "wrong variant: {err}"
        );
    }

    /// BOX-GATED (NVIDIA driver + CUDA context required): proves the `repr(C)`
    /// shapes + `dlopen` table against the REAL driver. Run on an NVIDIA box:
    /// `cargo test -p engine-interop --features linux-nvdec-vulkan -- --ignored nvdec_box`
    #[cfg(feature = "linux-nvdec-vulkan")]
    #[test]
    #[ignore = "box-gated: needs libcuda.so.1 on an NVIDIA box"]
    fn nvdec_box_driver_shapes() {
        let cu = CudaFns::load().expect("libcuda.so.1 must load on an NVIDIA box");
        // SAFETY: no context needed for init + error-string roundtrip.
        unsafe {
            assert_eq!((cu.cu_init)(0), CUDA_SUCCESS);
            assert_eq!(cu.describe(CUDA_SUCCESS), "CUDA error 0");
            assert!(cu.describe(1).starts_with("CUDA error 1"));
        }
    }
}
