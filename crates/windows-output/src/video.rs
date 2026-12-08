use playback_core::{
    Error, PixelFormat, Renderer, RendererFactory, Result, VideoFormat, VideoFrame,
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
    DXGI_SWAP_EFFECT_DISCARD, DXGI_USAGE_RENDER_TARGET_OUTPUT, IDXGIAdapter, IDXGIFactory,
    IDXGISwapChain,
};

use crate::backend;
use crate::pixels::{Image, blank, supported_size};
use crate::window::Window;

#[derive(Clone, Copy)]
enum Driver {
    HardwareOrWarp,
    Warp,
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
            self.driver,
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

/// Thread-affine owner of a D3D11 context, swap chain and Win32 window.
pub struct VideoOutput {
    chain: IDXGISwapChain,
    context: ID3D11DeviceContext,
    device: ID3D11Device,
    window: Window,
    surface: (u32, u32),
    last: Option<Image>,
    redraw: bool,
}

impl VideoOutput {
    /// Show a video window using hardware D3D11 with WARP as a fallback.
    pub fn new(width: u32, height: u32, title: &str) -> Result<Self> {
        Self::open(width, height, title, Driver::HardwareOrWarp)
    }

    /// Show a video window using WARP software rendering.
    pub fn warp(width: u32, height: u32, title: &str) -> Result<Self> {
        Self::open(width, height, title, Driver::Warp)
    }

    fn open(width: u32, height: u32, title: &str, driver: Driver) -> Result<Self> {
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
        let (chain, device, context) = match driver {
            Driver::Warp => create_device(&description, D3D_DRIVER_TYPE_WARP),
            Driver::HardwareOrWarp => create_device(&description, D3D_DRIVER_TYPE_HARDWARE)
                .or_else(|hardware| {
                    create_device(&description, D3D_DRIVER_TYPE_WARP).map_err(|warp| {
                        Error::Backend(format!("D3D11 hardware: {hardware}, WARP: {warp}"))
                    })
                }),
        }?;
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
            chain,
            context,
            device,
            window,
            surface: (width, height),
            last: None,
            redraw: false,
        };
        output.window.show();
        output.render(false)?;
        Ok(output)
    }

    /// Present a frame and return a staging-copy readback of its back buffer.
    /// Returns `None` while the window is minimized or otherwise has no surface.
    pub fn present_with_readback(&mut self, frame: &VideoFrame) -> Result<Option<Readback>> {
        self.last = Some(Image::from_frame(frame)?);
        self.render(true)
    }

    /// Current swap chain dimensions in pixels, including while minimized.
    pub fn surface_size(&self) -> (u32, u32) {
        self.surface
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
        let blank_pixels;
        let pixels = match self.last.as_ref() {
            Some(image) => image.fit(width, height)?,
            None => {
                blank_pixels = blank(width, height)?;
                std::borrow::Cow::Borrowed(blank_pixels.as_slice())
            }
        };
        // SAFETY: Buffer zero exists in this discard swap chain. The packed
        // surface has precisely width * height BGRA pixels and remains valid
        // until the immediate context returns from UpdateSubresource.
        let buffer: ID3D11Texture2D = unsafe {
            let buffer = self
                .chain
                .GetBuffer(0)
                .map_err(|error| backend("get D3D11 back buffer", error))?;
            self.context
                .UpdateSubresource(&buffer, 0, None, pixels.as_ptr().cast(), width * 4, 0);
            buffer
        };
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
        self.last = Some(Image::from_frame(frame)?);
        self.render(false).map(|_| ())
    }

    fn resize(&mut self, width: u32, height: u32) -> Result<()> {
        self.window.resize(width, height)?;
        self.render(false).map(|_| ())
    }

    fn flush(&mut self) -> Result<()> {
        self.last = None;
        self.render(false).map(|_| ())
    }

    fn pump(&mut self) -> Result<()> {
        self.window.pump()?;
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
