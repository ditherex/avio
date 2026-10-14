//! Tier-probe vocabularies: which decode tier each backend trial runs
//! (`MediacodecProbeTier`, `VdpauProbeTier`) plus their probe-order and
//! negotiation tests. Split out of `decoder/mod.rs` verbatim.

use crate::HwAccelKind;

// Test-only names (consumed by the probe/negotiation test modules below);
// gated so non-test builds stay warning-clean.
#[cfg(all(test, feature = "ffmpeg"))]
use super::{
    get_format_callback_for, get_format_cuda, get_format_mediacodec, get_format_vaapi,
    get_format_vdpau, hwaccel_format_flagged, offer_contains, vdpau_handle_from_frame,
    vdpau_transfer_to_cpu, GetFormatCtx, VideoDecoder,
};
#[cfg(all(test, feature = "ffmpeg"))]
use crate::hw_accel::HwDeviceCtx;
#[cfg(all(test, feature = "ffmpeg"))]
use crate::hw_frame::{CpuFrame, HwFrame, HwSurfaceHandle};
#[cfg(all(test, feature = "ffmpeg"))]
use std::sync::{atomic::AtomicBool, Arc};

// ── MediaCodec tier-probe order (Android Phase 7 decode-shape slice) ─────────
//
// Decode-side hook so MediaCodec participates in the Tier 0→1→2 ladder with
// Tier-1-readback-first (docs/31 §2a, §3a, M2–M4). The future Android open
// path trials these in order; each trial decodes with [`decode_kind`][MediacodecProbeTier#method.decode_kind]
// and presents through the named tier's vehicle.
//
// Deliberately NOT filtered headlessly: whether the box-gated tier may run
// is a device-proof property (docs/31 §7.5 closes it), not a build property.
// The NDK-wave consumer skips gated tiers until their proofs land. Nothing
// here claims on-device behavior — §7 stays box-gated.

/// Decode-side trial tier for one MediaCodec probe attempt.
///
/// Mirrors the `DecodeTier` vocabulary in `ffi/src/lib.rs` (`Tier0` = HW
/// decode + zero-copy import, `Tier1` = HW decode + readback upload,
/// `Tier2` = SW decode + upload) without depending on the FFI crate
/// (dependency direction is `ffi → decode`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MediacodecProbeTier {
    /// HW decode + zero-copy `AHardwareBuffer` → `VkImage` import.
    /// BOX-GATED: the import sequence has NO mpv oracle (mpv Android import
    /// ends at EGLImage, which the no-GLES rule forbids — docs/31 §3a), so
    /// it needs its own validation-layers + profiler proof (docs/31 M4, §7.5).
    ZeroCopy,
    /// HW decode + CPU readback upload. FIRST probe: pixel-compare against
    /// Tier-2 within tolerance is the M3 proof (docs/31 §3a), and mpv's own
    /// autoprobe makes the copy variant (`mediacodec-copy`,
    /// `vd_lavc.c:289`) the `--hwdec=auto`-eligible one while direct
    /// `mediacodec` (`:280`) is probed but not eligible.
    Readback,
    /// Software decode + upload. Always available; proves the surface, the
    /// swapchain, the harness contract, and the clock before any import work
    /// (docs/31 §3b, M1). On Android the ladder ends here — a device without
    /// Vulkan present support is unsupported, not a Tier-3 (docs/31 §3c).
    Software,
}

impl MediacodecProbeTier {
    /// Trial order: readback first, zero-copy second (gated), software last.
    pub fn probe_order() -> [MediacodecProbeTier; 3] {
        use MediacodecProbeTier::*;
        [Readback, ZeroCopy, Software]
    }

    /// True while the tier needs an on-device proof before trials may run it.
    pub fn is_box_gated(self) -> bool {
        matches!(self, MediacodecProbeTier::ZeroCopy)
    }

    /// Why a gated tier is gated (informational; `None` when runnable).
    pub fn box_gate_reason(self) -> Option<&'static str> {
        match self {
            MediacodecProbeTier::ZeroCopy => Some(
                "AHardwareBuffer→VkImage import has no mpv oracle and no device \
                 proof (docs/31 M4, §7.5); Tier-1 readback leads until it lands",
            ),
            MediacodecProbeTier::Readback | MediacodecProbeTier::Software => None,
        }
    }

    /// The [`HwAccelKind`] a trial at this tier decodes with.
    pub fn decode_kind(self) -> HwAccelKind {
        match self {
            MediacodecProbeTier::ZeroCopy | MediacodecProbeTier::Readback => {
                HwAccelKind::MediaCodec
            }
            MediacodecProbeTier::Software => HwAccelKind::Software,
        }
    }
}

// ── VDPAU tier-probe order (readback-first arm) ───────────────────────────────
//
// Decode-side hook so VDPAU participates in the Tier 0→1→2 ladder with
// Tier-1-readback-FIRST (docs/04-decisions.md 2026-10-13 VDPAU entry). The
// future Linux open path trials these in order; each trial decodes with
// [`decode_kind`][VdpauProbeTier#method.decode_kind] and presents through
// the named tier's vehicle.
//
// There is deliberately NO `ZeroCopy` tier here — not even a gated one.
// mpv's only VDPAU mapper is the GL/X11-gated `vdpau-gl` driver
// (`video/out/opengl/hwdec_vdpau.c:239-242`, compiled only with
// `vdpau-gl-x11` per `meson.build:1544`), there is no Vulkan or dmabuf
// mapper anywhere in the tree, and the verdict keeps a zero-copy VDPAU→GL
// mapper OUT. The ladder is HW-decode+readback, then software.
//
// The readback tier is box-gated: it needs VDPAU-capable (Nouveau/NVIDIA)
// hardware plus a running X11 display, neither of which exists on this box
// (`ldconfig` shows no libvdpau and no libX11). The Nouveau-box consumer
// skips the gated tier until the ignored proofs below land. Nothing here
// claims on-device behavior.

/// Decode-side trial tier for one VDPAU probe attempt.
///
/// Mirrors the `DecodeTier` vocabulary in `ffi/src/lib.rs` (`Tier1` = HW
/// decode + readback upload, `Tier2` = SW decode + upload) without depending
/// on the FFI crate (dependency direction is `ffi → decode`). There is no
/// `Tier0`/zero-copy member: see the section note above.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum VdpauProbeTier {
    /// HW decode + `av_hwframe_transfer_data` readback upload. FIRST probe:
    /// pixel-compare against Tier-2 within tolerance is the box proof, and
    /// mpv's own autoprobe makes the copy variant (`vdpau-copy`,
    /// `vd_lavc.c:287`) the `--hwdec=auto`-eligible one while direct
    /// `vdpau` (`:278`) is probed but not eligible.
    /// BOX-GATED: needs VDPAU-capable hardware + X11 (see above).
    Readback,
    /// Software decode + upload. Always available; proves the surface, the
    /// swapchain, the harness contract, and the clock before any VDPAU work.
    /// A box with no VDPAU hardware ends here with no spurious warning.
    Software,
}

impl VdpauProbeTier {
    /// Trial order: readback first (gated), software last.
    pub fn probe_order() -> [VdpauProbeTier; 2] {
        use VdpauProbeTier::*;
        [Readback, Software]
    }

    /// True while the tier needs an on-device proof before trials may run it.
    pub fn is_box_gated(self) -> bool {
        matches!(self, VdpauProbeTier::Readback)
    }

    /// Why a gated tier is gated (informational; `None` when runnable).
    pub fn box_gate_reason(self) -> Option<&'static str> {
        match self {
            VdpauProbeTier::Readback => Some(
                "VDPAU readback needs VDPAU-capable (Nouveau/NVIDIA) hardware \
                 plus a running X11 display; this box has neither (no libvdpau, \
                 no libX11). Trial runs only on the Nouveau box after the \
                 hw_vdpau_* proofs land",
            ),
            VdpauProbeTier::Software => None,
        }
    }

    /// The [`HwAccelKind`] a trial at this tier decodes with.
    pub fn decode_kind(self) -> HwAccelKind {
        match self {
            VdpauProbeTier::Readback => HwAccelKind::Vdpau,
            VdpauProbeTier::Software => HwAccelKind::Software,
        }
    }
}

// ── MediaCodec probe-order tests (Android Phase 7 decode-shape slice) ─────────
//
// Headless AND stub-build: `MediacodecProbeTier` is pure (no FFmpeg types, no
// GPU, no NDK). These run in both suites (`cargo test -p engine-decode` and
// `--features ffmpeg`).

#[cfg(test)]
mod mediacodec_probe_tests {
    use super::MediacodecProbeTier;
    use crate::HwAccelKind;

    #[test]
    fn order_is_readback_first_then_gated_zero_copy_then_software() {
        assert_eq!(
            MediacodecProbeTier::probe_order(),
            [
                MediacodecProbeTier::Readback,
                MediacodecProbeTier::ZeroCopy,
                MediacodecProbeTier::Software,
            ]
        );
    }

    #[test]
    fn only_zero_copy_is_box_gated() {
        assert!(!MediacodecProbeTier::Readback.is_box_gated());
        assert!(MediacodecProbeTier::ZeroCopy.is_box_gated());
        assert!(!MediacodecProbeTier::Software.is_box_gated());

        // The gate reason must name the missing oracle + proof so a future
        // reader knows exactly what closes it (docs/31 M4, §7.5).
        let reason = MediacodecProbeTier::ZeroCopy
            .box_gate_reason()
            .expect("gated tier names its proof");
        assert!(reason.contains("no mpv oracle"), "reason: {reason}");
        assert!(reason.contains("§7.5"), "reason: {reason}");
        assert!(MediacodecProbeTier::Readback.box_gate_reason().is_none());
        assert!(MediacodecProbeTier::Software.box_gate_reason().is_none());
    }

    #[test]
    fn decode_kind_per_tier() {
        // HW tiers decode with MediaCodec; the ladder ends at software.
        assert_eq!(
            MediacodecProbeTier::Readback.decode_kind(),
            HwAccelKind::MediaCodec
        );
        assert_eq!(
            MediacodecProbeTier::ZeroCopy.decode_kind(),
            HwAccelKind::MediaCodec
        );
        assert_eq!(
            MediacodecProbeTier::Software.decode_kind(),
            HwAccelKind::Software
        );
    }

    #[test]
    fn kind_spelling_is_mpv_autoprobe_name() {
        // mpv `vd_lavc.c:280` probes exactly `"mediacodec"`; the Display
        // spelling must agree so logs and trial records match the oracle.
        assert_eq!(HwAccelKind::MediaCodec.to_string(), "mediacodec");
        assert_ne!(HwAccelKind::MediaCodec, HwAccelKind::Software);
    }
}

// ── MediaCodec negotiation tests (decode-shape slice) ─────────────────────────
//
// Headless: offer scans, callback mapping, gate behavior, and fail-closed
// diagnostics run without a GPU or NDK. Only the offered-plus-working-device
// path needs a real Android device (NDK surface + MediaCodec session) and
// stays a box-gated `#[ignore]`d proof below.

/// All tests in this module need the `ffmpeg` feature (FFmpeg types).
#[cfg(all(test, feature = "ffmpeg"))]
mod mediacodec_negotiation_tests {
    use super::*;
    use ffmpeg_sys_next::AVPixelFormat;

    /// Offer list ending in `AV_PIX_FMT_NONE`, as FFmpeg passes it.
    fn offered(formats: &[AVPixelFormat]) -> Vec<AVPixelFormat> {
        let mut v = formats.to_vec();
        v.push(AVPixelFormat::AV_PIX_FMT_NONE);
        v
    }

    #[test]
    fn offer_scan_claims_mediacodec_only() {
        let mc_only = offered(&[AVPixelFormat::AV_PIX_FMT_MEDIACODEC]);
        assert!(offer_contains(
            mc_only.as_ptr(),
            AVPixelFormat::AV_PIX_FMT_MEDIACODEC
        ));
        assert!(!offer_contains(
            mc_only.as_ptr(),
            AVPixelFormat::AV_PIX_FMT_CUDA
        ));

        // Wanted format mid-list still matches (scan walks to NONE).
        let mixed = offered(&[
            AVPixelFormat::AV_PIX_FMT_NV12,
            AVPixelFormat::AV_PIX_FMT_MEDIACODEC,
            AVPixelFormat::AV_PIX_FMT_YUV420P,
        ]);
        assert!(offer_contains(
            mixed.as_ptr(),
            AVPixelFormat::AV_PIX_FMT_MEDIACODEC
        ));

        // Empty and null lists never match, never trap.
        let empty = offered(&[]);
        assert!(!offer_contains(
            empty.as_ptr(),
            AVPixelFormat::AV_PIX_FMT_MEDIACODEC
        ));
        assert!(!offer_contains(
            std::ptr::null(),
            AVPixelFormat::AV_PIX_FMT_MEDIACODEC
        ));
    }

    #[test]
    fn callback_mapping_claims_mediacodec_kind() {
        // A new HW kind must extend `get_format_callback_for` or decode
        // silently falls back to software. Function-pointer equality pins
        // the wiring without a GPU.
        fn addr(
            f: unsafe extern "C" fn(
                *mut ffmpeg_sys_next::AVCodecContext,
                *const AVPixelFormat,
            ) -> AVPixelFormat,
        ) -> usize {
            f as usize
        }
        assert_eq!(
            addr(get_format_callback_for(HwAccelKind::MediaCodec)),
            addr(get_format_mediacodec)
        );
        // The MediaCodec arm is its own function, not an alias of another
        // kind's arm (kind match, never a shared fallback).
        assert_ne!(
            addr(get_format_callback_for(HwAccelKind::MediaCodec)),
            addr(get_format_vaapi)
        );
        assert_ne!(
            addr(get_format_callback_for(HwAccelKind::MediaCodec)),
            addr(get_format_cuda)
        );
    }

    #[test]
    fn mediacodec_pixfmt_value_is_described_hw_format() {
        // `AV_PIX_FMT_MEDIACODEC` (`libavutil/pixfmt.h:316`) must be a
        // non-negative, HWACCEL-flagged format distinct from the software
        // formats — otherwise the extraction gate below could misroute it.
        let mc = AVPixelFormat::AV_PIX_FMT_MEDIACODEC as i32;
        assert!(mc >= 0, "MediaCodec pixfmt must be non-negative");
        assert!(hwaccel_format_flagged(mc));
        for sw in [
            AVPixelFormat::AV_PIX_FMT_NV12 as i32,
            AVPixelFormat::AV_PIX_FMT_YUV420P as i32,
            AVPixelFormat::AV_PIX_FMT_P010LE as i32,
        ] {
            assert_ne!(mc, sw, "MediaCodec arm must not claim software format {sw}");
        }
    }

    /// Live `AVCodecContext` with a pinned `GetFormatCtx` whose device is
    /// null (no NDK surface on this box). Same harness shape as the CUDA /
    /// VideoToolbox gate tests above.
    struct GateHarness {
        ctx: *mut ffmpeg_sys_next::AVCodecContext,
        gfc: Box<GetFormatCtx>,
    }

    impl GateHarness {
        fn new() -> Self {
            // SAFETY: fresh context owned by this harness; freed in Drop.
            unsafe {
                use ffmpeg_sys_next::*;
                let codec = avcodec_find_decoder(AVCodecID::AV_CODEC_ID_H264);
                assert!(!codec.is_null(), "H.264 decoder missing from linked FFmpeg");
                let ctx = avcodec_alloc_context3(codec);
                assert!(!ctx.is_null(), "avcodec_alloc_context3 failed (OOM)");
                let gfc = Box::new(GetFormatCtx {
                    hw_device_ctx: std::ptr::null_mut(),
                    hwdec_failed: AtomicBool::new(false),
                });
                (*ctx).opaque = &*gfc as *const GetFormatCtx as *mut std::ffi::c_void;
                Self { ctx, gfc }
            }
        }

        fn failed(&self) -> bool {
            self.gfc
                .hwdec_failed
                .load(std::sync::atomic::Ordering::SeqCst)
        }
    }

    impl Drop for GateHarness {
        fn drop(&mut self) {
            // SAFETY: context owned by this harness; Drop runs once.
            unsafe {
                ffmpeg_sys_next::avcodec_free_context(&mut self.ctx);
            }
        }
    }

    #[test]
    fn not_offered_falls_back_loud() {
        let h = GateHarness::new();
        let list = offered(&[AVPixelFormat::AV_PIX_FMT_NV12]);
        // SAFETY: live context + NONE-terminated list.
        let ret = unsafe { get_format_mediacodec(h.ctx, list.as_ptr()) };
        assert!(h.failed(), "missing MediaCodec offer must set hwdec_failed");
        assert_eq!(ret, AVPixelFormat::AV_PIX_FMT_NV12);
    }

    #[test]
    fn offered_without_device_falls_back_loud() {
        let h = GateHarness::new();
        let list = offered(&[
            AVPixelFormat::AV_PIX_FMT_NV12,
            AVPixelFormat::AV_PIX_FMT_MEDIACODEC,
        ]);
        // SAFETY: live context + NONE-terminated list. `avctx` is non-null
        // so `avcodec_default_get_format` returns the first offer.
        let ret = unsafe { get_format_mediacodec(h.ctx, list.as_ptr()) };
        assert!(
            h.failed(),
            "unusable MediaCodec device must set hwdec_failed"
        );
        assert_eq!(ret, AVPixelFormat::AV_PIX_FMT_NV12);
    }

    #[test]
    fn device_create_fails_closed_without_surface() {
        // No app surface exists on this box (and no NDK wiring this slice),
        // so creation fails closed — with and without a would-be device
        // pointer. Neither path may attempt a surfaceless FFmpeg device.
        for native_device in [None, Some(0x1 as *mut std::ffi::c_void)] {
            let err = match HwDeviceCtx::create(HwAccelKind::MediaCodec, None, native_device) {
                Ok(_) => panic!("MediaCodec device creation must fail closed this slice"),
                Err(e) => e,
            };
            let msg = err.to_string();
            assert!(
                msg.contains("ANativeWindow"),
                "diagnostic must name the surface remainder: {msg}"
            );
            assert!(
                msg.contains("NDK"),
                "diagnostic must name the NDK-wave follow-up: {msg}"
            );
        }
    }

    /// Extraction gate: a MediaCodec frame fails closed with the NDK-wave
    /// diagnostic on builds without the Android consumer. Needs the `ffmpeg`
    /// CLI for the fixture (same skip rule as the materialise tests); the
    /// gate itself needs no GPU or NDK.
    #[cfg(not(target_os = "android"))]
    #[test]
    fn mediacodec_frame_fails_closed_without_android_consumer() {
        use std::process::Command;

        let dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../target")
            .join(format!("mediacodec_fixtures_{}", std::process::id()));
        if let Err(e) = std::fs::create_dir_all(&dir) {
            eprintln!("SKIP: cannot create fixture dir {}: {e}", dir.display());
            return;
        }
        let clip = dir.join("sw.mkv");
        let gen = Command::new("ffmpeg")
            .args(["-hide_banner", "-y", "-loglevel", "error"])
            .args(["-f", "lavfi", "-i", "testsrc=size=64x48:rate=10:duration=1"])
            .args(["-pix_fmt", "nv12", "-c:v", "rawvideo"])
            .arg(&clip)
            .status();
        match gen {
            Err(e) => {
                eprintln!("SKIP: ffmpeg CLI not available: {e}");
                return;
            }
            Ok(s) => assert!(s.success(), "ffmpeg fixture encode failed"),
        }

        let interrupt = Arc::new(AtomicBool::new(false));
        let dec = match VideoDecoder::open(
            clip.to_str().unwrap(),
            HwAccelKind::Software,
            None,
            interrupt,
        ) {
            Ok(d) => d,
            Err(e) => {
                let _ = std::fs::remove_file(&clip);
                panic!("software decoder open failed: {e}");
            }
        };

        // A synthetic frame header carrying AV_PIX_FMT_MEDIACODEC fails
        // closed with the NDK-wave diagnostic. `data` stays null: the arm
        // rejects before any plane is touched.
        let fmt = AVPixelFormat::AV_PIX_FMT_MEDIACODEC as i32;
        // SAFETY: zeroed bindgen struct, never passed to FFmpeg. Only
        // `format` is read before the gate rejects.
        let mut frame: ffmpeg_sys_next::AVFrame = unsafe { std::mem::zeroed() };
        frame.format = fmt;
        let err = dec
            .extract_surface_handle(&frame, fmt)
            .expect_err("MediaCodec frame must fail closed off Android");
        let msg = err.to_string();
        assert!(
            msg.contains("AImageReader"),
            "diagnostic must name the missing consumer: {msg}"
        );
        assert!(
            msg.contains("NDK"),
            "diagnostic must name the NDK-wave follow-up: {msg}"
        );

        // The gate does not over-reject: a real software frame from the live
        // decoder still extracts as software.
        let mut dec = dec;
        let mut saw_software = false;
        while let Ok(Some(frame)) = dec.decode_one_frame() {
            match &frame.handle {
                HwSurfaceHandle::Software { .. } => saw_software = true,
                _ => panic!("expected Software handle, got {:?}", frame.handle),
            }
            break;
        }
        assert!(saw_software, "fixture produced no frames");
        let _ = std::fs::remove_file(&clip);
        let _ = std::fs::remove_dir(&dir);
    }

    /// BOX-GATED device proof (docs/31 §7.1–2): NDK surface handshake against
    /// a real app surface, `AV_PIX_FMT_MEDIACODEC` offer-and-accept on real
    /// silicon, first decoded frame with a non-null `AVMediaCodecBuffer`.
    /// Ignored here: no NDK, no device, no emulator on this box.
    ///
    /// Device-box runbook: provisioned NDK box + Vulkan-capable ARM64 device
    /// (or SwiftShader emulator image) per docs/31 D3; harness lends an
    /// `ANativeWindow` pair (docs/31 §5); run with
    /// `cargo test -p engine-decode --features ffmpeg -- --ignored` on that
    /// box. Assert: (a) `HwDeviceCtx::create(MediaCodec, None,
    /// Some(window))` succeeds; (b) per-codec probe log shows the
    /// `get_format_mediacodec` arm returning `AV_PIX_FMT_MEDIACODEC`
    /// (docs/31 §7.2 artifact); (c) first frame extracts to
    /// `HwSurfaceHandle::MediaCodec` with non-null `buffer_ptr`;
    /// (d) `av_mediacodec_release_buffer` with render set against the
    /// `AImageReader` window acquires one `AImage` per frame (§7.3).
    /// Pixel proofs (Tier-1 compare, Tier-0 import) belong to M3–M4, not here.
    #[test]
    #[ignore = "needs Android device + NDK surface + MediaCodec session (real HW, docs/31 §7.1-2)"]
    fn hw_mediacodec_negotiation_and_first_frame() {}

    /// BOX-GATED Tier-1 readback proof (docs/31 M3): HW decode → CPU readback
    /// → upload pixel-compares against Tier-2 software within tolerance, with
    /// the stall bound recorded. Ignored here: needs the device proof above
    /// plus the NDK-wave interop readback arm.
    ///
    /// Device-box runbook: same box as above; decode the M1 Tier-2 PNG
    /// fixture through MediaCodec, read back via the interop row, compare
    /// (8-bit rounding tolerance, not bit-exact); record median frame time
    /// vs Tier-2. See also `ColorMetadata` (crosses tiers untouched).
    #[test]
    #[ignore = "needs Android device + NDK-wave readback arm (Tier-1 compare, docs/31 M3)"]
    fn hw_mediacodec_tier1_readback_compare() {}
}

// ── VDPAU probe-order tests (readback-first arm) ──────────────────────────────
//
// Headless AND stub-build: `VdpauProbeTier` is pure (no FFmpeg types, no
// GPU, no X11). These run in both suites (`cargo test -p engine-decode` and
// `--features ffmpeg`).

#[cfg(test)]
mod vdpau_probe_tests {
    use super::VdpauProbeTier;
    use crate::HwAccelKind;

    #[test]
    fn order_is_readback_first_then_software_no_zero_copy() {
        // Two tiers only: the verdict keeps a zero-copy VDPAU→GL mapper
        // OUT, so there is no ZeroCopy member to probe (docs/04-decisions.md
        // 2026-10-13 VDPAU entry; mpv's only VDPAU mapper is the GL-gated
        // `vdpau-gl` driver, `video/out/opengl/hwdec_vdpau.c:239`).
        assert_eq!(
            VdpauProbeTier::probe_order(),
            [VdpauProbeTier::Readback, VdpauProbeTier::Software,]
        );
    }

    #[test]
    fn only_readback_is_box_gated() {
        assert!(VdpauProbeTier::Readback.is_box_gated());
        assert!(!VdpauProbeTier::Software.is_box_gated());

        // The gate reason must name the missing hardware + display so a
        // future reader knows exactly what closes it (Nouveau box + X11).
        let reason = VdpauProbeTier::Readback
            .box_gate_reason()
            .expect("gated tier names its proof");
        assert!(reason.contains("Nouveau"), "reason: {reason}");
        assert!(reason.contains("X11"), "reason: {reason}");
        assert!(VdpauProbeTier::Software.box_gate_reason().is_none());
    }

    #[test]
    fn decode_kind_per_tier() {
        // The HW tier decodes with VDPAU; the ladder ends at software.
        assert_eq!(VdpauProbeTier::Readback.decode_kind(), HwAccelKind::Vdpau);
        assert_eq!(
            VdpauProbeTier::Software.decode_kind(),
            HwAccelKind::Software
        );
    }

    #[test]
    fn kind_spelling_is_mpv_autoprobe_name() {
        // mpv `vd_lavc.c:278` probes exactly `"vdpau"`; the Display
        // spelling must agree so logs and trial records match the oracle.
        assert_eq!(HwAccelKind::Vdpau.to_string(), "vdpau");
        assert_ne!(HwAccelKind::Vdpau, HwAccelKind::Software);
        assert_ne!(HwAccelKind::Vdpau, HwAccelKind::Vaapi);
    }
}

// ── VDPAU negotiation tests (readback-first arm) ──────────────────────────────
//
// Headless: offer scans, callback mapping, gate behavior, handle extraction,
// and download gates run without a GPU, an X11 display, or libvdpau. Only
// the offered-plus-working-device path needs VDPAU-capable (Nouveau)
// hardware under X11 and stays a box-gated `#[ignore]`d proof below.

/// All tests in this module need the `ffmpeg` feature (FFmpeg types).
#[cfg(all(test, feature = "ffmpeg"))]
mod vdpau_negotiation_tests {
    use super::*;
    use crate::hw_frame::ColorMetadata;
    use ffmpeg_sys_next::AVPixelFormat;

    /// Offer list ending in `AV_PIX_FMT_NONE`, as FFmpeg passes it.
    fn offered(formats: &[AVPixelFormat]) -> Vec<AVPixelFormat> {
        let mut v = formats.to_vec();
        v.push(AVPixelFormat::AV_PIX_FMT_NONE);
        v
    }

    #[test]
    fn offer_scan_claims_vdpau_only() {
        let vdpau_only = offered(&[AVPixelFormat::AV_PIX_FMT_VDPAU]);
        assert!(offer_contains(
            vdpau_only.as_ptr(),
            AVPixelFormat::AV_PIX_FMT_VDPAU
        ));
        assert!(!offer_contains(
            vdpau_only.as_ptr(),
            AVPixelFormat::AV_PIX_FMT_CUDA
        ));

        // Wanted format mid-list still matches (scan walks to NONE).
        let mixed = offered(&[
            AVPixelFormat::AV_PIX_FMT_NV12,
            AVPixelFormat::AV_PIX_FMT_VDPAU,
            AVPixelFormat::AV_PIX_FMT_YUV420P,
        ]);
        assert!(offer_contains(
            mixed.as_ptr(),
            AVPixelFormat::AV_PIX_FMT_VDPAU
        ));

        // Empty and null lists never match, never trap.
        let empty = offered(&[]);
        assert!(!offer_contains(
            empty.as_ptr(),
            AVPixelFormat::AV_PIX_FMT_VDPAU
        ));
        assert!(!offer_contains(
            std::ptr::null(),
            AVPixelFormat::AV_PIX_FMT_VDPAU
        ));
    }

    #[test]
    fn callback_mapping_claims_vdpau_kind() {
        // A new HW kind must extend `get_format_callback_for` or decode
        // silently falls back to software. Function-pointer equality pins
        // the wiring without a GPU or X11 display.
        fn addr(
            f: unsafe extern "C" fn(
                *mut ffmpeg_sys_next::AVCodecContext,
                *const AVPixelFormat,
            ) -> AVPixelFormat,
        ) -> usize {
            f as usize
        }
        assert_eq!(
            addr(get_format_callback_for(HwAccelKind::Vdpau)),
            addr(get_format_vdpau)
        );
        // The VDPAU arm is its own function, not an alias of another
        // kind's arm (kind match, never a shared fallback).
        assert_ne!(
            addr(get_format_callback_for(HwAccelKind::Vdpau)),
            addr(get_format_vaapi)
        );
        assert_ne!(
            addr(get_format_callback_for(HwAccelKind::Vdpau)),
            addr(get_format_cuda)
        );
        assert_ne!(
            addr(get_format_callback_for(HwAccelKind::Vdpau)),
            addr(get_format_mediacodec)
        );
    }

    #[test]
    fn vdpau_pixfmt_value_is_described_hw_format() {
        // `AV_PIX_FMT_VDPAU` (`libavutil/pixfmt.h:194`) must be a
        // non-negative, HWACCEL-flagged format distinct from the software
        // formats — otherwise the extraction gate below could misroute it.
        let vdpau = AVPixelFormat::AV_PIX_FMT_VDPAU as i32;
        assert!(vdpau >= 0, "VDPAU pixfmt must be non-negative");
        assert!(hwaccel_format_flagged(vdpau));
        for sw in [
            AVPixelFormat::AV_PIX_FMT_NV12 as i32,
            AVPixelFormat::AV_PIX_FMT_YUV420P as i32,
            AVPixelFormat::AV_PIX_FMT_P010LE as i32,
        ] {
            assert_ne!(vdpau, sw, "VDPAU arm must not claim software format {sw}");
        }
    }

    /// Live `AVCodecContext` with a pinned `GetFormatCtx` whose device is
    /// null (no VDPAU hardware on this box). Same harness shape as the CUDA /
    /// VideoToolbox / MediaCodec gate tests above.
    struct GateHarness {
        ctx: *mut ffmpeg_sys_next::AVCodecContext,
        gfc: Box<GetFormatCtx>,
    }

    impl GateHarness {
        fn new() -> Self {
            // SAFETY: fresh context owned by this harness; freed in Drop.
            unsafe {
                use ffmpeg_sys_next::*;
                let codec = avcodec_find_decoder(AVCodecID::AV_CODEC_ID_H264);
                assert!(!codec.is_null(), "H.264 decoder missing from linked FFmpeg");
                let ctx = avcodec_alloc_context3(codec);
                assert!(!ctx.is_null(), "avcodec_alloc_context3 failed (OOM)");
                let gfc = Box::new(GetFormatCtx {
                    hw_device_ctx: std::ptr::null_mut(),
                    hwdec_failed: AtomicBool::new(false),
                });
                (*ctx).opaque = &*gfc as *const GetFormatCtx as *mut std::ffi::c_void;
                Self { ctx, gfc }
            }
        }

        fn failed(&self) -> bool {
            self.gfc
                .hwdec_failed
                .load(std::sync::atomic::Ordering::SeqCst)
        }
    }

    impl Drop for GateHarness {
        fn drop(&mut self) {
            // SAFETY: context owned by this harness; Drop runs once.
            unsafe {
                ffmpeg_sys_next::avcodec_free_context(&mut self.ctx);
            }
        }
    }

    #[test]
    fn not_offered_falls_back_loud() {
        let h = GateHarness::new();
        let list = offered(&[AVPixelFormat::AV_PIX_FMT_NV12]);
        // SAFETY: live context + NONE-terminated list.
        let ret = unsafe { get_format_vdpau(h.ctx, list.as_ptr()) };
        assert!(h.failed(), "missing VDPAU offer must set hwdec_failed");
        assert_eq!(ret, AVPixelFormat::AV_PIX_FMT_NV12);
    }

    #[test]
    fn offered_without_device_falls_back_loud() {
        let h = GateHarness::new();
        let list = offered(&[
            AVPixelFormat::AV_PIX_FMT_NV12,
            AVPixelFormat::AV_PIX_FMT_VDPAU,
        ]);
        // SAFETY: live context + NONE-terminated list. `avctx` is non-null
        // so `avcodec_default_get_format` returns the first offer.
        let ret = unsafe { get_format_vdpau(h.ctx, list.as_ptr()) };
        assert!(h.failed(), "unusable VDPAU device must set hwdec_failed");
        assert_eq!(ret, AVPixelFormat::AV_PIX_FMT_NV12);
    }

    #[test]
    fn device_create_fails_closed_without_x11_display() {
        // A bogus display name fails deterministically on EVERY box
        // (XOpenDisplay cannot resolve it), so this pins the fail-closed
        // diagnostic without assuming anything about the local X server.
        let err =
            match HwDeviceCtx::create(HwAccelKind::Vdpau, Some("avio-nonexistent-display"), None) {
                Ok(_) => panic!("VDPAU device creation must fail closed without X11"),
                Err(e) => e,
            };
        let msg = err.to_string();
        assert!(
            msg.contains("X11"),
            "diagnostic must name the X11 requirement: {msg}"
        );
        assert!(
            msg.contains("VDPAU-capable"),
            "diagnostic must name the driver remainder: {msg}"
        );
    }

    /// Synthetic VDPAU frame header: format set, `data[3]` faked (never
    /// dereferenced — only the pointer value is read). No device, no X11.
    fn synthetic_vdpau_frame(surface: usize) -> ffmpeg_sys_next::AVFrame {
        // SAFETY: zeroed bindgen struct, never passed to FFmpeg. Only
        // `format` and `data[3]` are read before the gate decides.
        let mut frame: ffmpeg_sys_next::AVFrame = unsafe { std::mem::zeroed() };
        frame.format = AVPixelFormat::AV_PIX_FMT_VDPAU as i32;
        frame.data[3] = surface as *mut u8;
        frame
    }

    // Linux-only test: exercises the Nvdec/Vdpau arms, whose
    // enum variants and methods are #[cfg(target_os = "linux")].
    #[cfg(target_os = "linux")]
    #[test]
    fn handle_extracts_surface_id_from_data3() {
        let frame = synthetic_vdpau_frame(0x1234);
        match vdpau_handle_from_frame(&frame).expect("valid VDPAU frame") {
            HwSurfaceHandle::Vdpau { surface } => assert_eq!(surface, 0x1234),
            #[allow(unreachable_patterns)]
            other => panic!("expected Vdpau handle, got {other:?}"),
        }
    }

    // Two platform-shaped expectations, because `vdpau_handle_from_frame`
    // returns DIFFERENT errors per platform (linux block reads data[3];
    // the non-Linux block fails closed earlier with its own message). The
    // old single test asserted only the Linux string and failed on Windows.
    #[cfg(target_os = "linux")]
    #[test]
    fn handle_rejects_null_surface() {
        let frame = synthetic_vdpau_frame(0);
        let err = vdpau_handle_from_frame(&frame).expect_err("null surface must fail");
        assert!(
            err.to_string().contains("data[3]"),
            "unexpected error: {err}"
        );
    }

    #[cfg(not(target_os = "linux"))]
    #[test]
    fn handle_fails_closed_on_non_linux() {
        // Same input; on a non-Linux build the arm fails closed before the
        // null check, with the verdict-cited message rather than a Linux one.
        let frame = synthetic_vdpau_frame(0);
        let err = vdpau_handle_from_frame(&frame).expect_err("VDPAU must fail closed off Linux");
        let msg = err.to_string();
        assert!(
            msg.contains("non-Linux") && msg.contains("VDPAU"),
            "unexpected error: {msg}"
        );
    }

    #[test]
    fn download_rejects_non_vdpau_format() {
        // SAFETY: zeroed bindgen struct, never passed to FFmpeg. The format
        // gate rejects before any plane is touched.
        let mut frame: ffmpeg_sys_next::AVFrame = unsafe { std::mem::zeroed() };
        frame.format = AVPixelFormat::AV_PIX_FMT_NV12 as i32;
        let err = vdpau_transfer_to_cpu(&frame).expect_err("software frame must fail");
        assert!(
            err.to_string().contains("AV_PIX_FMT_VDPAU"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn download_rejects_null_surface_before_transfer() {
        let frame = synthetic_vdpau_frame(0);
        let err = vdpau_transfer_to_cpu(&frame).expect_err("null surface must fail");
        assert!(
            err.to_string().contains("data[3]"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn download_rejects_missing_frames_ctx_before_transfer() {
        // Valid format + surface + dims, but no device chain: fails closed
        // with the named link before any FFmpeg transfer call runs.
        let mut frame = synthetic_vdpau_frame(0x1234);
        frame.width = 64;
        frame.height = 48;
        let err = vdpau_transfer_to_cpu(&frame).expect_err("missing frames ctx must fail");
        assert!(
            err.to_string().contains("hw_frames_ctx"),
            "unexpected error: {err}"
        );
    }

    /// `HwFrame::vdpau_readback` rejects non-VDPAU handles before the guard
    /// is touched (HW bytes belong to their own row's arm, never this one).
    // Linux-only test: exercises the Nvdec/Vdpau arms, whose
    // enum variants and methods are #[cfg(target_os = "linux")].
    #[cfg(target_os = "linux")]
    #[test]
    fn method_rejects_non_vdpau_handle() {
        let hw = HwFrame::new(
            HwSurfaceHandle::Software {
                width: 64,
                height: 48,
                pix_fmt: CpuFrame::PIX_FMT_NV12,
            },
            0,
            0,
            64,
            48,
            0,
            ColorMetadata::default(),
        );
        let err = hw.vdpau_readback().expect_err("Software handle must fail");
        assert!(err.to_string().contains("Vdpau"), "unexpected error: {err}");
    }

    /// A `Vdpau` handle without a live guard fails closed. It never reads
    /// freed memory.
    #[cfg(target_os = "linux")]
    #[test]
    fn method_needs_live_guard() {
        let hw = HwFrame::new(
            HwSurfaceHandle::Vdpau { surface: 0x1234 },
            0,
            0,
            64,
            48,
            0,
            ColorMetadata::default(),
        );
        let err = hw.vdpau_readback().expect_err("missing guard must fail");
        assert!(
            err.to_string().contains("drop guard"),
            "unexpected error: {err}"
        );
    }

    /// BOX-GATED device proof: VDPAU device creation against a real X11
    /// display, `AV_PIX_FMT_VDPAU` offer-and-accept on real silicon, first
    /// decoded frame with a non-null `VdpVideoSurface`. Ignored here: no X
    /// server, no VDPAU driver, no Nouveau hardware on this box.
    ///
    /// Nouveau-box runbook: X11 session on VDPAU-capable (Nouveau/NVIDIA)
    /// hardware with `DISPLAY` set; run with
    /// `cargo test -p engine-decode --features ffmpeg -- --ignored` on that
    /// box. Assert: (a) `HwDeviceCtx::create(Vdpau, None, None)` succeeds
    /// (FFmpeg opens `$DISPLAY`); (b) per-codec probe log shows the
    /// `get_format_vdpau` arm returning `AV_PIX_FMT_VDPAU`
    /// (`libavutil/pixfmt.h:194`); (c) first frame extracts to
    /// `HwSurfaceHandle::Vdpau` with a nonzero `surface`; (d) the surface
    /// validates under the VDPAU runtime for the decoded size. Pixel proofs
    /// (Tier-1 compare) belong to the readback proof below, not here.
    #[test]
    #[ignore = "needs X11 display + VDPAU-capable (Nouveau) hardware (real HW)"]
    fn hw_vdpau_negotiation_and_first_frame() {}

    /// BOX-GATED Tier-1 readback proof: HW decode → `av_hwframe_transfer_data`
    /// → `CpuFrame` → upload pixel-compares against Tier-2 software within
    /// tolerance, with the stall bound recorded. Ignored here: needs the
    /// device proof above (no VDPAU hardware on this box).
    ///
    /// Nouveau-box runbook: same box as above; decode an H.264 fixture
    /// through VDPAU, download via `HwFrame::vdpau_readback`, compare against
    /// the software-decode `CpuFrame` (8-bit rounding tolerance, not
    /// bit-exact); record median frame time vs Tier-2. The
    /// `VdpVideoSurfaceGetBitsYCbCr` alternative stays box-gated too: it may
    /// be trialled only if it links with no new system dependencies (no
    /// libvdpau link may be added for the trial — if the link is needed and
    /// absent, the trial stops and reports). See also `ColorMetadata`
    /// (crosses tiers untouched).
    #[test]
    #[ignore = "needs X11 display + VDPAU-capable (Nouveau) hardware (Tier-1 compare)"]
    fn hw_vdpau_tier1_readback_compare() {}
}

