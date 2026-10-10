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
            _ => None,
        }
    }

    /// Stable C code for the property (`ENGINE_PROPERTY_*`).
    pub fn to_c_code(self) -> i32 {
        self as i32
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
    pub fn pump(
        &mut self,
        clock: &MediaClock,
        state: &PlaybackState,
        duration_us: Option<i64>,
        params: &PlaybackParams,
    ) -> Vec<PropertyChange> {
        let mut changes = Vec::new();
        for (id, (kind, last)) in self.observers.iter_mut() {
            let value = value_for(*kind, clock, state, duration_us, params);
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
        let changes = reg.pump(&clock, &state, duration_us, &PlaybackParams::default());
        assert_eq!(changes.len(), 1);
        assert_eq!(changes[0].id, 1);
        assert_eq!(changes[0].kind, PropertyKind::State);
        assert_eq!(changes[0].value, PlaybackState::Idle.to_c_code() as f64);
        // Second pump: value unchanged -> no duplicate event.
        assert!(reg
            .pump(&clock, &state, duration_us, &PlaybackParams::default())
            .is_empty());
    }

    #[test]
    fn no_event_when_value_unchanged() {
        let (clock, mut state, duration_us) = fresh();
        let mut reg = PropertyRegistry::new();
        reg.observe(1, PropertyKind::State);
        assert_eq!(
            reg.pump(&clock, &state, duration_us, &PlaybackParams::default())
                .len(),
            1
        );
        state = PlaybackState::Paused;
        // Changed -> event.
        assert_eq!(
            reg.pump(&clock, &state, duration_us, &PlaybackParams::default())
                .len(),
            1
        );
        // Unchanged -> no event.
        assert!(reg
            .pump(&clock, &state, duration_us, &PlaybackParams::default())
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
        let changes = reg.pump(&clock, &state, Some(10_000_000), &PlaybackParams::default());
        assert_eq!(changes[0].value, 3.0);
        // Clamped to duration.
        clock.seek(Duration::from_secs(99));
        let changes = reg.pump(&clock, &state, Some(10_000_000), &PlaybackParams::default());
        assert_eq!(changes[0].value, 10.0);
    }

    #[test]
    fn duration_property_matches_engine_duration() {
        let (clock, state, _) = fresh();
        let mut reg = PropertyRegistry::new();
        reg.observe(1, PropertyKind::Duration);
        let changes = reg.pump(&clock, &state, None, &PlaybackParams::default());
        assert_eq!(changes[0].value, -1.0);
        let changes = reg.pump(&clock, &state, Some(5_500_000), &PlaybackParams::default());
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
        let changes = reg.pump(&clock, &state, duration_us, &PlaybackParams::default());
        assert_eq!(changes.len(), 1);
        assert_eq!(changes[0].id, 2);
        // Id 0 removes all.
        assert_eq!(reg.unobserve(0), 1);
        assert!(reg
            .pump(&clock, &state, duration_us, &PlaybackParams::default())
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
            value_for(PropertyKind::Volume, &clock, &state, duration_us, &params),
            75.0
        );
        assert_eq!(
            value_for(PropertyKind::Speed, &clock, &state, duration_us, &params),
            2.0
        );
        assert_eq!(
            value_for(PropertyKind::Mute, &clock, &state, duration_us, &params),
            1.0
        );
        let unmuted = PlaybackParams::default();
        assert_eq!(
            value_for(PropertyKind::Volume, &clock, &state, duration_us, &unmuted),
            100.0
        );
        assert_eq!(
            value_for(PropertyKind::Mute, &clock, &state, duration_us, &unmuted),
            0.0
        );
    }
}
