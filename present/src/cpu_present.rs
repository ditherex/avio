//! Tier-3 CPU presenter: `softbuffer` Context/Surface from the borrowed raw pair.
//!
//! This module compiles only behind the `cpu-present` feature (off by
//! default, so stub builds never link `softbuffer`). It owns the OS-side
//! CPU present objects on the render thread — the same single-owner rule
//! as every other presentation object (`ffi/src/playback.rs` threading
//! model): created when the embedder lends the window in Mode B, torn down
//! on the render thread before the window borrow ends.
//!
//! # Mode-B borrow rule
//!
//! The harness owns the window; the engine borrows the raw pair
//! (`docs/24-dual-mode-design.md` §3). [`BorrowedWindow`][crate::BorrowedWindow]
//! is `Copy` plain data (no borrow tied to the toolkit window), so the
//! softbuffer `Context`/`Surface` built from it carry no toolkit lifetime —
//! but the *caller* must still keep the OS window alive while the
//! presenter exists, exactly like the GPU swapchain objects.
//!
//! # v1 scope
//!
//! * Full-frame [`present`][softbuffer::Buffer::present] only. Damage
//!   tracking is a documented non-goal: video changes every pixel every
//!   frame, so `present_with_damage` buys nothing until subtitle/OSD
//!   compositing arrives (`docs/10-subtitle-design.md`). [`DamageRect`]
//!   math lives in [`crate::cpu`] and is tested headlessly.
//! * Buffer age is ignored for the same reason (proposal §1b).
//! * Resize is embedder-driven via [`CpuPresenter::resize`]: the engine
//!   never detects resizes passively.
//!
//! # Colour honesty
//!
//! Frames convert through [`crate::cpu`] (integer BT.601 limited-range SDR,
//! P010 truncated to 8-bit, HDR metadata ignored). This is a labelled CPU
//! fallback with SDR-approximation colour — never GPU-equivalent output.
//!
//! # No on-screen present in this VM
//!
//! `Context` creation needs a real OS window/display, which this VM has
//! none of. Construction tests below are therefore headless-SKIP-clean:
//! they pass whether creation succeeds (drop immediately, never present)
//! or fails (log and pass). Only the fail-closed validation (zero size,
//! buffer mismatch) asserts deterministically here. Visible-window pixels
//! stay box-gated per the proposal §5 items 6–8.

// Tier-3 hook (post-tier1-wiring): `render_frame` in `ffi/src/playback.rs`
// (owned by agent/tier1-wiring this wave) will gain the Tier-3 dispatch
// branch that calls `CpuPresenter::present_nv12` / `present_p010` with the
// already-materialised Tier-3 `CpuFrame`'s planes (`planes[i].as_slice()`,
// `strides`, `width`, `height`) when the session has no GPU pipeline
// attached. That branch, the tier probe, and the transition warning live in
// `ffi/` — this module exposes the present-side entry points only. No new
// `engine_*` externs: the C boundary keeps seeing raw window handles plus
// the inner size, exactly as today.

use std::num::NonZeroU32;

use raw_window_handle::{
    DisplayHandle, HandleError, HasDisplayHandle, HasWindowHandle, WindowHandle,
};

use crate::cpu::{convert_nv12_to_xrgb, convert_p010_to_xrgb, full_frame_damage, DamageRect};
use crate::{BorrowedWindow, PresentError};

// ── Raw-pair adapters ─────────────────────────────────────────────────────
// `BorrowedWindow` already carries the Mode-B raw pair; expose it through
// the `raw-window-handle` borrow traits so `softbuffer` can consume the
// existing plumbing with no new handle type and no toolkit dependency.

impl HasDisplayHandle for BorrowedWindow {
    fn display_handle(&self) -> Result<DisplayHandle<'_>, HandleError> {
        // SAFETY: the raw handle is plain `Copy` data owned by `self`; the
        // borrowed handle cannot outlive `&self`.
        Ok(unsafe { DisplayHandle::borrow_raw(self.display_handle()) })
    }
}

impl HasWindowHandle for BorrowedWindow {
    fn window_handle(&self) -> Result<WindowHandle<'_>, HandleError> {
        // SAFETY: same borrow as above.
        Ok(unsafe { WindowHandle::borrow_raw(self.window_handle()) })
    }
}

/// Tier-3 CPU presenter: owns a `softbuffer` context + surface bound to a
/// borrowed Mode-B window, and presents converted CPU frames into it.
///
/// One presenter per borrowed window. The OS window must outlive the
/// presenter. All methods run on the render thread (the single owner of
/// all presentation); `CpuPresenter` is `Send` but not `Sync`, matching the
/// single-thread ownership rule.
pub struct CpuPresenter {
    context: softbuffer::Context<BorrowedWindow>,
    surface: softbuffer::Surface<BorrowedWindow, BorrowedWindow>,
    width: u32,
    height: u32,
}

// `softbuffer` objects are render-thread-owned; allow moving the presenter
// to that thread, but never sharing it.
unsafe impl Send for CpuPresenter {}

impl CpuPresenter {
    /// Build a CPU presenter for a borrowed window.
    ///
    /// Fails closed on zero-size windows (before touching `softbuffer`) and
    /// propagates context/surface/resize errors with the backend message.
    /// Needs a real OS window/display — headless environments get an error,
    /// never a panic (see the `catch_unwind` note below).
    pub fn new(window: &BorrowedWindow) -> Result<Self, PresentError> {
        let (width, height) = Self::checked_size(window.width(), window.height())?;
        // `catch_unwind`: measured upstream wart (2026-10, softbuffer 0.4.8
        // + x11rb 0.13.2 with `dl-libxcb`): the X11 backend spawns its own
        // XCB connection at context creation (`backends/x11.rs`: "spawning
        // our own"), and x11rb `panic!`s when `libxcb.so.1` cannot be
        // dlopened (`xcb_ffi/raw_ffi/ffi.rs:73`) instead of returning an
        // error. On a display-less machine that panic would escape this
        // constructor. The closure captures only `Copy` plain data
        // (`BorrowedWindow`, two `NonZeroU32`), publishes nothing until it
        // returns `Ok`, and our own validation already ran above — so
        // catching a backend-setup panic here and reporting it as a
        // fail-closed error loses no state and keeps the constructor
        // never-panics contract. Post-construction calls (`buffer_mut`,
        // `present`, `resize`) return `SoftBufferError`s per the softbuffer
        // API and are not wrapped.
        let copied = *window;
        let build = std::panic::catch_unwind(move || {
            let context = softbuffer::Context::new(copied)
                .map_err(|e| PresentError::Present(format!("Tier-3 softbuffer context: {e}")))?;
            let surface = softbuffer::Surface::new(&context, copied)
                .map_err(|e| PresentError::Present(format!("Tier-3 softbuffer surface: {e}")))?;
            let mut presenter = Self {
                context,
                surface,
                width: 0,
                height: 0,
            };
            presenter.resize_inner(width, height)?;
            Ok::<Self, PresentError>(presenter)
        });
        match build {
            Ok(inner) => inner,
            Err(_) => Err(PresentError::Present(
                "Tier-3 softbuffer backend panicked during setup (most likely a \
                 missing X11/Wayland client library, e.g. libxcb, on a display-less \
                 machine); cannot present here"
                    .into(),
            )),
        }
    }

    /// Current surface size in pixels.
    pub fn dimensions(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    /// Drive a resize from the embedder's new inner size.
    ///
    /// No-op when the size is unchanged. Fails closed on zero sizes.
    pub fn resize(&mut self, width: u32, height: u32) -> Result<(), PresentError> {
        let (width, height) = Self::checked_size(width, height)?;
        if (width.get(), height.get()) == (self.width, self.height) {
            return Ok(());
        }
        self.resize_inner(width, height)
    }

    /// Present an already-packed XRGB8888 frame (`0x00RRGGBB` per pixel,
    /// row-major, top-left first — see [`crate::cpu`]).
    ///
    /// The frame must match the current surface size exactly; mismatches
    /// fail closed (resize first via [`resize`][Self::resize]). Always a
    /// full-frame present in v1 — damage tracking is a documented non-goal.
    pub fn present_xrgb(
        &mut self,
        pixels: &[u32],
        width: u32,
        height: u32,
    ) -> Result<(), PresentError> {
        if (width, height) != (self.width, self.height) {
            return Err(PresentError::Present(format!(
                "Tier-3 frame {width}x{height} does not match surface {}x{} (resize first)",
                self.width, self.height,
            )));
        }
        let expected = width as usize * height as usize;
        if pixels.len() != expected {
            return Err(PresentError::InvalidFrame(format!(
                "Tier-3 XRGB frame holds {} pixels, expected {expected}",
                pixels.len(),
            )));
        }
        let mut buffer = self
            .surface
            .buffer_mut()
            .map_err(|e| PresentError::Present(format!("Tier-3 buffer_mut: {e}")))?;
        if buffer.len() != pixels.len() {
            return Err(PresentError::Present(format!(
                "Tier-3 backend buffer holds {} pixels, expected {}",
                buffer.len(),
                pixels.len(),
            )));
        }
        buffer.copy_from_slice(pixels);
        buffer
            .present()
            .map_err(|e| PresentError::Present(format!("Tier-3 present: {e}")))?;
        Ok(())
    }

    /// Convert NV12 planes + strides to XRGB8888 and present (full frame).
    ///
    /// Thin adapter over [`convert_nv12_to_xrgb`][crate::cpu::convert_nv12_to_xrgb]:
    /// the future Tier-3 dispatch passes the `CpuFrame` planes here.
    pub fn present_nv12(
        &mut self,
        y_plane: &[u8],
        y_stride: usize,
        uv_plane: &[u8],
        uv_stride: usize,
        width: u32,
        height: u32,
    ) -> Result<(), PresentError> {
        let pixels = convert_nv12_to_xrgb(y_plane, y_stride, uv_plane, uv_stride, width, height)?;
        self.present_xrgb(&pixels, width, height)
    }

    /// Convert P010 planes + strides to XRGB8888 and present (full frame).
    ///
    /// Same shape as [`present_nv12`][Self::present_nv12]; 10-bit input is
    /// SDR-approximated per [`crate::cpu`].
    pub fn present_p010(
        &mut self,
        y_plane: &[u8],
        y_stride: usize,
        uv_plane: &[u8],
        uv_stride: usize,
        width: u32,
        height: u32,
    ) -> Result<(), PresentError> {
        let pixels = convert_p010_to_xrgb(y_plane, y_stride, uv_plane, uv_stride, width, height)?;
        self.present_xrgb(&pixels, width, height)
    }

    /// The v1 full-frame damage rect for the current surface size.
    ///
    /// Informational in v1 (presents are always full-frame); kept beside
    /// the presenter so the future damage-aware path has one place to ask.
    /// Pure math — no `softbuffer` link needed by callers.
    pub fn full_frame_damage(&self) -> Result<DamageRect, PresentError> {
        full_frame_damage(self.width, self.height)
    }

    /// Convert a [`DamageRect`] into the `softbuffer` damage type.
    ///
    /// Returns `None` when the rect does not fit the current surface (fail
    /// closed — never hand the backend an overflowing rect) or has a zero
    /// size (`softbuffer::Rect` carries `NonZeroU32` sizes).
    pub fn to_softbuffer_rect(&self, rect: DamageRect) -> Option<softbuffer::Rect> {
        if !rect.fits_inside(self.width, self.height) {
            return None;
        }
        Some(softbuffer::Rect {
            x: rect.x,
            y: rect.y,
            width: NonZeroU32::new(rect.width)?,
            height: NonZeroU32::new(rect.height)?,
        })
    }

    fn checked_size(width: u32, height: u32) -> Result<(NonZeroU32, NonZeroU32), PresentError> {
        match (NonZeroU32::new(width), NonZeroU32::new(height)) {
            (Some(w), Some(h)) => Ok((w, h)),
            _ => Err(PresentError::InvalidFrame(format!(
                "Tier-3 surface size must be non-zero, got {width}x{height}"
            ))),
        }
    }

    fn resize_inner(&mut self, width: NonZeroU32, height: NonZeroU32) -> Result<(), PresentError> {
        self.surface
            .resize(width, height)
            .map_err(|e| PresentError::Present(format!("Tier-3 surface resize: {e}")))?;
        self.width = width.get();
        self.height = height.get();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use raw_window_handle::{
        RawDisplayHandle, RawWindowHandle, XlibDisplayHandle, XlibWindowHandle,
    };

    fn headless_window(width: u32, height: u32) -> BorrowedWindow {
        BorrowedWindow::new(
            RawDisplayHandle::Xlib(XlibDisplayHandle::new(None, 0)),
            RawWindowHandle::Xlib(XlibWindowHandle::new(1)),
            width,
            height,
        )
    }

    #[test]
    fn zero_size_window_fails_closed_without_touching_softbuffer() {
        // Deterministic in every environment: validation runs before any
        // `softbuffer` call.
        assert!(CpuPresenter::new(&headless_window(0, 720)).is_err());
        assert!(CpuPresenter::new(&headless_window(1280, 0)).is_err());
        assert!(CpuPresenter::new(&headless_window(0, 0)).is_err());
    }

    #[test]
    fn context_creation_is_headless_skip_clean() {
        // This VM has no display: creation is expected to fail. If it ever
        // succeeds (display present), drop immediately — tests never
        // present on screen. Either outcome passes; neither panics.
        match CpuPresenter::new(&headless_window(320, 240)) {
            Ok(presenter) => {
                eprintln!(
                    "SKIP-NOTE: softbuffer context created headlessly; dropped without presenting"
                );
                assert_eq!(presenter.dimensions(), (320, 240));
            }
            Err(e) => {
                eprintln!("SKIP-NOTE: no display for softbuffer context ({e}); box-gated path stays box-gated");
            }
        }
    }

    #[test]
    fn damage_rect_conversion_is_overflow_closed() {
        // Pure conversion behaviour without a window: build the rects
        // against a known size via `fits_inside` + field mapping.
        let full = full_frame_damage(640, 480).expect("valid size");
        assert!(full.fits_inside(640, 480));
        let sb = softbuffer::Rect {
            x: full.x,
            y: full.y,
            width: NonZeroU32::new(full.width).expect("non-zero"),
            height: NonZeroU32::new(full.height).expect("non-zero"),
        };
        assert_eq!(
            (sb.x, sb.y, sb.width.get(), sb.height.get()),
            (0, 0, 640, 480)
        );

        let over = DamageRect {
            x: 600,
            y: 400,
            width: 100,
            height: 100,
        };
        assert!(!over.fits_inside(640, 480));
    }

    #[test]
    fn to_softbuffer_rect_rejects_non_fitting_rects() {
        // `to_softbuffer_rect` needs a presenter; attempt construction and
        // skip-clean when headless, assert conversion when a display exists.
        let mut ok_case = false;
        if let Ok(presenter) = CpuPresenter::new(&headless_window(640, 480)) {
            let full = presenter.full_frame_damage().expect("surface sized");
            assert!(presenter.to_softbuffer_rect(full).is_some());
            let over = DamageRect {
                x: 600,
                y: 400,
                width: 100,
                height: 100,
            };
            assert!(presenter.to_softbuffer_rect(over).is_none());
            ok_case = true;
        }
        eprintln!(
            "SKIP-NOTE: to_softbuffer_rect on-window {}",
            if ok_case {
                "asserted"
            } else {
                "skipped (no display)"
            }
        );
    }
}
