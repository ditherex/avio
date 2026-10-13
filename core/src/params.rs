//! Mutable playback parameters.
//!
//! These are the *settable* properties exposed via `engine_set_property`
//! (mpv `mpv_set_property`). Unlike position/duration/state, which are
//! derived from the clock and state machine, these values are stored
//! explicitly. They take observable effect immediately (clock rate for
//! speed; event bus for all) and are wired to audio hardware in Phase 5.
//!
//! mpv reference: `MPOpts` fields `softvol_volume`, `playback_speed`,
//! `softvol_mute` (`player/command.c` volume rows `mp_property_volume` /
//! `mp_property_volume_gain`, lines ~1777–1803).

/// Mutable playback parameters, shared across threads via `Arc<Mutex<PlaybackParams>>`.
///
/// Defaults match mpv's out-of-the-box behaviour.
#[derive(Debug, Clone)]
pub struct PlaybackParams {
    /// Soft-volume level, 0.0–200.0, default 100.0 (mpv `volume`).
    ///
    /// mpv's `volume` range is [0, 200] (`MPOpts::softvol_volume`), so the
    /// property validation in `engine_set_property` accepts [0, 200] — keep
    /// this doc and the validation in agreement.
    /// Does not touch hardware volume. Wired to the audio backend
    /// `AudioBackend::set_volume` in Phase 5.
    pub volume: f64,

    /// Playback speed multiplier, 0.01–100.0 (mpv `speed`, default 1.0).
    ///
    /// **Must** be applied to `MediaClock::set_rate` whenever it changes,
    /// so position reports advance at the correct rate for the render
    /// thread's pacing. Pitch correction is not implemented (Phase 5).
    ///
    /// mpv: `MPOpts::playback_speed`, `mp_property_playback_speed`,
    /// `command.c:456`.
    pub speed: f64,

    /// Soft-mute flag (mpv `mute`, default false).
    ///
    /// Wired to `AudioBackend::set_pause` / `set_volume(0)` in Phase 5.
    /// Currently observable only.
    pub mute: bool,
}

impl Default for PlaybackParams {
    fn default() -> Self {
        Self {
            volume: 100.0,
            speed: 1.0,
            mute: false,
        }
    }
}
