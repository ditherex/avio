//! Original C ABI for the playback engine. Each player belongs to its creating thread.
#![deny(missing_docs, unsafe_op_in_unsafe_fn)]

use playback_core::{Error, PlaybackState, Player, Registry};
use std::ffi::{CStr, c_char};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;
use std::ptr;
use std::time::Duration;

/// Operation succeeded.
pub const MEDIA_OK: i32 = 0;
/// A required argument was absent or invalid.
pub const MEDIA_ERROR_ARGUMENT: i32 = 1;
/// The operation is unavailable in the current playback state.
pub const MEDIA_ERROR_STATE: i32 = 2;
/// No registered component supports the request.
pub const MEDIA_ERROR_UNSUPPORTED: i32 = 3;
/// An input/output operation failed.
pub const MEDIA_ERROR_IO: i32 = 4;
/// The input data was invalid.
pub const MEDIA_ERROR_DATA: i32 = 5;
/// A platform component failed.
pub const MEDIA_ERROR_BACKEND: i32 = 6;
/// An internal panic occurred. Destroy the player and create a new one.
pub const MEDIA_ERROR_INTERNAL: i32 = 7;

/// Use the reader and advance playback without platform output devices.
pub const MEDIA_OUTPUT_HEADLESS: i32 = 0;
/// Use the native video output and system audio when available for this platform.
pub const MEDIA_OUTPUT_PLATFORM: i32 = 1;
/// Use the native video output without audio. Windows selects WARP for this mode.
pub const MEDIA_OUTPUT_WINDOW: i32 = 2;

/// No open session.
pub const MEDIA_STATE_CLOSED: i32 = 0;
/// Playback is advancing.
pub const MEDIA_STATE_PLAYING: i32 = 1;
/// Playback is paused.
pub const MEDIA_STATE_PAUSED: i32 = 2;
/// Input and output have drained.
pub const MEDIA_STATE_ENDED: i32 = 3;
/// Playback failed.
pub const MEDIA_STATE_FAILED: i32 = 4;

/// Opaque owning player handle. Access it only on the thread that created it.
pub struct MediaPlayer {
    player: Player,
    last_error: String,
    poisoned: bool,
}

/// Values copied out by a successful call to media_poll.
#[repr(C)]
pub struct MediaPollResult {
    /// One of the MEDIA_STATE constants.
    pub state: i32,
    /// Presentation position in microseconds.
    pub position_us: u64,
    /// One if this call produced a due video frame, zero otherwise.
    pub video_ready: u8,
    /// One if this call produced a due audio block without an audio device, zero otherwise.
    pub audio_ready: u8,
}

enum Failure {
    Argument(&'static str),
    Playback(Error),
}

impl From<Error> for Failure {
    fn from(error: Error) -> Self {
        Self::Playback(error)
    }
}

impl Failure {
    fn code(&self) -> i32 {
        match self {
            Self::Argument(_) => MEDIA_ERROR_ARGUMENT,
            Self::Playback(Error::Io(_)) => MEDIA_ERROR_IO,
            Self::Playback(Error::Unsupported(_)) => MEDIA_ERROR_UNSUPPORTED,
            Self::Playback(Error::InvalidData(_)) => MEDIA_ERROR_DATA,
            Self::Playback(Error::InvalidState(_)) => MEDIA_ERROR_STATE,
            Self::Playback(Error::Backend(_)) => MEDIA_ERROR_BACKEND,
        }
    }

    fn message(&self) -> String {
        match self {
            Self::Argument(message) => (*message).into(),
            Self::Playback(error) => error.to_string(),
        }
    }
}

fn boundary<T>(operation: impl FnOnce() -> T) -> Result<T, ()> {
    catch_unwind(AssertUnwindSafe(operation)).map_err(|payload| {
        // An arbitrary panic payload may itself panic when dropped.
        if let Err(payload) = catch_unwind(AssertUnwindSafe(|| drop(payload))) {
            std::mem::forget(payload);
        }
    })
}

fn run(
    player: Option<&mut MediaPlayer>,
    operation: impl FnOnce(&mut Player) -> Result<(), Failure>,
) -> i32 {
    let Some(handle) = player else {
        return MEDIA_ERROR_ARGUMENT;
    };
    if handle.poisoned {
        return MEDIA_ERROR_INTERNAL;
    }
    match boundary(|| match operation(&mut handle.player) {
        Ok(()) => {
            handle.last_error.clear();
            MEDIA_OK
        }
        Err(failure) => {
            handle.last_error = failure.message().replace('\0', "\\0");
            failure.code()
        }
    }) {
        Ok(code) => code,
        Err(()) => {
            handle.poisoned = true;
            handle.last_error = "Internal panic in playback".into();
            MEDIA_ERROR_INTERNAL
        }
    }
}

fn register_outputs(registry: &Registry, output: i32) -> i32 {
    match output {
        MEDIA_OUTPUT_HEADLESS => MEDIA_OK,
        MEDIA_OUTPUT_PLATFORM | MEDIA_OUTPUT_WINDOW => {
            #[cfg(windows)]
            {
                use std::sync::Arc;
                let renderer = if output == MEDIA_OUTPUT_WINDOW {
                    windows_output::VideoFactory::warp(640, 360, "Media")
                } else {
                    windows_output::VideoFactory::new(640, 360, "Media")
                };
                registry.register_renderer(Arc::new(renderer));
                if output == MEDIA_OUTPUT_PLATFORM {
                    registry.register_audio_sink(Arc::new(windows_output::AudioFactory));
                }
                MEDIA_OK
            }
            #[cfg(target_os = "macos")]
            {
                use std::sync::Arc;
                registry
                    .register_renderer(Arc::new(apple_video::VideoFactory::new(640, 360, "Media")));
                if output == MEDIA_OUTPUT_PLATFORM {
                    registry.register_audio_sink(Arc::new(apple_audio::AudioFactory));
                }
                MEDIA_OK
            }
            #[cfg(target_os = "linux")]
            {
                use std::sync::Arc;
                registry
                    .register_renderer(Arc::new(linux_video::VideoFactory::new(640, 360, "Media")));
                if output == MEDIA_OUTPUT_PLATFORM {
                    linux_audio::register(registry);
                }
                MEDIA_OK
            }
            #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
            {
                let _ = registry;
                MEDIA_ERROR_UNSUPPORTED
            }
        }
        _ => MEDIA_ERROR_ARGUMENT,
    }
}

/// Creates a player with the specified MEDIA_OUTPUT mode. On success, the caller
/// owns the returned handle and must destroy it with media_destroy on this thread.
/// If out_player is non-null, failure sets it to null.
///
/// # Safety
///
/// A non-null out_player points to suitably aligned writable handle storage.
/// It is borrowed only during this call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn media_create(output: i32, out_player: *mut *mut MediaPlayer) -> i32 {
    if out_player.is_null() {
        return MEDIA_ERROR_ARGUMENT;
    }
    // SAFETY: The caller provides writable handle storage.
    unsafe { out_player.write(ptr::null_mut()) };
    match boundary(|| {
        let registry = Registry::new();
        raw_media::register(&registry);
        #[cfg(windows)]
        system_reader::register(&registry);
        #[cfg(target_os = "macos")]
        apple_reader::register(&registry);
        let status = register_outputs(&registry, output);
        if status != MEDIA_OK {
            return Err(status);
        }
        Ok(Box::new(MediaPlayer {
            player: Player::new(registry),
            last_error: String::new(),
            poisoned: false,
        }))
    }) {
        Ok(Ok(player)) => {
            // SAFETY: The caller's output storage remains valid. Box transfers ownership to C.
            unsafe { out_player.write(Box::into_raw(player)) };
            MEDIA_OK
        }
        Ok(Err(status)) => status,
        Err(()) => MEDIA_ERROR_INTERNAL,
    }
}

/// Releases a player and any open session on its creating thread. Null is valid.
///
/// # Safety
///
/// A non-null player is a live handle from media_create and is consumed once.
/// No other call may use it during or after destruction.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn media_destroy(player: *mut MediaPlayer) {
    if !player.is_null() {
        // SAFETY: The caller transfers the original owning Box pointer exactly once.
        let player = unsafe { Box::from_raw(player) };
        let _ = boundary(|| drop(player));
    }
}

/// Opens a local file using a NUL-terminated UTF-8 path. Playback starts on success.
///
/// # Safety
///
/// A non-null player is a live, exclusively accessed handle on its creating thread.
/// A non-null path points to readable NUL-terminated bytes for the duration of the call.
/// The player borrows the path only during this call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn media_open(player: *mut MediaPlayer, path: *const c_char) -> i32 {
    // SAFETY: The caller provides exclusive access to the live handle or null.
    let player = unsafe { player.as_mut() };
    run(player, |player| {
        if path.is_null() {
            return Err(Failure::Argument("File path is null"));
        }
        // SAFETY: A non-null path is a valid C string for this call.
        let path = unsafe { CStr::from_ptr(path) }
            .to_str()
            .map_err(|_| Failure::Argument("File path is not UTF-8"))?;
        if path.is_empty() {
            return Err(Failure::Argument("File path is empty"));
        }
        player.open(Path::new(path))?;
        Ok(())
    })
}

/// Advances playback, pumps window events, and copies the current state to out_result.
/// Call regularly on the creating thread. A failure leaves the output storage untouched.
///
/// # Safety
///
/// A non-null player is a live, exclusively accessed handle on its creating thread.
/// A non-null out_result points to aligned, writable storage independent of player.
/// The output storage is borrowed only during this call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn media_poll(
    player: *mut MediaPlayer,
    out_result: *mut MediaPollResult,
) -> i32 {
    // SAFETY: The caller provides exclusive access to the live handle or null.
    let player = unsafe { player.as_mut() };
    run(player, |player| {
        if out_result.is_null() {
            return Err(Failure::Argument("Poll result pointer is null"));
        }
        let outcome = player.poll()?;
        let state = match outcome.state {
            PlaybackState::Closed => MEDIA_STATE_CLOSED,
            PlaybackState::Playing => MEDIA_STATE_PLAYING,
            PlaybackState::Paused => MEDIA_STATE_PAUSED,
            PlaybackState::Ended => MEDIA_STATE_ENDED,
            PlaybackState::Failed => MEDIA_STATE_FAILED,
        };
        let result = MediaPollResult {
            state,
            position_us: u64::try_from(outcome.position.as_micros()).unwrap_or(u64::MAX),
            video_ready: u8::from(outcome.video_presented || outcome.video.is_some()),
            audio_ready: u8::from(outcome.audio.is_some()),
        };
        // SAFETY: The caller provides writable output storage independent of the player.
        unsafe { out_result.write(result) };
        Ok(())
    })
}

/// Freezes presentation time until media_resume.
///
/// # Safety
///
/// A non-null player is a live, exclusively accessed handle on its creating thread.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn media_pause(player: *mut MediaPlayer) -> i32 {
    // SAFETY: The caller provides exclusive access to the live handle or null.
    run(unsafe { player.as_mut() }, |player| Ok(player.pause()?))
}

/// Continues playback from its current position.
///
/// # Safety
///
/// A non-null player is a live, exclusively accessed handle on its creating thread.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn media_resume(player: *mut MediaPlayer) -> i32 {
    // SAFETY: The caller provides exclusive access to the live handle or null.
    run(unsafe { player.as_mut() }, |player| Ok(player.resume()?))
}

/// Flushes queued items and seeks to a position in microseconds.
///
/// # Safety
///
/// A non-null player is a live, exclusively accessed handle on its creating thread.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn media_seek(player: *mut MediaPlayer, position_us: u64) -> i32 {
    // SAFETY: The caller provides exclusive access to the live handle or null.
    run(unsafe { player.as_mut() }, |player| {
        Ok(player.seek(Duration::from_micros(position_us))?)
    })
}

/// Changes the renderer's client area in pixels.
///
/// # Safety
///
/// A non-null player is a live, exclusively accessed handle on its creating thread.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn media_resize(player: *mut MediaPlayer, width: u32, height: u32) -> i32 {
    // SAFETY: The caller provides exclusive access to the live handle or null.
    run(unsafe { player.as_mut() }, |player| {
        if width == 0 || height == 0 {
            return Err(Failure::Argument("Resize dimensions must be positive"));
        }
        Ok(player.resize(width, height)?)
    })
}

/// Closes the current session and releases its resources. The player remains owned by the caller.
///
/// # Safety
///
/// A non-null player is a live, exclusively accessed handle on its creating thread.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn media_close(player: *mut MediaPlayer) -> i32 {
    // SAFETY: The caller provides exclusive access to the live handle or null.
    run(unsafe { player.as_mut() }, |player| Ok(player.close()?))
}

/// Returns the size in bytes of the latest error message, including its terminating NUL.
/// The latest successful player operation clears the message. A null player has an empty
/// message. Pass a null buffer to query the size alone. If capacity is positive and buffer
/// is non-null, copies up to capacity minus one bytes and writes a terminating NUL.
///
/// # Safety
///
/// A non-null player is a live handle on its creating thread.
/// A non-null buffer with positive capacity has at least capacity writable bytes, independent
/// of the player. It is borrowed only during this call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn media_last_error(
    player: *const MediaPlayer,
    buffer: *mut c_char,
    capacity: usize,
) -> usize {
    // SAFETY: The caller provides a live handle with no concurrent mutation, or null.
    let message = unsafe { player.as_ref() }.map_or("", |player| player.last_error.as_str());
    if !buffer.is_null() && capacity > 0 {
        let count = message.len().min(capacity - 1);
        // SAFETY: The ranges are independent, capacity covers the copy and the trailing NUL,
        // and count never exceeds the source length.
        unsafe {
            ptr::copy_nonoverlapping(message.as_ptr(), buffer.cast::<u8>(), count);
            buffer.add(count).write(0);
        }
    }
    message.len() + 1
}
