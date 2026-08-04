//! macOS: VideoToolbox `CVPixelBufferRef` → `IOSurfaceRef` → `MTLTexture` (zero-copy).
//!
//! # Import path
//!
//! 1. `CVPixelBufferGetIOSurface` extracts the underlying `IOSurfaceRef` from
//!    the `CVPixelBufferRef` that VideoToolbox produces — no copy.
//! 2. `[MTLDevice newTextureWithDescriptor:iosurface:plane:]` wraps the
//!    `IOSurfaceRef` directly as an `id<MTLTexture>` — still no copy.
//!
//! This is the cleanest interop story of the three platforms. The same IOSurface
//! can be shared between the engine and the UI compositor without any
//! synchronisation primitive beyond a simple Metal semaphore.
//!
//! # References (to be filled in from mpv source)
//!
//! * mpv: `video/decode/vt.c` — VideoToolbox session setup
//! * mpv: `video/out/metal/video_layer.m` — IOSurface → MTLTexture path
//! * Apple: `CVPixelBufferGetIOSurface` docs
//! * Apple: `MTLDevice newTextureWithDescriptor:iosurface:plane:` docs

use crate::InteropError;
use engine_decode::hw_frame::{HwFrame, HwSurfaceHandle};
use engine_gpu_metal::MetalDevice;

/// Wrap a VideoToolbox `CVPixelBuffer` as a `MTLTexture` (zero-copy).
///
/// # Safety
///
/// `cv_pixel_buffer` must be a valid, retained `CVPixelBufferRef`.
/// The returned [`MetalFrame`] holds a Metal retain on the resulting texture
/// for as long as it lives; the original `HwFrame` must outlive it.
pub fn import_videotoolbox_to_metal(
    frame: &HwFrame,
    device: &MetalDevice,
) -> Result<engine_gpu_metal::MetalFrame, InteropError> {
    let HwSurfaceHandle::VideoToolbox { cv_pixel_buffer } = &frame.handle else {
        return Err(InteropError::SurfaceTypeMismatch {
            expected: "videotoolbox".into(),
            got: "other".into(),
        });
    };

    tracing::debug!("importing VideoToolbox CVPixelBuffer → IOSurface → MTLTexture");

    // ── Step 1: CVPixelBufferGetIOSurface ─────────────────────────────────
    // TODO(Phase 3):
    //   let io_surface = CVPixelBufferGetIOSurface(*cv_pixel_buffer);
    //   assert!(!io_surface.is_null(), "CVPixelBuffer has no IOSurface backing");

    // ── Step 2: MTLDevice newTextureWithDescriptor:iosurface:plane: ────────
    // TODO(Phase 3):
    //   let descriptor = MTLTextureDescriptor::new();
    //   descriptor.setPixelFormat_(MTLPixelFormatBGRA8Unorm);
    //   descriptor.setWidth_(frame.width as usize);
    //   descriptor.setHeight_(frame.height as usize);
    //   let texture = device.newTextureWithDescriptor_iosurface_plane_(descriptor, io_surface, 0);
    //   Return MetalFrame { mtl_texture: texture as *mut _, ... }

    let _ = (cv_pixel_buffer, device);

    Err(InteropError::NotBuilt(
        "macos_videotoolbox_metal not yet implemented".into(),
    ))
}
