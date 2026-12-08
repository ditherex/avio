//! Submits decoder-owned NV12 surfaces to the D3D11 video processor.

use std::collections::VecDeque;
use std::mem::{ManuallyDrop, size_of};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use playback_core::{ColorMatrix, ColorRange, Error, PixelFormat, Result, VideoFormat};
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_HARDWARE, D3D_FEATURE_LEVEL_11_0};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_ASYNC_GETDATA_DONOTFLUSH, D3D11_CREATE_DEVICE_BGRA_SUPPORT,
    D3D11_CREATE_DEVICE_VIDEO_SUPPORT, D3D11_QUERY_DESC, D3D11_QUERY_EVENT, D3D11_SDK_VERSION,
    D3D11_TEX2D_VPIV, D3D11_TEX2D_VPOV, D3D11_VIDEO_COLOR, D3D11_VIDEO_COLOR_0,
    D3D11_VIDEO_COLOR_RGBA, D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
    D3D11_VIDEO_PROCESSOR_CONTENT_DESC, D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC,
    D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0, D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC,
    D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0, D3D11_VIDEO_PROCESSOR_STREAM,
    D3D11_VIDEO_USAGE_PLAYBACK_NORMAL, D3D11_VPIV_DIMENSION_TEXTURE2D,
    D3D11_VPOV_DIMENSION_TEXTURE2D, D3D11CreateDevice, ID3D11DeviceContext, ID3D11Multithread,
    ID3D11Query, ID3D11Texture2D, ID3D11VideoContext1, ID3D11VideoDevice, ID3D11VideoProcessor,
    ID3D11VideoProcessorEnumerator, ID3D11VideoProcessorEnumerator1,
    ID3D11VideoProcessorOutputView,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709, DXGI_COLOR_SPACE_TYPE,
    DXGI_COLOR_SPACE_YCBCR_FULL_G22_LEFT_P601, DXGI_COLOR_SPACE_YCBCR_FULL_G22_LEFT_P709,
    DXGI_COLOR_SPACE_YCBCR_FULL_G22_LEFT_P2020, DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P601,
    DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P709, DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P2020,
    DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_NV12, DXGI_RATIONAL,
};
use windows::Win32::Graphics::Dxgi::IDXGIAdapter;
use windows::core::{BOOL, Interface};
use windows_device::{DecodeDevice, Surface};

use crate::backend;
use windows_surface::{fit, supported_size};

const MAX_IN_FLIGHT: usize = 3;
const RETIRE_TIMEOUT: Duration = Duration::from_secs(3);

pub(crate) fn hardware_device() -> Option<DecodeDevice> {
    let mut device = None;
    let mut context = None;
    // SAFETY: Hardware default-adapter selection requires null adapter and
    // software handles. The feature-level slice and both COM output slots
    // stay live for the call.
    unsafe {
        D3D11CreateDevice(
            None::<&IDXGIAdapter>,
            D3D_DRIVER_TYPE_HARDWARE,
            Default::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
            Some(&[D3D_FEATURE_LEVEL_11_0]),
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            Some(&mut context),
        )
    }
    .ok()?;
    let device = device?;
    let context = context?;
    device.cast::<ID3D11VideoDevice>().ok()?;
    context.cast::<ID3D11VideoContext1>().ok()?;
    let multithread = context.cast::<ID3D11Multithread>().ok()?;
    // SAFETY: This is the live immediate context's synchronization interface.
    // Enable protection before sharing the device with Media Foundation.
    let protected = unsafe {
        let _ = multithread.SetMultithreadProtected(true);
        multithread.GetMultithreadProtected()
    };
    protected.as_bool().then(|| DecodeDevice::new(device))
}

struct Submission {
    query: ID3D11Query,
    surface: Arc<Surface>,
}

struct Configuration {
    format: VideoFormat,
    input: (u32, u32),
    output: (u32, u32),
    enumerator: ID3D11VideoProcessorEnumerator,
    processor: ID3D11VideoProcessor,
}

pub(crate) struct Processor {
    device: DecodeDevice,
    context: ID3D11DeviceContext,
    video_device: ID3D11VideoDevice,
    video_context: ID3D11VideoContext1,
    configuration: Configuration,
    submissions: VecDeque<Submission>,
}

impl Processor {
    pub(crate) fn new(
        device: DecodeDevice,
        context: ID3D11DeviceContext,
        format: VideoFormat,
        output: (u32, u32),
        back_buffer: &ID3D11Texture2D,
    ) -> Result<Self> {
        let video_device = device.device().cast().map_err(|error| {
            Error::Unsupported(format!("D3D11 device has no video interface: {error}"))
        })?;
        let video_context = context.cast().map_err(|error| {
            Error::Unsupported(format!("D3D11 context has no SDR video interface: {error}"))
        })?;
        let configuration = configure(
            &video_device,
            &video_context,
            format,
            (format.width, format.height),
            output,
        )?;
        let processor = Self {
            device,
            context,
            video_device,
            video_context,
            configuration,
            submissions: VecDeque::with_capacity(MAX_IN_FLIGHT),
        };
        // Check the real swap-chain resource while CPU fallback is available.
        processor.output_view(back_buffer).map_err(|error| {
            Error::Unsupported(format!(
                "D3D11 video processor cannot target the swap chain: {error}"
            ))
        })?;
        Ok(processor)
    }

    pub(crate) fn draw(
        &mut self,
        surface: &Arc<Surface>,
        format: VideoFormat,
        back_buffer: &ID3D11Texture2D,
        output: (u32, u32),
    ) -> Result<()> {
        let input = surface.size();
        let (coded_width, coded_height) = input;
        if format.pixel_format != PixelFormat::Nv12
            || !self.device.owns(surface)
            || format.width > coded_width
            || format.height > coded_height
        {
            return Err(Error::InvalidData(
                "D3D11 NV12 frame does not match the rendering device or dimensions".into(),
            ));
        }
        self.collect()?;
        if self.submissions.len() == MAX_IN_FLIGHT {
            self.retire()?;
        }
        if (
            self.configuration.format,
            self.configuration.input,
            self.configuration.output,
        ) != (format, input, output)
        {
            self.configuration = configure(
                &self.video_device,
                &self.video_context,
                format,
                input,
                output,
            )?;
        }
        let input_description = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
            FourCC: 0,
            ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
            Anonymous: D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0 {
                Texture2D: D3D11_TEX2D_VPIV {
                    MipSlice: 0,
                    ArraySlice: surface.array_slice(),
                },
            },
        };
        let query_description = D3D11_QUERY_DESC {
            Query: D3D11_QUERY_EVENT,
            MiscFlags: 0,
        };
        let mut input_view = None;
        let mut query = None;
        // SAFETY: All resources and the enumerator belong to the same live
        // device. The input is a validated NV12 texture slice. Each description
        // and COM output slot stays live through its native call.
        unsafe {
            self.video_device
                .CreateVideoProcessorInputView(
                    surface.texture(),
                    &self.configuration.enumerator,
                    &input_description,
                    Some(&mut input_view),
                )
                .map_err(|error| backend("create decoder texture input view", error))?;
            self.device
                .device()
                .CreateQuery(&query_description, Some(&mut query))
                .map_err(|error| backend("create D3D11 retirement event", error))?;
        }
        let input_view =
            input_view.ok_or_else(|| Error::Backend("missing D3D11 input view".into()))?;
        let output_view = self.output_view(back_buffer)?;
        let query = query.ok_or_else(|| Error::Backend("missing D3D11 retirement event".into()))?;
        let stream = D3D11_VIDEO_PROCESSOR_STREAM {
            Enable: true.into(),
            pInputSurface: ManuallyDrop::new(Some(input_view)),
            ..Default::default()
        };
        // SAFETY: The stream names a live texture view and supplies no past
        // or future frames. Video and immediate context share command order.
        // Always queue an event after the call so even a failed blit retains
        // the decoder sample until outstanding device work has retired.
        let result = unsafe {
            let result = self.video_context.VideoProcessorBlt(
                &self.configuration.processor,
                &output_view,
                0,
                std::slice::from_ref(&stream),
            );
            self.context.End(&query);
            result
        };
        drop(ManuallyDrop::into_inner(stream.pInputSurface));
        self.submissions.push_back(Submission {
            query,
            surface: Arc::clone(surface),
        });
        result.map_err(|error| backend("process NV12 into D3D11 swap chain", error))
    }

    fn output_view(&self, buffer: &ID3D11Texture2D) -> Result<ID3D11VideoProcessorOutputView> {
        let description = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
            ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
            Anonymous: D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0 {
                Texture2D: D3D11_TEX2D_VPOV { MipSlice: 0 },
            },
        };
        let mut view = None;
        // SAFETY: The buffer is the same-device BGRA8 swap-chain target. The
        // output descriptor and COM slot live through the native call.
        unsafe {
            self.video_device.CreateVideoProcessorOutputView(
                buffer,
                &self.configuration.enumerator,
                &description,
                Some(&mut view),
            )
        }
        .map_err(|error| backend("create swap-chain video output view", error))?;
        view.ok_or_else(|| Error::Backend("missing D3D11 output view".into()))
    }

    pub(crate) fn collect(&mut self) -> Result<()> {
        while let Some(submission) = self.submissions.front() {
            let mut ready = BOOL::default();
            // SAFETY: This event was ended on this context and writes exactly
            // one BOOL. A pending query leaves ready false, including when
            // the Windows projection treats S_FALSE as a successful HRESULT.
            unsafe {
                self.context.GetData(
                    &submission.query,
                    Some(std::ptr::from_mut(&mut ready).cast()),
                    size_of::<BOOL>() as u32,
                    D3D11_ASYNC_GETDATA_DONOTFLUSH.0 as u32,
                )
            }
            .map_err(|error| backend("query D3D11 retirement event", error))?;
            if !ready.as_bool() {
                break;
            }
            self.submissions.pop_front();
        }
        Ok(())
    }

    pub(crate) fn retire(&mut self) -> Result<()> {
        if self.submissions.is_empty() {
            return Ok(());
        }
        // SAFETY: Flush submits commands on our multithread-protected immediate
        // context. Keep all decoder leases until their events signal.
        unsafe { self.context.Flush() };
        let deadline = Instant::now() + RETIRE_TIMEOUT;
        loop {
            self.collect()?;
            if self.submissions.is_empty() {
                return Ok(());
            }
            if Instant::now() >= deadline {
                return Err(Error::Backend(
                    "timed out retiring D3D11 decoder surfaces".into(),
                ));
            }
            thread::sleep(Duration::from_millis(1));
        }
    }
}

impl Drop for Processor {
    fn drop(&mut self) {
        if self.retire().is_err() {
            // SAFETY: The device is still valid to query after command
            // submission fails. A removed device can no longer read surfaces.
            let active = unsafe { self.device.device().GetDeviceRemovedReason() }.is_ok();
            if active {
                // No completion or removal was observable. Keep the bounded
                // outstanding leases alive rather than letting an active GPU
                // read a slice that the decoder pool could already reuse.
                for submission in self.submissions.drain(..) {
                    std::mem::forget(submission.surface);
                }
            }
        }
    }
}

fn configure(
    video_device: &ID3D11VideoDevice,
    video_context: &ID3D11VideoContext1,
    format: VideoFormat,
    input: (u32, u32),
    output: (u32, u32),
) -> Result<Configuration> {
    let (width, height) = output;
    if format.pixel_format != PixelFormat::Nv12
        || !supported_size(format.width, format.height)
        || !supported_size(input.0, input.1)
        || !supported_size(width, height)
    {
        return Err(Error::Unsupported(
            "D3D11 processor requires a valid NV12 format".into(),
        ));
    }
    let rate = DXGI_RATIONAL {
        Numerator: 30,
        Denominator: 1,
    };
    let description = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
        InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
        InputFrameRate: rate,
        InputWidth: input.0,
        InputHeight: input.1,
        OutputFrameRate: rate,
        OutputWidth: width,
        OutputHeight: height,
        Usage: D3D11_VIDEO_USAGE_PLAYBACK_NORMAL,
    };
    let color_space = color_space(format.matrix, format.range);
    // SAFETY: The content description holds bounded nonzero extents, valid
    // progressive frames and a nonzero nominal rate. All interfaces are
    // created and queried on the same live D3D11 device.
    let (enumerator, processor) = unsafe {
        let enumerator = video_device
            .CreateVideoProcessorEnumerator(&description)
            .map_err(|error| {
                Error::Unsupported(format!("create NV12 video processor enumerator: {error}"))
            })?;
        let conversion = enumerator
            .cast::<ID3D11VideoProcessorEnumerator1>()
            .map_err(|error| {
                Error::Unsupported(format!("query SDR video conversion support: {error}"))
            })?;
        let supported = conversion
            .CheckVideoProcessorFormatConversion(
                DXGI_FORMAT_NV12,
                color_space,
                DXGI_FORMAT_B8G8R8A8_UNORM,
                DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709,
            )
            .map_err(|error| Error::Unsupported(format!("check NV12 SDR conversion: {error}")))?;
        if !supported.as_bool() {
            return Err(Error::Unsupported(
                "driver lacks the requested NV12 SDR conversion".into(),
            ));
        }
        let processor = video_device
            .CreateVideoProcessor(&enumerator, 0)
            .map_err(|error| Error::Unsupported(format!("create NV12 video processor: {error}")))?;
        (enumerator, processor)
    };
    let source = rect(0, 0, format.width, format.height);
    let (left, top, fit_width, fit_height) = fit((format.width, format.height), output);
    let destination = rect(left, top, fit_width, fit_height);
    let black = D3D11_VIDEO_COLOR {
        Anonymous: D3D11_VIDEO_COLOR_0 {
            RGBA: D3D11_VIDEO_COLOR_RGBA {
                R: 0.0,
                G: 0.0,
                B: 0.0,
                A: 1.0,
            },
        },
    };
    // SAFETY: The video context and processor belong to the same device. The
    // source and destination rectangles and RGB background are initialized
    // for the active view and are consumed during each setter call.
    unsafe {
        video_context.VideoProcessorSetStreamFrameFormat(
            &processor,
            0,
            D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
        );
        video_context.VideoProcessorSetStreamAutoProcessingMode(&processor, 0, false);
        video_context.VideoProcessorSetStreamColorSpace1(&processor, 0, color_space);
        video_context.VideoProcessorSetOutputColorSpace1(
            &processor,
            DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709,
        );
        video_context.VideoProcessorSetOutputBackgroundColor(&processor, false, &black);
        video_context.VideoProcessorSetStreamSourceRect(&processor, 0, true, Some(&source));
        video_context.VideoProcessorSetStreamDestRect(&processor, 0, true, Some(&destination));
    }
    Ok(Configuration {
        format,
        input,
        output,
        enumerator,
        processor,
    })
}

fn rect(left: u32, top: u32, width: u32, height: u32) -> RECT {
    RECT {
        left: left as i32,
        top: top as i32,
        right: (left + width) as i32,
        bottom: (top + height) as i32,
    }
}

fn color_space(matrix: ColorMatrix, range: ColorRange) -> DXGI_COLOR_SPACE_TYPE {
    match (matrix, range) {
        (ColorMatrix::Bt601, ColorRange::Limited) => DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P601,
        (ColorMatrix::Bt601, ColorRange::Full) => DXGI_COLOR_SPACE_YCBCR_FULL_G22_LEFT_P601,
        (ColorMatrix::Bt709, ColorRange::Limited) => DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P709,
        (ColorMatrix::Bt709, ColorRange::Full) => DXGI_COLOR_SPACE_YCBCR_FULL_G22_LEFT_P709,
        (ColorMatrix::Bt2020, ColorRange::Limited) => DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P2020,
        (ColorMatrix::Bt2020, ColorRange::Full) => DXGI_COLOR_SPACE_YCBCR_FULL_G22_LEFT_P2020,
    }
}
