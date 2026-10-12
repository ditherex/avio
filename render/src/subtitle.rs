//! Subtitle plumbing: PTS-tagged event feed → BGRA overlay (Phase 5 first steel).
//!
//! This module owns the engine-side subtitle *plumbing* only: the render-thread
//! event queue, PTS timing, the `changed` re-blit gate, seek discard, and the
//! compositor-ready [`SubtitleOverlay`] type. It performs no text shaping and
//! no rasterization of glyphs — that stays a libass job per
//! `docs/10-subtitle-design.md` §1, which is intentionally **not** wired here:
//! this VM has no libass system library and no binding crate exists in the
//! workspace, so libass integration stays a documented follow-up.
//!
//! # Oracle mapping (mpv as reference)
//!
//! * Event feed shape: `sub/dec_sub.c:345` (`sub_read_packets`, PTS-tagged
//!   packets buffered, not paced) and `sub/dec_sub.c:422` (`sub_get_bitmaps`).
//! * Render-thread ownership + sizing: `sub/sd_ass.c:531`
//!   (`ass_set_frame_size` on OSD-resolution change) and `sub/sd_ass.c:781`
//!   (`ass_render_frame(renderer, track, ts, &changed)` synchronized to the
//!   video clock).
//! * `changed` gate: mpv only re-blits when the flag is set, otherwise the
//!   previous bitmap stays on screen.
//! * Overlay hook type: `video/out/gpu/video.c:3129` (`pass_draw_osd` — the
//!   OSD/subtitle blend point inside the GPU pass; our [`SubtitleOverlay`] is
//!   the data that point will consume).
//!
//! # Lifecycle
//!
//! ```text
//! renderer.set_frame_size(w, h)      // first frame + every resolution change
//! renderer.push_event(event)         // decode thread product, PTS-tagged
//! if let Some(ov) = renderer.render_at_pts(pts) {   // at the presented frame's PTS
//!     if renderer.changed() { composite(ov) }       // skip upload otherwise
//! }
//! renderer.seek(new_pts)             // discard stale state, re-render at new PTS
//! ```
//!
//! Everything here is pure logic plus synthetic pixels: fully headless, no
//! hardware gating needed.

/// Default bound on queued subtitle events (docs/10 §5: bounded channel).
pub const DEFAULT_MAX_PENDING_EVENTS: usize = 256;

/// A PTS-tagged subtitle event shipped decode thread → render thread.
///
/// The render-side queue keeps events in PTS order (timeline buffer, like
/// a preloaded ASS track — docs/10 §2), so pushes may arrive out of order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubtitleEvent {
    /// First PTS (µs) at which the event is visible (inclusive).
    pub start_pts_us: i64,
    /// First PTS (µs) at which the event is gone (exclusive).
    pub end_pts_us: i64,
    /// Text (libass path) or bitmap (libavcodec path) payload.
    pub kind: SubtitleEventKind,
}

/// The two subtitle classes of docs/10 §4, converging on one overlay type.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SubtitleEventKind {
    /// Text subtitle (SRT/ASS/…) as one ASS dialogue line. Rasterized by
    /// libass in the full build; the null renderer substitutes a deterministic
    /// placeholder band so timing/plumbing stays testable headlessly.
    AssText(String),
    /// Bitmap subtitle (PGS/DVB/…) decoded by libavcodec: raw rectangles
    /// blitted directly, since libass has nothing to rasterize.
    Bitmap(SubtitleBitmap),
}

/// One decoded bitmap-subtitle rectangle with premultiplied BGRA pixels.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubtitleBitmap {
    /// Left offset in frame pixels (may be negative; clipped on render).
    pub x: i32,
    /// Top offset in frame pixels (may be negative; clipped on render).
    pub y: i32,
    /// Rectangle width in pixels.
    pub w: u32,
    /// Rectangle height in pixels.
    pub h: u32,
    /// `w * h * 4` premultiplied BGRA bytes, row-major, tight stride.
    pub bgra: Vec<u8>,
}

impl SubtitleEvent {
    /// True when the event covers `pts_us` (`start <= pts < end`).
    pub fn is_active_at(&self, pts_us: i64) -> bool {
        pts_us >= self.start_pts_us && pts_us < self.end_pts_us
    }

    /// True when the event can ever display (positive duration; bitmap
    /// payloads additionally need matching dimensions — see
    /// [`SubtitleEventKind::Bitmap`]).
    pub fn is_valid(&self) -> bool {
        if self.end_pts_us <= self.start_pts_us {
            return false;
        }
        match &self.kind {
            SubtitleEventKind::AssText(_) => true,
            SubtitleEventKind::Bitmap(b) => {
                b.w > 0 && b.h > 0 && b.bgra.len() == b.w as usize * b.h as usize * 4
            }
        }
    }
}

/// Pixel bounding box of a [`SubtitleOverlay`], in frame coordinates.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SubtitleBbox {
    /// Left edge in frame pixels.
    pub x: u32,
    /// Top edge in frame pixels.
    pub y: u32,
    /// Overlay width in pixels.
    pub w: u32,
    /// Overlay height in pixels.
    pub h: u32,
}

/// Compositor-ready subtitle overlay (docs/10 §4: the one overlay type).
///
/// `bgra` holds `bbox.w * bbox.h * 4` premultiplied BGRA bytes, row-major,
/// tight stride — the same layout libass `ASS_Image` data uploads as.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubtitleOverlay {
    /// Premultiplied BGRA bytes (`bbox.w * bbox.h * 4`).
    pub bgra: Vec<u8>,
    /// Where the overlay sits on the frame.
    pub bbox: SubtitleBbox,
    /// Presentation PTS (µs) this overlay was rendered for.
    pub pts_us: i64,
    /// Remaining display time (µs) from `pts_us` (`event_end - pts_us`).
    pub duration_us: i64,
}

/// Subtitle render lifecycle (docs/10 §5).
///
/// Implementations are render-thread owned: all methods must run on the same
/// thread (mirrors the single-threaded `ass_renderer` rule, `sd_ass.c:44-46`).
pub trait SubtitleRenderer {
    /// Size the renderer to the output frame. Call on the first frame and on
    /// every resolution change (mpv `ass_set_frame_size`, `sd_ass.c:531`).
    /// An actual size change forces [`SubtitleRenderer::changed`] on the next
    /// render so the compositor re-blits.
    fn set_frame_size(&mut self, width: u32, height: u32);

    /// Queue a PTS-tagged event from the decode side. Events are kept in PTS
    /// order; when the bounded queue overflows the oldest (earliest-start)
    /// event is dropped — subs are best-effort, unlike audio (docs/10 §5).
    /// Invalid events (see [`SubtitleEvent::is_valid`]) are ignored.
    fn push_event(&mut self, event: SubtitleEvent);

    /// Render the overlay for the frame being presented at `pts_us`
    /// (mpv `ass_render_frame(renderer, track, ts, &changed)`, `sd_ass.c:781`).
    /// Returns `None` when no event covers `pts_us` (or no frame size is set).
    /// Rendering is PTS-driven, so a seek just re-renders at the new PTS —
    /// there is no separate subtitle seek path.
    fn render_at_pts(&mut self, pts_us: i64) -> Option<SubtitleOverlay>;

    /// True when the last [`SubtitleRenderer::render_at_pts`] produced a
    /// bitmap that differs from the previous one. The compositor skips the
    /// upload when this is false and keeps the previous bitmap on screen.
    fn changed(&self) -> bool;

    /// Seek to `pts_us`: discard events that ended at or before `pts_us`
    /// (they can never display again) and force the next render to report
    /// [`SubtitleRenderer::changed`], so no stale subs linger at the new PTS.
    /// Future events are retained — rendering stays PTS-driven.
    fn seek(&mut self, pts_us: i64);
}

/// Headless no-op renderer (the `NullBackend` precedent): real queue, timing,
/// `changed` gate, and seek-discard logic, but text rasterization is a
/// deterministic synthetic placeholder band instead of libass glyphs, and
/// bitmap events are clipped/blitted directly (the libavcodec path needs no
/// shaper, docs/10 §4).
pub struct NullSubtitleRenderer {
    frame_w: u32,
    frame_h: u32,
    /// Pending events in `start_pts_us` order (oldest first).
    events: Vec<SubtitleEvent>,
    /// Bound: overflows drop the oldest event.
    capacity: usize,
    /// Fingerprint of the last render's active set; `None` = nothing shown.
    last_fingerprint: Option<u64>,
    /// Set by size changes and seeks; consumed by the next render.
    dirty: bool,
    /// `changed` value reported for the last render.
    changed_flag: bool,
}

impl NullSubtitleRenderer {
    /// Create a renderer with the default event bound
    /// ([`DEFAULT_MAX_PENDING_EVENTS`]).
    pub fn new() -> Self {
        Self::with_capacity(DEFAULT_MAX_PENDING_EVENTS)
    }

    /// Create a renderer with an explicit event bound (mirrors
    /// `NullBackend::with_capacity` for backpressure tests).
    pub fn with_capacity(capacity: usize) -> Self {
        Self {
            frame_w: 0,
            frame_h: 0,
            events: Vec::new(),
            capacity: capacity.max(1),
            last_fingerprint: None,
            dirty: false,
            changed_flag: false,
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

    /// Earliest-start event covering `pts_us`, if any.
    fn active_at(&self, pts_us: i64) -> Option<&SubtitleEvent> {
        self.events.iter().find(|e| e.is_active_at(pts_us))
    }

    /// Deterministic fingerprint of what `render_at_pts(pts_us)` shows:
    /// active event bounds + content hash + frame size. `None` = no overlay.
    fn fingerprint(&self, pts_us: i64) -> Option<u64> {
        let ev = self.active_at(pts_us)?;
        if self.frame_w == 0 || self.frame_h == 0 {
            return None;
        }
        // Bitmap events fully outside the frame rasterize to nothing.
        if let SubtitleEventKind::Bitmap(b) = &ev.kind {
            if clip_rect(b.x, b.y, b.w, b.h, self.frame_w, self.frame_h).is_none() {
                return None;
            }
        }
        let mut h = fnv1a64(&ev.kind_discriminant().to_le_bytes());
        h = fnv1a64_mix(h, &ev.start_pts_us.to_le_bytes());
        h = fnv1a64_mix(h, &ev.end_pts_us.to_le_bytes());
        h = fnv1a64_mix(h, &content_hash(&ev.kind).to_le_bytes());
        h = fnv1a64_mix(h, &self.frame_w.to_le_bytes());
        h = fnv1a64_mix(h, &self.frame_h.to_le_bytes());
        Some(h)
    }

    /// Build the overlay for the active event at `pts_us`. Returns `None`
    /// when there is nothing to show (no active event, no frame size, or a
    /// fully off-frame bitmap).
    fn rasterize(&self, pts_us: i64) -> Option<SubtitleOverlay> {
        let ev = self.active_at(pts_us)?;
        if self.frame_w == 0 || self.frame_h == 0 {
            return None;
        }
        let duration_us = ev.end_pts_us - pts_us;
        match &ev.kind {
            SubtitleEventKind::AssText(text) => {
                // Synthetic placeholder band: bottom-centred, deterministic
                // size and content-tinted pixels (libass would rasterize
                // glyphs here in the full build).
                let w = self.frame_w.min(8);
                let h = self.frame_h.min(2);
                if w == 0 || h == 0 {
                    return None;
                }
                let tint = (content_hash(&ev.kind) & 0xFF) as u8;
                let _ = text;
                let mut bgra = vec![0u8; w as usize * h as usize * 4];
                for px in bgra.chunks_exact_mut(4) {
                    px[0] = tint;
                    px[1] = 0xFF;
                    px[2] = 0xFF;
                    px[3] = 0xFF;
                }
                Some(SubtitleOverlay {
                    bgra,
                    bbox: SubtitleBbox {
                        x: (self.frame_w - w) / 2,
                        y: self.frame_h - h,
                        w,
                        h,
                    },
                    pts_us,
                    duration_us,
                })
            }
            SubtitleEventKind::Bitmap(b) => {
                let (cx, cy, cw, ch) = clip_rect(b.x, b.y, b.w, b.h, self.frame_w, self.frame_h)?;
                // Copy the visible sub-rectangle out of the tight event bytes.
                let src_stride = b.w as usize * 4;
                let mut bgra = vec![0u8; cw as usize * ch as usize * 4];
                for row in 0..ch as usize {
                    let src_row = (cy - b.y) as usize + row;
                    let src_off = src_row * src_stride + (cx - b.x) as usize * 4;
                    let dst_off = row * cw as usize * 4;
                    bgra[dst_off..dst_off + cw as usize * 4]
                        .copy_from_slice(&b.bgra[src_off..src_off + cw as usize * 4]);
                }
                Some(SubtitleOverlay {
                    bgra,
                    bbox: SubtitleBbox {
                        x: cx as u32,
                        y: cy as u32,
                        w: cw,
                        h: ch,
                    },
                    pts_us,
                    duration_us,
                })
            }
        }
    }
}

impl Default for NullSubtitleRenderer {
    fn default() -> Self {
        Self::new()
    }
}

impl SubtitleRenderer for NullSubtitleRenderer {
    fn set_frame_size(&mut self, width: u32, height: u32) {
        if (self.frame_w, self.frame_h) != (width, height) {
            self.frame_w = width;
            self.frame_h = height;
            // Resolution change forces a re-blit (mpv re-renders at the new
            // OSD resolution; the old bitmap no longer fits).
            self.dirty = true;
        }
    }

    fn push_event(&mut self, event: SubtitleEvent) {
        if !event.is_valid() {
            return;
        }
        // Keep PTS order so `active_at` finds the earliest-start event and
        // overflow can drop index 0 (the oldest).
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
        let fp = self.fingerprint(pts_us);
        // A forced re-blit (resize/seek) only counts when something is or
        // was visible — empty→empty stays quiet even when dirty.
        self.changed_flag = fp != self.last_fingerprint
            || (self.dirty && (fp.is_some() || self.last_fingerprint.is_some()));
        self.dirty = false;
        self.last_fingerprint = fp;
        self.rasterize(pts_us)
    }

    fn changed(&self) -> bool {
        self.changed_flag
    }

    fn seek(&mut self, pts_us: i64) {
        // Forward seeks can never show ended events again; backward seeks
        // retain everything but still re-render (fingerprint reset below).
        self.events.retain(|e| e.end_pts_us > pts_us);
        self.last_fingerprint = None;
        self.dirty = true;
    }
}

impl SubtitleEvent {
    /// Stable per-variant tag mixed into fingerprints.
    fn kind_discriminant(&self) -> u32 {
        match &self.kind {
            SubtitleEventKind::AssText(_) => 1,
            SubtitleEventKind::Bitmap(_) => 2,
        }
    }
}

/// FNV-1a content hash (std-only; fingerprints just need determinism, not
/// cryptographic strength).
fn content_hash(kind: &SubtitleEventKind) -> u64 {
    match kind {
        SubtitleEventKind::AssText(t) => fnv1a64(t.as_bytes()),
        SubtitleEventKind::Bitmap(b) => {
            let mut h = fnv1a64(&b.x.to_le_bytes());
            h = fnv1a64_mix(h, &b.y.to_le_bytes());
            h = fnv1a64_mix(h, &b.w.to_le_bytes());
            h = fnv1a64_mix(h, &b.h.to_le_bytes());
            fnv1a64_mix(h, &b.bgra)
        }
    }
}

/// FNV-1a (64-bit) over one byte string.
fn fnv1a64(bytes: &[u8]) -> u64 {
    fnv1a64_mix(0xcbf29ce484222325, bytes)
}

/// Continue an FNV-1a hash with more bytes.
fn fnv1a64_mix(mut h: u64, bytes: &[u8]) -> u64 {
    for &b in bytes {
        h ^= b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

/// Intersect `(x, y, w, h)` with a `frame_w × frame_h` frame. Returns the
/// visible `(x, y, w, h)` as frame-space coordinates, or `None` when fully
/// outside. All arithmetic is saturating/checked — hostile subtitle files
/// must not panic the render thread.
fn clip_rect(
    x: i32,
    y: i32,
    w: u32,
    h: u32,
    frame_w: u32,
    frame_h: u32,
) -> Option<(i32, i32, u32, u32)> {
    let x0 = x.max(0);
    let y0 = y.max(0);
    let x1 = x.saturating_add(w as i32).clamp(0, frame_w as i32);
    let y1 = y.saturating_add(h as i32).clamp(0, frame_h as i32);
    if x1 <= x0 || y1 <= y0 {
        return None;
    }
    Some((x0, y0, (x1 - x0) as u32, (y1 - y0) as u32))
}

/// Composite a premultiplied-BGRA [`SubtitleOverlay`] onto an RGBA8 frame in
/// place (`pass_draw_osd` hook shape, `video/out/gpu/video.c:3129`).
///
/// Per-pixel "over" with premultiplied source, integer math with rounding:
/// `out = src + dst * (255 - src_a) / 255`, applied to R/G/B and to alpha.
/// The overlay is clipped to the frame; fully outside is a no-op. Panics when
/// `frame_rgba.len() < frame_w * frame_h * 4` or the overlay bytes do not
/// match its bbox.
pub fn blend_bgra_over_rgba(
    frame_rgba: &mut [u8],
    frame_w: u32,
    frame_h: u32,
    overlay: &SubtitleOverlay,
) {
    assert!(
        frame_rgba.len() >= frame_w as usize * frame_h as usize * 4,
        "frame buffer {} < {}x{} RGBA",
        frame_rgba.len(),
        frame_w,
        frame_h
    );
    let bb = &overlay.bbox;
    assert_eq!(
        overlay.bgra.len(),
        bb.w as usize * bb.h as usize * 4,
        "overlay bytes {} != bbox {}x{} BGRA",
        overlay.bgra.len(),
        bb.w,
        bb.h
    );
    let frame_stride = frame_w as usize * 4;
    let ov_stride = bb.w as usize * 4;
    for orow in 0..bb.h as usize {
        let frow = bb.y as usize + orow;
        if frow >= frame_h as usize {
            break;
        }
        for ocol in 0..bb.w as usize {
            let fcol = bb.x as usize + ocol;
            if fcol >= frame_w as usize {
                break;
            }
            let s = &overlay.bgra[orow * ov_stride + ocol * 4..][..4];
            let d = &mut frame_rgba[frow * frame_stride + fcol * 4..][..4];
            let sa = s[3] as u32;
            if sa == 0 {
                continue; // transparent source: keep dst untouched
            }
            // BGRA source → RGBA frame channel mapping.
            let src = [s[2] as u32, s[1] as u32, s[0] as u32, sa];
            for c in 0..4 {
                let blended = src[c] * 255 + d[c] as u32 * (255 - sa);
                d[c] = ((blended + 127) / 255).min(255) as u8;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    //! Headless subtitle-plumbing tests: queue timing, `changed` gate, seek
    //! discard, overflow, and byte-level overlay compositing. No GPU, no
    //! libass — every test runs on synthetic data.

    use super::*;

    fn text_event(start: i64, end: i64, text: &str) -> SubtitleEvent {
        SubtitleEvent {
            start_pts_us: start,
            end_pts_us: end,
            kind: SubtitleEventKind::AssText(text.into()),
        }
    }

    fn renderer_with_text() -> NullSubtitleRenderer {
        let mut r = NullSubtitleRenderer::new();
        r.set_frame_size(64, 16);
        r.push_event(text_event(1_000, 2_000, "hello"));
        r
    }

    #[test]
    fn empty_outside_events() {
        let mut r = renderer_with_text();
        // Before the event.
        assert_eq!(r.render_at_pts(500), None);
        assert!(!r.changed(), "empty→empty is not a change");
        // After the event (end-exclusive).
        assert_eq!(r.render_at_pts(2_000), None);
        assert_eq!(r.render_at_pts(9_999), None);
        assert!(!r.changed(), "steady emptiness stays unchanged");
        // No events at all, and zero frame size, are both empty.
        let mut bare = NullSubtitleRenderer::new();
        bare.push_event(text_event(0, 100, "x"));
        assert_eq!(bare.render_at_pts(50), None, "no frame size: no overlay");
        let mut empty = NullSubtitleRenderer::new();
        empty.set_frame_size(64, 16);
        assert_eq!(empty.render_at_pts(50), None);
        assert!(!empty.changed());
    }

    #[test]
    fn non_empty_at_event_pts() {
        let mut r = renderer_with_text();
        let ov = r.render_at_pts(1_000).expect("event start is inclusive");
        assert!(r.changed(), "empty→shown is a change");
        assert_eq!(ov.pts_us, 1_000);
        assert_eq!(ov.duration_us, 1_000, "remaining time end - pts");
        // Bbox fits the frame and bytes match it.
        assert!(ov.bbox.x + ov.bbox.w <= 64);
        assert!(ov.bbox.y + ov.bbox.h <= 16);
        assert_eq!(ov.bgra.len(), ov.bbox.w as usize * ov.bbox.h as usize * 4);
        assert!(!ov.bgra.iter().all(|&b| b == 0), "placeholder is non-empty");
        // Mid-event renders too, with shrinking remaining duration.
        let mid = r.render_at_pts(1_500).expect("mid-event");
        assert_eq!(mid.duration_us, 500);
        assert_eq!(mid.bbox, ov.bbox, "same event, same geometry");
    }

    #[test]
    fn changed_gate_skips_reblit() {
        let mut r = renderer_with_text();
        let first = r.render_at_pts(1_200).expect("active");
        assert!(r.changed());
        // Same event, later PTS: identical bitmap, no change → skip upload.
        let second = r.render_at_pts(1_300).expect("still active");
        assert!(!r.changed(), "same event must not re-blit");
        assert_eq!(first.bgra, second.bgra);
        // Event end clears the screen: None + changed (compositor must clear).
        assert_eq!(r.render_at_pts(2_500), None);
        assert!(r.changed(), "shown→empty is a change");
        // Steady emptiness after the clear: no further work.
        assert_eq!(r.render_at_pts(2_600), None);
        assert!(!r.changed());
    }

    #[test]
    fn set_frame_size_forces_reblit() {
        let mut r = renderer_with_text();
        r.render_at_pts(1_200);
        r.render_at_pts(1_300);
        assert!(!r.changed());
        // Same size: no-op, gate stays shut.
        r.set_frame_size(64, 16);
        r.render_at_pts(1_400);
        assert!(!r.changed(), "same-size set must not force a re-blit");
        // Real change: gate opens even for the same event/PTS shape.
        r.set_frame_size(128, 32);
        let ov = r.render_at_pts(1_400).expect("active after resize");
        assert!(r.changed());
        assert!(ov.bbox.x + ov.bbox.w <= 128);
        assert!(ov.bbox.y + ov.bbox.h <= 32);
    }

    #[test]
    fn seek_discards_stale_and_forces_rerender() {
        let mut r = NullSubtitleRenderer::new();
        r.set_frame_size(64, 16);
        r.push_event(text_event(1_000, 2_000, "one"));
        r.push_event(text_event(5_000, 6_000, "two"));
        // Out-of-order push is still PTS-ordered internally.
        r.push_event(text_event(3_000, 4_000, "three"));

        let shown = r.render_at_pts(1_500).expect("event one");
        assert!(r.changed());
        // Repeat render: gate shut.
        r.render_at_pts(1_500);
        assert!(!r.changed());

        // Seek past event one: stale event dropped, gate forced open even
        // though the re-render shows nothing new yet.
        r.seek(5_500);
        assert_eq!(r.pending_len(), 1, "only event two survives");
        let two = r.render_at_pts(5_500).expect("event two");
        assert!(r.changed(), "seek forces re-render at the new PTS");
        assert_ne!(two.bgra, shown.bgra, "different event, different bitmap");

        // The dropped event never shows again (no stale subs linger).
        assert_eq!(r.render_at_pts(1_500), None);

        // Backward seek retains future events and forces a re-render.
        r.seek(0);
        assert_eq!(r.pending_len(), 1);
        r.render_at_pts(5_500);
        assert!(r.changed(), "backward seek re-renders too");
    }

    #[test]
    fn overflow_drops_oldest() {
        let mut r = NullSubtitleRenderer::with_capacity(3);
        r.set_frame_size(64, 16);
        for (i, text) in ["a", "b", "c", "d"].iter().enumerate() {
            let s = 1_000 * (i as i64 + 1);
            r.push_event(text_event(s, s + 500, text));
        }
        assert_eq!(r.pending_len(), 3);
        // Oldest ("a", start 1000) was dropped; newest retained.
        assert_eq!(r.render_at_pts(1_200), None, "dropped oldest shows nothing");
        assert!(r.render_at_pts(2_200).is_some());
        assert!(r.render_at_pts(4_200).is_some());
    }

    #[test]
    fn invalid_events_are_ignored() {
        let mut r = NullSubtitleRenderer::new();
        r.set_frame_size(64, 16);
        // Zero/negative duration.
        r.push_event(text_event(5_000, 5_000, "zero"));
        r.push_event(text_event(6_000, 5_000, "inverted"));
        // Bitmap with mismatched bytes / zero area.
        r.push_event(SubtitleEvent {
            start_pts_us: 7_000,
            end_pts_us: 8_000,
            kind: SubtitleEventKind::Bitmap(SubtitleBitmap {
                x: 0,
                y: 0,
                w: 2,
                h: 2,
                bgra: vec![0u8; 4], // needs 16
            }),
        });
        assert_eq!(r.pending_len(), 0);
        assert_eq!(r.render_at_pts(7_500), None);
    }

    #[test]
    fn bitmap_event_blits_directly() {
        let mut r = NullSubtitleRenderer::new();
        r.set_frame_size(8, 8);
        // 2x2 bitmap at (1,1): red, green, blue, white — opaque premultiplied.
        let bgra = vec![
            0, 0, 255, 255, 0, 255, 0, 255, // R, G
            255, 0, 0, 255, 255, 255, 255, 255, // B, W
        ];
        r.push_event(SubtitleEvent {
            start_pts_us: 1_000,
            end_pts_us: 2_000,
            kind: SubtitleEventKind::Bitmap(SubtitleBitmap {
                x: 1,
                y: 1,
                w: 2,
                h: 2,
                bgra: bgra.clone(),
            }),
        });
        let ov = r.render_at_pts(1_500).expect("bitmap active");
        assert_eq!(
            ov.bbox,
            SubtitleBbox {
                x: 1,
                y: 1,
                w: 2,
                h: 2
            },
            "fully inside: no clipping"
        );
        assert_eq!(ov.bgra, bgra, "bitmap bytes pass through unmodified");
        assert_eq!(ov.duration_us, 500);
    }

    #[test]
    fn bitmap_clipping() {
        let mut r = NullSubtitleRenderer::new();
        r.set_frame_size(4, 4);
        // 4x4 bitmap hanging off the bottom-right corner: only the top-left
        // 2x2 lands on the frame.
        let mut bgra = vec![0u8; 4 * 4 * 4];
        for (i, px) in bgra.chunks_exact_mut(4).enumerate() {
            px[0] = i as u8;
            px[3] = 0xFF;
        }
        r.push_event(SubtitleEvent {
            start_pts_us: 0,
            end_pts_us: 10_000,
            kind: SubtitleEventKind::Bitmap(SubtitleBitmap {
                x: 2,
                y: 2,
                w: 4,
                h: 4,
                bgra,
            }),
        });
        let ov = r.render_at_pts(100).expect("partially visible");
        assert_eq!(
            ov.bbox,
            SubtitleBbox {
                x: 2,
                y: 2,
                w: 2,
                h: 2
            }
        );
        // First visible pixel = source pixel (0,0) = bytes [0,0,0,255].
        assert_eq!(&ov.bgra[..4], &[0, 0, 0, 255]);
        // Fully off-frame bitmap shows nothing (but does not panic).
        let mut r2 = NullSubtitleRenderer::new();
        r2.set_frame_size(4, 4);
        r2.push_event(SubtitleEvent {
            start_pts_us: 0,
            end_pts_us: 10_000,
            kind: SubtitleEventKind::Bitmap(SubtitleBitmap {
                x: 100,
                y: 100,
                w: 2,
                h: 2,
                bgra: vec![9u8; 16],
            }),
        });
        assert_eq!(r2.render_at_pts(100), None);
    }

    #[test]
    fn blend_bgra_over_rgba_math() {
        // 2x2 opaque black RGBA frame.
        let mut frame = vec![0u8; 2 * 2 * 4];
        for px in frame.chunks_exact_mut(4) {
            px[3] = 0xFF;
        }
        // 1x1 half-alpha premultiplied red at top-left: BGRA [0,0,128,128].
        let ov = SubtitleOverlay {
            bgra: vec![0, 0, 128, 128],
            bbox: SubtitleBbox {
                x: 0,
                y: 0,
                w: 1,
                h: 1,
            },
            pts_us: 0,
            duration_us: 100,
        };
        blend_bgra_over_rgba(&mut frame, 2, 2, &ov);
        // R: (128*255 + 0*127 + 127)/255 = 128; A: (128*255 + 255*127 + 127)/255 = 255.
        assert_eq!(&frame[..4], &[128, 0, 0, 255]);
        // Untouched pixels keep their values.
        assert_eq!(&frame[4..8], &[0, 0, 0, 255]);

        // Fully opaque source overwrites; fully transparent is a no-op.
        let mut frame2 = vec![10u8; 1 * 1 * 4];
        let solid = SubtitleOverlay {
            bgra: vec![30, 20, 10, 255], // BGRA → RGBA (10,20,30)
            bbox: SubtitleBbox {
                x: 0,
                y: 0,
                w: 1,
                h: 1,
            },
            pts_us: 0,
            duration_us: 100,
        };
        blend_bgra_over_rgba(&mut frame2, 1, 1, &solid);
        assert_eq!(&frame2[..], &[10, 20, 30, 255]);
        let clear = SubtitleOverlay {
            bgra: vec![200, 200, 200, 0],
            bbox: SubtitleBbox {
                x: 0,
                y: 0,
                w: 1,
                h: 1,
            },
            pts_us: 0,
            duration_us: 100,
        };
        blend_bgra_over_rgba(&mut frame2, 1, 1, &clear);
        assert_eq!(&frame2[..], &[10, 20, 30, 255], "alpha 0 keeps dst");

        // Overlay hanging off the frame edge clips instead of panicking.
        let mut frame3 = vec![0u8; 2 * 2 * 4];
        let hang = SubtitleOverlay {
            bgra: vec![0, 0, 255, 255, 0, 0, 255, 255],
            bbox: SubtitleBbox {
                x: 1,
                y: 1,
                w: 2,
                h: 1,
            },
            pts_us: 0,
            duration_us: 100,
        };
        blend_bgra_over_rgba(&mut frame3, 2, 2, &hang);
        // Only frame pixel (1,1) blended → opaque red over transparent black.
        assert_eq!(&frame3[12..16], &[255, 0, 0, 255]);
        assert_eq!(&frame3[..12], &[0u8; 12]);
    }

    #[test]
    fn abutting_events_flip_changed() {
        let mut r = NullSubtitleRenderer::new();
        r.set_frame_size(64, 16);
        r.push_event(text_event(1_000, 2_000, "first"));
        r.push_event(text_event(2_000, 3_000, "second"));
        let a = r.render_at_pts(1_999).expect("first");
        let b = r.render_at_pts(2_000).expect("second");
        assert!(r.changed(), "event boundary re-blits");
        assert_ne!(a.bgra, b.bgra, "content tint differs per event");
    }
}
