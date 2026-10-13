//! Tier-1 lavapipe loop shape — T0 (`docs/18-live-environment-tests.md` §5).
//!
//! Box runbook: Linux-lavapipe box (or Linux-GPU), lavapipe ICD present.
//! Gate: the `docs/14-tier1-fallback-design.md` steps 3–4 landing PR names
//! the exact loop binary; this test is the `cargo test` spelling of the same
//! run, so the box session stays one command:
//! ```sh
//! VK_ICD_FILENAMES=/usr/share/vulkan/icd.d/lvp_icd.x86_64.json \
//!   cargo test -p engine-render --features libplacebo --test tier1_lavapipe_box -- --ignored --nocapture
//! ```
//! Expected: synthetic `CpuFrame` (NV12, explicit strides, no file) goes
//! through `render_software_upload` to hold-for-blit with a non-zero output
//! handle and correct dims. Tolerance: Tier-1 output pixel-matches the
//! Tier-0 wrap path on equivalent content. Metadata check: the same
//! `ColorMetadata` (with HDR10) through both entry points yields identical
//! `render_image` args (the args are logged by the shim; compare transcripts).
//! Layers check: one run with `VK_LAYER_KHRONOS_validation` forced on must
//! report zero errors (see §8 L1).
//!
//! Fixture: synthetic bytes only — no media files, no PNGs, nothing
//! committed (proof protocol `docs/18` §9: transcripts stay in the PR, not
//! the tree).
//!
//! Headless behavior: `#[ignore]`d, so the default matrix never runs it;
//! if forced on without lavapipe/libplacebo it SKIP-prints with the reason
//! instead of failing.

use engine_decode::{ColorMetadata, CpuFrame};
use engine_render::{RenderPipeline, RenderParams};

/// 32x16 NV12 synthetic frame with explicit strides (no file, no decoder).
fn synthetic_nv12() -> CpuFrame {
    let (w, h) = (32u32, 16u32);
    let y = vec![0x10u8; (w * h) as usize];
    let mut uv = Vec::with_capacity((w * h / 2) as usize);
    for i in 0..(w * h / 2) {
        uv.push(0x80);
        uv.push(0x80 + (i % 16) as u8);
    }
    CpuFrame::new(
        w,
        h,
        CpuFrame::PIX_FMT_NV12,
        [y, uv],
        [w as usize, w as usize],
        ColorMetadata::default(),
        0,
    )
    .expect("synthetic frame must validate")
}

#[test]
#[ignore = "box-gated: needs lavapipe ICD + libplacebo (docs/18 §5 T0)"]
fn t0_lavapipe_loop_uploads_synthetic_frame() {
    // Probe 1: lavapipe ICD visible (docs/18 §1 Linux-lavapipe checks).
    let icd = std::env::var("VK_ICD_FILENAMES").unwrap_or_default();
    if icd.is_empty() || !std::path::Path::new(&icd).exists() {
        eprintln!(
            "SKIP: T0 needs VK_ICD_FILENAMES pointing at the lavapipe JSON \
             (saw {icd:?}); run `vulkaninfo | grep -i lavapipe` on the box first"
        );
        return;
    }
    // Probe 2: a Vulkan device must come up under the ICD.
    // SAFETY: null ⇒ create its own device (no embedder handle adopted).
    let device = match engine_gpu_vulkan::VulkanDevice::create(None) {
        Ok(d) => d,
        Err(e) => {
            eprintln!("SKIP: no Vulkan device under {icd} ({e}); triage the machine per docs/18 §10, not the code");
            return;
        }
    };
    // Probe 3: the libplacebo pipeline (NotBuilt ⇒ feature/box gap, SKIP).
    let pipe = match RenderPipeline::create(&device) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("SKIP: RenderPipeline::create failed ({e}); needs --features libplacebo on a provisioned box");
            return;
        }
    };
    let frame = synthetic_nv12();
    let params = RenderParams {
        output_width: 32,
        output_height: 16,
        ..RenderParams::default()
    };
    let out = pipe
        .render_software_upload(&frame, &params)
        .expect("T0 loop must upload the synthetic frame");
    assert_ne!(out.vk_image, 0, "hold-for-blit must yield a handle");
    assert_eq!((out.width, out.height), (32, 16), "dims must survive");
    eprintln!("T0: uploaded 32x16 NV12 → handle {}", out.vk_image);
}
