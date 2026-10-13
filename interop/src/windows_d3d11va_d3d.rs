//! Windows: D3D11VA decode surface → D3D11 / D3D12 (native, no cross-API hop).
//!
//! # Import path
//!
//! D3D11VA decoded frames already live in `ID3D11Texture2D` texture arrays.
//! No cross-API hop is required — the decoder and the renderer share the same
//! DXGI device. The only work here is:
//!
//! 1. Take the `ID3D11Texture2D` pointer + subresource index the decode crate
//!    extracted from `AVFrame.data[0]` / `data[1]` into the `D3d11va` handle.
//! 2. `AddRef` the texture and wrap it in a [`D3dFrame`](engine_gpu_d3d::D3dFrame)
//!    (zero-copy, `AddRef`-only — no staging texture, no `Map`), with the
//!    per-plane SRVs built at import and dims/format read from `GetDesc`.
//! 3. Hold the source `AVFrame` clone until `engine_release_frame` (the
//!    `AddRef` pins the texture, not the pool slot).
//!
//! # Tier-1 staging fallback (`readback_d3d11va_to_cpu`, docs/14 §4b)
//!
//! Zero-copy stays the default. Staging engages only where the native wrap
//! fails closed or the prober selects Tier 1 — see
//! [`should_stage_after_import_error`]. The sequence ports mpv's
//! `video/out/d3d11/hwdec_dxva2dxgi.c` staging row, Rust-idiomatic:
//!
//! 1. Staging texture (`:212-230` — `D3D11_USAGE_STAGING` +
//!    `D3D11_CPU_ACCESS_READ`; mpv probes 16×16 to dodge driver bugs, ours is
//!    full-frame because a readback must hold the whole copy).
//! 2. `CopySubresourceRegion` decoder texture → staging, subresource-aware
//!    (`:323-330`, NULL box = whole subresource).
//! 3. `Map` with `D3D11_MAP_READ` — blocks until the copy completes (`:332-334`
//!    "should block until the surface becomes idle"), so no fence, no new
//!    thread (docs/14 §8). Every context call runs inside the device's
//!    `ID3D11Multithread` lock (Track-B finding, docs/22 §1a).
//! 4. Copy `RowPitch`-strided rows into the owned [`CpuFrame`] carrier, then
//!    `Unmap` (`:342`). The mapped pointer never escapes: staging is released
//!    on the render thread before upload begins.
//!
//! D3D12 consumers read back through this same D3D11 staging texture — no
//! D3D12 readback heap in v1 (docs/14 §4b).
//!
//! # References
//!
//! * mpv `video/out/d3d11/hwdec_dxva2dxgi.c` (`surf_create` :195-230 —
//!   staging texture + shared-handle row; `surf_wait_idle11` :324-343 —
//!   `CopySubresourceRegion` → `Map` → `Unmap` blocking-idle pattern)
//! * mpv `video/out/d3d11/hwdec_d3d11va.c` (`mapper_map` :247-282 — texture +
//!   subresource read, `GetDesc` dims, zero-copy wrap; format table :34-52 —
//!   NV12 → `r8`/`rg8`, P010/P016 → `r16`/`rg16`)
//! * mpv `video/d3d.c` (`d3d11_wrap_device_ref` :160-174 — alloc + store +
//!   init; `d3d11_refine_hwframes` :144-156 — `BindFlags |= SHADER_RESOURCE`
//!   unless yuv420p; `d3d11_check_decoding` gate :74-82)
//! * mpv `video/decode/vd_lavc.c` (`get_format_hwdec` :1052-1088 — linear
//!   scan, `hwdec_failed` on NONE; `init_generic_hwaccel` pool :953-1004)
//! * FFmpeg `libavutil/hwcontext_d3d11va.h` (`data[0]`/`data[1]` contract,
//!   array-texture requirement, recursive-lock contract)
//!
//! # What runs where
//!
//! This module is Windows-only (`#[cfg(target_os = "windows")]` in `lib.rs`),
//! and the `D3d11va` surface variant exists only there — so every test below
//! runs on Windows CI, not in this repo's headless Linux suite. Everything
//! that does not need a D3D11 device (format gate, desc math, row-copy logic
//! on synthetic buffers, fallthrough matrix) is pure and headless-testable;
//! the real download (`D3dStagingDownload`) needs a live device and its HW
//! assertions are honestly gated (see the ignored placeholder test).

use crate::InteropError;
#[cfg(any(test, feature = "windows-d3d11va-d3d"))]
use engine_decode::hw_frame::ColorMetadata;
use engine_decode::hw_frame::{CpuFrame, HwFrame, HwSurfaceHandle};
use engine_gpu_d3d::{D3dDevice, D3dFrame};
#[cfg(any(test, feature = "windows-d3d11va-d3d"))]
use std::ffi::c_void;

/// Import a D3D11VA surface into a D3D11 frame handle (zero-copy, native path).
///
/// Anything else (wrong surface type, unsupported texture format, lost
/// device) is an [`InteropError`] variant, never a silent skip: the Tier-1
/// prober falls through on these (docs/14 §4a).
pub fn import_d3d11va_to_d3d(
    frame: &HwFrame,
    device: &D3dDevice,
) -> Result<D3dFrame, InteropError> {
    let (texture_ptr, subresource) = match &frame.handle {
        HwSurfaceHandle::D3d11va {
            texture_ptr,
            subresource,
        } => (*texture_ptr, *subresource),
        HwSurfaceHandle::Software { .. } => {
            return Err(InteropError::SurfaceTypeMismatch {
                expected: "d3d11va".into(),
                got: "software".into(),
            });
        }
        _ => {
            return Err(InteropError::SurfaceTypeMismatch {
                expected: "d3d11va".into(),
                got: "other".into(),
            });
        }
    };

    tracing::debug!(subresource, "importing D3D11VA surface into D3D11 (native)");

    // Without the `windows-d3d11va-d3d` feature there is no `d3d11` device to
    // import with — report "not compiled", not a sharing failure.
    #[cfg(not(feature = "windows-d3d11va-d3d"))]
    {
        let _ = (texture_ptr, subresource, device, frame);
        return Err(InteropError::NotBuilt(
            "windows_d3d11va_d3d compiled without the 'windows-d3d11va-d3d' feature".into(),
        ));
    }

    // Native handoff: AddRef + wrap. The `windows-d3d11va-d3d` feature
    // enables `engine-gpu-d3d/d3d11`, so `device_ptr` exists here.
    //
    // SAFETY: `texture_ptr` is the live decoder texture borrowed from the
    // pool slot the `HwFrame`'s drop guard keeps alive, and `device_ptr` is
    // the live shared device that decoded it (single-device rule, docs/19
    // §1f). `wrap_d3d11va` re-validates (null → clean error) and AddRefs
    // exactly once; the cloned drop guard below keeps the pool slot busy
    // until the returned frame drops.
    #[cfg(feature = "windows-d3d11va-d3d")]
    {
        let guard = frame.drop_guard();
        let pts_us = frame.pts_us;
        let frame = unsafe {
            D3dFrame::wrap_d3d11va(texture_ptr, subresource, pts_us, device.device_ptr(), guard)
        };
        return frame.map_err(|e| match e {
            engine_gpu_d3d::GpuD3dError::DeviceCreate { hresult, msg } => {
                InteropError::D3dShare { hresult, msg }
            }
            // Preserve the fail-closed reason: a missing `BIND_SHADER_RESOURCE`
            // is stageable (the staging copy never samples), while an
            // unsupported pixel format is not — collapsing both into `Other`
            // would force the Tier-1 classifier to string-match. See
            // `should_stage_after_import_error`.
            engine_gpu_d3d::GpuD3dError::UnsupportedFormat { format, capability } => {
                InteropError::UnsupportedFormat(format!(
                    "d3d11va import failed for DXGI format {} ({capability})",
                    format.0,
                ))
            }
            other => InteropError::Other(format!("d3d11va import failed: {other}")),
        });
    }
}

// ── Tier-1 D3D11VA staging readback arm (docs/14 §4b) ─────────────────────────
//
// `readback_d3d11va_to_cpu` downloads a D3D11VA surface to owned CPU bytes
// (`CpuFrame`) for the per-frame Tier-0→Tier-1 fallback. Shape mirrors the
// VAAPI Part-2 arm (`linux_vaapi_vulkan.rs`: `readback_vaapi_with_source` +
// `VaDownload` seam) without touching its files:
//
// * pure helpers (format gate, dims, row-copy, assembly) — headless-testable;
// * `D3dStage` download seam — scripted mocks in tests, real device on HW;
// * `readback_d3d11va_with_source` orchestration — handle check → dims →
//   download → assemble;
// * [`should_stage_after_import_error`] — the fallthrough classifier the
//   future `render_frame` Tier-1 branch consults: import error → stage →
//   upload; readback failure → Tier 2; only total exhaustion errors.
//
// Why libplacebo-free direct D3D11 instead of `av_hwframe_transfer_data`:
// that wrapper needs the live source `AVFrame *`, which stays behind decode's
// private guard (`decode/src/decoder.rs`) — decode/ is read-only for this arm,
// so the live frame is unreachable here. The driver entry points (staging +
// copy + Map) are the oracle's own; only the wrapper is skipped.

// ── DXGI format gate (pure; no windows-rs types) ─────────────────────────────
//
// `DXGI_FORMAT_*` values from the DXGI headers, stable ABI (`NV12` = 103,
// `P010` = 104, `P016` = 105 — pinned against the real windows-rs constants
// by `dxgi_literals_match_windows`). Literals keep this section compilable
// without the `windows-d3d11va-d3d` feature (docs/22 §5 drift-guard pattern).

/// `DXGI_FORMAT_NV12` value (8-bit semi-planar 4:2:0).
#[cfg(any(test, feature = "windows-d3d11va-d3d"))]
const DXGI_FORMAT_NV12_V: u32 = 103;
/// `DXGI_FORMAT_P010` value (10-bit semi-planar 4:2:0).
#[cfg(any(test, feature = "windows-d3d11va-d3d"))]
const DXGI_FORMAT_P010_V: u32 = 104;
/// `DXGI_FORMAT_P016` value (16-bit semi-planar 4:2:0 — native-only, see gate).
#[cfg(any(test, feature = "windows-d3d11va-d3d"))]
const DXGI_FORMAT_P016_V: u32 = 105;

/// `E_FAIL` (0x80004005) for driver-data failures that carry no HRESULT of
/// their own. Literal: `gpu-d3d`'s constant is `pub(crate)` there.
#[cfg(any(test, feature = "windows-d3d11va-d3d"))]
const E_FAIL_U32: u32 = 0x8000_4005;
/// `E_INVALIDARG` (0x80070057) for null-pointer rejections. Same rationale.
#[cfg(any(test, feature = "windows-d3d11va-d3d"))]
const E_INVALIDARG_U32: u32 = 0x8007_0057;

/// NV12/P010-only gate over DXGI texture formats.
///
/// Returns the `CpuFrame` pixel format for accepted formats; anything else is
/// `InteropError::UnsupportedFormat` so the caller falls through to the next
/// tier (Tier 2 software decode).
///
/// `P016` is deliberately rejected here even though the native wrap accepts
/// it: the v1 `CpuFrame` carrier holds NV12/P010 only (docs/14 §5), and
/// relabelling 16-bit words as P010 would silently halve precision downstream.
/// P016 frames that fail the native wrap go to Tier 2, not through staging.
#[cfg(any(test, feature = "windows-d3d11va-d3d"))]
fn d3d_format_to_pix_fmt(dxgi_format: u32) -> Result<i32, InteropError> {
    // Named explicitly (not folded into the fallthrough) so the const is
    // referenced on every config and the reason names the format.
    if dxgi_format == DXGI_FORMAT_P016_V {
        return Err(InteropError::UnsupportedFormat(
            "D3D11VA readback: unsupported DXGI format P016 for staging \
             (native-only; v1 CpuFrame holds NV12/P010)"
                .into(),
        ));
    }
    match dxgi_format {
        DXGI_FORMAT_NV12_V => Ok(CpuFrame::PIX_FMT_NV12),
        DXGI_FORMAT_P010_V => Ok(CpuFrame::PIX_FMT_P010),
        other => Err(InteropError::UnsupportedFormat(format!(
            "D3D11VA readback: unsupported DXGI format {other} (v1: NV12/P010 only)"
        ))),
    }
}

/// §5 even-dimension rule, checked before touching the driver (headless).
#[cfg(any(test, feature = "windows-d3d11va-d3d"))]
fn validate_staging_dims(width: u32, height: u32) -> Result<(), InteropError> {
    if width == 0 || height == 0 || width % 2 != 0 || height % 2 != 0 {
        return Err(InteropError::UnsupportedFormat(format!(
            "D3D11VA readback: invalid dimensions {width}x{height} (must be nonzero even)"
        )));
    }
    Ok(())
}

// ── Staging handoff + pure assembly (no D3D11 device) ─────────────────────────

/// Owned staging bytes: the HW-gated handoff between the D3D11 download
/// (needs a live device) and the pure assembly below.
///
/// `row_pitch` is the driver's `RowPitch` (may over-allocate); `data` is a
/// full copy of the mapped range taken while mapped, so the texture is
/// already unmapped when this value exists ("surface released at copy end",
/// docs/14 §4b step 4).
#[cfg(any(test, feature = "windows-d3d11va-d3d"))]
#[derive(Debug)]
struct StagingBytes {
    dxgi_format: u32,
    width: u32,
    height: u32,
    row_pitch: u32,
    data: Vec<u8>,
}

/// Copy `rows` content rows of `row_bytes` each from `data` at `offset` with
/// source stride `row_pitch` into a compact owned buffer (padding dropped).
///
/// All arithmetic is checked and every read is bounds-validated: the driver
/// pitch is untrusted input, so overruns report `D3dShare` instead of
/// panicking or reading out of bounds.
#[cfg(any(test, feature = "windows-d3d11va-d3d"))]
fn extract_staging_plane(
    data: &[u8],
    offset: usize,
    row_pitch: usize,
    row_bytes: usize,
    rows: usize,
) -> Result<Vec<u8>, InteropError> {
    let over = |msg: String| InteropError::D3dShare {
        hresult: E_FAIL_U32,
        msg,
    };
    if row_pitch < row_bytes {
        return Err(over(format!(
            "D3D11VA readback: staging RowPitch {row_pitch} narrower than row content {row_bytes}"
        )));
    }
    let span = row_pitch
        .checked_mul(rows)
        .ok_or_else(|| over("D3D11VA readback: RowPitch*rows overflow".into()))?;
    let end = offset
        .checked_add(span)
        .ok_or_else(|| over("D3D11VA readback: plane offset+span overflow".into()))?;
    if end > data.len() {
        return Err(over(format!(
            "D3D11VA readback: plane range [{offset}..{end}) overruns mapped buffer (len {})",
            data.len()
        )));
    }
    let mut out = vec![
        0u8;
        row_bytes.checked_mul(rows).ok_or_else(|| {
            over("D3D11VA readback: row_bytes*rows overflow".into())
        })?
    ];
    for y in 0..rows {
        let src = offset + y * row_pitch;
        let dst = y * row_bytes;
        out[dst..dst + row_bytes].copy_from_slice(&data[src..src + row_bytes]);
    }
    Ok(out)
}

/// Pure assembly: gate → extract → `CpuFrame::new`.
///
/// Everything here is headless-testable; the only HW-gated input is `img`
/// itself. Strides are compacted to content width (the §5 contract allows any
/// explicit stride; compact minimises fallback-path memory). Frames are
/// assembled at the container dims from the top-left of the staging image:
/// the decode texture may be padded (1088 rows for 1080p), and extra mapped
/// rows are ignored rather than uploaded.
#[cfg(any(test, feature = "windows-d3d11va-d3d"))]
fn assemble_cpu_frame(
    width: u32,
    height: u32,
    pts_us: i64,
    color: &ColorMetadata,
    img: &StagingBytes,
) -> Result<CpuFrame, InteropError> {
    // Gate first: a rejected format must never trigger a copy (probed by the
    // `gate_precedes_copy` test with deliberately overrunning offsets).
    let pix_fmt = d3d_format_to_pix_fmt(img.dxgi_format)?;
    validate_staging_dims(width, height)?;
    let bpp = CpuFrame::bytes_per_pixel(pix_fmt).ok_or_else(|| {
        InteropError::UnsupportedFormat(format!(
            "D3D11VA readback: no byte width for pixel format {pix_fmt}"
        ))
    })?;
    // Staging covers the frame (mpv `hwdec_d3d11va.c:257-258` requires desc
    // dims to cover the destination; cover is the relaxed equivalent for
    // padded textures and cropped surfaces).
    if img.width < width || img.height < height {
        return Err(InteropError::D3dShare {
            hresult: E_FAIL_U32,
            msg: format!(
                "D3D11VA readback: staging {}x{} smaller than frame {width}x{height}",
                img.width, img.height
            ),
        });
    }
    let row_pitch = img.row_pitch as usize;
    let row_bytes = width as usize * bpp;
    let chroma_rows = height as usize / 2;
    let uv_offset =
        row_pitch
            .checked_mul(height as usize)
            .ok_or_else(|| InteropError::D3dShare {
                hresult: E_FAIL_U32,
                msg: "D3D11VA readback: RowPitch*height overflow".into(),
            })?;
    let y = extract_staging_plane(&img.data, 0, row_pitch, row_bytes, height as usize)?;
    let uv = extract_staging_plane(&img.data, uv_offset, row_pitch, row_bytes, chroma_rows)?;
    let strides = [row_bytes, row_bytes];
    CpuFrame::new(
        width,
        height,
        pix_fmt,
        [y, uv],
        strides,
        color.clone(),
        pts_us,
    )
    .map_err(|e| InteropError::UnsupportedFormat(e.to_string()))
}

// ── Fallthrough classifier (pure; all Windows configs) ───────────────────────
//
// Mirrors the Tier-0→Tier-1 fallthrough shape from the VAAPI Part-2 pattern
// (per-frame: import error → `readback_*` → upload; readback failure →
// Tier 2), without touching its files. The future `render_frame` Tier-1
// branch consults this before attempting staging.

/// Decide whether a native-import failure should engage the staging fallback.
///
/// * `true` — row-scoped share/import failures: missing `BIND_SHADER_RESOURCE`
///   (stages fine — the copy never samples), slice out of range (the arm
///   re-validates and fails closed), staging-creation/`Map` failures on a
///   retry, and unsupported formats (the arm re-gates *before* touching the
///   driver, so over-engaging fails closed cheaply — never wrong pixels).
/// * `false` — programming error (wrong handle kind), not-compiled, or
///   another row's failure: never this arm's business.
///
/// Fail-closed errors use the existing [`InteropError`] variants (no new ABI).
pub fn should_stage_after_import_error(err: &InteropError) -> bool {
    match err {
        InteropError::D3dShare { .. }
        | InteropError::UnsupportedFormat(_)
        | InteropError::Other(_) => true,
        _ => false,
    }
}

// ── Download source seam ──────────────────────────────────────────────────────

/// HW-gated source of `StagingBytes`: one synchronous staging download.
///
/// The trait is the headless test seam — `readback_d3d11va_with_source` runs
/// the full orchestration (handle check → dims → download → assemble)
/// against scripted mocks, while the real `D3dStagingDownload` needs a D3D11
/// device (feature-gated below). No per-row prober lives here: tier selection
/// stays in `ffi/src/lib.rs` (this module's `AGENTS.md` boundary).
///
/// `device` is `None` only for the mock seam (which performs no driver call);
/// the real arm rejects `None` as `D3dShare`. Threading the option through —
/// rather than splitting the trait — keeps one orchestration for both.
#[cfg(any(test, feature = "windows-d3d11va-d3d"))]
trait D3dStage {
    fn download(
        &self,
        texture_ptr: *mut c_void,
        subresource: u32,
        width: u32,
        height: u32,
        device: Option<&D3dDevice>,
    ) -> Result<StagingBytes, InteropError>;
}

/// Shared orchestration for the real arm and the mock tests.
#[cfg(any(test, feature = "windows-d3d11va-d3d"))]
fn readback_d3d11va_with_source(
    frame: &HwFrame,
    device: Option<&D3dDevice>,
    src: &dyn D3dStage,
) -> Result<CpuFrame, InteropError> {
    let (texture_ptr, subresource) = match &frame.handle {
        HwSurfaceHandle::D3d11va {
            texture_ptr,
            subresource,
        } => (*texture_ptr, *subresource),
        HwSurfaceHandle::Software { .. } => {
            return Err(InteropError::SurfaceTypeMismatch {
                expected: "d3d11va".into(),
                got: "software".into(),
            });
        }
        _ => {
            return Err(InteropError::SurfaceTypeMismatch {
                expected: "d3d11va".into(),
                got: "other".into(),
            });
        }
    };
    // Dims and null checks run before the driver is touched (headless-probed:
    // `seam_skips_driver_on_bad_input` asserts zero driver calls).
    validate_staging_dims(frame.width, frame.height)?;
    if texture_ptr.is_null() {
        return Err(InteropError::D3dShare {
            hresult: E_INVALIDARG_U32,
            msg: "D3D11VA readback given a null texture pointer".into(),
        });
    }
    let img = src.download(texture_ptr, subresource, frame.width, frame.height, device)?;
    assemble_cpu_frame(
        frame.width,
        frame.height,
        frame.pts_us,
        &frame.color_metadata,
        &img,
    )
}

/// Tier-1 readback: D3D11VA surface → owned `CpuFrame` (Windows + feature).
///
/// Runs synchronously on the render thread; the decoder surface is released
/// back to the pool when `frame` drops (the copy above holds no reference).
/// Zero-copy stays the default — this engages only where the native wrap
/// fails closed (see [`should_stage_after_import_error`]) or the prober
/// selects Tier 1.
///
/// Error contract for the future `render_frame` Tier-1 branch:
/// * `SurfaceTypeMismatch` — wrong handle kind (programming error, no retry).
/// * `UnsupportedFormat` — NV12/P010 gate or dims gate (fall to Tier 2).
/// * `D3dShare`/`Other` — driver/download failure (skip the frame; the
///   existing render-thread once-per-session warning covers observability).
///
/// # Sync
///
/// Render-thread blocking calls, no new threads, no fences (docs/14 §8): the
/// device lock is held across every context call and `Map` blocks until the
/// copy completes.
#[cfg(feature = "windows-d3d11va-d3d")]
pub fn readback_d3d11va_to_cpu(
    frame: &HwFrame,
    device: &D3dDevice,
) -> Result<CpuFrame, InteropError> {
    readback_d3d11va_with_source(frame, Some(device), &D3dStagingDownload)
}

/// Stub for Windows builds without the feature (mirrors the `import_*` stub).
#[cfg(not(feature = "windows-d3d11va-d3d"))]
pub fn readback_d3d11va_to_cpu(
    frame: &HwFrame,
    device: &D3dDevice,
) -> Result<CpuFrame, InteropError> {
    let _ = (frame, device);
    Err(InteropError::NotBuilt(
        "readback_d3d11va_to_cpu requires feature 'windows-d3d11va-d3d' on Windows".into(),
    ))
}

// ── Real D3D11 staging download (feature; HW-gated) ────────────────────────────

/// Real [`D3dStage`]: lock → borrow → `GetDesc` → gate → staging →
/// `CopySubresourceRegion` → `Map` → row-copy → `Unmap`, all inside one
/// synchronous call on the render thread. Needs a live D3D11 device and a
/// live decoder texture; every failure is fail-closed via [`InteropError`].
#[cfg(feature = "windows-d3d11va-d3d")]
struct D3dStagingDownload;

#[cfg(feature = "windows-d3d11va-d3d")]
impl D3dStage for D3dStagingDownload {
    fn download(
        &self,
        texture_ptr: *mut c_void,
        subresource: u32,
        width: u32,
        height: u32,
        device: Option<&D3dDevice>,
    ) -> Result<StagingBytes, InteropError> {
        use windows::core::Interface as _;
        use windows::Win32::Graphics::Direct3D11::{
            ID3D11Device, ID3D11Texture2D, D3D11_CPU_ACCESS_READ, D3D11_MAPPED_SUBRESOURCE,
            D3D11_MAP_READ, D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING,
        };
        use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;

        let device = device.ok_or_else(|| InteropError::D3dShare {
            hresult: E_FAIL_U32,
            msg: "D3D11VA readback needs the shared D3D11 device".into(),
        })?;
        if texture_ptr.is_null() {
            return Err(InteropError::D3dShare {
                hresult: E_INVALIDARG_U32,
                msg: "D3D11VA readback given a null texture pointer".into(),
            });
        }

        // ── Device lock first ─────────────────────────────────────────
        // Every immediate-context call below runs inside `Enter`/`Leave`
        // (Track-B finding, docs/22 §1a): the decode thread and FFmpeg's
        // recursive lock callbacks take the same lock. The render thread
        // blocks inside `Map` (docs/14 §8) — no fence, no new thread.
        let _lock = device
            .enter_device_lock()
            .ok_or_else(|| InteropError::D3dShare {
                hresult: E_FAIL_U32,
                msg: "D3D11VA readback refused: device exposes no ID3D11Multithread lock".into(),
            })?;

        // ── Borrow the decoder texture (no refcount change) ──────────
        // `from_raw_borrowed` borrows with no `Drop` and no `AddRef`; the
        // `HwFrame`'s drop guard keeps the pool slot alive for the
        // synchronous copy below (docs/20 §1.3).
        //
        // SAFETY: caller contract — live `ID3D11Texture2D *` or null (null
        // rejected above). Anything else non-live is UB per the usual COM
        // contract (docs/20 §3.2), same as the native wrap.
        let src_borrowed =
            unsafe { ID3D11Texture2D::from_raw_borrowed(&texture_ptr) }.ok_or_else(|| {
                InteropError::D3dShare {
                    hresult: E_INVALIDARG_U32,
                    msg: "D3D11VA readback given a null texture pointer".into(),
                }
            })?;
        // Owned handle for the call below: exactly one `AddRef`, released on
        // drop at function end (the `adopt_device` pattern in
        // `gpu-d3d/src/device.rs`). Keeps every use a plain
        // `&ID3D11Texture2D` — the `Param<ID3D11Resource>` shape `frame.rs`
        // already proves — instead of threading `Borrowed` through.
        // (`clone` is safe; only `from_raw_borrowed` is `unsafe` — docs/20 §2.)
        let src_texture: ID3D11Texture2D = src_borrowed.clone();

        // ── Dims + format from GetDesc, never AVFrame w/h ────────────
        // mpv `video/out/d3d11/hwdec_d3d11va.c:249-252`: the decode texture
        // may include padding (1080p coded at 1088 rows), so the texture size
        // is authoritative.
        let mut desc = std::mem::MaybeUninit::<D3D11_TEXTURE2D_DESC>::zeroed();
        // SAFETY: `src_texture` is live; `GetDesc` fully initialises the struct.
        unsafe { src_texture.GetDesc(desc.as_mut_ptr()) };
        // SAFETY: initialised by the `GetDesc` call above.
        let desc = unsafe { desc.assume_init() };

        if subresource >= desc.ArraySize {
            return Err(InteropError::D3dShare {
                hresult: E_INVALIDARG_U32,
                msg: format!(
                    "D3D11VA readback: subresource {subresource} out of range (array size {})",
                    desc.ArraySize
                ),
            });
        }
        if desc.Width < width || desc.Height < height {
            return Err(InteropError::D3dShare {
                hresult: E_FAIL_U32,
                msg: format!(
                    "D3D11VA readback: texture {}x{} smaller than frame {width}x{height}",
                    desc.Width, desc.Height
                ),
            });
        }
        // Gate before any copy (defense in depth: the assembler re-gates).
        let pix_fmt = d3d_format_to_pix_fmt(desc.Format.0 as u32)?;
        let bpp = CpuFrame::bytes_per_pixel(pix_fmt).ok_or_else(|| {
            InteropError::UnsupportedFormat(format!(
                "D3D11VA readback: no byte width for pixel format {pix_fmt}"
            ))
        })?;

        // ── Borrow the shared device (no refcount change) ────────────
        // `device_ptr` stays owned by the caller's `D3dDevice`;
        // `CreateTexture2D` only reads the vtable.
        //
        // SAFETY: `D3dDevice` contract — live device or null.
        let device_ptr = device.device_ptr();
        let device_borrowed =
            unsafe { ID3D11Device::from_raw_borrowed(&device_ptr) }.ok_or_else(|| {
                InteropError::D3dShare {
                    hresult: E_INVALIDARG_U32,
                    msg: "D3D11VA readback given a null device pointer".into(),
                }
            })?;
        let d3d_device: ID3D11Device = device_borrowed.clone();

        // ── Staging texture (mpv `hwdec_dxva2dxgi.c:212-230` lineage) ─
        // Same `Usage`/`CPUAccessFlags` as mpv's probe; full-frame rather
        // than 16×16 (the probe only tests idleness — a readback must hold
        // the whole copy). Dims + format come from the source `GetDesc`: a
        // NULL-box `CopySubresourceRegion` copies the whole subresource and
        // the debug layer errors when staging mismatches the source. Zero
        // bind flags — staging is never sampled, which is exactly why a
        // missing `BIND_SHADER_RESOURCE` on the source stages fine.
        let staging_desc = D3D11_TEXTURE2D_DESC {
            Width: desc.Width,
            Height: desc.Height,
            MipLevels: 1,
            ArraySize: 1,
            Format: desc.Format,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_STAGING,
            BindFlags: 0,
            CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
            MiscFlags: 0,
        };
        let mut staging: Option<ID3D11Texture2D> = None;
        // SAFETY: `d3d_device` is live; `staging_desc` is a fully initialised
        // local; `staging` receives the new reference.
        unsafe { d3d_device.CreateTexture2D(&staging_desc, None, Some(&mut staging)) }.map_err(
            |e| InteropError::D3dShare {
                hresult: e.code().0 as u32,
                msg: format!("CreateTexture2D staging failed: {e}"),
            },
        )?;
        let staging = staging.ok_or_else(|| InteropError::D3dShare {
            hresult: E_FAIL_U32,
            msg: "CreateTexture2D returned success with no staging texture".into(),
        })?;

        // ── Copy → Map (blocks) → row-copy → Unmap ────────────────────
        let ctx = device.context();
        // The runtime orders this behind decoder writes on the single shared
        // device — no fence (docs/22 §1f).
        //
        // SAFETY: `staging` and `src_texture` are live; NULL box copies the
        // whole source subresource into the exactly-sized staging texture.
        unsafe { ctx.CopySubresourceRegion(&staging, 0, 0, 0, 0, &src_texture, subresource, None) };
        // `Map` blocks until the copy completes — the entire sync story on
        // this row (mpv `:332-334`; MS ISurfaceQueue practice). Note the
        // windows-rs 0.62 binding carries no doc comment here (Tier-3 per
        // docs/20 §7): blocking is the oracle's claim, to be confirmed by the
        // Pixel-2 T1-forced probe — never asserted from headers alone.
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        // SAFETY: `staging` is a live staging texture; `mapped` receives the
        // mapping description.
        unsafe { ctx.Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped)) }.map_err(|e| {
            InteropError::D3dShare {
                hresult: e.code().0 as u32,
                msg: format!("Map staging texture failed: {e}"),
            }
        })?;
        let row_pitch = mapped.RowPitch as usize;
        let row_bytes = width as usize * bpp;
        // SAFETY: `mapped.pData` is readable for the validated range below;
        // `Unmap` runs on every path once `Map` succeeded.
        let owned: Vec<u8> = unsafe {
            // Unmaps before reporting: every early return below leaves the
            // staging texture unmapped.
            let unmap_and = |msg: String| {
                unsafe { ctx.Unmap(&staging, 0) };
                InteropError::D3dShare {
                    hresult: E_FAIL_U32,
                    msg,
                }
            };
            if mapped.pData.is_null() {
                return Err(unmap_and(
                    "Map returned success with null data pointer".into(),
                ));
            }
            if row_pitch < row_bytes {
                return Err(unmap_and(format!(
                    "staging RowPitch {row_pitch} narrower than row content {row_bytes}"
                )));
            }
            let y_span = row_pitch
                .checked_mul(height as usize)
                .ok_or_else(|| unmap_and("staging RowPitch*height overflow".into()))?;
            let uv_span = row_pitch
                .checked_mul(height as usize / 2)
                .ok_or_else(|| unmap_and("staging RowPitch*chroma-rows overflow".into()))?;
            let need = y_span
                .checked_add(uv_span)
                .ok_or_else(|| unmap_and("staging plane-span overflow".into()))?;
            let bytes = std::slice::from_raw_parts(mapped.pData as *const u8, need).to_vec();
            ctx.Unmap(&staging, 0);
            bytes
        };

        tracing::debug!(
            dxgi_format = desc.Format.0,
            width = desc.Width,
            height = desc.Height,
            row_pitch,
            "D3D11VA → CPU staging readback complete"
        );
        Ok(StagingBytes {
            dxgi_format: desc.Format.0 as u32,
            width: desc.Width,
            height: desc.Height,
            row_pitch: mapped.RowPitch,
            data: owned,
        })
    }
}

// ── Tier-1 staging tests (docs/14 §10 headless slice, Windows CI) ─────────────
//
// This module is Windows-only (parent module `#[cfg(target_os)]`, `D3d11va`
// variant likewise), so these run on Windows CI — including feature-less
// builds, where the pure seam still compiles — not in the Linux suite.
// Everything here runs without a GPU: param validation, the NV12/P010 gate
// matrix, stride math, and scripted download-outcome sequences through the
// `D3dStage` seam. The real download (`D3dStagingDownload`) needs a D3D11
// device and is covered by the HW-gated placeholder at the bottom (honestly
// `#[ignore]`d here).

#[cfg(test)]
mod staging_tests {
    use super::*;
    use std::cell::Cell;

    /// Fill `len` bytes with position-dependent content (`(i*7+1)%256`), the
    /// same readable pattern decode's `CpuFrame` tests use.
    fn patterned(len: usize) -> Vec<u8> {
        (0..len).map(|i| ((i * 7 + 1) % 256) as u8).collect()
    }

    /// Synthetic staging download: 8x4 NV12, RowPitch 12 (content 8).
    fn mock_nv12_staging() -> StagingBytes {
        let row_pitch = 12usize;
        let mut data = vec![0u8; row_pitch * 4 + row_pitch * 2];
        data[0..row_pitch * 4].copy_from_slice(&patterned(row_pitch * 4));
        let coff = row_pitch * 4;
        data[coff..coff + row_pitch * 2].copy_from_slice(&patterned(row_pitch * 2));
        StagingBytes {
            dxgi_format: DXGI_FORMAT_NV12_V,
            width: 8,
            height: 4,
            row_pitch: row_pitch as u32,
            data,
        }
    }

    // ── DXGI literals (docs/22 §5 drift-guard: pin both spellings) ──

    #[test]
    fn dxgi_literals_are_stable_abi() {
        // DXGI header values (checked into the test so a header bump is loud).
        assert_eq!(
            (DXGI_FORMAT_NV12_V, DXGI_FORMAT_P010_V, DXGI_FORMAT_P016_V),
            (103, 104, 105)
        );
    }

    /// Pin the literals against the real windows-rs constants (feature only —
    /// needs the `windows` dep, like the real arm).
    #[cfg(feature = "windows-d3d11va-d3d")]
    #[test]
    fn dxgi_literals_match_windows() {
        use windows::Win32::Graphics::Dxgi::Common::{
            DXGI_FORMAT_NV12, DXGI_FORMAT_P010, DXGI_FORMAT_P016,
        };
        assert_eq!(DXGI_FORMAT_NV12_V, DXGI_FORMAT_NV12.0 as u32);
        assert_eq!(DXGI_FORMAT_P010_V, DXGI_FORMAT_P010.0 as u32);
        assert_eq!(DXGI_FORMAT_P016_V, DXGI_FORMAT_P016.0 as u32);
    }

    // ── Gate matrix (§10.3 analog) ──

    #[test]
    fn gate_accepts_nv12_p010() {
        assert_eq!(
            d3d_format_to_pix_fmt(DXGI_FORMAT_NV12_V).expect("NV12 gated"),
            CpuFrame::PIX_FMT_NV12
        );
        assert_eq!(
            d3d_format_to_pix_fmt(DXGI_FORMAT_P010_V).expect("P010 gated"),
            CpuFrame::PIX_FMT_P010
        );
    }

    #[test]
    fn gate_rejects_matrix() {
        // P016 (native-only, see gate docs), 420_OPAQUE/106 (yuv420p frames
        // context, no shader support — Tier 2), RGB(A) sampling formats,
        // zero/garbage.
        for dxgi in [
            DXGI_FORMAT_P016_V, // 105
            106,                // 420_OPAQUE
            28,                 // R8G8B8A8_UNORM
            87,                 // B8G8R8A8_UNORM
            0,
            0xDEAD_BEEF,
        ] {
            let err = d3d_format_to_pix_fmt(dxgi).expect_err("must reject");
            assert!(
                matches!(err, InteropError::UnsupportedFormat(_)),
                "dxgi {dxgi}: wrong variant: {err}"
            );
            assert!(err.to_string().contains("unsupported"), "msg: {err}");
        }
    }

    // ── Dimension validation (§10.1 analog) ──

    #[test]
    fn dims_validation() {
        assert!(validate_staging_dims(1920, 1080).is_ok());
        assert!(validate_staging_dims(3840, 2160).is_ok());
        assert!(validate_staging_dims(2, 2).is_ok());
        for (w, h) in [
            (0, 1080),
            (1920, 0),
            (0, 0),
            (1920, 1081),
            (1921, 1080),
            (7, 5),
        ] {
            let err = validate_staging_dims(w, h).expect_err("must reject");
            assert!(
                matches!(err, InteropError::UnsupportedFormat(_)),
                "{w}x{h}: wrong variant: {err}"
            );
        }
    }

    // ── Row-copy math (§10.1: stride-independent extraction) ──

    #[test]
    fn extract_rows_padded_nv12() {
        // Mapped staging: luma RowPitch 12 (content 8), chroma back-to-back.
        let row_pitch = 12usize;
        let mut data = vec![0u8; row_pitch * 4 + row_pitch * 2];
        data[0..row_pitch * 4].copy_from_slice(&patterned(row_pitch * 4));
        let coff = row_pitch * 4;
        data[coff..coff + row_pitch * 2].copy_from_slice(&patterned(row_pitch * 2));
        let y = extract_staging_plane(&data, 0, row_pitch, 8, 4).expect("luma extract");
        assert_eq!(y.len(), 32);
        assert_eq!(&y[0..8], &patterned(row_pitch * 4)[0..8]);
        assert_eq!(&y[24..32], &patterned(row_pitch * 4)[36..44]);
        let uv = extract_staging_plane(&data, coff, row_pitch, 8, 2).expect("chroma extract");
        assert_eq!(uv.len(), 16);
        assert_eq!(&uv[8..16], &patterned(row_pitch * 2)[12..20]);
    }

    #[test]
    fn extract_rows_p010_widths() {
        // 8-wide P010: content row = 16 bytes, driver RowPitch 24.
        let data = patterned(24 * 6);
        let y = extract_staging_plane(&data, 0, 24, 16, 4).expect("luma");
        assert_eq!(y.len(), 64);
        assert_eq!(&y[16..32], &data[24..40]);
        let uv = extract_staging_plane(&data, 24 * 4, 24, 16, 2).expect("chroma");
        assert_eq!(uv.len(), 32);
    }

    #[test]
    fn extract_rows_rejects_overruns() {
        let data = patterned(64);
        // RowPitch narrower than content.
        assert!(extract_staging_plane(&data, 0, 4, 8, 4).is_err());
        // Offset outside the buffer.
        assert!(extract_staging_plane(&data, 100, 8, 8, 1).is_err());
        // Rows run past the end.
        assert!(extract_staging_plane(&data, 0, 8, 8, 100).is_err());
        // Offset+span overflow (must error, never panic/wrap).
        assert!(extract_staging_plane(&data, usize::MAX - 4, 8, 8, 1).is_err());
        // RowPitch*rows overflow.
        assert!(extract_staging_plane(&data, 0, usize::MAX / 2 + 1, 8, 3).is_err());
        // Zero rows is a well-defined empty copy.
        assert_eq!(
            extract_staging_plane(&data, 0, 8, 8, 0).expect("empty"),
            Vec::<u8>::new()
        );
    }

    // ── Pure assembly (§10.1: layout math end to end) ──

    #[test]
    fn assemble_nv12_mock() {
        let img = mock_nv12_staging();
        let color = ColorMetadata {
            color_primaries: 1,
            ..ColorMetadata::default()
        };
        let cpu = assemble_cpu_frame(8, 4, 4321, &color, &img).expect("assemble");
        assert_eq!((cpu.width, cpu.height), (8, 4));
        assert_eq!(cpu.pix_fmt, CpuFrame::PIX_FMT_NV12);
        assert_eq!(cpu.strides, [8, 8]); // compacted to content width
        assert_eq!(cpu.pts_us, 4321);
        assert_eq!(cpu.color_metadata.color_primaries, 1);
        assert_eq!(cpu.planes[0].len(), 32);
        assert_eq!(cpu.planes[1].len(), 16);
        // Content survived the padded-pitch copy exactly.
        assert_eq!(&cpu.planes[0][0..8], &patterned(12 * 4)[0..8]);
        assert_eq!(cpu.row(0, 3).expect("row").len(), 8);
        assert_eq!(cpu.row(1, 1).expect("crow").len(), 8);
    }

    #[test]
    fn assemble_p010_mock() {
        // 8x4 P010, RowPitch 24, content 16.
        let row_pitch = 24usize;
        let data = patterned(row_pitch * 6);
        let img = StagingBytes {
            dxgi_format: DXGI_FORMAT_P010_V,
            width: 8,
            height: 4,
            row_pitch: row_pitch as u32,
            data,
        };
        let cpu = assemble_cpu_frame(8, 4, 0, &ColorMetadata::default(), &img).expect("assemble");
        assert_eq!(cpu.pix_fmt, CpuFrame::PIX_FMT_P010);
        assert_eq!(cpu.strides, [16, 16]);
        assert_eq!(cpu.planes[0].len(), 64);
        assert_eq!(cpu.planes[1].len(), 32);
        assert_eq!(cpu.row(0, 0).expect("row").len(), 16);
    }

    #[test]
    fn assemble_ignores_texture_padding() {
        // 1080p-in-1088 texture: staging is taller than the frame; extra rows
        // are ignored, the CpuFrame carries container dims.
        let row_pitch = 1920usize;
        let mut data = vec![0u8; row_pitch * 1088 + row_pitch * 544];
        data[0..row_pitch * 1088].copy_from_slice(&patterned(row_pitch * 1088));
        let img = StagingBytes {
            dxgi_format: DXGI_FORMAT_NV12_V,
            width: 1920,
            height: 1088,
            row_pitch: row_pitch as u32,
            data,
        };
        let cpu =
            assemble_cpu_frame(1920, 1080, 0, &ColorMetadata::default(), &img).expect("assemble");
        assert_eq!((cpu.width, cpu.height), (1920, 1080));
        assert_eq!(cpu.planes[0].len(), 1920 * 1080);
        assert_eq!(cpu.planes[1].len(), 1920 * 540);
    }

    #[test]
    fn gate_precedes_copy() {
        // A rejected format with overrunning geometry would fail the copy —
        // but the format gate must fire first (proves gate-before-download
        // ordering for the real arm).
        let img = StagingBytes {
            dxgi_format: 106, // 420_OPAQUE
            width: 8,
            height: 4,
            row_pitch: 1, // narrower than any row: copy could never succeed
            data: vec![0u8; 64],
        };
        let err = assemble_cpu_frame(8, 4, 0, &ColorMetadata::default(), &img)
            .expect_err("gate must fire");
        assert!(
            matches!(err, InteropError::UnsupportedFormat(_)),
            "wrong variant: {err}"
        );
    }

    #[test]
    fn assemble_rejects_small_staging() {
        let mut img = mock_nv12_staging();
        img.width = 4; // driver staging smaller than the frame
        let err =
            assemble_cpu_frame(8, 4, 0, &ColorMetadata::default(), &img).expect_err("must reject");
        assert!(matches!(err, InteropError::D3dShare { .. }), "msg: {err}");
    }

    // ── Fallthrough classifier (staging semantics) ──

    #[test]
    fn fallthrough_matrix() {
        // Stageable: row-scoped share/import failures. The arm re-gates and
        // re-validates before touching the driver, so engaging here is a cheap
        // fail-closed on rows the arm cannot serve (e.g. 420_OPAQUE).
        for err in [
            InteropError::D3dShare {
                hresult: 0x8007_0057,
                msg: "D3D11VA readback: subresource 3 out of range (array size 2)".into(),
            },
            InteropError::D3dShare {
                hresult: 0x8000_4005,
                msg: "Map staging texture failed".into(),
            },
            InteropError::UnsupportedFormat(
                "d3d11va import failed for DXGI format 103 (shader resource \
                 (frames context lacks BIND_SHADER_RESOURCE))"
                    .into(),
            ),
            InteropError::UnsupportedFormat(
                "d3d11va import failed for DXGI format 106 (video sampling \
                 (v1: NV12/P010/P016 only))"
                    .into(),
            ),
            InteropError::Other("d3d11va import failed: SharedHandle(..)".into()),
        ] {
            assert!(should_stage_after_import_error(&err), "must stage: {err}");
        }
        // Never this arm: programming error, not-compiled, other rows.
        for err in [
            InteropError::SurfaceTypeMismatch {
                expected: "d3d11va".into(),
                got: "software".into(),
            },
            InteropError::NotBuilt("readback needs feature".into()),
            InteropError::VaapiExport("other row".into()),
            InteropError::Vulkan("other row".into()),
        ] {
            assert!(
                !should_stage_after_import_error(&err),
                "must not stage: {err}"
            );
        }
    }

    // ── Seam sequences: scripted download outcomes (§10.4 analog) ──

    /// Scripted [`D3dStage`]: records calls, replays one outcome. Takes no
    /// device (`None` at the orchestration call) — it performs no driver call.
    struct MockStage {
        calls: Cell<usize>,
        fail_msg: Option<String>,
    }

    impl MockStage {
        fn ok() -> Self {
            Self {
                calls: Cell::new(0),
                fail_msg: None,
            }
        }

        fn failing(msg: &str) -> Self {
            Self {
                calls: Cell::new(0),
                fail_msg: Some(msg.into()),
            }
        }
    }

    impl D3dStage for MockStage {
        fn download(
            &self,
            _texture: *mut c_void,
            _subresource: u32,
            _w: u32,
            _h: u32,
            _device: Option<&D3dDevice>,
        ) -> Result<StagingBytes, InteropError> {
            self.calls.set(self.calls.get() + 1);
            match &self.fail_msg {
                None => Ok(mock_nv12_staging()),
                Some(msg) => Err(InteropError::D3dShare {
                    hresult: E_FAIL_U32,
                    msg: msg.clone(),
                }),
            }
        }
    }

    fn d3d11va_frame(w: u32, h: u32) -> HwFrame {
        HwFrame::new(
            HwSurfaceHandle::D3d11va {
                // Never dereferenced by the mock; non-null so the null guard passes.
                texture_ptr: 0x1234 as *mut c_void,
                subresource: 2,
            },
            9000,
            0,
            w,
            h,
            3,
            ColorMetadata::default(),
        )
    }

    #[test]
    fn seam_success_passthrough() {
        let mock = MockStage::ok();
        let cpu =
            readback_d3d11va_with_source(&d3d11va_frame(8, 4), None, &mock).expect("readback");
        assert_eq!(mock.calls.get(), 1);
        assert_eq!((cpu.width, cpu.height), (8, 4));
        assert_eq!(cpu.pix_fmt, CpuFrame::PIX_FMT_NV12);
        assert_eq!(cpu.pts_us, 9000);
    }

    #[test]
    fn seam_propagates_driver_failure() {
        let mock = MockStage::failing("Map staging texture failed: E_FAIL");
        let err = readback_d3d11va_with_source(&d3d11va_frame(8, 4), None, &mock)
            .expect_err("must propagate");
        assert_eq!(mock.calls.get(), 1);
        assert!(
            matches!(err, InteropError::D3dShare { .. }),
            "wrong variant: {err}"
        );
        assert!(err.to_string().contains("Map staging"), "msg: {err}");
    }

    #[test]
    fn seam_skips_driver_on_bad_input() {
        let mock = MockStage::ok();
        // Wrong handle kind: mismatch before any driver call.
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
        let err = readback_d3d11va_with_source(&sw, None, &mock).expect_err("mismatch");
        assert!(
            matches!(err, InteropError::SurfaceTypeMismatch { .. }),
            "wrong variant: {err}"
        );
        // Odd height: dims gate before any driver call.
        let odd = d3d11va_frame(8, 5);
        let err = readback_d3d11va_with_source(&odd, None, &mock).expect_err("odd height");
        assert!(
            matches!(err, InteropError::UnsupportedFormat(_)),
            "wrong variant: {err}"
        );
        // Null texture: null guard before any driver call.
        let mut null = d3d11va_frame(8, 4);
        null.handle = HwSurfaceHandle::D3d11va {
            texture_ptr: std::ptr::null_mut(),
            subresource: 0,
        };
        let err = readback_d3d11va_with_source(&null, None, &mock).expect_err("null texture");
        assert!(
            matches!(err, InteropError::D3dShare { .. }),
            "wrong variant: {err}"
        );
        assert_eq!(mock.calls.get(), 0, "driver must not be touched");
    }

    // ── HW-gated squared-away items (need a real D3D11 device) ──

    /// Full §10.9 pixel-compare (Tier-1 vs Tier-0 frame): HW-gated, ignored
    /// here. Kept as a named placeholder so the acceptance case is not lost.
    ///
    /// Box/HW needs: the baseline Windows box (Intel HD 2500 / FL 11.0 per
    /// docs/20 §5.4, or any D3D11.0+ device — WARP proves nothing about
    /// pixels), H.264 clip; run `.\scripts\windows\verify.ps1` green first,
    /// then the Pixel-2 T1-forced run: decode H.264 via D3D11VA with the
    /// native wrap forced to fail (or the prober pinned to Tier 1) →
    /// `readback_d3d11va_to_cpu` → upload → pixel-compare vs the zero-copy
    /// frame (8-bit rounding tolerance, not bit-exact); assert frame time <
    /// 2× Tier-0 median with a clean D3D11 debug-layer log.
    #[test]
    #[ignore = "needs D3D11 device + decoded surface (real HW, docs/14 §10.9)"]
    fn hw_pixel_compare_vs_zero_copy() {
        // On the HW box: force Tier 1 → readback → upload → pixel-compare vs
        // the native `D3dFrame` path (tolerance for 8-bit rounding, not
        // bit-exact); assert frame time < 2x Tier-0 median.
    }
}
