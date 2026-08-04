//! Metal device and command queue wrapper.

use crate::GpuMetalError;

/// An active Metal device + command queue.
pub struct MetalDevice {
    _private: (),
}

impl MetalDevice {
    /// Select the default `MTLDevice` (usually the discrete GPU on Mac Pro,
    /// integrated on MacBook).
    ///
    /// When `native_device` is `Some(ptr)`, `ptr` is treated as an
    /// `id<MTLDevice>` that this engine retains and shares.
    pub fn create(native_device: Option<*mut std::ffi::c_void>) -> Result<Self, GpuMetalError> {
        let _ = native_device;
        #[cfg(not(feature = "metal"))]
        return Err(GpuMetalError::NotBuilt);
        #[cfg(all(feature = "metal", target_os = "macos"))]
        {
            // TODO(Phase 3): MTLCreateSystemDefaultDevice(), wrap or retain existing.
            Err(GpuMetalError::Metal("not yet implemented".into()))
        }
        #[cfg(all(feature = "metal", not(target_os = "macos")))]
        {
            Err(GpuMetalError::NoDevice)
        }
    }
}

unsafe impl Send for MetalDevice {}
unsafe impl Sync for MetalDevice {}
