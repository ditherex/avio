use std::any::Any;
use std::sync::Arc;

use playback_core::{
    DecodeDevice, Error, PixelFormat, Renderer, RendererFactory, Result, VideoData, VideoFormat,
    VideoFrame,
};
use windows::Win32::Graphics::Direct3D::{
    D3D_DRIVER_TYPE, D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP, D3D_FEATURE_LEVEL_11_0,
};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAP_READ,
    D3D11_MAPPED_SUBRESOURCE, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING,
    D3D11CreateDeviceAndSwapChain, ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_UNKNOWN, DXGI_MODE_DESC, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    DXGI_MWA_NO_ALT_ENTER, DXGI_PRESENT, DXGI_SWAP_CHAIN_DESC, DXGI_SWAP_CHAIN_FLAG,
    DXGI_SWAP_EFFECT_DISCARD, DXGI_USAGE_RENDER_TARGET_OUTPUT, IDXGIAdapter, IDXGIDevice,
    IDXGIFactory, IDXGISwapChain,
};
use windows::core::Interface;
use windows_device::{DecodeDevice as NativeDevice, Surface};

use crate::backend;
use crate::processor::{Processor, hardware_device};
use windows_surface::{Image, Window, blank, supported_size};

#[derive(Clone, Copy)]
enum Driver {
    HardwareOrWarp,
    Warp,
}

enum OpenDevice<'a> {
    Standalone(Driver),
    Shared(&'a NativeDevice, VideoFormat),
}

/// Creates a resizable Win32 video renderer using D3D11 feature level 11_0.
pub struct VideoFactory {
    width: u32,
    height: u32,
    title: String,
    driver: Driver,
}

impl VideoFactory {
    /// Configure each window to use hardware D3D11 with WARP as a fallback.
    pub fn new(width: u32, height: u32, title: impl Into<String>) -> Self {
        Self {
            width,
            height,
            title: title.into(),
            driver: Driver::HardwareOrWarp,
        }
    }

    /// Configure each window to use WARP software rendering.
    pub fn warp(width: u32, height: u32, title: impl Into<String>) -> Self {
        Self {
            driver: Driver::Warp,
            ..Self::new(width, height, title)
        }
    }
}

impl RendererFactory for VideoFactory {
    fn id(&self) -> &str {
        "windows.d3d11"
    }

    fn supports(&self, format: &VideoFormat) -> bool {
        supported_size(format.width, format.height)
            && matches!(
                format.pixel_format,
                PixelFormat::Bgra8 | PixelFormat::Rgba8 | PixelFormat::Yuv420p | PixelFormat::Nv12
            )
    }

    fn create(&self, format: &VideoFormat) -> Result<Box<dyn Renderer>> {
        if !self.supports(format) {
            return Err(Error::Unsupported("D3D11 video format".into()));
        }
        Ok(Box::new(VideoOutput::open(
            self.width,
            self.height,
            &self.title,
            OpenDevice::Standalone(self.driver),
        )?))
    }

    fn decode_device(&self) -> Result<Option<Arc<DecodeDevice>>> {
        Ok(match self.driver {
            Driver::HardwareOrWarp => hardware_device().map(|device| Arc::new(device) as _),
            Driver::Warp => None,
        })
    }

    fn create_with_decode_device(
        &self,
        format: &VideoFormat,
        device: &DecodeDevice,
    ) -> Result<Box<dyn Renderer>> {
        if matches!(self.driver, Driver::Warp)
            || format.pixel_format != PixelFormat::Nv12
            || !self.supports(format)
        {
            return Err(Error::Unsupported("D3D11 hardware decode format".into()));
        }
        let device = device
            .downcast_ref::<NativeDevice>()
            .ok_or_else(|| Error::Unsupported("renderer requires a shared D3D11 device".into()))?;
        Ok(Box::new(VideoOutput::open(
            self.width,
            self.height,
            &self.title,
            OpenDevice::Shared(device, *format),
        )?))
    }
}

/// The BGRA8 pixels copied from the D3D11 swap chain immediately before Present.
#[derive(Debug)]
pub struct Readback {
    /// The width of the swap-chain buffer in pixels.
    pub width: u32,
    /// The height of the swap-chain buffer in pixels.
    pub height: u32,
    /// Tightly packed rows in top-to-bottom order.
    pub bgra: Vec<u8>,
}

enum Picture {
    Cpu(Image),
    Gpu(Arc<Surface>, VideoFormat),
}

/// Thread-affine owner of a D3D11 context, swap chain and Win32 window.
pub struct VideoOutput {
    processor: Option<Processor>,
    last: Option<Picture>,
    chain: IDXGISwapChain,
    context: ID3D11DeviceContext,
    device: ID3D11Device,
    window: Window,
    surface: (u32, u32),
    redraw: bool,
}

impl VideoOutput {
    /// Show a video window using hardware D3D11 with WARP as a fallback.
    pub fn new(width: u32, height: u32, title: &str) -> Result<Self> {
        Self::open(
            width,
            height,
            title,
            OpenDevice::Standalone(Driver::HardwareOrWarp),
        )
    }

    /// Show a video window using WARP software rendering.
    pub fn warp(width: u32, height: u32, title: &str) -> Result<Self> {
        Self::open(width, height, title, OpenDevice::Standalone(Driver::Warp))
    }

    fn open(width: u32, height: u32, title: &str, device: OpenDevice<'_>) -> Result<Self> {
        let window = Window::new(width, height, title)?;
        let (width, height) = window
            .client_size()?
            .ok_or_else(|| Error::Backend("video window has an empty client area".into()))?;
        let description = DXGI_SWAP_CHAIN_DESC {
            BufferDesc: DXGI_MODE_DESC {
                Width: width,
                Height: height,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                ..Default::default()
            },
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
            BufferCount: 2,
            OutputWindow: window.handle(),
            Windowed: true.into(),
            SwapEffect: DXGI_SWAP_EFFECT_DISCARD,
            Flags: 0,
        };
        let (chain, device, context, processor) = match device {
            OpenDevice::Standalone(driver) => {
                let (chain, device, context) = match driver {
                    Driver::Warp => create_device(&description, D3D_DRIVER_TYPE_WARP),
                    Driver::HardwareOrWarp => create_device(&description, D3D_DRIVER_TYPE_HARDWARE)
                        .or_else(|hardware| {
                            create_device(&description, D3D_DRIVER_TYPE_WARP).map_err(|warp| {
                                Error::Backend(format!("D3D11 hardware: {hardware}, WARP: {warp}"))
                            })
                        }),
                }?;
                (chain, device, context, None)
            }
            OpenDevice::Shared(device, format) => {
                let (chain, context) = create_shared_chain(device.device(), &description)?;
                let processor = Processor::new(
                    device.clone(),
                    context.clone(),
                    format,
                    (width, height),
                    &back_buffer(&chain)?,
                )?;
                (chain, device.device().clone(), context, Some(processor))
            }
        };
        // SAFETY: The swap chain is live and belongs to window; its DXGI parent
        // controls keyboard mode changes for this window.
        unsafe {
            let factory: IDXGIFactory = chain
                .GetParent()
                .map_err(|error| backend("get DXGI factory", error))?;
            factory
                .MakeWindowAssociation(window.handle(), DXGI_MWA_NO_ALT_ENTER)
                .map_err(|error| backend("configure windowed DXGI presentation", error))?;
        }
        let mut output = Self {
            processor,
            last: None,
            chain,
            context,
            device,
            window,
            surface: (width, height),
            redraw: false,
        };
        output.window.show();
        output.render(false)?;
        Ok(output)
    }

    /// Present a frame and return a staging-copy readback of its back buffer.
    /// Returns `None` while the window is minimized or otherwise has no surface.
    pub fn present_with_readback(&mut self, frame: &VideoFrame) -> Result<Option<Readback>> {
        self.set_picture(frame)?;
        self.render(true)
    }

    /// Borrow the persistent native window for host input and dialogs.
    pub fn window(&self) -> &Window {
        &self.window
    }

    /// Mutably borrow the native window for host fullscreen transitions.
    pub fn window_mut(&mut self) -> &mut Window {
        &mut self.window
    }

    /// Current swap chain dimensions in pixels, including while minimized.
    pub fn surface_size(&self) -> (u32, u32) {
        self.surface
    }

    fn set_picture(&mut self, frame: &VideoFrame) -> Result<()> {
        let picture = match &frame.data {
            VideoData::Cpu(_) => Picture::Cpu(Image::from_frame(frame)?),
            VideoData::Gpu(resource) => {
                frame.validate()?;
                if self.processor.is_none() {
                    return Err(Error::Unsupported("no shared D3D11 decoder device".into()));
                }
                let resource: Arc<dyn Any + Send + Sync> = resource.clone();
                let surface = resource.downcast::<Surface>().map_err(|_| {
                    Error::Unsupported("GPU frame is not a D3D11 decoder surface".into())
                })?;
                Picture::Gpu(surface, frame.format)
            }
        };
        self.last = Some(picture);
        Ok(())
    }

    fn refresh_surface(&mut self, size: (u32, u32)) -> Result<()> {
        if self.surface == size {
            return Ok(());
        }
        let (width, height) = size;
        if !supported_size(width, height) {
            return Err(Error::Unsupported(format!(
                "D3D11 surface dimensions {width} × {height}"
            )));
        }
        if let Some(processor) = self.processor.as_mut() {
            processor.retire()?;
        }
        // SAFETY: Only render() acquires back buffers, releasing them at the
        // end of each call. No buffers are bound to the immediate context.
        unsafe {
            self.chain.ResizeBuffers(
                0,
                width,
                height,
                DXGI_FORMAT_UNKNOWN,
                DXGI_SWAP_CHAIN_FLAG::default(),
            )
        }
        .map_err(|error| backend("resize D3D11 swap chain", error))?;
        self.surface = size;
        Ok(())
    }

    fn render(&mut self, readback: bool) -> Result<Option<Readback>> {
        let Some((width, height)) = self.window.client_size()? else {
            self.redraw = true;
            return Ok(None);
        };
        self.refresh_surface((width, height))?;
        let buffer = back_buffer(&self.chain)?;
        match self.last.as_ref() {
            Some(Picture::Gpu(surface, format)) => {
                let processor = self.processor.as_mut().ok_or_else(|| {
                    Error::InvalidState("D3D11 GPU picture has no video processor".into())
                })?;
                processor.draw(surface, *format, &buffer, (width, height))?;
            }
            Some(Picture::Cpu(image)) => {
                let pixels = image.fit(width, height)?;
                self.upload(&buffer, &pixels);
            }
            None => self.upload(&buffer, &blank(width, height)?),
        }
        let snapshot = if readback {
            Some(self.read_back(&buffer)?)
        } else {
            None
        };
        drop(buffer);
        // SAFETY: This chain is live and associated with our window. No frame
        // resources remain mapped or borrowed by Rust at presentation time.
        unsafe { self.chain.Present(0, DXGI_PRESENT::default()) }
            .ok()
            .map_err(|error| backend("present D3D11 swap chain", error))?;
        self.redraw = false;
        Ok(snapshot)
    }

    fn upload(&self, buffer: &ID3D11Texture2D, pixels: &[u8]) {
        let (width, height) = self.surface;
        assert_eq!(pixels.len(), width as usize * height as usize * 4);
        // SAFETY: The packed surface has precisely width * height BGRA pixels
        // and remains valid until UpdateSubresource returns. The buffer is the
        // current same-device swap-chain back buffer with these dimensions.
        unsafe {
            self.context
                .UpdateSubresource(buffer, 0, None, pixels.as_ptr().cast(), width * 4, 0);
        }
    }

    fn read_back(&self, source: &ID3D11Texture2D) -> Result<Readback> {
        let (width, height) = self.surface;
        let description = D3D11_TEXTURE2D_DESC {
            Width: width,
            Height: height,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_STAGING,
            CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
            ..Default::default()
        };
        let mut staging = None;
        let mut bgra = blank(width, height)?;
        // SAFETY: The descriptor and output slot are valid for creation. The
        // staging texture matches the source dimensions, sample count and format.
        let staging: ID3D11Texture2D = unsafe {
            self.device
                .CreateTexture2D(&description, None, Some(&mut staging))
                .map_err(|error| backend("create D3D11 readback texture", error))?;
            staging.ok_or_else(|| Error::Backend("missing D3D11 readback texture".into()))?
        };
        let stride = width as usize * 4;
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        // SAFETY: Both textures and the context belong to the same device.
        // Staging has CPU read access. A successful map exposes height rows
        // with the returned pitch; copy only the BGRA bytes from each row.
        unsafe {
            self.context.CopyResource(&staging, source);
            self.context
                .Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
                .map_err(|error| backend("map D3D11 readback texture", error))?;
            let pitch = mapped.RowPitch as usize;
            if mapped.pData.is_null()
                || pitch < stride
                || pitch > (isize::MAX as usize) / height as usize
            {
                self.context.Unmap(&staging, 0);
                return Err(Error::Backend("invalid D3D11 readback storage".into()));
            }
            for (row, output) in bgra.chunks_exact_mut(stride).enumerate() {
                let input = mapped.pData.cast::<u8>().add(row * pitch);
                std::ptr::copy_nonoverlapping(input, output.as_mut_ptr(), stride);
            }
            self.context.Unmap(&staging, 0);
        }
        Ok(Readback {
            width,
            height,
            bgra,
        })
    }
}

fn back_buffer(chain: &IDXGISwapChain) -> Result<ID3D11Texture2D> {
    // SAFETY: Buffer zero exists in this live discard swap chain.
    unsafe { chain.GetBuffer(0) }.map_err(|error| backend("get D3D11 back buffer", error))
}

fn create_shared_chain(
    device: &ID3D11Device,
    description: &DXGI_SWAP_CHAIN_DESC,
) -> Result<(IDXGISwapChain, ID3D11DeviceContext)> {
    let dxgi: IDXGIDevice = device
        .cast()
        .map_err(|error| Error::Unsupported(format!("query shared DXGI device: {error}")))?;
    let mut chain = None;
    // SAFETY: Get the factory of the shared device's own adapter and create a
    // swap chain with that exact device. The description names the live window,
    // and both the description and COM output slot remain valid for the call.
    let context = unsafe {
        let adapter = dxgi
            .GetAdapter()
            .map_err(|error| Error::Unsupported(format!("get shared DXGI adapter: {error}")))?;
        let factory: IDXGIFactory = adapter
            .GetParent()
            .map_err(|error| Error::Unsupported(format!("get shared DXGI factory: {error}")))?;
        factory
            .CreateSwapChain(device, description, &mut chain)
            .ok()
            .map_err(|error| {
                Error::Unsupported(format!("create shared DXGI swap chain: {error}"))
            })?;
        device
            .GetImmediateContext()
            .map_err(|error| Error::Unsupported(format!("get shared immediate context: {error}")))?
    };
    let chain = chain.ok_or_else(|| Error::Unsupported("missing shared DXGI swap chain".into()))?;
    Ok((chain, context))
}

fn create_device(
    description: &DXGI_SWAP_CHAIN_DESC,
    driver: D3D_DRIVER_TYPE,
) -> Result<(IDXGISwapChain, ID3D11Device, ID3D11DeviceContext)> {
    let mut chain = None;
    let mut device = None;
    let mut context = None;
    // SAFETY: The initialized descriptor names our live window. The level
    // slice and output slots are valid through the call; outputs are owned
    // COM references. Hardware auto-selection and WARP use null adapter and
    // software module handles.
    unsafe {
        D3D11CreateDeviceAndSwapChain(
            None::<&IDXGIAdapter>,
            driver,
            Default::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            Some(&[D3D_FEATURE_LEVEL_11_0]),
            D3D11_SDK_VERSION,
            Some(description),
            Some(&mut chain),
            Some(&mut device),
            None,
            Some(&mut context),
        )
    }
    .map_err(|error| backend("create D3D11 device and swap chain", error))?;
    match (chain, device, context) {
        (Some(chain), Some(device), Some(context)) => Ok((chain, device, context)),
        _ => Err(Error::Backend("D3D11 returned incomplete resources".into())),
    }
}

impl Renderer for VideoOutput {
    fn present(&mut self, frame: &VideoFrame) -> Result<()> {
        self.set_picture(frame)?;
        self.render(false).map(|_| ())
    }

    fn resize(&mut self, width: u32, height: u32) -> Result<()> {
        self.window.resize(width, height)?;
        self.render(false).map(|_| ())
    }

    fn flush(&mut self) -> Result<()> {
        self.last = None;
        if let Some(processor) = self.processor.as_mut() {
            processor.retire()?;
        }
        self.render(false).map(|_| ())
    }

    fn pump(&mut self) -> Result<()> {
        self.window.pump()?;
        if let Some(processor) = self.processor.as_mut() {
            processor.collect()?;
        }
        if self
            .window
            .client_size()?
            .is_some_and(|size| size != self.surface || self.redraw)
        {
            self.render(false)?;
        }
        Ok(())
    }
}
