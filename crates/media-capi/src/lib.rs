//! Original C ABI for the playback engine. Each player belongs to its creating thread.
//!
//! Decoding runs on a per-session worker thread inside the library; every call
//! below still happens on the creating thread. Hosts drain player events with
//! media_next_event after media_poll or any other call.
#![deny(missing_docs, unsafe_op_in_unsafe_fn)]

use playback_core::{Error, ErrorKind, PixelFormat, PlaybackState, Player, PlayerEvent, Registry};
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

/// media_next_event found no queued event.
pub const MEDIA_EVENT_NONE: i32 = 0;
/// An input was opened; query media_get_media_info for its tracks.
pub const MEDIA_EVENT_FILE_LOADED: i32 = 1;
/// The playback state changed to the event's state.
pub const MEDIA_EVENT_STATE_CHANGED: i32 = 2;
/// A seek completed at the event's position.
pub const MEDIA_EVENT_SEEK_COMPLETED: i32 = 3;
/// The input and outputs drained; the state becomes MEDIA_STATE_ENDED.
pub const MEDIA_EVENT_END_OF_FILE: i32 = 4;
/// An operation failed with the event's error code. media_last_error has its message.
pub const MEDIA_EVENT_ERROR: i32 = 5;

/// No video track.
pub const MEDIA_PIXEL_FORMAT_NONE: i32 = 0;
/// Planar 8-bit Y, U, V with 4:2:0 chroma.
pub const MEDIA_PIXEL_FORMAT_YUV420P: i32 = 1;
/// 8-bit Y plane and interleaved UV plane with 4:2:0 chroma.
pub const MEDIA_PIXEL_FORMAT_NV12: i32 = 2;
/// Packed 8-bit RGBA.
pub const MEDIA_PIXEL_FORMAT_RGBA8: i32 = 3;
/// Packed 8-bit BGRA.
pub const MEDIA_PIXEL_FORMAT_BGRA8: i32 = 4;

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

/// A player notification copied out by media_next_event.
#[repr(C)]
pub struct MediaEvent {
    /// One of the MEDIA_EVENT constants.
    pub kind: i32,
    /// The new MEDIA_STATE for MEDIA_EVENT_STATE_CHANGED, otherwise the state after the event.
    pub state: i32,
    /// The MEDIA_ERROR code for MEDIA_EVENT_ERROR, otherwise MEDIA_OK.
    pub error: i32,
    /// The seek target in microseconds for MEDIA_EVENT_SEEK_COMPLETED, otherwise zero.
    pub position_us: u64,
}

/// Selected tracks and duration copied out by media_get_media_info.
#[repr(C)]
pub struct MediaInformation {
    /// One if a video track is selected.
    pub has_video: u8,
    /// Decoded video width in pixels, or zero.
    pub video_width: u32,
    /// Decoded video height in pixels, or zero.
    pub video_height: u32,
    /// One of the MEDIA_PIXEL_FORMAT constants.
    pub video_pixel_format: i32,
    /// One if an audio track is selected.
    pub has_audio: u8,
    /// Decoded audio sample rate in hertz, or zero.
    pub audio_sample_rate: u32,
    /// Decoded interleaved audio channels, or zero.
    pub audio_channels: u16,
    /// One if the input reports a duration.
    pub has_duration: u8,
    /// Presentation duration in microseconds, or zero when unknown.
    pub duration_us: u64,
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
            Self::Playback(error) => error_code(error.kind()),
        }
    }

    fn message(&self) -> String {
        match self {
            Self::Argument(message) => (*message).into(),
            Self::Playback(error) => error.to_string(),
        }
    }
}

fn error_code(kind: ErrorKind) -> i32 {
    match kind {
        ErrorKind::Io => MEDIA_ERROR_IO,
        ErrorKind::Unsupported => MEDIA_ERROR_UNSUPPORTED,
        ErrorKind::InvalidData => MEDIA_ERROR_DATA,
        ErrorKind::InvalidState => MEDIA_ERROR_STATE,
        ErrorKind::Backend => MEDIA_ERROR_BACKEND,
    }
}

fn state_code(state: PlaybackState) -> i32 {
    match state {
        PlaybackState::Closed => MEDIA_STATE_CLOSED,
        PlaybackState::Playing => MEDIA_STATE_PLAYING,
        PlaybackState::Paused => MEDIA_STATE_PAUSED,
        PlaybackState::Ended => MEDIA_STATE_ENDED,
        PlaybackState::Failed => MEDIA_STATE_FAILED,
    }
}

fn micros(duration: Duration) -> u64 {
    u64::try_from(duration.as_micros()).unwrap_or(u64::MAX)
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
        let result = MediaPollResult {
            state: state_code(outcome.state),
            position_us: micros(outcome.position),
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

/// Sets the linear output gain in 0..=1 without changing mute. The value is kept across opens.
///
/// # Safety
///
/// A non-null player is a live, exclusively accessed handle on its creating thread.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn media_set_volume(player: *mut MediaPlayer, volume: f32) -> i32 {
    // SAFETY: The caller provides exclusive access to the live handle or null.
    run(unsafe { player.as_mut() }, |player| {
        Ok(player.set_volume(volume)?)
    })
}

/// Copies the linear output gain to out_volume.
///
/// # Safety
///
/// A non-null player is a live, exclusively accessed handle on its creating thread.
/// A non-null out_volume points to aligned, writable storage independent of player.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn media_get_volume(player: *mut MediaPlayer, out_volume: *mut f32) -> i32 {
    // SAFETY: The caller provides exclusive access to the live handle or null.
    run(unsafe { player.as_mut() }, |player| {
        if out_volume.is_null() {
            return Err(Failure::Argument("Volume pointer is null"));
        }
        // SAFETY: The caller provides writable output storage independent of the player.
        unsafe { out_volume.write(player.volume()) };
        Ok(())
    })
}

/// Silences (true) or restores (false) newly submitted audio. The value is kept across opens.
///
/// # Safety
///
/// A non-null player is a live, exclusively accessed handle on its creating thread.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn media_set_muted(player: *mut MediaPlayer, muted: bool) -> i32 {
    // SAFETY: The caller provides exclusive access to the live handle or null.
    run(unsafe { player.as_mut() }, |player| {
        player.set_muted(muted);
        Ok(())
    })
}

/// Copies the mute flag to out_muted.
///
/// # Safety
///
/// A non-null player is a live, exclusively accessed handle on its creating thread.
/// A non-null out_muted points to aligned, writable storage independent of player.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn media_get_muted(player: *mut MediaPlayer, out_muted: *mut bool) -> i32 {
    // SAFETY: The caller provides exclusive access to the live handle or null.
    run(unsafe { player.as_mut() }, |player| {
        if out_muted.is_null() {
            return Err(Failure::Argument("Muted pointer is null"));
        }
        // SAFETY: The caller provides writable output storage independent of the player.
        unsafe { out_muted.write(player.muted()) };
        Ok(())
    })
}

/// Sets the playback rate in 0.25..=4 while keeping the position. The rate is kept
/// across opens. With an audio device, the pitch follows the rate.
///
/// # Safety
///
/// A non-null player is a live, exclusively accessed handle on its creating thread.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn media_set_speed(player: *mut MediaPlayer, speed: f64) -> i32 {
    // SAFETY: The caller provides exclusive access to the live handle or null.
    run(unsafe { player.as_mut() }, |player| {
        Ok(player.set_speed(speed)?)
    })
}

/// Copies the playback rate to out_speed.
///
/// # Safety
///
/// A non-null player is a live, exclusively accessed handle on its creating thread.
/// A non-null out_speed points to aligned, writable storage independent of player.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn media_get_speed(player: *mut MediaPlayer, out_speed: *mut f64) -> i32 {
    // SAFETY: The caller provides exclusive access to the live handle or null.
    run(unsafe { player.as_mut() }, |player| {
        if out_speed.is_null() {
            return Err(Failure::Argument("Speed pointer is null"));
        }
        // SAFETY: The caller provides writable output storage independent of the player.
        unsafe { out_speed.write(player.speed()) };
        Ok(())
    })
}

/// Copies the current MEDIA_STATE to out_state.
///
/// # Safety
///
/// A non-null player is a live, exclusively accessed handle on its creating thread.
/// A non-null out_state points to aligned, writable storage independent of player.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn media_get_state(player: *mut MediaPlayer, out_state: *mut i32) -> i32 {
    // SAFETY: The caller provides exclusive access to the live handle or null.
    run(unsafe { player.as_mut() }, |player| {
        if out_state.is_null() {
            return Err(Failure::Argument("State pointer is null"));
        }
        // SAFETY: The caller provides writable output storage independent of the player.
        unsafe { out_state.write(state_code(player.state())) };
        Ok(())
    })
}

/// Copies the position sampled by the latest operation, in microseconds, to out_position_us.
///
/// # Safety
///
/// A non-null player is a live, exclusively accessed handle on its creating thread.
/// A non-null out_position_us points to aligned, writable storage independent of player.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn media_get_position(
    player: *mut MediaPlayer,
    out_position_us: *mut u64,
) -> i32 {
    // SAFETY: The caller provides exclusive access to the live handle or null.
    run(unsafe { player.as_mut() }, |player| {
        if out_position_us.is_null() {
            return Err(Failure::Argument("Position pointer is null"));
        }
        // SAFETY: The caller provides writable output storage independent of the player.
        unsafe { out_position_us.write(micros(player.position())) };
        Ok(())
    })
}

/// Copies the presentation duration in microseconds to out_duration_us.
/// Returns MEDIA_ERROR_STATE when no media is loaded and MEDIA_ERROR_UNSUPPORTED
/// when the input reports no duration; both leave the output untouched.
/// Media information stays available after the end or a failure until media_close.
///
/// # Safety
///
/// A non-null player is a live, exclusively accessed handle on its creating thread.
/// A non-null out_duration_us points to aligned, writable storage independent of player.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn media_get_duration(
    player: *mut MediaPlayer,
    out_duration_us: *mut u64,
) -> i32 {
    // SAFETY: The caller provides exclusive access to the live handle or null.
    run(unsafe { player.as_mut() }, |player| {
        if out_duration_us.is_null() {
            return Err(Failure::Argument("Duration pointer is null"));
        }
        let info = player
            .media_info()
            .ok_or_else(|| Error::InvalidState("no media is loaded".into()))?;
        let duration = info
            .duration
            .ok_or_else(|| Error::Unsupported("the input reports no duration".into()))?;
        // SAFETY: The caller provides writable output storage independent of the player.
        unsafe { out_duration_us.write(micros(duration)) };
        Ok(())
    })
}

/// Copies the selected video and audio track formats and the duration to out_info.
/// Returns MEDIA_ERROR_STATE, leaving the output untouched, when no media is loaded.
///
/// # Safety
///
/// A non-null player is a live, exclusively accessed handle on its creating thread.
/// A non-null out_info points to aligned, writable storage independent of player.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn media_get_media_info(
    player: *mut MediaPlayer,
    out_info: *mut MediaInformation,
) -> i32 {
    // SAFETY: The caller provides exclusive access to the live handle or null.
    run(unsafe { player.as_mut() }, |player| {
        if out_info.is_null() {
            return Err(Failure::Argument("Media information pointer is null"));
        }
        let info = player
            .media_info()
            .ok_or_else(|| Error::InvalidState("no media is loaded".into()))?;
        let video = info.video;
        let audio = info.audio;
        let result = MediaInformation {
            has_video: u8::from(video.is_some()),
            video_width: video.map_or(0, |format| format.width),
            video_height: video.map_or(0, |format| format.height),
            video_pixel_format: video.map_or(MEDIA_PIXEL_FORMAT_NONE, |format| {
                match format.pixel_format {
                    PixelFormat::Yuv420p => MEDIA_PIXEL_FORMAT_YUV420P,
                    PixelFormat::Nv12 => MEDIA_PIXEL_FORMAT_NV12,
                    PixelFormat::Rgba8 => MEDIA_PIXEL_FORMAT_RGBA8,
                    PixelFormat::Bgra8 => MEDIA_PIXEL_FORMAT_BGRA8,
                }
            }),
            has_audio: u8::from(audio.is_some()),
            audio_sample_rate: audio.map_or(0, |format| format.sample_rate),
            audio_channels: audio.map_or(0, |format| format.channels),
            has_duration: u8::from(info.duration.is_some()),
            duration_us: info.duration.map_or(0, micros),
        };
        // SAFETY: The caller provides writable output storage independent of the player.
        unsafe { out_info.write(result) };
        Ok(())
    })
}

/// Removes the oldest queued player event and copies it to out_event. An empty
/// queue writes MEDIA_EVENT_NONE. The queue keeps the 64 newest events. For
/// MEDIA_EVENT_ERROR, media_last_error returns the event's message until the
/// next call on this player.
///
/// # Safety
///
/// A non-null player is a live, exclusively accessed handle on its creating thread.
/// A non-null out_event points to aligned, writable storage independent of player.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn media_next_event(
    player: *mut MediaPlayer,
    out_event: *mut MediaEvent,
) -> i32 {
    // SAFETY: The caller provides exclusive access to the live handle or null.
    let Some(handle) = (unsafe { player.as_mut() }) else {
        return MEDIA_ERROR_ARGUMENT;
    };
    let mut message = None;
    let status = run(Some(&mut *handle), |player| {
        if out_event.is_null() {
            return Err(Failure::Argument("Event pointer is null"));
        }
        let mut event = MediaEvent {
            kind: MEDIA_EVENT_NONE,
            state: state_code(player.state()),
            error: MEDIA_OK,
            position_us: 0,
        };
        match player.next_event() {
            None => {}
            Some(PlayerEvent::FileLoaded(_)) => event.kind = MEDIA_EVENT_FILE_LOADED,
            Some(PlayerEvent::StateChanged(state)) => {
                event.kind = MEDIA_EVENT_STATE_CHANGED;
                event.state = state_code(state);
            }
            Some(PlayerEvent::SeekCompleted(position)) => {
                event.kind = MEDIA_EVENT_SEEK_COMPLETED;
                event.position_us = micros(position);
            }
            Some(PlayerEvent::EndOfFile) => event.kind = MEDIA_EVENT_END_OF_FILE,
            Some(PlayerEvent::Error {
                kind,
                message: text,
            }) => {
                event.kind = MEDIA_EVENT_ERROR;
                event.error = error_code(kind);
                message = Some(text);
            }
            // Events added later are delivered as no event until this ABI maps them.
            Some(_) => {}
        }
        // SAFETY: The caller provides writable output storage independent of the player.
        unsafe { out_event.write(event) };
        Ok(())
    });
    if status == MEDIA_OK
        && let Some(message) = message
    {
        handle.last_error = message.replace('\0', "\\0");
    }
    status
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
