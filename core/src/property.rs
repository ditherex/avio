//! Property observation registry.
//!
//! Mirrors mpv's `mpv_observe_property` / `mpv_unobserve_property` and the
//! per-client change flush (`mp_client_send_property_changes`, `client.c:1755`):
//! consumers register an interest in a property, and a change-detection pass
//! emits an event only when the property's value actually changed. Registering
//! forces an initial event (mpv sets `change_ts = 1 // force initial event`,
//! `client.c:1560`).

use std::collections::HashMap;

use crate::clock::MediaClock;
use crate::params::PlaybackParams;
use crate::playlist::PlaylistQueue;
use crate::state::PlaybackState;

/// A property that can be observed. Discriminants are stable C codes
/// (`ENGINE_PROPERTY_*` in `engine.h`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PropertyKind {
    /// Current playback position in seconds (`engine_position`, mpv
    /// `time-pos`). Clamped to `[0, duration]`; 0.0 before the clock starts.
    Position = 1,
    /// Duration of the loaded file in seconds (`engine_duration`, mpv
    /// `duration`); -1.0 if unknown.
    Duration = 2,
    /// Playback state as an `ENGINE_STATE_*` code (`engine_state`, mpv
    /// `pause` / `core-idle`).
    State = 3,
    /// Soft-volume level 0.0–200.0, default 100.0 (mpv `volume`).
    Volume = 4,
    /// Playback speed multiplier (mpv `speed`).
    Speed = 5,
    /// Mute flag as 0.0/1.0 (mpv `mute`).
    Mute = 6,
    /// Basename of the loaded file (mpv `filename`, `command.c:4614`).
    /// String-typed: not double-readable (see [`PropertyValue`]).
    Filename = 7,
    /// Path as given to `engine_load_file` (mpv `path`, `command.c:4618`).
    Path = 8,
    /// `title` metadata tag, falling back to [`PropertyKind::Filename`]
    /// (mpv `media-title`, `command.c:4619`).
    MediaTitle = 9,
    /// Container format name(s) from `iformat->name` (mpv
    /// `demuxer-lavf-format`). Exposed as-is, e.g. the mov-demuxer list
    /// `"mov,mp4,m4a,3gp,3g2,mj2"` for MP4.
    Format = 10,
    /// First video stream codec name from `avcodec_get_name`
    /// (mpv `video-codec`).
    VideoCodec = 11,
    /// First non-video stream codec name (mpv `audio-codec`). The demuxer
    /// only distinguishes video from non-video, so with exotic containers
    /// this may name a subtitle/data stream; fixtures carry audio only.
    AudioCodec = 12,
    /// Current playlist index as f64, -1.0 when the queue is empty
    /// (mpv `playlist-pos`, `command.c:4722-4728`; empty → -1 confirmed at
    /// `command.c:3655-3660`).
    PlaylistPos = 13,
    /// Number of playlist entries as f64, 0.0 when empty
    /// (mpv `playlist-count`, alias of `playlist/count`, `command.c:4728`).
    PlaylistCount = 14,
}

impl PropertyKind {
    /// Resolve a property name (mpv property strings like `"time-pos"`).
    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "position" | "time-pos" => Some(Self::Position),
            "duration" => Some(Self::Duration),
            "state" => Some(Self::State),
            "volume" => Some(Self::Volume),
            "speed" | "playback-speed" => Some(Self::Speed),
            "mute" => Some(Self::Mute),
            "filename" => Some(Self::Filename),
            "path" => Some(Self::Path),
            "media-title" => Some(Self::MediaTitle),
            "format" => Some(Self::Format),
            "video-codec" => Some(Self::VideoCodec),
            "audio-codec" => Some(Self::AudioCodec),
            "playlist-pos" => Some(Self::PlaylistPos),
            "playlist-count" => Some(Self::PlaylistCount),
            _ => None,
        }
    }

    /// Stable C code for the property (`ENGINE_PROPERTY_*`).
    pub fn to_c_code(self) -> i32 {
        self as i32
    }

    /// Declared value type of the property (see [`PropertyFormat`]).
    pub fn format(self) -> PropertyFormat {
        match self {
            Self::Mute => PropertyFormat::Flag,
            Self::Filename
            | Self::Path
            | Self::MediaTitle
            | Self::Format
            | Self::VideoCodec
            | Self::AudioCodec => PropertyFormat::String,
            _ => PropertyFormat::Double,
        }
    }
}

/// Declared value type of a property (mpv `mpv_format` analog, scoped to
/// what ABI 0.6 needs; INT64/NODE arrive with 0.7/0.8).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PropertyFormat {
    /// `f64` channel (`engine_get_property`, observe events).
    Double,
    /// Boolean; `0.0`/`1.0` on the double channel, `"yes"`/`"no"` as string.
    Flag,
    /// Owned text; not double-readable.
    String,
}

/// Typed value of a property (mpv's per-format read path, `m_property.h`).
///
/// The double `engine_get_property` and observe events stay `f64`
/// (flag → `0.0`/`1.0`); the string getter unwraps every variant.
#[derive(Debug, Clone, PartialEq)]
pub enum PropertyValue {
    /// Double-typed property value.
    Double(f64),
    /// Flag-typed property value.
    Flag(bool),
    /// String-typed property value.
    String(String),
}

/// Metadata about the loaded file backing the string properties
/// (`docs/12-master-plan-0-6.md` §2.5).
///
/// Filled by `engine_load_file` from the decode layer (streams carry
/// `codec_name`; a metadata-only `Demuxer` open reads `format_name`/`tags`)
/// and read by [`value_for_typed`]. `media-title` lookup order mirrors mpv
/// (`tags["title"]`, else filename).
#[derive(Debug, Clone, Default)]
pub struct MediaInfo {
    /// Path as given to `engine_load_file`.
    pub path: String,
    /// Short container name(s) (`iformat->name`), if reported.
    pub format_name: Option<String>,
    /// Container-level metadata tags in dict order.
    pub tags: Vec<(String, String)>,
    /// First video stream codec name, if any.
    pub video_codec: Option<String>,
    /// First non-video stream codec name, if any.
    pub audio_codec: Option<String>,
}

impl MediaInfo {
    /// Basename of [`MediaInfo::path`] (mpv `mp_basename`); both `/` and
    /// `\` separate, so foreign paths still resolve. Falls back to the full
    /// path when there is no trailing component.
    pub fn filename(&self) -> &str {
        let base = self.path.rsplit(&['/', '\\'][..]).next().unwrap_or(&self.path);
        if base.is_empty() {
            &self.path
        } else {
            base
        }
    }

    /// `title` tag (first wins, dict order), else [`MediaInfo::filename`].
    pub fn media_title(&self) -> &str {
        if let Some((_, title)) = self.tags.iter().find(|(k, _)| k == "title") {
            title
        } else {
            self.filename()
        }
    }
}

/// Read the current value of `kind` from the engine state.
///
/// Semantics match the pollable C getters (`engine_position` / `engine_duration`
/// / `engine_state`) so an observed property and its polled counterpart never
/// disagree.
pub fn value_for(
    kind: PropertyKind,
    clock: &MediaClock,
    state: &PlaybackState,
    duration_us: Option<i64>,
    params: &PlaybackParams,
    playlist: &PlaylistQueue,
) -> f64 {
    match kind {
        PropertyKind::Position => {
            let now_us = clock.now_us();
            if now_us < 0 {
                // Clock never started and no seek has placed it: position is 0.
                0.0
            } else {
                let now = now_us as f64 / 1_000_000.0;
                match duration_us {
                    Some(dur) if dur > 0 => now.clamp(0.0, dur as f64 / 1_000_000.0),
                    _ => now.max(0.0),
                }
            }
        }
        PropertyKind::Duration => match duration_us {
            Some(dur) if dur > 0 => dur as f64 / 1_000_000.0,
            _ => -1.0,
        },
        PropertyKind::State => state.to_c_code() as f64,
        PropertyKind::Volume => params.volume,
        PropertyKind::Speed => params.speed,
        PropertyKind::Mute => {
            if params.mute {
                1.0
            } else {
                0.0
            }
        }
        // Playlist scalars (mpv `playlist-pos` / `playlist-count`): control-plane
        // reads of the queue. `-1.0` when empty mirrors mpv exactly.
        PropertyKind::PlaylistPos => playlist.pos().map(|p| p as f64).unwrap_or(-1.0),
        PropertyKind::PlaylistCount => playlist.len() as f64,
        // String-typed kinds are not double-readable: observe events stay
        // `f64`, so they report a constant 0.0 placeholder here (never NaN —
        // the pump's `last.is_nan()` check would re-emit NaN forever).
        // Consumers read them via the typed/string getters.
        PropertyKind::Filename
        | PropertyKind::Path
        | PropertyKind::MediaTitle
        | PropertyKind::Format
        | PropertyKind::VideoCodec
        | PropertyKind::AudioCodec => 0.0,
    }
}

/// Typed read of `kind` from the engine state. `None` when unavailable:
/// string kinds without loaded [`MediaInfo`], or `format`/`video-codec`/
/// `audio-codec` whose backing value is absent.
///
/// Session gating for position/duration (no file loaded) stays with the
/// caller (`EngineCtx`), which owns the session — this function only reads.
pub fn value_for_typed(
    kind: PropertyKind,
    clock: &MediaClock,
    state: &PlaybackState,
    duration_us: Option<i64>,
    params: &PlaybackParams,
    media: Option<&MediaInfo>,
    playlist: &PlaylistQueue,
) -> Option<PropertyValue> {
    match kind.format() {
        PropertyFormat::Double => Some(PropertyValue::Double(value_for(
            kind,
            clock,
            state,
            duration_us,
            params,
            playlist,
        ))),
        PropertyFormat::Flag => match kind {
            PropertyKind::Mute => Some(PropertyValue::Flag(params.mute)),
            // No other flag kinds exist in 0.6; unreachable via `from_name`.
            _ => None,
        },
        PropertyFormat::String => {
            let m = media?;
            let s = match kind {
                PropertyKind::Filename => m.filename().to_owned(),
                PropertyKind::Path => m.path.clone(),
                PropertyKind::MediaTitle => m.media_title().to_owned(),
                PropertyKind::Format => m.format_name.clone()?,
                PropertyKind::VideoCodec => m.video_codec.clone()?,
                PropertyKind::AudioCodec => m.audio_codec.clone()?,
                // Double/flag kinds never reach here (matched on `format()`).
                _ => return None,
            };
            Some(PropertyValue::String(s))
        }
    }
}

/// A property value change produced by [`PropertyRegistry::pump`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PropertyChange {
    /// Observer id passed to `observe` (mpv `reply_userdata`).
    pub id: u64,
    pub kind: PropertyKind,
    pub value: f64,
}

/// Per-context registry of observed properties with their last emitted value.
pub struct PropertyRegistry {
    /// `observer_id -> (kind, last emitted value)`. `last` is `f64::NAN` for a
    /// fresh observation so the first flush is always emitted (mpv forces the
    /// initial event).
    observers: HashMap<u64, (PropertyKind, f64)>,
}

impl PropertyRegistry {
    pub fn new() -> Self {
        Self {
            observers: HashMap::new(),
        }
    }

    /// Register an observer. Returns `false` (and registers nothing) if `id`
    /// is already in use by another observation.
    pub fn observe(&mut self, id: u64, kind: PropertyKind) -> bool {
        if self.observers.contains_key(&id) {
            return false;
        }
        self.observers.insert(id, (kind, f64::NAN));
        true
    }

    /// Remove every observer registered with `id`. mpv semantics:
    /// `mpv_unobserve_property` removes all observations sharing the
    /// `reply_userdata`, and id `0` removes all observers (`client.c:1576`).
    ///
    /// Returns the number of observers removed (0 if none).
    pub fn unobserve(&mut self, id: u64) -> usize {
        if id == 0 {
            let n = self.observers.len();
            self.observers.clear();
            return n;
        }
        match self.observers.remove(&id) {
            Some(_) => 1,
            None => 0,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.observers.is_empty()
    }

    /// Change-detection pass: read each observed property, and collect a change
    /// for every one whose value differs from the last emitted value. Also
    /// updates the stored last values, so each observer emits at most once per
    /// value change.
    ///
    /// `playlist` is `Some` on the control plane (`EngineCtx`, which owns the
    /// queue) and `None` on the render thread: the queue is control-plane-only
    /// state, and every mutation flushes at the FFI layer, so the render thread
    /// must neither fabricate playlist values nor disturb those observers'
    /// stored lasts — `None` leaves `PlaylistPos`/`PlaylistCount` observers
    /// untouched (no emit, no `last` update).
    pub fn pump(
        &mut self,
        clock: &MediaClock,
        state: &PlaybackState,
        duration_us: Option<i64>,
        params: &PlaybackParams,
        playlist: Option<&PlaylistQueue>,
    ) -> Vec<PropertyChange> {
        let mut changes = Vec::new();
        for (id, (kind, last)) in self.observers.iter_mut() {
            // Static empty queue for the non-playlist kinds when the caller
            // has no queue to offer (avoids allocating at each call site).
            let value = match playlist {
                Some(q) => value_for(*kind, clock, state, duration_us, params, q),
                None if matches!(
                    kind,
                    PropertyKind::PlaylistPos | PropertyKind::PlaylistCount
                ) =>
                {
                    continue
                }
                None => value_for(
                    *kind,
                    clock,
                    state,
                    duration_us,
                    params,
                    &PlaylistQueue::new(),
                ),
            };
            // A fresh observer (`last` is NaN) always emits; afterwards, emit
            // only on an actual bit-wise change. `value` is never NaN itself
            // (`value_for` returns finite values), so comparing bits is exact.
            if last.is_nan() || value.to_bits() != last.to_bits() {
                *last = value;
                changes.push(PropertyChange {
                    id: *id,
                    kind: *kind,
                    value,
                });
            }
        }
        changes
    }
}

impl Default for PropertyRegistry {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::PlaybackState;
    use std::time::Duration;

    fn fresh() -> (MediaClock, PlaybackState, Option<i64>) {
        (MediaClock::new(), PlaybackState::Idle, None)
    }

    #[test]
    fn observe_fires_initial_event() {
        let (clock, state, duration_us) = fresh();
        let mut reg = PropertyRegistry::new();
        assert!(reg.observe(1, PropertyKind::State));
        let changes = reg.pump(&clock, &state, duration_us, &PlaybackParams::default(), None);
        assert_eq!(changes.len(), 1);
        assert_eq!(changes[0].id, 1);
        assert_eq!(changes[0].kind, PropertyKind::State);
        assert_eq!(changes[0].value, PlaybackState::Idle.to_c_code() as f64);
        // Second pump: value unchanged -> no duplicate event.
        assert!(reg
            .pump(&clock, &state, duration_us, &PlaybackParams::default(), None)
            .is_empty());
    }

    #[test]
    fn no_event_when_value_unchanged() {
        let (clock, mut state, duration_us) = fresh();
        let mut reg = PropertyRegistry::new();
        reg.observe(1, PropertyKind::State);
        assert_eq!(
            reg.pump(&clock, &state, duration_us, &PlaybackParams::default(), None)
                .len(),
            1
        );
        state = PlaybackState::Paused;
        // Changed -> event.
        assert_eq!(
            reg.pump(&clock, &state, duration_us, &PlaybackParams::default(), None)
                .len(),
            1
        );
        // Unchanged -> no event.
        assert!(reg
            .pump(&clock, &state, duration_us, &PlaybackParams::default(), None)
            .is_empty());
    }

    #[test]
    fn position_advances_and_clamps() {
        let clock = MediaClock::new();
        clock.start(Duration::from_millis(500));
        clock.seek(Duration::from_secs(3));
        clock.pause();
        let state = PlaybackState::Playing;
        let mut reg = PropertyRegistry::new();
        reg.observe(1, PropertyKind::Position);
        let changes = reg.pump(&clock, &state, Some(10_000_000), &PlaybackParams::default(), None);
        assert_eq!(changes[0].value, 3.0);
        // Clamped to duration.
        clock.seek(Duration::from_secs(99));
        let changes = reg.pump(&clock, &state, Some(10_000_000), &PlaybackParams::default(), None);
        assert_eq!(changes[0].value, 10.0);
    }

    #[test]
    fn duration_property_matches_engine_duration() {
        let (clock, state, _) = fresh();
        let mut reg = PropertyRegistry::new();
        reg.observe(1, PropertyKind::Duration);
        let changes = reg.pump(&clock, &state, None, &PlaybackParams::default(), None);
        assert_eq!(changes[0].value, -1.0);
        let changes = reg.pump(&clock, &state, Some(5_500_000), &PlaybackParams::default(), None);
        assert_eq!(changes[0].value, 5.5);
    }

    #[test]
    fn unobserve_stops_delivery() {
        let (clock, mut state, duration_us) = fresh();
        let mut reg = PropertyRegistry::new();
        reg.observe(1, PropertyKind::State);
        reg.observe(2, PropertyKind::State);
        assert_eq!(reg.unobserve(1), 1);
        state = PlaybackState::Playing;
        let changes = reg.pump(&clock, &state, duration_us, &PlaybackParams::default(), None);
        assert_eq!(changes.len(), 1);
        assert_eq!(changes[0].id, 2);
        // Id 0 removes all.
        assert_eq!(reg.unobserve(0), 1);
        assert!(reg
            .pump(&clock, &state, duration_us, &PlaybackParams::default(), None)
            .is_empty());
    }

    #[test]
    fn duplicate_observer_id_rejected() {
        let mut reg = PropertyRegistry::new();
        assert!(reg.observe(1, PropertyKind::State));
        assert!(!reg.observe(1, PropertyKind::Position));
        assert_eq!(reg.observers.len(), 1);
    }

    #[test]
    fn from_name_recognises_supported_properties() {
        assert_eq!(PropertyKind::from_name("position"), Some(PropertyKind::Position));
        assert_eq!(PropertyKind::from_name("time-pos"), Some(PropertyKind::Position));
        assert_eq!(PropertyKind::from_name("duration"), Some(PropertyKind::Duration));
        assert_eq!(PropertyKind::from_name("state"), Some(PropertyKind::State));
        assert_eq!(PropertyKind::from_name("volume"), Some(PropertyKind::Volume));
        assert_eq!(PropertyKind::from_name("speed"), Some(PropertyKind::Speed));
        assert_eq!(
            PropertyKind::from_name("playback-speed"),
            Some(PropertyKind::Speed)
        );
        assert_eq!(PropertyKind::from_name("mute"), Some(PropertyKind::Mute));
        assert_eq!(
            PropertyKind::from_name("filename"),
            Some(PropertyKind::Filename)
        );
        assert_eq!(PropertyKind::from_name("path"), Some(PropertyKind::Path));
        assert_eq!(
            PropertyKind::from_name("media-title"),
            Some(PropertyKind::MediaTitle)
        );
        assert_eq!(
            PropertyKind::from_name("format"),
            Some(PropertyKind::Format)
        );
        assert_eq!(
            PropertyKind::from_name("video-codec"),
            Some(PropertyKind::VideoCodec)
        );
        assert_eq!(
            PropertyKind::from_name("audio-codec"),
            Some(PropertyKind::AudioCodec)
        );
        assert_eq!(
            PropertyKind::from_name("playlist-pos"),
            Some(PropertyKind::PlaylistPos)
        );
        assert_eq!(
            PropertyKind::from_name("playlist-count"),
            Some(PropertyKind::PlaylistCount)
        );
        assert_eq!(PropertyKind::from_name("nonexistent"), None);
    }

    #[test]
    fn volume_speed_mute_values_come_from_params() {
        let (clock, state, duration_us) = fresh();
        let params = PlaybackParams {
            volume: 75.0,
            speed: 2.0,
            mute: true,
        };
        assert_eq!(
            value_for(PropertyKind::Volume, &clock, &state, duration_us, &params, &PlaylistQueue::new()),
            75.0
        );
        assert_eq!(
            value_for(PropertyKind::Speed, &clock, &state, duration_us, &params, &PlaylistQueue::new()),
            2.0
        );
        assert_eq!(
            value_for(PropertyKind::Mute, &clock, &state, duration_us, &params, &PlaylistQueue::new()),
            1.0
        );
        let unmuted = PlaybackParams::default();
        assert_eq!(
            value_for(PropertyKind::Volume, &clock, &state, duration_us, &unmuted, &PlaylistQueue::new()),
            100.0
        );
        assert_eq!(
            value_for(PropertyKind::Mute, &clock, &state, duration_us, &unmuted, &PlaylistQueue::new()),
            0.0
        );
    }

    #[test]
    fn format_table_matches_plan_12_plus_07() {
        use PropertyFormat as F;
        assert_eq!(PropertyKind::Position.format(), F::Double);
        assert_eq!(PropertyKind::Duration.format(), F::Double);
        assert_eq!(PropertyKind::State.format(), F::Double);
        assert_eq!(PropertyKind::Volume.format(), F::Double);
        assert_eq!(PropertyKind::Speed.format(), F::Double);
        assert_eq!(PropertyKind::Mute.format(), F::Flag);
        // ABI 0.7 additions: observable on the existing double channel —
        // no PropertyFormat change, no NODE.
        assert_eq!(PropertyKind::PlaylistPos.format(), F::Double);
        assert_eq!(PropertyKind::PlaylistCount.format(), F::Double);
        for kind in [
            PropertyKind::Filename,
            PropertyKind::Path,
            PropertyKind::MediaTitle,
            PropertyKind::Format,
            PropertyKind::VideoCodec,
            PropertyKind::AudioCodec,
        ] {
            assert_eq!(kind.format(), F::String, "{kind:?} must be STRING");
        }
    }

    #[test]
    fn playlist_pos_count_values_come_from_queue() {
        let (clock, state, duration_us) = fresh();
        let params = PlaybackParams::default();
        // Empty queue: pos -1.0 (mpv parity), count 0.0.
        let empty = PlaylistQueue::new();
        assert_eq!(
            value_for(PropertyKind::PlaylistPos, &clock, &state, duration_us, &params, &empty),
            -1.0
        );
        assert_eq!(
            value_for(
                PropertyKind::PlaylistCount,
                &clock,
                &state,
                duration_us,
                &params,
                &empty
            ),
            0.0
        );
        // Two entries at pos 0.
        let mut q = PlaylistQueue::new();
        q.append("a".into());
        q.append("b".into());
        assert_eq!(
            value_for(PropertyKind::PlaylistPos, &clock, &state, duration_us, &params, &q),
            0.0
        );
        assert_eq!(
            value_for(PropertyKind::PlaylistCount, &clock, &state, duration_us, &params, &q),
            2.0
        );
        q.move_to(1);
        assert_eq!(
            value_for(PropertyKind::PlaylistPos, &clock, &state, duration_us, &params, &q),
            1.0
        );
        // Typed reads agree (both are Double kinds).
        assert_eq!(
            value_for_typed(
                PropertyKind::PlaylistPos,
                &clock,
                &state,
                duration_us,
                &params,
                None,
                &q
            ),
            Some(PropertyValue::Double(1.0))
        );
        assert_eq!(
            value_for_typed(
                PropertyKind::PlaylistCount,
                &clock,
                &state,
                duration_us,
                &params,
                None,
                &q
            ),
            Some(PropertyValue::Double(2.0))
        );
    }

    #[test]
    fn pump_without_playlist_skips_playlist_observers() {
        // Render-thread path (`None`): playlist observers are left untouched —
        // no emit, no `last` update — while other kinds flush normally.
        let (clock, state, duration_us) = fresh();
        let mut reg = PropertyRegistry::new();
        reg.observe(1, PropertyKind::PlaylistPos);
        reg.observe(2, PropertyKind::State);
        let changes = reg.pump(
            &clock,
            &state,
            duration_us,
            &PlaybackParams::default(),
            None,
        );
        assert_eq!(changes.len(), 1);
        assert_eq!(changes[0].id, 2);
        // Control-plane path (`Some`): the playlist observer emits.
        let mut q = PlaylistQueue::new();
        q.append("a".into());
        let changes = reg.pump(
            &clock,
            &state,
            duration_us,
            &PlaybackParams::default(),
            Some(&q),
        );
        assert_eq!(changes.len(), 1);
        assert_eq!(changes[0].id, 1);
        assert_eq!(changes[0].value, 0.0);
    }

    fn media(tagged: bool) -> MediaInfo {
        MediaInfo {
            path: "/tmp/smoke.mp4".into(),
            format_name: Some("mov,mp4,m4a,3gp,3g2,mj2".into()),
            tags: if tagged {
                vec![("title".into(), "Smoke Title".into())]
            } else {
                Vec::new()
            },
            video_codec: Some("h264".into()),
            audio_codec: Some("aac".into()),
        }
    }

    fn typed(kind: PropertyKind, media: Option<&MediaInfo>) -> Option<PropertyValue> {
        let (clock, state, duration_us) = fresh();
        value_for_typed(
            kind,
            &clock,
            &state,
            duration_us,
            &PlaybackParams::default(),
            media,
            &PlaylistQueue::new(),
        )
    }

    #[test]
    fn typed_reader_returns_double_flag_string() {
        let m = media(true);
        assert_eq!(
            typed(PropertyKind::Volume, None),
            Some(PropertyValue::Double(100.0))
        );
        assert_eq!(
            typed(PropertyKind::Mute, None),
            Some(PropertyValue::Flag(false))
        );
        assert_eq!(
            typed(PropertyKind::Filename, Some(&m)),
            Some(PropertyValue::String("smoke.mp4".into()))
        );
        assert_eq!(
            typed(PropertyKind::Path, Some(&m)),
            Some(PropertyValue::String("/tmp/smoke.mp4".into()))
        );
        assert_eq!(
            typed(PropertyKind::MediaTitle, Some(&m)),
            Some(PropertyValue::String("Smoke Title".into()))
        );
        // No title tag → falls back to filename.
        let plain = media(false);
        assert_eq!(
            typed(PropertyKind::MediaTitle, Some(&plain)),
            Some(PropertyValue::String("smoke.mp4".into()))
        );
        assert_eq!(
            typed(PropertyKind::Format, Some(&m)),
            Some(PropertyValue::String("mov,mp4,m4a,3gp,3g2,mj2".into()))
        );
        assert_eq!(
            typed(PropertyKind::VideoCodec, Some(&m)),
            Some(PropertyValue::String("h264".into()))
        );
        assert_eq!(
            typed(PropertyKind::AudioCodec, Some(&m)),
            Some(PropertyValue::String("aac".into()))
        );
    }

    #[test]
    fn typed_reader_none_without_media_or_value() {
        // String kinds need loaded MediaInfo.
        assert_eq!(typed(PropertyKind::Filename, None), None);
        assert_eq!(typed(PropertyKind::MediaTitle, None), None);
        // Absent backing values are unavailable, not empty.
        let mut m = media(true);
        m.format_name = None;
        m.video_codec = None;
        m.audio_codec = None;
        assert_eq!(typed(PropertyKind::Format, Some(&m)), None);
        assert_eq!(typed(PropertyKind::VideoCodec, Some(&m)), None);
        assert_eq!(typed(PropertyKind::AudioCodec, Some(&m)), None);
        // Filename/path/title always resolve once media exists.
        assert!(typed(PropertyKind::Filename, Some(&m)).is_some());
        assert!(typed(PropertyKind::MediaTitle, Some(&m)).is_some());
    }

    #[test]
    fn string_kinds_report_zero_on_double_channel() {
        // Observe events stay f64: string kinds hold a constant 0.0 so the
        // pump emits exactly one initial event and then stays silent.
        let (clock, state, duration_us) = fresh();
        let params = PlaybackParams::default();
        for kind in [
            PropertyKind::Filename,
            PropertyKind::Path,
            PropertyKind::MediaTitle,
            PropertyKind::Format,
            PropertyKind::VideoCodec,
            PropertyKind::AudioCodec,
        ] {
            assert_eq!(value_for(kind, &clock, &state, duration_us, &params, &PlaylistQueue::new()), 0.0);
        }
    }

    #[test]
    fn filename_handles_separators_and_trailing_slash() {
        let mut m = MediaInfo::default();
        m.path = "/a/b/clip.mkv".into();
        assert_eq!(m.filename(), "clip.mkv");
        m.path = "C:\\vids\\clip.mp4".into();
        assert_eq!(m.filename(), "clip.mp4");
        m.path = "bare.webm".into();
        assert_eq!(m.filename(), "bare.webm");
        // Trailing slash has no basename → full path (never empty).
        m.path = "/tmp/".into();
        assert_eq!(m.filename(), "/tmp/");
    }
}
