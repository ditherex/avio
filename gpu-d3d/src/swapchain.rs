//! DXGI swapchain wrapper.
//!
//! Step 1b of `docs/22-d3d11-full-path-plan.md`; build order step 2 of
//! `docs/22-d3d11-full-path-plan.md` §4.
//!
//! Oracle: mpv `video/out/gpu/d3d11_helpers.c` (`mp_d3d11_create_swapchain`,
//! `create_swapchain_1_2`, `update_swapchain_format`) and
//! `video/out/d3d11/context.c` (`resize`, `get_backbuffer`,
//! `d3d11_swap_buffers`). Headers say what is legal; those two files say
//! what is correct. Every deliberate divergence is called out below.

use crate::GpuD3dError;

/// Flip-model swapchain depth for Pixel 0: one front + one back buffer.
/// mpv sizes this as `swapchain_depth + 1` (`context.c` init); avio has no
/// consumer-depth option yet, so the double-buffered constant stands in.
#[cfg(feature = "d3d11")]
const BUFFER_COUNT: u32 = 2;

/// A DXGI swapchain for a single Win32 window.
pub struct DxgiSwapchain {
    #[cfg(not(any(feature = "d3d11", feature = "d3d12")))]
    _private: (),
    /// The live flip-model swapchain. `None` never occurs on a successfully
    /// constructed value; the `Option` exists so a future `destroy` can
    /// release before drop without `mem::replace` gymnastics.
    #[cfg(feature = "d3d11")]
    swapchain: windows::Win32::Graphics::Dxgi::IDXGISwapChain1,
    #[cfg(feature = "d3d11")]
    width: u32,
    #[cfg(feature = "d3d11")]
    height: u32,
    #[cfg(all(feature = "d3d12", not(feature = "d3d11")))]
    _private: (),
}

impl DxgiSwapchain {
    /// Create a DXGI swapchain for the window `hwnd`, or resize the
    /// (caller-held) swapchain contract to `width` x `height`.
    ///
    /// `hwnd` is the window's `HWND` passed through as `*mut c_void` so the
    /// library never names a windowing type: the FFI surface stays
    /// `*mut c_void` and only this module and the `d3d11_window` example
    /// know it is an `HWND` (docs/22 §3). Must be non-null.
    ///
    /// Chain (mpv `d3d11_helpers.c:891-975`, `mp_d3d11_create_swapchain`):
    /// `ID3D11Device` → QI `IDXGIDevice` → `GetParent` `IDXGIAdapter` →
    /// `GetParent` `IDXGIFactory1` → QI `IDXGIFactory2` — the factory is
    /// derived from the device, never `CreateDXGIFactory2` directly, so the
    /// swapchain is born on the device's own adapter. Then
    /// `CreateSwapChainForHwnd` + `MakeWindowAssociation` (suppress DXGI's
    /// Alt+Enter / fullscreen hijack, `:952-954`).
    ///
    /// # Swapchain format: BGRA, not mpv's initial RGBA — verdict
    ///
    /// mpv *creates* with `DXGI_FORMAT_R8G8B8A8_UNORM` and then fixes up via
    /// `ResizeBuffers` after probing the output (`configure_created_swapchain`
    /// + `query_output_format_and_colorspace`: 8-bit outputs stay RGBA8,
    /// >8-bit go `R10G10B10A2`; either may be user-overridden, and `bgra8`
    /// is an explicit `d3d11-output-format` choice —
    /// `video/out/d3d11/context.c:74-77`). So RGBA8 is mpv's *default*, not
    /// a requirement: both channel orders are first-class swapchain formats
    /// there.
    ///
    /// avio picks `DXGI_FORMAT_B8G8R8A8_UNORM` because the device this
    /// swapchain is built from already gates BGRA and nothing else:
    /// `device.rs` creates with `D3D11_CREATE_DEVICE_BGRA_SUPPORT` and
    /// `check_formats` fails closed unless BGRA8 is render-target-capable.
    /// Creating RGBA8 here would need a second, currently non-existent,
    /// render-target gate for RGBA8 — a format we have probed nothing
    /// about. BGRA is the format we *know* presents. If a 10-bit output
    /// probe ever lands (mpv's `BitsPerColor > 8` branch), it goes through
    /// the same `ResizeBuffers` fixup entry as `resize` below, not through
    /// a second creation format.
    pub fn create_or_resize(
        device: &super::device::D3dDevice,
        hwnd: *mut std::ffi::c_void,
        width: u32,
        height: u32,
    ) -> Result<Self, GpuD3dError> {
        #[cfg(not(any(feature = "d3d11", feature = "d3d12")))]
        {
            let _ = (device, hwnd, width, height);
            return Err(GpuD3dError::NotBuilt);
        }
        #[cfg(all(feature = "d3d12", not(feature = "d3d11")))]
        {
            let _ = (device, hwnd, width, height);
            return Err(GpuD3dError::Swapchain {
                hresult: crate::E_NOTIMPL,
                msg: "d3d12 swapchain tail is not built in Phase 4".into(),
            });
        }
        #[cfg(feature = "d3d11")]
        {
            Self::create_d3d11(device, hwnd, width, height)
        }
    }

    /// Resize the swapchain's buffers to `width` x `height`, keeping the
    /// creation format and buffer count.
    ///
    /// This is mpv `context.c:152-165` (`resize`): `ResizeBuffers(0, w, h,
    /// UNKNOWN, 0)` — buffer count 0 and format UNKNOWN mean "keep what
    /// creation set". mpv refuses to resize while a backbuffer wrapper is
    /// alive (`p->backbuffer` guard); avio upholds the same invariant by
    /// construction — `backbuffer_texture` handles are never stored, every
    /// `GetBuffer` result drops at the end of its frame, so no live
    /// reference can exist when `resize` runs. If a stored backbuffer ever
    /// appears, add mpv's explicit guard here first.
    #[cfg(feature = "d3d11")]
    pub fn resize(&mut self, width: u32, height: u32) -> Result<(), GpuD3dError> {
        use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_UNKNOWN;
        use windows::Win32::Graphics::Dxgi::DXGI_SWAP_CHAIN_FLAG;

        let (w, h) = (width.max(1), height.max(1));
        // SAFETY: `self.swapchain` is a live swapchain; ResizeBuffers only
        // touches its own buffers.
        unsafe {
            self.swapchain
                .ResizeBuffers(0, w, h, DXGI_FORMAT_UNKNOWN, DXGI_SWAP_CHAIN_FLAG(0))
        }.map_err(
            |e| GpuD3dError::Swapchain {
                hresult: hr_to_u32(e.code().0),
                msg: format!("ResizeBuffers({w}x{h}) failed: {e}"),
            },
        )?;
        self.width = w;
        self.height = h;
        Ok(())
    }

    /// Present the current backbuffer with the given vsync interval.
    ///
    /// mpv `context.c:283-293` (`d3d11_swap_buffers`): `Present(interval, 0)`
    /// after flushing the render context and freeing the backbuffer wrapper.
    /// avio's `clear` drops its wrapper before returning, so by the time
    /// `present` runs there is nothing left to free — same ordering, no
    /// missing step. `sync_interval` 1 = vsync (mpv default,
    /// `d3d11-sync-interval`); 0 = immediate.
    ///
    /// `Present` returns a bare `HRESULT`, not a `Result` (windows-rs 0.62.2
    /// binding; docs/20 Part 2) — so this is `is_err()`/`ok()`, never `?`.
    #[cfg(feature = "d3d11")]
    pub fn present(&self, sync_interval: u32) -> Result<(), GpuD3dError> {
        use windows::Win32::Graphics::Dxgi::DXGI_PRESENT;
        // SAFETY: `self.swapchain` is live; Present only reads it.
        let hr = unsafe { self.swapchain.Present(sync_interval, DXGI_PRESENT(0)) };
        if hr.is_err() {
            return Err(GpuD3dError::Swapchain {
                hresult: hr_to_u32(hr.0),
                msg: format!("Present(interval={sync_interval}) failed: {hr:?}"),
            });
        }
        Ok(())
    }

    /// Blit one imported D3D11 frame to the backbuffer and present (Pixel-2
    /// tail): `GetBuffer(0)` → `converter.blt(...)` → drop backbuffer →
    /// `present(sync_interval)`.
    ///
    /// The backbuffer wrapper lives only inside this call, so mpv's
    /// no-live-backbuffer-at-resize invariant (`context.c:157-160`) holds by
    /// construction — same rule `clear` follows. The device lock is taken
    /// inside `blt` (Track-B finding); `GetBuffer`/`Present` need none.
    /// Geometry mismatch is `blt`'s fail-closed error (recreate the
    /// converter), never a stretched frame.
    #[cfg(feature = "d3d11")]
    pub fn present_frame(
        &self,
        device: &super::device::D3dDevice,
        converter: &super::converter::VideoConverter,
        frame: &super::frame::D3dFrame,
        sync_interval: u32,
    ) -> Result<(), GpuD3dError> {
        use windows::core::Interface as _;
        use windows::Win32::Graphics::Direct3D11::ID3D11Texture2D;

        // SAFETY: `self.swapchain` is a live flip-model swapchain; buffer 0
        // always exists on one (`clear` precedent).
        let backbuffer: ID3D11Texture2D =
            unsafe { self.swapchain.GetBuffer(0) }.map_err(|e| GpuD3dError::Swapchain {
                hresult: hr_to_u32(e.code().0),
                msg: format!("present_frame: GetBuffer(0) failed: {e}"),
            })?;
        // SAFETY: `backbuffer` is live; it drops at scope end, before
        // `present` runs below.
        let backbuffer_ptr = backbuffer.as_raw();
        // SAFETY: `backbuffer_ptr` is a live texture on the shared device
        // (`blt` contract); null is a clean error inside `blt`.
        unsafe { converter.blt(device, frame, backbuffer_ptr) }.map_err(|e| {
            GpuD3dError::Swapchain {
                hresult: crate::E_FAIL,
                msg: format!("present_frame: converter blt failed: {e}"),
            }
        })?;
        drop(backbuffer);
        self.present(sync_interval)
    }

    /// Stub `present_frame` — same signature so callers compile on every
    /// config; always "not built".
    #[cfg(not(feature = "d3d11"))]
    pub fn present_frame(
        &self,
        device: &super::device::D3dDevice,
        converter: &super::converter::VideoConverter,
        frame: &super::frame::D3dFrame,
        sync_interval: u32,
    ) -> Result<(), GpuD3dError> {
        let _ = (self, device, converter, frame, sync_interval);
        Err(GpuD3dError::NotBuilt)
    }

    /// Clear the swapchain backbuffer to a solid color (Pixel-0 helper).
    ///
    /// `GetBuffer(0)` → `CreateRenderTargetView` → immediate-context
    /// `ClearRenderTargetView`, all inside the device's own multithread lock
    /// (`device.rs:363-371` — every immediate-context call happens under
    /// it). The backbuffer wrapper drops before return, preserving the
    /// `resize` no-live-backbuffer invariant above. The converter (Track C)
    /// replaces this with `VideoProcessorBlt` into the same backbuffer;
    /// the RTV path stays only for the Pixel-0 harness.
    #[cfg(feature = "d3d11")]
    pub fn clear(
        &self,
        device: &super::device::D3dDevice,
        color: [f32; 4],
    ) -> Result<(), GpuD3dError> {
        use windows::Win32::Graphics::Direct3D11::{
            ID3D11RenderTargetView, ID3D11Texture2D,
        };

        let _guard = device.enter_device_lock();
        // `enter_device_lock` is `None` only if creation tolerated a device
        // without `ID3D11Multithread`, which `device.rs` permits solely on
        // the create path as a reported (`has_device_lock`) condition. A
        // lockless clear would race the decode thread's context use, so
        // fail closed instead of presenting unsynchronised.
        if _guard.is_none() {
            return Err(GpuD3dError::Swapchain {
                hresult: crate::E_FAIL,
                msg: "device has no ID3D11Multithread lock; refusing unsynchronised clear".into(),
            });
        }

        // SAFETY: `self.swapchain` is a live flip-model swapchain; buffer 0
        // always exists on one.
        let backbuffer: ID3D11Texture2D =
            unsafe { self.swapchain.GetBuffer(0) }.map_err(|e| GpuD3dError::Swapchain {
                hresult: hr_to_u32(e.code().0),
                msg: format!("GetBuffer(0) failed: {e}"),
            })?;

        let d3d = borrow_device(device)?;

        let mut rtv: Option<ID3D11RenderTargetView> = None;
        // SAFETY: `d3d` borrows the live device; `backbuffer` is a live
        // texture from our own swapchain; default desc (`None`) requests a
        // full-resource BGRA8 view, matching the creation format.
        unsafe { d3d.CreateRenderTargetView(&backbuffer, None, Some(&mut rtv)) }.map_err(
            |e| GpuD3dError::Swapchain {
                hresult: hr_to_u32(e.code().0),
                msg: format!("CreateRenderTargetView failed: {e}"),
            },
        )?;
        let rtv = rtv.ok_or(GpuD3dError::Swapchain {
            hresult: crate::E_FAIL,
            msg: "CreateRenderTargetView succeeded but returned no view".into(),
        })?;

        // SAFETY: `rtv` is a live view on our backbuffer; the device lock
        // above serialises this against decode-thread context use. Drops
        // (backbuffer, rtv) at scope end, before any later `present`.
        // `GetImmediateContext` returns an owned reference to the per-device
        // singleton (device.rs:140-155 — never QI the context); the extra
        // AddRef/Release pair nets zero within this scope.
        let context = unsafe { d3d.GetImmediateContext() }.map_err(|e| {
            GpuD3dError::Swapchain {
                hresult: hr_to_u32(e.code().0),
                msg: format!("GetImmediateContext failed: {e}"),
            }
        })?;
        unsafe { context.ClearRenderTargetView(&rtv, &color) };
        Ok(())
    }

    /// Current buffer width, as last created or resized.
    #[cfg(feature = "d3d11")]
    pub fn width(&self) -> u32 {
        self.width
    }

    /// Current buffer height, as last created or resized.
    #[cfg(feature = "d3d11")]
    pub fn height(&self) -> u32 {
        self.height
    }

    /// Build the factory-from-device chain and create the swapchain.
    #[cfg(feature = "d3d11")]
    fn create_d3d11(
        device: &super::device::D3dDevice,
        hwnd: *mut std::ffi::c_void,
        width: u32,
        height: u32,
    ) -> Result<Self, GpuD3dError> {
        use windows::core::Interface as _;
        use windows::Win32::Foundation::HWND;
        use windows::Win32::Graphics::Dxgi::Common::{
            DXGI_ALPHA_MODE_UNSPECIFIED, DXGI_FORMAT_B8G8R8A8_UNORM,
            DXGI_SAMPLE_DESC,
        };
        use windows::Win32::Graphics::Dxgi::{
            IDXGIAdapter, IDXGIDevice, IDXGIFactory, IDXGIFactory1,
            IDXGIFactory2, IDXGIOutput, IDXGISwapChain1, DXGI_MWA_NO_ALT_ENTER,
            DXGI_MWA_NO_PRINT_SCREEN, DXGI_MWA_NO_WINDOW_CHANGES,
            DXGI_SCALING_STRETCH, DXGI_SWAP_CHAIN_DESC1,
            DXGI_SWAP_EFFECT_FLIP_DISCARD, DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
            DXGI_USAGE_RENDER_TARGET_OUTPUT,
        };

        if hwnd.is_null() {
            return Err(GpuD3dError::Swapchain {
                hresult: crate::E_INVALIDARG,
                msg: "hwnd was null; a live window handle is required".into(),
            });
        }
        // windows-rs has no raw-window-handle bridge (docs/20 Part 2): the
        // `HWND` tuple struct wraps the raw pointer directly.
        let hwnd = HWND(hwnd);
        // mpv substitutes 1x1 for a zero-sized window
        // (`d3d11_helpers.c` DESC initialisers); a 0-extent swapchain is a
        // creation failure, not a resize case.
        let (w, h) = (width.max(1), height.max(1));

        let d3d = borrow_device(device)?;

        // Factory derives from the device (mpv `d3d11_helpers.c:903-921`):
        // device → IDXGIDevice → adapter → factory → IDXGIFactory2. Never
        // `CreateDXGIFactory2` directly: that can hand back a factory on a
        // different adapter than the device.
        let dxgi_dev = d3d.cast::<IDXGIDevice>().map_err(|e| {
            GpuD3dError::Swapchain {
                hresult: hr_to_u32(e.code().0),
                msg: format!("device QI IDXGIDevice failed: {e}"),
            }
        })?;
        // SAFETY: both objects are live (`d3d` borrows the caller's device,
        // `dxgi_dev` is freshly QI'd from it); GetParent only reads.
        let adapter: IDXGIAdapter =
            unsafe { dxgi_dev.GetParent() }.map_err(|e| GpuD3dError::Swapchain {
                hresult: hr_to_u32(e.code().0),
                msg: format!("IDXGIDevice::GetParent(adapter) failed: {e}"),
            })?;
        // SAFETY: `adapter` is live; same read-only contract.
        let factory1: IDXGIFactory1 =
            unsafe { adapter.GetParent() }.map_err(|e| GpuD3dError::Swapchain {
                hresult: hr_to_u32(e.code().0),
                msg: format!("IDXGIAdapter::GetParent(factory) failed: {e}"),
            })?;
        let factory2: IDXGIFactory2 =
            factory1.cast().map_err(|e| GpuD3dError::Swapchain {
                hresult: hr_to_u32(e.code().0),
                msg: format!(
                    "QI IDXGIFactory2 failed (pre-Win8 DXGI cannot do flip-model; \
                     the Win7 bitblt fallback is a follow-up, not this branch): {e}"
                ),
            })?;

        // `Scaling`/`AlphaMode` left at their zero defaults (STRETCH /
        // UNSPECIFIED — both are the 0 discriminants, verified in the
        // windows-rs 0.62.2 bindings); `SampleDesc.Count = 1` (no MSAA on a
        // flip-model swapchain); usage is render-target-output only — mpv
        // adds SHADER_INPUT | UNORDERED_ACCESS for its shader present path
        // (`context.c` init), but the Pixel-0 clear and the Track-C
        // `VideoProcessorBlt` converter both target the backbuffer as an RTV,
        // so the extra flags wait for a consumer that needs them.
        let mut desc = DXGI_SWAP_CHAIN_DESC1 {
            Width: w,
            Height: h,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            Stereo: false.into(),
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
            BufferCount: BUFFER_COUNT,
            Scaling: DXGI_SCALING_STRETCH,
            SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
            AlphaMode: DXGI_ALPHA_MODE_UNSPECIFIED,
            Flags: 0,
        };

        // FLIP_DISCARD needs Win10+; retry once as FLIP_SEQUENTIAL (the
        // Win8 flip model) before failing. This mirrors mpv's "retry with a
        // lesser model" shape (`create_swapchain_1_2` caller's flip→bitblt
        // retry) without needing OS-version APIs, and the chosen effect is
        // observable via GetDesc rather than assumed.
        // SAFETY: `d3d` borrows the live device; `hwnd` is the caller's live
        // window; `desc` is a fully initialised local; NULL fullscreen-desc
        // and NULL output-restriction select windowed-on-current-output,
        // exactly mpv's `CreateSwapChainForHwnd(..., window, &desc, NULL,
        // NULL, ...)` call.
        let swapchain: IDXGISwapChain1 = unsafe {
            factory2.CreateSwapChainForHwnd(
                &d3d,
                hwnd,
                &desc,
                None,
                None::<&IDXGIOutput>,
            )
        }
        .or_else(|first| {
            desc.SwapEffect = DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL;
            // SAFETY: same contract as the first attempt.
            unsafe {
                factory2.CreateSwapChainForHwnd(
                    &d3d,
                    hwnd,
                    &desc,
                    None,
                    None::<&IDXGIOutput>,
                )
            }
            .map_err(|second| (first, second))
        })
        .map_err(|(first, second)| GpuD3dError::Swapchain {
            hresult: hr_to_u32(second.code().0),
            msg: format!(
                "CreateSwapChainForHwnd failed (FLIP_DISCARD: {first}; \
                 FLIP_SEQUENTIAL retry: {second})"
            ),
        })?;

        // Stop DXGI hooking Alt+Enter / fullscreen transitions on our window
        // (mpv `d3d11_helpers.c:952-954`). mpv ignores this HRESULT; avio
        // warns rather than failing — a missed association only affects
        // Alt+Enter handling, never pixels.
        //
        // Note the v1 factory: association lives on `IDXGIFactory`, and the
        // chain already holds one, so no second QI is needed.
        let factory: IDXGIFactory = factory1.cast().map_err(|e| GpuD3dError::Swapchain {
            hresult: hr_to_u32(e.code().0),
            msg: format!("QI IDXGIFactory for MakeWindowAssociation failed: {e}"),
        })?;
        // SAFETY: `factory` derives from the live chain; `hwnd` is live.
        if let Err(e) = unsafe {
            factory.MakeWindowAssociation(
                hwnd,
                DXGI_MWA_NO_WINDOW_CHANGES | DXGI_MWA_NO_ALT_ENTER | DXGI_MWA_NO_PRINT_SCREEN,
            )
        } {
            tracing::warn!("MakeWindowAssociation failed (Alt+Enter stays hooked): {e}");
        }

        Ok(Self {
            swapchain,
            width: w,
            height: h,
        })
    }
}

/// Borrow the caller's `ID3D11Device` without disturbing its refcount.
///
/// `D3dDevice::device_ptr` is a borrowed view (valid while `device` is
/// alive); `from_raw_borrowed` performs no AddRef and its `&ID3D11Device`
/// result carries no Drop, so the caller's count is untouched. This is the
/// read-only analogue of `device.rs:adopt_device` — which must NOT be used
/// here, since adopting AddRefs a reference this module would then leak or
/// prematurely release.
///
/// # Safety
///
/// The returned borrow is valid only while `device` is alive; never
/// `mem::transmute` it into an owned handle.
#[cfg(feature = "d3d11")]
fn borrow_device(
    device: &super::device::D3dDevice,
) -> Result<
    windows::Win32::Graphics::Direct3D11::ID3D11Device,
    GpuD3dError,
> {
    use windows::core::Interface;
    use windows::Win32::Graphics::Direct3D11::ID3D11Device;

    let raw = device.device_ptr();
    if raw.is_null() {
        return Err(GpuD3dError::Swapchain {
            hresult: crate::E_INVALIDARG,
            msg: "device pointer was null".into(),
        });
    }
    // SAFETY: `raw` is a live ID3D11Device* borrowed from `device`
    // (`device_ptr` contract), and the clone below AddRefs exactly one
    // reference owned by this function's scope — released on drop at the
    // end of the enclosing call, so no net refcount change outlives us.
    // (A pure `&`-borrow return would be preferable, but the windows-rs
    // `from_raw_borrowed` borrow cannot name the caller's lifetime through
    // the raw pointer; one scoped AddRef/Release pair nets zero.)
    let borrowed = unsafe { ID3D11Device::from_raw_borrowed(&raw) }.ok_or(
        GpuD3dError::Swapchain {
            hresult: crate::E_INVALIDARG,
            msg: "device pointer was null".into(),
        },
    )?;
    Ok(borrowed.clone())
}

#[cfg(feature = "d3d11")]
fn hr_to_u32(hr: i32) -> u32 {
    hr as u32
}
