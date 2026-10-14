use std::ffi::CStr;
use std::os::raw::{c_char, c_int};

use engine_core::EngineError;

use crate::context::EngineCtx;
use crate::support::ffi_guard;

/// Execute a command from a string (mpv `mpv_command_string` analog).
///
/// Supported commands (same spelling as mpv):
///
/// | Command                        | Effect                                         |
/// |-------------------------------|------------------------------------------------|
/// | `cycle pause`                 | Toggle play ↔ pause                            |
/// | `cycle mute`                  | Toggle mute on/off                             |
/// | `set <property> <value>`      | Set a property (via `set_property`)            |
/// | `add <property> <delta>`      | Add delta to a numeric property                |
/// | `seek <seconds>`              | Seek to absolute position                      |
/// | `seek <seconds> relative`     | Seek relative to current position              |
/// | `stop`                        | Pause and seek to 0                            |
/// | `playlist-next`               | Load + auto-play the next queue entry          |
/// | `playlist-prev`               | Load + auto-play the previous queue entry      |
/// | `playlist-clear`              | Stop playback and empty the queue              |
/// | `loadfile <path> [append]`    | Load `path` (replace current) or queue it      |
///
/// `cycle` is deliberately scoped to the two *flag* properties (pause, mute).
/// mpv's range-cycle semantics for numeric properties (e.g. `cycle volume`
/// stepping through [min,max]) need per-property cycle ranges our ABI does not
/// define yet — return `NotFound` rather than fake a 0↔1 toggle.
///
/// Returns 0 on success, negative error code on failure.
///
/// mpv reference: `mpv_command_string` → `mp_input_parse_cmd` →
/// `run_command`; command table at `command.c:7566`.
#[no_mangle]
pub unsafe extern "C" fn engine_command(ctx: *mut EngineCtx, command: *const c_char) -> c_int {
    ffi_guard(ctx as *const EngineCtx, -100, || {
        let Some(ctx) = (unsafe { ctx.as_mut() }) else {
            return -100;
        };
        if command.is_null() {
            let e = EngineError::Other(anyhow::anyhow!("null command string"));
            ctx.set_error(&e);
            return e.c_code();
        }

        let cmd_str = match unsafe { CStr::from_ptr(command) }.to_str() {
            Ok(s) => s.to_owned(),
            Err(_) => {
                let e = EngineError::InvalidState("command string not UTF-8".into());
                ctx.set_error(&e);
                return e.c_code();
            }
        };

        ctx.command(&cmd_str)
    })
}

/// Execute a command from an argv array (mpv `mpv_command`, `client.h:908`
/// analog).
///
/// Joins `argv[0..argc]` with single spaces and delegates to the same
/// internals as `engine_command` (never re-enters the extern — Step 6½ rule).
/// Documented join caveat: arguments containing spaces (e.g. paths) do not
/// round-trip through the join — C callers must use `engine_load_file` /
/// `engine_playlist_append` for those.
///
/// Returns 0 on success, or a negative error code:
///  -5  ENGINE_ERR_INVALID_STATE  (non-UTF-8 element)
///  -6  ENGINE_ERR_NOT_FOUND      (unknown command, via `engine_command`)
/// -100  null ctx, null argv, `argc <= 0`, null element, or out-of-range
///       numeric (via `engine_command`)
///
/// mpv reference: `mpv_command`, `client.h:908` (NULL-terminated `args`);
/// ours takes an explicit `argc` instead of the NULL terminator. Q1 edge
/// semantics (empty args / NULL `argv[0]` ⇒ `MPV_ERROR_INVALID_PARAMETER`
/// in mpv) map to `-100` here — pinned by test, not accidental.
#[no_mangle]
pub unsafe extern "C" fn engine_command_argv(
    ctx: *mut EngineCtx,
    argv: *const *const c_char,
    argc: c_int,
) -> c_int {
    ffi_guard(ctx as *const EngineCtx, -100, || {
        // A null ctx cannot be reported through `set_error`; return the code.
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
        ctx.command_argv(&refs)
    })
}

/// Read `argv[0..argc]` into owned strings (no FFI after this).
///
/// Shared by `engine_command_argv` / `engine_command_ret` (sync) and
/// `engine_command_async` (issue-time validation, S10): null argv /
/// `argc <= 0` / null element ⇒ `Other` (`-100`); non-UTF-8 element ⇒
/// `InvalidState` (`-5`). Q1 edge semantics, pinned by test.
pub(crate) fn read_c_argv(argv: *const *const c_char, argc: c_int) -> Result<Vec<String>, EngineError> {
    if argv.is_null() || argc <= 0 {
        return Err(EngineError::Other(anyhow::anyhow!(
            "null argv or non-positive argc"
        )));
    }
    let mut args = Vec::with_capacity(argc as usize);
    for i in 0..argc as usize {
        // SAFETY: `argv` is non-null and `argc > 0`; the caller guarantees
        // `argc` readable pointers.
        let ptr = unsafe { *argv.add(i) };
        if ptr.is_null() {
            return Err(EngineError::Other(anyhow::anyhow!("argv[{i}] is null")));
        }
        match unsafe { CStr::from_ptr(ptr) }.to_str() {
            Ok(s) => args.push(s.to_owned()),
            Err(_) => {
                return Err(EngineError::InvalidState(format!(
                    "argv[{i}] is not valid UTF-8"
                )));
            }
        }
    }
    Ok(args)
}
