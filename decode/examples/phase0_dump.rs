//! Phase 0 frame-metadata dump.
//!
//! Opens a video file, decodes every video frame using VAAPI (or software as
//! a fallback when VAAPI is unavailable), and prints per-frame metadata to
//! stdout. No GPU texture import or rendering — that starts in Phase 1.
//!
//! Usage:
//!     cargo run --example phase0_dump --features ffmpeg -- <path/to/video.mp4>
//!
//! Optional second argument: DRM render node path (default: /dev/dri/renderD128)
//!     cargo run --example phase0_dump --features ffmpeg -- video.mp4 /dev/dri/renderD129
//!
//! The binary lives in engine/. Run from there:
//!     cd engine && cargo run --example phase0_dump --features ffmpeg -- /path/to/video.mp4

use std::sync::atomic::AtomicBool;
use std::sync::Arc;

use engine_decode::{HwAccelKind, HwSurfaceHandle, VideoDecoder};

fn main() {
    // Initialise a simple tracing subscriber so decoder internals are visible.
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::from_default_env()
                .add_directive("engine_decode=debug".parse().unwrap()),
        )
        .with_target(false)
        .init();

    let mut args = std::env::args().skip(1);
    let path = match args.next() {
        Some(p) => p,
        None => {
            eprintln!("Usage: phase0_dump <video_file> [/dev/dri/renderDXXX]");
            eprintln!("  Decodes the given file with VAAPI and prints frame metadata.");
            eprintln!("  Build with: cargo run --example phase0_dump --features ffmpeg -- <file>");
            std::process::exit(1);
        }
    };
    let device_path = args.next();
    let device_path = device_path.as_deref();

    println!("━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━");
    println!("  engine Phase 0 — frame metadata dump");
    println!("━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━");
    println!("  file:   {path}");
    println!(
        "  device: {}",
        device_path.unwrap_or("/dev/dri/renderD128 (default)")
    );
    println!();

    // Try VAAPI first; fall back to software if the device/driver is absent.
    let (mut dec, hw_kind) = try_open_vaapi(&path, device_path).unwrap_or_else(|| {
        println!("⚠  VAAPI unavailable — falling back to software decode");
        let dec = VideoDecoder::open(
            &path,
            HwAccelKind::Software,
            None,
            Arc::new(AtomicBool::new(false)),
        )
        .unwrap_or_else(|e| {
            eprintln!("error: could not open decoder: {e}");
            std::process::exit(1);
        });
        (dec, HwAccelKind::Software)
    });

    println!("  hw:     {hw_kind}");
    println!();

    // Print stream list.
    println!("Streams:");
    for s in dec.streams() {
        if s.is_video {
            let fps = if s.fps_den > 0 {
                s.fps_num as f64 / s.fps_den as f64
            } else {
                0.0
            };
            println!(
                "  [{:2}] video  {}×{}  codec_id={}  fps={:.3}  dur={}",
                s.index,
                s.width,
                s.height,
                s.codec_id,
                fps,
                s.duration_us
                    .map(|d| format!("{:.3}s", d as f64 / 1_000_000.0))
                    .unwrap_or_else(|| "unknown".into()),
            );
        } else {
            println!("  [{:2}] other  codec_id={}", s.index, s.codec_id);
        }
    }
    println!();

    // Decode loop.
    println!(
        "{:<8} {:>12} {:>8} {:>8}  surface_handle",
        "frame", "pts (s)", "width", "height"
    );
    println!("{}", "─".repeat(60));

    let mut count = 0u64;
    loop {
        match dec.decode_one_frame() {
            Err(e) => {
                eprintln!("decode error at frame {count}: {e}");
                std::process::exit(1);
            }
            Ok(None) => break, // EOF
            Ok(Some(frame)) => {
                let surface_str = match &frame.handle {
                    #[cfg(target_os = "linux")]
                    HwSurfaceHandle::Vaapi {
                        surface_id,
                        drm_device_fd,
                    } => {
                        format!("vaapi surface_id={surface_id}  drm_fd={drm_device_fd}")
                    }
                    HwSurfaceHandle::Software { pix_fmt, .. } => {
                        format!("software pix_fmt={pix_fmt}")
                    }
                    _ => "other".into(),
                };

                println!(
                    "{:<8} {:>12.6} {:>8} {:>8}  {surface_str}",
                    frame.frame_number,
                    frame.pts_seconds(),
                    frame.width,
                    frame.height,
                );

                // Print HDR metadata on the first HDR frame we encounter.
                if let Some(hdr10) = &frame.color_metadata.hdr10 {
                    if count == 0 || frame.frame_number == 0 {
                        println!(
                            "          HDR10: max_lum={} min_lum={} MaxCLL={} MaxFALL={}",
                            hdr10.max_luminance,
                            hdr10.min_luminance,
                            hdr10.max_content_light_level,
                            hdr10.max_frame_average_light_level,
                        );
                    }
                }

                count += 1;
            }
        }
    }

    println!("{}", "─".repeat(60));
    println!("total frames decoded: {count}");
}

/// Try to open the file with VAAPI. Returns None if VAAPI is unavailable.
fn try_open_vaapi(path: &str, device_path: Option<&str>) -> Option<(VideoDecoder, HwAccelKind)> {
    match VideoDecoder::open(
        path,
        HwAccelKind::Vaapi,
        device_path,
        Arc::new(AtomicBool::new(false)),
    ) {
        Ok(dec) => Some((dec, HwAccelKind::Vaapi)),
        Err(e) => {
            println!("vaapi open failed ({e}); trying software...");
            None
        }
    }
}
