//! Playback state machine.

/// The set of states the engine can be in at any point in time.
///
/// Transitions are enforced by the orchestrator; attempting an invalid
/// transition returns [`EngineError::InvalidState`](crate::EngineError::InvalidState).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PlaybackState {
    /// No file loaded; the engine is idle.
    Idle,
    /// A file is being opened and demuxed for the first time.
    Loading,
    /// File loaded, positioned at the start (or after a seek), paused.
    Paused,
    /// Actively decoding and presenting frames.
    Playing,
    /// A seek has been issued and the engine is buffering to the target position.
    Seeking,
    /// End of file reached; waiting for consumer action.
    Ended,
    /// The engine encountered a fatal error. Must be destroyed and recreated.
    Error,
}

impl PlaybackState {
    /// Returns `true` if the state allows a `play` command.
    ///
    /// `Seeking` is allowed because a seek is asynchronous: mpv accepts a
    /// `play`/`pause` command while a seek is in flight, and the seek's
    /// completion lands in whatever pause state the user left the engine in.
    pub fn can_play(self) -> bool {
        matches!(self, Self::Paused | Self::Ended | Self::Seeking)
    }

    /// Returns `true` if the state allows a `pause` command.
    ///
    /// `Seeking` is allowed for the same reason as [`Self::can_play`]: the
    /// seek completes into the state the user requested mid-seek.
    pub fn can_pause(self) -> bool {
        matches!(self, Self::Playing | Self::Seeking)
    }

    /// Returns `true` if the state allows a `seek` command.
    ///
    /// `Seeking` is allowed because a second seek supersedes the first (mpv
    /// coalesces consecutive seeks; the render thread drains and keeps only the
    /// latest target — `handle_seek_command`).
    pub fn can_seek(self) -> bool {
        matches!(
            self,
            Self::Playing | Self::Paused | Self::Ended | Self::Seeking
        )
    }

    /// Returns `true` if the state allows a `load_file` command.
    pub fn can_load(self) -> bool {
        matches!(
            self,
            Self::Idle | Self::Paused | Self::Playing | Self::Ended | Self::Error | Self::Seeking
        )
    }

    /// Stable C ABI code for this state (`ENGINE_STATE_*` in `engine.h`).
    pub fn to_c_code(self) -> i32 {
        match self {
            Self::Idle => 0,
            Self::Loading => 1,
            Self::Paused => 2,
            Self::Playing => 3,
            Self::Seeking => 4,
            Self::Ended => 5,
            Self::Error => 6,
        }
    }

    /// Reconstruct a state from its stable C ABI code; `None` if out of range.
    pub fn from_c_code(code: i32) -> Option<Self> {
        match code {
            0 => Some(Self::Idle),
            1 => Some(Self::Loading),
            2 => Some(Self::Paused),
            3 => Some(Self::Playing),
            4 => Some(Self::Seeking),
            5 => Some(Self::Ended),
            6 => Some(Self::Error),
            _ => None,
        }
    }
}

impl std::fmt::Display for PlaybackState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let s = match self {
            Self::Idle => "idle",
            Self::Loading => "loading",
            Self::Paused => "paused",
            Self::Playing => "playing",
            Self::Seeking => "seeking",
            Self::Ended => "ended",
            Self::Error => "error",
        };
        f.write_str(s)
    }
}

#[cfg(test)]
mod tests {
    use super::PlaybackState;

    /// Commands accepted mid-seek. mpv treats seeks as asynchronous: a
    /// play/pause/seek/load issued while one is in flight is honoured and the
    /// seek's completion lands in the resulting state (`player/command.c`
    /// command dispatcher; seek coalescing via `queue_seek` /
    /// `execute_queued_seek` / `mp_seek`, `player/playloop.c:307+`).
    #[test]
    fn commands_allowed_during_seek() {
        assert!(PlaybackState::Seeking.can_play());
        assert!(PlaybackState::Seeking.can_pause());
        assert!(PlaybackState::Seeking.can_seek());
        assert!(PlaybackState::Seeking.can_load());
    }

    #[test]
    fn c_abi_code_round_trips() {
        for code in 0..=6 {
            let st = PlaybackState::from_c_code(code).expect("valid code");
            assert_eq!(st.to_c_code(), code);
        }
        assert!(PlaybackState::from_c_code(7).is_none());
        assert!(PlaybackState::from_c_code(-1).is_none());
        assert_eq!(PlaybackState::Idle.to_c_code(), 0);
        assert_eq!(PlaybackState::Playing.to_c_code(), 3);
        assert_eq!(PlaybackState::Error.to_c_code(), 6);
    }

    #[test]
    fn idle_rejects_playback_commands() {
        assert!(!PlaybackState::Idle.can_play());
        assert!(!PlaybackState::Idle.can_pause());
        assert!(!PlaybackState::Idle.can_seek());
        assert!(PlaybackState::Idle.can_load());
    }

    #[test]
    fn ended_allows_replay_and_seek() {
        assert!(PlaybackState::Ended.can_play());
        assert!(!PlaybackState::Ended.can_pause());
        assert!(PlaybackState::Ended.can_seek());
    }

    #[test]
    fn same_state_excluded_from_guards_idempotence_lives_in_ffi() {
        // `can_pause`/`can_play` answer "can transition", so `cycle pause`
        // keeps toggling (Paused → play, Playing → pause). The pause/play
        // no-op success is handled by the `do_*` bodies in `engine-ffi`,
        // not by widening these predicates.
        assert!(!PlaybackState::Paused.can_pause());
        assert!(!PlaybackState::Playing.can_play());
    }
}
