//! S5 NODE core: owned generic value tree (`EngineNode`).
//!
//! Mirrors mpv's `mpv_node` / `mpv_format` / `mpv_node_list`
//! (`../mpv/include/mpv/client.h:630-857`, verified 2026-10-10):
//!
//! * `mpv_format` (`:630-754`) — `MPV_FORMAT_NONE = 0`, `STRING = 1`,
//!   `OSD_STRING = 2`, `FLAG = 3`, `INT64 = 4`, `DOUBLE = 5`, `NODE = 6`,
//!   `NODE_ARRAY = 7`, `NODE_MAP = 8`, `BYTE_ARRAY = 9`.
//! * `mpv_node` (`:764-808`) — `format` discriminant + `u` union of
//!   `string / flag / int64 / double_ / list / ba`.
//! * `mpv_node_list` (`:813-843`) — `num` + `values` (+ `keys` for maps).
//! * `mpv_free_node_contents` (`:845-857`) — frees referenced data, keeps the
//!   struct (shallow reset).
//! * `mpv_event_to_node` (`:1606-1638`) — serialises an `mpv_event` into a
//!   `MPV_FORMAT_NODE_MAP`.
//!
//! This module is **pure safe Rust** (the crate forbids `unsafe`): it owns the
//! value semantics, the conversions, and the ownership contract. The `#[repr(C)]`
//! ABI mirror and the `extern "C"` entry points belong to the sequenced FFI
//! agent — see the [*FFI handoff*](EngineNode#ffi-handoff-for-the-wiring-agent)
//! section on [`EngineNode`] for the exact externs it must add.
//!
//! ## Ownership rule (answers §4 Q7's uniformity question)
//!
//! mpv result NODEs mix library-owned and caller-owned memory depending on the
//! call (`:857-880` remarks). Our rule is **uniform**: every string, array, and
//! map in an [`EngineNode`] is **owned** (`String`, `Vec`, `Vec<(String,
//! EngineNode)>`). There is a single exception-free discipline:
//!
//! * Core produces fully-owned trees; cloning is a deep clone (derived).
//! * The future FFI layer allocates every C string / list it hands out with
//!   `libc::malloc` (the 0.6 `engine_get_property_string` precedent) and the
//!   caller frees the whole tree with the future `engine_free_node_contents`.
//! * Callers passing a NODE *in* (S6 `engine_command_node`) retain ownership;
//!   the library copies what it needs and never frees caller memory — the mpv
//!   `:717-720` write-path rule, verbatim.
//!
//! ## Why maps are `Vec` pairs, not `HashMap`
//!
//! `mpv_node_list` itself is a pair of parallel arrays (`values` + `keys`),
//! so ordered pairs are the faithful mirror. Insertion order is preserved,
//! which makes serialisation deterministic (unit-testable byte-for-byte) and
//! makes the future C-ABI fill a straight `memcpy` of two arrays. Duplicate
//! keys are representable during construction; converters that need
//! mpv-map semantics (unique keys) take the **first** occurrence — documented
//! per converter. No hashing also means no `RandomState` nondeterminism in
//! tests.
//!
//! ## Depth limits (against hostile nesting)
//!
//! Recursive free / serialise walks a hostile tree (a C caller can hand S6 a
//! 10 000-deep NODE) into a stack overflow. [`MAX_NODE_DEPTH`] (64) bounds
//! every recursive walk: real payloads are shallow (events ≤ 2 levels,
//! chapter/track lists ≤ 3), so anything deeper is either a bug or hostile.
//! [`EngineNode::check_depth`] enforces the bound; the FFI agent must call it
//! on every inbound NODE **before** recursing (see handoff notes).

use std::collections::HashMap;

use crate::event::EngineEvent;
use crate::property::{MediaInfo, PropertyKind, PropertyValue};

/// Maximum accepted NODE nesting depth (see module docs).
///
/// 64 levels is generous: the deepest tree this crate builds is a track /
/// chapter list (3 levels: list → entry map → scalar). The bound exists so a
/// hostile C caller cannot stack-overflow the recursive free / parse walks.
pub const MAX_NODE_DEPTH: usize = 64;

/// Canonical node key for [`event_to_node`] payload maps.
pub const NODE_KEY_EVENT: &str = "event";
/// Canonical node key for the numeric event code in [`event_to_node`] maps.
pub const NODE_KEY_EVENT_ID: &str = "id";

/// Owned generic value tree: the `mpv_node` analog.
///
/// Deliberately **not** [`PropertyValue`]: NODE owns its whole tree (nested
/// arrays / maps), while `PropertyValue` is a flat scalar for the
/// double/flag/string getter channels. Conversions live in both directions
/// ([`From<PropertyValue> for EngineNode`],
/// [`TryFrom<EngineNode> for PropertyValue`]).
///
/// Variant → mpv_format mapping: `Null` → `MPV_FORMAT_NONE` (0),
/// `String` → `MPV_FORMAT_STRING` (1), `Flag` → `MPV_FORMAT_FLAG` (3),
/// `Int64` → `MPV_FORMAT_INT64` (4), `Double` → `MPV_FORMAT_DOUBLE` (5),
/// `Array` → `MPV_FORMAT_NODE_ARRAY` (7), `Map` → `MPV_FORMAT_NODE_MAP` (8).
/// There is intentionally **no** `OSD_STRING` (2), `NODE` (6), or `BYTE_ARRAY`
/// (9) variant: OSD formatting is an S8 display-layer concern, bare `NODE`
/// is a call-convention pseudo-format, and no 0.8 producer emits byte arrays
/// (S6 commands return status only — see the FFI handoff notes).
///
/// ### FFI handoff (for the wiring agent)
///
/// The sequenced FFI agent owns `ffi/src/lib.rs` + `engine.h` regen and must
/// add, in one sequenced change:
///
/// 1. `#[repr(C)]` ABI mirror (field-by-field mirror of `mpv_node`
///    `client.h:764-808`): a `format: u32` discriminant plus a `union` of
///    `{ string: *mut c_char, flag: c_int, int64: i64, double_: f64,
///    list: *mut EngineNodeList }`. Proposed discriminant codes reuse the
///    mpv values for the covered subset: `ENGINE_NODE_NONE = 0`,
///    `ENGINE_NODE_STRING = 1`, `ENGINE_NODE_FLAG = 3`,
///    `ENGINE_NODE_INT64 = 4`, `ENGINE_NODE_DOUBLE = 5`,
///    `ENGINE_NODE_ARRAY = 7`, `ENGINE_NODE_MAP = 8`. Codes 2/6/9 stay
///    reserved (never produced; inbound 2/6/9 ⇒ parameter error).
/// 2. `#[repr(C)] struct EngineNodeList { num: c_int, values: *mut
///    EngineNodeC, keys: *mut *mut c_char }` mirroring `mpv_node_list`
///    (`:813-843`): `keys` NULL for arrays, non-NULL (no NULL entries) for
///    maps; `num == 0` ⇒ both pointers may be NULL.
/// 3. `pub extern "C" fn engine_free_node_contents(node: *mut EngineNodeC)`
///    mirroring `mpv_free_node_contents` (`:857`): recursively frees every
///    string / list reachable from `node` (all `libc::malloc`-allocated by
///    us), then resets `node.format = ENGINE_NODE_NONE` — shallow reset,
///    keeps the struct, NULL-safe, `NONE`-is-no-op (mpv `:850-856` parity).
/// 4. `pub extern "C" fn engine_event_to_node(dst: *mut EngineNodeC, event:
///    *const engine_event_t) -> i32` mirroring `mpv_event_to_node`
///    (`:1655`): drains one event (same source the `wait_event` mapping
///    reads) and fills `*dst` via [`event_to_node`]'s key layout; every
///    allocation `malloc`'d so (3) frees it. NULL `dst` ⇒ `-100`.
/// 5. S6 follow-ups (needs S5 merged): `engine_command_node` (NODE-array ⇒
///    argv ⇒ S3 join path; NODE-map ⇒ named args only where the command
///    table supports them — the mpv `:948` named-arg caveat verbatim) and
///    `engine_command_ret` (result NODE via the S5 allocator; empty map
///    until a result-bearing command exists — document, do not invent
///    payloads).
///
/// Alloc discipline for all of the above: **library allocates with
/// `libc::malloc`, caller frees** (the 0.6 `engine_get_property_string`
/// precedent). Inbound NODEs (S6): call [`EngineNode::check_depth`] first,
/// then copy-then-use; never free caller memory.
#[derive(Debug, Clone, PartialEq)]
pub enum EngineNode {
    /// No value (`MPV_FORMAT_NONE`). The 0-init state, like mpv (`:633-634`).
    Null,
    /// Boolean (`MPV_FORMAT_FLAG`; mpv uses `int` 0/1 — we use `bool`).
    Flag(bool),
    /// 64-bit integer (`MPV_FORMAT_INT64`).
    Int64(i64),
    /// Double (`MPV_FORMAT_DOUBLE`).
    Double(f64),
    /// Owned UTF-8 text (`MPV_FORMAT_STRING`).
    String(String),
    /// Ordered values (`MPV_FORMAT_NODE_ARRAY`).
    Array(Vec<EngineNode>),
    /// Ordered key/value pairs (`MPV_FORMAT_NODE_MAP`).
    Map(Vec<(String, EngineNode)>),
}

/// Failure modes for fallible NODE operations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NodeError {
    /// A tree is deeper than the accepted limit (hostile or buggy input).
    TooDeep {
        /// Measured depth via [`EngineNode::depth`].
        depth: usize,
        /// The limit that was enforced.
        limit: usize,
    },
    /// A conversion met a variant it cannot represent (e.g. `Map` where a
    /// scalar [`PropertyValue`] was expected).
    TypeMismatch {
        /// What the caller wanted.
        expected: &'static str,
        /// What the node actually held.
        found: &'static str,
    },
    /// An `Int64` does not fit exactly into an `f64` (magnitude ≥ 2⁵³).
    Int64OutOfRange(i64),
}

impl std::fmt::Display for NodeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::TooDeep { depth, limit } => {
                write!(
                    f,
                    "node nesting too deep: depth {depth} exceeds limit {limit}"
                )
            }
            Self::TypeMismatch { expected, found } => {
                write!(f, "node type mismatch: expected {expected}, found {found}")
            }
            Self::Int64OutOfRange(v) => {
                write!(f, "int64 value {v} is not exactly representable as f64")
            }
        }
    }
}

impl std::error::Error for NodeError {}

impl EngineNode {
    /// Short format name for diagnostics (`"null"`, `"flag"`, `"int64"`,
    /// `"double"`, `"string"`, `"array"`, `"map"`).
    pub fn format_name(&self) -> &'static str {
        match self {
            Self::Null => "null",
            Self::Flag(_) => "flag",
            Self::Int64(_) => "int64",
            Self::Double(_) => "double",
            Self::String(_) => "string",
            Self::Array(_) => "array",
            Self::Map(_) => "map",
        }
    }

    /// Nesting depth: scalars are 0; an array/map is 1 + the deepest child
    /// (empty collections are 1). Iterative — safe on hostile trees.
    pub fn depth(&self) -> usize {
        // Scalar roots never push a frame: depth 0.
        if matches!(
            self,
            Self::Null | Self::Flag(_) | Self::Int64(_) | Self::Double(_) | Self::String(_)
        ) {
            return 0;
        }
        // Worklist over borrowed iterators: each frame yields its children
        // one by one; the `usize` beside each frame tracks the deepest
        // finished child seen so far. No recursion, so hostile depth cannot
        // overflow the stack (it just takes linear time; callers cap it via
        // `check_depth` on untrusted input before doing anything recursive).
        enum Frame<'a> {
            Array(std::slice::Iter<'a, EngineNode>),
            Map(std::slice::Iter<'a, (String, EngineNode)>),
        }
        let mut stack: Vec<(Frame<'_>, usize)> = Vec::new();
        match self {
            Self::Array(items) => stack.push((Frame::Array(items.iter()), 0)),
            Self::Map(pairs) => stack.push((Frame::Map(pairs.iter()), 0)),
            _ => unreachable!("scalar roots returned above"),
        }
        let mut root_depth: usize = 0;
        while let Some((frame, _)) = stack.last_mut() {
            let next_child: Option<&EngineNode> = match frame {
                Frame::Array(it) => it.next(),
                Frame::Map(it) => it.next().map(|(_, v)| v),
            };
            match next_child {
                Some(child) => match child {
                    Self::Array(items) => stack.push((Frame::Array(items.iter()), 0)),
                    Self::Map(pairs) => stack.push((Frame::Map(pairs.iter()), 0)),
                    // Scalars contribute depth 0: no update needed since
                    // `child_max` starts at 0.
                    _ => {}
                },
                None => {
                    let (_, finished_max) = stack.pop().expect("frame just observed");
                    let finished = finished_max + 1;
                    match stack.last_mut() {
                        Some((_, parent_max)) => {
                            if finished > *parent_max {
                                *parent_max = finished;
                            }
                        }
                        None => root_depth = finished,
                    }
                }
            }
        }
        root_depth
    }

    /// Reject trees deeper than `limit` (default callers pass
    /// [`MAX_NODE_DEPTH`]). The FFI agent must enforce this on every inbound
    /// NODE before any recursive walk.
    pub fn check_depth(&self, limit: usize) -> Result<(), NodeError> {
        let depth = self.depth();
        if depth > limit {
            Err(NodeError::TooDeep { depth, limit })
        } else {
            Ok(())
        }
    }

    /// Look up `key` in a map node: **first** occurrence wins (documents the
    /// duplicate-key policy). Returns `None` for non-map nodes.
    pub fn find(&self, key: &str) -> Option<&EngineNode> {
        match self {
            Self::Map(pairs) => pairs.iter().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }

    /// Index into an array node. Returns `None` for non-array nodes and
    /// out-of-range indices.
    pub fn get(&self, index: usize) -> Option<&EngineNode> {
        match self {
            Self::Array(items) => items.get(index),
            _ => None,
        }
    }

    /// Build a map node from an iterator of pairs (insertion order kept).
    pub fn map(pairs: impl IntoIterator<Item = (String, EngineNode)>) -> Self {
        Self::Map(pairs.into_iter().collect())
    }

    /// Build an array node from an iterator of values.
    pub fn array(items: impl IntoIterator<Item = EngineNode>) -> Self {
        Self::Array(items.into_iter().collect())
    }
}

// ── PropertyValue conversions ─────────────────────────────────────────────

impl From<PropertyValue> for EngineNode {
    /// Total: every [`PropertyValue`] has an exact NODE image
    /// (`Double`→`Double`, `Flag`→`Flag`, `String`→`String`).
    fn from(value: PropertyValue) -> Self {
        match value {
            PropertyValue::Double(v) => Self::Double(v),
            PropertyValue::Flag(v) => Self::Flag(v),
            PropertyValue::String(v) => Self::String(v),
        }
    }
}

impl TryFrom<EngineNode> for PropertyValue {
    type Error = NodeError;

    /// Partial: scalars map back (`Double`→`Double`, `Flag`→`Flag`,
    /// `String`→`String`); `Int64` maps to `Double` only when exactly
    /// representable (|v| < 2⁵³), else [`NodeError::Int64OutOfRange`];
    /// `Null`/`Array`/`Map` ⇒ [`NodeError::TypeMismatch`].
    fn try_from(node: EngineNode) -> Result<Self, Self::Error> {
        match node {
            EngineNode::Double(v) => Ok(Self::Double(v)),
            EngineNode::Flag(v) => Ok(Self::Flag(v)),
            EngineNode::String(v) => Ok(Self::String(v)),
            EngineNode::Int64(v) => {
                const EXACT: i64 = 1 << 53;
                if v.abs() < EXACT {
                    #[allow(clippy::cast_precision_loss)]
                    Ok(Self::Double(v as f64))
                } else {
                    Err(NodeError::Int64OutOfRange(v))
                }
            }
            other => Err(NodeError::TypeMismatch {
                expected: "double, flag, or string scalar",
                found: other.format_name(),
            }),
        }
    }
}

// ── MediaInfo / chapter / track shapes ─────────────────────────────────────
//
// NOTE (no-decode-dependency rule): `engine-core` must not depend on
// `engine-decode`, and this slice may not touch `core/Cargo.toml`, so the
// chapter/track inputs are local mirrors, not the decode types. The field
// mapping is 1:1 — the FFI agent converts field-by-field:
//
// * `ChapterInfo` ⟺ `decode::demux::ChapterEntry`
//   (`id`/`title`/`start_us`/`end_us`; `end_us == i64::MIN` ⇔ AV_NOPTS_VALUE).
// * `TrackInfo` ⟺ `decode::demux::TrackEntry`
//   (`index`/`kind`/`codec_name`/`language`); `TrackKind` ⟺
//   `decode::demux::TrackKind`.
// * `media_info_to_node` reads `crate::property::MediaInfo` directly (same
//   crate, no new dependency).
//
// If a core→decode dependency is ever added, replace these mirrors with
// `From<&decode::…>` impls; the NODE key layouts below are already frozen.

/// Mirror of `decode::demux::ChapterEntry` (see mapping note above).
///
/// Mirrors mpv's `demux_chapter` + the `chapter-list` property entries
/// (`demux/demux.h`): an index, an optional title (mpv falls back to `""` at
/// the property layer), and microsecond start/end timestamps.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChapterInfo {
    /// Zero-based chapter index.
    pub id: u32,
    /// Chapter title (`None` when the container sets none).
    pub title: Option<String>,
    /// Chapter start in microseconds from the start of the file.
    pub start_us: i64,
    /// Chapter end in microseconds; `i64::MIN` when unknown (AV_NOPTS_VALUE
    /// passthrough — surfaced as NODE null, never invented).
    pub end_us: i64,
}

/// Mirror of `decode::demux::TrackKind` (see mapping note above).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TrackKind {
    /// Audio stream.
    Audio,
    /// Video stream.
    Video,
    /// Subtitle stream.
    Subtitle,
}

impl TrackKind {
    /// mpv `track-list` `"type"` string (`demux/demux.h` audio/video/sub
    /// split; mpv spells the third `"sub"`).
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Audio => "audio",
            Self::Video => "video",
            Self::Subtitle => "sub",
        }
    }
}

/// Mirror of `decode::demux::TrackEntry` (see mapping note above).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrackInfo {
    /// Stream index (stable id for future property wiring).
    pub index: u32,
    /// Whether this is an audio, video, or subtitle track.
    pub kind: TrackKind,
    /// Codec name from `avcodec_get_name` (`None` when unknown).
    pub codec: Option<String>,
    /// Stream language (`None` when absent or `"und"`).
    pub lang: Option<String>,
}

/// Serialise [`MediaInfo`] as a NODE map (the future `metadata` /
/// property-dump payload).
///
/// Keys: `"path"`, `"filename"` (mpv `filename`), `"media-title"` (mpv
/// `media-title`: title tag else filename), `"format"` (null when unreported),
/// `"video-codec"` / `"audio-codec"` (null when absent), `"tags"` (map of
/// tag → value in dict order; empty map when untagged).
pub fn media_info_to_node(media: &MediaInfo) -> EngineNode {
    let opt = |v: &Option<String>| match v {
        Some(s) => EngineNode::String(s.clone()),
        None => EngineNode::Null,
    };
    EngineNode::map([
        ("path".to_owned(), EngineNode::String(media.path.clone())),
        (
            "filename".to_owned(),
            EngineNode::String(media.filename().to_owned()),
        ),
        (
            "media-title".to_owned(),
            EngineNode::String(media.media_title().to_owned()),
        ),
        ("format".to_owned(), opt(&media.format_name)),
        ("video-codec".to_owned(), opt(&media.video_codec)),
        ("audio-codec".to_owned(), opt(&media.audio_codec)),
        (
            "tags".to_owned(),
            EngineNode::map(
                media
                    .tags
                    .iter()
                    .map(|(k, v)| (k.clone(), EngineNode::String(v.clone()))),
            ),
        ),
    ])
}

/// Serialise chapters as a NODE array of entry maps (the future
/// `chapter-list` payload).
///
/// Per-entry keys: `"id"` (int64), `"title"` (string; `""` when the container
/// sets none — the mpv property-layer fallback), `"time"` (double, start in
/// seconds), `"time-end"` (double end in seconds, null when unknown).
/// Empty input ⇒ empty array (never null — mpv returns an empty list too).
pub fn chapters_to_node(chapters: &[ChapterInfo]) -> EngineNode {
    EngineNode::array(chapters.iter().map(|c| {
        EngineNode::map([
            ("id".to_owned(), EngineNode::Int64(i64::from(c.id))),
            (
                "title".to_owned(),
                EngineNode::String(c.title.clone().unwrap_or_default()),
            ),
            (
                "time".to_owned(),
                EngineNode::Double(c.start_us as f64 / 1_000_000.0),
            ),
            (
                "time-end".to_owned(),
                if c.end_us == i64::MIN {
                    EngineNode::Null
                } else {
                    EngineNode::Double(c.end_us as f64 / 1_000_000.0)
                },
            ),
        ])
    }))
}

/// Serialise tracks as a NODE array of entry maps (the future `track-list`
/// payload).
///
/// Per-entry keys: `"id"` (int64 stream index), `"type"` (`"audio"` /
/// `"video"` / `"sub"` — mpv `track-list` spelling), `"codec"` (string or
/// null), `"lang"` (string or null). Empty input ⇒ empty array.
pub fn tracks_to_node(tracks: &[TrackInfo]) -> EngineNode {
    EngineNode::array(tracks.iter().map(|t| {
        EngineNode::map([
            ("id".to_owned(), EngineNode::Int64(i64::from(t.index))),
            (
                "type".to_owned(),
                EngineNode::String(t.kind.as_str().to_owned()),
            ),
            (
                "codec".to_owned(),
                t.codec
                    .clone()
                    .map(EngineNode::String)
                    .unwrap_or(EngineNode::Null),
            ),
            (
                "lang".to_owned(),
                t.lang
                    .clone()
                    .map(EngineNode::String)
                    .unwrap_or(EngineNode::Null),
            ),
        ])
    }))
}

// ── mpv_event_to_node analog ────────────────────────────────────────────────

/// Canonical property name for a [`PropertyKind`] in NODE payloads.
///
/// The primary mpv property strings (each accepted by
/// [`PropertyKind::from_name`]): `"time-pos"` (not `"position"` — mpv's
/// canonical spelling), `"duration"`, `"state"` (engine-only poller name),
/// `"volume"`, `"speed"`, `"mute"`, `"filename"`, `"path"`, `"media-title"`,
/// `"format"`, `"video-codec"`, `"audio-codec"`, `"playlist-pos"`,
/// `"playlist-count"`, `"chapter-list"`, `"track-list"`, `"track-count"`.
pub fn property_node_name(kind: PropertyKind) -> &'static str {
    match kind {
        PropertyKind::Position => "time-pos",
        PropertyKind::Duration => "duration",
        PropertyKind::State => "state",
        PropertyKind::Volume => "volume",
        PropertyKind::Speed => "speed",
        PropertyKind::Mute => "mute",
        PropertyKind::Filename => "filename",
        PropertyKind::Path => "path",
        PropertyKind::MediaTitle => "media-title",
        PropertyKind::Format => "format",
        PropertyKind::VideoCodec => "video-codec",
        PropertyKind::AudioCodec => "audio-codec",
        PropertyKind::PlaylistPos => "playlist-pos",
        PropertyKind::PlaylistCount => "playlist-count",
        PropertyKind::ChapterList => "chapter-list",
        PropertyKind::TrackList => "track-list",
        PropertyKind::TrackCount => "track-count",
    }
}

/// Stable numeric event code in [`event_to_node`] `"id"` fields.
///
/// Mirrors the `ENGINE_EVENT_*` discriminants (`ffi/include/engine.h:50-74`)
/// without depending on the `ffi` crate: `end-of-file = 1`, `shutdown = 2`,
/// `file-loaded = 3`, `seek-done = 4`, `warning = 5`, `error = 6`,
/// `queue-overflow = 7`, `property-changed = 8`, `start-file = 9`,
/// `playback-restart = 10`, `video-reconfig = 11`, `audio-reconfig = 12`,
/// `seek-start = 13`, `hook = 14`, `log-message = 15`, `command-reply = 16`,
/// `set-property-reply = 17`, `get-property-reply = 18`. (`ENGINE_EVENT_NONE = 0` has
/// no core variant — there is no event to serialise.)
pub fn event_node_id(event: &EngineEvent) -> i64 {
    match event {
        EngineEvent::EndOfFile => 1,
        EngineEvent::Shutdown => 2,
        EngineEvent::FileLoaded { .. } => 3,
        EngineEvent::SeekComplete { .. } => 4,
        EngineEvent::Warning(_) => 5,
        EngineEvent::Error(_) => 6,
        EngineEvent::EventQueueOverflow => 7,
        EngineEvent::PropertyChanged { .. } => 8,
        EngineEvent::StartFile => 9,
        EngineEvent::PlaybackRestart => 10,
        EngineEvent::VideoReconfig { .. } => 11,
        EngineEvent::AudioReconfig => 12,
        EngineEvent::SeekStart => 13,
        EngineEvent::Hook { .. } => 14,
        EngineEvent::LogMessage(_) => 15,
        EngineEvent::CommandReply { .. } => 16,
        EngineEvent::SetPropertyReply { .. } => 17,
        EngineEvent::GetPropertyReply { .. } => 18,
    }
    // NOTE: intentionally exhaustive with no wildcard. `EngineEvent` is
    // `#[non_exhaustive]` for downstream crates, but this same-crate match
    // stays exhaustive so that adding a variant (S8's lifecycle events) is a
    // compile error here until `event_to_node` covers it. The FFI agent must
    // keep the C mapping in step the same way.
}

/// Kebab-case event name in [`event_to_node`] `"event"` fields.
///
/// `"end-of-file"`, `"shutdown"`, `"file-loaded"`, `"seek-done"`,
/// `"warning"`, `"error"`, `"queue-overflow"`, `"property-changed"`,
/// `"start-file"`, `"playback-restart"`, `"video-reconfig"`,
/// `"audio-reconfig"`, `"seek-start"`, `"hook"`, `"log-message"`,
/// `"command-reply"`, `"set-property-reply"`, `"get-property-reply"`.
/// (mpv spells its siblings `END_FILE`/`FILE_LOADED`/`PROPERTY_CHANGE`; ours
/// follow the `ENGINE_EVENT_*` names, lowercased with underscores as dashes.)
pub fn event_node_name(event: &EngineEvent) -> &'static str {
    match event {
        EngineEvent::EndOfFile => "end-of-file",
        EngineEvent::Shutdown => "shutdown",
        EngineEvent::FileLoaded { .. } => "file-loaded",
        EngineEvent::SeekComplete { .. } => "seek-done",
        EngineEvent::Warning(_) => "warning",
        EngineEvent::Error(_) => "error",
        EngineEvent::EventQueueOverflow => "queue-overflow",
        EngineEvent::PropertyChanged { .. } => "property-changed",
        EngineEvent::StartFile => "start-file",
        EngineEvent::PlaybackRestart => "playback-restart",
        EngineEvent::VideoReconfig { .. } => "video-reconfig",
        EngineEvent::AudioReconfig => "audio-reconfig",
        EngineEvent::SeekStart => "seek-start",
        EngineEvent::Hook { .. } => "hook",
        EngineEvent::LogMessage(_) => "log-message",
        EngineEvent::CommandReply { .. } => "command-reply",
        EngineEvent::SetPropertyReply { .. } => "set-property-reply",
        EngineEvent::GetPropertyReply { .. } => "get-property-reply",
    }
    // NOTE: intentionally exhaustive — see `event_node_id`.
}

/// Serialise an [`EngineEvent`] as a NODE map — the `mpv_event_to_node`
/// (`client.h:1655`) analog as a pure function.
///
/// Every result is a map with at least `"event"` (name) + `"id"` (numeric
/// code, see [`event_node_id`]) plus per-variant payload keys:
///
/// * `file-loaded`: `"duration"` (double seconds, null when unknown),
///   `"video-streams"` / `"audio-streams"` (int64).
/// * `seek-done`: `"position"` (double seconds).
/// * `warning` / `error`: `"message"` (string).
/// * `property-changed`: `"reply-userdata"` (int64 observer id, mpv's
///   `reply_userdata`), `"name"` (canonical property string),
///   `"value"` (double — the observe channel stays `f64`, as in
///   [`crate::property::value_for`]).
/// * `video-reconfig`: `"width"` / `"height"` (int64 pixels).
/// * `hook`: `"name"` (string hook point), `"hook-id"` (int64 continuation
///   id for `engine_hook_continue`), `"reply-userdata"` (int64 echo of the
///   `engine_hook_add` value). `"id"` stays the event code (14) — the
///   continuation id needs its own key.
/// * `log-message`: `"prefix"` (string module), `"level"` (string level),
///   `"text"` (string, one line + trailing newline), `"log-level"` (int64
///   numeric level, mpv `mpv_log_level` values).
/// * `command-reply` / `set-property-reply`: `"reply-userdata"` (int64 echo
///   of the issue-time value) + `"error"` (int64 operation status, 0 on
///   success — mpv's `mpv_event::error`). No result payload: commands return
///   status only (the S6 empty-map precedent).
/// * `get-property-reply`: `"reply-userdata"` (int64), `"name"` (canonical
///   property string), `"value"` (the natural format — `Double`/`Flag` /
///   `String` via the [`From<PropertyValue>`] image) + `"error"` (int64 read
///   status; non-zero ⇒ `value` is the
///   [`crate::async_req::unavailable_placeholder`] image).
///   (mpv `mpv_event_property` parity: name + value + status.)
/// * `end-of-file` / `shutdown` / `queue-overflow` / `start-file` /
///   `playback-restart` / `audio-reconfig` / `seek-start`: bare (no payload —
///   mpv likewise puts no `data` behind these).
///
/// No new event variants are introduced here (`event.rs` is owned by a
/// sibling slice). Depth is ≤ 2, far under [`MAX_NODE_DEPTH`].
pub fn event_to_node(event: &EngineEvent) -> EngineNode {
    let mut pairs = vec![
        (
            NODE_KEY_EVENT.to_owned(),
            EngineNode::String(event_node_name(event).to_owned()),
        ),
        (
            NODE_KEY_EVENT_ID.to_owned(),
            EngineNode::Int64(event_node_id(event)),
        ),
    ];
    match event {
        EngineEvent::FileLoaded {
            duration,
            video_streams,
            audio_streams,
        } => {
            pairs.push((
                "duration".to_owned(),
                duration
                    .map(|d| EngineNode::Double(d.as_secs_f64()))
                    .unwrap_or(EngineNode::Null),
            ));
            pairs.push((
                "video-streams".to_owned(),
                EngineNode::Int64(i64::from(*video_streams)),
            ));
            pairs.push((
                "audio-streams".to_owned(),
                EngineNode::Int64(i64::from(*audio_streams)),
            ));
        }
        EngineEvent::SeekComplete { position } => {
            pairs.push((
                "position".to_owned(),
                EngineNode::Double(position.as_secs_f64()),
            ));
        }
        EngineEvent::Warning(message) | EngineEvent::Error(message) => {
            pairs.push(("message".to_owned(), EngineNode::String(message.clone())));
        }
        EngineEvent::PropertyChanged { id, kind, value } => {
            pairs.push(("reply-userdata".to_owned(), EngineNode::Int64(*id as i64)));
            pairs.push((
                "name".to_owned(),
                EngineNode::String(property_node_name(*kind).to_owned()),
            ));
            pairs.push(("value".to_owned(), EngineNode::Double(*value)));
        }
        EngineEvent::VideoReconfig { width, height } => {
            pairs.push(("width".to_owned(), EngineNode::Int64(i64::from(*width))));
            pairs.push(("height".to_owned(), EngineNode::Int64(i64::from(*height))));
        }
        EngineEvent::LogMessage(msg) => {
            pairs.push(("prefix".to_owned(), EngineNode::String(msg.prefix.clone())));
            pairs.push((
                "level".to_owned(),
                EngineNode::String(msg.level_str().to_owned()),
            ));
            pairs.push(("text".to_owned(), EngineNode::String(msg.text.clone())));
            pairs.push((
                "log-level".to_owned(),
                EngineNode::Int64(i64::from(msg.level_numeric())),
            ));
        }
        EngineEvent::Hook { name, id, userdata } => {
            pairs.push(("name".to_owned(), EngineNode::String(name.clone())));
            pairs.push(("hook-id".to_owned(), EngineNode::Int64(*id as i64)));
            pairs.push((
                "reply-userdata".to_owned(),
                EngineNode::Int64(*userdata as i64),
            ));
        }
        EngineEvent::CommandReply { userdata, error }
        | EngineEvent::SetPropertyReply { userdata, error } => {
            pairs.push((
                "reply-userdata".to_owned(),
                EngineNode::Int64(*userdata as i64),
            ));
            pairs.push(("error".to_owned(), EngineNode::Int64(i64::from(*error))));
        }
        EngineEvent::GetPropertyReply {
            userdata,
            kind,
            value,
            error,
        } => {
            pairs.push((
                "reply-userdata".to_owned(),
                EngineNode::Int64(*userdata as i64),
            ));
            pairs.push((
                "name".to_owned(),
                EngineNode::String(property_node_name(*kind).to_owned()),
            ));
            pairs.push(("value".to_owned(), EngineNode::from(value.clone())));
            pairs.push(("error".to_owned(), EngineNode::Int64(i64::from(*error))));
        }
        EngineEvent::EndOfFile
        | EngineEvent::Shutdown
        | EngineEvent::EventQueueOverflow
        | EngineEvent::StartFile
        | EngineEvent::PlaybackRestart
        | EngineEvent::AudioReconfig
        | EngineEvent::SeekStart => {}
    }
    EngineNode::Map(pairs)
}

/// Merge a flat `key → value` overlay into a NODE map, returning the merged
/// map. Non-map bases are returned unchanged (mpv maps have unique keys; the
/// overlay **replaces** the first occurrence — the duplicate-key policy).
pub fn node_map_overlay(base: &EngineNode, overlay: &HashMap<String, EngineNode>) -> EngineNode {
    match base {
        EngineNode::Map(pairs) => {
            let mut merged = pairs.clone();
            for (k, v) in overlay {
                match merged.iter_mut().find(|(ek, _)| ek == k) {
                    Some(slot) => slot.1 = v.clone(),
                    None => merged.push((k.clone(), v.clone())),
                }
            }
            EngineNode::Map(merged)
        }
        other => other.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn deep_array(nesting: usize) -> EngineNode {
        let mut node = EngineNode::Int64(1);
        for _ in 0..nesting {
            node = EngineNode::Array(vec![node]);
        }
        node
    }

    #[test]
    fn property_value_round_trips() {
        for value in [
            PropertyValue::Double(3.5),
            PropertyValue::Double(-1.0),
            PropertyValue::Flag(true),
            PropertyValue::Flag(false),
            PropertyValue::String(String::new()),
            PropertyValue::String("smoke.mp4".to_owned()),
        ] {
            let node = EngineNode::from(value.clone());
            assert_eq!(PropertyValue::try_from(node).unwrap(), value);
        }
    }

    #[test]
    fn int64_converts_exactly_or_errors() {
        assert_eq!(
            PropertyValue::try_from(EngineNode::Int64(42)).unwrap(),
            PropertyValue::Double(42.0)
        );
        assert_eq!(
            PropertyValue::try_from(EngineNode::Int64(-(1i64 << 52))).unwrap(),
            PropertyValue::Double(-4503599627370496.0)
        );
        // 2^53 is not exactly representable as f64 (rounds to itself but the
        // round-trip is ambiguous) — rejected by policy.
        assert_eq!(
            PropertyValue::try_from(EngineNode::Int64(1i64 << 53)),
            Err(NodeError::Int64OutOfRange(1i64 << 53))
        );
        assert_eq!(
            PropertyValue::try_from(EngineNode::Int64(i64::MAX)),
            Err(NodeError::Int64OutOfRange(i64::MAX))
        );
    }

    #[test]
    fn non_scalars_rejected_from_property_value() {
        for node in [
            EngineNode::Null,
            EngineNode::array([]),
            EngineNode::map([("a".to_owned(), EngineNode::Null)]),
        ] {
            let found = node.format_name();
            assert_eq!(
                PropertyValue::try_from(node),
                Err(NodeError::TypeMismatch {
                    expected: "double, flag, or string scalar",
                    found,
                })
            );
        }
    }

    #[test]
    fn nesting_depth_counts_levels() {
        assert_eq!(EngineNode::Null.depth(), 0);
        assert_eq!(EngineNode::Double(1.0).depth(), 0);
        assert_eq!(EngineNode::String("x".into()).depth(), 0);
        assert_eq!(EngineNode::array([]).depth(), 1);
        assert_eq!(EngineNode::map([]).depth(), 1);
        assert_eq!(deep_array(1).depth(), 1);
        assert_eq!(deep_array(5).depth(), 5);
        // Mixed: map → array → scalar = 2.
        let mixed =
            EngineNode::map([("k".to_owned(), EngineNode::array([EngineNode::Flag(true)]))]);
        assert_eq!(mixed.depth(), 2);
        // Siblings take the max, not the sum.
        let wide = EngineNode::array([deep_array(3), deep_array(1), EngineNode::Null]);
        assert_eq!(wide.depth(), 4);
    }

    #[test]
    fn depth_cap_rejects_hostile_nesting() {
        assert!(deep_array(0).check_depth(MAX_NODE_DEPTH).is_ok());
        assert!(deep_array(MAX_NODE_DEPTH)
            .check_depth(MAX_NODE_DEPTH)
            .is_ok());
        let hostile = deep_array(MAX_NODE_DEPTH + 1);
        assert_eq!(
            hostile.check_depth(MAX_NODE_DEPTH),
            Err(NodeError::TooDeep {
                depth: MAX_NODE_DEPTH + 1,
                limit: MAX_NODE_DEPTH,
            })
        );
        // Custom tighter limit for shallow-payload call sites.
        assert!(deep_array(3).check_depth(2).is_err());
        assert!(deep_array(2).check_depth(2).is_ok());
    }

    #[test]
    fn empty_array_and_map() {
        let empty_array = EngineNode::array([]);
        let empty_map = EngineNode::map([]);
        assert_eq!(empty_array, EngineNode::Array(vec![]));
        assert_eq!(empty_map, EngineNode::Map(vec![]));
        assert_eq!(empty_array.depth(), 1);
        assert_eq!(empty_map.depth(), 1);
        assert_eq!(empty_map.find("missing"), None);
        assert_eq!(empty_array.get(0), None);
    }

    #[test]
    fn unicode_strings_survive() {
        // Multi-byte scripts, emoji (non-BMP), and embedded NUL-free specials.
        let texts = [
            "日本語タイトル",
            "🎬 émoticône — тест",
            "á", // a + combining acute
            "path/with spaces/файл.mp4",
        ];
        for text in texts {
            let node = EngineNode::String(text.to_owned());
            assert_eq!(
                PropertyValue::try_from(node).unwrap(),
                PropertyValue::String(text.to_owned())
            );
            let wrapped = EngineNode::array([EngineNode::String(text.to_owned())]);
            assert_eq!(wrapped.get(0), Some(&EngineNode::String(text.to_owned())));
        }
    }

    #[test]
    fn map_find_first_wins_and_get_bounds() {
        let node = EngineNode::map([
            ("a".to_owned(), EngineNode::Int64(1)),
            ("a".to_owned(), EngineNode::Int64(2)),
        ]);
        assert_eq!(node.find("a"), Some(&EngineNode::Int64(1)));
        assert_eq!(node.find("b"), None);
        assert_eq!(EngineNode::Int64(1).find("a"), None);
        let arr = EngineNode::array([EngineNode::Null, EngineNode::Flag(false)]);
        assert_eq!(arr.get(1), Some(&EngineNode::Flag(false)));
        assert_eq!(arr.get(2), None);
        assert_eq!(EngineNode::Null.get(0), None);
    }

    #[test]
    fn event_to_node_covers_all_variants() {
        let events: Vec<EngineEvent> = vec![
            EngineEvent::EndOfFile,
            EngineEvent::Shutdown,
            EngineEvent::FileLoaded {
                duration: Some(Duration::from_millis(5500)),
                video_streams: 1,
                audio_streams: 2,
            },
            EngineEvent::FileLoaded {
                duration: None,
                video_streams: 0,
                audio_streams: 0,
            },
            EngineEvent::SeekComplete {
                position: Duration::from_secs(3),
            },
            EngineEvent::Warning("fell back to swdec".to_owned()),
            EngineEvent::Error("boom".to_owned()),
            EngineEvent::EventQueueOverflow,
            EngineEvent::PropertyChanged {
                id: 7,
                kind: PropertyKind::Volume,
                value: 75.0,
            },
            EngineEvent::StartFile,
            EngineEvent::PlaybackRestart,
            EngineEvent::VideoReconfig {
                width: 80,
                height: 60,
            },
            EngineEvent::AudioReconfig,
            EngineEvent::SeekStart,
            EngineEvent::Hook {
                name: "on_load".to_owned(),
                id: 41,
                userdata: 7,
            },
            EngineEvent::LogMessage(crate::log::LogMessage::new(
                "demux",
                crate::log::LogLevel::Warn,
                "fell back to swdec\n",
            )),
            EngineEvent::CommandReply {
                userdata: 11,
                error: 0,
            },
            EngineEvent::SetPropertyReply {
                userdata: 12,
                error: -6,
            },
            EngineEvent::GetPropertyReply {
                userdata: 13,
                kind: PropertyKind::Volume,
                value: PropertyValue::Double(75.0),
                error: 0,
            },
            EngineEvent::GetPropertyReply {
                userdata: 14,
                kind: PropertyKind::Filename,
                value: PropertyValue::String("smoke.mp4".to_owned()),
                error: 0,
            },
        ];
        let names = [
            "end-of-file",
            "shutdown",
            "file-loaded",
            "file-loaded",
            "seek-done",
            "warning",
            "error",
            "queue-overflow",
            "property-changed",
            "start-file",
            "playback-restart",
            "video-reconfig",
            "audio-reconfig",
            "seek-start",
            "hook",
            "log-message",
            "command-reply",
            "set-property-reply",
            "get-property-reply",
            "get-property-reply",
        ];
        let ids = [
            1i64, 2, 3, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 18,
        ];
        for (event, (want_name, want_id)) in events.iter().zip(names.iter().zip(ids.iter())) {
            let node = event_to_node(event);
            assert!(
                node.check_depth(MAX_NODE_DEPTH).is_ok(),
                "event node must be shallow"
            );
            assert_eq!(
                node.find(NODE_KEY_EVENT),
                Some(&EngineNode::String((*want_name).to_owned()))
            );
            assert_eq!(
                node.find(NODE_KEY_EVENT_ID),
                Some(&EngineNode::Int64(*want_id))
            );
        }
    }

    #[test]
    fn event_payload_keys() {
        let loaded = event_to_node(&EngineEvent::FileLoaded {
            duration: Some(Duration::from_secs_f64(5.5)),
            video_streams: 1,
            audio_streams: 1,
        });
        assert_eq!(loaded.find("duration"), Some(&EngineNode::Double(5.5)));
        assert_eq!(loaded.find("video-streams"), Some(&EngineNode::Int64(1)));
        assert_eq!(loaded.find("audio-streams"), Some(&EngineNode::Int64(1)));

        let unknown = event_to_node(&EngineEvent::FileLoaded {
            duration: None,
            video_streams: 0,
            audio_streams: 0,
        });
        assert_eq!(unknown.find("duration"), Some(&EngineNode::Null));

        let seek = event_to_node(&EngineEvent::SeekComplete {
            position: Duration::from_secs(3),
        });
        assert_eq!(seek.find("position"), Some(&EngineNode::Double(3.0)));

        let warn = event_to_node(&EngineEvent::Warning("w".to_owned()));
        assert_eq!(
            warn.find("message"),
            Some(&EngineNode::String("w".to_owned()))
        );

        let prop = event_to_node(&EngineEvent::PropertyChanged {
            id: 9,
            kind: PropertyKind::Mute,
            value: 1.0,
        });
        assert_eq!(prop.find("reply-userdata"), Some(&EngineNode::Int64(9)));
        assert_eq!(
            prop.find("name"),
            Some(&EngineNode::String("mute".to_owned()))
        );
        assert_eq!(prop.find("value"), Some(&EngineNode::Double(1.0)));

        // Bare variants carry exactly event + id.
        for event in [
            EngineEvent::EndOfFile,
            EngineEvent::Shutdown,
            EngineEvent::EventQueueOverflow,
            EngineEvent::StartFile,
            EngineEvent::PlaybackRestart,
            EngineEvent::AudioReconfig,
            EngineEvent::SeekStart,
        ] {
            let node = event_to_node(&event);
            match node {
                EngineNode::Map(pairs) => assert_eq!(pairs.len(), 2),
                other => panic!("expected map, got {other:?}"),
            }
        }

        // Video-reconfig carries its dimensions.
        let reconfig = event_to_node(&EngineEvent::VideoReconfig {
            width: 80,
            height: 60,
        });
        assert_eq!(reconfig.find("width"), Some(&EngineNode::Int64(80)));
        assert_eq!(reconfig.find("height"), Some(&EngineNode::Int64(60)));

        // Hook carries its point name, continuation id, and userdata echo
        // (`"id"` stays the event code — the continuation id is `"hook-id"`).
        let hook = event_to_node(&EngineEvent::Hook {
            name: "on_load".to_owned(),
            id: 41,
            userdata: 7,
        });
        assert_eq!(hook.find("id"), Some(&EngineNode::Int64(14)));
        assert_eq!(
            hook.find("name"),
            Some(&EngineNode::String("on_load".to_owned()))
        );
        assert_eq!(hook.find("hook-id"), Some(&EngineNode::Int64(41)));
        assert_eq!(hook.find("reply-userdata"), Some(&EngineNode::Int64(7)));

        // Async replies carry their userdata echo + status; the get-reply
        // adds the canonical name + natural-format value.
        let cmd = event_to_node(&EngineEvent::CommandReply {
            userdata: 11,
            error: -6,
        });
        assert_eq!(cmd.find("id"), Some(&EngineNode::Int64(16)));
        assert_eq!(cmd.find("reply-userdata"), Some(&EngineNode::Int64(11)));
        assert_eq!(cmd.find("error"), Some(&EngineNode::Int64(-6)));

        let set = event_to_node(&EngineEvent::SetPropertyReply {
            userdata: 12,
            error: 0,
        });
        assert_eq!(set.find("id"), Some(&EngineNode::Int64(17)));
        assert_eq!(set.find("reply-userdata"), Some(&EngineNode::Int64(12)));
        assert_eq!(set.find("error"), Some(&EngineNode::Int64(0)));

        let get = event_to_node(&EngineEvent::GetPropertyReply {
            userdata: 13,
            kind: PropertyKind::Mute,
            value: PropertyValue::Flag(true),
            error: 0,
        });
        assert_eq!(get.find("id"), Some(&EngineNode::Int64(18)));
        assert_eq!(get.find("reply-userdata"), Some(&EngineNode::Int64(13)));
        assert_eq!(
            get.find("name"),
            Some(&EngineNode::String("mute".to_owned()))
        );
        assert_eq!(get.find("value"), Some(&EngineNode::Flag(true)));
        assert_eq!(get.find("error"), Some(&EngineNode::Int64(0)));

        // A failed read still serialises (placeholder value + status).
        let get_err = event_to_node(&EngineEvent::GetPropertyReply {
            userdata: 14,
            kind: PropertyKind::Position,
            value: crate::async_req::unavailable_placeholder(PropertyKind::Position),
            error: -5,
        });
        assert_eq!(get_err.find("value"), Some(&EngineNode::Double(-1.0)));
        assert_eq!(get_err.find("error"), Some(&EngineNode::Int64(-5)));

        // Log-message carries its mpv_event_log_message shape.
        let log = event_to_node(&EngineEvent::LogMessage(crate::log::LogMessage::new(
            "demux",
            crate::log::LogLevel::Error,
            "boom\n",
        )));
        assert_eq!(log.find("id"), Some(&EngineNode::Int64(15)));
        assert_eq!(
            log.find("prefix"),
            Some(&EngineNode::String("demux".to_owned()))
        );
        assert_eq!(
            log.find("level"),
            Some(&EngineNode::String("error".to_owned()))
        );
        assert_eq!(
            log.find("text"),
            Some(&EngineNode::String("boom\n".to_owned()))
        );
        assert_eq!(log.find("log-level"), Some(&EngineNode::Int64(20)));
    }

    #[test]
    fn property_node_names_cover_every_kind() {
        // Every PropertyKind has a canonical NODE name, and each name parses
        // back via from_name (round-trip pinned here, not accidental).
        let kinds = [
            PropertyKind::Position,
            PropertyKind::Duration,
            PropertyKind::State,
            PropertyKind::Volume,
            PropertyKind::Speed,
            PropertyKind::Mute,
            PropertyKind::Filename,
            PropertyKind::Path,
            PropertyKind::MediaTitle,
            PropertyKind::Format,
            PropertyKind::VideoCodec,
            PropertyKind::AudioCodec,
            PropertyKind::PlaylistPos,
            PropertyKind::PlaylistCount,
            PropertyKind::ChapterList,
            PropertyKind::TrackList,
            PropertyKind::TrackCount,
        ];
        for kind in kinds {
            let name = property_node_name(kind);
            assert_eq!(PropertyKind::from_name(name), Some(kind), "name {name}");
        }
    }

    #[test]
    fn media_info_to_node_layout() {
        let media = MediaInfo {
            path: "/tmp/smoke.mp4".into(),
            format_name: Some("mov,mp4,m4a,3gp,3g2,mj2".into()),
            tags: vec![("title".into(), "Smoke Title".into())],
            video_codec: Some("h264".into()),
            audio_codec: None,
            chapters: Vec::new(),
            tracks: Vec::new(),
        };
        let node = media_info_to_node(&media);
        assert_eq!(
            node.find("path"),
            Some(&EngineNode::String("/tmp/smoke.mp4".to_owned()))
        );
        assert_eq!(
            node.find("filename"),
            Some(&EngineNode::String("smoke.mp4".to_owned()))
        );
        assert_eq!(
            node.find("media-title"),
            Some(&EngineNode::String("Smoke Title".to_owned()))
        );
        assert_eq!(
            node.find("format"),
            Some(&EngineNode::String("mov,mp4,m4a,3gp,3g2,mj2".to_owned()))
        );
        assert_eq!(
            node.find("video-codec"),
            Some(&EngineNode::String("h264".to_owned()))
        );
        assert_eq!(node.find("audio-codec"), Some(&EngineNode::Null));
        let tags = node.find("tags").expect("tags map");
        assert_eq!(
            tags.find("title"),
            Some(&EngineNode::String("Smoke Title".to_owned()))
        );
        // media-title falls back to filename without a title tag.
        let plain = MediaInfo {
            path: "bare.webm".into(),
            ..MediaInfo::default()
        };
        let plain_node = media_info_to_node(&plain);
        assert_eq!(
            plain_node.find("media-title"),
            Some(&EngineNode::String("bare.webm".to_owned()))
        );
        assert_eq!(plain_node.find("format"), Some(&EngineNode::Null));
    }

    #[test]
    fn chapters_to_node_layout() {
        assert_eq!(chapters_to_node(&[]), EngineNode::Array(vec![]));
        let chapters = vec![
            ChapterInfo {
                id: 0,
                title: Some("Intro".into()),
                start_us: 0,
                end_us: 60_000_000,
            },
            ChapterInfo {
                id: 1,
                title: None,
                start_us: 60_000_000,
                end_us: i64::MIN,
            },
        ];
        let node = chapters_to_node(&chapters);
        let first = node.get(0).expect("first chapter");
        assert_eq!(first.find("id"), Some(&EngineNode::Int64(0)));
        assert_eq!(
            first.find("title"),
            Some(&EngineNode::String("Intro".to_owned()))
        );
        assert_eq!(first.find("time"), Some(&EngineNode::Double(0.0)));
        assert_eq!(first.find("time-end"), Some(&EngineNode::Double(60.0)));
        // Missing title ⇒ "" (mpv property-layer fallback); unknown end ⇒ null.
        let second = node.get(1).expect("second chapter");
        assert_eq!(
            second.find("title"),
            Some(&EngineNode::String(String::new()))
        );
        assert_eq!(second.find("time"), Some(&EngineNode::Double(60.0)));
        assert_eq!(second.find("time-end"), Some(&EngineNode::Null));
    }

    #[test]
    fn tracks_to_node_layout() {
        assert_eq!(tracks_to_node(&[]), EngineNode::Array(vec![]));
        let tracks = vec![
            TrackInfo {
                index: 0,
                kind: TrackKind::Video,
                codec: Some("h264".into()),
                lang: None,
            },
            TrackInfo {
                index: 1,
                kind: TrackKind::Audio,
                codec: Some("aac".into()),
                lang: Some("eng".into()),
            },
            TrackInfo {
                index: 2,
                kind: TrackKind::Subtitle,
                codec: None,
                lang: None,
            },
        ];
        let node = tracks_to_node(&tracks);
        let video = node.get(0).expect("video track");
        assert_eq!(video.find("id"), Some(&EngineNode::Int64(0)));
        assert_eq!(
            video.find("type"),
            Some(&EngineNode::String("video".to_owned()))
        );
        assert_eq!(
            video.find("codec"),
            Some(&EngineNode::String("h264".to_owned()))
        );
        assert_eq!(video.find("lang"), Some(&EngineNode::Null));
        let audio = node.get(1).expect("audio track");
        assert_eq!(
            audio.find("lang"),
            Some(&EngineNode::String("eng".to_owned()))
        );
        let sub = node.get(2).expect("subtitle track");
        // mpv spells the subtitle type "sub".
        assert_eq!(
            sub.find("type"),
            Some(&EngineNode::String("sub".to_owned()))
        );
        assert_eq!(sub.find("codec"), Some(&EngineNode::Null));
    }

    #[test]
    fn node_map_overlay_replaces_first() {
        let base = EngineNode::map([
            ("a".to_owned(), EngineNode::Int64(1)),
            ("b".to_owned(), EngineNode::Int64(2)),
        ]);
        let mut overlay = HashMap::new();
        overlay.insert("b".to_owned(), EngineNode::Int64(20));
        overlay.insert("c".to_owned(), EngineNode::Int64(30));
        let merged = node_map_overlay(&base, &overlay);
        assert_eq!(merged.find("a"), Some(&EngineNode::Int64(1)));
        assert_eq!(merged.find("b"), Some(&EngineNode::Int64(20)));
        assert_eq!(merged.find("c"), Some(&EngineNode::Int64(30)));
        // Non-map bases pass through unchanged.
        let scalar = EngineNode::Double(1.0);
        assert_eq!(node_map_overlay(&scalar, &overlay), scalar);
    }

    #[test]
    fn error_display_is_human_readable() {
        assert_eq!(
            NodeError::TooDeep {
                depth: 65,
                limit: 64
            }
            .to_string(),
            "node nesting too deep: depth 65 exceeds limit 64"
        );
        assert!(NodeError::Int64OutOfRange(1i64 << 53)
            .to_string()
            .contains("not exactly representable"));
    }
}
