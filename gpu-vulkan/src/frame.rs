//! A processed video frame as a `VkImage` — the zero-copy output handed to the
//! UI compositor via the C ABI.
//!
//! A `VulkanFrame` is produced by the interop layer (`engine-interop`) after
//! importing a decoder surface (e.g. VAAPI DMA-BUF) into Vulkan.  The
//! engine-ffi crate wraps it in an opaque `EngineFrame` and hands the
//! `VkImage` handle to the consumer.

/// A GPU-side frame backed by a `VkImage`.
///
/// In a Vulkan build the fields hold live `ash` handles.  In a non-Vulkan
/// build the struct is a zero-sized placeholder.
pub struct VulkanFrame {
    #[cfg(feature = "vulkan")]
    pub(crate) inner: VulkanFrameInner,
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
    /// `VkFormat` value.
    pub format: u32,
}

#[cfg(feature = "vulkan")]
pub(crate) struct VulkanFrameInner {
    /// Borrowed reference to the logical device (needed for cleanup).
    pub device: ash::Device,
    /// The imported image handle. Consumers receive this through `engine_frame_native_handle`.
    pub image: ash::vk::Image,
    /// Device memory bound to `image` via `VkImportMemoryFdInfoKHR`.
    /// None when the frame is backed by a swapchain image (not owned by us).
    pub memory: Option<ash::vk::DeviceMemory>,
    /// The DMA-BUF file descriptor that backs the memory (Linux).
    ///
    /// We **close** this fd when the frame is dropped: once the Vulkan memory
    /// object is created with `VK_EXTERNAL_MEMORY_HANDLE_TYPE_DMA_BUF_BIT_EXT`
    /// the kernel increments the reference count on the underlying GEM BO, so
    /// our fd is no longer needed.
    #[cfg(unix)]
    pub dma_buf_fd: Option<std::os::unix::io::OwnedFd>,
    /// The NT handle that backs the memory (Windows).
    ///
    /// Used with `VK_EXTERNAL_MEMORY_HANDLE_TYPE_OPAQUE_WIN32_BIT_KHR` /
    /// `VK_EXTERNAL_MEMORY_HANDLE_TYPE_D3D11_BIT_KHR`. Closed on drop once the
    /// Vulkan memory object owns the backing allocation.
    #[cfg(windows)]
    pub win32_handle: Option<std::os::windows::io::OwnedHandle>,
    /// Image layout at the time the frame is handed to the consumer.
    pub layout: ash::vk::ImageLayout,
    /// Semaphore the consumer must wait on before sampling.
    /// `None` = no synchronisation needed (frame is already in final layout).
    pub wait_semaphore: Option<ash::vk::Semaphore>,
    /// Semaphore the consumer must signal when compositing is done.
    /// `None` = engine does not need notification.
    pub signal_semaphore: Option<ash::vk::Semaphore>,
}

impl VulkanFrame {
    /// Construct a `VulkanFrame` from an external-memory import.
    ///
    /// Called by the `engine-interop` crate after a successful
    /// `vkBindImageMemory2` import sequence. On Linux the handle is a DMA-BUF
    /// file descriptor; on Windows it is an NT handle (the D3D11VA/Vulkan
    /// interop path).
    #[cfg(feature = "vulkan")]
    pub fn new_dma_buf_import(
        device: ash::Device,
        image: ash::vk::Image,
        memory: ash::vk::DeviceMemory,
        #[cfg(unix)]
        handle: std::os::unix::io::OwnedFd,
        #[cfg(windows)]
        handle: std::os::windows::io::OwnedHandle,
        width: u32,
        height: u32,
        format: ash::vk::Format,
    ) -> Self {
        Self {
            inner: VulkanFrameInner {
                device,
                image,
                memory: Some(memory),
                #[cfg(unix)]
                dma_buf_fd: Some(handle),
                #[cfg(windows)]
                win32_handle: Some(handle),
                layout: ash::vk::ImageLayout::UNDEFINED,
                wait_semaphore: None,
                signal_semaphore: None,
            },
            width,
            height,
            format: format.as_raw() as u32,
        }
    }

    /// Raw `VkImage` handle (as a `u64` non-dispatchable handle).
    ///
    /// This is the value the consumer receives through `engine_frame_native_handle`.
    #[cfg(feature = "vulkan")]
    pub fn vk_image_handle(&self) -> u64 {
        use ash::vk::Handle;
        self.inner.image.as_raw()
    }

    /// Typed `ash::vk::Image` handle — used internally by the presenter's blit path.
    #[cfg(feature = "vulkan")]
    pub fn vk_image(&self) -> ash::vk::Image {
        self.inner.image
    }

    /// `VkImageLayout` for the image when handed to the consumer.
    #[cfg(feature = "vulkan")]
    pub fn layout(&self) -> ash::vk::ImageLayout {
        self.inner.layout
    }

    /// The semaphore the consumer must wait on, if any.
    #[cfg(feature = "vulkan")]
    pub fn wait_semaphore(&self) -> Option<ash::vk::Semaphore> {
        self.inner.wait_semaphore
    }

    /// Placeholder constructor used when the `vulkan` feature is not enabled.
    #[cfg(not(feature = "vulkan"))]
    pub fn new_stub() -> Self {
        Self { width: 0, height: 0, format: 0 }
    }
}

impl Drop for VulkanFrame {
    fn drop(&mut self) {
        #[cfg(feature = "vulkan")]
        // SAFETY: We own all of these handles (they were created specifically
        // for this frame).  `device_wait_idle` is not called here because the
        // frame must only be dropped after the consumer has finished GPU work
        // (signalled via `signal_semaphore`).
        unsafe {
            let d = &self.inner.device;

            if let Some(sem) = self.inner.wait_semaphore.take() {
                d.destroy_semaphore(sem, None);
            }
            if let Some(sem) = self.inner.signal_semaphore.take() {
                d.destroy_semaphore(sem, None);
            }
            if let Some(mem) = self.inner.memory.take() {
                d.free_memory(mem, None);
            }
            // Image is destroyed after its memory (spec §12.7).
            d.destroy_image(self.inner.image, None);

            // DMA-BUF fd is closed by OwnedFd's Drop, so we do not need to
            // close it explicitly here.
        }
    }
}

unsafe impl Send for VulkanFrame {}
unsafe impl Sync for VulkanFrame {}
