//! Public playback API and the standard in-process plugin selection.
#![forbid(unsafe_code)]
#![deny(missing_docs)]

pub use playback_core::*;
#[cfg(windows)]
pub use windows_d3d12 as d3d12;

/// Constructs a player with the standard readers and optional device outputs.
pub struct PlayerBuilder {
    registry: Registry,
}

impl PlayerBuilder {
    /// Registers the portable raw reader and available platform readers and outputs.
    pub fn new() -> Self {
        let builder = Self::headless();
        #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
        let registry = &builder.registry;
        #[cfg(windows)]
        {
            registry.register_renderer(std::sync::Arc::new(windows_output::VideoFactory::new(
                640, 360, "Playback",
            )));
            registry.register_audio_sink(std::sync::Arc::new(windows_output::AudioFactory));
        }
        #[cfg(target_os = "macos")]
        {
            registry.register_renderer(std::sync::Arc::new(apple_video::VideoFactory::new(
                640, 360, "Playback",
            )));
            registry.register_audio_sink(std::sync::Arc::new(apple_audio::AudioFactory));
        }
        #[cfg(target_os = "linux")]
        {
            registry.register_renderer(std::sync::Arc::new(linux_video::VideoFactory::new(
                640, 360, "Playback",
            )));
            linux_audio::register(registry);
        }
        builder
    }

    /// Builds a reader registry for hosts that consume decoded frames themselves.
    pub fn headless() -> Self {
        let registry = Registry::new();
        raw_media::register(&registry);
        #[cfg(windows)]
        system_reader::register(&registry);
        #[cfg(target_os = "macos")]
        apple_reader::register(&registry);
        Self { registry }
    }

    /// Exposes component registration and removal before constructing the player.
    pub fn registry(&mut self) -> &mut Registry {
        &mut self.registry
    }

    /// Transfers the configured registry to the player.
    pub fn build(self) -> Player {
        Player::new(self.registry)
    }
}

impl Default for PlayerBuilder {
    fn default() -> Self {
        Self::new()
    }
}
