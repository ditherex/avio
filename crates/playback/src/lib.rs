//! Public playback API and the standard in-process plugin selection.
#![forbid(unsafe_code)]
#![deny(missing_docs)]

pub use playback_core::*;

/// Constructs a player with the standard readers and optional device outputs.
pub struct PlayerBuilder {
    registry: Registry,
}

impl PlayerBuilder {
    /// Registers the portable raw reader and available platform readers and outputs.
    pub fn new() -> Self {
        let registry = Registry::new();
        raw_media::register(&registry);
        #[cfg(windows)]
        {
            system_reader::register(&registry);
            registry.register_renderer(std::sync::Arc::new(windows_output::VideoFactory::new(
                640, 360, "Playback",
            )));
            registry.register_audio_sink(std::sync::Arc::new(windows_output::AudioFactory));
        }
        Self { registry }
    }

    /// Builds a reader registry for hosts that consume decoded frames themselves.
    pub fn headless() -> Self {
        let registry = Registry::new();
        raw_media::register(&registry);
        #[cfg(windows)]
        system_reader::register(&registry);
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
