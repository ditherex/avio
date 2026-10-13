//! `engine-core` — orchestrator, clock, event bus, playback state machine.
//!
//! This crate is the single point of coordination between the decode pipeline,
//! GPU backends, and the public C ABI. It owns:
//!
//! * The master A/V clock
//! * The event bus consumed by [`crate::event`]
//! * The playback state machine ([`state::PlaybackState`])
//! * The property-observation registry ([`crate::property`])
//! * A/V sync: PTS-ordered audio queue + delay→clock correction ([`crate::sync`])
//!
//! Everything here is pure Rust; no C ABI escapes this crate. The `ffi` crate
//! wraps this behind `extern "C"`. The worker threads (decode + render) live in
//! `engine_ffi::playback` (see `PlaybackSession` there).
//!
//! # Deny policy
//!
//! `unsafe` is forbidden in this crate.

#![deny(unsafe_op_in_unsafe_fn)]
#![warn(missing_docs)]

pub mod async_req;
pub mod clock;
pub mod error;
pub mod event;
pub mod lang;
pub mod log;
pub mod node;
pub mod params;
pub mod playlist;
pub mod property;
pub mod protocols;
pub mod state;
pub mod sync;

// ── Re-exports used by sibling crates ──────────────────────────────────────

pub use async_req::{unavailable_placeholder, AsyncOp, AsyncRequest, AsyncRequestTable};
pub use clock::{monotonic_ns, monotonic_us, MediaClock};
pub use error::EngineError;
pub use event::{event_name, EngineEvent, EventBus, MaskError};
pub use lang::{
    canonicalize_tag, guess_from_filename, match_lang, match_lang_best, normalize_tag, GuessFlags,
    LangGuess,
};
pub use log::{DrainedLogs, LogEntry, LogLevel, LogMessage, LogRegistry, LogRequestError};
pub use node::{
    chapters_to_node, event_node_id, event_node_name, event_to_node, media_info_to_node,
    node_map_overlay, property_node_name, tracks_to_node, ChapterInfo, EngineNode, NodeError,
    TrackInfo, TrackKind, MAX_NODE_DEPTH, NODE_KEY_EVENT, NODE_KEY_EVENT_ID,
};
pub use params::PlaybackParams;
pub use playlist::{PlaylistEntry, PlaylistQueue};
pub use property::{
    value_for, value_for_typed, MediaInfo, PropertyChange, PropertyFormat, PropertyKind,
    PropertyRegistry, PropertyValue,
};
pub use protocols::{
    split_scheme, validate_scheme, ByteSource, ProtocolError, ProtocolHandler, ProtocolRegistry,
};
pub use state::PlaybackState;
pub use sync::{AudioSync, AvSync, ClockMaster, PtsQueue, TimedChunk};
