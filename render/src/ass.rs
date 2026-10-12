//! libass-backed subtitle rasterization (Phase 5 steel).
//!
//! This module owns the engine-side libass integration: the `ass_library` +
//! `ass_renderer` pair, the PTS-tagged event feed converted to ASS dialogue
//! lines (the `lavc_conv` analog, `docs/10-subtitle-design.md` §2), and the
//! `ASS_Image` list composited into the one `SubtitleOverlay` type the
//! compositor consumes. Bitmap subtitle events bypass libass and are blitted
//! directly, since libass has nothing to rasterize (docs/10 §4).
//!
//! # Oracle mapping (mpv as reference)
//!
//! * Ownership: `ass_library` + `ass_renderer` on one struct
//!   (`sub/sd_ass.c:44-46`, `struct sd_ass_priv`).
//! * Sizing: `ass_set_frame_size` on the first frame and every resolution
//!   change (`sub/sd_ass.c:531`, `configure_ass`).
//! * Render call synchronized to the video clock:
//!   `ass_render_frame(renderer, track, ts, &changed)` (`sub/sd_ass.c:781`).
//! * `changed` gate: mpv only re-blits when the flag is set, otherwise the
//!   previous bitmap stays on screen.
//! * Pixel composite: `draw_ass_rgba` (`sub/packer.c:156-184` and
//!   `sub/draw_bmp.c:295-322`) — channel extraction, inverted color alpha,
//!   and fixed-point numerators below are verbatim from those two sites.
//! * Overlay hook shape: `video/out/gpu/video.c:3129` (`pass_draw_osd`).
//!
//! # Feature flag
//!
//! The `ass_library` / `ass_renderer` / `ass_track` handles and the
//! `AssSubtitleRenderer` struct need system libass at link time, so they
//! are gated behind the crate's `libass` feature (default off). Everything
//! else in this module — the `ASS_Image` layout, the event→ASS conversion,
//! and the image-list compositor — is plain Rust with no link dependency and
//! compiles and tests with the feature off.
//!
//! # FFI declaration policy
//!
//! The C declarations below are hand-declared locally as opaque handles plus
//! plain ints, following this repo's established local-decl precedent
//! (`AVD3D11VA*` prefixes in `decode/src/hw_accel.rs`, `NvdecReadbackLayout`
//! in `interop`). No `-sys` crate is patched. Every signature is verbatim
//! from libass master `libass/ass.h` (`LIBASS_VERSION 0x01705000`,
//! `https://github.com/libass/libass/blob/master/libass/ass.h`); the opaque
//! handle typedefs are from `libass/ass_types.h` (`typedef struct
//! ass_library ASS_Library;` et al., same repo). Only the stable subset this
//! renderer calls is declared. `ass_process_chunk` is deliberately absent:
//! the feed uses `ass_process_data` for the static header and each dialogue
//! line (what `ass_read_memory` parses internally), so chunk parsing with its
//! Matroska ReadOrder duplicate semantics would be dead surface.
//!
//! # Hardware gating
//!
//! This VM has no system libass, so a `--features libass` *build* cannot
//! link here (environmental, recorded at verification time). Provable
//! headlessly: `cargo check` with the feature on (no link step), the default
//! matrix (feature off, untouched), and every pure-logic unit below on
//! synthetic inputs. Tests that raster through real libass are marked
//! box-gated and `#[ignore]`d: they need system libass dev files plus PGS
//! fixtures and an on-screen compositor for the seek-persistence check.

use std::ffi::c_int;

use super::subtitle::{SubtitleBbox, SubtitleOverlay};
#[cfg(any(test, feature = "libass"))]
use super::subtitle::{SubtitleBitmap, SubtitleEvent, SubtitleEventKind};
#[cfg(feature = "libass")]
use super::subtitle::{SubtitleRenderer, DEFAULT_MAX_PENDING_EVENTS};
#[cfg(feature = "libass")]
use super::RenderError;

// ── Opaque libass handles ────────────────────────────────────────────────
//
// `ass_types.h`: "Opaque objects internally used by libass. Contents are
// private." Contents are never touched; only pointers cross the boundary.

/// Opaque `ASS_Library` handle (`ass_types.h`: `typedef struct ass_library
/// ASS_Library;`). Created once per renderer, destroyed on drop.
#[repr(C)]
pub struct AssLibrary {
    _opaque: [u8; 0],
}

/// Opaque `ASS_Renderer` handle (`ass_types.h`: `typedef struct ass_renderer
/// ASS_Renderer;`). Single-threaded: used from exactly one thread
/// (mpv `sub/sd_ass.c:44-46`).
#[repr(C)]
pub struct AssRenderer {
    _opaque: [u8; 0],
}

/// Opaque `ASS_Track` handle (`ass_types.h` defines the full struct, but the
/// GENERAL NOTE there warns against direct struct edits, so this renderer
/// treats it as opaque and only feeds it via `ass_process_data`).
#[repr(C)]
pub struct AssTrack {
    _opaque: [u8; 0],
}

// ── ASS_Image ────────────────────────────────────────────────────────────
//
// Field order verbatim from `ass.h` (libass master): `w, h, stride, bitmap,
// color, dst_x, dst_y, next, type`. The trailing C anonymous enum maps to a
// plain `c_int`; its values (`IMAGE_TYPE_CHARACTER` et al.) are unused here.

/// One rasterized libass image: a 1-byte-per-pixel alpha plane plus an RGBA
/// color, placed at (`dst_x`, `dst_y`) in frame space. Images form a
/// null-terminated `next` chain rendered in order.
#[repr(C)]
pub struct AssImage {
    /// Bitmap width in pixels (may be zero: skip the image).
    pub w: c_int,
    /// Bitmap height in pixels (may be zero: skip the image).
    pub h: c_int,
    /// Bitmap stride in bytes. Rows may be padded: row `y` starts at
    /// `bitmap[y * stride]`, and only the first `w` bytes are pixels
    /// (`ass.h`: "the last row may not be padded", guaranteed size
    /// `(stride * (h - 1)) + w`).
    pub stride: c_int,
    /// 1-byte-per-pixel coverage plane (may be null: skip the image).
    pub bitmap: *mut u8,
    /// Bitmap color and alpha, packed `0xRRGGBBAA` with **inverted** alpha
    /// (`0x00` = opaque, `0xFF` = fully transparent) — VSFilter convention,
    /// per mpv `sub/packer.c:158-161` and `sub/draw_bmp.c:300-303`.
    pub color: u32,
    /// Left placement in frame pixels (may be negative: clip).
    pub dst_x: c_int,
    /// Top placement in frame pixels (may be negative: clip).
    pub dst_y: c_int,
    /// Next image in render order, or null.
    pub next: *mut AssImage,
    /// Image kind (`IMAGE_TYPE_CHARACTER/OUTLINE/SHADOW`). Ignored: all
    /// three composite identically.
    pub img_type: c_int,
}

/// `ASS_FONTPROVIDER_AUTODETECT` (`ass.h`): use the first available font
/// provider. Passed as the `dfp` argument to `ass_set_fonts`.
pub const ASS_FONTPROVIDER_AUTODETECT: c_int = 1;

// ── Event → ASS conversion (the lavc_conv analog, pure) ──────────────────
//
// Text subtitle packets arrive as plain strings (SRT-like). libass consumes
// ASS script text, so each event becomes one `Dialogue:` line fed via
// `ass_process_data`, after the static script header below (docs/10 §2).

/// Minimal ASS script header fed once per track build.
///
/// `PlayRes` is fixed at 1280x720 (standard HD authoring resolution):
/// output sizing is governed by `ass_set_frame_size`, not the header
/// (mpv `sub/sd_ass.c:531`). `WrapStyle: 0` keeps VSFilter-compatible line
/// breaking; `YCbCr Matrix: None` opts out of VSFilter color mangling
/// (recommended default per `ass_types.h` docs — the engine composites in
/// RGB, so no mangling must happen).
pub fn ass_script_header() -> &'static str {
    "[Script Info]\n\
     ScriptType: v4.00+\n\
     PlayResX: 1280\n\
     PlayResY: 720\n\
     WrapStyle: 0\n\
     ScaledBorderAndShadow: yes\n\
     YCbCr Matrix: None\n\
     \n\
     [V4+ Styles]\n\
     Format: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, OutlineColour, BackColour, Bold, Italic, Underline, StrikeOut, ScaleX, ScaleY, Spacing, Angle, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, Encoding\n\
     Style: Default,Arial,48,&H00FFFFFF,&H000019FF,&H00000000,&H00000000,0,0,0,0,100,100,0,0,1,2,2,2,10,10,10,1\n\
     \n\
     [Events]\n\
     Format: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\n"
}

/// Format a PTS (µs) as an ASS timestamp `H:MM:SS.cc` (centisecond
/// resolution). Negative inputs clamp to zero (fail-closed: libass never
/// sees a negative stamp).
pub fn format_ass_timestamp(pts_us: i64) -> String {
    let cs = pts_us.max(0) / 10_000;
    let h = cs / 360_000;
    let m = (cs / 6_000) % 60;
    let s = (cs / 100) % 60;
    let cc = cs % 100;
    format!("{h}:{m:02}:{s:02}.{cc:02}")
}

/// Escape plain subtitle text into an ASS dialogue text field: line breaks
/// become the ASS `\N` forced-break override (the essential SRT→ASS
/// conversion). The text is the last `Dialogue:` field, so commas need no
/// escaping.
pub fn escape_ass_text(text: &str) -> String {
    text.replace("\r\n", "\n")
        .replace('\r', "\n")
        .replace('\n', "\\N")
}

/// Build one `Dialogue:` line (trailing newline included, since
/// `ass_process_data` parses full lines) for a text event. An inverted
/// range collapses to zero duration (fail-closed: libass shows nothing
/// rather than a backwards event).
pub fn dialogue_line(start_us: i64, end_us: i64, text: &str) -> String {
    let end_us = end_us.max(start_us);
    format!(
        "Dialogue: 0,{},{},Default,,0,0,0,,{}\n",
        format_ass_timestamp(start_us),
        format_ass_timestamp(end_us),
        escape_ass_text(text)
    )
}

/// Convert a frame PTS (µs) to the milliseconds `ass_render_frame` takes
/// (`ass.h`: `now` is a video timestamp in milliseconds). Truncates toward
/// zero; negative PTS clamps to zero.
pub fn pts_us_to_ass_ms(pts_us: i64) -> i64 {
    (pts_us / 1_000).max(0)
}

/// Clamp a frame dimension to the `c_int` range `ass_set_frame_size` takes.
/// Real frames never approach the bound; hostile callers must not wrap it.
pub fn clamp_frame_dim(v: u32) -> c_int {
    v.min(c_int::MAX as u32) as c_int
}

/// The `changed`-gate predicate, shared shape with `NullSubtitleRenderer`:
/// libass reports position/content drift via `detect_change` (`ass.h`:
/// nonzero when positions or content "may have changed"); a forced re-blit
/// (resize/seek) only counts when something is or was visible, so
/// empty→empty stays quiet even when dirty.
#[cfg(any(test, feature = "libass"))]
pub(crate) fn gate_changed(detect: c_int, dirty: bool, showing: bool, was_showing: bool) -> bool {
    detect != 0 || (dirty && (showing || was_showing))
}

/// Seek-retention predicate: an event survives a seek to `seek_us` exactly
/// when it can still display (`end` is exclusive). Mirrors
/// `NullSubtitleRenderer::seek`.
#[cfg(any(test, feature = "libass"))]
pub(crate) fn survives_seek(end_us: i64, seek_us: i64) -> bool {
    end_us > seek_us
}

/// FNV-1a (64-bit) over one byte string (mirror of `subtitle.rs`: the bitmap
/// fingerprint below needs determinism, not cryptographic strength).
#[cfg(any(test, feature = "libass"))]
fn fnv1a64(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for &b in bytes {
        h ^= b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

/// Fingerprint of a bitmap event's visible content for the `changed` gate.
#[cfg(any(test, feature = "libass"))]
pub(crate) fn bitmap_fingerprint(ev: &SubtitleEvent) -> u64 {
    let mut h = fnv1a64(&ev.start_pts_us.to_le_bytes());
    for b in &ev.end_pts_us.to_le_bytes() {
        h ^= *b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    if let SubtitleEventKind::Bitmap(b) = &ev.kind {
        for chunk in [
            b.x.to_le_bytes().as_slice(),
            b.y.to_le_bytes().as_slice(),
            b.w.to_le_bytes().as_slice(),
            b.h.to_le_bytes().as_slice(),
            b.bgra.as_slice(),
        ] {
            for &byte in chunk {
                h ^= byte as u64;
                h = h.wrapping_mul(0x100000001b3);
            }
        }
    }
    h
}

// ── ASS_Image list → overlay (pure, no libass link) ───────────────────────
//
// Pixel math follows mpv `draw_ass_rgba` (`sub/packer.c:156-184`,
// `sub/draw_bmp.c:304-322`): channel extraction `r/g/b = color >> 24/16/8`,
// inverted color alpha `a = 0xff - (color & 0xff)`, per-pixel source
// numerators `v * chan * a` over `255 * 255`. One deliberate deviation: mpv
// composites onto a straight-RGBA working buffer, while `SubtitleOverlay`
// is premultiplied BGRA (the contract `blend_bgra_over_rgba` consumes), so
// the source term is accumulated premultiplied and the final over uses the
// same rounded form as `blend_bgra_over_rgba` to keep the two consistent.

/// Composite a null-terminated `ASS_Image` list into a `SubtitleOverlay`.
///
/// Returns `None` when there is nothing to show (null head, zero frame, or
/// every image skipped). Fail-closed throughout: null bitmaps, non-positive
/// dimensions, images larger than the frame (libass clips to the frame per
/// `ass.h`, so these cannot be real output), fully off-frame images, and
/// cycles (walk bounded) are skipped; an unrepresentable allocation is
/// `None`, never a panic.
///
/// # Safety
///
/// `head` must be null or point to a valid null-terminated `ASS_Image` chain
/// whose `bitmap` planes live for the call. The call never writes through
/// any pointer and never frees anything (images stay libass-owned).
pub unsafe fn images_to_overlay(
    head: *const AssImage,
    frame_w: u32,
    frame_h: u32,
    pts_us: i64,
    duration_us: i64,
) -> Option<SubtitleOverlay> {
    const DEN: u32 = 255 * 255;
    // ── Walk: collect visible images, skipping fail-closed cases ──────────
    // Stored placement is the raw libass origin (`dx`, `dy`); clipping
    // happens in the union/composite steps so clipped images sample the
    // correct source pixels.
    struct Img {
        dx: i64,
        dy: i64,
        w: i64,
        h: i64,
        stride: i64,
        bitmap: *const u8,
        color: u32,
    }
    let mut imgs: Vec<Img> = Vec::new();
    let mut cur = head;
    // Bounded walk: a well-formed chain is null-terminated, but a corrupt
    // list must not hang the render thread.
    for _ in 0..4096 {
        if cur.is_null() {
            break;
        }
        // SAFETY: `cur` is non-null; the caller guarantees the chain is valid.
        let img = unsafe { &*cur };
        let (w, h, stride) = (img.w as i64, img.h as i64, img.stride as i64);
        let (dx, dy) = (img.dst_x as i64, img.dst_y as i64);
        let next = img.next;
        if !img.bitmap.is_null()
            && w > 0
            && h > 0
            && stride >= w
            && w <= frame_w as i64
            && h <= frame_h as i64
        {
            let x0 = dx.max(0);
            let y0 = dy.max(0);
            let x1 = (dx + w).min(frame_w as i64);
            let y1 = (dy + h).min(frame_h as i64);
            if x1 > x0 && y1 > y0 {
                imgs.push(Img {
                    dx,
                    dy,
                    w,
                    h,
                    stride,
                    bitmap: img.bitmap,
                    color: img.color,
                });
            }
        }
        cur = next;
    }
    if imgs.is_empty() || frame_w == 0 || frame_h == 0 {
        return None;
    }
    // ── Union bbox (images are already frame-clipped above) ───────────────
    let mut ux0 = i64::MAX;
    let mut uy0 = i64::MAX;
    let mut ux1 = i64::MIN;
    let mut uy1 = i64::MIN;
    for img in &imgs {
        ux0 = ux0.min(img.dx.max(0));
        uy0 = uy0.min(img.dy.max(0));
        ux1 = ux1.max((img.dx + img.w).min(frame_w as i64));
        uy1 = uy1.max((img.dy + img.h).min(frame_h as i64));
    }
    if ux1 <= ux0 || uy1 <= uy0 {
        return None;
    }
    let ow = (ux1 - ux0) as usize;
    let oh = (uy1 - uy0) as usize;
    let len = (ow as u64)
        .checked_mul(oh as u64)?
        .checked_mul(4)
        .and_then(|n| usize::try_from(n).ok())?;
    if len == 0 || len > isize::MAX as usize {
        return None;
    }
    let mut bgra = vec![0u8; len];
    // ── Composite in chain order ─────────────────────────────────────────
    for img in &imgs {
        let r = (img.color >> 24) & 0xff;
        let g = (img.color >> 16) & 0xff;
        let b = (img.color >> 8) & 0xff;
        let a = 0xff - (img.color & 0xff);
        if a == 0 {
            continue;
        }
        // Visible source window in image space.
        let sx0 = (ux0 - img.dx).max(0);
        let sy0 = (uy0 - img.dy).max(0);
        let sx1 = ((ux0 + ow as i64) - img.dx).min(img.w);
        let sy1 = ((uy0 + oh as i64) - img.dy).min(img.h);
        // Fail-closed address bound: the farthest read must fit `isize`
        // (hostile stride × frame products must not wrap the offset).
        // `i64` arithmetic itself cannot overflow here (`c_int` bounds).
        let in_range = sy1
            .checked_mul(img.stride)
            .and_then(|n| n.checked_add(sx1))
            .and_then(|n| isize::try_from(n).ok())
            .is_some();
        if !in_range {
            continue;
        }
        for sy in sy0..sy1 {
            for sx in sx0..sx1 {
                // SAFETY: `sx < w <= stride` and `sy < h` put the read
                // inside the guaranteed `(stride * (h-1)) + w` plane, and
                // the bound above keeps the offset in `isize` range.
                let off = (sy * img.stride + sx) as isize;
                let v = unsafe { *img.bitmap.offset(off) } as u32;
                if v == 0 {
                    continue;
                }
                let aa = a * v;
                // Premultiplied source, mpv numerators, truncating `/ DEN`.
                let sr = (v * r * a) / DEN;
                let sg = (v * g * a) / DEN;
                let sb = (v * b * a) / DEN;
                let sa = aa / 255;
                let dx = (img.dx + sx - ux0) as usize;
                let dy = (img.dy + sy - uy0) as usize;
                let o = (dy * ow + dx) * 4;
                let d = &mut bgra[o..o + 4];
                // Over in premultiplied space, rounded like
                // `blend_bgra_over_rgba` (BGRA channel order).
                let src = [sb, sg, sr, sa];
                for c in 0..4 {
                    let blended = src[c] * 255 + d[c] as u32 * (255 - sa);
                    d[c] = ((blended + 127) / 255).min(255) as u8;
                }
            }
        }
    }
    if bgra.iter().all(|&px| px == 0) {
        return None;
    }
    Some(SubtitleOverlay {
        bgra,
        bbox: SubtitleBbox {
            x: ux0 as u32,
            y: uy0 as u32,
            w: ow as u32,
            h: oh as u32,
        },
        pts_us,
        duration_us,
    })
}

/// Blit a bitmap subtitle rectangle into overlay bytes (mirror of the
/// `Bitmap` arm of `NullSubtitleRenderer::rasterize` in `subtitle.rs`, kept
/// local so this module compiles without libass and stays in scope).
#[cfg(any(test, feature = "libass"))]
pub(crate) fn blit_bitmap_rect(
    b: &SubtitleBitmap,
    frame_w: u32,
    frame_h: u32,
) -> Option<(Vec<u8>, SubtitleBbox)> {
    let x0 = b.x.max(0);
    let y0 = b.y.max(0);
    let x1 = b.x.saturating_add(b.w as i32).clamp(0, frame_w as i32);
    let y1 = b.y.saturating_add(b.h as i32).clamp(0, frame_h as i32);
    if x1 <= x0 || y1 <= y0 {
        return None;
    }
    let (cx, cy, cw, ch) = (x0, y0, (x1 - x0) as u32, (y1 - y0) as u32);
    let src_stride = b.w as usize * 4;
    let mut bgra = vec![0u8; cw as usize * ch as usize * 4];
    for row in 0..ch as usize {
        let src_row = (cy - b.y) as usize + row;
        let src_off = src_row * src_stride + (cx - b.x) as usize * 4;
        let dst_off = row * cw as usize * 4;
        bgra[dst_off..dst_off + cw as usize * 4]
            .copy_from_slice(&b.bgra[src_off..src_off + cw as usize * 4]);
    }
    Some((
        bgra,
        SubtitleBbox {
            x: cx as u32,
            y: cy as u32,
            w: cw,
            h: ch,
        },
    ))
}

// ── Hand-declared libass FFI (feature-gated: needs the link) ─────────────

/// Minimal `extern "C"` surface. Signatures verbatim from `ass.h` (libass
/// master, `LIBASS_VERSION 0x01705000`); the link target comes from
/// `build.rs` (pkg-config search path) — `cargo check` never links, so the
/// feature stays check-green where system libass is absent.
#[cfg(feature = "libass")]
mod ffi {
    use super::{AssImage, AssLibrary, AssRenderer, AssTrack};
    use std::ffi::{c_char, c_int};

    unsafe extern "C" {
        /// `ASS_Library *ass_library_init(void);` — null on failure.
        pub fn ass_library_init() -> *mut AssLibrary;
        /// `void ass_library_done(ASS_Library *priv);`
        pub fn ass_library_done(priv_: *mut AssLibrary);
        /// `ASS_Renderer *ass_renderer_init(ASS_Library *);` — null on failure.
        pub fn ass_renderer_init(library: *mut AssLibrary) -> *mut AssRenderer;
        /// `void ass_renderer_done(ASS_Renderer *priv);`
        pub fn ass_renderer_done(priv_: *mut AssRenderer);
        /// `void ass_set_frame_size(ASS_Renderer *priv, int w, int h);`
        pub fn ass_set_frame_size(priv_: *mut AssRenderer, w: c_int, h: c_int);
        /// `void ass_set_storage_size(ASS_Renderer *priv, int w, int h);`
        pub fn ass_set_storage_size(priv_: *mut AssRenderer, w: c_int, h: c_int);
        /// `void ass_set_fonts(ASS_Renderer *priv, const char *default_font,
        /// const char *default_family, int dfp, const char *config, int
        /// update);` — all four pointers accept null.
        pub fn ass_set_fonts(
            priv_: *mut AssRenderer,
            default_font: *const c_char,
            default_family: *const c_char,
            dfp: c_int,
            config: *const c_char,
            update: c_int,
        );
        /// `ASS_Track *ass_new_track(ASS_Library *);` — null on failure.
        pub fn ass_new_track(library: *mut AssLibrary) -> *mut AssTrack;
        /// `void ass_free_track(ASS_Track *track);` — null-safe.
        pub fn ass_free_track(track: *mut AssTrack);
        /// `void ass_process_data(ASS_Track *track, const char *data, int
        /// size);` — parses full lines; no NUL terminator needed.
        pub fn ass_process_data(track: *mut AssTrack, data: *const c_char, size: c_int);
        /// `ASS_Image *ass_render_frame(ASS_Renderer *priv, ASS_Track *track,
        /// long long now, int *detect_change);` — `now` is milliseconds;
        /// `long long` is 64 bits on every supported platform (LP64/LLP64).
        pub fn ass_render_frame(
            priv_: *mut AssRenderer,
            track: *mut AssTrack,
            now: i64,
            detect_change: *mut c_int,
        ) -> *mut AssImage;
    }
}

// ── AssSubtitleRenderer (feature-gated) ────────────────────────────────────

/// libass-backed subtitle renderer: owns the `ass_library` handle plus one
/// per-instance `ass_renderer` sized to the output frame, fed PTS-tagged
/// events rendered at the presented frame's PTS (docs/10 §5 lifecycle).
///
/// Render-thread confined (`!Send + !Sync` via an `Rc` marker): every method
/// must run on the same thread, mirroring the single-threaded
/// `ass_renderer` rule (mpv `sub/sd_ass.c:44-46`). Drop order is track,
/// then renderer, then library (reverse of creation, the pipeline-before-
/// device precedent in `docs/04-decisions.md`).
#[cfg(feature = "libass")]
pub struct AssSubtitleRenderer {
    library: *mut AssLibrary,
    renderer: *mut AssRenderer,
    track: *mut AssTrack,
    /// Base script (header, or a full script after [`Self::select_track`])
    /// re-fed on every track rebuild so seeks never lose styles.
    base_script: Vec<u8>,
    /// Pending events in `start_pts_us` order (timeline buffer, docs/10 §2).
    events: Vec<SubtitleEvent>,
    /// Bound: overflows drop the oldest event (best-effort, docs/10 §5).
    capacity: usize,
    frame_w: u32,
    frame_h: u32,
    /// `changed` value reported for the last render.
    changed_flag: bool,
    /// Set by size changes and seeks; consumed by the next render.
    dirty: bool,
    /// Whether the last render showed anything (drives the gate).
    had_last: bool,
    /// Fingerprint of the last bitmap-path render (text path uses the
    /// libass `detect_change` passthrough instead).
    last_bitmap_fp: Option<u64>,
    /// Render-thread confinement marker (`Rc` is `!Send + !Sync`; raw
    /// libass pointers alone would still be `Send + Sync`).
    _thread_confined: std::marker::PhantomData<std::rc::Rc<()>>,
}

#[cfg(feature = "libass")]
impl AssSubtitleRenderer {
    /// Create a renderer with the default event bound
    /// (`DEFAULT_MAX_PENDING_EVENTS`). Fails closed when libass
    /// initialisation returns null (no panics, no half-built state).
    pub fn new() -> Result<Self, RenderError> {
        Self::with_capacity(DEFAULT_MAX_PENDING_EVENTS)
    }

    /// Create a renderer with an explicit event bound (mirrors
    /// `NullSubtitleRenderer::with_capacity` for backpressure tests).
    pub fn with_capacity(capacity: usize) -> Result<Self, RenderError> {
        // SAFETY: each call checked for null before the next step; on
        // failure everything acquired so far is released in reverse order.
        unsafe {
            let library = ffi::ass_library_init();
            if library.is_null() {
                return Err(RenderError::Subtitles("ass_library_init failed".into()));
            }
            let renderer = ffi::ass_renderer_init(library);
            if renderer.is_null() {
                ffi::ass_library_done(library);
                return Err(RenderError::Subtitles("ass_renderer_init failed".into()));
            }
            // Fontconfig autodetect, matching mpv `sd_ass` defaults; nulls
            // select built-in defaults for font/config paths.
            ffi::ass_set_fonts(
                renderer,
                std::ptr::null(),
                std::ptr::null(),
                ASS_FONTPROVIDER_AUTODETECT,
                std::ptr::null(),
                1,
            );
            let track = ffi::ass_new_track(library);
            if track.is_null() {
                ffi::ass_renderer_done(renderer);
                ffi::ass_library_done(library);
                return Err(RenderError::Subtitles("ass_new_track failed".into()));
            }
            let mut this = Self {
                library,
                renderer,
                track,
                base_script: ass_script_header().as_bytes().to_vec(),
                events: Vec::new(),
                capacity: capacity.max(1),
                frame_w: 0,
                frame_h: 0,
                changed_flag: false,
                dirty: false,
                had_last: false,
                last_bitmap_fp: None,
                _thread_confined: std::marker::PhantomData,
            };
            this.feed_bytes(ass_script_header().as_bytes());
            Ok(this)
        }
    }

    /// Number of queued events (for tests/debugging).
    pub fn pending_len(&self) -> usize {
        self.events.len()
    }

    /// Current frame size.
    pub fn frame_size(&self) -> (u32, u32) {
        (self.frame_w, self.frame_h)
    }

    /// Feed raw ASS script bytes into the track (header or dialogue lines).
    /// Lengths here are sub-kilobyte; saturation is documented, not reachable.
    fn feed_bytes(&mut self, bytes: &[u8]) {
        if self.track.is_null() || bytes.is_empty() {
            return;
        }
        let len = bytes.len().min(c_int::MAX as usize) as c_int;
        // SAFETY: `track` is a live libass track; `bytes` outlives the call
        // (`ass_process_data` copies what it parses).
        unsafe {
            ffi::ass_process_data(self.track, bytes.as_ptr().cast(), len);
        }
    }

    /// Rebuild the track from the base script plus retained queued events.
    /// Allocates the replacement *before* freeing the old track, so a null
    /// `ass_new_track` keeps valid (stale) state instead of none.
    fn rebuild_track(&mut self) -> Result<(), RenderError> {
        // SAFETY: null-checked before use; old track freed only after the
        // replacement is fully fed.
        unsafe {
            let fresh = ffi::ass_new_track(self.library);
            if fresh.is_null() {
                return Err(RenderError::Subtitles("ass_new_track failed".into()));
            }
            let old = self.track;
            self.track = fresh;
            self.feed_bytes(&self.base_script.clone());
            for ev in self.events.clone() {
                if let SubtitleEventKind::AssText(text) = &ev.kind {
                    let line = dialogue_line(ev.start_pts_us, ev.end_pts_us, text);
                    self.feed_bytes(line.as_bytes());
                }
            }
            ffi::ass_free_track(old);
        }
        Ok(())
    }

    /// Select a subtitle track from a full ASS/SSA script in memory (the
    /// `ass_read_memory` analog, demux-layer initiated per docs/10 §2).
    /// Replaces the base script, clears the incremental stream queue (file
    /// load and stream feed are exclusive sources), and forces the next
    /// render to report `changed`. Rejects non-UTF-8 input without touching
    /// state (fail-closed).
    pub fn select_track(&mut self, script: &[u8]) -> Result<(), RenderError> {
        if std::str::from_utf8(script).is_err() {
            return Err(RenderError::Subtitles(
                "subtitle script is not UTF-8".into(),
            ));
        }
        // SAFETY: same replacement discipline as `rebuild_track`.
        unsafe {
            let fresh = ffi::ass_new_track(self.library);
            if fresh.is_null() {
                return Err(RenderError::Subtitles("ass_new_track failed".into()));
            }
            let old = self.track;
            self.track = fresh;
            self.base_script = script.to_vec();
            self.feed_bytes(&self.base_script.clone());
            ffi::ass_free_track(old);
        }
        self.events.clear();
        self.had_last = false;
        self.last_bitmap_fp = None;
        self.dirty = true;
        Ok(())
    }

    /// Earliest-start event covering `pts_us`, if any.
    fn active_at(&self, pts_us: i64) -> Option<&SubtitleEvent> {
        self.events.iter().find(|e| e.is_active_at(pts_us))
    }
}

#[cfg(feature = "libass")]
impl Drop for AssSubtitleRenderer {
    fn drop(&mut self) {
        // SAFETY: handles are ours; libass free/done calls are null-safe by
        // contract here (guarded anyway). Order: track, renderer, library.
        unsafe {
            if !self.track.is_null() {
                ffi::ass_free_track(self.track);
                self.track = std::ptr::null_mut();
            }
            if !self.renderer.is_null() {
                ffi::ass_renderer_done(self.renderer);
                self.renderer = std::ptr::null_mut();
            }
            if !self.library.is_null() {
                ffi::ass_library_done(self.library);
                self.library = std::ptr::null_mut();
            }
        }
    }
}

#[cfg(feature = "libass")]
impl SubtitleRenderer for AssSubtitleRenderer {
    fn set_frame_size(&mut self, width: u32, height: u32) {
        if (self.frame_w, self.frame_h) != (width, height) {
            self.frame_w = width;
            self.frame_h = height;
            if !self.renderer.is_null() {
                let (w, h) = (clamp_frame_dim(width), clamp_frame_dim(height));
                // SAFETY: `renderer` is live; storage == frame (no anamorphic
                // info at this layer — mpv `sd_ass.c` sets storage from the
                // video params, we only have the output size).
                unsafe {
                    ffi::ass_set_frame_size(self.renderer, w, h);
                    ffi::ass_set_storage_size(self.renderer, w, h);
                }
            }
            self.dirty = true;
        }
    }

    fn push_event(&mut self, event: SubtitleEvent) {
        if !event.is_valid() {
            return;
        }
        if let SubtitleEventKind::AssText(text) = &event.kind {
            let line = dialogue_line(event.start_pts_us, event.end_pts_us, text);
            self.feed_bytes(line.as_bytes());
        }
        let pos = self
            .events
            .iter()
            .position(|e| e.start_pts_us > event.start_pts_us)
            .unwrap_or(self.events.len());
        self.events.insert(pos, event);
        while self.events.len() > self.capacity {
            self.events.remove(0);
        }
    }

    fn render_at_pts(&mut self, pts_us: i64) -> Option<SubtitleOverlay> {
        let Some(ev) = self.active_at(pts_us).cloned() else {
            self.changed_flag = gate_changed(0, self.dirty, false, self.had_last);
            self.dirty = false;
            self.had_last = false;
            self.last_bitmap_fp = None;
            return None;
        };
        let duration_us = ev.end_pts_us - pts_us;
        match &ev.kind {
            SubtitleEventKind::Bitmap(b) => {
                let fp = bitmap_fingerprint(&ev);
                let overlay =
                    blit_bitmap_rect(b, self.frame_w, self.frame_h).map(|(bgra, bbox)| {
                        SubtitleOverlay {
                            bgra,
                            bbox,
                            pts_us,
                            duration_us,
                        }
                    });
                let showing = overlay.is_some();
                let detect = i32::from(
                    self.last_bitmap_fp.is_some_and(|last| last != fp)
                        || (!self.had_last && showing),
                );
                self.changed_flag = gate_changed(detect, self.dirty, showing, self.had_last);
                self.dirty = false;
                self.had_last = showing;
                self.last_bitmap_fp = showing.then_some(fp);
                overlay
            }
            SubtitleEventKind::AssText(_) => {
                if self.renderer.is_null() || self.track.is_null() {
                    self.changed_flag = false;
                    return None;
                }
                let mut detect: c_int = 0;
                // SAFETY: both handles are live; `detect` is a valid out
                // pointer; returned images stay libass-owned (read-only).
                let head = unsafe {
                    ffi::ass_render_frame(
                        self.renderer,
                        self.track,
                        pts_us_to_ass_ms(pts_us),
                        &mut detect,
                    )
                };
                // SAFETY: `head` is a libass-owned chain valid through this
                // call; `images_to_overlay` only reads it.
                let overlay = unsafe {
                    images_to_overlay(head, self.frame_w, self.frame_h, pts_us, duration_us)
                };
                let showing = overlay.is_some();
                self.changed_flag = gate_changed(detect, self.dirty, showing, self.had_last);
                self.dirty = false;
                self.had_last = showing;
                overlay
            }
        }
    }

    fn changed(&self) -> bool {
        self.changed_flag
    }

    fn seek(&mut self, pts_us: i64) {
        self.events.retain(|e| survives_seek(e.end_pts_us, pts_us));
        // Rebuild drops pre-seek libass state; on allocation failure the old
        // track stays valid (stale but sound — rendering stays PTS-driven).
        let _ = self.rebuild_track();
        self.had_last = false;
        self.last_bitmap_fp = None;
        self.dirty = true;
    }
}

#[cfg(test)]
mod tests {
    //! Pure-logic units on synthetic inputs: event→ASS conversion, timestamp
    //! math, `changed`-gate truth table, seek rule, and `ASS_Image`
    //! compositing against hand-built chains. No libass link needed — every
    //! test here runs with the feature off. Real-raster assertions live in
    //! `gated_tests` (box-gated, `#[ignore]`d).

    use super::*;

    fn text_event(start: i64, end: i64, text: &str) -> SubtitleEvent {
        SubtitleEvent {
            start_pts_us: start,
            end_pts_us: end,
            kind: SubtitleEventKind::AssText(text.into()),
        }
    }

    #[test]
    fn script_header_shape() {
        let h = ass_script_header();
        assert!(h.contains("[V4+ Styles]"), "styles section present");
        assert!(h.contains("Style: Default"), "default style present");
        assert!(h.contains("[Events]"), "events section present");
        assert!(h.contains("PlayResX: 1280"), "fixed HD playres");
        assert!(h.contains("YCbCr Matrix: None"), "no VSFilter mangling");
    }

    #[test]
    fn ass_timestamp_math() {
        assert_eq!(format_ass_timestamp(0), "0:00:00.00");
        assert_eq!(format_ass_timestamp(1_500_000), "0:00:01.50");
        assert_eq!(format_ass_timestamp(3_723_450_000), "1:02:03.45");
        assert_eq!(
            format_ass_timestamp(9999),
            "0:00:00.00",
            "sub-centisecond truncates"
        );
        assert_eq!(
            format_ass_timestamp(-5_000),
            "0:00:00.00",
            "negatives clamp"
        );
    }

    #[test]
    fn dialogue_line_shape() {
        let line = dialogue_line(1_000_000, 2_500_000, "hello");
        assert_eq!(
            line,
            "Dialogue: 0,0:00:01.00,0:00:02.50,Default,,0,0,0,,hello\n"
        );
        // Newlines become \N breaks; commas survive (last field).
        let multi = dialogue_line(0, 1_000_000, "a,b\nc\rd\ne");
        assert!(multi.ends_with(",a,b\\Nc\\Nd\\Ne\n"), "got {multi:?}");
        // Inverted range collapses (fail-closed).
        let inv = dialogue_line(2_000_000, 1_000_000, "x");
        assert!(inv.contains("0:00:02.00,0:00:02.00"), "got {inv:?}");
    }

    #[test]
    fn pts_to_ass_ms() {
        assert_eq!(pts_us_to_ass_ms(1_500), 1, "truncates toward zero");
        assert_eq!(pts_us_to_ass_ms(999), 0);
        assert_eq!(pts_us_to_ass_ms(-5_000), 0, "negatives clamp");
        assert_eq!(pts_us_to_ass_ms(i64::MAX), i64::MAX / 1_000, "no overflow");
    }

    #[test]
    fn clamp_frame_dim_saturates() {
        assert_eq!(clamp_frame_dim(1920), 1920);
        assert_eq!(
            clamp_frame_dim(u32::MAX),
            c_int::MAX,
            "hostile input saturates"
        );
    }

    #[test]
    fn gate_changed_truth_table() {
        // libass drift always re-blits.
        assert!(gate_changed(1, false, true, true));
        assert!(
            gate_changed(2, false, false, false),
            "content drift from empty"
        );
        // Forced re-blit only when something is or was visible.
        assert!(gate_changed(0, true, true, false));
        assert!(gate_changed(0, true, false, true), "clear still re-blits");
        assert!(
            !gate_changed(0, true, false, false),
            "empty→empty stays quiet"
        );
        // Steady state.
        assert!(!gate_changed(0, false, true, true));
        assert!(!gate_changed(0, false, false, false));
    }

    #[test]
    fn seek_retention_rule() {
        assert!(survives_seek(2_000, 1_500));
        assert!(!survives_seek(1_500, 1_500), "end is exclusive");
        assert!(!survives_seek(1_000, 1_500), "ended events dropped");
    }

    /// Build a synthetic `ASS_Image` chain on the stack (no libass).
    /// Each spec: (x, y, w, h, stride, color, alpha_fill).
    struct Chain {
        imgs: Vec<AssImage>,
        planes: Vec<Vec<u8>>,
    }
    impl Chain {
        fn build(specs: &[(i32, i32, i32, i32, i32, u32, u8)]) -> Self {
            let mut planes: Vec<Vec<u8>> = specs
                .iter()
                .map(|&(_, _, w, h, stride, _, fill)| {
                    vec![fill; (stride as usize) * (h as usize).saturating_sub(1) + w as usize]
                })
                .collect();
            let mut imgs: Vec<AssImage> = specs
                .iter()
                .enumerate()
                .map(|(i, &(x, y, w, h, stride, color, _))| AssImage {
                    w,
                    h,
                    stride,
                    bitmap: planes[i].as_mut_ptr(),
                    color,
                    dst_x: x,
                    dst_y: y,
                    next: std::ptr::null_mut(),
                    img_type: 0,
                })
                .collect();
            for i in 0..imgs.len() {
                let next = if i + 1 < imgs.len() {
                    &mut imgs[i + 1] as *mut AssImage
                } else {
                    std::ptr::null_mut()
                };
                imgs[i].next = next;
            }
            Self { imgs, planes }
        }
        fn head(&mut self) -> *const AssImage {
            if self.imgs.is_empty() {
                std::ptr::null()
            } else {
                &self.imgs[0] as *const AssImage
            }
        }
    }

    #[test]
    fn overlay_null_and_empty() {
        // SAFETY: null head — must return None, never dereference.
        unsafe {
            assert_eq!(images_to_overlay(std::ptr::null(), 64, 16, 0, 100), None);
            let mut c = Chain::build(&[(0, 0, 2, 2, 2, 0xFFFFFFFF, 255)]);
            assert_eq!(
                images_to_overlay(c.head(), 0, 16, 0, 100),
                None,
                "zero frame"
            );
        }
    }

    #[test]
    fn overlay_opaque_single_image() {
        // Opaque white 2x2 at (1,1): color 0xFFFFFF00 → inverted alpha 0 = opaque.
        let mut c = Chain::build(&[(1, 1, 2, 2, 2, 0xFFFFFF00, 255)]);
        // SAFETY: hand-built chain outlives the call.
        let ov = unsafe { images_to_overlay(c.head(), 8, 8, 1_000, 500) }.expect("visible");
        assert_eq!(
            ov.bbox,
            SubtitleBbox {
                x: 1,
                y: 1,
                w: 2,
                h: 2
            }
        );
        assert_eq!(ov.pts_us, 1_000);
        assert_eq!(ov.duration_us, 500);
        assert_eq!(ov.bgra, vec![255u8; 16], "opaque white premultiplied");
    }

    #[test]
    fn overlay_inverted_color_alpha() {
        // Green with color alpha byte 0x80 → effective a = 0x7F over empty.
        let mut c = Chain::build(&[(0, 0, 1, 1, 1, 0x00FF0080, 255)]);
        // SAFETY: hand-built chain outlives the call.
        let ov = unsafe { images_to_overlay(c.head(), 8, 8, 0, 100) }.expect("visible");
        // src_G = 255*255*127/65025 = 127; out = (127*255+127)/255 = 127.
        assert_eq!(ov.bgra, vec![0, 127, 0, 127]);
    }

    #[test]
    fn overlay_half_alpha_math() {
        // Opaque red, half coverage: src_R = 128*255*255/65025 = 128.
        let mut c = Chain::build(&[(0, 0, 1, 1, 1, 0xFF000000, 128)]);
        // SAFETY: hand-built chain outlives the call.
        let ov = unsafe { images_to_overlay(c.head(), 8, 8, 0, 100) }.expect("visible");
        assert_eq!(ov.bgra, vec![0, 0, 128, 128]);
    }

    #[test]
    fn overlay_layer_order() {
        // Opaque red, then 50% blue over it.
        let mut c = Chain::build(&[
            (0, 0, 1, 1, 1, 0xFF000000, 255),
            (0, 0, 1, 1, 1, 0x0000FF00, 128),
        ]);
        // SAFETY: hand-built chain outlives the call.
        let ov = unsafe { images_to_overlay(c.head(), 8, 8, 0, 100) }.expect("visible");
        // B: (128*255+127)/255 = 128; G: 127/255 = 0;
        // R: (255*127+127)/255 = 127; A: (128*255+255*127+127)/255 = 255.
        assert_eq!(ov.bgra, vec![128, 0, 127, 255]);
    }

    #[test]
    fn overlay_stride_padding() {
        // 2x2 image with stride 4: pads (0xEE) must never leak into pixels.
        let mut chain = Chain::build(&[(0, 0, 2, 2, 4, 0x00FF0000, 0)]);
        // Coverage: (0,0)=255, (1,0)=0, (0,1)=0, (1,1)=255; pads poisoned.
        // Plane layout (stride 4, last row unpadded per ass.h): row0 =
        // px px pad pad, row1 starts at offset 4 = px px (6 bytes total).
        chain.planes[0][0] = 255;
        chain.planes[0][1] = 0;
        chain.planes[0][2] = 0xEE;
        chain.planes[0][3] = 0xEE;
        chain.planes[0][4] = 0;
        chain.planes[0][5] = 255;
        // SAFETY: hand-built chain outlives the call.
        let ov = unsafe { images_to_overlay(chain.head(), 8, 8, 0, 100) }.expect("visible");
        assert_eq!(
            ov.bgra,
            vec![0, 255, 0, 255, 0, 0, 0, 0, 0, 0, 0, 0, 0, 255, 0, 255]
        );
    }

    #[test]
    fn overlay_union_bbox_and_clip() {
        // Image A 2x2 at (1,1), image B 2x2 at (5,0) → union (1,0,6,3).
        let mut c = Chain::build(&[
            (1, 1, 2, 2, 2, 0xFF000000, 255),
            (5, 0, 2, 2, 2, 0x00FF0000, 255),
        ]);
        // SAFETY: hand-built chain outlives the call.
        let ov = unsafe { images_to_overlay(c.head(), 8, 8, 0, 100) }.expect("visible");
        assert_eq!(
            ov.bbox,
            SubtitleBbox {
                x: 1,
                y: 0,
                w: 6,
                h: 3
            }
        );
        // A lands at overlay (0,1): red opaque.
        assert_eq!(&ov.bgra[(1 * 6) * 4..(1 * 6) * 4 + 4], &[0, 0, 255, 255]);
        // B lands at overlay (4,0): green opaque.
        assert_eq!(&ov.bgra[4 * 4..4 * 4 + 4], &[0, 255, 0, 255]);

        // Negative placement clips: 4x4 at (-2,-1) → visible (0,0,2,3).
        // Color 0xFFFFFFFF has inverted alpha 0xFF (invisible), so use white
        // opaque 0xFFFFFF00 here.
        let mut c2 = Chain::build(&[(-2, -1, 4, 4, 4, 0xFFFFFF00, 255)]);
        // SAFETY: hand-built chain outlives the call.
        let ov2 = unsafe { images_to_overlay(c2.head(), 8, 8, 0, 100) }.expect("visible");
        assert_eq!(
            ov2.bbox,
            SubtitleBbox {
                x: 0,
                y: 0,
                w: 2,
                h: 3
            }
        );

        // Fully off-frame shows nothing.
        let mut c3 = Chain::build(&[(100, 100, 2, 2, 2, 0xFFFFFF00, 255)]);
        // SAFETY: hand-built chain outlives the call.
        assert_eq!(unsafe { images_to_overlay(c3.head(), 8, 8, 0, 100) }, None);
    }

    #[test]
    fn overlay_skips_degenerate() {
        // Zero-size, all-transparent-coverage, and transparent-color images
        // all show nothing. (0xFFFFFFFF = inverted alpha 0xFF = invisible.)
        let mut c = Chain::build(&[
            (0, 0, 0, 2, 2, 0xFFFFFF00, 255),
            (0, 0, 2, 2, 2, 0xFFFFFF00, 0),
            (0, 0, 2, 2, 2, 0xFFFFFFFF, 255),
        ]);
        // SAFETY: hand-built chain outlives the call.
        assert_eq!(unsafe { images_to_overlay(c.head(), 8, 8, 0, 100) }, None);
    }

    #[test]
    fn overlay_huge_image_is_none() {
        // A corrupt image larger than the frame cannot be real libass output
        // (`ass.h`: the renderer clips to the frame) and is skipped before
        // any pixel is read — fail-closed instead of an OOB read or abort.
        let mut plane = vec![0u8; 1];
        let img = AssImage {
            w: i32::MAX,
            h: i32::MAX,
            stride: i32::MAX,
            bitmap: plane.as_mut_ptr(),
            color: 0xFFFFFF00,
            dst_x: 0,
            dst_y: 0,
            next: std::ptr::null_mut(),
            img_type: 0,
        };
        // SAFETY: `img` outlives the call; the guard skips it unread.
        assert_eq!(
            unsafe { images_to_overlay(&raw const img, 8, 8, 0, 100) },
            None
        );
    }

    #[test]
    fn bitmap_fingerprint_changes() {
        let a = text_event(0, 1_000, "x");
        let fa = bitmap_fingerprint(&a);
        // Text events hash only timing (bitmap arm absent): same timing, same hash.
        assert_eq!(fa, bitmap_fingerprint(&text_event(0, 1_000, "y")));
        assert_ne!(fa, bitmap_fingerprint(&text_event(0, 2_000, "x")));
    }

    #[test]
    fn blit_rect_mirrors_null_renderer() {
        let b = SubtitleBitmap {
            x: 2,
            y: 2,
            w: 4,
            h: 4,
            bgra: {
                let mut v = vec![0u8; 64];
                for (i, px) in v.chunks_exact_mut(4).enumerate() {
                    px[0] = i as u8;
                    px[3] = 0xFF;
                }
                v
            },
        };
        let (bytes, bbox) = blit_bitmap_rect(&b, 4, 4).expect("partially visible");
        assert_eq!(
            bbox,
            SubtitleBbox {
                x: 2,
                y: 2,
                w: 2,
                h: 2
            }
        );
        assert_eq!(&bytes[..4], &[0, 0, 0, 255]);
        assert_eq!(blit_bitmap_rect(&b, 1, 1), None, "fully outside");
    }

    /// Box-gated raster tests: need system libass (link) plus real fonts.
    /// Run on a provisioned box with
    /// `cargo test -p engine-render --features libass -- --ignored`.
    #[cfg(feature = "libass")]
    mod gated_tests {
        use super::super::AssSubtitleRenderer;
        use super::*;
        use crate::subtitle::SubtitleRenderer as _;

        #[test]
        #[ignore = "box-gated: needs system libass dev + fonts"]
        fn raster_smoke_shows_and_clears() {
            let mut r = AssSubtitleRenderer::new().expect("libass init");
            r.set_frame_size(320, 240);
            r.push_event(text_event(1_000_000, 2_000_000, "hello"));
            let ov = r.render_at_pts(1_500_000).expect("active event shows");
            assert!(!ov.bgra.iter().all(|&b| b == 0), "raster is non-empty");
            assert!(r.changed(), "empty→shown is a change");
            r.render_at_pts(1_600_000);
            assert!(!r.changed(), "same event stays quiet");
            assert_eq!(r.render_at_pts(5_000_000), None, "clears after end");
            assert!(r.changed(), "shown→empty is a change");
        }

        #[test]
        #[ignore = "box-gated: needs system libass dev + fonts + on-screen"]
        fn seek_persistence_rerenders() {
            // docs/10 §7 timing check: a subtitle at 0:10 stays on screen
            // across a seek to 0:10.
            let mut r = AssSubtitleRenderer::new().expect("libass init");
            r.set_frame_size(320, 240);
            r.push_event(text_event(10_000_000, 12_000_000, "ten"));
            let before = r.render_at_pts(10_500_000).expect("shown");
            r.seek(10_500_000);
            let after = r.render_at_pts(10_500_000).expect("shown after seek");
            assert!(r.changed(), "seek forces re-render");
            assert_eq!(before.bgra, after.bgra, "same PTS, same bitmap");
        }

        #[test]
        #[ignore = "box-gated: needs system libass dev + fonts"]
        fn select_track_replaces_and_rejects() {
            let mut r = AssSubtitleRenderer::new().expect("libass init");
            r.set_frame_size(320, 240);
            r.push_event(text_event(1_000_000, 2_000_000, "stream"));
            assert_eq!(r.pending_len(), 1);
            let script = format!(
                "{}{}",
                ass_script_header(),
                dialogue_line(5_000_000, 6_000_000, "file")
            );
            r.select_track(script.as_bytes()).expect("valid script");
            assert_eq!(r.pending_len(), 0, "stream queue cleared");
            assert!(r.render_at_pts(1_500_000).is_none(), "old events gone");
            assert!(r.render_at_pts(5_500_000).is_some(), "file event shows");
            assert!(r.select_track(&[0xFF, 0xFE]).is_err(), "non-UTF-8 rejected");
        }
    }
}
