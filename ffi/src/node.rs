use std::ffi::CStr;
use std::os::raw::{c_char, c_int, c_void};

use engine_core::{EngineError, EngineNode as CoreNode, PropertyKind};

use crate::commands::read_c_argv;
use crate::context::EngineCtx;
use crate::support::{ffi_guard, malloc_cstring, stringify_double};
use crate::EngineEvent;
use crate::{
    ENGINE_EVENT_AUDIO_RECONFIG, ENGINE_EVENT_COMMAND_REPLY, ENGINE_EVENT_END_OF_FILE,
    ENGINE_EVENT_ERROR, ENGINE_EVENT_FILE_LOADED, ENGINE_EVENT_GET_PROPERTY_REPLY,
    ENGINE_EVENT_HOOK, ENGINE_EVENT_LOG_MESSAGE, ENGINE_EVENT_NONE,
    ENGINE_EVENT_PLAYBACK_RESTART, ENGINE_EVENT_PROPERTY_CHANGED, ENGINE_EVENT_QUEUE_OVERFLOW,
    ENGINE_EVENT_SEEK_DONE, ENGINE_EVENT_SEEK_START, ENGINE_EVENT_SET_PROPERTY_REPLY,
    ENGINE_EVENT_SHUTDOWN, ENGINE_EVENT_START_FILE, ENGINE_EVENT_VIDEO_RECONFIG,
    ENGINE_EVENT_WARNING,
};

// ── NODE values (libmpv parity S6) ─────────────────────────────────────────
// `EngineNode` FFI mirror + `engine_free_node_contents` /
// `engine_event_to_node` / `engine_command_node` / `engine_command_ret`.
//
// Mirrors mpv's `mpv_node` / `mpv_node_list` / `mpv_format`
// (`../mpv/include/mpv/client.h:630-857`, verified 2026-10-10) with the
// covered subset only. Discriminant codes reuse the mpv values verbatim so a
// reader can compare against `client.h` field by field:
//
// | `ENGINE_NODE_*` | value | mpv |
// |---|---|---|
// | `NONE` | 0 | `MPV_FORMAT_NONE` (empty, 0-init) |
// | `STRING` | 1 | `MPV_FORMAT_STRING` (NUL-terminated `char*`) |
// | `FLAG` | 3 | `MPV_FORMAT_FLAG` (`int` 0/1) |
// | `INT64` | 4 | `MPV_FORMAT_INT64` |
// | `DOUBLE` | 5 | `MPV_FORMAT_DOUBLE` |
// | `ARRAY` | 7 | `MPV_FORMAT_NODE_ARRAY` (`values`, `keys` unused/NULL) |
// | `MAP` | 8 | `MPV_FORMAT_NODE_MAP` (`values` + `keys`, no NULL keys) |
//
// Codes 2 (`OSD_STRING`), 6 (`NODE`), 9 (`BYTE_ARRAY`) stay **reserved**
// (never produced; inbound ⇒ parameter error): OSD formatting is an S8
// display-layer concern, bare `NODE` is a call-convention pseudo-format, and
// no 0.8 producer emits byte arrays (commands return status only).
//
// Layout mirrors `mpv_node` (`:764-808`): `format` discriminant plus a `data`
// union of `{ string, flag, int64, double_, list }`, with explicit `_pad` for
// cross-compiler stability (ABI contract). `EngineNodeList` mirrors
// `mpv_node_list` (`:813-843`): `num` + `values` (+ `keys` for maps);
// `num == 0` ⇒ both pointers may be NULL; `num < 0` is always an error.
//
// Alloc discipline (the 0.6 `engine_get_property_string` precedent,
// answering §4 Q7 with the uniform rule): **the library allocates every C
// string / list it hands out with `libc::malloc`, and the caller frees the
// whole tree with `engine_free_node_contents`**. Inbound NODEs (S6 command
// entry points) are **copied then used** — the library never frees caller
// memory (mpv `:717-720` write-path rule, verbatim) — and every inbound NODE
// is depth-checked against [`engine_core::MAX_NODE_DEPTH`] (64) **before**
// recursing, so a hostile 10 000-deep tree aborts at depth 65 instead of
// overflowing the stack (real payloads are ≤ 2 levels).

/// No value (`MPV_FORMAT_NONE`). The 0-init state, like mpv (`:633-634`).
pub const ENGINE_NODE_NONE: u32 = 0;
/// Owned UTF-8 text (`MPV_FORMAT_STRING`).
pub const ENGINE_NODE_STRING: u32 = 1;
/// Boolean (`MPV_FORMAT_FLAG`; mpv uses `int` 0/1).
pub const ENGINE_NODE_FLAG: u32 = 3;
/// 64-bit integer (`MPV_FORMAT_INT64`).
pub const ENGINE_NODE_INT64: u32 = 4;
/// Double (`MPV_FORMAT_DOUBLE`).
pub const ENGINE_NODE_DOUBLE: u32 = 5;
/// Ordered values (`MPV_FORMAT_NODE_ARRAY`).
pub const ENGINE_NODE_ARRAY: u32 = 7;
/// Ordered key/value pairs (`MPV_FORMAT_NODE_MAP`).
pub const ENGINE_NODE_MAP: u32 = 8;

/// Value payload of an [`EngineNodeC`] node (mpv `mpv_node::u`).
#[repr(C)]
#[derive(Clone, Copy)]
pub union EngineNodeData {
    /// Valid if `format == ENGINE_NODE_STRING`.
    pub string: *mut c_char,
    /// Valid if `format == ENGINE_NODE_FLAG` (0/1).
    pub flag: c_int,
    /// Valid if `format == ENGINE_NODE_INT64`.
    pub int64: i64,
    /// Valid if `format == ENGINE_NODE_DOUBLE`.
    pub double_: f64,
    /// Valid if `format == ENGINE_NODE_ARRAY` or `ENGINE_NODE_MAP`.
    pub list: *mut EngineNodeList,
}

/// A generic value node (mpv `mpv_node` analog, covered subset).
#[repr(C)]
#[derive(Clone, Copy)]
pub struct EngineNodeC {
    /// Type discriminant (see `ENGINE_NODE_*` constants).
    pub format: u32,
    /// Explicit padding so the layout is stable across compilers.
    pub _pad: u32,
    /// Value payload (interpretation depends on `format`).
    pub data: EngineNodeData,
}

/// An array or map payload (mpv `mpv_node_list` analog).
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct EngineNodeList {
    /// Number of entries. Negative values are never valid.
    pub num: c_int,
    /// Explicit padding so the layout is stable across compilers.
    pub _pad: u32,
    /// Array: `values[0..num]` are the items (`keys` unused, typically NULL).
    /// Map: `values[N]` belongs to key `keys[N]`; no NULL keys.
    /// `num == 0` ⇒ may be NULL.
    pub values: *mut EngineNodeC,
    /// Array: unused. Map: `keys[0..num]` (no NULL entries). May be NULL iff
    /// `num == 0`.
    pub keys: *mut *mut c_char,
}

/// Stable C ABI name for the node struct.
#[allow(non_camel_case_types)]
pub type engine_node_t = EngineNodeC;

/// Stable C ABI name for the node list struct.
#[allow(non_camel_case_types)]
pub type engine_node_list_t = EngineNodeList;

/// Stable C ABI name for the node payload union.
#[allow(non_camel_case_types)]
pub type engine_node_data_t = EngineNodeData;

/// Reset `slot` to NONE (shallow, keeps the struct). The slot is never read,
/// only overwritten — safe on garbage or partially-filled memory.
fn reset_node_none(slot: &mut EngineNodeC) {
    slot.format = ENGINE_NODE_NONE;
    slot._pad = 0;
    // SAFETY: overwriting a union field; the old payload is either already
    // freed by the caller of this helper or was never valid.
    unsafe {
        slot.data.string = std::ptr::null_mut();
    }
}

/// Fill `slot` (never read, only overwritten) with an array/map payload of
/// `n` entries from `iter`, allocating the list + arrays with `libc`.
/// See [`alloc_node_into`] for the OOM contract (partial tree freed, NONE).
fn fill_list(
    slot: &mut EngineNodeC,
    is_map: bool,
    n: usize,
    iter: &mut dyn Iterator<Item = (Option<&str>, &CoreNode)>,
    depth: usize,
) -> c_int {
    if n > c_int::MAX as usize {
        reset_node_none(slot);
        return -100;
    }
    // SAFETY: `malloc`'d below and freed by `engine_free_node_contents`.
    unsafe {
        let list = libc::malloc(std::mem::size_of::<EngineNodeList>()) as *mut EngineNodeList;
        if list.is_null() {
            reset_node_none(slot);
            return -100;
        }
        // `calloc`: unfilled tail stays NONE/NULL so a mid-fill OOM frees
        // cleanly via `free_node_contents_inner`.
        let values = if n == 0 {
            std::ptr::null_mut()
        } else {
            libc::calloc(n, std::mem::size_of::<EngineNodeC>()) as *mut EngineNodeC
        };
        if n > 0 && values.is_null() {
            libc::free(list as *mut c_void);
            reset_node_none(slot);
            return -100;
        }
        let keys = if !is_map || n == 0 {
            std::ptr::null_mut()
        } else {
            libc::calloc(n, std::mem::size_of::<*mut c_char>()) as *mut *mut c_char
        };
        if is_map && n > 0 && keys.is_null() {
            if !values.is_null() {
                libc::free(values as *mut c_void);
            }
            libc::free(list as *mut c_void);
            reset_node_none(slot);
            return -100;
        }
        (*list).num = n as c_int;
        (*list)._pad = 0;
        (*list).values = values;
        (*list).keys = keys;
        slot.format = if is_map {
            ENGINE_NODE_MAP
        } else {
            ENGINE_NODE_ARRAY
        };
        slot._pad = 0;
        slot.data = EngineNodeData { list };
        // Fill element by element. Any failure frees the partial tree (tail
        // is still NONE/NULL) and resets to NONE.
        for (i, (key, value)) in iter.enumerate() {
            if let Some(k) = key {
                let kptr = malloc_cstring(k);
                if kptr.is_null() {
                    free_node_contents_inner(slot);
                    reset_node_none(slot);
                    return -100;
                }
                *keys.add(i) = kptr;
            }
            if alloc_node_into(values.add(i), value, depth + 1) != 0 {
                free_node_contents_inner(slot);
                reset_node_none(slot);
                return -100;
            }
        }
    }
    0
}

/// Fill `*dst` from the owned `src`, allocating every string/list with
/// `libc::malloc` (caller frees with `engine_free_node_contents`).
///
/// `*dst` is fully overwritten, never read (safe on caller stack garbage).
/// On OOM returns `-100` with `*dst` reset to NONE (partial allocations are
/// freed inline — the values array is `calloc`'d so unfilled tail elements
/// are NONE/NULL and free cleanly).
pub(crate) fn alloc_node_into(dst: *mut EngineNodeC, src: &CoreNode, depth: usize) -> c_int {
    if depth > engine_core::MAX_NODE_DEPTH {
        return -100;
    }
    // SAFETY: the caller guarantees `dst` is writable.
    let slot = unsafe { &mut *dst };
    match src {
        CoreNode::Null => {
            reset_node_none(slot);
            0
        }
        CoreNode::Flag(b) => {
            slot.format = ENGINE_NODE_FLAG;
            slot._pad = 0;
            slot.data = EngineNodeData {
                flag: if *b { 1 } else { 0 },
            };
            0
        }
        CoreNode::Int64(v) => {
            slot.format = ENGINE_NODE_INT64;
            slot._pad = 0;
            slot.data = EngineNodeData { int64: *v };
            0
        }
        CoreNode::Double(v) => {
            slot.format = ENGINE_NODE_DOUBLE;
            slot._pad = 0;
            slot.data = EngineNodeData { double_: *v };
            0
        }
        CoreNode::String(s) => {
            let ptr = malloc_cstring(s);
            if ptr.is_null() {
                reset_node_none(slot);
                return -100;
            }
            slot.format = ENGINE_NODE_STRING;
            slot._pad = 0;
            slot.data = EngineNodeData { string: ptr };
            0
        }
        CoreNode::Array(items) => {
            let n = items.len();
            fill_list(slot, false, n, &mut items.iter().map(|v| (None, v)), depth)
        }
        CoreNode::Map(pairs) => {
            let n = pairs.len();
            fill_list(
                slot,
                true,
                n,
                &mut pairs.iter().map(|(k, v)| (Some(k.as_str()), v)),
                depth,
            )
        }
    }
}

/// Copy an inbound caller-owned NODE into owned memory (copy-then-use: the
/// library never frees caller memory).
///
/// Returns `-100` on structural errors (null root/strings/lists, `num < 0`,
/// reserved/unknown format 2/6/9/garbage, depth past 64) and `-5` on
/// non-UTF-8 strings (mirrors the `command_argv` non-UTF-8 element code).
/// Recursion aborts at depth 65, so a hostile 10 000-deep tree can never
/// overflow the stack — the bound is enforced *before* recursing deeper.
pub(crate) fn node_c_to_owned(ptr: *const EngineNodeC, depth: usize) -> Result<CoreNode, c_int> {
    if depth > engine_core::MAX_NODE_DEPTH {
        return Err(-100);
    }
    if ptr.is_null() {
        return Err(-100);
    }
    // SAFETY: the caller guarantees a readable node (validated chain from a
    // non-null root the caller owns); only `depth`-bounded recursion follows.
    let node = unsafe { &*ptr };
    match node.format {
        ENGINE_NODE_NONE => Ok(CoreNode::Null),
        // SAFETY: union field matches the discriminant by contract.
        ENGINE_NODE_STRING => {
            let p = unsafe { node.data.string };
            if p.is_null() {
                return Err(-100);
            }
            let s = unsafe { CStr::from_ptr(p) }
                .to_str()
                .map_err(|_| -5)?
                .to_owned();
            Ok(CoreNode::String(s))
        }
        ENGINE_NODE_FLAG => Ok(CoreNode::Flag(unsafe { node.data.flag } != 0)),
        ENGINE_NODE_INT64 => Ok(CoreNode::Int64(unsafe { node.data.int64 })),
        ENGINE_NODE_DOUBLE => Ok(CoreNode::Double(unsafe { node.data.double_ })),
        ENGINE_NODE_ARRAY | ENGINE_NODE_MAP => {
            let is_map = node.format == ENGINE_NODE_MAP;
            let list = unsafe { node.data.list };
            if list.is_null() {
                return Err(-100);
            }
            // SAFETY: validated non-null above; `num`/pointers are read now.
            let (num, values, keys) = unsafe { ((*list).num, (*list).values, (*list).keys) };
            if num < 0 {
                return Err(-100);
            }
            let n = num as usize;
            if n == 0 {
                return Ok(if is_map {
                    CoreNode::Map(Vec::new())
                } else {
                    CoreNode::Array(Vec::new())
                });
            }
            if values.is_null() || (is_map && keys.is_null()) {
                return Err(-100);
            }
            // Incremental push (no giant upfront reserve on hostile `num`).
            let mut items = Vec::new();
            let mut pairs = Vec::new();
            for i in 0..n {
                // SAFETY: caller contract guarantees `n` readable entries.
                let child = unsafe { values.add(i) };
                let owned = node_c_to_owned(child, depth + 1)?;
                if is_map {
                    let kptr = unsafe { *keys.add(i) };
                    if kptr.is_null() {
                        return Err(-100);
                    }
                    let k = unsafe { CStr::from_ptr(kptr) }
                        .to_str()
                        .map_err(|_| -5)?
                        .to_owned();
                    pairs.push((k, owned));
                } else {
                    items.push(owned);
                }
            }
            Ok(if is_map {
                CoreNode::Map(pairs)
            } else {
                CoreNode::Array(items)
            })
        }
        // Reserved 2/6/9 and garbage: never produced, inbound ⇒ error.
        _ => Err(-100),
    }
}

/// Recursively free every string/list reachable from `node` (all
/// `libc::malloc`-allocated by us), then shallow-reset to NONE, keeping the
/// struct (mpv `mpv_free_node_contents`, `client.h:857` parity: `:850-856`
/// NULL-safe, NONE-is-no-op).
///
/// Contract: call ONLY on nodes the library allocated (out-params of
/// `engine_event_to_node` / `engine_command_node` / `engine_command_ret`).
/// Our trees are ≤ 2 levels, so recursion is safe; freeing caller-built or
/// already-freed trees is a caller bug (same caveat as mpv).
fn free_node_contents_inner(node: *mut EngineNodeC) {
    if node.is_null() {
        return;
    }
    // SAFETY: non-null by the check above; contract guarantees a
    // library-allocated tree (or NONE/scalar, handled below).
    let slot = unsafe { &mut *node };
    match slot.format {
        ENGINE_NODE_STRING => {
            let p = unsafe { slot.data.string };
            if !p.is_null() {
                // SAFETY: `p` came from `malloc_cstring`, freed exactly once.
                unsafe {
                    libc::free(p as *mut c_void);
                }
            }
        }
        ENGINE_NODE_ARRAY | ENGINE_NODE_MAP => {
            let is_map = slot.format == ENGINE_NODE_MAP;
            let list = unsafe { slot.data.list };
            if !list.is_null() {
                // SAFETY: `list` came from `alloc_node_into` (`malloc`).
                let (num, values, keys) = unsafe { ((*list).num, (*list).values, (*list).keys) };
                if num > 0 && !values.is_null() {
                    for i in 0..num as usize {
                        if is_map && !keys.is_null() {
                            // SAFETY: `keys[i]` came from `malloc_cstring`.
                            let k = unsafe { *keys.add(i) };
                            if !k.is_null() {
                                unsafe {
                                    libc::free(k as *mut c_void);
                                }
                            }
                        }
                        // SAFETY: `values[i]` is a library-filled node.
                        free_node_contents_inner(unsafe { values.add(i) });
                    }
                    // SAFETY: arrays came from `calloc` (or NULL when `n==0`,
                    // guarded by `num > 0` + null checks above).
                    unsafe {
                        libc::free(values as *mut c_void);
                    }
                }
                if is_map && !keys.is_null() {
                    unsafe {
                        libc::free(keys as *mut c_void);
                    }
                }
                unsafe {
                    libc::free(list as *mut c_void);
                }
            }
        }
        // NONE/FLAG/INT64/DOUBLE/reserved: nothing heap-allocated.
        _ => {}
    }
    reset_node_none(slot);
}

/// Free the data referenced by a NODE the library handed out (mpv
/// `mpv_free_node_contents`, `client.h:857` analog).
///
/// Recursively frees every string/list reachable from `node`, then resets
/// `node.format = ENGINE_NODE_NONE` — a shallow reset that keeps the struct
/// (mpv `:850-856` parity). NULL-safe and NONE-is-no-op. Pair exactly once
/// with each out-node from `engine_event_to_node` / `engine_command_node` /
/// `engine_command_ret`; anything else is a caller bug (double-free /
/// foreign pointer — same contract as `engine_free`).
#[no_mangle]
pub unsafe extern "C" fn engine_free_node_contents(node: *mut EngineNodeC) {
    ffi_guard(std::ptr::null(), (), || {
        free_node_contents_inner(node);
    })
}

/// Resolve a stable `ENGINE_PROPERTY_*` code to its kind (inverse of
/// `PropertyKind::to_c_code`, codes 1–17). `None` for anything else.
fn property_kind_from_code(code: i32) -> Option<PropertyKind> {
    match code {
        1 => Some(PropertyKind::Position),
        2 => Some(PropertyKind::Duration),
        3 => Some(PropertyKind::State),
        4 => Some(PropertyKind::Volume),
        5 => Some(PropertyKind::Speed),
        6 => Some(PropertyKind::Mute),
        7 => Some(PropertyKind::Filename),
        8 => Some(PropertyKind::Path),
        9 => Some(PropertyKind::MediaTitle),
        10 => Some(PropertyKind::Format),
        11 => Some(PropertyKind::VideoCodec),
        12 => Some(PropertyKind::AudioCodec),
        13 => Some(PropertyKind::PlaylistPos),
        14 => Some(PropertyKind::PlaylistCount),
        15 => Some(PropertyKind::ChapterList),
        16 => Some(PropertyKind::TrackList),
        17 => Some(PropertyKind::TrackCount),
        _ => None,
    }
}

/// Build the owned NODE for one C event — the same key layout as core
/// [`engine_core::event_to_node`] (`"event"` + `"id"` plus per-variant
/// payload keys), read off the C struct so synthetic caller-built events
/// convert losslessly:
///
/// * `FILE_LOADED`: `"duration"` (double, null when unknown), plus
///   `"video-streams"` / `"audio-streams"` (int64) from the S6 `file_loaded`
///   member (legacy `duration_seconds` readers share offset 0, unaffected).
/// * `SEEK_DONE`: `"position"` (double).
/// * `WARNING` / `ERROR`: `"message"` (string; NULL pointer ⇒ `""` — synthetic
///   events carry no context storage; lossy read via `to_string_lossy`, never
///   an error).
/// * `PROPERTY_CHANGED`: `"reply-userdata"` (int64), `"name"` (canonical
///   property string), `"value"` (double). Unknown `property_kind` ⇒ `-6`.
/// * `VIDEO_RECONFIG`: `"width"` / `"height"` (int64 pixels, from the S8
///   `video_reconfig` member).
/// * `HOOK`: `"name"` (string hook point), `"hook-id"` (int64 continuation
///   id), `"reply-userdata"` (int64 echo). `"id"` stays the event code (14);
///   NULL `name` (synthetic events) reads as `""`.
/// * `LOG_MESSAGE`: `"prefix"` / `"level"` / `"text"` (strings) plus
///   `"log-level"` (int64 numeric). NULL pointers (synthetic events) read as
///   `""` / 0 — lossy, never an error.
/// * `COMMAND_REPLY` / `SET_PROPERTY_REPLY`: `"reply-userdata"` (int64 echo)
///   + `"error"` (int64 operation status).
/// * `GET_PROPERTY_REPLY`: `"reply-userdata"` (int64), `"name"` (canonical
///   property string), `"value"` (double for DOUBLE/FLAG kinds — FLAG as
///   `0.0`/`1.0`; string for STRING kinds, NULL pointer reading as `""`;
///   NODE kinds never succeed here — the typed channel carries no trees, so
///   the reply holds the async empty-string placeholder + a nonzero error),
///   + `"error"` (int64 read status). Unknown `property_kind` ⇒ `-6`.
/// * `END_OF_FILE` / `SHUTDOWN` / `QUEUE_OVERFLOW` / `NONE` / `START_FILE` /
///   `PLAYBACK_RESTART` / `AUDIO_RECONFIG` / `SEEK_START`: bare (no payload
///   — mpv likewise puts no `data` behind these).
fn c_event_to_node(ev: &EngineEvent) -> Result<CoreNode, c_int> {
    // SAFETY: every union read below matches the discriminant by construction
    // (each arm reads only its own event's member).
    match ev.event_type {
        ENGINE_EVENT_NONE => Ok(CoreNode::map([
            ("event".to_owned(), CoreNode::String("none".to_owned())),
            ("id".to_owned(), CoreNode::Int64(0)),
        ])),
        ENGINE_EVENT_END_OF_FILE => Ok(CoreNode::map([
            (
                "event".to_owned(),
                CoreNode::String("end-of-file".to_owned()),
            ),
            ("id".to_owned(), CoreNode::Int64(1)),
        ])),
        ENGINE_EVENT_SHUTDOWN => Ok(CoreNode::map([
            ("event".to_owned(), CoreNode::String("shutdown".to_owned())),
            ("id".to_owned(), CoreNode::Int64(2)),
        ])),
        ENGINE_EVENT_FILE_LOADED => {
            let fl = unsafe { ev.data.file_loaded };
            let duration = if fl.duration_seconds.is_finite() && fl.duration_seconds >= 0.0 {
                CoreNode::Double(fl.duration_seconds)
            } else {
                CoreNode::Null
            };
            Ok(CoreNode::map([
                (
                    "event".to_owned(),
                    CoreNode::String("file-loaded".to_owned()),
                ),
                ("id".to_owned(), CoreNode::Int64(3)),
                ("duration".to_owned(), duration),
                (
                    "video-streams".to_owned(),
                    CoreNode::Int64(i64::from(fl.video_streams)),
                ),
                (
                    "audio-streams".to_owned(),
                    CoreNode::Int64(i64::from(fl.audio_streams)),
                ),
            ]))
        }
        ENGINE_EVENT_SEEK_DONE => {
            let pos = unsafe { ev.data.seek_position_seconds };
            Ok(CoreNode::map([
                ("event".to_owned(), CoreNode::String("seek-done".to_owned())),
                ("id".to_owned(), CoreNode::Int64(4)),
                ("position".to_owned(), CoreNode::Double(pos)),
            ]))
        }
        ENGINE_EVENT_WARNING | ENGINE_EVENT_ERROR => {
            let (name, id) = if ev.event_type == ENGINE_EVENT_WARNING {
                ("warning", 5)
            } else {
                ("error", 6)
            };
            let p = unsafe { ev.data.message };
            let text = if p.is_null() {
                String::new()
            } else {
                unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned()
            };
            Ok(CoreNode::map([
                ("event".to_owned(), CoreNode::String(name.to_owned())),
                ("id".to_owned(), CoreNode::Int64(id)),
                ("message".to_owned(), CoreNode::String(text)),
            ]))
        }
        ENGINE_EVENT_QUEUE_OVERFLOW => Ok(CoreNode::map([
            (
                "event".to_owned(),
                CoreNode::String("queue-overflow".to_owned()),
            ),
            ("id".to_owned(), CoreNode::Int64(7)),
        ])),
        ENGINE_EVENT_PROPERTY_CHANGED => {
            let pc = unsafe { ev.data.property };
            let Some(kind) = property_kind_from_code(pc.property_kind) else {
                return Err(-6);
            };
            Ok(CoreNode::map([
                (
                    "event".to_owned(),
                    CoreNode::String("property-change".to_owned()),
                ),
                ("id".to_owned(), CoreNode::Int64(8)),
                (
                    "reply-userdata".to_owned(),
                    CoreNode::Int64(pc.property_id as i64),
                ),
                (
                    "name".to_owned(),
                    CoreNode::String(engine_core::node::property_node_name(kind).to_owned()),
                ),
                ("value".to_owned(), CoreNode::Double(pc.property_value)),
            ]))
        }
        ENGINE_EVENT_START_FILE => Ok(CoreNode::map([
            (
                "event".to_owned(),
                CoreNode::String("start-file".to_owned()),
            ),
            ("id".to_owned(), CoreNode::Int64(9)),
        ])),
        ENGINE_EVENT_PLAYBACK_RESTART => Ok(CoreNode::map([
            (
                "event".to_owned(),
                CoreNode::String("playback-restart".to_owned()),
            ),
            ("id".to_owned(), CoreNode::Int64(10)),
        ])),
        ENGINE_EVENT_VIDEO_RECONFIG => {
            let vr = unsafe { ev.data.video_reconfig };
            Ok(CoreNode::map([
                (
                    "event".to_owned(),
                    CoreNode::String("video-reconfig".to_owned()),
                ),
                ("id".to_owned(), CoreNode::Int64(11)),
                ("width".to_owned(), CoreNode::Int64(i64::from(vr.width))),
                ("height".to_owned(), CoreNode::Int64(i64::from(vr.height))),
            ]))
        }
        ENGINE_EVENT_AUDIO_RECONFIG => Ok(CoreNode::map([
            (
                "event".to_owned(),
                CoreNode::String("audio-reconfig".to_owned()),
            ),
            ("id".to_owned(), CoreNode::Int64(12)),
        ])),
        ENGINE_EVENT_SEEK_START => Ok(CoreNode::map([
            (
                "event".to_owned(),
                CoreNode::String("seek-start".to_owned()),
            ),
            ("id".to_owned(), CoreNode::Int64(13)),
        ])),
        ENGINE_EVENT_LOG_MESSAGE => {
            let m = unsafe { ev.data.log_message };
            let cstr = |p: *const c_char| {
                if p.is_null() {
                    String::new()
                } else {
                    unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned()
                }
            };
            Ok(CoreNode::map([
                (
                    "event".to_owned(),
                    CoreNode::String("log-message".to_owned()),
                ),
                ("id".to_owned(), CoreNode::Int64(15)),
                ("prefix".to_owned(), CoreNode::String(cstr(m.prefix))),
                ("level".to_owned(), CoreNode::String(cstr(m.level))),
                ("text".to_owned(), CoreNode::String(cstr(m.text))),
                (
                    "log-level".to_owned(),
                    CoreNode::Int64(i64::from(m.log_level)),
                ),
            ]))
        }
        ENGINE_EVENT_HOOK => {
            let h = unsafe { ev.data.hook };
            let name = if h.name.is_null() {
                String::new()
            } else {
                unsafe { CStr::from_ptr(h.name) }
                    .to_string_lossy()
                    .into_owned()
            };
            Ok(CoreNode::map([
                ("event".to_owned(), CoreNode::String("hook".to_owned())),
                ("id".to_owned(), CoreNode::Int64(14)),
                ("name".to_owned(), CoreNode::String(name)),
                ("hook-id".to_owned(), CoreNode::Int64(h.id as i64)),
                (
                    "reply-userdata".to_owned(),
                    CoreNode::Int64(h.reply_userdata as i64),
                ),
            ]))
        }
        ENGINE_EVENT_COMMAND_REPLY | ENGINE_EVENT_SET_PROPERTY_REPLY => {
            let r = unsafe { ev.data.async_reply };
            let (name, id) = if ev.event_type == ENGINE_EVENT_COMMAND_REPLY {
                ("command-reply", 16)
            } else {
                ("set-property-reply", 17)
            };
            Ok(CoreNode::map([
                ("event".to_owned(), CoreNode::String(name.to_owned())),
                ("id".to_owned(), CoreNode::Int64(id)),
                (
                    "reply-userdata".to_owned(),
                    CoreNode::Int64(r.reply_userdata as i64),
                ),
                ("error".to_owned(), CoreNode::Int64(i64::from(r.error))),
            ]))
        }
        ENGINE_EVENT_GET_PROPERTY_REPLY => {
            let r = unsafe { ev.data.get_property_reply };
            let Some(kind) = property_kind_from_code(r.property_kind) else {
                return Err(-6);
            };
            let value = if r.value_string.is_null() {
                CoreNode::Double(r.value_double)
            } else {
                CoreNode::String(
                    unsafe { CStr::from_ptr(r.value_string) }
                        .to_string_lossy()
                        .into_owned(),
                )
            };
            Ok(CoreNode::map([
                (
                    "event".to_owned(),
                    CoreNode::String("get-property-reply".to_owned()),
                ),
                ("id".to_owned(), CoreNode::Int64(18)),
                (
                    "reply-userdata".to_owned(),
                    CoreNode::Int64(r.reply_userdata as i64),
                ),
                (
                    "name".to_owned(),
                    CoreNode::String(engine_core::node::property_node_name(kind).to_owned()),
                ),
                ("value".to_owned(), value),
                ("error".to_owned(), CoreNode::Int64(i64::from(r.error))),
            ]))
        }
        // Unknown event codes (future S8 ids read by an old caller, garbage):
        // mirror the unknown-property `-6`, not a generic `-100`.
        _ => Err(-6),
    }
}

/// Serialise one event into a NODE map (mpv `mpv_event_to_node`,
/// `client.h:1655` analog).
///
/// `*dst` is fully overwritten (never read) with `libc::malloc`'d allocations
/// in the [`c_event_to_node`] key layout; release with
/// `engine_free_node_contents`. `src` is not modified (mpv's "not const due
/// to prejudice" is not repeated — ours is `*const`). Must handle all 18
/// current events (VM-doable test matrix: one NODE per event variant, plus
/// the S6 `file_loaded`/`message`, S8 `video_reconfig`, S9 `hook`, S12a
/// `log_message`, and S10 `async_reply`/`get_property_reply` members for
/// lossless payloads).
///
/// Returns 0 on success, or a negative error code: `-100` on null `dst`/`src`
/// or OOM, `-6` on unknown `event_type` / unknown `property_kind`. On error
/// `*dst` is reset to an empty (`NONE`) node (mpv: "may be left as an empty
/// node").
///
/// mpv reference: `mpv_event_to_node`, `client.h:1606-1638` (+ impl
/// `player/client.c:1951`).
#[no_mangle]
pub unsafe extern "C" fn engine_event_to_node(
    dst: *mut EngineNodeC,
    src: *const EngineEvent,
) -> c_int {
    ffi_guard(std::ptr::null(), -100, || {
        if dst.is_null() || src.is_null() {
            return -100;
        }
        // SAFETY: both pointers null-checked above; `src` is only read.
        let ev = unsafe { &*src };
        let owned = match c_event_to_node(ev) {
            Ok(n) => n,
            Err(code) => {
                let slot = unsafe { &mut *dst };
                reset_node_none(slot);
                return code;
            }
        };
        alloc_node_into(dst, &owned, 0)
    })
}

/// Convert a scalar NODE into a command argv token (mpv per-command format
/// compatibility, scoped to what our command table parses): `String` as-is,
/// `Flag` → `"1"`/`"0"`, `Int64` → decimal, `Double` → [`stringify_double`].
/// `Null`/containers are not argv tokens (mpv would route them per-command;
/// our table takes strings) ⇒ `-100`.
fn node_scalar_to_arg(node: &CoreNode) -> Result<String, c_int> {
    match node {
        CoreNode::String(s) => Ok(s.clone()),
        CoreNode::Flag(b) => Ok(if *b { "1" } else { "0" }.to_owned()),
        CoreNode::Int64(v) => Ok(v.to_string()),
        CoreNode::Double(v) => Ok(stringify_double(*v)),
        CoreNode::Null | CoreNode::Array(_) | CoreNode::Map(_) => Err(-100),
    }
}

/// Map a [`node_c_to_owned`] failure to a reportable error (shared by
/// `engine_command_node` and `engine_command_node_async`, S10): structural
/// errors ⇒ `Other` (`-100`); non-UTF-8 strings ⇒ `InvalidState` (`-5`,
/// mirroring the `command_argv` non-UTF-8 element code).
pub(crate) fn node_read_error(code: c_int) -> EngineError {
    if code == -5 {
        EngineError::InvalidState("node string is not valid UTF-8".into())
    } else {
        EngineError::Other(anyhow::anyhow!("invalid node args"))
    }
}

/// Reduce an owned command NODE to argv tokens (no FFI, no execution).
///
/// Shared by `engine_command_node` (sync) and `engine_command_node_async`
/// (S10 issue-time validation): `NODE_ARRAY` ⇒ positional argv (each element
/// scalar-stringified via [`node_scalar_to_arg`]; empty array ⇒ `Other`);
/// `NODE_MAP` ⇒ `_name`/`name` string + absent-or-empty `_flags`, nothing
/// else (the mpv `:948` named-arg caveat — most commands take positional
/// arrays); anything else ⇒ `Other`. Non-scalar array elements,
/// missing/non-string `_name`, non-array `_flags` ⇒ `Other` (`-100`);
/// non-empty `_flags` / extra keys ⇒ `NotFound` (`-6`).
pub(crate) fn command_node_argv(owned: &CoreNode) -> Result<Vec<String>, EngineError> {
    match owned {
        CoreNode::Array(items) => {
            if items.is_empty() {
                return Err(EngineError::Other(anyhow::anyhow!("empty node array")));
            }
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                match node_scalar_to_arg(item) {
                    Ok(s) => out.push(s),
                    Err(_) => {
                        return Err(EngineError::Other(anyhow::anyhow!(
                            "command array takes scalar args only"
                        )));
                    }
                }
            }
            Ok(out)
        }
        CoreNode::Map(_) => {
            let name_node = owned.find("_name").or_else(|| owned.find("name"));
            let Some(name_node) = name_node else {
                return Err(EngineError::Other(anyhow::anyhow!(
                    "node map needs \"_name\" (or \"name\")"
                )));
            };
            let CoreNode::String(name) = name_node else {
                return Err(EngineError::Other(anyhow::anyhow!(
                    "\"_name\" must be a string"
                )));
            };
            if let Some(flags) = owned.find("_flags") {
                let CoreNode::Array(flags) = flags else {
                    return Err(EngineError::Other(anyhow::anyhow!(
                        "\"_flags\" must be an array"
                    )));
                };
                if !flags.is_empty() {
                    return Err(EngineError::NotFound("command prefixes unsupported".into()));
                }
            }
            if let CoreNode::Map(pairs) = owned {
                if pairs
                    .iter()
                    .any(|(k, _)| k != "_name" && k != "name" && k != "_flags")
                {
                    return Err(EngineError::NotFound(
                        "named command args unsupported (use positional arrays)".into(),
                    ));
                }
            }
            Ok(vec![name.clone()])
        }
        _ => Err(EngineError::Other(anyhow::anyhow!(
            "command node must be an array or map"
        ))),
    }
}

/// Fill `*result` (non-null) with an empty MAP node via the S5 allocator.
///
/// Result payloads in 0.8: none yet — commands return status only, so the NODE
/// result is an empty map until a result-bearing command exists (documented,
/// no invented payloads). Callers free with `engine_free_node_contents`
/// (even the empty map: its list struct is `malloc`'d). OOM ⇒ `-100` (the
/// command already executed — no rollback; documented).
fn fill_empty_map(result: *mut EngineNodeC) -> c_int {
    // SAFETY: `malloc`'d here, freed by `engine_free_node_contents`.
    unsafe {
        let list = libc::malloc(std::mem::size_of::<EngineNodeList>()) as *mut EngineNodeList;
        if list.is_null() {
            return -100;
        }
        (*list).num = 0;
        (*list)._pad = 0;
        (*list).values = std::ptr::null_mut();
        (*list).keys = std::ptr::null_mut();
        let slot = &mut *result;
        slot.format = ENGINE_NODE_MAP;
        slot._pad = 0;
        slot.data = EngineNodeData { list };
    }
    0
}

/// Execute a command from a NODE (mpv `mpv_command_node`, `client.h:948`
/// analog).
///
/// * `NODE_ARRAY` ⇒ positional argv: each element stringifies via
///   [`node_scalar_to_arg`], then follows the S3 join path into the
///   `engine_command` internals (never re-enters the extern). Empty array ⇒
///   `-100` (mirrors `argc <= 0`).
/// * `NODE_MAP` ⇒ named args **only where the command table supports them**
///   (mpv `:948` named-arg caveat verbatim — most commands take positional
///   arrays, and ours currently take none): requires `"_name"` (else `"name"`
///   fallback) holding the command string; the optional `"_flags"` array must
///   be absent or empty (prefixes unsupported); any other key ⇒ `-6`. A
///   bare `{_name}` map therefore runs zero-arg commands (`playlist-next`,
///   `stop`, …).
///
/// `result` is optional (NULL ⇒ ignored, like mpv); on success a non-NULL
/// `*result` receives an empty MAP (see [`fill_empty_map`]); on error it is
/// left untouched (mpv: "not set on error").
///
/// Returns 0 on success, or a negative error code: `-100` on null ctx/args,
/// reserved formats 2/6/9, over-deep nesting, null members, `num < 0`,
/// missing/non-string `_name`, non-array `_flags`, non-scalar array elements
/// (plus whatever the command itself returns); `-5` on non-UTF-8 strings;
/// `-6` on unknown commands / named args / non-empty `_flags` / unknown event
/// payloads surfaced through commands.
///
/// Inbound NODEs are copied-then-used with [`node_c_to_owned`] (depth-checked
/// at 64 first); caller memory is never freed.
///
/// mpv reference: `mpv_command_node`, `client.h:920-948`.
#[no_mangle]
pub unsafe extern "C" fn engine_command_node(
    ctx: *mut EngineCtx,
    args: *const EngineNodeC,
    result: *mut EngineNodeC,
) -> c_int {
    ffi_guard(ctx as *const EngineCtx, -100, || {
        let Some(ctx) = (unsafe { ctx.as_mut() }) else {
            return -100;
        };
        if args.is_null() {
            let e = EngineError::Other(anyhow::anyhow!("null node args"));
            ctx.set_error(&e);
            return e.c_code();
        }
        let owned = match node_c_to_owned(args, 0) {
            Ok(n) => n,
            Err(code) => {
                let e = node_read_error(code);
                ctx.set_error(&e);
                return e.c_code();
            }
        };
        let argv: Vec<String> = match command_node_argv(&owned) {
            Ok(argv) => argv,
            Err(e) => {
                let code = e.c_code();
                ctx.set_error(&e);
                return code;
            }
        };
        let refs: Vec<&str> = argv.iter().map(String::as_str).collect();
        let rc = ctx.command_argv(&refs);
        if rc != 0 || result.is_null() {
            return rc;
        }
        let fill = fill_empty_map(result);
        if fill != 0 {
            let e = EngineError::Other(anyhow::anyhow!("out of memory for result node"));
            ctx.set_error(&e);
            return e.c_code();
        }
        rc
    })
}

/// Execute a command from argv and return a result NODE (mpv `mpv_command_ret`,
/// `client.h:964` analog).
///
/// `argv[0..argc]` follows the S3 join path into the `engine_command`
/// internals (same codes as `engine_command_argv`: null ctx/argv, `argc <= 0`,
/// null element ⇒ `-100`; non-UTF-8 ⇒ `-5`). `result` is optional (NULL ⇒
/// ignored); on success a non-NULL `*result` receives an empty MAP (see
/// [`fill_empty_map`] — no result-bearing commands exist yet); on error it is
/// left untouched.
///
/// mpv reference: `mpv_command_ret`, `client.h:964` (NULL-terminated `args`;
/// ours takes explicit `argc` like `engine_command_argv`).
#[no_mangle]
pub unsafe extern "C" fn engine_command_ret(
    ctx: *mut EngineCtx,
    argv: *const *const c_char,
    argc: c_int,
    result: *mut EngineNodeC,
) -> c_int {
    ffi_guard(ctx as *const EngineCtx, -100, || {
        let Some(ctx) = (unsafe { ctx.as_mut() }) else {
            return -100;
        };
        let args = match read_c_argv(argv, argc) {
            Ok(args) => args,
            Err(e) => {
                let code = e.c_code();
                ctx.set_error(&e);
                return code;
            }
        };
        let refs: Vec<&str> = args.iter().map(String::as_str).collect();
        let rc = ctx.command_argv(&refs);
        if rc != 0 || result.is_null() {
            return rc;
        }
        let fill = fill_empty_map(result);
        if fill != 0 {
            let e = EngineError::Other(anyhow::anyhow!("out of memory for result node"));
            ctx.set_error(&e);
            return e.c_code();
        }
        rc
    })
}
