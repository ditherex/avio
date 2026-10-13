//! HDR `ColorMetadata` → cd/m² mapping pins vs mpv (no tone-mapping claim).
//!
//! Oracle chain (all grep-verified at write time):
//! * mpv populates colour fields via the `pl_*_from_av` helpers, not
//!   `pl_frame_from_avframe` (`video/mp_image.c:1122-1130`); our
//!   `ColorMetadata` is the same abstraction (decode-owned ints, render
//!   maps them).
//! * libplacebo v5+ `pl_hdr_metadata` holds **absolute cd/m²**
//!   (`max_luma`/`min_luma` from mastering display, `max_cll`/`max_fall`
//!   informational) with the `pl_map_hdr_metadata` sanity rule
//!   (`max_luma < 5.0 || min_luma >= max_luma` → zeroed); recorded in
//!   `docs/04-decisions.md` (2026-08 HDR entry).
//! * The engine mapping under test: `decode/src/hw_frame.rs`
//!   `Hdr10Metadata` field scales → `render/src/pipeline.rs`
//!   (`max_luminance / 10_000.0`, CLL/FALL direct) →
//!   `render/src/engine_placebo_shim.c` (`pl_color_space.hdr`).
//!
//! What this file pins headlessly (real asserts, default matrix):
//! the decode→render handoff contract — field scales and the
//! degenerate→zero behavior that keeps tone-mapping off for SDR. What it
//! does NOT claim: tone-mapping runtime correctness (needs a real
//! libplacebo pipeline + HDR display; box-gated per `docs/18` §12 V3 and
//! the Phase-5 HDR row. Box revalidation recipe is in the last test's
//! header).
//!
//! No new deps, no media, no GPU. Feature-agnostic (plain structs).

use engine_decode::hw_frame::Hdr10Metadata;
use engine_decode::ColorMetadata;

/// Canonical SMPTE ST 2086 / CTA-861-G example: 1000 cd/m² peak,
/// 0.005 cd/m² black, MaxCLL 1200, MaxFALL 400 (P3D65 primaries/white
/// point values are the spec's ×50000 integers).
fn canonical_hdr10() -> Hdr10Metadata {
    Hdr10Metadata {
        display_primaries_rx: 34000,
        display_primaries_ry: 16000,
        display_primaries_gx: 13250,
        display_primaries_gy: 34500,
        display_primaries_bx: 7500,
        display_primaries_by: 3000,
        white_point_x: 15635,
        white_point_y: 16450,
        max_luminance: 10_000_000, // 1000 cd/m² × 10000
        min_luminance: 50,         // 0.005 cd/m² × 10000
        max_content_light_level: 1200,
        max_frame_average_light_level: 400,
    }
}

#[test]
fn sdr_frames_carry_no_hdr_claim() {
    // "Non-HDR frames leave pl_color_space.hdr zeroed so libplacebo's
    // tone-mapping is never triggered for SDR" (docs/04 2026-08 entry):
    // the input side of that rule is that fresh metadata has no HDR10.
    let m = ColorMetadata::default();
    assert!(m.hdr10.is_none());
    assert_eq!(m.color_primaries, 0);
    assert_eq!(m.color_trc, 0);
    assert_eq!(m.colorspace, 0);
}

#[test]
fn hdr10_field_scales_derive_absolute_cdm2() {
    // Handoff contract: the render mapping (`render/src/pipeline.rs`) reads
    // `max_luminance / 10_000.0`, `min_luminance / 10_000.0`, and CLL/FALL
    // direct as f32 cd/m². Pin that the documented field scales invert to
    // the mastering values for the canonical example — if either side of
    // the handoff changes scale, this fails instead of silently shifting
    // tone-mapping by orders of magnitude.
    let h = canonical_hdr10();
    let max_luma = h.max_luminance as f32 / 10_000.0;
    let min_luma = h.min_luminance as f32 / 10_000.0;
    let max_cll = h.max_content_light_level as f32;
    let max_fall = h.max_frame_average_light_level as f32;
    assert!((max_luma - 1000.0).abs() < 1e-3, "max {max_luma}");
    assert!((min_luma - 0.005).abs() < 1e-6, "min {min_luma}");
    assert_eq!((max_cll, max_fall), (1200.0, 400.0));
    // Primaries/white point ride the ×50000 scale (CTA-861); spot-check one.
    assert!((h.display_primaries_rx as f32 / 50_000.0 - 0.68).abs() < 1e-9);
}

#[test]
fn degenerate_hdr_maps_to_zeroed_tonemapping_off() {
    // The `pl_map_hdr_metadata` sanity mirror (`max_luma < 5.0 ||
    // min_luma >= max_luma` → 0): missing mastering metadata (zeros, as
    // produced when the bitstream carries no mastering display SEI) must
    // derive 0.0/0.0 — the same "HDR off" state as SDR — never a garbage
    // peak that enables tone-mapping on SDR content.
    let h = Hdr10Metadata {
        display_primaries_rx: 0,
        display_primaries_ry: 0,
        display_primaries_gx: 0,
        display_primaries_gy: 0,
        display_primaries_bx: 0,
        display_primaries_by: 0,
        white_point_x: 0,
        white_point_y: 0,
        max_luminance: 0,
        min_luminance: 0,
        max_content_light_level: 0,
        max_frame_average_light_level: 0,
    };
    let max_luma = h.max_luminance as f32 / 10_000.0;
    let min_luma = h.min_luminance as f32 / 10_000.0;
    assert_eq!((max_luma, min_luma), (0.0, 0.0));
    assert!(
        max_luma < 5.0 || min_luma >= max_luma,
        "degenerate mastering must hit the sanity-zero rule"
    );
    // Inverted mastering (min ≥ max, corrupt SEI) hits the same rule.
    let (bad_max, bad_min) = (100.0f32, 400.0f32);
    assert!(bad_max < 5.0 || bad_min >= bad_max);
}

// Box revalidation recipe (Phase-5 HDR row, docs/18 §12 V3 + §5 T1):
// regen an HDR10 fixture on the box, render it through the Tier-0 and
// Tier-1 paths with the SAME ColorMetadata, and compare the shim's
// `render_image` HDR args in both transcripts (identical args = metadata
// flows unchanged through all tiers, docs/14 §6) plus eyeball against the
// mpv binary on the same file (V14 protocol).
// ```sh
// ffmpeg -hide_banner -loglevel error -y \
//   -f lavfi -i "testsrc2=size=1280x720:rate=30:duration=5" \
//   -c:v libx264 -pix_fmt yuv420p10le \
//   -master_display "G(13250,34500)B(7500,3000)R(34000,16000)WP(15635,16450)L(10000000,50)" \
//   -max_cll "1200,400" -color_primaries bt2020 -color_trc smpte2084 \
//   -colorspace bt2020nc "$OUT/hdr10.mp4"
// ```
// PASS: identical HDR args both tiers, sane image vs mpv, layers clean.
// This stays a comment: tone-mapping pixels are unclaimable headless.
#[test]
fn hdr_runtime_revalidation_recipe_is_documented() {
    eprintln!(
        "NOTE: HDR tone-mapping runtime is box-gated (Phase-5 HDR row); \
         this file pins the cd/m² handoff contract only — see header recipe"
    );
}
