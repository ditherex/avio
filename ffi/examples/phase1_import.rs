//! phase1_import — Phase 1 integration smoke-test
//!
//! Exercises the full decode → VAAPI surface → DMA-BUF → VkImage → libplacebo
//! render pipeline on Linux.
//!
//! # Usage
//!
//! ```bash
//! cd engine
//! cargo run \
//!   --manifest-path ffi/Cargo.toml \
//!   --example phase1_import \
//!   --features linux-vaapi-vulkan,libplacebo \
//!   -- /path/to/video.mkv
//! ```
//!
//! Requirements: a real DRM GPU (VAAPI), Vulkan driver with
//! `VK_EXT_external_memory_dma_buf`, and libplacebo 3.x installed.
//!
//! In the Replit sandbox (no GPU), the binary prints a clear diagnostic and
//! exits 1 rather than panicking.

fn main() {
    tracing_subscriber::fmt()
        .with_max_level(tracing::Level::DEBUG)
        .init();

    let args: Vec<String> = std::env::args().collect();
    let file_path = match args.get(1) {
        Some(p) => p.clone(),
        None => {
            eprintln!("Usage: phase1_import <video_file>");
            eprintln!("  e.g. phase1_import /path/to/video.mkv");
            std::process::exit(1);
        }
    };

    if let Err(e) = run(&file_path) {
        eprintln!("phase1_import failed: {e:#}");
        std::process::exit(1);
    }
}

fn run(file_path: &str) -> anyhow::Result<()> {
    use anyhow::Context as _;

    tracing::info!("=== Phase 1 integration test ===");
    tracing::info!(file = file_path, "input file");

    // ── 1. Create Vulkan device ───────────────────────────────────────────
    tracing::info!("Creating Vulkan device ...");
    let device = engine_gpu_vulkan::VulkanDevice::create(None)
        .context("VulkanDevice::create")?;
    tracing::info!("Vulkan device created");

    // ── 2. Create libplacebo render pipeline ──────────────────────────────
    tracing::info!("Creating libplacebo render pipeline ...");
    let pipeline = engine_render::RenderPipeline::create(&device)
        .context("RenderPipeline::create")?;
    tracing::info!("libplacebo pipeline ready");

    // ── 3. Decode + import ────────────────────────────────────────────────
    decode_and_render(file_path, &device, &pipeline)?;

    tracing::info!("=== Phase 1 PASSED ===");
    Ok(())
}

fn decode_and_render(
    file_path: &str,
    device: &engine_gpu_vulkan::VulkanDevice,
    pipeline: &engine_render::RenderPipeline,
) -> anyhow::Result<()> {
    use anyhow::Context as _;
    use engine_decode::{HwAccelKind, VideoDecoder};

    tracing::info!(file = file_path, "Opening file for decode ...");

    let mut decoder = VideoDecoder::open(
        file_path,
        HwAccelKind::Vaapi,
        None,
        std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
    )
    .context("VideoDecoder::open")?;

    tracing::info!("stream opened");

    // Decode the first available frame.
    let frame = decoder
        .decode_one_frame()
        .context("decode_one_frame")?
        .ok_or_else(|| anyhow::anyhow!("no frame decoded (EOF?)"))?;

    tracing::info!(
        pts_s        = frame.pts_seconds(),
        width        = frame.width,
        height       = frame.height,
        frame_number = frame.frame_number,
        "decoded hw frame"
    );

    // ── VAAPI → Vulkan import (Linux only, linux-vaapi-vulkan feature) ────
    #[cfg(all(feature = "linux-vaapi-vulkan", target_os = "linux"))]
    {
        let vk_frame =
            engine_interop::linux_vaapi_vulkan::import_vaapi_to_vulkan(&frame, device)
                .context("import_vaapi_to_vulkan")?;

        tracing::info!(
            vk_image = vk_frame.vk_image_handle(),
            "VAAPI surface imported into Vulkan"
        );

        // ── libplacebo render ─────────────────────────────────────────────
        let render_params = engine_render::RenderParams {
            output_width:    frame.width,
            output_height:   frame.height,
            color:           frame.color_metadata.clone(),
            hdr_tonemapping: false, // disable for SDR test content
            deband:          true,
            scale_filter:    String::new(),
        };

        let output = pipeline
            .render(&vk_frame, &render_params)
            .context("RenderPipeline::render")?;

        tracing::info!(
            vk_image = output.vk_image,
            width    = output.width,
            height   = output.height,
            "frame rendered through libplacebo; VkImage ready for present"
        );
    }

    #[cfg(not(all(feature = "linux-vaapi-vulkan", target_os = "linux")))]
    {
        let _ = (device, pipeline);
        tracing::warn!(
            "VAAPI→Vulkan interop not active \
             (build with --features linux-vaapi-vulkan on Linux)"
        );
    }

    Ok(())
}
