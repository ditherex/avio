use std::ffi::CStr;
use std::os::raw::{c_char, c_int, c_void};

use engine_core::{EngineError, PropertyFormat, PropertyKind};

use crate::context::EngineCtx;
use crate::format_to_c;
use crate::node::alloc_node_into;
use crate::support::{ffi_guard, malloc_cstring};
use crate::EngineNodeC;

// ── Typed property values (ABI 0.6) ──────────────────────────────────────────

/// Declared value type of a property (mpv's `mpv_get_property` format
/// negotiation / `M_PROPERTY_GET_TYPE` analog).
///
/// Returns an `ENGINE_FORMAT_*` discriminant (non-negative), or a negative
/// error code: `-1` when `name` is null, non-UTF-8, or unknown; `-100` on
/// null ctx. Never panics across FFI.
///
/// The return type is `int`, not `engine_format_t`, so the `-1`/`-100`
/// sentinels stay sound (constructing an out-of-range C enum on the Rust
/// side would be UB — the same reason `engine_state` returns `int`).
/// C consumers compare non-negative results against `ENGINE_FORMAT_*`.
#[no_mangle]
pub unsafe extern "C" fn engine_get_property_format(
    ctx: *const EngineCtx,
    property_name: *const c_char,
) -> c_int {
    ffi_guard(ctx, -100, || {
        if ctx.is_null() {
            return -100;
        }
        if property_name.is_null() {
            return -1;
        }
        let name = match unsafe { CStr::from_ptr(property_name) }.to_str() {
            Ok(n) => n,
            Err(_) => return -1,
        };
        match PropertyKind::from_name(name) {
            Some(kind) => format_to_c(kind.format()) as c_int,
            None => -1,
        }
    })
}

/// String value of any property (mpv `mpv_get_property_string`,
/// `player/client.c:1493` analog).
///
/// DOUBLE → decimal, FLAG → `"yes"`/`"no"`, STRING → passthrough. NODE-typed
/// properties (`chapter-list`/`track-list`) have no string image — like mpv's
/// per-format read rules, each channel reads its own family: they report
/// `-5` here, directing to `engine_get_property_node` (their entry count is
/// available on the double channel as `track-count` / the list counts).
/// On success writes a `libc::malloc`'d NUL-terminated string to `*out`; the
/// caller must free it with `engine_free()`.
///
/// Returns 0 on success, or a negative error code:
///   -5  ENGINE_ERR_INVALID_STATE  (null/unparseable name, null out, no file
///                                  loaded for file-backed properties, or a
///                                  NODE-typed property read as string)
///   -6  ENGINE_ERR_NOT_FOUND      (unknown property name)
/// -100  null ctx, or OOM
#[no_mangle]
pub unsafe extern "C" fn engine_get_property_string(
    ctx: *const EngineCtx,
    property_name: *const c_char,
    out: *mut *mut c_char,
) -> c_int {
    ffi_guard(ctx, -100, || {
        let Some(ctx) = (unsafe { ctx.as_ref() }) else {
            return -100;
        };
        if property_name.is_null() || out.is_null() {
            let e = EngineError::InvalidState("null property name or out pointer".into());
            ctx.set_error(&e);
            return e.c_code();
        }
        let name = match unsafe { CStr::from_ptr(property_name) }.to_str() {
            Ok(n) => n,
            Err(_) => {
                let e = EngineError::InvalidState("property name not UTF-8".into());
                ctx.set_error(&e);
                return e.c_code();
            }
        };
        let Some(value) = ctx.property_string(name) else {
            let e = match PropertyKind::from_name(name) {
                None => EngineError::NotFound(format!("unknown property '{name}'")),
                Some(kind) if kind.format() == PropertyFormat::Node => {
                    EngineError::InvalidState(format!(
                        "property '{name}' is NODE-typed (read it with engine_get_property_node)"
                    ))
                }
                Some(_) => EngineError::InvalidState(format!(
                    "property '{name}' unavailable (no file loaded)"
                )),
            };
            ctx.set_error(&e);
            return e.c_code();
        };
        let ptr = malloc_cstring(&value);
        if ptr.is_null() {
            let e =
                EngineError::Other(anyhow::anyhow!("out of memory duplicating property string"));
            ctx.set_error(&e);
            return e.c_code();
        }
        // SAFETY: `out` was null-checked above; storing the malloc'd pointer.
        unsafe {
            *out = ptr;
        }
        0
    })
}

/// Display-prettified string value of any property (mpv
/// `mpv_get_property_osd_string`, `client.h:1159` analog — the S8
/// `ENGINE_FORMAT_OSD_STRING` producer).
///
/// Same `libc::malloc` out-contract as `engine_get_property_string` (caller
/// frees with `engine_free`). Display rules (the §4 Q2 ground truth, read off
/// mpv behaviour + source, not headers):
///
/// * OSD strings go through `M_PROPERTY_PRINT`, which falls back to the
///   option type's `pretty_print` when the property has no PRINT override
///   (`options/m_property.c:146-154`). Time properties therefore render via
///   `pretty_print_time` = `mp_format_time(t, false)` = `%H:%M:%S` with no
///   fractions (`common/common.c:92`, `options/m_option.c:2905`) — e.g. 5.5 s
///   → `"00:00:05"`, 65.5 s → `"00:01:05"`. (Raw `GET_STRING` would give
///   `%f`, e.g. `"5.500000"` — that is *not* what this returns.)
/// * `volume` honours its PRINT override: `"%.f"` (`player/command.c:1760`,
///   e.g. 75.5 → `"76"`). The `%` glyph in mpv's OSD comes from the display
///   *template* (`"Volume: ${?volume:${volume}% …}"`, `command.c:5099`), not
///   the property string — so neither does ours.
/// * `speed` (no override) renders via `pretty_print_double`: `%.4f` trimmed
///   (`"2"`, `"1.5"`, `"1.2346"`).
/// * Flags render `"yes"`/`"no"`; `state` renders its lowercase name
///   (`"playing"`, …); strings pass through; `playlist-pos`/`count` render as
///   integers.
/// * Unavailable values (no file for position/duration, unknown duration,
///   absent string backing, NODE-typed properties — read those with
///   `engine_get_property_node`) are errors (`-5`), like mpv's
///   `M_PROPERTY_UNAVAILABLE` — never fabricated stamps.
///
/// Returns 0 on success, or a negative error code:
///   -5  ENGINE_ERR_INVALID_STATE  (null/unparseable name, null out,
///                                  unavailable value, or a NODE-typed
///                                  property read as OSD string)
///   -6  ENGINE_ERR_NOT_FOUND      (unknown property name)
/// -100  null ctx, or OOM
#[no_mangle]
pub unsafe extern "C" fn engine_get_property_osd_string(
    ctx: *const EngineCtx,
    property_name: *const c_char,
    out: *mut *mut c_char,
) -> c_int {
    ffi_guard(ctx, -100, || {
        let Some(ctx) = (unsafe { ctx.as_ref() }) else {
            return -100;
        };
        if property_name.is_null() || out.is_null() {
            let e = EngineError::InvalidState("null property name or out pointer".into());
            ctx.set_error(&e);
            return e.c_code();
        }
        let name = match unsafe { CStr::from_ptr(property_name) }.to_str() {
            Ok(n) => n,
            Err(_) => {
                let e = EngineError::InvalidState("property name not UTF-8".into());
                ctx.set_error(&e);
                return e.c_code();
            }
        };
        let Some(value) = ctx.property_osd_string(name) else {
            let e = match PropertyKind::from_name(name) {
                None => EngineError::NotFound(format!("unknown property '{name}'")),
                Some(kind) if kind.format() == PropertyFormat::Node => {
                    EngineError::InvalidState(format!(
                        "property '{name}' is NODE-typed (read it with engine_get_property_node)"
                    ))
                }
                Some(_) => EngineError::InvalidState(format!(
                    "property '{name}' unavailable (no file loaded)"
                )),
            };
            ctx.set_error(&e);
            return e.c_code();
        };
        let ptr = malloc_cstring(&value);
        if ptr.is_null() {
            let e = EngineError::Other(anyhow::anyhow!("out of memory duplicating OSD string"));
            ctx.set_error(&e);
            return e.c_code();
        }
        // SAFETY: `out` was null-checked above; storing the malloc'd pointer.
        unsafe {
            *out = ptr;
        }
        0
    })
}

/// NODE value of any property (mpv `mpv_get_property` with `MPV_FORMAT_NODE`,
/// `client.h:1134` analog — the read side of the S5/S6 NODE contract).
///
/// Every property is node-readable: scalars map through their natural image
/// (`Double`→`DOUBLE`, `Flag`→`FLAG`, `String`→`STRING`) and
/// `chapter-list`/`track-list` produce their array-of-maps
/// (`chapters_to_node` / `tracks_to_node` key layouts); no file loaded ⇒
/// empty arrays (mpv returns empty lists when idle). `track-count` reads as
/// its `DOUBLE` scalar.
///
/// `*out` is fully overwritten (never read — safe on caller stack garbage)
/// with `libc::malloc`'d allocations; release with
/// `engine_free_node_contents` (the S6 uniform rule — the 0.6
/// `engine_get_property_string` precedent, `ffi/src/lib.rs:malloc_cstring`).
/// On error `*out` is reset to `NONE` (mpv: "may be left as an empty node").
/// Do not call from inside the S7 wakeup C callback (no ABI calls there).
///
/// Returns 0 on success, or a negative error code:
///   -5  ENGINE_ERR_INVALID_STATE  (null/unparseable name, null out, or no
///                                  file loaded for file-backed scalars)
///   -6  ENGINE_ERR_NOT_FOUND      (unknown property name)
/// -100  null ctx, or OOM
#[no_mangle]
pub unsafe extern "C" fn engine_get_property_node(
    ctx: *const EngineCtx,
    property_name: *const c_char,
    out: *mut EngineNodeC,
) -> c_int {
    ffi_guard(ctx, -100, || {
        let Some(ctx) = (unsafe { ctx.as_ref() }) else {
            return -100;
        };
        if property_name.is_null() || out.is_null() {
            let e = EngineError::InvalidState("null property name or out pointer".into());
            ctx.set_error(&e);
            return e.c_code();
        }
        let name = match unsafe { CStr::from_ptr(property_name) }.to_str() {
            Ok(n) => n,
            Err(_) => {
                let e = EngineError::InvalidState("property name not UTF-8".into());
                ctx.set_error(&e);
                return e.c_code();
            }
        };
        // Snapshot first (owned tree, cloned off calling-thread-owned state —
        // one threading model, no new threads), then malloc-fill the out-node.
        let Some(node) = ctx.property_node(name) else {
            let e = if PropertyKind::from_name(name).is_none() {
                EngineError::NotFound(format!("unknown property '{name}'"))
            } else {
                EngineError::InvalidState(format!("property '{name}' unavailable (no file loaded)"))
            };
            ctx.set_error(&e);
            return e.c_code();
        };
        // SAFETY: `out` was null-checked above; `alloc_node_into` overwrites
        // without reading and resets to NONE on OOM.
        alloc_node_into(out, &node, 0)
    })
}

/// Parse `value` per the property's format and set it (mpv
/// `mpv_set_property_string`, `client.c:1345` analog).
///
/// DOUBLE props parse `f64` (ranges enforced as in `engine_set_property`);
/// FLAG props accept `yes/no/true/false/1/0`; STRING and NODE props pass
/// through (all string properties and both list properties are read-only →
/// `-6`). `"pause"` accepts flag strings as an alias for play/pause.
///
/// Returns 0 on success, or a negative error code:
///   -5  ENGINE_ERR_INVALID_STATE  (unparseable value, or null name/value)
///   -6  ENGINE_ERR_NOT_FOUND      (unknown or read-only property)
/// -100  null ctx (or out-of-range numeric, via `engine_set_property`)
#[no_mangle]
pub unsafe extern "C" fn engine_set_property_string(
    ctx: *mut EngineCtx,
    property_name: *const c_char,
    value: *const c_char,
) -> c_int {
    ffi_guard(ctx as *const EngineCtx, -100, || {
        let Some(ctx) = (unsafe { ctx.as_mut() }) else {
            return -100;
        };
        if property_name.is_null() || value.is_null() {
            let e = EngineError::InvalidState("null property name or value".into());
            ctx.set_error(&e);
            return e.c_code();
        }
        let name = match unsafe { CStr::from_ptr(property_name) }.to_str() {
            Ok(n) => n.to_owned(),
            Err(_) => {
                let e = EngineError::InvalidState("property name not UTF-8".into());
                ctx.set_error(&e);
                return e.c_code();
            }
        };
        let val = match unsafe { CStr::from_ptr(value) }.to_str() {
            Ok(v) => v.to_owned(),
            Err(_) => {
                let e = EngineError::InvalidState("property value not UTF-8".into());
                ctx.set_error(&e);
                return e.c_code();
            }
        };
        ctx.set_property_str(&name, &val)
    })
}

/// Free memory returned by the ABI — the strings from
/// `engine_get_property_string` (mpv `mpv_free`, `client.c:2128` analog).
/// A null pointer is a no-op. Must pair exactly once with each returned
/// string; anything else is a caller bug (double-free / foreign pointer).
#[no_mangle]
pub unsafe extern "C" fn engine_free(ptr: *mut c_void) {
    ffi_guard(std::ptr::null(), (), || {
        if ptr.is_null() {
            return;
        }
        // SAFETY: `ptr` came from `malloc_cstring` (`libc::malloc`) and, by
        // contract, is freed exactly once here.
        unsafe {
            libc::free(ptr);
        }
    })
}
