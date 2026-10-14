use std::ffi::CStr;
use std::os::raw::{c_char, c_int};
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::Duration;

use engine_core::{
    ChapterInfo as CoreChapterInfo, EngineError, LogLevel, MediaInfo, PlaybackState,
    TrackInfo as CoreTrackInfo, TrackKind as CoreTrackKind,
};
use crate::context::EngineCtx;
use crate::playback::{DecoderSource, PlaybackSession};
use crate::support::ffi_guard;
use crate::tiers::{open_audio_pump, open_video_decoder};
use crate::redact_url;

impl EngineCtx {
    /// Load `path` as the current entry's media (no FFI, no C strings).
    ///
    /// The exact body `engine_load_file` always had: `can_load` gate →
    /// decoder open → shutdown old session → stream/codec split →
    /// metadata-only `Demuxer` open → `media` fill → `PlaybackSession::new` →
    /// clock reset → warning → state `Paused` + `FileLoaded` + flush — then
    /// either park `Paused` (`autoplay == false`, the `engine_load_file`
    /// contract) or keep `Playing` (`autoplay == true`, the
    /// advance/next/prev contract, via `do_play`).
    ///
    /// Requires `&mut self` (replaces the session, spawns threads on autoplay).
    /// Caller owns playlist bookkeeping (`replace_current`/`move_to`) and the
    /// surrounding `flush_properties` (the tail flushes on success; on open
    /// failure the caller flushes so observers still see the moved position).
    ///
    /// NOTE (blueprint §3a deviation): the state is NOT set to `Loading`
    /// while the decoder opens. The control plane is single-threaded (every
    /// op holds `&mut self`), so a re-entrant load is impossible — while the
    /// still-running old render thread would observe (and emit) a spurious
    /// `Loading` blip if we set it. `can_load` keeps its meaning: `Loading`
    /// never occurs, so the gate is unchanged.


    pub(crate) fn load_path(&mut self, path: &str, autoplay: bool) -> c_int {
        let state = *self.state.lock();
        if !state.can_load() {
            let err = EngineError::InvalidState(format!("cannot load in state {state}"));
            self.set_error(&err);
            return err.c_code();
        }

        // S9: `on_load` fires before anything is done (mpv
        // `loadfile.c:1884`) — ahead of `START_FILE`, so a handler observes
        // the load before any event describes it. Unknown names never fire
        // (`fire_hooks` early-returns); each matching handler blocks this
        // caller thread until continued (5 s auto-continue bound).
        self.fire_hooks("on_load");

        // S8: mpv sends START_FILE as loading begins, before the demux open.
        // A failed open still sent it (the error travels via the return code
        // + `last_error`); there is no END_FILE-reason envelope (Q5 decision:
        // EOF means EOF — see `engine_wait_event` docs).
        self.event_bus.push(engine_core::EngineEvent::StartFile);

        // Cancellation flag shared by the session (shutdown) and the demuxer
        // (FFmpeg `AVIOInterruptCB`), so `engine_destroy` can never hang on a
        // decode thread stuck in I/O.
        let interrupt = Arc::new(AtomicBool::new(false));

        // Same dual-cfg shape as the session attach above: off the Windows +
        // `d3d11` stack there is no device field — pass `None` so the tier
        // plan probes without a native device.
        #[cfg(all(target_os = "windows", feature = "d3d11"))]
        let native_device = self.d3d11_device.lock().as_ref().map(|d| d.device_ptr());
        #[cfg(not(all(target_os = "windows", feature = "d3d11")))]
        let native_device: Option<*mut std::ffi::c_void> = None;

        let (decoder, hw_kind, fallback_warning) = match open_video_decoder(
            path,
            Arc::clone(&interrupt),
            &self.protocols,
            self.backend,
            native_device,
        ) {
            Ok(x) => x,
            Err(e) => {
                // S12a producer: load failures are log-visible (the tap only
                // adds visibility — `last_error` + the return code are
                // unchanged). Paths redact to scheme+host when they are URLs
                // (S12b rule: never log userinfo/query credentials).
                self.push_log(
                    "demux",
                    LogLevel::Error,
                    &format!("open failed: {}", redact_url(path)),
                );
                self.set_error(&e);
                return e.c_code();
            }
        };

        // Replace any previous session (stops and joins its threads first).
        if let Some(mut old) = self.session.take() {
            old.shutdown();
        }
        // The delay cell belongs to the session's pump: drop it with the old
        // session so a video-only load never reports the previous file's delay.
        self.audio_delay_us = None;

        let streams = decoder.streams().to_vec();
        let video_streams = streams.iter().filter(|s| s.is_video).count() as u32;
        let audio_streams = streams.iter().filter(|s| !s.is_video).count() as u32;
        let (video_width, video_height) = streams
            .iter()
            .find(|s| s.is_video)
            .map(|s| (s.width, s.height))
            .unwrap_or((0, 0));
        let duration_us = streams
            .iter()
            .find(|s| s.is_video)
            .and_then(|s| s.duration_us);
        let video_codec = streams
            .iter()
            .find(|s| s.is_video)
            .and_then(|s| s.codec_name.clone());
        // The demuxer only distinguishes video from non-video; the first
        // non-video stream is the audio codec for normal fixtures.
        let audio_codec = streams
            .iter()
            .find(|s| !s.is_video)
            .and_then(|s| s.codec_name.clone());

        // Container format name + metadata tags for the 0.6 string properties,
        // plus the chapter/track snapshots for the 0.8-candidate list
        // properties. `VideoDecoder` owns the decode demuxer and exposes only
        // its streams, so a second short-lived metadata-only `Demuxer` open
        // reads `iformat->name` + `metadata` + `chapters` + `tracks` without
        // touching the decode path (kept out of `decode/src/decoder.rs`, which
        // is owned by another workstream). A metadata-open failure degrades to
        // `None`/empty — filename/path/codecs above still work, and the lists
        // read empty (mpv-idle parity). Custom-protocol URLs degrade the same
        // way (the metadata open is plain-file; the S12b AVIO bridge serves
        // the decode demuxer only).
        let (format_name, tags, chapters, tracks): (
            Option<String>,
            Vec<(String, String)>,
            Vec<CoreChapterInfo>,
            Vec<CoreTrackInfo>,
        ) = match engine_decode::demux::Demuxer::open(
            path,
            engine_decode::HwAccelKind::Software,
            Arc::new(AtomicBool::new(false)),
        ) {
            Ok(meta) => (
                meta.format_name().map(str::to_owned),
                meta.tags().to_vec(),
                meta.chapters().iter().map(chapter_info_from).collect(),
                meta.tracks().iter().map(track_info_from).collect(),
            ),
            Err(_) => (None, Vec::new(), Vec::new(), Vec::new()),
        };
        self.media = Some(MediaInfo {
            path: path.to_owned(),
            format_name,
            tags,
            video_codec,
            audio_codec,
            chapters,
            tracks,
        });

        // S9: `on_preloaded` fires after stream/codec probing, before the
        // session spawns (mpv `loadfile.c:1938` — "after open, before track
        // selection"). Handlers see the probed `MediaInfo` via the string
        // properties; the session does not exist yet.
        self.fire_hooks("on_preloaded");

        self.session = Some(PlaybackSession::new(
            Box::new(DecoderSource(decoder)),
            Arc::clone(&self.event_bus),
            Arc::clone(&self.state),
            Arc::clone(&self.properties),
            video_streams,
            audio_streams,
            duration_us,
            Arc::clone(&interrupt),
            Arc::clone(&self.clock),
            Arc::clone(&self.params),
        ));

        // Audio pump at session start (demux→decode→backend on the decode
        // thread, no new threads): best-effort — `None` keeps the session
        // video-only and no code below may assume audio is wired. The audio
        // demuxer shares the session interrupt flag so `shutdown` aborts a
        // decode thread blocked in audio I/O exactly like video I/O.
        if audio_streams > 0 {
            let audio = open_audio_pump(path, Arc::clone(&interrupt), Arc::clone(&self.clock));
            if let Some((audio_source, audio_pump)) = audio {
                self.audio_delay_us = Some(audio_pump.delay_handle());
                if let Some(session) = self.session.as_mut() {
                    session.attach_audio(audio_source, audio_pump);
                }
            }
        }

        // New file → position 0, paused (mpv resets `playback_pts` on file load,
        // `playloop.c:253-285`). Without this, a loaded-but-not-yet-played file would
        // report the previous file's clock position.
        self.clock.reset();

        if let Some(warning) = fallback_warning {
            self.event_bus
                .push(engine_core::EngineEvent::Warning(warning));
        }

        *self.state.lock() = PlaybackState::Paused;
        self.event_bus.push(engine_core::EngineEvent::FileLoaded {
            duration: duration_us.map(|us| Duration::from_micros(us as u64)),
            video_streams,
            audio_streams,
        });
        if video_streams > 0 {
            // S8: mpv reconfigures the VO on every video load and sends
            // VIDEO_RECONFIG "sporadically" (consumers must check whether
            // params really changed) — ours fires per video configure, the
            // same superset, with the new dimensions. The codec travels via
            // the `video-codec` property. (AUDIO_RECONFIG stays a documented
            // no-op until the audio backend ships.)
            self.event_bus
                .push(engine_core::EngineEvent::VideoReconfig {
                    width: video_width,
                    height: video_height,
                });
        }
        // New session + state transition: flush any observed properties (state →
        // Paused, duration, position → 0).
        self.flush_properties();

        // S9: `on_loaded` fires after the session is built, before first play
        // (mpv `loadfile.c:1986` — "after load, before playback start").
        self.fire_hooks("on_loaded");

        tracing::info!(path, hw = %hw_kind, video_streams, duration_us, "file loaded");

        if autoplay {
            // Advance/next/prev contract: keep Playing. From the just-set
            // `Paused` with a fresh session `do_play` starts the clock from
            // zero and spawns the workers (the only failure path is a
            // session-spawn panic, which is a bug, not a return code).
            self.do_play()
        } else {
            0
        }
    }

    /// Body of `engine_playlist_next` / the `"playlist-next"` command. Never
    /// re-enters the extern surface.
    pub(crate) fn playlist_next_internal(&mut self) -> c_int {
        let Some(idx) = self.playlist.next_index() else {
            let e = if self.playlist.is_empty() {
                EngineError::NotFound("playlist is empty".into())
            } else {
                EngineError::InvalidState("already at last playlist entry".into())
            };
            self.set_error(&e);
            return e.c_code();
        };
        // `next_index` is in bounds by construction.
        let path = self.playlist.move_to(idx).map(|e| e.path.clone());
        let Some(path) = path else {
            let e = EngineError::InvalidState("playlist index out of bounds".into());
            self.set_error(&e);
            return e.c_code();
        };
        let rc = self.load_path(&path, true);
        // On open failure the queue position has still moved (documented:
        // recovery is `prev`, not retry) — flush so observers see it.
        // On success the tail already flushed; a second flush is a no-op.
        self.flush_properties();
        rc
    }

    /// Body of `engine_playlist_prev` / the `"playlist-prev"` command.
    /// Mirror of [`EngineCtx::playlist_next_internal`].
    pub(crate) fn playlist_prev_internal(&mut self) -> c_int {
        let Some(idx) = self.playlist.prev_index() else {
            let e = if self.playlist.is_empty() {
                EngineError::NotFound("playlist is empty".into())
            } else {
                EngineError::InvalidState("already at first playlist entry".into())
            };
            self.set_error(&e);
            return e.c_code();
        };
        let path = self.playlist.move_to(idx).map(|e| e.path.clone());
        let Some(path) = path else {
            let e = EngineError::InvalidState("playlist index out of bounds".into());
            self.set_error(&e);
            return e.c_code();
        };
        let rc = self.load_path(&path, true);
        self.flush_properties();
        rc
    }

    /// Body of `engine_playlist_clear` / the `"playlist-clear"` command.
    /// Idempotent: returns 0 even with no session and an empty queue
    /// (like mpv `playlist-clear`).
    pub(crate) fn playlist_clear_internal(&mut self) -> c_int {
        if let Some(mut old) = self.session.take() {
            old.shutdown();
        }
        self.media = None;
        self.playlist.clear();
        self.clock.reset();
        *self.state.lock() = PlaybackState::Idle;
        // pos → -1, count → 0 fire for observers.
        self.flush_properties();
        0
    }
}

/// Map a decode-layer chapter to its core mirror (field-by-field: `core`
/// must not depend on `decode` — see the `core/src/node.rs` mapping note).
pub(crate) fn chapter_info_from(c: &engine_decode::demux::ChapterEntry) -> CoreChapterInfo {
    CoreChapterInfo {
        id: c.id,
        title: c.title.clone(),
        start_us: c.start_us,
        end_us: c.end_us,
    }
}

/// Map a decode-layer track to its core mirror (same no-dependency rule).
/// There is no title to map: `TrackEntry` carries index/kind/codec/language
/// only — mpv's per-track `title` comes from stream tags this layer does not
/// plumb, so the NODE entries expose no `"title"` key (reported, not
/// invented).
pub(crate) fn track_info_from(t: &engine_decode::demux::TrackEntry) -> CoreTrackInfo {
    CoreTrackInfo {
        index: t.index,
        kind: match t.kind {
            engine_decode::demux::TrackKind::Audio => CoreTrackKind::Audio,
            engine_decode::demux::TrackKind::Video => CoreTrackKind::Video,
            engine_decode::demux::TrackKind::Subtitle => CoreTrackKind::Subtitle,
        },
        codec: t.codec_name.clone(),
        lang: t.language.clone(),
    }
}

/// Pure guard for EOF auto-advance (§4c): advance only when the dequeued EOF
/// still belongs to the live session (state is `Ended`) and a next entry
/// exists. Every manual takeover between EOF-push and EOF-dequeue
/// (`next`/`prev` already advanced → `Playing`; `next` then pause → `Paused`;
/// `clear` → `Idle`; post-EOF seek resume → `Seeking`/`Paused`/`Playing`;
/// failed advance → `Error`) leaves `Ended`, so no generation counter is
/// needed: `Ended` is only re-entered by a *new* EOF push, which brings its
/// own fresh `EndOfFile` event — every entry advances exactly once.
pub(crate) fn should_auto_advance(state: PlaybackState, has_next: bool) -> bool {
    state == PlaybackState::Ended && has_next
}

/// Open a media file at `path` (UTF-8, null-terminated).
///
/// On success the engine is in the `Paused` state at position 0 and a
/// `ENGINE_EVENT_FILE_LOADED` event has been emitted. Hardware (VA-API) decode
/// is attempted first and falls back to software if unavailable (mpv
/// `--hwdec=auto` behaviour), emitting a `ENGINE_EVENT_WARNING` on fallback.
///
/// Playlist bookkeeping (ABI 0.7, mpv `loadfile` default `replace`): an empty
/// queue gains the path at index 0; otherwise the current entry is replaced
/// in place (the queue never grows across repeated direct loads, and
/// `playlist-pos` keeps pointing at what is playing).
///
/// Returns 0 on success, a negative error code on failure.
#[no_mangle]
pub unsafe extern "C" fn engine_load_file(ctx: *mut EngineCtx, path: *const c_char) -> c_int {
    ffi_guard(ctx as *const EngineCtx, -100, || {
        let Some(ctx) = (unsafe { ctx.as_mut() }) else {
            return -100;
        };
        if path.is_null() {
            let err = EngineError::InvalidState("null path".into());
            ctx.set_error(&err);
            return err.c_code();
        }

        let path = match unsafe { CStr::from_ptr(path) }.to_str() {
            Ok(p) => p.to_owned(),
            Err(_) => {
                let err = EngineError::InvalidState("path is not valid UTF-8".into());
                ctx.set_error(&err);
                return err.c_code();
            }
        };

        if ctx.playlist.is_empty() {
            ctx.playlist.append(path.clone());
        } else if ctx.playlist.replace_current(path.clone()).is_none() {
            // Unreachable (non-empty implies pos is Some), but never panic on
            // an FFI path — fall back to append.
            ctx.playlist.append(path.clone());
        }
        ctx.load_path(&path, false)
    })
}
