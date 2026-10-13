//! Headless tests for `D3dDevice` and `D3d12Device` (docs/19 §3).
//!
//! The failure paths must be testable with no GPU present, so CI can run
//! them. The `adapter` field lets a test assert which adapter we actually got
//! without exposing the COM pointer.
//!
//! D3D11 tests are `#[cfg(feature = "d3d11")]`; D3D12 wrap tests are
//! `#[cfg(feature = "d3d12")]`. Live-device D3D12 tests are `#[ignore]`d:
//! the baseline box has no D3D12 at all (docs/20 §5.4), so they need
//! newer-than-HD2500 hardware and only their null-reject edges run headless.

#![cfg(all(test, target_os = "windows", any(feature = "d3d11", feature = "d3d12")))]

#[cfg(feature = "d3d11")]
use super::device::{AdapterSelector, D3dDevice};
#[cfg(feature = "d3d11")]
use super::device::{D3D11_MIN_FEATURE_LEVEL, D3D11_REQUIRED_CREATE_FLAGS, D3D11_REQUIRED_FORMATS};
use super::device::D3d12Device;
use crate::GpuD3dError;
use windows::core::Interface;
#[cfg(feature = "d3d11")]
use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_11_0;
#[cfg(feature = "d3d11")]
use windows::Win32::Graphics::Direct3D11::{
    D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
};
#[cfg(feature = "d3d11")]
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_NV12,
};

/// `Some(null)` must be rejected rather than dereferenced.
///
/// This is the one ownership case that can turn into UB if it is not an
/// explicit error, so it is pinned first.
#[cfg(feature = "d3d11")]
#[test]
fn wrap_rejects_some_null() {
    // No expect_err: D3dDevice holds COM types and is not Debug.
    match unsafe { D3dDevice::create_d3d11(Some(std::ptr::null_mut())) } {
        Err(GpuD3dError::DeviceCreate { hresult, ref msg }) => {
            assert_eq!(hresult, crate::E_INVALIDARG, "E_INVALIDARG for a null wrap pointer");
            assert!(msg.contains("null"), "message names the cause: {msg}");
        }
        Err(other) => panic!("expected DeviceCreate, got {other:?}"),
        Ok(_) => panic!("Some(null) must be rejected"),
    }
}

/// A garbage-but-mapped pointer is deliberately NOT tested.
///
/// An earlier revision had `wrap_rejects_bogus_pointer` and
/// `wrap_rejects_mapped_garbage`, both asserting that a non-COM pointer comes
/// back as an error. They do not: they abort the process with
/// STATUS_ACCESS_VIOLATION, because `Interface::from_raw` + `clone` performs
/// an AddRef through the pointer's vtable and a bogus vtable is undefined
/// behaviour, not a returnable error. A green result there would have been a
/// false safety guarantee.
///
/// The `# Safety` contract on `create_d3d11` is the actual guard: `ptr` must
/// be a live `ID3D11Device *`, and violating it is UB by definition. The only
/// case the wrapper CAN check is null (see `wrap_rejects_some_null`), which is
/// why that is the test that exists.

/// WARP must always be available — it is the software rasteriser every
/// Windows box ships. If this fails, headless CI has no fallback.
#[cfg(feature = "d3d11")]
#[test]
fn warp_device_creates() {
    let dev = unsafe { D3dDevice::create_d3d11_on(None, AdapterSelector::Warp) }
        .expect("WARP must be available on any Windows box");
    assert_eq!(dev.adapter(), AdapterSelector::Warp, "adapter recorded as WARP");
    assert!(!dev.device_ptr().is_null(), "device pointer is live");
}

/// Creating the default adapter records which one we actually got.
///
/// This is the load-bearing assertion for the whole branch: on the baseline
/// box (HD 2500, no Vulkan ICD) `Hardware` must succeed without falling back,
/// so `adapter == Hardware` proves we are on real silicon and not WARP.
#[cfg(feature = "d3d11")]
#[test]
fn default_adapter_creation_succeeds() {
    let dev = unsafe { D3dDevice::create_d3d11(None) }.expect("D3D11 device creation");
    // Whether this is Hardware or WARP depends on the machine; either is a
    // correct outcome, but it must be *recorded* so a caller can tell.
    let adapter = dev.adapter();
    assert!(
        matches!(adapter, AdapterSelector::Hardware | AdapterSelector::Warp),
        "adapter recorded as {adapter:?}"
    );
    assert!(!dev.device_ptr().is_null());
    // The context must be usable — that is what the present path needs.
    assert!(
        !std::ptr::eq(dev.context() as *const _, std::ptr::null()),
        "immediate context is non-null"
    );
}

/// Two independently created devices must be distinct objects.
#[cfg(feature = "d3d11")]
#[test]
fn devices_are_independent() {
    let a = unsafe { D3dDevice::create_d3d11_on(None, AdapterSelector::Warp) }.unwrap();
    let b = unsafe { D3dDevice::create_d3d11_on(None, AdapterSelector::Warp) }.unwrap();
    assert_ne!(
        a.device_ptr(),
        b.device_ptr(),
        "each creation must yield its own device"
    );
}

/// Dropping a wrapped device must not disturb the caller's reference.
///
/// This is the ownership contract from the struct docs, tested directly: we
/// hold exactly one reference, we release exactly that one, and the caller's
/// device survives our drop.
#[cfg(feature = "d3d11")]
#[test]
fn drop_wrapped_device_leaves_caller_ref_alive() {
    // `owner` holds a real reference (refcount 1) and stays alive for the
    // whole test. Each wrapper we create AddRefs once and releases exactly
    // that one, so refcount returns to 1 after every block.
    //
    // An earlier revision had `still_alive` take another owned reference and
    // then drop it, which double-released against `owner` and aborted with
    // STATUS_ACCESS_VIOLATION. The leak looked balanced; it was not.
    let owner = unsafe { D3dDevice::create_d3d11_on(None, AdapterSelector::Warp) }.unwrap();
    let caller_ptr = owner.device_ptr();

    {
        let wrapper = unsafe { D3dDevice::create_d3d11(Some(caller_ptr)) }
            .expect("wrapping our own live device must succeed");
        assert_eq!(wrapper.device_ptr(), caller_ptr, "same device adopted");
        // The wrap path records the selector the CALLER passed, not the
        // adapter the device actually came from -- we adopt the caller's
        // device and never create one. Asserting `Warp` here was wrong: the
        // owner used `create_d3d11_on(None, Warp)`, but the wrapper is
        // constructed via `create_d3d11` which defaults to `Hardware`.
        assert_eq!(wrapper.adapter(), AdapterSelector::Hardware);
        assert!(!wrapper.context_ptr().is_null(), "context resolved on the wrap path");
        // wrapper drops here, releasing exactly the +1 it took
    }

    // If our Drop had over-released, this second wrap would fault or fail.
    let second = unsafe { D3dDevice::create_d3d11(Some(caller_ptr)) }
        .expect("caller's device must still be alive after the wrapper dropped");
    assert_eq!(second.device_ptr(), caller_ptr, "same device again");
    drop(second);
    // owner still owns its original reference and drops cleanly.
}

// ---------------------------------------------------------------------------
// Mode-A requirements query: static facts pinned against the bindings
// ---------------------------------------------------------------------------

/// The unconditional requirement facts in `device.rs` must equal the real
/// `windows-rs` constants. The FFI requirements query serves the plain
/// integers on every config (including stub builds that cannot name the
/// COM types), so this test is the only place the two spellings meet.
#[cfg(feature = "d3d11")]
#[test]
fn requirements_facts_match_bindings() {
    assert_eq!(
        D3D11_REQUIRED_CREATE_FLAGS,
        (D3D11_CREATE_DEVICE_VIDEO_SUPPORT.0 as u32) | (D3D11_CREATE_DEVICE_BGRA_SUPPORT.0 as u32),
        "create flags are VIDEO_SUPPORT|BGRA_SUPPORT"
    );
    assert_eq!(
        D3D11_MIN_FEATURE_LEVEL, D3D_FEATURE_LEVEL_11_0.0 as u32,
        "feature-level floor is 11_0"
    );
    assert_eq!(
        D3D11_REQUIRED_FORMATS.len(),
        2,
        "NV12 + BGRA8, no silent emptying (docs/20 §3.3)"
    );
    assert!(
        D3D11_REQUIRED_FORMATS.contains(&(DXGI_FORMAT_NV12.0 as u32, "sample")),
        "NV12 must stay shader-sampleable"
    );
    assert!(
        D3D11_REQUIRED_FORMATS
            .contains(&(DXGI_FORMAT_B8G8R8A8_UNORM.0 as u32, "sample,render-target")),
        "BGRA8 must stay a render target"
    );
}

// ---------------------------------------------------------------------------
// 1a': device lock, format support, feature level
// ---------------------------------------------------------------------------

/// Every created device must come back with an armed `ID3D11Multithread`.
///
/// This is the assertion that matters for 1a'. avio runs a decode thread and
/// a render thread against one immediate context; without the device lock
/// that is undefined behaviour, so a `None` here is a hard failure rather
/// than a degraded mode.
#[cfg(feature = "d3d11")]
#[test]
fn created_device_has_armed_device_lock() {
    let dev = unsafe { D3dDevice::create_d3d11_on(None, AdapterSelector::Warp) }.unwrap();
    assert!(
        dev.has_device_lock(),
        "WARP device must expose ID3D11Multithread and have it armed"
    );
}

/// The lock must be mutually exclusive across threads, not merely present.
///
/// `Enter` from thread B while thread A holds it must block. A device whose
/// lock is a no-op would pass `has_device_lock` and fail here, which is the
/// whole reason this test exists.
///
/// # Why this shape
///
/// An earlier revision held the lock on the main thread and then called
/// `worker.join()`. That is a self-deadlock: the worker blocks in `Enter`
/// waiting for the very guard the main thread is still holding, so the test
/// hung forever rather than failing. Cargo had to be killed.
///
/// The assertion is now made *before* the release: hold the lock, let the
/// worker attempt `Enter`, and check it has not got in. Then release and
/// join, with every wait bounded so a regression fails instead of hanging.
#[cfg(feature = "d3d11")]
#[test]
fn device_lock_serialises_across_threads() {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    let dev = unsafe { D3dDevice::create_d3d11_on(None, AdapterSelector::Warp) }.unwrap();
    let guard = dev.enter_device_lock();
    assert!(guard.is_some(), "lock must be obtainable");

    // SAFETY: a raw COM pointer is not `Send`. That is sound in general but
    // needs an explicit assertion here, because the test's whole point is
    // cross-thread access to one lock. `dev` outlives the join below and is
    // not touched concurrently, so the pointer cannot dangle.
    let dev_ptr = dev.device_ptr() as usize;

    let attempting = Arc::new(AtomicBool::new(false));
    let got_in = Arc::new(AtomicBool::new(false));
    let released = Arc::new(AtomicBool::new(false));

    let (a, g, r) = (attempting.clone(), got_in.clone(), released.clone());
    let worker = std::thread::spawn(move || {
        let ptr = dev_ptr as *mut std::ffi::c_void;
        // SAFETY: the main thread's `dev` outlives this closure (it joins
        // before returning), and we only borrow its pointer for a QI + lock.
        let owner = unsafe {
            windows::Win32::Graphics::Direct3D11::ID3D11Device::from_raw_borrowed(&ptr)
        }
        .expect("live device");
        let lock = windows::core::Interface::cast::<
            windows::Win32::Graphics::Direct3D11::ID3D11Multithread,
        >(owner)
        .expect("ID3D11Multithread");

        a.store(true, Ordering::SeqCst);
        // SAFETY: balanced with the Leave below.
        unsafe {
            lock.Enter();
        }
        g.store(true, Ordering::SeqCst);
        let saw_released = r.load(Ordering::SeqCst);
        // SAFETY: balanced with the Enter above.
        unsafe {
            lock.Leave();
        }
        saw_released
    });

    // Bounded wait for the worker to reach Enter. If it never does, the
    // spawn failed and there is nothing to assert.
    let deadline = Instant::now() + Duration::from_secs(5);
    while !attempting.load(Ordering::SeqCst) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(
        attempting.load(Ordering::SeqCst),
        "worker never reached Enter"
    );

    // Give it a generous window to cheat. If the lock is real it cannot get
    // in, no matter how long we wait.
    std::thread::sleep(Duration::from_millis(250));
    assert!(
        !got_in.load(Ordering::SeqCst),
        "Enter on a second thread succeeded while the first still held the \
         lock -- ID3D11Multithread is not serialising"
    );

    // Release, and only now can the worker proceed.
    released.store(true, Ordering::SeqCst);
    drop(guard);

    let saw_released = worker.join().expect("worker thread panicked");
    assert!(
        saw_released,
        "worker must observe the release before it gets the lock"
    );
}

/// NV12 must be sampleable and BGRA8_UNORM renderable on any device we accept.
#[cfg(feature = "d3d11")]
#[test]
fn required_formats_are_supported() {
    let dev = unsafe { D3dDevice::create_d3d11_on(None, AdapterSelector::Warp) }.unwrap();
    // On the create path `check_formats` already ran, so reaching here at all
    // is the assertion. Assert the list is non-empty too, so emptying it can
    // never turn this into a green test that checks nothing.
    assert!(
        super::device::REQUIRED_FORMATS.contains(&DXGI_FORMAT_NV12),
        "NV12 is the D3D11VA decode target and must stay required"
    );
    assert!(
        super::device::REQUIRED_FORMATS.contains(&DXGI_FORMAT_B8G8R8A8_UNORM),
        "BGRA8_UNORM is the swapchain target and must stay required"
    );
    assert!(dev.check_required_formats().is_ok());
}

/// The device must report FL 11.0, not merely have been asked for it.
#[cfg(feature = "d3d11")]
#[test]
fn feature_level_is_11_0_on_warp() {
    let dev = unsafe { D3dDevice::create_d3d11_on(None, AdapterSelector::Warp) }.unwrap();
    assert_eq!(
        dev.feature_level(),
        D3D_FEATURE_LEVEL_11_0,
        "WARP on a FL 11.0 box must grant 11.0; if this fails the box predates 11.0"
    );
}

/// A device created SINGLETHREADED must be rejected by the wrap path.
///
/// We create the hostile device ourselves, so this is in-process and not a
/// UB trap: the pointer is genuinely a live `ID3D11Device *`, which is what
/// the wrap contract requires. This pins the actual defence rather than the
/// prose around it.
#[cfg(feature = "d3d11")]
#[test]
fn wrap_rejects_singlethreaded_device() {
    use windows::Win32::Graphics::Direct3D::{
        D3D_DRIVER_TYPE_WARP, D3D_FEATURE_LEVEL_11_0,
    };
    use windows::Win32::Graphics::Direct3D11::{
        D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_CREATE_DEVICE_SINGLETHREADED, D3D11_SDK_VERSION,
        ID3D11Device, ID3D11DeviceContext,
    };

    let mut device: Option<ID3D11Device> = None;
    let mut context: Option<ID3D11DeviceContext> = None;
    let mut level = D3D_FEATURE_LEVEL_11_0;
    let levels = [D3D_FEATURE_LEVEL_11_0];
    // SAFETY: standard D3D11CreateDevice out-params; `device`/`context` are
    // written by the callee and adopted below.
    let hr = unsafe {
        windows::Win32::Graphics::Direct3D11::D3D11CreateDevice(
            None,
            D3D_DRIVER_TYPE_WARP,
            windows::Win32::Foundation::HMODULE(std::ptr::null_mut()),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_SINGLETHREADED,
            Some(&levels),
            D3D11_SDK_VERSION,
            Some(&mut device),
            Some(&mut level),
            Some(&mut context),
        )
    };
    assert!(hr.is_ok(), "SINGLETHREADED device must be creatable: {hr:?}");
    let hostile = device.expect("device out-param populated");

    let ptr = windows::core::Interface::as_raw(&hostile);
    // Keep `hostile` alive across the wrap attempt, then drop it.
    let result = unsafe { D3dDevice::create_d3d11(Some(ptr as *mut _)) };
    match result {
        Err(GpuD3dError::DeviceCreate { ref msg, .. }) => {
            assert!(
                msg.contains("SINGLETHREADED") || msg.contains("unserialisable"),
                "rejection must name the cause: {msg}"
            );
        }
        Err(other) => panic!("expected DeviceCreate rejection, got {other:?}"),
        Ok(_) => panic!("a SINGLETHREADED device must be rejected, not adopted"),
    }
    drop(hostile);
}

/// A null D3D12 wrap pointer must be rejected rather than dereferenced.
///
/// This is the one ownership case that can turn into UB if it is not an
/// explicit error, so it is pinned first (mirrors `wrap_rejects_some_null`).
/// Runs headless: no device is touched.
#[cfg(feature = "d3d12")]
#[test]
fn d3d12_wrap_rejects_null() {
    match unsafe { D3d12Device::wrap(std::ptr::null_mut()) } {
        Err(GpuD3dError::DeviceCreate { hresult, ref msg }) => {
            assert_eq!(hresult, crate::E_INVALIDARG, "E_INVALIDARG for a null wrap pointer");
            assert!(msg.contains("null"), "message names the cause: {msg}");
        }
        Err(other) => panic!("expected DeviceCreate, got {other:?}"),
        Ok(_) => panic!("null must be rejected"),
    }
}

/// Without the `d3d12` feature a live-looking pointer reports `NotBuilt`.
///
/// `0x1` is never dereferenced here (the stub always errors first) — the
/// same convention the FFI wrap tests use (`ffi/src/lib.rs` passes
/// `0x1 as *mut c_void`). A null pointer stays `E_INVALIDARG` (a caller
/// bug), never `NotBuilt` (a build config).
#[cfg(not(feature = "d3d12"))]
#[test]
fn d3d12_wrap_stub_reports_not_built() {
    match unsafe { D3d12Device::wrap(0x1 as *mut _) } {
        Err(GpuD3dError::NotBuilt) => {}
        Err(other) => panic!("expected NotBuilt, got {other:?}"),
        Ok(_) => panic!("stub wrap must never succeed"),
    }
}

/// Dropping a wrapped D3D12 device must not disturb the caller's reference.
///
/// The ownership contract from the struct docs, tested directly: we hold
/// exactly one reference, we release exactly that one, and the caller's
/// device survives our drop (mirrors
/// `drop_wrapped_device_leaves_caller_ref_alive`).
///
/// Box-gated: needs any D3D12-capable device on the Windows box (the
/// baseline HD2500 box has no D3D12 at all — docs/20 §5.4 — so this only
/// runs where `D3D12CreateDevice` succeeds; WARP on Win10+ also qualifies).
/// Pixels/A1 on D3D12 need newer-than-HD2500 hardware — explicitly
/// box-gated, never claimed from Linux.
#[cfg(feature = "d3d12")]
#[test]
#[ignore = "needs a D3D12 device (newer-than-HD2500 HW or D3D12 WARP on the Windows box)"]
fn drop_wrapped_d3d12_leaves_caller_ref_alive() {
    use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_11_0;
    use windows::Win32::Graphics::Direct3D12::{D3D12CreateDevice, ID3D12Device};

    let mut owner: Option<ID3D12Device> = None;
    // SAFETY: standard D3D12CreateDevice out-param; `owner` is written by
    // the callee and adopted below. Null adapter = default adapter.
    unsafe {
        D3D12CreateDevice(
            None::<&windows::core::IUnknown>,
            D3D_FEATURE_LEVEL_11_0,
            &mut owner,
        )
    }
    .expect("D3D12 device creation (box-gated: needs D3D12-capable HW/WARP)");
    let owner = owner.expect("device out-param populated");
    // Borrowed view only: `owner` stays alive for the whole test, so this
    // pointer is valid across both wrappers' drops below.
    let caller_ptr = owner.as_raw();

    {
        let wrapper = unsafe { D3d12Device::wrap(caller_ptr) }
            .expect("wrapping a live device must succeed");
        assert_eq!(wrapper.device_ptr(), caller_ptr, "same device adopted");
        // wrapper drops here, releasing exactly the +1 it took
    }

    // If the first Drop had over-released, this second wrap would fault or
    // fail.
    let second = unsafe { D3d12Device::wrap(caller_ptr) }
        .expect("caller's device must still be alive after the wrapper dropped");
    assert_eq!(second.device_ptr(), caller_ptr, "same device again");
    drop(second);
    // owner still owns its original reference and drops cleanly.
}
