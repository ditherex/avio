//! FFmpeg attribute extraction: `AVFrame` → engine geometry/color types.
//!
//! Split from `hw_frame.rs` (FFmpeg-only); carriers and converters stay there.
//! Re-exported by the parent so `decoder.rs` paths are unchanged.

use super::*;

/// Extract [`SampleAspectRatio`] from a decoded `AVFrame`.
///
/// Verbatim-plus-canonicalise form of mpv `mp_image.c:1102-1103`
/// (`p_w/p_h = sample_aspect_ratio.num/den`): the pair is read from the
/// frame (the per-frame value — a mid-stream SAR change applies to that
/// frame onward, same as mpv), then canonicalised by
/// [`SampleAspectRatio::from_raw`] (mpv would flag negatives invalid;
/// collapsing them to unspecified keeps the fail-safe in one place).
#[cfg(feature = "ffmpeg")]
pub(crate) fn sar_from_av_frame(frame: &ffmpeg_sys_next::AVFrame) -> SampleAspectRatio {
    SampleAspectRatio::from_raw(
        frame.sample_aspect_ratio.num,
        frame.sample_aspect_ratio.den,
    )
}

// ── Color extraction helper (FFmpeg-only) ─────────────────────────────────────

// ── Missing ffmpeg-sys-next bindings ─────────────────────────────────────────
//
// `ffmpeg-sys-next` does not currently generate Rust structs for
// `AVMasteringDisplayMetadata` or `AVContentLightMetadata` even though it does
// bind the `AV_FRAME_DATA_*` enum variants that reference them.  We define
// them here from the FFmpeg 5-7 headers, which have a stable layout:
//
//   libavutil/mastering_display_metadata.h (all fields unchanged since FFmpeg 4)
//
// Verified against FFmpeg 7.0 source.

/// `AVMasteringDisplayMetadata` — SMPTE ST 2086 mastering display metadata.
///
/// Layout matches the C struct exactly (all fields are AVRational = 8 bytes).
#[cfg(feature = "ffmpeg")]
#[repr(C)]
struct AvMasteringDisplayMetadata {
    /// CIE 1931 xy chromaticity coordinates — `[primary][xy]` order (R, G, B).
    display_primaries: [[ffmpeg_sys_next::AVRational; 2]; 3],
    /// CIE 1931 xy chromaticity of the white point.
    white_point: [ffmpeg_sys_next::AVRational; 2],
    /// Min display luminance (cd/m²).
    min_luminance: ffmpeg_sys_next::AVRational,
    /// Max display luminance (cd/m²).
    max_luminance: ffmpeg_sys_next::AVRational,
    /// Non-zero if `display_primaries` and `white_point` are valid.
    has_primaries: i32,
    /// Non-zero if `min_luminance` / `max_luminance` are valid.
    has_luminance: i32,
}

/// `AVContentLightMetadata` — CTA-861-G content light level.
#[cfg(feature = "ffmpeg")]
#[repr(C)]
struct AvContentLightMetadata {
    /// Max content light level (cd/m²).
    #[allow(non_snake_case)]
    MaxCLL: u32,
    /// Max frame-average light level (cd/m²).
    #[allow(non_snake_case)]
    MaxFALL: u32,
}

// ── Color extraction helper (FFmpeg-only) ─────────────────────────────────────

/// Extract [`ColorMetadata`] from an `AVFrame`.
///
/// This is a free function rather than a method so it stays close to the
/// unsafe FFmpeg call site.
#[cfg(feature = "ffmpeg")]
pub(crate) fn color_metadata_from_av_frame(frame: &ffmpeg_sys_next::AVFrame) -> ColorMetadata {
    use ffmpeg_sys_next::*;

    // HDR10 static metadata is in a side-data entry.
    let hdr10 = unsafe {
        let sd = av_frame_get_side_data(
            frame as *const AVFrame,
            AVFrameSideDataType::AV_FRAME_DATA_MASTERING_DISPLAY_METADATA,
        );
        if sd.is_null() {
            None
        } else {
            let md = &*((*sd).data as *const AvMasteringDisplayMetadata);
            // Luminance values are stored as AVRational (num/den) scaled to
            // cd/m². Max luminance: den=10000, min luminance: den=10000.
            let max_lum = if md.has_luminance != 0 {
                (md.max_luminance.num as u64 * 10000 / md.max_luminance.den.max(1) as u64) as u32
            } else {
                0
            };
            let min_lum = if md.has_luminance != 0 {
                (md.min_luminance.num as u64 * 10000 / md.min_luminance.den.max(1) as u64) as u32
            } else {
                0
            };

            // Content light level
            let (max_cll, max_fall) = {
                let sd2 = av_frame_get_side_data(
                    frame as *const AVFrame,
                    AVFrameSideDataType::AV_FRAME_DATA_CONTENT_LIGHT_LEVEL,
                );
                if sd2.is_null() {
                    (0u16, 0u16)
                } else {
                    let cl = &*((*sd2).data as *const AvContentLightMetadata);
                    (cl.MaxCLL as u16, cl.MaxFALL as u16)
                }
            };

            if md.has_primaries != 0 {
                let p = &md.display_primaries;
                Some(Hdr10Metadata {
                    display_primaries_rx: rational_to_u16_50k(p[0][0]),
                    display_primaries_ry: rational_to_u16_50k(p[0][1]),
                    display_primaries_gx: rational_to_u16_50k(p[1][0]),
                    display_primaries_gy: rational_to_u16_50k(p[1][1]),
                    display_primaries_bx: rational_to_u16_50k(p[2][0]),
                    display_primaries_by: rational_to_u16_50k(p[2][1]),
                    white_point_x: rational_to_u16_50k(md.white_point[0]),
                    white_point_y: rational_to_u16_50k(md.white_point[1]),
                    max_luminance: max_lum,
                    min_luminance: min_lum,
                    max_content_light_level: max_cll,
                    max_frame_average_light_level: max_fall,
                })
            } else {
                None
            }
        }
    };

    ColorMetadata {
        color_primaries: frame.color_primaries as i32,
        color_trc: frame.color_trc as i32,
        colorspace: frame.colorspace as i32,
        color_range: frame.color_range as i32,
        chroma_location: frame.chroma_location as i32,
        hdr10,
    }
}

/// Extract [`CropRect`] from an `AVFrame`.
///
/// Reads the `crop_*` inset fields verbatim (saturating `usize` to `u32`).
/// FFmpeg leaves these populated unless the decoder applied cropping itself
/// (`AVCodecContext.apply_cropping`, which this engine never sets — same
/// posture as mpv's metadata propagation in `mp_image.c:1112-1115`).
#[cfg(feature = "ffmpeg")]
pub(crate) fn crop_from_av_frame(frame: &ffmpeg_sys_next::AVFrame) -> CropRect {
    CropRect {
        left: u32::try_from(frame.crop_left).unwrap_or(u32::MAX),
        top: u32::try_from(frame.crop_top).unwrap_or(u32::MAX),
        right: u32::try_from(frame.crop_right).unwrap_or(u32::MAX),
        bottom: u32::try_from(frame.crop_bottom).unwrap_or(u32::MAX),
    }
}

/// Extract [`FrameOrientation`] from an `AVFrame`.
///
/// Reads `AV_FRAME_DATA_DISPLAYMATRIX` side data when present, mirroring mpv
/// `mp_image.c:1157-1168`: a negative 2x2 determinant sets the vertical
/// flip, and the rotation angle negates into clockwise degrees in `0..360`.
/// Missing side data or a NaN angle yields the default (present as decoded).
#[cfg(feature = "ffmpeg")]
pub(crate) fn orientation_from_av_frame(frame: &ffmpeg_sys_next::AVFrame) -> FrameOrientation {
    use ffmpeg_sys_next::*;
    let out = FrameOrientation::default();
    // SAFETY: `av_frame_get_side_data` only reads the frame's side-data
    // list; the matrix pointer stays inside the returned entry while the
    // frame outlives this call.
    unsafe {
        let sd = av_frame_get_side_data(
            frame as *const AVFrame,
            AVFrameSideDataType::AV_FRAME_DATA_DISPLAYMATRIX,
        );
        if sd.is_null() {
            return out;
        }
        let m = (*sd).data as *const i32;
        if m.is_null() {
            return out;
        }
        let flip_vertical = (*m.offset(0) as i64) * (*m.offset(4) as i64)
            - (*m.offset(1) as i64) * (*m.offset(3) as i64)
            < 0;
        let angle = av_display_rotation_get(m);
        if angle.is_nan() {
            return out;
        }
        let rotation_degrees = (((-(angle as i32)) % 360) + 360) % 360;
        FrameOrientation {
            rotation_degrees,
            flip_vertical,
        }
    }
}

/// Convert an `AVRational` to a u16 scaled by 50000 (SMPTE ST 2086 convention).
#[cfg(feature = "ffmpeg")]
#[inline]
fn rational_to_u16_50k(r: ffmpeg_sys_next::AVRational) -> u16 {
    if r.den == 0 {
        return 0;
    }
    let scaled = (r.num as i64 * 50_000) / r.den as i64;
    scaled.clamp(0, u16::MAX as i64) as u16
}

/// FFmpeg-gated: crop + orientation extraction from synthetic `AVFrame`s.
#[cfg(all(test, feature = "ffmpeg"))]
mod geometry_extract_tests {
    use super::*;

    /// Fresh writable `AVFrame` with the given dimensions. No pixel data is
    /// touched: geometry extraction reads only metadata fields.
    unsafe fn bare_av_frame(w: i32, h: i32) -> *mut ffmpeg_sys_next::AVFrame {
        use ffmpeg_sys_next::*;
        // SAFETY: fresh `av_frame_alloc` output owned by the caller.
        unsafe {
            let f = av_frame_alloc();
            assert!(!f.is_null(), "av_frame_alloc failed (OOM)");
            (*f).width = w;
            (*f).height = h;
            f
        }
    }

    #[test]
    fn crop_insets_read_verbatim() {
        // SAFETY: `f` is freed at the end of this test.
        unsafe {
            let f = bare_av_frame(1920, 1088);
            (*f).crop_left = 0;
            (*f).crop_top = 0;
            (*f).crop_right = 0;
            (*f).crop_bottom = 8;
            let c = crop_from_av_frame(&*f);
            assert_eq!(
                c,
                CropRect {
                    left: 0,
                    top: 0,
                    right: 0,
                    bottom: 8
                }
            );
            assert_eq!(c.rect(1920, 1088), Some((0, 0, 1920, 1080)));
            ffmpeg_sys_next::av_frame_free(&mut (f as *mut _));
        }
    }

    #[test]
    fn missing_crop_is_zero() {
        // SAFETY: `f` is freed at the end of this test.
        unsafe {
            let f = bare_av_frame(64, 48);
            let c = crop_from_av_frame(&*f);
            assert_eq!(c, CropRect::default());
            assert_eq!(c.rect(64, 48), Some((0, 0, 64, 48)));
            ffmpeg_sys_next::av_frame_free(&mut (f as *mut _));
        }
    }

    #[test]
    fn missing_displaymatrix_is_identity() {
        // SAFETY: `f` is freed at the end of this test.
        unsafe {
            let f = bare_av_frame(64, 48);
            let o = orientation_from_av_frame(&*f);
            assert_eq!(o, FrameOrientation::default());
            ffmpeg_sys_next::av_frame_free(&mut (f as *mut _));
        }
    }

    #[test]
    fn displaymatrix_rotation_maps_like_mpv() {
        use ffmpeg_sys_next::*;
        // SAFETY: `f` owns its side data; both free together below.
        unsafe {
            let f = bare_av_frame(64, 48);
            let sd = av_frame_new_side_data(
                f,
                AVFrameSideDataType::AV_FRAME_DATA_DISPLAYMATRIX,
                9 * std::mem::size_of::<i32>() as usize,
            );
            assert!(!sd.is_null(), "av_frame_new_side_data failed (OOM)");
            let m = (*sd).data as *mut i32;
            // FFmpeg's getter returns the negation of the set angle, and
            // mpv `mp_image.c:1157-1168` negates again into clockwise
            // degrees: set(+90) reads back as -90 and reports 90.
            av_display_rotation_set(m, 90.0);
            let o = orientation_from_av_frame(&*f);
            assert_eq!(o.rotation_degrees, 90);
            assert!(!o.flip_vertical);
            // The negation direction pins the mpv mapping: set(-90)
            // reports 270, not -90.
            av_display_rotation_set(m, -90.0);
            let o = orientation_from_av_frame(&*f);
            assert_eq!(o.rotation_degrees, 270);
            assert!(!o.flip_vertical);
            av_frame_free(&mut (f as *mut _));
        }
    }

    #[test]
    fn displaymatrix_identity_maps_to_zero() {
        use ffmpeg_sys_next::*;
        // SAFETY: same ownership as above.
        unsafe {
            let f = bare_av_frame(64, 48);
            let sd = av_frame_new_side_data(
                f,
                AVFrameSideDataType::AV_FRAME_DATA_DISPLAYMATRIX,
                9 * std::mem::size_of::<i32>() as usize,
            );
            assert!(!sd.is_null(), "av_frame_new_side_data failed (OOM)");
            let m = (*sd).data as *mut i32;
            av_display_rotation_set(m, 0.0);
            let o = orientation_from_av_frame(&*f);
            assert_eq!(o.rotation_degrees, 0);
            assert!(!o.flip_vertical);
            av_frame_free(&mut (f as *mut _));
        }
    }

    #[test]
    fn sar_reads_avframe_pair_reduced() {
        use ffmpeg_sys_next::*;
        // SAFETY: `f` is freed at the end of this test.
        unsafe {
            let f = bare_av_frame(160, 120);
            // WebM/VP9 anamorphic shape (ffprobe: 160x120 storage at
            // 213:160 SAR): stored reduced, verbatim like mpv
            // `mp_image.c:1102-1103`.
            (*f).sample_aspect_ratio = AVRational { num: 213, den: 160 };
            assert_eq!(
                sar_from_av_frame(&*f),
                SampleAspectRatio { num: 213, den: 160 }
            );
            // Unset (zeroed) reads unspecified → container dims fail-safe.
            (*f).sample_aspect_ratio = AVRational { num: 0, den: 0 };
            let sar = sar_from_av_frame(&*f);
            assert!(sar.is_unspecified());
            assert_eq!(sar.display_size(160, 120), (160, 120));
            av_frame_free(&mut (f as *mut _));
        }
    }
}
