//! Renderer + output-queue unit tests: software passthrough, Tier-1/2 clean
//! failures, pacing bounds. Driven with synthetic frames, no GPU.

use std::os::raw::c_void;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use crossbeam_channel::bounded;
use engine_core::{
    EngineError, EngineEvent, EventBus, MediaClock, PlaybackParams, PlaybackState, PropertyRegistry,
};
use engine_decode::{ColorMetadata, CropRect, FrameOrientation, HwSurfaceHandle, SampleAspectRatio};
use parking_lot::Mutex;

use super::super::*;
use super::{TestSource, synth_frame, synth_nvdec_frame, synth_vaapi_frame};

#[test]
fn output_queue_evicts_oldest() {
    let drops = Arc::new(AtomicUsize::new(0));
    let q = OutputQueue::new(OUTPUT_QUEUE_DEPTH);

    for i in 0..5 {
        let drops = Arc::clone(&drops);
        let frame = OutputFrame {
            native_handle: i as *mut c_void,
            width: i as u32,
            height: 1,
            pts_seconds: i as f64,
            color: ColorMetadata::default(),
            crop: CropRect::default(),
            orientation: FrameOrientation::default(),
            sar: SampleAspectRatio::default(),
            d3d_frame: None,
            recycle_drop: Some(Box::new(move || {
                drops.fetch_add(1, Ordering::Relaxed);
            })),
        };
        q.push(frame);
    }

    // Capacity OUTPUT_QUEUE_DEPTH → the two oldest (0, 1) were evicted
    // and their drop closures ran synchronously on push.
    assert_eq!(q.len(), 3);
    assert_eq!(drops.load(Ordering::Relaxed), 2);

    // Remaining are the three newest, in FIFO order.
    let first = q.pop().unwrap();
    assert_eq!(first.pts_seconds, 2.0);
    let second = q.pop().unwrap();
    assert_eq!(second.pts_seconds, 3.0);
    let third = q.pop().unwrap();
    assert_eq!(third.pts_seconds, 4.0);
    assert!(q.pop().is_none());
}

/// Without an attached pipeline `render_software` keeps the legacy CPU
/// passthrough: queue/acquire/release stay testable headlessly. In
/// full-feature builds the `to_cpu_frame` attempt on this synthetic
/// frame fails (no live AVFrame guard) and falls back to the same
/// passthrough — one contract on every config.
#[test]
fn render_software_passthrough_without_pipeline() {
    let mut renderer = Renderer::new();
    assert!(!renderer.warned_software);
    let out = renderer
        .render_software(synth_frame(3))
        .expect("passthrough must succeed");
    assert!(renderer.warned_software);
    assert!(!out.native_handle.is_null());
    assert_eq!((out.width, out.height), (64, 48));
    assert_eq!(out.pts_seconds, 3.0 * 40_000.0 / 1_000_000.0);
    assert!(out.d3d_frame.is_none());
    assert!(out.recycle_drop.is_some());
    // Second frame: warned-once stays silent but still passes through.
    let out2 = renderer
        .render_software(synth_frame(4))
        .expect("passthrough must succeed");
    assert_eq!(out2.pts_seconds, 4.0 * 40_000.0 / 1_000_000.0);
}

/// Dispatch-level pin for the Tier-2 D3D11 arm (docs/38 item 1): with no
/// D3D11 device attached, a software frame routed through `render_frame`
/// must fail closed into the legacy CPU passthrough — never an error,
/// never a panic, never a `d3d_frame`. Runs on every config; on the
/// arm builds (Windows + `d3d11` + FFmpeg proxy) it exercises the new
/// `d3d11_device.is_some()` gate's `None` path, everywhere else it pins
/// the byte-identical passthrough. Warned-once discipline is reused,
/// not extended: exactly one `warned_software` transition for two
/// frames.
#[test]
fn render_frame_software_without_d3d11_device_keeps_passthrough() {
    let mut renderer = Renderer::new();
    renderer.attach_d3d11_device(None);
    assert!(!renderer.warned_software);
    for n in 0..2 {
        let out = renderer
            .render_frame(synth_frame(n))
            .expect("no-device software frame must pass through");
        assert!(!out.native_handle.is_null());
        assert_eq!((out.width, out.height), (64, 48));
        assert!(out.d3d_frame.is_none());
        assert!(out.recycle_drop.is_some());
    }
    assert!(
        renderer.warned_software,
        "passthrough must reuse the single warned-once transition"
    );
}

/// Dispatch-level pin for the YUV420P retry (docs/38 item 1): a planar
/// YUV420P software frame with no live bytes — the handle shape MPEG-4
/// SW decode vends — routed through `render_software` with no D3D11
/// device attached must keep the legacy CPU passthrough (warned-once,
/// `d3d_frame: None`), never an error. The retry engagement itself
/// (YUV420P → NV12 → upload) is pinned headlessly by the decode-side
/// dispatch test (`yuv420p_retry_engages_where_to_cpu_frame_fails`,
/// the exact `to_cpu_frame`-Err condition this arm retries on) and on
/// hardware by the P1 `d3d11_player` run — the windows-only upload arm
/// cannot execute on this box.
#[test]
fn render_software_yuv420p_without_device_keeps_passthrough() {
    let mut renderer = Renderer::new();
    renderer.attach_d3d11_device(None);
    assert!(!renderer.warned_software);
    // pix_fmt 0 == AV_PIX_FMT_YUV420P: the MPEG-4 handle shape.
    let frame = HwFrame::new(
        HwSurfaceHandle::Software {
            width: 64,
            height: 48,
            pix_fmt: 0,
        },
        40_000,
        40_000,
        64,
        48,
        1,
        ColorMetadata::default(),
    );
    let out = renderer
        .render_software(frame)
        .expect("YUV420P without device must pass through");
    assert!(renderer.warned_software);
    assert!(!out.native_handle.is_null());
    assert_eq!((out.width, out.height), (64, 48));
    assert!(out.d3d_frame.is_none());
    assert!(out.recycle_drop.is_some());
}

/// Fail-clean spellings the Tier-2 D3D11 arm relies on when unbuilt
/// (off the D3D stack there is no device to upload with and no live
/// bytes to upload — every failure below must carry a diagnostic,
/// never panic or succeed silently):
/// * the stub `D3dFrame::upload_cpu_frame` reports `NotBuilt`, which
///   maps to `EngineError::GpuError { backend: "d3d" }` (same mapping
///   the Tier-1 tail in `render_d3d11va` uses);
/// * an un-materialisable software frame reports `DecodeError`,
///   which maps to `EngineError::DecodeError` (the
///   `to_cpu_frame`-failure fallthrough spelling).
///
/// Pure mapping assertions — no GPU, no FFmpeg, runs on every config
/// where the upload primitive is a stub. Where the primitive is real
/// (Windows + `d3d11`) this compiles out: the live upload path is
/// box-proven via the P1 `d3d11_player` run (docs/38 item 1), never
/// claimed from a stub build.
#[cfg(not(all(target_os = "windows", feature = "d3d11")))]
#[test]
fn tier2_d3d11_unbuilt_errors_carry_diagnostics() {
    let unbuilt = EngineError::from(engine_gpu_d3d::GpuD3dError::NotBuilt);
    let msg = unbuilt.to_string();
    assert!(
        matches!(unbuilt, EngineError::GpuError { .. }),
        "NotBuilt must map to GpuError, got: {msg}"
    );
    assert!(
        msg.contains("d3d"),
        "GpuError must name the backend, got: {msg}"
    );
    let no_bytes = EngineError::from(engine_decode::DecodeError::SurfaceExtract(
        "Tier-2 D3D11 upload needs software frame bytes".into(),
    ));
    let msg = no_bytes.to_string();
    assert!(
        matches!(no_bytes, EngineError::DecodeError { .. }),
        "un-materialisable bytes must map to DecodeError, got: {msg}"
    );
    assert!(!msg.is_empty(), "diagnostic must not be empty");
}

/// With the full NVDEC stack but no attached pipeline, an NVDEC frame
/// must fail with a clean `InvalidState` naming the fix — never a panic,
/// never a silent success, never a driver touch (the pipeline gate runs
/// before layout extraction, import, and readback).
#[cfg(all(
    feature = "linux-nvdec-vulkan",
    feature = "libplacebo",
    target_os = "linux"
))]
#[test]
fn render_nvdec_needs_pipeline() {
    let mut renderer = Renderer::new();
    let err = match renderer.render_frame(synth_nvdec_frame(0)) {
        Ok(_) => panic!("NVDEC must not render without a pipeline"),
        Err(e) => e,
    };
    let msg = err.to_string();
    assert!(
        msg.contains("no render pipeline"),
        "error must name the fix, got: {msg}"
    );
}

/// With the full VAAPI stack but no attached pipeline, a VAAPI frame
/// must fail with a clean `InvalidState` naming the fix — never a panic,
/// never a silent success, never a driver touch (the pipeline gate runs
/// before import and readback). Mirror of `render_nvdec_needs_pipeline`;
/// pins the VAAPI Tier-0→Tier-1 tail entry gate.
#[cfg(all(
    feature = "linux-vaapi-vulkan",
    feature = "libplacebo",
    target_os = "linux"
))]
#[test]
fn render_vaapi_needs_pipeline() {
    let mut renderer = Renderer::new();
    let err = match renderer.render_frame(synth_vaapi_frame(0)) {
        Ok(_) => panic!("VAAPI must not render without a pipeline"),
        Err(e) => e,
    };
    let msg = err.to_string();
    assert!(
        msg.contains("no render pipeline"),
        "error must name the fix, got: {msg}"
    );
}

/// Without the NVDEC stack an NVDEC frame must fail with a clean
/// `EngineError` — never a panic, never a silent success. (With the
/// stack the same frame takes the `render_nvdec` arm above.) Linux-only:
/// the `Nvdec` handle variant itself is Linux-gated, like the Windows
/// `d3d11va_frame_errors_cleanly_off_target` twin.
#[cfg(all(
    target_os = "linux",
    not(all(feature = "linux-nvdec-vulkan", feature = "libplacebo"))
))]
#[test]
fn nvdec_frame_errors_cleanly_without_stack() {
    let mut renderer = Renderer::new();
    let err = match renderer.render_frame(synth_nvdec_frame(0)) {
        Ok(_) => panic!("NVDEC must not render without the Linux+nvdec stack"),
        Err(e) => e,
    };
    assert!(
        !err.to_string().is_empty(),
        "import failure must carry a diagnostic, got empty"
    );
}

/// Warning discipline (docs/14 §9, §10.5): per-frame render failures —
/// including Tier-1-exhausted frames — surface through the single
/// warned-once path, never as per-frame bus warnings. Drive five failing
/// VAAPI frames (no pipeline on any Linux config: stub builds hit the
/// unsupported-surface catch-all, full builds hit the no-pipeline gate)
/// through a live session and assert exactly one `Warning` reaches the
/// bus. The FIFO `EndOfStream` marker lands behind every frame, so the
/// observed `EndOfFile` proves all five failures were processed first.
#[cfg(target_os = "linux")]
#[test]
fn session_render_failures_warn_once() {
    let (src_tx, src_rx) = bounded::<HwFrame>(8);
    let source = Box::new(TestSource {
        rx: src_rx,
        seek_count: Arc::new(AtomicUsize::new(0)),
    });

    let event_bus = Arc::new(EventBus::new(64));
    let state = Arc::new(Mutex::new(PlaybackState::Idle));
    let mut session = PlaybackSession::new(
        source,
        Arc::clone(&event_bus),
        Arc::clone(&state),
        Arc::new(Mutex::new(PropertyRegistry::new())),
        1,
        0,
        Some(1_000_000),
        Arc::new(AtomicBool::new(false)),
        Arc::new(MediaClock::new()),
        Arc::new(Mutex::new(PlaybackParams::default())),
    );

    session.set_playing(true);
    session.spawn();

    for i in 0..5 {
        src_tx.send(synth_vaapi_frame(i)).unwrap();
    }
    drop(src_tx);

    // Wait for EndOfFile: every failure is FIFO-ahead of it. Count
    // warnings from the start — the first loop must not discard them.
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    let mut saw_eof = false;
    let mut warnings = 0usize;
    while std::time::Instant::now() < deadline {
        if let Some(ev) = event_bus.try_recv() {
            match ev {
                EngineEvent::EndOfFile => {
                    saw_eof = true;
                    break;
                }
                EngineEvent::Warning(msg) => {
                    warnings += 1;
                    assert!(!msg.is_empty(), "warning must carry a diagnostic");
                }
                _ => {}
            }
        } else {
            std::thread::sleep(Duration::from_millis(5));
        }
    }
    assert!(saw_eof, "EndOfFile must fire after the failing frames");

    // Drain everything else: no second warning may arrive late.
    std::thread::sleep(Duration::from_millis(100));
    while let Some(ev) = event_bus.try_recv() {
        if let EngineEvent::Warning(msg) = ev {
            warnings += 1;
            assert!(!msg.is_empty(), "warning must carry a diagnostic");
        }
    }
    assert_eq!(
        warnings, 1,
        "five per-frame failures must produce exactly one bus warning"
    );
    assert_eq!(
        session.output_len(),
        0,
        "failed frames must never reach the output queue"
    );

    session.shutdown();
}

/// Lavapipe loop core (§10.6), BOX-GATED: synthetic NV12 `CpuFrame` →
/// `render_software_upload` (the exact shared tail the Tier-1 per-frame
/// fallbacks call) → assert a live output handle with correct dims.
///
/// Needs a Vulkan device — lavapipe ICD or real GPU. This VM has neither
/// (no ICD), so this stays `#[ignore]`d here and runs on a lavapipe box
/// with:
/// `cargo test -p engine-ffi --features linux-vaapi-vulkan,libplacebo,linux-nvdec-vulkan tier1_upload_loop_lavapipe -- --ignored`.
/// Do NOT claim it ran until it goes green there.
#[cfg(all(
    feature = "linux-nvdec-vulkan",
    feature = "libplacebo",
    target_os = "linux"
))]
#[test]
#[ignore = "box-gated (§10.6): needs a Vulkan device (lavapipe ICD or real GPU)"]
fn tier1_upload_loop_lavapipe() {
    use engine_decode::CpuFrame;
    use engine_gpu_vulkan::VulkanDevice;
    use engine_render::{RenderParams, RenderPipeline};

    let device = VulkanDevice::create(None).expect("lavapipe box must create a device");
    let pipeline =
        RenderPipeline::create(&device).expect("lavapipe box must create a pipeline");

    // 64×48 NV12, compact strides, mid-grey content.
    let cpu = CpuFrame::new(
        64,
        48,
        CpuFrame::PIX_FMT_NV12,
        [vec![0x80u8; 64 * 48], vec![0x80u8; 64 * 24]],
        [64, 64],
        ColorMetadata::default(),
        0,
    )
    .expect("synthetic CpuFrame must validate");
    let params = RenderParams {
        output_width: 64,
        output_height: 48,
        color: ColorMetadata::default(),
        hdr_tonemapping: false,
        deband: true,
        scale_filter: String::new(),
    };
    let out = pipeline
        .render_software_upload(&cpu, &params)
        .expect("lavapipe upload must succeed");
    assert_ne!(out.vk_image, 0, "upload must yield a live VkImage");
    assert_eq!((out.width, out.height), (64, 48));
}

/// The frame-channel bound feeds the D3D11VA pool formula: changing one
/// without the other starves or wastes decoder surfaces (docs/24 §2.4).
/// The formula itself is pinned in `engine-decode`; this test pins the
/// tie between the two crates.
#[test]
fn pool_inputs_match_channel_bounds() {
    use engine_decode::decoder::{
        d3d11_pool_size, D3D11_MAX_EMBEDDER_HELD, D3D11_OUTPUT_QUEUE_DEPTH, D3D11_RENDER_HELD,
        D3D11_RENDER_QUEUE_DEPTH, D3D11_TRANSIENT_HEADROOM,
    };
    assert_eq!(
        FRAME_CHANNEL_DEPTH, D3D11_OUTPUT_QUEUE_DEPTH as usize,
        "pool channel term tracks the frame channel"
    );
    assert_eq!(
        OUTPUT_QUEUE_DEPTH, D3D11_RENDER_QUEUE_DEPTH as usize,
        "pool output term tracks the output queue"
    );
    // Non-floor case: pool = codec + channel + render + output + held
    // + transient.
    assert_eq!(
        d3d11_pool_size(
            10,
            FRAME_CHANNEL_DEPTH as u32,
            OUTPUT_QUEUE_DEPTH as u32,
            D3D11_MAX_EMBEDDER_HELD
        ),
        10 + FRAME_CHANNEL_DEPTH as u32
            + engine_decode::decoder::D3D11_RENDER_HELD
            + OUTPUT_QUEUE_DEPTH as u32
            + D3D11_MAX_EMBEDDER_HELD
            + D3D11_TRANSIENT_HEADROOM
    );
}

/// A D3D11VA frame on a Windows build without the `d3d11` feature must
/// fail with a clean `EngineError` — never a panic, never a silent
/// success. (With the feature the same arm imports zero-copy; without a
/// device to import with there is only the clean error.) Windows-only:
/// the `D3d11va` handle variant itself is Windows-gated, so Linux has
/// no such frame to feed this arm.
#[cfg(target_os = "windows")]
#[test]
fn d3d11va_frame_errors_cleanly_off_target() {
    let frame = HwFrame::new(
        HwSurfaceHandle::D3d11va {
            texture_ptr: std::ptr::null_mut(),
            subresource: 0,
        },
        0,
        40_000,
        64,
        48,
        0,
        ColorMetadata::default(),
    );
    let mut renderer = Renderer::new();
    // `err().expect(...)`, not `expect_err(...)`: the latter needs
    // `OutputFrame: Debug` (it prints the unexpected `Ok` value) and
    // `OutputFrame` holds a `Box<dyn FnOnce()>` that can never be
    // `Debug`. Same contract — panics with this message on success.
    let err = renderer
        .render_frame(frame)
        .err()
        .expect("D3D11VA must not render without the Windows+d3d11 stack");
    assert!(
        !err.to_string().is_empty(),
        "import failure must carry a diagnostic, got empty"
    );
}

/// A VideoToolbox frame on macOS without an attached Metal device must
/// fail with a clean `EngineError` naming the fix — never a panic, never
/// a silent success, never a driver touch (the device gate runs before
/// import and readback). (With the device + import row the same arm
/// imports zero-copy; without a device to import with there is only the
/// clean error.) macOS-only: the `VideoToolbox` handle variant itself is
/// macOS-gated, so Linux has no such frame to feed this arm.
///
/// COMPILE-UNVERIFIABLE-HERE: macOS-only test; the Linux VM compiles it
/// out (same pattern as `d3d11va_frame_errors_cleanly_off_target` on
/// Windows). macOS CI must run it.
#[cfg(target_os = "macos")]
#[test]
fn videotoolbox_frame_errors_cleanly_without_device() {
    let frame = HwFrame::new(
        HwSurfaceHandle::VideoToolbox {
            cv_pixel_buffer: std::ptr::null_mut(),
        },
        0,
        40_000,
        64,
        48,
        0,
        ColorMetadata::default(),
    );
    let mut renderer = Renderer::new();
    let err = renderer
        .render_frame(frame)
        .expect_err("VideoToolbox must not render without a Metal device");
    let msg = err.to_string();
    assert!(
        msg.contains("no Metal device"),
        "error must name the fix, got: {msg}"
    );
}
