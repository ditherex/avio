use std::ffi::CStr;
use std::os::raw::{c_char, c_int};

use engine_core::EngineError;

use crate::context::EngineCtx;
use crate::support::{ffi_guard, malloc_cstring};

// ── Playlist (ABI 0.7) ───────────────────────────────────────────────────────

/// Append `path` to the play queue (mpv `loadfile … append`).
///
/// Never interrupts playback. Returns the new entry's index (>= 0), or a
/// negative error code: `-100` on null ctx / null path, `-5` on non-UTF-8 or
/// empty path (an entry that can never open is queue poison — rejected here).
#[no_mangle]
pub unsafe extern "C" fn engine_playlist_append(ctx: *mut EngineCtx, path: *const c_char) -> c_int {
    ffi_guard(ctx as *const EngineCtx, -100, || {
        let Some(ctx) = (unsafe { ctx.as_mut() }) else {
            return -100;
        };
        if path.is_null() {
            let e = EngineError::Other(anyhow::anyhow!("null path"));
            ctx.set_error(&e);
            return e.c_code();
        }
        let path = match unsafe { CStr::from_ptr(path) }.to_str() {
            Ok(p) => p,
            Err(_) => {
                let err = EngineError::InvalidState("path is not valid UTF-8".into());
                ctx.set_error(&err);
                return err.c_code();
            }
        };
        if path.is_empty() {
            let err = EngineError::InvalidState("cannot append an empty path".into());
            ctx.set_error(&err);
            return err.c_code();
        }
        let idx = ctx.playlist.append(path.to_owned());
        ctx.flush_properties();
        idx as c_int
    })
}

/// Load + auto-play the next entry relative to the current position
/// (mpv `playlist-next`).
///
/// From an empty queue: `-6` (`NotFound`, "playlist is empty"). Already at
/// the last entry: `-5` (`InvalidState`, "already at last playlist entry") —
/// the two cases need different consumer recovery, so they get different
/// codes. On success returns 0; when the target fails to open, returns the
/// `load_path` code and the queue position has still moved (recovery is
/// `prev`, not retry).
#[no_mangle]
pub unsafe extern "C" fn engine_playlist_next(ctx: *mut EngineCtx) -> c_int {
    ffi_guard(ctx as *const EngineCtx, -100, || {
        let Some(ctx) = (unsafe { ctx.as_mut() }) else {
            return -100;
        };
        ctx.playlist_next_internal()
    })
}

/// Load + auto-play the previous entry relative to the current position
/// (mpv `playlist-prev`). Error codes mirror [`engine_playlist_next`].
#[no_mangle]
pub unsafe extern "C" fn engine_playlist_prev(ctx: *mut EngineCtx) -> c_int {
    ffi_guard(ctx as *const EngineCtx, -100, || {
        let Some(ctx) = (unsafe { ctx.as_mut() }) else {
            return -100;
        };
        ctx.playlist_prev_internal()
    })
}

/// Stop playback, drop the session, empty the queue (mpv `playlist-clear`).
///
/// Always returns 0 — even with no session and an empty queue (idempotent).
/// Observed `playlist-pos`/`playlist-count` flush to `-1`/`0`.
#[no_mangle]
pub unsafe extern "C" fn engine_playlist_clear(ctx: *mut EngineCtx) -> c_int {
    ffi_guard(ctx as *const EngineCtx, -100, || {
        let Some(ctx) = (unsafe { ctx.as_mut() }) else {
            return -100;
        };
        ctx.playlist_clear_internal()
    })
}

/// Path of entry `index` as a malloc'd NUL-terminated string (the 0.6 getter
/// contract: caller frees with `engine_free`).
///
/// Returns 0 on success, or a negative error code: `-100` on null ctx,
/// `-5` (`InvalidState`) on null `out`, `-6` (`NotFound`) when `index` is
/// `< 0` or `>=` the queue length.
#[no_mangle]
pub unsafe extern "C" fn engine_playlist_get(
    ctx: *const EngineCtx,
    index: c_int,
    out: *mut *mut c_char,
) -> c_int {
    ffi_guard(ctx, -100, || {
        let Some(ctx) = (unsafe { ctx.as_ref() }) else {
            return -100;
        };
        if out.is_null() {
            let e = EngineError::InvalidState("null out pointer".into());
            ctx.set_error(&e);
            return e.c_code();
        }
        let Some(entry) = (index >= 0)
            .then(|| index as usize)
            .and_then(|i| ctx.playlist.get(i))
        else {
            let e = EngineError::NotFound(format!("playlist index {index} out of bounds"));
            ctx.set_error(&e);
            return e.c_code();
        };
        let ptr = malloc_cstring(&entry.path);
        if ptr.is_null() {
            let e = EngineError::Other(anyhow::anyhow!("out of memory duplicating playlist path"));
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
