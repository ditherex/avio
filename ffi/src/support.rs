use std::ffi::CString;
use std::os::raw::c_char;

use once_cell::sync::Lazy;
use parking_lot::Mutex;

use crate::context::EngineCtx;

// ── ABI 0.6 string helpers ───────────────────────────────────────────────────

/// Decimal stringify for double-typed properties (mpv `M_PROPERTY_GET_STRING`
/// analog). Integral values render without a fraction (`75`, not `75.000`);
/// the rest use Rust's shortest round-trip (`5.5`). Exact mpv `%.3f`
/// time-pos parity is deferred to the hardware-gated steps (plan 12 §2.8).
pub(crate) fn stringify_double(v: f64) -> String {
    if v.is_finite() && v.fract() == 0.0 && v.abs() < 9e15 {
        format!("{}", v as i64)
    } else {
        format!("{v}")
    }
}

/// Display time as `H:MM:SS` (mpv `mp_format_time(time, false)` —
/// `common/common.c:92-94` via `pretty_print_time`, `options/m_option.c:2905`).
/// Hours are unpadded past 2 digits (`%02lld` prints the full value, so a
/// 100 h file renders `100:00:00`); minutes/seconds are zero-padded; negatives
/// carry a leading `-` (mpv `sign` handling); non-finite input renders
/// `"unknown"` (mpv `MP_NOPTS_VALUE` → `"unknown"`).
pub(crate) fn format_osd_time(seconds: f64) -> String {
    if !seconds.is_finite() {
        return "unknown".to_owned();
    }
    let sign = if seconds < 0.0 { "-" } else { "" };
    // mpv truncates toward zero (`long long itime = time`); fractions are
    // dropped for the no-fractions form (5.9 s → `00:00:05`, not `:06`).
    let itime = seconds.abs() as i64;
    let h = itime / 3600;
    let m = (itime % 3600) / 60;
    let s = itime % 60;
    format!("{sign}{h:02}:{m:02}:{s:02}")
}

/// Display a speed multiplier with mpv `pretty_print_double` semantics
/// (`%.4f`, trailing zeros + dot trimmed — `common/common.c`
/// `mp_format_double(precision 4, trim)`).
pub(crate) fn format_osd_speed(v: f64) -> String {
    let s = format!("{v:.4}");
    s.trim_end_matches('0').trim_end_matches('.').to_owned()
}

/// Parse a flag string (mpv `mp_parse_yes_no`, `options/m_option.c`):
/// `yes/no/true/false/1/0`, ASCII case-insensitive, surrounding whitespace
/// ignored. `None` on any other input.
pub(crate) fn parse_flag(s: &str) -> Option<bool> {
    match s.trim().to_ascii_lowercase().as_str() {
        "yes" | "true" | "1" => Some(true),
        "no" | "false" | "0" => Some(false),
        _ => None,
    }
}

/// Allocate a NUL-terminated copy of `s` with `libc::malloc` (mpv
/// `mpv_get_property_string` contract: the caller frees it with
/// `engine_free`). Returns null on OOM. Never Rust-allocates across the ABI
/// (`CString::into_raw` would pair the wrong allocator with `free`).
/// Redact a path/URL for log text (S12b security rule, applied to the
/// S12a producers early): plain file paths pass through untouched; anything
/// with a `scheme://` shape reduces to `scheme://host` — no userinfo, no
/// path/query/fragment (credentials live in exactly those parts). The port,
/// when present, survives as part of the host.
pub(crate) fn redact_url(path: &str) -> String {
    let Some(sep) = path.find("://") else {
        return path.to_owned();
    };
    let (scheme, rest) = path.split_at(sep);
    let after = &rest[3..];
    let host_end = after.find(['/', '?', '#']).unwrap_or(after.len());
    let authority = &after[..host_end];
    let host = authority.rsplit('@').next().unwrap_or(authority);
    format!("{scheme}://{host}")
}

pub(crate) fn malloc_cstring(s: &str) -> *mut c_char {
    let bytes = s.as_bytes();
    // SAFETY: `bytes.len() + 1` bytes are malloc'd and fully initialised
    // (payload + NUL) before the pointer escapes.
    unsafe {
        let ptr = libc::malloc(bytes.len() + 1) as *mut u8;
        if ptr.is_null() {
            return std::ptr::null_mut();
        }
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr, bytes.len());
        *ptr.add(bytes.len()) = 0;
        ptr as *mut c_char
    }
}

// Creation-time failure text backing `engine_last_error(NULL)`.
//
// `engine_create` promises a diagnostic on NULL return but there is no ctx
// to hang it on, so failures store their message here. Read by the NULL arm
// of `engine_last_error`; overwritten by the next failed create.
//
// NOTE: plain `//` (not `///`) on purpose — cbindgen attaches trailing doc
// blocks of non-exported submodule items to the next exported function,
// which would rewrite `engine.h`. See unit-2 log.
pub(crate) static CREATE_ERROR: Lazy<Mutex<Option<CString>>> = Lazy::new(|| Mutex::new(None));

// ── FFI panic contract ───────────────────────────────────────────────────────
// Since Rust 1.81 a panic that escapes an `extern "C"` frame aborts the host,
// so every extern fn below runs its body inside [`ffi_guard`]. A caught panic
// maps to the fn's documented error fallback plus a diagnostic readable via
// `engine_last_error` (or `engine_last_error(NULL)` when no ctx exists, e.g.
// `engine_create`). Never set `panic = "abort"`: abort would void this
// contract (review finding TODO NEXT-1).

/// Diagnostic recorded when a panic reaches the FFI boundary.
const FFI_PANIC_MSG: &str = "internal engine fault aborted the call";

/// Run an extern-fn body with panics caught at the boundary. `ctx` reports
/// the fault (`engine_last_error`); null `ctx` reports through
/// `engine_last_error(NULL)` instead. Returns `fallback` after a panic.
pub(crate) fn ffi_guard<R>(ctx: *const EngineCtx, fallback: R, body: impl FnOnce() -> R) -> R {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(body)) {
        Ok(v) => v,
        Err(_) => {
            let msg = CString::new(FFI_PANIC_MSG).unwrap_or_default();
            if ctx.is_null() {
                *CREATE_ERROR.lock() = Some(msg);
            } else {
                // SAFETY: `ctx` is non-null; the caller upholds the live-ctx
                // contract, and only the message slot is touched.
                if let Some(c) = unsafe { ctx.as_ref() } {
                    *c.last_error.lock() = Some(msg);
                }
            }
            fallback
        }
    }
}
