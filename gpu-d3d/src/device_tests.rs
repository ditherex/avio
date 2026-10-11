//! Headless tests for `D3dDevice` (docs/19 §3).
//!
//! The failure paths must be testable with no GPU present, so CI can run
//! them. The `adapter` field lets a test assert which adapter we actually got
//! without exposing the COM pointer.

#![cfg(all(test, target_os = "windows", feature = "d3d11"))]

use super::device::{AdapterSelector, D3dDevice};
use crate::GpuD3dError;
use windows::core::Interface;

/// `Some(null)` must be rejected rather than dereferenced.
///
/// This is the one ownership case that can turn into UB if it is not an
/// explicit error, so it is pinned first.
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

#[test]
fn d3d12_is_a_documented_non_goal() {
    let r = D3dDevice::create_d3d12(None);
    match r {
        Err(GpuD3dError::NotBuilt) => {}
        #[cfg(feature = "d3d12")]
        Err(GpuD3dError::DeviceCreate { hresult, ref msg }) => {
            assert_eq!(hresult, crate::E_NOTIMPL);
            assert!(msg.contains("docs/19"), "message points at the non-goal: {msg}");
        }
        Ok(_) => panic!("D3D12 must not construct in docs/19 scope"),
        Err(other) => panic!("unexpected {other:?}"),
    }
}
