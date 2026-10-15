//! RGBA row round-trip (T-D11-02): deterministic pattern → `DEFAULT` texture →
//! `CopySubresourceRegion` → `STAGING` texture → blocking `Map(READ)` → exact
//! byte compare.
//!
//! This is the Tier-0 converter-input rehearsal: it proves a shader-sampleable
//! RGBA texture survives a GPU-side copy and a CPU readback bit-exactly, using
//! the same recipe the Tier-1 NV12 staging arm uses
//! (`interop/src/windows_d3d11va_d3d.rs:633-669`: exactly-sized staging
//! texture, NULL-box copy, blocking `Map`, `Unmap` on every path) but for
//! RGBA instead of NV12. Compare helpers are local to this file — the concept
//! mirrors `interop/tests/tier1_readback_box.rs` (`max_abs_diff` geometry
//! first, then content), with the Tier-1 tolerance tightened to exact because
//! a same-format copy has no colour conversion in it.
//!
//! BGRA8 always runs (device creation already gates it). RGBA8 runs only if
//! the format gate allows: `CreateTexture2D` refusing it is a `SKIP`, never a
//! failure. Each sub-case prints its own PASS/SKIP line plus a final
//! `N passed / M failed / K skipped` count (docs/20 §3.4 — never rely on bare
//! `cargo test ok`).

#![cfg(all(test, target_os = "windows", feature = "d3d11"))]

use super::device::D3dDevice;
use std::ffi::c_void;
use windows::Win32::Graphics::Direct3D11::{
    ID3D11Device, ID3D11Texture2D, D3D11_BIND_SHADER_RESOURCE, D3D11_CPU_ACCESS_READ,
    D3D11_MAPPED_SUBRESOURCE, D3D11_MAP_READ, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT,
    D3D11_USAGE_STAGING,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_SAMPLE_DESC,
};

/// Test texture size: small, even, deterministic.
const ROW_W: u32 = 64;
const ROW_H: u32 = 48;
/// 4 bytes/pixel for both BGRA8 and RGBA8.
const ROW_BPP: usize = 4;

/// Deterministic pattern byte for pixel `(x, y)`, channel `c`.
///
/// Position-dependent so a transposed/shifted copy cannot accidentally match;
/// channel-dependent so a channel swap cannot accidentally match.
fn pattern_byte(x: u32, y: u32, c: u32) -> u8 {
    ((x * 7 + y * 13 + c * 29 + 1) % 256) as u8
}

/// Borrow the shared device with a scoped AddRef/Release pair (nets zero).
///
/// Same pattern as `converter.rs::borrow_device`: `from_raw_borrowed`
/// performs no refcount change and its borrow carries no `Drop`; the single
/// `clone` owns exactly one reference released at scope end. Never
/// `Interface::from_raw` here (owned-without-AddRef over-releases the caller
/// by one — docs/20 §1.3).
fn borrow_device(device: &D3dDevice) -> Result<ID3D11Device, String> {
    use windows::core::Interface as _;
    let raw = device.device_ptr();
    if raw.is_null() {
        return Err("device pointer was null".into());
    }
    // SAFETY: `raw` is a live `ID3D11Device *` borrowed from `device`
    // (`device_ptr` contract), valid for the `&D3dDevice` borrow.
    let borrowed = unsafe { ID3D11Device::from_raw_borrowed(&raw) }
        .ok_or_else(|| "device pointer was null".to_string())?;
    Ok(borrowed.clone())
}

/// Create a `DEFAULT`-usage texture carrying `D3D11_BIND_SHADER_RESOURCE.
///
/// The bind flag mirrors a decode surface (the Tier-0 converter samples its
/// input), not a bare copy buffer: this test proves the copy on a texture
/// shaped like the real input.
fn create_source_texture(
    d3d: &ID3D11Device,
    format: DXGI_FORMAT,
) -> Result<ID3D11Texture2D, windows::core::Error> {
    let desc = D3D11_TEXTURE2D_DESC {
        Width: ROW_W,
        Height: ROW_H,
        MipLevels: 1,
        ArraySize: 1,
        Format: format,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
        CPUAccessFlags: 0,
        MiscFlags: 0,
    };
    let mut texture: Option<ID3D11Texture2D> = None;
    // SAFETY: `d3d` is live; `desc` is a fully initialised local; `texture`
    // receives the new reference. No initial data — the pattern goes in via
    // `UpdateSubresource`, mirroring `frame.rs::upload_cpu_frame`.
    unsafe { d3d.CreateTexture2D(&desc, None, Some(&mut texture)) }?;
    texture.ok_or_else(|| {
        windows::core::Error::new(
            windows::core::HRESULT(crate::E_FAIL as i32),
            "CreateTexture2D succeeded with no texture",
        )
    })
}

/// Create the exactly-sized `STAGING` texture for the readback.
///
/// Mirrors `interop/src/windows_d3d11va_d3d.rs:633-647`: dims + format come
/// from the source, zero bind flags (staging is never sampled), `READ` CPU
/// access. A NULL-box `CopySubresourceRegion` copies the whole subresource
/// and the debug layer errors when staging mismatches the source.
fn create_staging_texture(
    d3d: &ID3D11Device,
    format: DXGI_FORMAT,
) -> Result<ID3D11Texture2D, windows::core::Error> {
    let desc = D3D11_TEXTURE2D_DESC {
        Width: ROW_W,
        Height: ROW_H,
        MipLevels: 1,
        ArraySize: 1,
        Format: format,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Usage: D3D11_USAGE_STAGING,
        BindFlags: 0,
        CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
        MiscFlags: 0,
    };
    let mut texture: Option<ID3D11Texture2D> = None;
    // SAFETY: same contract as `create_source_texture`.
    unsafe { d3d.CreateTexture2D(&desc, None, Some(&mut texture)) }?;
    texture.ok_or_else(|| {
        windows::core::Error::new(
            windows::core::HRESULT(crate::E_FAIL as i32),
            "CreateTexture2D succeeded with no staging texture",
        )
    })
}

/// Exact row-by-row byte compare of the readback against the pattern.
///
/// `actual` is the raw mapped range (pitch may exceed content width);
/// geometry is checked before content (the `tier1_readback_box.rs` compare
/// concept). Returns the mismatch count plus a one-line description of the
/// first mismatch.
fn compare_rows(actual: &[u8], pitch: usize) -> (usize, String) {
    let row_bytes = ROW_W as usize * ROW_BPP;
    let mut mismatches = 0usize;
    let mut first = String::from("none");
    for y in 0..ROW_H as usize {
        let row = &actual[y * pitch..y * pitch + row_bytes];
        for x in 0..ROW_W as usize {
            for c in 0..ROW_BPP {
                let want = pattern_byte(x as u32, y as u32, c as u32);
                let got = row[x * ROW_BPP + c];
                if got != want {
                    if mismatches == 0 {
                        first = format!("x={x} y={y} c={c}: got {got:#04x}, want {want:#04x}");
                    }
                    mismatches += 1;
                }
            }
        }
    }
    (mismatches, first)
}

/// Run one format sub-case. Returns `true` on pass.
///
/// Panics (FAIL) only when a live pipeline disagrees on bytes — a missing
/// format or device is a SKIP decided by the caller, never here.
fn run_format_case(dev: &D3dDevice, format: DXGI_FORMAT, name: &str) {
    let d3d = borrow_device(dev).expect("device borrow must succeed on a live device");

    let src = create_source_texture(&d3d, format)
        .unwrap_or_else(|e| panic!("T-D11-02 rgba-row {name}: FAIL — source CreateTexture2D: {e}"));
    let staging = create_staging_texture(&d3d, format).unwrap_or_else(|e| {
        panic!("T-D11-02 rgba-row {name}: FAIL — staging CreateTexture2D: {e}")
    });

    // Deterministic upload, contiguous at the compact pitch.
    let pitch_u32 = ROW_W * ROW_BPP as u32;
    let mut pattern = vec![0u8; ROW_W as usize * ROW_H as usize * ROW_BPP];
    for y in 0..ROW_H as usize {
        for x in 0..ROW_W as usize {
            for c in 0..ROW_BPP {
                pattern[(y * ROW_W as usize + x) * ROW_BPP + c] =
                    pattern_byte(x as u32, y as u32, c as u32);
            }
        }
    }

    // Every immediate-context call runs inside the device lock (Track-B
    // finding, docs/22 §1a) — same rule as `frame.rs::upload_cpu_frame`.
    let _guard = dev
        .enter_device_lock()
        .expect("device lock must be obtainable on a created device");
    let ctx = dev.context();

    // SAFETY: `src` is a live `DEFAULT`-usage texture; `pattern` holds the
    // validated contiguous range for the call; NULL box uploads the whole
    // subresource 0. Mirrors `frame.rs:460-462` (depth pitch 0).
    unsafe {
        ctx.UpdateSubresource(
            &src,
            0,
            None,
            pattern.as_ptr() as *const c_void,
            pitch_u32,
            0,
        )
    };

    // SAFETY: `staging` and `src` are live; NULL box copies the whole source
    // subresource into the exactly-sized staging texture (interop `:667-669`).
    unsafe { ctx.CopySubresourceRegion(&staging, 0, 0, 0, 0, &src, 0, None) };

    // `Map` blocks until the copy completes — the entire sync story on this
    // row (mpv `hwdec_dxva2dxgi.c:332-334`). `Unmap` runs on every path once
    // `Map` succeeded (interop `:688-719` pattern: copy out, unmap, then
    // validate — no assert fires while mapped).
    let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
    // SAFETY: `staging` is a live staging texture; `mapped` receives the
    // mapping description.
    unsafe { ctx.Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped)) }
        .unwrap_or_else(|e| panic!("T-D11-02 rgba-row {name}: FAIL — Map staging: {e}"));
    // SAFETY: `mapped.pData` is readable for the validated range below;
    // `Unmap` runs before any validation assert can fire.
    let bytes: Vec<u8> = unsafe {
        if mapped.pData.is_null() {
            ctx.Unmap(&staging, 0);
            panic!("T-D11-02 rgba-row {name}: FAIL — Map returned success with null data pointer");
        }
        let pitch = mapped.RowPitch as usize;
        let row_bytes = ROW_W as usize * ROW_BPP;
        if pitch < row_bytes {
            ctx.Unmap(&staging, 0);
            panic!(
                "T-D11-02 rgba-row {name}: FAIL — staging RowPitch {pitch} narrower than row content {row_bytes}"
            );
        }
        let need = pitch.checked_mul(ROW_H as usize).unwrap_or_else(|| {
            ctx.Unmap(&staging, 0);
            panic!("T-D11-02 rgba-row {name}: FAIL — staging RowPitch*height overflow")
        });
        let owned = std::slice::from_raw_parts(mapped.pData as *const u8, need).to_vec();
        ctx.Unmap(&staging, 0);
        owned
    };
    let pitch = bytes.len() / ROW_H as usize;

    let (mismatches, first) = compare_rows(&bytes, pitch);
    assert_eq!(
        mismatches, 0,
        "T-D11-02 rgba-row {name}: FAIL — {mismatches} byte mismatches, first {first}"
    );
    println!(
        "T-D11-02 rgba-row {name}: PASS — {}x{} exact byte match ({} bytes compared)",
        ROW_W,
        ROW_H,
        ROW_W as usize * ROW_H as usize * ROW_BPP
    );
}

/// T-D11-02: BGRA8 always, RGBA8 when the device makes it.
///
/// `#[ignore]` + runtime acquisition: needs a real D3D11 runtime on the
/// Windows box (WARP suffices — both formats are software-rasterisable).
#[test]
#[ignore = "needs a D3D11 device on the Windows box (WARP suffices)"]
fn t_d11_02_rgba_row_roundtrip() {
    // Hardware preferred (records which adapter answered, like
    // `device_tests.rs:88-104`); WARP fallback is inside `create_d3d11`.
    // SAFETY: no caller pointer — we create our own device.
    let dev = match unsafe { D3dDevice::create_d3d11(None) } {
        Ok(dev) => {
            println!(
                "T-D11-02 rgba-row: device acquired (adapter {:?})",
                dev.adapter()
            );
            dev
        }
        Err(e) => {
            println!("T-D11-02 rgba-row: SKIP — device acquisition failed: {e}");
            println!("T-D11-02 rgba-row: 0 passed / 0 failed / 1 skipped (no device)");
            return;
        }
    };

    let mut passed = 0u32;
    let failed = 0u32;
    let mut skipped = 0u32;

    // BGRA8: required at creation, so a working device must serve it.
    run_format_case(&dev, DXGI_FORMAT_B8G8R8A8_UNORM, "BGRA8");
    passed += 1;

    // RGBA8: only if the format gate allows. A refused `CreateTexture2D` is
    // a SKIP with the driver reason, never a failure.
    match create_source_texture(
        &borrow_device(&dev).expect("device borrow must succeed"),
        DXGI_FORMAT_R8G8B8A8_UNORM,
    ) {
        Ok(_) => {
            run_format_case(&dev, DXGI_FORMAT_R8G8B8A8_UNORM, "RGBA8");
            passed += 1;
        }
        Err(e) => {
            println!("T-D11-02 rgba-row RGBA8: SKIP — format gate refused RGBA8: {e}");
            skipped += 1;
        }
    }

    // A case that ran and mismatched already panicked inside
    // `run_format_case`; reaching here means every executed case passed.
    // `failed` stays 0 by construction — it exists so the count line and the
    // assert below cannot drift apart (docs/20 §3.3).
    println!("T-D11-02 rgba-row: {passed} passed / {failed} failed / {skipped} skipped");
    assert_eq!(failed, 0, "T-D11-02 rgba-row: a sub-case reported failure");
}
