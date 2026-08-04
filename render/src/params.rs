//! Render parameters passed from the orchestrator to the pipeline each frame.

use engine_decode::hw_frame::ColorMetadata;

/// Per-frame render parameters.
#[derive(Debug, Clone)]
pub struct RenderParams {
    /// Output width/height (may differ from source if scaling is requested).
    pub output_width: u32,
    pub output_height: u32,
    /// Colour metadata from the decoded frame.
    pub color: ColorMetadata,
    /// Enable HDR tone-mapping (requires libplacebo with HDR support).
    pub hdr_tonemapping: bool,
    /// Enable debanding filter.
    pub deband: bool,
    /// Scaling algorithm (libplacebo `pl_filter_*` name, or empty for default).
    pub scale_filter: String,
}

impl Default for RenderParams {
    fn default() -> Self {
        Self {
            output_width: 0,
            output_height: 0,
            color: ColorMetadata::default(),
            hdr_tonemapping: true,
            deband: true,
            scale_filter: String::new(),
        }
    }
}
