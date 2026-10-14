use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use crossbeam_channel::{Receiver, Sender};
use engine_audio::AudioPump;
use engine_core::{EngineEvent, PlaybackState};
use engine_decode::DecodeError;

use super::sources::{AudioDecodeSource, DecodeSource, AUDIO_FRAMES_PER_TICK};
use super::{FrameMsg, PlaybackCommand, Shared};

// ── Decode thread ───────────────────────────────────────────────────────────

/// The decode loop. Lives for the whole session: it survives EOF so a later
/// seek can restart decoding from the new position.
///
/// Audio rides this same thread (docs/04 S10 — no audio thread): every
/// iteration services the [`AudioPump`] (gate mirror + bounded audio drain)
/// before decoding its one video frame.
pub(crate) struct DecodeThread {
    pub(crate) source: Box<dyn DecodeSource + Send>,
    pub(crate) audio_source: Option<Box<dyn AudioDecodeSource + Send>>,
    pub(crate) audio_pump: Option<AudioPump>,
    pub(crate) frame_tx: Sender<FrameMsg>,
    pub(crate) ctrl_rx: Receiver<PlaybackCommand>,
    pub(crate) state_rx: Receiver<()>,
    pub(crate) shared: Arc<Shared>,
    pub(crate) eof_reported: bool,
    pub(crate) audio_eof_reported: bool,
}

impl DecodeThread {
    pub(crate) fn run(mut self) {
        loop {
            if self.shared.shutdown.load(Ordering::Acquire) {
                return;
            }

            // ── Audio: same thread, every pass (docs/04 S10). The gate
            // mirror inside runs even while paused so pause/start reaches
            // the backend promptly; the frame drain no-ops unless playing.
            self.service_audio();

            // ── Gate: block while paused, waking on play/pause or commands ──
            if !self.shared.playing.load(Ordering::Acquire) {
                crossbeam_channel::select! {
                    recv(&self.ctrl_rx) -> cmd => {
                        if let Ok(cmd) = cmd {
                            if self.on_command(cmd) {
                                return;
                            }
                        } else {
                            return; // caller dropped the channel
                        }
                    }
                    recv(&self.state_rx) -> _ => {} // re-check `playing`
                }
                continue;
            }

            // ── EOF: stay alive, waiting for a seek or shutdown ─────────────
            if self.eof_reported {
                if self.wait_for_seek_or_shutdown() {
                    return;
                }
                continue;
            }

            match self.source.next_frame() {
                Ok(Some(frame)) => {
                    // Send with back-pressure; a ctrl message can interrupt the
                    // send (rare) — the decoded frame is then simply dropped.
                    crossbeam_channel::select! {
                        send(&self.frame_tx, FrameMsg::Frame(frame)) -> r => {
                            if r.is_err() {
                                return; // render thread gone
                            }
                        }
                        recv(&self.ctrl_rx) -> cmd => {
                            if let Ok(cmd) = cmd {
                                if self.on_command(cmd) {
                                    return;
                                }
                            }
                        }
                    }
                }
                Ok(None) => {
                    self.eof_reported = true;
                    // Don't end playback from here: EOF must be reported only
                    // after the *render* thread has presented the last frame
                    // (mpv `STATUS_DRAINING` → `STATUS_EOF`, `player/video.c:1092-1121`).
                    // Push a FIFO marker behind the final frame; the blocking
                    // send orders it after every decoded frame and is unblocked
                    // by the render thread draining on shutdown.
                    if self.send_eof_marker() {
                        return;
                    }
                    tracing::info!("decode reached end of stream (EOF marker queued)");
                    if self.wait_for_seek_or_shutdown() {
                        return;
                    }
                }
                Err(e) => {
                    // A shutdown-issued interrupt is a clean stop, not a decode
                    // error (mpv treats AVERROR_EXIT the same way).
                    if matches!(e, DecodeError::Interrupted) {
                        tracing::debug!("decode interrupted by shutdown");
                        return;
                    }
                    self.shared
                        .event_bus
                        .push(EngineEvent::Error(e.to_string()));
                    *self.shared.state.lock() = PlaybackState::Error;
                    tracing::error!("decode error: {e}");
                    self.wait_for_shutdown();
                    return;
                }
            }
        }
    }

    /// Handle a command. Returns `true` when the thread should exit.
    fn on_command(&mut self, cmd: PlaybackCommand) -> bool {
        match cmd {
            PlaybackCommand::Shutdown => true,
            PlaybackCommand::Seek { target_us } => self.handle_seek_command(target_us),
        }
    }

    /// Service the audio pump from this (decode) thread: mirror the playing
    /// gate into the backend, then decode and feed a bounded run of audio
    /// frames ahead of the video frame, then refresh the sink delay.
    ///
    /// Video-first: an audio decode error warns and unwires the audio
    /// source — the session continues silent, never `Error`. `Interrupted`
    /// (shutdown) just returns; the main loop observes it on the video
    /// source next and exits cleanly.
    fn service_audio(&mut self) {
        let playing = self.shared.playing.load(Ordering::Acquire);
        let Some(pump) = self.audio_pump.as_mut() else {
            return;
        };
        pump.sync_playing(playing);
        if !playing || self.audio_eof_reported || self.audio_source.is_none() {
            pump.poll_delay();
            return;
        }
        for _ in 0..AUDIO_FRAMES_PER_TICK {
            let next = self.audio_source.as_mut().map(|s| s.next_audio_frame());
            match next {
                // Unreachable (pre-checked above): break rather than spin.
                None => break,
                Some(Ok(Some(frame))) => {
                    if let Some(pump) = self.audio_pump.as_mut() {
                        pump.feed(frame);
                    }
                }
                Some(Ok(None)) => {
                    self.audio_eof_reported = true;
                    break;
                }
                Some(Err(e)) => {
                    if matches!(e, DecodeError::Interrupted) {
                        return;
                    }
                    self.shared
                        .event_bus
                        .push(EngineEvent::Warning(format!("audio decode error: {e}")));
                    self.audio_source = None;
                    break;
                }
            }
        }
        if let Some(pump) = self.audio_pump.as_mut() {
            pump.poll_delay();
        }
    }

    /// Queue an `EndOfStream` marker behind the final decoded frame. Returns
    /// `true` when the thread should exit (render thread gone). The blocking
    /// send both enforces FIFO ordering (EOF cannot be reported before every
    /// frame was presented) and is provably unblocked by shutdown: the render
    /// thread drains its channel on exit (`RenderThread::run`).
    fn send_eof_marker(&mut self) -> bool {
        if self.frame_tx.send(FrameMsg::EndOfStream).is_err() {
            return true;
        }
        false
    }

    /// Handle a `Seek` command. Multiple seeks queued while one is in flight
    /// are coalesced into the last target: drain the ctrl channel, keep only
    /// the newest `target_us`, and perform a single decoder seek. This mirrors
    /// mpv's `queue_seek` (`playloop.c:454`), which overwrites `mpctx->seek`
    /// rather than enqueueing, so a trailing seek always wins.
    fn handle_seek_command(&mut self, first_target_us: i64) -> bool {
        let mut target_us = first_target_us;
        loop {
            match self.ctrl_rx.try_recv() {
                Ok(PlaybackCommand::Shutdown) => return true,
                Ok(PlaybackCommand::Seek { target_us: t }) => target_us = t,
                Err(crossbeam_channel::TryRecvError::Empty) => break,
                Err(crossbeam_channel::TryRecvError::Disconnected) => return true,
            }
        }
        self.do_seek(target_us);
        false
    }

    /// Execute a decoder seek: reposition the source, flush its internals, and
    /// mark the stream for the render thread (via a `SeekFlush` marker pushed
    /// ahead of any post-seek frames) so it can discard pre-seek output.
    pub(crate) fn do_seek(&mut self, target_us: i64) {
        match self.source.seek(target_us) {
            Ok(()) => {
                self.eof_reported = false;
                // Audio follows the same seek (mpv `mp_seek` →
                // `clear_audio_output_buffers` + `reset_playback_state`,
                // `player/playloop.c:418-422`): the audio decoder repositions
                // best-effort — a failure warns, never fails the seek — and
                // the pump drops pre-seek buffers so post-seek audio starts
                // clean. Un-EOFs the audio side with the video side.
                if let Some(src) = self.audio_source.as_mut() {
                    if let Err(e) = src.seek(target_us) {
                        self.shared
                            .event_bus
                            .push(EngineEvent::Warning(format!("audio seek failed: {e}")));
                    }
                }
                if let Some(pump) = self.audio_pump.as_mut() {
                    pump.on_seek();
                }
                self.audio_eof_reported = false;
                // FIFO: the flush marker must precede every post-seek frame, so
                // the render thread discards pre-seek output in order. A blocking
                // send cannot be dropped when the frame channel is momentarily
                // full — exactly like mpv's `mp_seek`, which flushes the filter
                // chain (`reset_playback_state` → `mp_filter_reset`) before any
                // post-seek frame can flow.
                if self.frame_tx.send(FrameMsg::SeekFlush).is_err() {
                    return; // render thread gone
                }
                tracing::info!(target_us, "decoder seeked");
            }
            Err(e) => {
                // No flush marker will follow: release the render thread's
                // pacing gate so the next frame is paced normally again.
                self.shared.seek_in_flight.store(false, Ordering::Release);
                self.shared
                    .event_bus
                    .push(EngineEvent::Warning(format!("seek failed: {e}")));
            }
        }
    }

    /// Block until a seek or shutdown arrives (used after EOF).
    ///
    /// Returns `true` when the thread should exit (shutdown, or the caller
    /// dropped the channel). Returns `false` after a successful seek, which
    /// lets the main loop resume decoding from the new position.
    ///
    /// Parked at video EOF the loop still services audio on a short timeout
    /// so the audio tail drains to its own EOF instead of stalling behind a
    /// finished video stream (video-first: the video side is done, the sink
    /// still has audio to play).
    fn wait_for_seek_or_shutdown(&mut self) -> bool {
        loop {
            match self.ctrl_rx.recv_timeout(Duration::from_millis(10)) {
                Ok(PlaybackCommand::Shutdown) => return true,
                Ok(PlaybackCommand::Seek { target_us }) => {
                    self.do_seek(target_us);
                    return false;
                }
                Err(crossbeam_channel::RecvTimeoutError::Timeout) => {
                    self.service_audio();
                }
                Err(crossbeam_channel::RecvTimeoutError::Disconnected) => return true,
            }
        }
    }

    /// Block until shutdown (used after a fatal decode error).
    fn wait_for_shutdown(&mut self) {
        loop {
            match self.ctrl_rx.recv() {
                Ok(PlaybackCommand::Shutdown) | Err(_) => return,
                Ok(PlaybackCommand::Seek { .. }) => {} // ignore in Error state
            }
        }
    }
}
