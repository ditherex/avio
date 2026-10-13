//! Tier-3 CPU fallback: planar NV12/P010 → packed XRGB8888 conversion plus
//! damage-rect math.
//!
//! This module is **present-side glue** and deliberately has no `softbuffer`
//! dependency, so it compiles (and its tests run) on every build, including
//! the default stub build with `cpu-present` off.
//!
//! # Dependency-placement choice (no crate cycle)
//!
//! The canonical CPU carrier [`CpuFrame`][decode-carrier] lives in
//! `engine-decode` (`decode/src/hw_frame.rs:318`), and `present/` does not
//! depend on `engine-decode` today. This module takes **plain plane
//! arguments** (`&[u8]` + strides + dimensions) instead of adding that edge:
//!
//! * no new inter-crate coupling for a fallback path,
//! * no FFmpeg native-lib weight behind the `cpu-present` feature,
//! * the future dispatch site (in `ffi/`, which already sees both crates)
//!   adapts `CpuFrame { planes, strides, width, height }` to these arguments
//!   in a few lines — see the `Tier-3 hook (post-tier1-wiring)` comment on
//!   the `cpu-present`-gated presenter.
//!
//! [decode-carrier]: https://git.bangersys.xyz/bangersys/avio
//!
//! # Colour honesty (no-LCD rule)
//!
//! Conversion is integer ITU-R BT.601 **limited-range** SDR math — the same
//! fixed-point kernel family FFmpeg's swscale uses for BT.601 content —
//! applied per pixel from the subsampled chroma pair. It is an SDR
//! approximation, not tone mapping: P010 (10-bit) inputs are truncated to
//! 8-bit (`>> 2`, exact for the nominal black/white points) and HDR
//! metadata is **ignored** on this path. The libplacebo GPU path remains
//! the only colour-critical output. Never claim GPU parity for Tier 3.
//!
//! # Buffer contract
//!
//! Output is one `u32` per pixel, row-major, top-left first, packed
//! `0x00RRGGBB`: the top byte is **always zero** per the `softbuffer`
//! `Buffer` data-representation contract (highest 8 bits must be 0, then
//! R, G, B). Backends ignore the X byte; we never smuggle alpha in it.

use crate::PresentError;

/// Planar CPU pixel format accepted by the Tier-3 converter.
///
/// v1 gate mirrors the `CpuFrame` contract (`decode/src/hw_frame.rs`):
/// NV12 and P010 only. Anything else is rejected at the future dispatch
/// site before reaching this module.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CpuPixFmt {
    /// 8-bit 4:2:0 bi-planar: full-res Y + interleaved U,V at half width
    /// and half height.
    Nv12,
    /// 10-bit 4:2:0 bi-planar: u16-LE words, top-aligned (valid range
    /// 64..=960, neutral 512), same geometry as NV12.
    P010,
}

impl CpuPixFmt {
    /// Bytes per sample (1 for NV12, 2 for P010 u16 words).
    pub fn bytes_per_sample(self) -> usize {
        match self {
            CpuPixFmt::Nv12 => 1,
            CpuPixFmt::P010 => 2,
        }
    }
}

/// Pack 8-bit R/G/B into the softbuffer XRGB8888 word (`0x00RRGGBB`).
///
/// The top byte is forced to zero: the `softbuffer` contract requires it,
/// and Tier 3 carries no alpha channel.
pub fn pack_xrgb(r: u8, g: u8, b: u8) -> u32 {
    (u32::from(r) << 16) | (u32::from(g) << 8) | u32::from(b)
}

/// Integer ITU-R BT.601 limited-range Y'CbCr → R'G'B'.
///
/// Inputs are 8-bit limited-range samples (Y 16..=235, Cb/Cr 16..=240,
/// neutral 128). Out-of-range inputs clip, never wrap. Coefficients are
/// the standard fixed-point form (`298/409/100/208/516`, `>> 8` with
/// rounding): black (16,128,128) maps to exactly (0,0,0) and white
/// (235,128,128) to exactly (255,255,255).
pub fn yuv_to_rgb_601(y: u8, u: u8, v: u8) -> (u8, u8, u8) {
    let c = i32::from(y) - 16;
    let d = i32::from(u) - 128;
    let e = i32::from(v) - 128;
    let r = (298 * c + 409 * e + 128) >> 8;
    let g = (298 * c - 100 * d - 208 * e + 128) >> 8;
    let b = (298 * c + 516 * d + 128) >> 8;
    (clip_u8(r), clip_u8(g), clip_u8(b))
}

fn clip_u8(v: i32) -> u8 {
    v.clamp(0, 255) as u8
}

/// Shared layout validation for both converters.
///
/// Enforces the `CpuFrame` §5 contract subset relevant to a CPU sink:
/// non-zero even dimensions (4:2:0 chroma has no well-defined size
/// otherwise), per-plane strides covering the row width, and plane buffers
/// holding exactly `stride × plane_rows` bytes (padding preserved — the
/// converter never assumes `stride == width × bpp`). Checked arithmetic
/// throughout: overflow fails closed.
fn validate_planes(
    fmt: CpuPixFmt,
    y_plane: &[u8],
    y_stride: usize,
    uv_plane: &[u8],
    uv_stride: usize,
    width: u32,
    height: u32,
) -> Result<(), PresentError> {
    let what = match fmt {
        CpuPixFmt::Nv12 => "NV12",
        CpuPixFmt::P010 => "P010",
    };
    if width == 0 || height == 0 {
        return Err(PresentError::InvalidFrame(format!(
            "Tier-3 {what}: invalid dimensions {width}x{height}"
        )));
    }
    if width % 2 != 0 || height % 2 != 0 {
        return Err(PresentError::InvalidFrame(format!(
            "Tier-3 {what}: odd dimensions {width}x{height} (4:2:0 needs even widths and heights)"
        )));
    }
    let bpp = fmt.bytes_per_sample();
    let row_bytes = (width as usize)
        .checked_mul(bpp)
        .ok_or_else(|| PresentError::InvalidFrame(format!("Tier-3 {what}: width overflow")))?;
    if y_stride < row_bytes {
        return Err(PresentError::InvalidFrame(format!(
            "Tier-3 {what}: luma stride {y_stride} smaller than row width {row_bytes}"
        )));
    }
    if uv_stride < row_bytes {
        return Err(PresentError::InvalidFrame(format!(
            "Tier-3 {what}: chroma stride {uv_stride} smaller than row width {row_bytes}"
        )));
    }
    let chroma_rows = (height / 2) as usize;
    let y_len = (y_stride as u128)
        .checked_mul(height as u128)
        .ok_or_else(|| PresentError::InvalidFrame(format!("Tier-3 {what}: luma size overflow")))?;
    let uv_len = (uv_stride as u128)
        .checked_mul(chroma_rows as u128)
        .ok_or_else(|| {
            PresentError::InvalidFrame(format!("Tier-3 {what}: chroma size overflow"))
        })?;
    if y_plane.len() as u128 != y_len {
        return Err(PresentError::InvalidFrame(format!(
            "Tier-3 {what}: luma plane holds {} bytes, expected {y_len} (stride {y_stride} × {height} rows)",
            y_plane.len(),
        )));
    }
    if uv_plane.len() as u128 != uv_len {
        return Err(PresentError::InvalidFrame(format!(
            "Tier-3 {what}: chroma plane holds {} bytes, expected {uv_len} (stride {uv_stride} × {chroma_rows} rows)",
            uv_plane.len(),
        )));
    }
    Ok(())
}

/// Convert NV12 planes + strides to a packed XRGB8888 buffer.
///
/// * `y_plane`: `y_stride × height` bytes, full resolution.
/// * `uv_plane`: `uv_stride × height/2` bytes, interleaved U,V pairs at half
///   width and half height; pixel `(x, y)` uses pair `x/2` of row `y/2`.
/// * Strides may exceed the row width (decoder padding); padding bytes are
///   never read.
///
/// Returns `width × height` words, `0x00RRGGBB` each. See the module docs
/// for the colour-honesty statement.
pub fn convert_nv12_to_xrgb(
    y_plane: &[u8],
    y_stride: usize,
    uv_plane: &[u8],
    uv_stride: usize,
    width: u32,
    height: u32,
) -> Result<Vec<u32>, PresentError> {
    validate_planes(
        CpuPixFmt::Nv12,
        y_plane,
        y_stride,
        uv_plane,
        uv_stride,
        width,
        height,
    )?;
    let out_len = (width as usize)
        .checked_mul(height as usize)
        .ok_or_else(|| PresentError::InvalidFrame("Tier-3 NV12: output size overflow".into()))?;
    let mut out = Vec::with_capacity(out_len);
    for y in 0..height as usize {
        let y_row = &y_plane[y * y_stride..(y + 1) * y_stride];
        let uv_row = &uv_plane[(y / 2) * uv_stride..(y / 2 + 1) * uv_stride];
        for x in 0..width as usize {
            let yy = y_row[x];
            let pair = (x / 2) * 2;
            let (r, g, b) = yuv_to_rgb_601(yy, uv_row[pair], uv_row[pair + 1]);
            out.push(pack_xrgb(r, g, b));
        }
    }
    debug_assert_eq!(out.len(), out_len);
    Ok(out)
}

/// Convert P010 planes + strides to a packed XRGB8888 buffer.
///
/// Layout is NV12 with u16-LE top-aligned words instead of bytes: pixel
/// `(x, y)` reads luma word `x` of luma row `y` and chroma words `2*(x/2)`
/// (U), `2*(x/2)+1` (V) of chroma row `y/2`. Strides are in **bytes** and
/// must cover `width × 2`. Each word is reduced to 8-bit with `>> 2`
/// (exact for the nominal points: 64→16 black, 940→235 white, 512→128
/// neutral) before the same BT.601 kernel as NV12. 10-bit precision above
/// 8-bit is discarded: HDR on this path is best-effort SDR approximation.
pub fn convert_p010_to_xrgb(
    y_plane: &[u8],
    y_stride: usize,
    uv_plane: &[u8],
    uv_stride: usize,
    width: u32,
    height: u32,
) -> Result<Vec<u32>, PresentError> {
    validate_planes(
        CpuPixFmt::P010,
        y_plane,
        y_stride,
        uv_plane,
        uv_stride,
        width,
        height,
    )?;
    let out_len = (width as usize)
        .checked_mul(height as usize)
        .ok_or_else(|| PresentError::InvalidFrame("Tier-3 P010: output size overflow".into()))?;
    let word_at = |row: &[u8], word: usize| -> u8 {
        let b = &row[word * 2..word * 2 + 2];
        (u16::from_le_bytes([b[0], b[1]]) >> 2) as u8
    };
    let mut out = Vec::with_capacity(out_len);
    for y in 0..height as usize {
        let y_row = &y_plane[y * y_stride..(y + 1) * y_stride];
        let uv_row = &uv_plane[(y / 2) * uv_stride..(y / 2 + 1) * uv_stride];
        for x in 0..width as usize {
            let yy = word_at(y_row, x);
            let pair = x / 2;
            let (r, g, b) =
                yuv_to_rgb_601(yy, word_at(uv_row, pair * 2), word_at(uv_row, pair * 2 + 1));
            out.push(pack_xrgb(r, g, b));
        }
    }
    debug_assert_eq!(out.len(), out_len);
    Ok(out)
}

// ── Damage math (pure, no softbuffer link) ──────────────────────────────────

/// A damaged region in surface pixels: origin `(x, y)` plus size.
///
/// Tier-3 v1 always presents full frames (video changes every pixel every
/// frame at 24–60 fps, so damage accumulation buys nothing until
/// subtitle/OSD compositing arrives per `docs/10-subtitle-design.md`).
/// This type exists so the full-frame rect construction and its bounds
/// arithmetic are unit-tested headlessly; the `cpu-present` presenter
/// converts it into `softbuffer::Rect` only when that future work needs it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DamageRect {
    /// Left edge in pixels.
    pub x: u32,
    /// Top edge in pixels.
    pub y: u32,
    /// Width in pixels (always non-zero).
    pub width: u32,
    /// Height in pixels (always non-zero).
    pub height: u32,
}

impl DamageRect {
    /// True when the rect lies fully inside a `surface_width × surface_height`
    /// surface: no negative origins possible (unsigned), no edge past the
    /// surface (checked addition, overflow fails closed).
    pub fn fits_inside(&self, surface_width: u32, surface_height: u32) -> bool {
        let Some(right) = self.x.checked_add(self.width) else {
            return false;
        };
        let Some(bottom) = self.y.checked_add(self.height) else {
            return false;
        };
        right <= surface_width && bottom <= surface_height
    }
}

/// Build the v1 full-frame damage rect for a surface.
///
/// Rejects zero-size surfaces (a zero-size surface cannot back a present,
/// mirroring `Surface::new`).
pub fn full_frame_damage(
    surface_width: u32,
    surface_height: u32,
) -> Result<DamageRect, PresentError> {
    if surface_width == 0 || surface_height == 0 {
        return Err(PresentError::InvalidFrame(format!(
            "Tier-3 damage: zero-size surface {surface_width}x{surface_height}"
        )));
    }
    Ok(DamageRect {
        x: 0,
        y: 0,
        width: surface_width,
        height: surface_height,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    // ── Hand-computed BT.601 vectors ──────────────────────────────────────
    //
    // Kernel: R=(298C+409E+128)>>8, G=(298C-100D-208E+128)>>8,
    //         B=(298C+516D+128)>>8, C=Y-16, D=U-128, E=V-128.
    // Black (16,128,128) → (0,0,0); white (235,128,128) → (255,255,255).

    /// Build a tight NV12 frame filled with one Y and one UV pair.
    fn solid_nv12(w: u32, h: u32, y: u8, u: u8, v: u8) -> (Vec<u8>, Vec<u8>) {
        let y_plane = vec![y; (w * h) as usize];
        let mut uv_plane = Vec::with_capacity((w * h / 2) as usize);
        for _ in 0..(w / 2 * h / 2) {
            uv_plane.push(u);
            uv_plane.push(v);
        }
        (y_plane, uv_plane)
    }

    /// Build a tight P010 frame; inputs are full 10-bit words (Y 64..=940).
    fn solid_p010(w: u32, h: u32, y10: u16, u10: u16, v10: u16) -> (Vec<u8>, Vec<u8>) {
        let mut y_plane = Vec::with_capacity((w * h * 2) as usize);
        for _ in 0..w * h {
            y_plane.extend_from_slice(&y10.to_le_bytes());
        }
        let mut uv_plane = Vec::with_capacity((w * h) as usize);
        for _ in 0..(w / 2 * h / 2) {
            uv_plane.extend_from_slice(&u10.to_le_bytes());
            uv_plane.extend_from_slice(&v10.to_le_bytes());
        }
        (y_plane, uv_plane)
    }

    #[test]
    fn pack_xrgb_top_byte_is_always_zero() {
        // Opaque white, transparent black, half-alpha grey: the X byte is
        // zero in every case — Tier 3 carries no alpha, backends ignore X.
        assert_eq!(pack_xrgb(255, 255, 255), 0x00FF_FFFF);
        assert_eq!(pack_xrgb(0, 0, 0), 0x0000_0000);
        assert_eq!(pack_xrgb(0x80, 0x80, 0x80), 0x0080_8080);
        assert_eq!(pack_xrgb(0x12, 0x34, 0x56) >> 24, 0);
    }

    #[test]
    fn nv12_black_and_white_are_byte_exact() {
        let (y, uv) = solid_nv12(4, 2, 16, 128, 128);
        let out = convert_nv12_to_xrgb(&y, 4, &uv, 4, 4, 2).expect("black converts");
        assert_eq!(out.len(), 8);
        assert!(out.iter().all(|&p| p == 0x0000_0000));

        let (y, uv) = solid_nv12(4, 2, 235, 128, 128);
        let out = convert_nv12_to_xrgb(&y, 4, &uv, 4, 4, 2).expect("white converts");
        assert!(out.iter().all(|&p| p == 0x00FF_FFFF));
    }

    #[test]
    fn nv12_red_and_blue_primaries_are_byte_exact() {
        // Red: C=65,D=-38,E=112 → R=(19370+45808+128)>>8=255,
        // G=(19370+3800-23296+128)>>8=0, B clips to 0.
        let (y, uv) = solid_nv12(4, 2, 81, 90, 240);
        let out = convert_nv12_to_xrgb(&y, 4, &uv, 4, 4, 2).expect("red converts");
        assert!(out.iter().all(|&p| p == 0x00FF_0000), "{out:08X?}");

        // Blue: C=25,D=112,E=-18 → R=0, G=0, B=(7450+57792+128)>>8=255.
        let (y, uv) = solid_nv12(4, 2, 41, 240, 110);
        let out = convert_nv12_to_xrgb(&y, 4, &uv, 4, 4, 2).expect("blue converts");
        assert!(out.iter().all(|&p| p == 0x0000_00FF), "{out:08X?}");
    }

    #[test]
    fn nv12_green_primary_within_tolerance() {
        // Green: C=129,D=-74,E=-94 → R=0, G=255, B=1 (integer rounding).
        // Chroma-ramp-style tolerance band per the proposal: ±2 per channel.
        let (y, uv) = solid_nv12(4, 2, 145, 54, 34);
        let out = convert_nv12_to_xrgb(&y, 4, &uv, 4, 4, 2).expect("green converts");
        for &p in &out {
            let (r, g, b) = ((p >> 16) & 0xFF, (p >> 8) & 0xFF, p & 0xFF);
            assert!((r as i32 - 0).abs() <= 2, "R={r} in {p:08X}");
            assert!((g as i32 - 255).abs() <= 2, "G={g} in {p:08X}");
            assert!((b as i32 - 0).abs() <= 2, "B={b} in {p:08X}");
            assert_eq!(p >> 24, 0, "top byte zero in {p:08X}");
        }
    }

    #[test]
    fn p010_black_and_white_are_byte_exact() {
        // Nominal points: 64>>2=16 black, 940>>2=235 white, 512>>2=128 neutral.
        let (y, uv) = solid_p010(4, 2, 64, 512, 512);
        let out = convert_p010_to_xrgb(&y, 8, &uv, 8, 4, 2).expect("P010 black converts");
        assert!(out.iter().all(|&p| p == 0x0000_0000), "{out:08X?}");

        let (y, uv) = solid_p010(4, 2, 940, 512, 512);
        let out = convert_p010_to_xrgb(&y, 8, &uv, 8, 4, 2).expect("P010 white converts");
        assert!(out.iter().all(|&p| p == 0x00FF_FFFF), "{out:08X?}");
    }

    #[test]
    fn p010_red_primary_is_byte_exact() {
        // Same primary as NV12, scaled ×4: 81→324, 90→360, 240→960.
        let (y, uv) = solid_p010(4, 2, 324, 360, 960);
        let out = convert_p010_to_xrgb(&y, 8, &uv, 8, 4, 2).expect("P010 red converts");
        assert!(out.iter().all(|&p| p == 0x00FF_0000), "{out:08X?}");
    }

    #[test]
    fn padded_strides_are_ignored() {
        // Stride-independence: garbage padding must not leak into output.
        let w = 4u32;
        let h = 2u32;
        let (tight_y, tight_uv) = solid_nv12(w, h, 235, 128, 128);
        let expected = convert_nv12_to_xrgb(&tight_y, 4, &tight_uv, 4, w, h).expect("tight");

        let y_stride = 8usize;
        let uv_stride = 8usize;
        let mut y_plane = vec![0xABu8; y_stride * h as usize];
        let mut uv_plane = vec![0xCDu8; uv_stride * (h / 2) as usize];
        for row in 0..h as usize {
            y_plane[row * y_stride..row * y_stride + w as usize].fill(235);
            if row < (h / 2) as usize {
                for pair in 0..(w / 2) as usize {
                    uv_plane[row * uv_stride + pair * 2] = 128;
                    uv_plane[row * uv_stride + pair * 2 + 1] = 128;
                }
            }
        }
        let padded =
            convert_nv12_to_xrgb(&y_plane, y_stride, &uv_plane, uv_stride, w, h).expect("padded");
        assert_eq!(padded, expected);

        // Same for P010 with byte strides wider than width*2.
        let (tight_y, tight_uv) = solid_p010(w, h, 940, 512, 512);
        let expected = convert_p010_to_xrgb(&tight_y, 8, &tight_uv, 8, w, h).expect("tight P010");
        let y_stride = 16usize;
        let uv_stride = 16usize;
        let mut y_plane = vec![0xABu8; y_stride * h as usize];
        let mut uv_plane = vec![0xCDu8; uv_stride * (h / 2) as usize];
        for row in 0..h as usize {
            for x in 0..w as usize {
                y_plane[row * y_stride + x * 2..row * y_stride + x * 2 + 2]
                    .copy_from_slice(&940u16.to_le_bytes());
            }
            if row < (h / 2) as usize {
                for pair in 0..(w / 2) as usize {
                    uv_plane[row * uv_stride + pair * 4..row * uv_stride + pair * 4 + 2]
                        .copy_from_slice(&512u16.to_le_bytes());
                    uv_plane[row * uv_stride + pair * 4 + 2..row * uv_stride + pair * 4 + 4]
                        .copy_from_slice(&512u16.to_le_bytes());
                }
            }
        }
        let padded =
            convert_p010_to_xrgb(&y_plane, y_stride, &uv_plane, uv_stride, w, h).expect("padded");
        assert_eq!(padded, expected);
    }

    #[test]
    fn odd_and_zero_dimensions_are_rejected() {
        let (y, uv) = solid_nv12(4, 2, 16, 128, 128);
        assert!(convert_nv12_to_xrgb(&y, 4, &uv, 4, 3, 2).is_err());
        assert!(convert_nv12_to_xrgb(&y, 4, &uv, 4, 4, 3).is_err());
        assert!(convert_nv12_to_xrgb(&y, 4, &uv, 4, 0, 2).is_err());
        assert!(convert_nv12_to_xrgb(&y, 4, &uv, 4, 4, 0).is_err());

        let (y10, uv10) = solid_p010(4, 2, 64, 512, 512);
        assert!(convert_p010_to_xrgb(&y10, 8, &uv10, 8, 3, 2).is_err());
        assert!(convert_p010_to_xrgb(&y10, 8, &uv10, 8, 4, 3).is_err());
    }

    #[test]
    fn short_planes_and_narrow_strides_are_rejected() {
        let (y, uv) = solid_nv12(4, 2, 16, 128, 128);
        // Narrow strides.
        assert!(convert_nv12_to_xrgb(&y, 3, &uv, 4, 4, 2).is_err());
        assert!(convert_nv12_to_xrgb(&y, 4, &uv, 3, 4, 2).is_err());
        // Truncated buffers with otherwise-valid strides.
        assert!(convert_nv12_to_xrgb(&y[..7], 4, &uv, 4, 4, 2).is_err());
        assert!(convert_nv12_to_xrgb(&y, 4, &uv[..3], 4, 4, 2).is_err());
        // Oversized buffers (padding must live in the stride, not the tail).
        let mut long_y = y.clone();
        long_y.push(0);
        assert!(convert_nv12_to_xrgb(&long_y, 4, &uv, 4, 4, 2).is_err());

        let (y10, uv10) = solid_p010(4, 2, 64, 512, 512);
        assert!(convert_p010_to_xrgb(&y10, 6, &uv10, 8, 4, 2).is_err());
        assert!(convert_p010_to_xrgb(&y10[..14], 8, &uv10, 8, 4, 2).is_err());
    }

    #[test]
    fn full_frame_damage_covers_the_surface() {
        let rect = full_frame_damage(1280, 720).expect("valid surface");
        assert_eq!(
            rect,
            DamageRect {
                x: 0,
                y: 0,
                width: 1280,
                height: 720
            }
        );
        assert!(rect.fits_inside(1280, 720));
        assert!(!rect.fits_inside(1279, 720));
        assert!(!rect.fits_inside(1280, 719));
        assert!(full_frame_damage(0, 720).is_err());
        assert!(full_frame_damage(1280, 0).is_err());
    }

    #[test]
    fn damage_fits_rejects_overflow() {
        // Right/bottom edges past the surface fail; u32::MAX arithmetic
        // fails closed instead of wrapping.
        let over = DamageRect {
            x: 100,
            y: 100,
            width: 1200,
            height: 700,
        };
        assert!(!over.fits_inside(1280, 720));
        let edge = DamageRect {
            x: u32::MAX,
            y: 0,
            width: 1,
            height: 1,
        };
        assert!(!edge.fits_inside(u32::MAX, u32::MAX));
        let exact = DamageRect {
            x: 0,
            y: 0,
            width: u32::MAX,
            height: u32::MAX,
        };
        assert!(exact.fits_inside(u32::MAX, u32::MAX));
    }
}
