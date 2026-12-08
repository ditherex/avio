//! Shared Windows D3D11 device identity and decoded surfaces.
//!
//! # Safety contract
//!
//! Each surface owns a D3D11 texture and an agile COM reference to its native
//! decoder sample. The reference keeps the decoder pool from reclaiming the
//! texture slice while a frame or GPU submission holds the surface. Both
//! references support cross-thread release through their Windows projections.
//! This crate validates the texture's device, dimensions and subresource before
//! exposing it as a frame. The presenting adapter retains an owned surface
//! reference until its GPU commands have retired.

#![cfg(windows)]
#![deny(missing_docs, unsafe_op_in_unsafe_fn)]

use std::any::Any;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use playback_core::{Error, GpuResource, Result, VideoData};
use windows::Win32::Graphics::Direct3D11::{D3D11_TEXTURE2D_DESC, ID3D11Device, ID3D11Texture2D};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_NV12;
use windows::core::{AgileReference, IUnknown};

/// The same native D3D11 device shared by the decoder and renderer.
#[derive(Clone, Debug)]
pub struct DecodeDevice {
    device: ID3D11Device,
    identity: Arc<str>,
}

impl DecodeDevice {
    /// Assign a playback identity to this native D3D11 device.
    pub fn new(device: ID3D11Device) -> Self {
        static NEXT_DEVICE: AtomicU64 = AtomicU64::new(0);
        let identity = NEXT_DEVICE.fetch_add(1, Ordering::Relaxed);
        Self {
            device,
            identity: format!("d3d11-{identity}").into(),
        }
    }

    /// Borrow the native device used by Media Foundation and DXGI.
    pub fn device(&self) -> &ID3D11Device {
        &self.device
    }

    /// Check whether this identity owns the supplied decoded surface.
    pub fn owns(&self, surface: &Surface) -> bool {
        Arc::ptr_eq(&self.identity, &surface.identity)
    }

    /// Retain an NV12 texture slice and the native sample that owns the slice.
    ///
    /// The caller supplies the decoder's sample for this texture and
    /// subresource, marshaled as an agile reference while COM is initialized.
    pub fn lease(
        &self,
        texture: ID3D11Texture2D,
        subresource: u32,
        owner: AgileReference<IUnknown>,
    ) -> Result<VideoData> {
        let mut description = D3D11_TEXTURE2D_DESC::default();
        // SAFETY: The texture is a live owned COM reference. The descriptor
        // is initialized writable storage for the native texture metadata.
        let device = unsafe {
            texture.GetDesc(&mut description);
            texture.GetDevice()
        }
        .map_err(|error| Error::Backend(format!("get decoded texture device: {error}")))?;
        if device != self.device
            || description.Format != DXGI_FORMAT_NV12
            || description.SampleDesc.Count != 1
            || description.MipLevels != 1
            || subresource >= description.ArraySize
            || description.Width == 0
            || description.Height == 0
        {
            return Err(Error::Unsupported(
                "incompatible D3D11 decoder texture or subresource".into(),
            ));
        }
        Ok(VideoData::Gpu(Arc::new(Surface {
            texture,
            array_slice: subresource,
            size: (description.Width, description.Height),
            identity: Arc::clone(&self.identity),
            _owner: owner,
        })))
    }
}

/// An owned NV12 decode surface and its decoder-sample lifetime guard.
#[derive(Debug)]
pub struct Surface {
    texture: ID3D11Texture2D,
    array_slice: u32,
    size: (u32, u32),
    identity: Arc<str>,
    _owner: AgileReference<IUnknown>,
}

impl Surface {
    /// Borrow the native single-mip texture containing the decoded picture.
    pub fn texture(&self) -> &ID3D11Texture2D {
        &self.texture
    }

    /// Return the decoded slice of the native texture array.
    pub fn array_slice(&self) -> u32 {
        self.array_slice
    }

    /// Return the coded texture dimensions, including any decoder padding.
    pub fn size(&self) -> (u32, u32) {
        self.size
    }
}

impl GpuResource for Surface {
    fn device_id(&self) -> &str {
        &self.identity
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}
