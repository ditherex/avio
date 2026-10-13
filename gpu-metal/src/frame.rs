//! A processed frame as a `MTLTexture` handle.

/// A GPU-side frame backed by a `MTLTexture`.
///
/// The texture is retained by the engine until `engine_release_frame` is called.
pub struct MetalFrame {
    /// Raw `id<MTLTexture>` pointer (retained).
    pub mtl_texture: *mut std::ffi::c_void,
    /// Frame width in pixels.
    pub width: u32,
    /// Frame height in pixels.
    pub height: u32,
    /// `MTLPixelFormat` value.
    pub pixel_format: u64,
}

unsafe impl Send for MetalFrame {}
unsafe impl Sync for MetalFrame {}
