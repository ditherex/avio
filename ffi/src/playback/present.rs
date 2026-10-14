#[cfg(any(test, feature = "cpu-present"))]
use engine_core::EngineError;

// ── Tier-3 CPU-present sink: pure probe + mapping (docs/29 §2a) ─────────────
//
// Render-side tier probe + pure argument mapping for the Tier-3 dispatch in
// `Renderer::render_software` below. This is the sink-side slot beside the
// decode-side Tier-0→Tier-1→Tier-2 probe order (`ffi/src/lib.rs`
// `DecodeTier`, docs/14 §7 — that file is a sequenced hotspot owned by
// another agent, so the decode order itself is untouched here): an attached
// GPU pipeline takes the Tier-2 upload; otherwise an attached Tier-3
// presenter takes the CPU sink; otherwise the legacy passthrough. Order =
// fastest correct path first (docs/14 §7 shape).
//
// Module level (not in `impl Renderer`): Rust forbids enums in `impl`
// blocks. The engage methods that consume these live in the `impl` below.
//
// Gating: the pure helpers compile under `any(test, feature =
// "cpu-present")` so the headless suite pins them on every config while
// default lib builds stay warning-free. The presenter slot, the engage path,
// and the materialisation (in the `impl` below) compile only under
// `cpu-present` (default OFF). Without the feature (or without an attached
// presenter) `render_software` behaves exactly as before.

/// Render-side sink tier for a CPU-bound frame: which exit of the
/// `render_software` dispatch takes it. Complement to the decode-side
/// `DecodeTier` — this enumerates *sinks*, not decoders.
#[cfg(any(test, feature = "cpu-present"))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PresentTier {
    /// GPU upload tail (`render_software_upload`) — needs an attached
    /// pipeline (Tier-2 decode feeding a GPU sink, docs/14 §6).
    GpuUpload,
    /// CPU present (`CpuPresenter::present_nv12` / `present_p010`) — needs
    /// an attached Tier-3 presenter and no GPU pipeline (docs/29 §2a).
    CpuPresent,
    /// Legacy CPU passthrough payload (no GPU path at all).
    Passthrough,
}

/// Select the sink tier for a software/CPU-bound frame.
///
/// Pure — pinned headlessly below on every config (docs/29 §5.4 analog).
/// `has_pipeline` wins over `has_cpu_presenter`: a machine with a GPU
/// path never sinks to the CPU presenter.
#[cfg(any(test, feature = "cpu-present"))]
pub(crate) fn probe_present_tier(has_pipeline: bool, has_cpu_presenter: bool) -> PresentTier {
    if has_pipeline {
        PresentTier::GpuUpload
    } else if has_cpu_presenter {
        PresentTier::CpuPresent
    } else {
        PresentTier::Passthrough
    }
}

/// Tier-3 pixel-format selector: the `CpuFrame` integer format mapped to
/// the present-side converter entry. v1 gate mirrors the `CpuFrame`
/// contract (NV12/P010 only, docs/14 §5); anything else fails closed as
/// `InteropError` (the Tier-2-fallthrough spelling), never silent.
#[cfg(any(test, feature = "cpu-present"))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Tier3Format {
    Nv12,
    P010,
}

/// Map a `CpuFrame` `pix_fmt` to the Tier-3 converter entry. Pure —
/// pinned headlessly below on every config.
#[cfg(any(test, feature = "cpu-present"))]
pub(crate) fn tier3_upload_format(pix_fmt: i32) -> Result<Tier3Format, EngineError> {
    if pix_fmt == engine_decode::CpuFrame::PIX_FMT_NV12 {
        Ok(Tier3Format::Nv12)
    } else if pix_fmt == engine_decode::CpuFrame::PIX_FMT_P010 {
        Ok(Tier3Format::P010)
    } else {
        Err(EngineError::InteropError(format!(
            "Tier-3 CPU present: unsupported pixel format {pix_fmt} (v1: NV12/P010 only)"
        )))
    }
}

/// Tier-3 present argument mapping: `CpuFrame` planes/strides/dims → the
/// present-side `present_nv12` / `present_p010` entries (docs/29 §2a).
///
/// Returns `(y_plane, y_stride, uv_plane, uv_stride, width, height)` —
/// strides pass through verbatim (decoder padding preserved; the
/// converter never assumes `stride == width * bpp`). Pure — pinned
/// headlessly below on every config.
#[cfg(any(test, feature = "cpu-present"))]
pub(crate) fn tier3_present_args(
    cpu: &engine_decode::CpuFrame,
) -> (&[u8], usize, &[u8], usize, u32, u32) {
    (
        cpu.planes[0].as_slice(),
        cpu.strides[0],
        cpu.planes[1].as_slice(),
        cpu.strides[1],
        cpu.width,
        cpu.height,
    )
}
