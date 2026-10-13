//! Subtitle headless-half (docs/10 §7, docs/18 §13 lavapipe row).
//!
//! What the VM can prove without system libass, a GPU, or a display:
//! an ASS text event renders a **non-empty** overlay at an active PTS and
//! **nothing** at an idle PTS, and overlay compositing over RGBA is
//! byte-exact on synthetic inputs. This runs in the default matrix
//! (`cargo test -p engine-render`) with real asserts — no SKIP on headless.
//!
//! What stays box-gated: raster through real libass
//! (`render/src/ass.rs` `gated_tests`: `raster_smoke_shows_and_clears`,
//! `seek_persistence_rerenders`, `select_track_replaces_and_rejects`).
//! Box command:
//! ```sh
//! cargo test -p engine-render --features libass -- --ignored
//! ```
//! That target needs system libass dev files + fonts at link time; without
//! them the link fails honestly (environmental, same precedent as
//! `docs/18` §10 R8 without ALSA headers — never a code bug). The gate
//! below records the contract so a missing link is a SKIP with a reason,
//! never a silent pass.

use engine_render::subtitle::{
    blend_bgra_over_rgba, NullSubtitleRenderer, SubtitleBbox, SubtitleEvent, SubtitleEventKind,
    SubtitleOverlay, SubtitleRenderer,
};

fn text_event(start: i64, end: i64, text: &str) -> SubtitleEvent {
    SubtitleEvent {
        start_pts_us: start,
        end_pts_us: end,
        kind: SubtitleEventKind::AssText(text.into()),
    }
}

#[test]
fn ass_bitmap_non_empty_at_active_pts_empty_at_idle() {
    let mut r = NullSubtitleRenderer::new();
    r.set_frame_size(320, 240);
    r.push_event(text_event(1_000_000, 2_000_000, "hello"));
    // Active PTS: overlay present, bytes non-empty and bounded by the frame.
    let ov = r.render_at_pts(1_500_000).expect("active event must show");
    assert!(!ov.bgra.iter().all(|&b| b == 0), "raster is non-empty");
    assert_eq!(ov.pts_us, 1_500_000);
    assert_eq!(ov.duration_us, 500_000);
    assert!(ov.bbox.w as usize * ov.bbox.h as usize * 4 == ov.bgra.len());
    assert!(
        ov.bbox.x + ov.bbox.w <= 320 && ov.bbox.y + ov.bbox.h <= 240,
        "overlay bounded by the frame: {:?}",
        ov.bbox
    );
    assert!(r.changed(), "empty→shown is a change");
    // Same event again: identical bitmap, no change (mpv `changed` gate,
    // `sub/sd_ass.c:781` — the compositor skips the upload).
    r.render_at_pts(1_600_000);
    assert!(!r.changed(), "same event stays quiet");
    // Idle PTS: nothing to show (end-exclusive, docs/10 §7 emptiness half).
    // The first empty render after shown reports the transition; steady
    // emptiness stays quiet (same `changed` gate as mpv).
    assert_eq!(r.render_at_pts(500_000), None, "before start: empty");
    assert!(r.changed(), "shown→empty is a change");
    assert_eq!(r.render_at_pts(2_000_000), None, "end is exclusive");
    assert_eq!(r.render_at_pts(9_000_000), None, "long after: empty");
    assert!(!r.changed(), "steady emptiness stays unchanged");
}

#[test]
fn overlay_composite_byte_math_is_exact() {
    // 4x4 opaque-red frame (RGBA).
    let (w, h) = (4u32, 4u32);
    let mut frame = vec![0u8; (w * h * 4) as usize];
    for px in frame.chunks_exact_mut(4) {
        px[0] = 200;
        px[3] = 255;
    }
    // 2x2 overlay at (1,1): opaque green pixel, transparent pixel,
    // half-alpha blue pixel, opaque white pixel (premultiplied BGRA).
    let overlay = SubtitleOverlay {
        bgra: vec![
            0, 255, 0, 255, // opaque green  (B=0,G=255,R=0)
            0, 0, 0, 0, // transparent
            128, 0, 0, 128, // half blue, premultiplied (B=128 @ a=128)
            255, 255, 255, 255, // opaque white
        ],
        bbox: SubtitleBbox {
            x: 1,
            y: 1,
            w: 2,
            h: 2,
        },
        pts_us: 0,
        duration_us: 0,
    };
    blend_bgra_over_rgba(&mut frame, w, h, &overlay);
    let px = |x: usize, y: usize| -> [u8; 4] {
        let o = (y * w as usize + x) * 4;
        [frame[o], frame[o + 1], frame[o + 2], frame[o + 3]]
    };
    // Opaque source replaces (`src*255 + dst*0 + 127) / 255 == src`).
    assert_eq!(px(1, 1), [0, 255, 0, 255]);
    assert_eq!(px(0, 0), [200, 0, 0, 255], "outside bbox untouched");
    assert_eq!(px(2, 1), [200, 0, 0, 255], "transparent keeps dst");
    // Half alpha: R `(0*255 + 200*127 + 127)/255 = 100`,
    // G `(0*255 + 0*127 + 127)/255 = 0`, B `(128*255 + 0 + 127)/255 = 128`,
    // A `(128*255 + 255*127 + 127)/255 = 255`.
    assert_eq!(px(1, 2), [100, 0, 128, 255]);
    assert_eq!(px(2, 2), [255, 255, 255, 255]);
}

// Gate record for the system-libass link (docs/10 §7 hardware half).
//
// Without the `libass` feature there is no link dependency and nothing to
// raster through: SKIP with the reason + the box command. With the feature,
// the real raster asserts live in `render/src/ass.rs` `gated_tests`
// (run `-- --ignored` on a provisioned box); this target only pins that the
// feature build exposes the renderer type.
#[cfg(not(feature = "libass"))]
#[test]
fn libass_raster_skips_without_feature() {
    eprintln!(
        "SKIP: subtitle raster needs system libass (`cargo test -p engine-render --features libass -- --ignored` on a provisioned box); headless-half above is the VM proof"
    );
}
