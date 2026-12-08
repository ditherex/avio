use playback_core::{Error, Result, VideoData, VideoFormat};

use crate::foundation::backend;
use windows::{
    Win32::{
        Graphics::{
            Direct3D11::{
                D3D11_BIND_DECODER, D3D11_CREATE_DEVICE_SINGLETHREADED,
                D3D11_CREATE_DEVICE_VIDEO_SUPPORT, D3D11_DECODER_PROFILE_H264_VLD_FGT,
                D3D11_DECODER_PROFILE_H264_VLD_NOFGT, D3D11_TEXTURE2D_DESC,
                D3D11_VIDEO_DECODER_DESC, ID3D11Multithread, ID3D11Texture2D, ID3D11VideoDevice,
            },
            Dxgi::Common::DXGI_FORMAT_NV12,
        },
        Media::MediaFoundation::{
            IMFAttributes, IMFDXGIBuffer, IMFDXGIDeviceManager, IMFMediaType, IMFSample,
            MF_E_ATTRIBUTENOTFOUND, MF_MT_GEOMETRIC_APERTURE, MF_MT_MINIMUM_DISPLAY_APERTURE,
            MF_MT_PAN_SCAN_ENABLED, MF_SOURCE_READER_D3D_MANAGER, MFCreateAttributes,
            MFCreateDXGIDeviceManager, MFOffset, MFSampleExtension_Interlaced, MFVideoArea,
        },
    },
    core::{AgileReference, IUnknown, Interface},
};
use windows_device::DecodeDevice;

pub(crate) fn source_attributes(
    device: &DecodeDevice,
) -> Result<(IMFAttributes, IMFDXGIDeviceManager)> {
    // SAFETY: The device is a live D3D11 reference; GetCreationFlags takes no pointers.
    let flags = unsafe { device.device().GetCreationFlags() };
    if flags & D3D11_CREATE_DEVICE_VIDEO_SUPPORT.0 == 0
        || flags & D3D11_CREATE_DEVICE_SINGLETHREADED.0 != 0
    {
        return Err(Error::Unsupported(
            "DXVA requires a multithread-capable D3D11 video device".into(),
        ));
    }
    // SAFETY: This live device permits multithreaded access and returns an owned context.
    let multithread = unsafe { device.device().GetImmediateContext() }
        .and_then(|context| context.cast::<ID3D11Multithread>())
        .map_err(backend("get Media Foundation D3D11 context protection"))?;
    // SAFETY: The immediate context has a live multithreading interface and needs no parameters.
    if !unsafe { multithread.GetMultithreadProtected() }.as_bool() {
        return Err(Error::Unsupported(
            "DXVA requires D3D11 immediate-context protection".into(),
        ));
    }
    let (mut token, mut manager, mut attributes) = (0, None, None);
    // SAFETY: MF is started on this thread. Both arguments are writable out slots.
    unsafe { MFCreateDXGIDeviceManager(&mut token, &mut manager) }
        .map_err(backend("create Media Foundation DXGI device manager"))?;
    let manager = manager.ok_or_else(|| Error::Backend("missing DXGI device manager".into()))?;
    // SAFETY: The live manager and reset token are the pair just created, and the renderer
    // supplies its live, video-enabled, multithread-protected D3D11 device.
    unsafe { manager.ResetDevice(device.device(), token) }
        .map_err(backend("associate D3D11 device with Media Foundation"))?;
    // SAFETY: MF is started and attributes is a writable slot for the owning COM reference.
    unsafe { MFCreateAttributes(&mut attributes, 1) }
        .map_err(backend("create Media Foundation source attributes"))?;
    let attributes =
        attributes.ok_or_else(|| Error::Backend("missing MF source attributes".into()))?;
    // SAFETY: Both objects are live. This attribute is documented to hold the DXGI manager.
    unsafe { attributes.SetUnknown(&MF_SOURCE_READER_D3D_MANAGER, &manager) }
        .map_err(backend("set Media Foundation D3D11 source manager"))?;
    Ok((attributes, manager))
}

pub(crate) fn display_size(
    decoded: &IMFMediaType,
    native: &IMFMediaType,
    coded: (u32, u32),
) -> Result<(u32, u32)> {
    for media_type in [decoded, native] {
        // SAFETY: The media type is live and the attribute is a scalar UINT32.
        if unsafe { media_type.GetUINT32(&MF_MT_PAN_SCAN_ENABLED) }.unwrap_or(0) != 0 {
            return Err(Error::Unsupported(
                "direct D3D11 decoding does not support pan and scan".into(),
            ));
        }
    }
    for attribute in [MF_MT_MINIMUM_DISPLAY_APERTURE, MF_MT_GEOMETRIC_APERTURE] {
        for media_type in [decoded, native] {
            let mut aperture = [0; size_of::<MFVideoArea>()];
            let mut length = 0;
            // SAFETY: Both out parameters describe initialized writable storage. The attribute
            // is documented to contain the native MFVideoArea structure.
            let result =
                unsafe { media_type.GetBlob(&attribute, &mut aperture, Some(&mut length)) };
            match result {
                Ok(()) => {}
                Err(error) if error.code() == MF_E_ATTRIBUTENOTFOUND => continue,
                Err(error) => return Err(backend("read Media Foundation video aperture")(error)),
            }
            if length as usize != aperture.len() {
                return Err(Error::InvalidData(
                    "invalid Media Foundation video aperture size".into(),
                ));
            }
            // SAFETY: MF reported writing exactly one MFVideoArea. Its fields contain only
            // integers, so every bit pattern is valid. The byte array may have weak alignment.
            let aperture = unsafe { aperture.as_ptr().cast::<MFVideoArea>().read_unaligned() };
            let width = u32::try_from(aperture.Area.cx).unwrap_or_default();
            let height = u32::try_from(aperture.Area.cy).unwrap_or_default();
            if aperture.OffsetX != MFOffset::default()
                || aperture.OffsetY != MFOffset::default()
                || width == 0
                || height == 0
                || width > coded.0
                || height > coded.1
            {
                return Err(Error::Unsupported(
                    "direct D3D11 decoding requires a valid top-left picture aperture".into(),
                ));
            }
            return Ok((width, height));
        }
    }
    Ok(coded)
}

pub(crate) fn check_h264_nv12(device: &DecodeDevice, coded: (u32, u32)) -> Result<()> {
    let video_device = device
        .device()
        .cast::<ID3D11VideoDevice>()
        .map_err(backend("get D3D11 video device for decoding"))?;
    // SAFETY: The device is live, and this call takes no pointers.
    let count = unsafe { video_device.GetVideoDecoderProfileCount() };
    for index in 0..count {
        // SAFETY: The index is in the range just reported by the same live device.
        let profile = unsafe { video_device.GetVideoDecoderProfile(index) }
            .map_err(backend("enumerate D3D11 video decoder profiles"))?;
        if profile != D3D11_DECODER_PROFILE_H264_VLD_NOFGT
            && profile != D3D11_DECODER_PROFILE_H264_VLD_FGT
        {
            continue;
        }
        // SAFETY: The driver returned this initialized profile and NV12 is a valid DXGI format.
        let supports_nv12 =
            unsafe { video_device.CheckVideoDecoderFormat(&profile, DXGI_FORMAT_NV12) }
                .map_err(backend("check D3D11 H.264 decoder format"))?;
        let desc = D3D11_VIDEO_DECODER_DESC {
            Guid: profile,
            SampleWidth: coded.0,
            SampleHeight: coded.1,
            OutputFormat: DXGI_FORMAT_NV12,
        };
        if supports_nv12.as_bool() {
            // SAFETY: desc lives through this call and describes the checked H.264/NV12 profile.
            let configurations = unsafe { video_device.GetVideoDecoderConfigCount(&desc) }
                .map_err(backend("check D3D11 H.264 decoder configuration"))?;
            if configurations != 0 {
                return Ok(());
            }
        }
    }
    Err(Error::Unsupported(
        "D3D11 adapter has no H.264 NV12 decoder configuration".into(),
    ))
}

pub(crate) fn lease_sample(
    device: &DecodeDevice,
    format: VideoFormat,
    sample: IMFSample,
) -> Result<VideoData> {
    // SAFETY: The sample is live; both attributes and buffer count are returned by value.
    let (interlaced, buffers) = unsafe {
        (
            sample.GetUINT32(&MFSampleExtension_Interlaced).unwrap_or(0),
            sample.GetBufferCount(),
        )
    };
    if interlaced != 0 {
        return Err(Error::Unsupported(
            "direct D3D11 decoding requires progressive H.264".into(),
        ));
    }
    let buffers = buffers.map_err(backend("count D3D11 video buffers"))?;
    for index in 0..buffers {
        // SAFETY: The index is within the live sample's reported buffer count.
        let buffer =
            unsafe { sample.GetBufferByIndex(index) }.map_err(backend("get D3D11 video buffer"))?;
        let Ok(buffer) = buffer.cast::<IMFDXGIBuffer>() else {
            continue;
        };
        let mut texture = std::ptr::null_mut();
        // SAFETY: texture is a writable out slot. The requested IID determines the interface
        // that GetResource returns and transfers, if successful.
        unsafe { buffer.GetResource(&ID3D11Texture2D::IID, &mut texture) }
            .map_err(backend("get native D3D11 decode texture"))?;
        if texture.is_null() {
            return Err(Error::Backend("missing native D3D11 decode texture".into()));
        }
        // SAFETY: The preceding call returned a non-null owned ID3D11Texture2D reference.
        let texture = unsafe { ID3D11Texture2D::from_raw(texture) };
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        // SAFETY: The texture is live with an initialized writable descriptor slot.
        unsafe { texture.GetDesc(&mut desc) };
        // SAFETY: The DXGI buffer is live and reports its own texture subresource.
        let subresource = unsafe { buffer.GetSubresourceIndex() }
            .map_err(backend("get native D3D11 decode subresource"))?;
        if desc.Width < format.width
            || desc.Height < format.height
            || desc.BindFlags & D3D11_BIND_DECODER.0 as u32 == 0
        {
            return Err(Error::Unsupported(
                "incompatible native NV12 decoder texture".into(),
            ));
        }
        let owner = sample
            .cast::<IUnknown>()
            .and_then(|owner| AgileReference::new(&owner))
            .map_err(backend("retain Media Foundation sample for GPU use"))?;
        return device.lease(texture, subresource, owner);
    }
    Err(Error::Unsupported(
        "Media Foundation returned no native D3D11 decode buffer".into(),
    ))
}
