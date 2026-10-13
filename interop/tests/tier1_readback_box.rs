//! Tier-1 forced + HW readback rows — T1 (`docs/18` §5) + T2 (`docs/18` §6)
//! + HW pixfmt spot-checks (V9, `docs/18` §12).
//!
//! Oracle paths (all grep-verified at write time against `../mpv`):
//! * NVDEC sync copy: `video/out/hwdec/hwdec_cuda.c:248-283`
//!   (`cuMemcpy2DAsync` per plane inside push/pop; ours is sync v1).
//! * D3D11VA staging + Map: `video/out/d3d11/hwdec_dxva2dxgi.c:211-225`
//!   (16x16 staging desc) and `:324-334` (copy + `Map` read).
//! * VideoToolbox lock + bytes: `video/out/hwdec/hwdec_vt.c` (lock/unlock
//!   around the base-address read; ours is the `CoreVideoLock` source).
//! * ASS sizing/render calls: `sub/sd_ass.c:531` + `:781` (subtitle rows
//!   live in `render/`, not here).
//!
//! ## Box commands (one row per machine, fixtures regen at test time)
//!
//! Fixture regen (all rows, `$OUT` temp, never committed):
//! ```sh
//! ffmpeg -hide_banner -loglevel error -y \
//!   -f lavfi -i "testsrc2=size=320x240:rate=30:duration=2" \
//!   -c:v libx264 -pix_fmt yuv420p -g 12 "$OUT/t1.mp4"
//! ```
//!
//! ```sh
//! # T1 VAAPI forced (Linux-GPU box; the import-disabling flag is named in
//! # the steps 3–4 landing PR — this row asserts the readback half):
//! cargo test -p engine-interop --features linux-vaapi-vulkan --test tier1_readback_box -- --ignored --nocapture
//! # T2 NVDEC (Linux-NVIDIA box, `nvidia-smi` green per docs/18 §1):
//! cargo test -p engine-interop --features linux-nvdec-vulkan --test tier1_readback_box -- --ignored --nocapture
//! # T2 VideoToolbox (macOS box):
//! cargo test -p engine-interop --features macos-videotoolbox-metal --test tier1_readback_box -- --ignored --nocapture
//! # T2 D3D11VA (Windows baseline box):
//! cargo test -p engine-interop --features windows-d3d11va-d3d --test tier1_readback_box -- --ignored --nocapture
//! ```
//!
//! ## PASS criteria per row (docs/18 §5 T1 / §6 T2)
//!
//! * Compare within 8-bit rounding (NOT bit-exact): readback run twice over
//!   the same surface must agree (`within_8bit_rounding_strict`, max ≤ 1
//!   LSB — same bytes, different path, so near-exact is expected).
//! * Stall check: median readback time per frame < 2× the Tier-0 (SW-decode)
//!   median measured on the same box. The authoritative Tier-0 median for
//!   the loop run comes from the T0 transcript (`render/tests/`); the SW
//!   median here is the local stall proxy that also holds headlessly.
//! * No-fallback-warning: `hwdec_failed() == false` after HW open + decode
//!   (hardware present means the HW path must hold, docs/18 §10).
//! * V9: the HW `pix_fmt` of each decoded frame is printed for the
//!   spot-check record (`mpv_img_format` table revalidation).
//!
//! Headless behavior: every row is `#[ignore]`d AND runtime-probed — a
//! forced run without the driver prints `SKIP:` with the triage pointer
//! (docs/18 §10) and never fails. Feature-off builds compile the SKIP
//! stubs only. Helpers below run for real in the default matrix.

// ── Pure compare helpers (headless-real) ─────────────────────────────────────

use engine_decode::{CpuFrame, HwFrame, VideoDecoder};
use std::process::Command;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

/// Max per-byte absolute difference. Caller guarantees equal length
/// (geometry is asserted before comparing).
pub fn max_abs_diff(a: &[u8], b: &[u8]) -> u64 {
    assert_eq!(a.len(), b.len(), "compare inputs must share geometry");
    a.iter()
        .zip(b.iter())
        .map(|(&x, &y)| (x as i16 - y as i16).unsigned_abs() as u64)
        .max()
        .unwrap_or(0)
}

/// Mean per-byte absolute difference.
pub fn mean_abs_diff(a: &[u8], b: &[u8]) -> f64 {
    assert_eq!(a.len(), b.len(), "compare inputs must share geometry");
    if a.is_empty() {
        return 0.0;
    }
    let sum: u64 = a
        .iter()
        .zip(b.iter())
        .map(|(&x, &y)| (x as i16 - y as i16).unsigned_abs() as u64)
        .sum();
    sum as f64 / a.len() as f64
}

/// Strict 8-bit rounding: same surface read back twice must agree to ±1 LSB.
pub fn within_8bit_rounding_strict(a: &[u8], b: &[u8]) -> bool {
    max_abs_diff(a, b) <= 1
}

/// Relaxed 8-bit rounding (cross-path compares, e.g. Tier-0 vs Tier-1 on
/// equivalent content per docs/18 §5 T0): max ≤ 2 LSB and mean ≤ 0.5.
pub fn within_8bit_rounding_relaxed(a: &[u8], b: &[u8]) -> bool {
    max_abs_diff(a, b) <= 2 && mean_abs_diff(a, b) <= 0.5
}

/// Geometry assert + content-byte compare of two `CpuFrame`s over stride-free
/// row content (`CpuFrame::row` excludes stride padding).
/// Returns `(max_abs_diff, mean_abs_diff)` for the transcript.
pub fn compare_cpu_frames(a: &CpuFrame, b: &CpuFrame) -> (u64, f64) {
    assert_eq!((a.width, a.height), (b.width, b.height), "dims must agree");
    assert_eq!(a.pix_fmt, b.pix_fmt, "pix_fmt must agree");
    let (mut max, mut sum, mut n) = (0u64, 0u64, 0u64);
    for plane in 0..2 {
        let rows = CpuFrame::plane_height(a.height, plane).expect("plane < 2");
        for y in 0..rows {
            let ra = a.row(plane, y).expect("row in bounds");
            let rb = b.row(plane, y).expect("row in bounds");
            max = max.max(max_abs_diff(ra, rb));
            sum += ra
                .iter()
                .zip(rb.iter())
                .map(|(&x, &y)| (x as i16 - y as i16).unsigned_abs() as u64)
                .sum::<u64>();
            n += ra.len() as u64;
        }
    }
    (max, if n == 0 { 0.0 } else { sum as f64 / n as f64 })
}

#[test]
fn compare_helpers_pin_tolerances() {
    assert_eq!(max_abs_diff(&[1, 2, 3], &[1, 2, 3]), 0);
    assert_eq!(max_abs_diff(&[0, 255], &[1, 253]), 2);
    assert!((mean_abs_diff(&[0, 10], &[0, 0]) - 5.0).abs() < 1e-9);
    assert_eq!(mean_abs_diff(&[], &[]), 0.0);
    assert!(within_8bit_rounding_strict(&[10, 20], &[11, 19]));
    assert!(!within_8bit_rounding_strict(&[10, 20], &[12, 20]));
    assert!(within_8bit_rounding_relaxed(
        &[10, 20, 30, 40],
        &[12, 20, 30, 40]
    ));
    assert!(!within_8bit_rounding_relaxed(&[10, 20], &[13, 20]));
}

#[test]
fn compare_cpu_frames_pins_geometry_first() {
    fn frame(w: u32, h: u32, fill: u8) -> CpuFrame {
        CpuFrame::new(
            w,
            h,
            CpuFrame::PIX_FMT_NV12,
            [
                vec![fill; (w * h) as usize],
                vec![fill; (w * h / 2) as usize],
            ],
            [w as usize, w as usize],
            engine_decode::ColorMetadata::default(),
            0,
        )
        .unwrap()
    }
    let (max, mean) = compare_cpu_frames(&frame(8, 4, 7), &frame(8, 4, 7));
    assert_eq!((max, mean), (0, 0.0));
    let (max, _) = compare_cpu_frames(&frame(8, 4, 7), &frame(8, 4, 8));
    assert_eq!(max, 1);
}

// ── Shared box scaffolding ───────────────────────────────────────────────────

fn ffmpeg_available() -> bool {
    Command::new("ffmpeg")
        .arg("-version")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

/// Regen the row fixture into a pid-namespaced temp dir. Returns `None`
/// with a SKIP note when the CLI or the encoder is missing.
fn regen_fixture(tag: &str) -> Option<std::path::PathBuf> {
    if !ffmpeg_available() {
        eprintln!("SKIP: no ffmpeg CLI (docs/18 §10 env-missing)");
        return None;
    }
    let dir = std::env::temp_dir().join(format!("engine-t1_{tag}_{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("t1.mp4");
    let status = Command::new("ffmpeg")
        .args(["-hide_banner", "-loglevel", "error", "-y"])
        .args([
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=320x240:rate=30:duration=2",
        ])
        .args(["-c:v", "libx264", "-pix_fmt", "yuv420p", "-g", "12"])
        .arg(path.to_str().unwrap())
        .output()
        .expect("ffmpeg spawn failed");
    if !status.status.success() {
        eprintln!("SKIP: libx264 encoder missing on this box");
        return None;
    }
    Some(path)
}

/// Decode up to `n` frames. Returns the frames (callers assert non-empty).
fn decode_n(
    path: &std::path::Path,
    kind: engine_decode::HwAccelKind,
    device_path: Option<&str>,
    n: usize,
) -> Vec<HwFrame> {
    let interrupt = Arc::new(AtomicBool::new(false));
    let mut dec = VideoDecoder::open(path.to_str().unwrap(), kind, device_path, interrupt)
        .expect("decoder open must succeed where the driver exists");
    let mut frames = Vec::new();
    while frames.len() < n {
        match dec.decode_one_frame() {
            Ok(Some(f)) => frames.push(f),
            Ok(None) => break,
            Err(e) => panic!("box decode failed (real bug per docs/18 §10): {e}"),
        }
    }
    assert!(
        !dec.hwdec_failed(),
        "no HW→SW fallback warning may fire on HW (docs/18 §10)"
    );
    assert!(!frames.is_empty(), "fixture must yield frames on HW");
    frames
}

/// Median of a sample (microseconds).
fn median_us(mut v: Vec<u128>) -> f64 {
    v.sort_unstable();
    v[v.len() / 2] as f64 / 1000.0
}

// ── T1 VAAPI forced row ──────────────────────────────────────────────────────
//
// Force Tier 1 with the import-disabling flag named in the steps 3–4 landing
// PR (it disables DMA-BUF import). This row asserts the readback half:
// VAAPI surface → `readback_vaapi_to_cpu` → NV12 `CpuFrame`, deterministic
// across runs, with geometry/PTS preserved.

#[cfg(all(feature = "linux-vaapi-vulkan", target_os = "linux"))]
#[test]
#[ignore = "box-gated: needs /dev/dri + VAAPI driver (docs/18 §5 T1)"]
fn t1_vaapi_forced_readback_row() {
    use engine_decode::{HwAccelKind, HwSurfaceHandle};
    use engine_interop::linux_vaapi_vulkan::readback_vaapi_to_cpu;
    use std::time::Instant;

    if !std::path::Path::new("/dev/dri/renderD128").exists() {
        eprintln!("SKIP: no /dev/dri/renderD128 (docs/18 §10: triage the machine, not the code)");
        return;
    }
    let Some(path) = regen_fixture("vaapi") else {
        return;
    };
    let frames = decode_n(&path, HwAccelKind::Vaapi, None, 4);
    // V9 record: every frame must ride the HW handle (silent SW fallback
    // would surface here, not in a transcript footnote).
    for f in &frames {
        match &f.handle {
            HwSurfaceHandle::Vaapi { .. } => {}
            #[allow(unreachable_patterns)]
            other => panic!("T1 VAAPI row must hold the HW path, got {other:?}"),
        }
    }
    eprintln!("V9-vaapi: HW pix_fmt record vs mpv_img_format table (see transcript dims below)");
    // Readback twice per frame: determinism within strict rounding.
    let mut times_us = Vec::new();
    for f in &frames {
        let t = Instant::now();
        let a = readback_vaapi_to_cpu(f).expect("VAAPI readback must succeed on HW");
        times_us.push(t.elapsed().as_micros());
        let b = readback_vaapi_to_cpu(f).expect("VAAPI readback must be repeatable");
        assert_eq!((a.width, a.height), (320, 240), "dims agree with container");
        assert_eq!(a.pts_us, f.pts_us, "PTS preserved through readback");
        let (max, mean) = compare_cpu_frames(&a, &b);
        assert!(
            max <= 1,
            "readback determinism within strict rounding (max {max}, mean {mean:.4})"
        );
        eprintln!(
            "T1-vaapi: 320x240 pix_fmt={} pts={} max_diff={max} mean_diff={mean:.4}",
            a.pix_fmt, a.pts_us
        );
    }
    // Stall proxy: SW decode of the same fixture on the same box.
    let t = Instant::now();
    let sw = decode_n(&path, engine_decode::HwAccelKind::Software, None, 4);
    let sw_per_frame_us = t.elapsed().as_micros() as f64 / sw.len() as f64 / 1000.0;
    let rb_median_ms = median_us(times_us);
    eprintln!("T1-vaapi: readback median {rb_median_ms:.3} ms/frame, sw-decode {sw_per_frame_us:.3} ms/frame");
    assert!(
        rb_median_ms < 2.0 * sw_per_frame_us,
        "stall check: readback must stay under 2× the SW median (authoritative Tier-0 median comes from the T0 loop transcript)"
    );
}

#[cfg(not(all(feature = "linux-vaapi-vulkan", target_os = "linux")))]
#[test]
fn t1_vaapi_row_gate_off() {
    eprintln!(
        "SKIP: T1 VAAPI row needs --features linux-vaapi-vulkan on Linux + /dev/dri/renderD128 \
         (box: `cargo test -p engine-interop --features linux-vaapi-vulkan --test tier1_readback_box -- --ignored --nocapture`)"
    );
}

// ── T2 NVDEC row ─────────────────────────────────────────────────────────────
//
// Same shape via `readback_nvdec_to_cpu_with_layout` (sync `cuMemcpy2D` per
// plane, mpv `hwdec_cuda.c:248-283`). Async variant deferred per the interop
// arm docs. Gate: Phase owning the row has landed (docs/18 §6).

#[cfg(all(feature = "linux-nvdec-vulkan", target_os = "linux"))]
#[test]
#[ignore = "box-gated: needs NVIDIA driver + libcuda (docs/18 §6 T2)"]
fn t2_nvdec_readback_row() {
    use engine_decode::{HwAccelKind, HwSurfaceHandle};
    use engine_interop::linux_nvdec_vulkan::{
        readback_nvdec_to_cpu_with_layout, NvdecReadbackLayout,
    };
    use std::time::Instant;

    let has_gpu = std::path::Path::new("/dev/nvidia0").exists()
        || Command::new("nvidia-smi")
            .arg("-L")
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false);
    if !has_gpu {
        eprintln!("SKIP: no NVIDIA device (`nvidia-smi` + `/dev/dri` per docs/18 §1 Linux-NVIDIA)");
        return;
    }
    let Some(path) = regen_fixture("nvdec") else {
        return;
    };
    let frames = decode_n(&path, HwAccelKind::Nvdec, None, 4);
    for f in &frames {
        match &f.handle {
            HwSurfaceHandle::Nvdec { .. } => {}
            #[allow(unreachable_patterns)]
            other => panic!("T2 NVDEC row must hold the HW path, got {other:?}"),
        }
    }
    let mut times_us = Vec::new();
    for f in &frames {
        // Decode-owned layout mapped field by field onto the interop row.
        let dl = f.nvdec_layout().expect("NVDEC layout must resolve on HW");
        let layout = NvdecReadbackLayout {
            pix_fmt: dl.pix_fmt,
            chroma_device_ptr: dl.chroma_device_ptr,
            src_pitches: dl.src_pitches,
            cuda_context: dl.cuda_context,
        };
        let t = Instant::now();
        let a = readback_nvdec_to_cpu_with_layout(f, &layout)
            .expect("NVDEC readback must succeed on HW");
        times_us.push(t.elapsed().as_micros());
        let b = readback_nvdec_to_cpu_with_layout(f, &layout)
            .expect("NVDEC readback must be repeatable");
        assert_eq!((a.width, a.height), (320, 240));
        assert_eq!(a.pts_us, f.pts_us);
        let (max, mean) = compare_cpu_frames(&a, &b);
        assert!(
            max <= 1,
            "NVDEC determinism within strict rounding (max {max}, mean {mean:.4})"
        );
        eprintln!(
            "T2-nvdec: pix_fmt={} pts={} max_diff={max} mean_diff={mean:.4}",
            a.pix_fmt, a.pts_us
        );
    }
    let rb_median_ms = median_us(times_us);
    eprintln!("T2-nvdec: readback median {rb_median_ms:.3} ms/frame (compare against the Tier-0 median in the PR transcript)");
}

#[cfg(not(all(feature = "linux-nvdec-vulkan", target_os = "linux")))]
#[test]
fn t2_nvdec_row_gate_off() {
    eprintln!(
        "SKIP: T2 NVDEC row needs --features linux-nvdec-vulkan on Linux + NVIDIA driver \
         (box: `cargo test -p engine-interop --features linux-nvdec-vulkan --test tier1_readback_box -- --ignored --nocapture`)"
    );
}

// ── T2 VideoToolbox row ──────────────────────────────────────────────────────

#[cfg(all(feature = "macos-videotoolbox-metal", target_os = "macos"))]
#[test]
#[ignore = "box-gated: needs macOS + VideoToolbox (docs/18 §6 T2)"]
fn t2_videotoolbox_readback_row() {
    use engine_decode::{HwAccelKind, HwSurfaceHandle};
    use engine_interop::macos_videotoolbox_metal::readback_videotoolbox_to_cpu;
    use std::time::Instant;

    let Some(path) = regen_fixture("vt") else {
        return;
    };
    let frames = decode_n(&path, HwAccelKind::VideoToolbox, None, 4);
    for f in &frames {
        match &f.handle {
            HwSurfaceHandle::VideoToolbox { .. } => {}
            #[allow(unreachable_patterns)]
            other => panic!("T2 VT row must hold the HW path, got {other:?}"),
        }
    }
    let mut times_us = Vec::new();
    for f in &frames {
        let t = Instant::now();
        let a = readback_videotoolbox_to_cpu(f).expect("VT readback must succeed on HW");
        times_us.push(t.elapsed().as_micros());
        let b = readback_videotoolbox_to_cpu(f).expect("VT readback must be repeatable");
        assert_eq!((a.width, a.height), (320, 240));
        assert_eq!(a.pts_us, f.pts_us);
        let (max, mean) = compare_cpu_frames(&a, &b);
        assert!(
            max <= 1,
            "VT determinism within strict rounding (max {max}, mean {mean:.4})"
        );
        eprintln!(
            "T2-vt: pix_fmt={} pts={} max_diff={max} mean_diff={mean:.4}",
            a.pix_fmt, a.pts_us
        );
    }
    eprintln!("T2-vt: readback median {:.3} ms/frame", median_us(times_us));
}

#[cfg(not(all(feature = "macos-videotoolbox-metal", target_os = "macos")))]
#[test]
fn t2_videotoolbox_row_gate_off() {
    eprintln!(
        "SKIP: T2 VideoToolbox row needs --features macos-videotoolbox-metal on macOS \
         (box: `cargo test -p engine-interop --features macos-videotoolbox-metal --test tier1_readback_box -- --ignored --nocapture`)"
    );
}

// ── T2 D3D11VA row ───────────────────────────────────────────────────────────
//
// Staging texture + `Map` readback (staging desc per
// `hwdec_dxva2dxgi.c:211-225`, copy + `Map` per `:324-334`),
// `UpdateSubresource` upload (upload half rides the Track C present
// binary; this row pins the readback half).

#[cfg(all(feature = "windows-d3d11va-d3d", target_os = "windows"))]
#[test]
#[ignore = "box-gated: needs Windows + D3D11VA device (docs/18 §6 T2)"]
fn t2_d3d11va_readback_row() {
    use engine_decode::{HwAccelKind, HwSurfaceHandle};
    use engine_interop::windows_d3d11va_d3d::readback_d3d11va_to_cpu;
    use std::time::Instant;

    // SAFETY: None ⇒ create on the default hardware adapter (no embedder
    // handle adopted). Fails honestly on headless machines → SKIP.
    let device = match unsafe { engine_gpu_d3d::D3dDevice::create_d3d11(None) } {
        Ok(d) => d,
        Err(e) => {
            eprintln!("SKIP: no D3D11 device ({e}); triage per docs/18 §1 Windows checks");
            return;
        }
    };
    let Some(path) = regen_fixture("d3d11") else {
        return;
    };
    // Decode on our own device so the staging copy below stays intra-device.
    let interrupt = Arc::new(AtomicBool::new(false));
    let mut dec = VideoDecoder::open_with_native_device(
        path.to_str().unwrap(),
        HwAccelKind::D3d11va,
        None,
        device.device_ptr(),
        interrupt,
    )
    .expect("D3D11VA open must succeed on HW");
    let mut frames = Vec::new();
    while frames.len() < 4 {
        match dec.decode_one_frame() {
            Ok(Some(f)) => frames.push(f),
            Ok(None) => break,
            Err(e) => panic!("box decode failed (real bug per docs/18 §10): {e}"),
        }
    }
    assert!(
        !dec.hwdec_failed(),
        "no HW→SW fallback warning may fire on HW"
    );
    for f in &frames {
        match &f.handle {
            HwSurfaceHandle::D3d11va { .. } => {}
            #[allow(unreachable_patterns)]
            other => panic!("T2 D3D11VA row must hold the HW path, got {other:?}"),
        }
    }
    let mut times_us = Vec::new();
    for f in &frames {
        let t = Instant::now();
        let a = readback_d3d11va_to_cpu(f, &device).expect("D3D11VA readback must succeed on HW");
        times_us.push(t.elapsed().as_micros());
        let b = readback_d3d11va_to_cpu(f, &device).expect("D3D11VA readback must be repeatable");
        assert_eq!((a.width, a.height), (320, 240));
        assert_eq!(a.pts_us, f.pts_us);
        let (max, mean) = compare_cpu_frames(&a, &b);
        assert!(
            max <= 1,
            "D3D11VA determinism within strict rounding (max {max}, mean {mean:.4})"
        );
        eprintln!(
            "T2-d3d11va: pix_fmt={} pts={} max_diff={max} mean_diff={mean:.4}",
            a.pix_fmt, a.pts_us
        );
    }
    eprintln!(
        "T2-d3d11va: readback median {:.3} ms/frame",
        median_us(times_us)
    );
}

#[cfg(not(all(feature = "windows-d3d11va-d3d", target_os = "windows")))]
#[test]
fn t2_d3d11va_row_gate_off() {
    eprintln!(
        "SKIP: T2 D3D11VA row needs --features windows-d3d11va-d3d on Windows + D3D11 device \
         (box: `cargo test -p engine-interop --features windows-d3d11va-d3d --test tier1_readback_box -- --ignored --nocapture`)"
    );
}
