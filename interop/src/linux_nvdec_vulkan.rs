//! Linux: NVDEC decode surface → Vulkan via CUDA↔Vulkan external memory (fast path).
//!
//! # Import path
//!
//! 1. The NVDEC decoder exposes a `CUdeviceptr` for each decoded surface.
//! 2. Use `VK_NV_external_memory_capabilities` + `VK_NV_external_memory` (or
//!    the `KHR` equivalents on newer drivers) to import the CUDA device pointer
//!    directly as a `VkDeviceMemory` — no DMA-BUF hop required.
//!
//! This path is optional: when unavailable, fall back to DMA-BUF via
//! [`super::linux_vaapi_vulkan`].
//!
//! # References (to be filled in from mpv source)
//!
//! * mpv: `video/out/vulkan/utils.c` — cuda interop helpers
//! * CUDA-Vulkan interop spec: `VK_KHR_external_memory` + cudaExternalMemoryHandleType

use crate::InteropError;
use engine_decode::hw_frame::{HwFrame, HwSurfaceHandle};
use engine_gpu_vulkan::VulkanDevice;

/// Import an NVDEC surface into Vulkan via CUDA external memory (zero-copy).
pub fn import_nvdec_to_vulkan(
    frame: &HwFrame,
    device: &VulkanDevice,
) -> Result<engine_gpu_vulkan::VulkanFrame, InteropError> {
    let HwSurfaceHandle::Nvdec { cu_device_ptr } = &frame.handle else {
        return Err(InteropError::SurfaceTypeMismatch {
            expected: "nvdec".into(),
            got: format!("{:?}", frame.handle),
        });
    };

    tracing::debug!(
        cu_device_ptr,
        "importing NVDEC surface into Vulkan via CUDA ext memory"
    );

    // ── Step 1: cuMemGetHandleForAddressRange (CUDA 11.1+) ────────────────
    // TODO(Phase 5 / NVDEC fast path):
    //   cuMemGetHandleForAddressRange → HANDLE (Windows) or fd (Linux POSIX fd)
    //   VkImportMemoryFdInfoKHR / VkImportMemoryWin32HandleInfoKHR

    let _ = (cu_device_ptr, device);

    Err(InteropError::NotBuilt(
        "linux_nvdec_vulkan not yet implemented".into(),
    ))
}
