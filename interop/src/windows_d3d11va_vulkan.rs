//! Windows: D3D11VA decode surface → Vulkan via NT shared handle.
//!
//! # Import path
//!
//! 1. Call `IDXGIResource1::CreateSharedHandle` on the `ID3D11Texture2D` to
//!    get an NT shared handle (`HANDLE`).
//! 2. Import that handle into Vulkan via `VK_KHR_external_memory_win32` +
//!    `VkImportMemoryWin32HandleInfoKHR`.
//!
//! Use this path when the consumer's compositor uses Vulkan on Windows but the
//! decoder is D3D11VA (e.g. hardware without D3D12 support, or for consistency
//! with the Linux Vulkan path).
//!
//! # References (to be filled in from mpv source)
//!
//! * mpv: `video/out/vulkan/utils_win32.c`
//! * Vulkan spec: `VK_KHR_external_memory_win32`

use crate::InteropError;
use engine_decode::hw_frame::{HwFrame, HwSurfaceHandle};
use engine_gpu_vulkan::VulkanDevice;

/// Import a D3D11VA surface into Vulkan via NT shared handle (zero-copy).
pub fn import_d3d11va_to_vulkan(
    frame: &HwFrame,
    device: &VulkanDevice,
) -> Result<engine_gpu_vulkan::VulkanFrame, InteropError> {
    let HwSurfaceHandle::D3d11va {
        texture_ptr,
        subresource,
    } = &frame.handle
    else {
        return Err(InteropError::SurfaceTypeMismatch {
            expected: "d3d11va".into(),
            got: "other".into(),
        });
    };

    tracing::debug!(
        subresource,
        "importing D3D11VA surface into Vulkan via NT shared handle"
    );

    // ── Step 1: IDXGIResource1::CreateSharedHandle ────────────────────────
    // TODO(Phase 4):
    //   resource1.CreateSharedHandle(
    //       None, GENERIC_ALL, None) → HANDLE

    // ── Step 2: VkImportMemoryWin32HandleInfoKHR ──────────────────────────
    // TODO(Phase 4):
    //   VkMemoryDedicatedAllocateInfo + VkImportMemoryWin32HandleInfoKHR
    //   { handleType: VK_EXTERNAL_MEMORY_HANDLE_TYPE_D3D11_TEXTURE_BIT_KMT, handle }

    let _ = (texture_ptr, subresource, device);

    Err(InteropError::NotBuilt(
        "windows_d3d11va_vulkan not yet implemented".into(),
    ))
}
