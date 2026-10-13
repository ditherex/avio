//! Metal device and command queue wrapper.
//!
//! Skeleton (Phase 3): `create`/`wrap` reject early on every config until the
//! Mac box lands the live arms. FFI wiring (`engine_metal_wrap_device`,
//! `engine_metal_requirements`) is owned by the Mode-A owner — this crate
//! only provides the backend-side entries (docs/24 §2.2–§2.3).
//!
//! # `objc2-metal` 0.3.2 audit (verified against the pinned crate source,
//! not memory)
//!
//! * `MTLCreateSystemDefaultDevice()` lives at the crate root
//!   (`src/generated/MTLDevice.rs:47`) and returns
//!   `Option<Retained<ProtocolObject<dyn MTLDevice>>>` — no hand-written
//!   binding needed, and none exists in this crate.
//! * `MTLDevice` is `pub unsafe trait` (`generated/MTLDevice.rs:664`) with
//!   `newCommandQueue()` (`:847-849`) and
//!   `newTextureWithDescriptor_iosurface_plane_` (`:995-1000`, the
//!   `newTextureWithDescriptor:iosurface:plane:` selector) — both real.
//! * `MTLTexture` is `pub unsafe trait` (`generated/MTLTexture.rs:635`);
//!   `MTLPixelFormat` constants are real (`generated/MTLPixelFormat.rs`,
//!   e.g. `R8Unorm = 10`).
//! * `CAMetalLayer` is NOT in `objc2-metal` — it lives in
//!   `objc2-quartz-core` (`src/generated/CAMetalLayer.rs`), which is not a
//!   dependency of this crate. Present-via-`CAMetalLayer` therefore needs a
//!   new dependency first (ask-first rule, root `AGENTS.md`); it stays a
//!   plan item below, not code.
//! * `CVMetalTextureCache` (CoreVideo C API, no ObjC) has no binding in-tree
//!   (`objc2-core-video` is not vendored). The Mac box either vendors it or
//!   binds the four C symbols raw with `#[link(name = "CoreVideo")]`, the
//!   way `interop/src/macos_videotoolbox_metal.rs` already binds the
//!   `CVPixelBuffer*` half.
//!
//! # Phase-3 work plan (Mac box)
//!
//! Oracle first: `../mpv/video/out/hwdec/hwdec_vt_pl.m` is the only Metal
//! import path mpv ships (there is no `video/out/gpu/*metal*` — checked
//! 2026-10-13; `video/out/vulkan/context_mac.m` is the Vulkan-on-Metal
//! present path, not an import path). Headers state what is legal; that file
//! states what is correct.
//!
//! ## 1. Import: VideoToolbox → `MTLTexture` (Tier 0, interop row owns it)
//!
//! The engine side tracked here is device + texture-cache lifetime; the
//! per-frame mapping lives in `interop/src/macos_videotoolbox_metal.rs`.
//! Steps, with mpv cites:
//!
//! 1. Device: `MTLCreateSystemDefaultDevice()` (`hwdec_vt_pl.m:114-116`),
//!    retained once. Exception: when the render context is Vulkan-on-Metal,
//!    re-use the Vulkan-exported device via `vkExportMetalObjectsEXT`
//!    (`:85-112`) instead of creating a second one — one device, one queue.
//! 2. Cache: `CVMetalTextureCacheCreate(kCFAllocatorDefault, NULL,
//!    mtl_device, NULL, &cache)` once at init (`:118-123`); release the
//!    device after (`:125`). The cache is owned by the device wrapper here
//!    (it is created from our device), not by the interop row.
//! 3. Per frame, per plane: `CVMetalTextureCacheCreateTextureFromImage(
//!    cache, pbuf, NULL, format, width, height, plane_index, …)` (`:241-250`)
//!    with per-plane `CVPixelBufferGetWidthOfPlane`/`GetHeightOfPlane`
//!    (`:238-239`). There is NO `CVPixelBufferLockBaseAddress` on this path
//!    — the lock/base-address contract is the Tier-1 CPU-readback path only
//!    (interop row, Apple lock contract). mpv asserts the plane count covers
//!    the format (`:225`); the relaxed cover-check already lives beside it.
//! 4. Format: `mtl_fmts[]` (`:150-199`) maps plane `glsl_format` →
//!    `MTLPixelFormat`. The video rows are the UNORM biplanar pairs:
//!    NV12 → `R8Unorm` + `RG8Unorm`, P010 → `R16Unorm` + `RG16Unorm`
//!    (`:162-165`) — the seed of [`METAL_REQUIRED_IMPORT_PIXEL_FORMATS`].
//! 5. Wrap: `CVMetalTextureGetTexture(plane)` (`:266`) imported with the
//!    added-reference rule (docs/24 §1.4): retain on wrap, release exactly
//!    that one on drop. Never `from_raw`-without-`AddRef` (the D3D11
//!    `adopt_device` trap, `gpu-d3d/src/device.rs:155-163`).
//! 6. Unmap: release each plane ref + `CVMetalTextureCacheFlush(cache, 0)`
//!    (`hwdec_vt_pl.m:135-148`).
//!
//! NOTE (reconciled by the Tier-0 rewrite in
//! `interop/src/macos_videotoolbox_metal.rs`): that module's import stub now
//! documents the texture-cache sequence (`CVMetalTextureCacheCreate` →
//! per-plane create-from-image → `GetTexture` → flush, with mpv cites) and
//! keeps the IOSurface-direct composition
//! (~~`CVPixelBufferGetIOSurface` →
//! `newTextureWithDescriptor:iosurface:plane:`~~) only as a struck-out
//! legacy note (ships on the GL flavor, `hwdec_mac_gl.c:92`, never Metal).
//! Both APIs stay real (the selector is verified above; `GetIOSurface` is a
//! real CoreVideo C function) — only the composition claim changed.
//!
//! ## 2. Sizing ownership (`ass_set_frame_size` analogue)
//!
//! For subtitles the engine re-asserts the raster size on every frame-size
//! change (`ass_set_frame_size`); the library owns the size, the embedder
//! never pushes pixels at a stale size. The Metal analogue: the engine owns
//! `CAMetalLayer` `drawableSize` — it is set from the resize entry (Mode-B
//! `BorrowedWindow` size, docs/24 §3.2 step 4: "resize repeats steps 2 and
//! 3"), never via a callback into the engine, and the render-pass descriptor
//! tracks it every frame. Oracle for resize-driven reconfig on macOS:
//! `context_mac.m:113-134` (`resize` reads the window's pixel size, then
//! `reconfig` re-applies it).
//!
//! ## 3. Present via `CAMetalLayer` (needs `objc2-quartz-core` first)
//!
//! Per frame: `nextDrawable` → render into its texture → `presentDrawable:`
//! + commit on the single shared `MTLCommandQueue`. The embedder/harness owns
//! the `NSView` and attaches the layer (Mode B: the library never creates an
//! OS window, docs/24 §3.1); the engine only borrows the layer pointer as
//! `*mut c_void` at the boundary (docs/24 §3.3 boundary rule).
//!
//! ## 4. Sync rule (docs/24 §2.4, Mac box writes it down before hardware runs)
//!
//! One shared device + one shared `MTLCommandQueue` orders all work (the
//! D3D11 single-device rule analogue). No fence appears on the Tier-0 path.
//! The Tier-1 readback lock (`CVPixelBufferLockBaseAddress(RO)`) is the
//! row's entire sync story there (interop row owns it).
//!
//! ## Box needs (Apple-silicon or Intel Mac, Phase 3)
//!
//! * `cargo check -p engine-gpu-metal --features metal --target
//!   aarch64-apple-darwin` green there (objc2 crates do not compile on
//!   non-Apple hosts — the Linux cross-check below is expected to fail loud,
//!   never silently).
//! * Pixel proof: VideoToolbox H.264 → `MTLTexture` import → `CAMetalLayer`
//!   present, PNG artifact + transcript (docs/19 §2 pattern).
//! * Pin numeric `MTLPixelFormat` values + `drawableSize` ownership against
//!   the running box, then lift [`metal_requirements`] out of deferred.

use crate::GpuMetalError;

// ── Static requirement facts (Mode-A requirements query, docs/24 §2.2) ──────
//
// Unconditional plain `&str` names — no `objc2-metal` types — so the future
// FFI requirements query can serve them on every config, including stub
// builds (the D3D11/Vulkan static-facts pattern: `gpu-d3d/src/device.rs:48-73`,
// `gpu-vulkan/src/device.rs:26-33`). Sourced from mpv usage, not headers:
// `video/out/hwdec/hwdec_vt_pl.m` `mtl_fmts[]` (:150-199) maps each plane's
// `glsl_format` to the `MTLPixelFormat` the texture cache instantiates
// (:241-250). Numeric values are deliberately NOT pinned here — they need the
// Apple SDK on the Mac box (`objc2-metal` owns them); names are the honest
// SDK-free source of truth.

/// Pixel formats the VideoToolbox→Metal import path instantiates, as
/// `MTLPixelFormat` names: NV12 → `R8Unorm` + `RG8Unorm`, P010 → `R16Unorm` +
/// `RG16Unorm` (mpv `hwdec_vt_pl.m:162-165`).
///
/// Seed for [`metal_requirements`]: the Mac box pins the numerics against
/// `objc2-metal` 0.3.2 (`src/generated/MTLPixelFormat.rs`) and then lifts the
/// query out of deferred. The present-path format (`BGRA8Unorm` layer pixel
/// format) is NOT listed — it needs `objc2-quartz-core` + a running box
/// first (see the module docs).
pub const METAL_REQUIRED_IMPORT_PIXEL_FORMATS: &[&str] =
    &["R8Unorm", "RG8Unorm", "R16Unorm", "RG16Unorm"];

/// Report the Metal device requirements (docs/24 §2.2).
///
/// STUB: always returns `Err(GpuMetalError::Deferred(..))` — docs/24 §2.2
/// keeps D3D12 and Metal queries deferred ("no source"). The sourced seed is
/// [`METAL_REQUIRED_IMPORT_PIXEL_FORMATS`]; serving names-only today would
/// hand the Mode-A owner a half-contract, so the query fails closed until
/// the Mac box verifies numerics + device-selection behaviour. Never a
/// silent success. FFI wiring (`engine_metal_requirements`) lands with the
/// Mode-A owner, not here.
pub fn metal_requirements() -> Result<&'static [&'static str], GpuMetalError> {
    Err(GpuMetalError::Deferred(
        "metal requirements query deferred to Phase 3 (docs/24 §2.2, no source yet): \
         pixel-format numerics need the Apple SDK on the Mac box; \
         seed: METAL_REQUIRED_IMPORT_PIXEL_FORMATS"
            .into(),
    ))
}

/// An active Metal device + command queue.
pub struct MetalDevice {
    _private: (),
}

impl MetalDevice {
    /// Select the default `MTLDevice` (usually the discrete GPU on Mac Pro,
    /// integrated on MacBook).
    ///
    /// When `native_device` is `Some(ptr)`, `ptr` is treated as an
    /// `id<MTLDevice>` that this engine retains and shares.
    pub fn create(native_device: Option<*mut std::ffi::c_void>) -> Result<Self, GpuMetalError> {
        let _ = native_device;
        #[cfg(not(feature = "metal"))]
        return Err(GpuMetalError::NotBuilt);
        #[cfg(all(feature = "metal", target_os = "macos"))]
        {
            // Phase 3 Mac box: `MTLCreateSystemDefaultDevice()` (or retain the
            // caller device — see `wrap`), then `newCommandQueue()`. The
            // `objc2-metal` 0.3.2 shapes are audited in the module docs.
            Err(GpuMetalError::Deferred(
                "Metal device creation needs the Mac box (Phase 3)".into(),
            ))
        }
        #[cfg(all(feature = "metal", not(target_os = "macos")))]
        {
            Err(GpuMetalError::NoDevice)
        }
    }

    /// Adopt a caller-created `id<MTLDevice>` into this context (docs/24 §2.3).
    ///
    /// Backend-side reject-early shape, mirroring the FFI
    /// `engine_vulkan_wrap_device` stub without copying it: a null pointer is
    /// a caller bug and fails as [`GpuMetalError::Metal`] with a diagnostic;
    /// a well-formed pointer fails closed as `NotBuilt` (feature off),
    /// `NoDevice` (feature on, wrong host), or `Deferred` (feature on, macOS
    /// — the retain + `newCommandQueue` arm is Phase-3 Mac-box work). Never a
    /// silent success. FFI wiring (`engine_metal_wrap_device` already exists)
    /// stays with the Mode-A owner.
    ///
    /// # Safety
    ///
    /// `native_device`, when non-null, must be a live `id<MTLDevice>`. The
    /// live arm retains it exactly once (added-reference rule, docs/24 §1.4:
    /// the caller keeps whatever refs it held) and releases exactly that one
    /// on drop.
    pub unsafe fn wrap(native_device: *mut std::ffi::c_void) -> Result<Self, GpuMetalError> {
        if native_device.is_null() {
            return Err(GpuMetalError::Metal(
                "metal wrap: native_device was null; pass a live id<MTLDevice>".into(),
            ));
        }
        #[cfg(not(feature = "metal"))]
        return Err(GpuMetalError::NotBuilt);
        #[cfg(all(feature = "metal", target_os = "macos"))]
        {
            // Phase 3 Mac box: `Retained::from_raw` (borrow, no refcount
            // change) + `clone()` for the single added reference — the D3D11
            // `adopt_device` pattern (`gpu-d3d/src/device.rs:451-479`). Never
            // `from_raw` + drop without the `clone` (nets -1 against the
            // caller). Then reject single-queue-hostile devices the way D3D11
            // rejects single-threaded ones, then `newCommandQueue()`.
            let _ = native_device;
            Err(GpuMetalError::Deferred(
                "metal wrap: retaining a caller id<MTLDevice> needs the Mac box (Phase 3)".into(),
            ))
        }
        #[cfg(all(feature = "metal", not(target_os = "macos")))]
        {
            let _ = native_device;
            Err(GpuMetalError::NoDevice)
        }
    }
}

unsafe impl Send for MetalDevice {}
unsafe impl Sync for MetalDevice {}

// ── Backend-side unit tests (stub config: Linux, no `metal` feature) ─────────
//
// Everything here runs headless: static seeds, reject-early shapes, and the
// availability contract. Live-device assertions stay Mac-box jobs (see the
// module docs); objc2 assertions are impossible here by design.

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{is_available, unavailable_reason};

    #[test]
    fn import_pixel_format_seed_is_sourced() {
        // Exactly the UNORM biplanar pairs mpv's `mtl_fmts[]` instantiates
        // for the VideoToolbox path (`hwdec_vt_pl.m:162-165`): NV12 luma +
        // chroma, P010 luma + chroma. A header bump or a new video format is
        // loud here, not silent.
        assert_eq!(
            METAL_REQUIRED_IMPORT_PIXEL_FORMATS,
            &["R8Unorm", "RG8Unorm", "R16Unorm", "RG16Unorm"]
        );
    }

    #[test]
    fn requirements_query_fails_closed_with_source_note() {
        let err = metal_requirements().expect_err("requirements must stay deferred");
        let msg = err.to_string();
        assert!(
            matches!(err, GpuMetalError::Deferred(_)),
            "wrong variant: {msg}"
        );
        for needle in ["deferred", "24", "METAL_REQUIRED_IMPORT_PIXEL_FORMATS"] {
            assert!(msg.contains(needle), "diagnostic lost '{needle}': {msg}");
        }
    }

    #[test]
    fn wrap_rejects_null_with_diagnostic() {
        let err = match unsafe { MetalDevice::wrap(std::ptr::null_mut()) } {
            Ok(_) => panic!("null must reject"),
            Err(e) => e,
        };
        let msg = err.to_string();
        assert!(
            matches!(err, GpuMetalError::Metal(_)),
            "wrong variant: {msg}"
        );
        assert!(msg.contains("null"), "diagnostic must name the bug: {msg}");
    }

    #[test]
    fn wrap_well_formed_fails_closed_never_succeeds() {
        // 0x1 is never dereferenced — every arm returns before touching it.
        let err = match unsafe { MetalDevice::wrap(0x1 as *mut std::ffi::c_void) } {
            Ok(_) => panic!("stub never wraps"),
            Err(e) => e,
        };
        #[cfg(not(feature = "metal"))]
        assert!(
            matches!(err, GpuMetalError::NotBuilt),
            "wrong variant: {err}"
        );
        #[cfg(all(feature = "metal", target_os = "macos"))]
        assert!(
            matches!(err, GpuMetalError::Deferred(_)),
            "wrong variant: {err}"
        );
        #[cfg(all(feature = "metal", not(target_os = "macos")))]
        assert!(
            matches!(err, GpuMetalError::NoDevice),
            "wrong variant: {err}"
        );
    }

    #[test]
    fn create_without_feature_is_not_built() {
        let err = match MetalDevice::create(None) {
            Ok(_) => panic!("stub never creates"),
            Err(e) => e,
        };
        #[cfg(not(feature = "metal"))]
        assert!(
            matches!(err, GpuMetalError::NotBuilt),
            "wrong variant: {err}"
        );
        // On live configs the stub still fails closed (Deferred/NoDevice) —
        // covered by `wrap_well_formed_fails_closed_never_succeeds` shape.
    }

    #[test]
    fn availability_contract_matches_build() {
        assert_eq!(
            is_available(),
            cfg!(all(target_os = "macos", feature = "metal"))
        );
        let reason = unavailable_reason();
        assert!(!reason.is_empty());
        #[cfg(not(all(target_os = "macos", feature = "metal")))]
        {
            for needle in ["macOS", "metal"] {
                assert!(reason.contains(needle), "reason lost '{needle}': {reason}");
            }
        }
    }
}
