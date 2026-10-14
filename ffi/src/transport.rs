use std::os::raw::{c_double, c_int};

use engine_core::PropertyKind;

use crate::context::EngineCtx;
use crate::support::ffi_guard;

/// Start or resume playback.
///
/// The decode + render threads are spawned on the first call and kept alive
/// across pause/resume. Playing from `Ended` restarts from the beginning.
#[no_mangle]
pub unsafe extern "C" fn engine_play(ctx: *mut EngineCtx) -> c_int {
    ffi_guard(ctx as *const EngineCtx, -100, || {
        let Some(ctx) = (unsafe { ctx.as_mut() }) else {
            return -100;
        };
        ctx.do_play()
    })
}

/// Pause playback. A no-op if already paused.
#[no_mangle]
pub unsafe extern "C" fn engine_pause(ctx: *mut EngineCtx) -> c_int {
    ffi_guard(ctx as *const EngineCtx, -100, || {
        let Some(ctx) = (unsafe { ctx.as_ref() }) else {
            return -100;
        };
        ctx.do_pause()
    })
}

/// Seek to `seconds` from the beginning of the file.
///
/// Returns immediately; the engine enters the `Seeking` state and emits
/// `ENGINE_EVENT_SEEK_DONE` with the target position once the first post-seek
/// frame is rendered. Pre-seek frames still in the pipeline are discarded.
/// Non-finite targets (NaN or infinite) report `-5` without touching state;
/// negative targets clamp to 0.
#[no_mangle]
pub unsafe extern "C" fn engine_seek(ctx: *mut EngineCtx, seconds: c_double) -> c_int {
    ffi_guard(ctx as *const EngineCtx, -100, || {
        let Some(ctx) = (unsafe { ctx.as_ref() }) else {
            return -100;
        };
        ctx.do_seek(seconds)
    })
}

/// Current playback position in seconds, or -1.0 if no file is loaded.
///
/// Mirrors mpv's `time-pos` property (`get_playback_time`, `playloop.c:573-586`):
/// while a seek is in flight the position reports the seek target (the clock was
/// re-based by `engine_seek`), and the value is clamped to `[0, duration]`.
/// A loaded-but-never-played file reports 0.0.
#[no_mangle]
pub unsafe extern "C" fn engine_position(ctx: *const EngineCtx) -> c_double {
    ffi_guard(ctx, -1.0, || {
        let Some(ctx) = (unsafe { ctx.as_ref() }) else {
            return -1.0;
        };
        let Some(session) = &ctx.session else {
            return -1.0;
        };
        engine_core::value_for(
            PropertyKind::Position,
            &ctx.clock,
            &ctx.state.lock(),
            session.duration_us,
            &ctx.params.lock(),
            &ctx.playlist,
            ctx.media.as_ref(),
        )
    })
}

/// Duration of the loaded file in seconds, or -1.0 if no file is loaded or the
/// duration is unknown (mpv's `duration` property / `get_time_length`).
#[no_mangle]
pub unsafe extern "C" fn engine_duration(ctx: *const EngineCtx) -> c_double {
    ffi_guard(ctx, -1.0, || {
        let Some(ctx) = (unsafe { ctx.as_ref() }) else {
            return -1.0;
        };
        let Some(session) = &ctx.session else {
            return -1.0;
        };
        engine_core::value_for(
            PropertyKind::Duration,
            &ctx.clock,
            &ctx.state.lock(),
            session.duration_us,
            &ctx.params.lock(),
            &ctx.playlist,
            ctx.media.as_ref(),
        )
    })
}

/// Buffered audio in the sink in seconds, or -1.0 if no file is loaded or the
/// file carries no audio.
///
/// This is the `ao_get_delay` value (mpv `audio/out/buffer.c:295`): device
/// delay from backend state (`:305`) plus queued samples over the sample rate
/// (`:317`), clamped at zero (`:309`). It feeds the playing-PTS computation
/// (`player/audio.c:624-629`: written PTS minus delay). It is NOT mpv's
/// `audio-delay` user option (an A/V offset at `player/command.c:1952`) —
/// this reports sink buffering only.
///
/// The decode thread refreshes the shared cell on every `AudioPump::poll_delay`;
/// a loaded-but-never-played file reports the last polled value (0.0 fresh at
/// load). Null-safe (returns -1.0), same contract as [`engine_position`].
#[no_mangle]
pub unsafe extern "C" fn engine_audio_delay(ctx: *const EngineCtx) -> c_double {
    ffi_guard(ctx, -1.0, || {
        let Some(ctx) = (unsafe { ctx.as_ref() }) else {
            return -1.0;
        };
        let Some(us) = ctx.audio_delay_us.as_ref() else {
            return -1.0;
        };
        us.load(std::sync::atomic::Ordering::Relaxed) as f64 / 1_000_000.0
    })
}
