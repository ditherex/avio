//! D3D11 GPU-sync helper: event-query wait (T-D11-06).
//!
//! [`wait_for_event`] brackets previously queued immediate-context work with a
//! `D3D11_QUERY_EVENT` marker (`CreateQuery` → `End`) and then polls the raw
//! `GetData` HRESULT until it reports completion. It is the sync primitive the
//! Tier-1 staging readback will use to prove "copy drained" without relying on
//! `Map`'s blocking behaviour alone.
//!
//! # Why the raw vtable call
//!
//! The safe windows-rs 0.62.2 `GetData` binding applies `HRESULT::ok()`, whose
//! `is_ok` is `self.0 >= 0` (`windows-result` 0.4.1 `hresult.rs:12`). `S_FALSE`
//! (1, "not yet complete") therefore collapses into `Ok(())` and "pending"
//! becomes indistinguishable from "done". The raw
//! `ID3D11DeviceContext_Vtbl.GetData` call below preserves the real
//! three-state contract (`S_OK` = done, `S_FALSE` = retry, other = fail).
//! The windows-rs crate carries no `///` contracts on any of these methods
//! (generated bindings: signatures only), so the contract here comes from the
//! D3D11 API semantics, to be confirmed by the HW run — never asserted from
//! headers alone (docs/20 Part 7).
//!
//! # Threading
//!
//! Call with the device's `ID3D11Multithread` lock held
//! (`D3dDevice::enter_device_lock`): `End` and `GetData` are immediate-context
//! calls, and every avio context call runs inside that lock (docs/22 §1a).
//!
//! # What `Flush` does and does not prove
//!
//! `Flush` submits queued commands asynchronously — it returns after
//! submission, not after completion. The HW test below calls `Flush` first
//! only to move work onto the wire; the *proof* of completion is the event
//! query returning `S_OK`, never the `Flush` return itself.

use crate::GpuD3dError;
use std::time::Duration;

#[cfg(feature = "d3d11")]
use windows::Win32::Graphics::Direct3D11::ID3D11DeviceContext;

/// How long [`wait_for_event`] may poll before giving up.
///
/// Every wait is bounded twice (poll count AND wall-clock timeout) so a
/// regression *fails* rather than hangs (docs/20 §3.1).
#[derive(Debug, Clone, Copy)]
pub struct WaitConfig {
    /// Maximum `GetData` polls before reporting [`GpuD3dError::QueryTimeout`].
    /// `0` means "probe once without retrying" — the timeout test uses it.
    pub max_polls: u32,
    /// Sleep between polls.
    pub poll_interval: Duration,
    /// Wall-clock ceiling for the whole wait.
    pub timeout: Duration,
}

impl Default for WaitConfig {
    fn default() -> Self {
        Self {
            max_polls: 10_000,
            poll_interval: Duration::from_millis(1),
            timeout: Duration::from_secs(5),
        }
    }
}

/// Wait until previously queued immediate-context work completes.
///
/// `CreateQuery(D3D11_QUERY_EVENT)` → `End` → loop
/// `GetData(NULL, 0, DONOTFLUSH)`: `S_OK` = done, `S_FALSE` = sleep + retry,
/// any other HRESULT = fail. Bounded by [`WaitConfig::max_polls`] and
/// [`WaitConfig::timeout`].
#[cfg(feature = "d3d11")]
pub fn wait_for_event(ctx: &ID3D11DeviceContext, config: WaitConfig) -> Result<(), GpuD3dError> {
    use std::time::Instant;
    use windows::core::Interface as _;
    use windows::Win32::Foundation::{S_FALSE, S_OK};
    use windows::Win32::Graphics::Direct3D11::{
        ID3D11Device, ID3D11Query, D3D11_ASYNC_GETDATA_DONOTFLUSH, D3D11_QUERY_DESC,
        D3D11_QUERY_EVENT,
    };

    // Query the device back off the context (`ID3D11DeviceChild::GetDevice`,
    // windows-rs 0.62.2 `Direct3D11/mod.rs:7368`, reached via the
    // `ID3D11DeviceChild` Deref on `ID3D11DeviceContext`). The caller passes
    // only the context so present-tail call sites never juggle a second
    // handle.
    //
    // SAFETY: `ctx` is a live immediate context; `GetDevice` only reads it.
    let device: ID3D11Device =
        unsafe { ctx.GetDevice() }.map_err(|e| GpuD3dError::QueryFailed {
            hresult: e.code().0 as u32,
            msg: format!("event wait: GetDevice failed: {e}"),
        })?;

    let desc = D3D11_QUERY_DESC {
        Query: D3D11_QUERY_EVENT,
        MiscFlags: 0,
    };
    let mut query: Option<ID3D11Query> = None;
    // SAFETY: `device` is live; `desc` is a fully initialised local;
    // `query` receives the new reference.
    unsafe { device.CreateQuery(&desc, Some(&mut query)) }.map_err(|e| {
        GpuD3dError::QueryFailed {
            hresult: e.code().0 as u32,
            msg: format!("event wait: CreateQuery(EVENT) failed: {e}"),
        }
    })?;
    let query = query.ok_or_else(|| GpuD3dError::QueryFailed {
        hresult: crate::E_FAIL,
        msg: "event wait: CreateQuery succeeded with no query".into(),
    })?;

    // SAFETY: `query` is live; `End` only records the marker behind prior
    // work. (`End` takes `Param<ID3D11Asynchronous>`; `&ID3D11Query`
    // satisfies it via the interface hierarchy.)
    unsafe { ctx.End(&query) };

    let start = Instant::now();
    let mut polls = 0u32;
    loop {
        if polls >= config.max_polls {
            return Err(GpuD3dError::QueryTimeout {
                waited_ms: start.elapsed().as_millis() as u64,
                polls,
            });
        }
        if start.elapsed() >= config.timeout {
            return Err(GpuD3dError::QueryTimeout {
                waited_ms: start.elapsed().as_millis() as u64,
                polls,
            });
        }
        // Raw vtable call — see the module docs for why the safe binding
        // cannot be used here (it erases the S_FALSE "pending" state).
        //
        // SAFETY: `ctx` and `query` are live; NULL data + 0 size is the event
        // poll shape (no bytes to return, only completion).
        let hr = unsafe {
            (ctx.vtable().GetData)(
                ctx.as_raw(),
                query.as_raw(),
                std::ptr::null_mut(),
                0,
                D3D11_ASYNC_GETDATA_DONOTFLUSH.0 as u32,
            )
        };
        if hr == S_OK {
            return Ok(());
        }
        if hr == S_FALSE {
            polls += 1;
            std::thread::sleep(config.poll_interval);
            continue;
        }
        return Err(GpuD3dError::QueryFailed {
            hresult: hr.0 as u32,
            msg: format!("event wait: GetData failed: {hr:?}"),
        });
    }
}

#[cfg(all(test, target_os = "windows", feature = "d3d11"))]
mod tests {
    use super::*;
    use crate::device::{AdapterSelector, D3dDevice};

    /// Acquire a D3D11 device, preferring WARP and falling back to hardware.
    ///
    /// Every HW test in this module goes through here so a box without a
    /// usable D3D11 runtime prints `SKIP`, never fails (executed-vs-skipped
    /// discipline, docs/20 §3.4). WARP is preferred because it isolates the
    /// helper from driver quirks; hardware is accepted because some boxes
    /// (no WARP rasterizer installed) serve only hardware.
    fn acquire_device() -> Option<D3dDevice> {
        // SAFETY: no caller pointer — we create our own device.
        match unsafe { D3dDevice::create_d3d11_on(None, AdapterSelector::Warp) } {
            Ok(dev) => Some(dev),
            Err(warp_err) => {
                match unsafe { D3dDevice::create_d3d11_on(None, AdapterSelector::Hardware) } {
                    Ok(dev) => {
                        println!(
                            "T-D11-06 sync: WARP unavailable ({warp_err}), using hardware adapter"
                        );
                        Some(dev)
                    }
                    Err(hw_err) => {
                        println!(
                            "T-D11-06 sync: SKIP — device acquisition failed (WARP: {warp_err}; hardware: {hw_err})"
                        );
                        None
                    }
                }
            }
        }
    }

    /// An event query on a drained queue completes: `Flush` submits (it does
    /// NOT prove completion — see the module docs), the query proves it.
    #[test]
    #[ignore = "needs a D3D11 device on the Windows box (WARP suffices)"]
    fn event_query_completes_on_empty_queue() {
        let Some(dev) = acquire_device() else {
            return;
        };
        let _guard = dev
            .enter_device_lock()
            .expect("WARP device must expose the device lock");
        // SAFETY: `context()` is a live immediate context owned by `dev`.
        unsafe { dev.context().Flush() };
        match wait_for_event(dev.context(), WaitConfig::default()) {
            Ok(()) => println!("T-D11-06 sync: PASS — event query completed on empty queue"),
            Err(e) => panic!("T-D11-06 sync: FAIL — event query on empty queue: {e}"),
        }
    }

    /// A zero-iteration bound times out without ever polling: proves the
    /// bound is checked BEFORE the first `GetData`, so the timeout path is a
    /// real branch rather than dead code (docs/20 §3.3: pin the check, not
    /// just the error path).
    #[test]
    #[ignore = "needs a D3D11 device on the Windows box (WARP suffices)"]
    fn event_query_zero_bound_times_out() {
        let Some(dev) = acquire_device() else {
            return;
        };
        let _guard = dev
            .enter_device_lock()
            .expect("WARP device must expose the device lock");
        let config = WaitConfig {
            max_polls: 0,
            ..WaitConfig::default()
        };
        match wait_for_event(dev.context(), config) {
            Err(GpuD3dError::QueryTimeout { polls, .. }) => {
                assert_eq!(polls, 0, "zero bound must poll zero times");
                println!("T-D11-06 sync: PASS — zero-iteration bound timed out with 0 polls");
            }
            Err(other) => panic!("T-D11-06 sync: FAIL — expected QueryTimeout, got {other:?}"),
            Ok(()) => panic!("T-D11-06 sync: FAIL — zero bound must not report completion"),
        }
    }
}
