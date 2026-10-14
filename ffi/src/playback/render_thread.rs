use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use crossbeam_channel::Receiver;
use engine_core::{EngineEvent, MediaClock, PlaybackState};

use super::renderer::Renderer;
use super::{FrameMsg, OutputFrame, OutputQueue, Shared};

// ── Render thread ───────────────────────────────────────────────────────────

/// The render loop. Owns the [`Renderer`] (and thus the libplacebo pipeline),
/// the output queue, and the recycle channel, so all GPU resource teardown runs
/// on this thread.
pub(crate) struct RenderThread {
    pub(crate) frame_rx: Receiver<FrameMsg>,
    pub(crate) recycle_rx: Receiver<OutputFrame>,
    pub(crate) shutdown_rx: Receiver<()>,
    pub(crate) state_rx: Receiver<()>,
    pub(crate) output: Arc<OutputQueue>,
    pub(crate) shared: Arc<Shared>,
    pub(crate) renderer: Renderer,
    /// Set after a `SeekFlush`; the first frame after it triggers `SeekComplete`.
    pub(crate) awaiting_seek: bool,
    /// Set after a `SeekFlush` (and on spawn): the first frame of a new segment
    /// re-anchors the clock to its own PTS so playback starts immediately rather
    /// than stalling on the segment's initial PTS (mirrors mpv starting the
    /// video clock at the first frame's PTS).
    pub(crate) anchor_pending: bool,
    /// Warn about render failures at most once.
    pub(crate) warned_error: bool,
    /// Total frames recycled back to this thread (observable for tests/debug).
    pub(crate) recycled: Arc<AtomicUsize>,
    /// Total frames pushed to the output queue. With `recycled` above, the
    /// pushed-minus-recycled gap bounds live decoder surfaces: unbounded
    /// growth means a retention leak, steady pressure means pool sizing.
    /// Logged periodically below (D3D11VA fixed-pool exhaustion watch).
    pub(crate) pushed: u64,
    /// Master clock used to pace presentation (see [`Shared::clock`]).
    pub(crate) clock: Arc<MediaClock>,
}

impl RenderThread {
    pub(crate) fn run(mut self) {
        loop {
            if self.shared.shutdown.load(Ordering::Acquire) {
                break;
            }

            // ── Paused: only recycle returned frames; drop stale ones ──────
            if !self.shared.playing.load(Ordering::Acquire) {
                crossbeam_channel::select! {
                    recv(&self.state_rx) -> _ => {} // re-check `playing`
                    recv(&self.shutdown_rx) -> _ => break,
                    recv(&self.recycle_rx) -> frame => {
                        if let Ok(frame) = frame {
                            self.recycle(frame);
                        }
                    }
                    recv(&self.frame_rx) -> msg => {
                        // Seek is legal while paused (scrubbing). Don't render
                        // frames while paused, but process the flush marker so
                        // the seek is armed and completes when playback resumes,
                        // and the EOF marker so an EOF reached while paused is
                        // still surfaced (frames are dropped, so "presented"
                        // degenerates to "drained" — see `handle_eof_marker`).
                        if let Ok(msg) = msg {
                            match msg {
                                FrameMsg::SeekFlush => self.handle_seek_flush(),
                                FrameMsg::EndOfStream => self.handle_eof_marker(),
                                FrameMsg::Frame(_) => {}
                            }
                            // State transitions happen while paused too (EOF →
                            // Ended, a seek that completes on resume is handled
                            // in the playing branch): flush observers.
                            self.flush_properties();
                        }
                    }
                }
                continue;
            }

            // Deterministic recycle drain (pool-exhaustion watch): released
            // frames must not wait behind pace sleeps or an always-ready
            // frame channel — select! only promises fairness among READY
            // branches, and a sleep services none. Drain the whole backlog
            // into teardown first, so release promptly frees pool surfaces.
            while let Ok(frame) = self.recycle_rx.try_recv() {
                self.recycle(frame);
            }

            crossbeam_channel::select! {
                recv(&self.frame_rx) -> msg => {
                    match msg {
                        Ok(msg) => self.on_frame_msg(msg),
                        Err(_) => break, // decode thread gone
                    }
                }
                recv(&self.recycle_rx) -> frame => {
                    if let Ok(frame) = frame {
                        self.recycle(frame);
                    }
                }
                recv(&self.shutdown_rx) -> _ => break,
                recv(&self.state_rx) -> _ => {} // re-check `playing` (pause)
            }
        }

        // Drain everything so the decode thread's senders unblock and every
        // outstanding GPU resource is freed on this thread.
        while let Ok(_msg) = self.frame_rx.try_recv() {}
        while let Ok(frame) = self.recycle_rx.try_recv() {
            self.recycle(frame);
        }
        self.output.clear_and_drop();
    }

    fn on_frame_msg(&mut self, msg: FrameMsg) {
        match msg {
            FrameMsg::SeekFlush => self.handle_seek_flush(),
            FrameMsg::EndOfStream => self.handle_eof_marker(),
            FrameMsg::Frame(frame) => {
                if self.awaiting_seek {
                    self.awaiting_seek = false;
                    let target_us = self.shared.seek_target_us.load(Ordering::Acquire);
                    let position = Duration::from_micros(target_us.max(0) as u64);
                    let resumed = self.shared.playing.load(Ordering::Acquire);
                    *self.shared.state.lock() = if resumed {
                        PlaybackState::Playing
                    } else {
                        PlaybackState::Paused
                    };
                    // S8: playback reinitialized by the seek (mpv
                    // `MPV_EVENT_PLAYBACK_RESTART`) — ahead of the completion
                    // so clients can detect the restart without polling.
                    self.shared.event_bus.push(EngineEvent::PlaybackRestart);
                    self.shared
                        .event_bus
                        .push(EngineEvent::SeekComplete { position });
                    tracing::info!(?position, "seek complete");
                }

                // Pace presentation to the clock before doing any work, so a
                // decode thread racing ahead can never flood the output queue
                // with frames whose time has not come (mpv: the VO thread
                // sleeps until frame->pts + duration — `vo.c` `vo_queue_frame`/
                // `wait_until` — rather than rendering eagerly).
                self.pace_frame(frame.pts_us);

                match self.renderer.render_frame(frame) {
                    Ok(out) => {
                        self.output.push(out);
                        self.pushed += 1;
                        // Pool-pressure telemetry (D3D11VA fixed-pool
                        // exhaustion watch): pushed-minus-recycled bounds the
                        // live surface census. Interval 12 (not 120): pool
                        // deaths land ~frame 80, and a coarser interval would
                        // never fire before one. Debug-level so hot paths
                        // stay quiet; the Windows box reports these lines
                        // around any future pool failure.
                        if self.pushed % 12 == 0 {
                            tracing::debug!(
                                pushed = self.pushed,
                                recycled = self.recycled.load(Ordering::Acquire),
                                frame_channel_len = self.frame_rx.len(),
                                output_len = self.output.len(),
                                recycle_backlog = self.recycle_rx.len(),
                                "pipeline depths"
                            );
                        }
                    }
                    Err(e) => {
                        if !self.warned_error {
                            self.warned_error = true;
                            self.shared
                                .event_bus
                                .push(EngineEvent::Warning(e.to_string()));
                        }
                        tracing::warn!("render skipped a frame: {e}");
                    }
                }
            }
        }
        // Frame tick (or EOF/seek completion): flush changed observed properties
        // so position/state observers track playback. mpv does the same on every
        // playloop iteration (`mp_client_send_property_changes`).
        self.flush_properties();
    }

    /// Flush changed observed properties onto the event bus (mpv
    /// `mp_client_send_property_changes`, `client.c:1755`).
    ///
    /// No-op when nothing is observed. When it runs, it emits at most one
    /// event per observer per value change (the registry tracks last values).
    fn flush_properties(&self) {
        if self.shared.properties.lock().is_empty() {
            return;
        }
        let state = *self.shared.state.lock();
        let params = self.shared.params.lock().clone();
        // No playlist queue and no media view on the render thread: the
        // queue is control-plane-only state and media snapshots refill only
        // at the FFI layer, so playlist/list observers are left untouched
        // (no emit, no `last` update) rather than fabricating values.
        let changes = self.shared.properties.lock().pump(
            &self.clock,
            &state,
            self.shared.duration_us,
            &params,
            None,
            None,
        );
        for change in changes {
            self.shared.event_bus.push(EngineEvent::PropertyChanged {
                id: change.id,
                kind: change.kind,
                value: change.value,
            });
        }
    }

    /// Wait until the clock reaches `pts_us` before presenting the frame.
    ///
    /// No-ops when the clock has never been started (e.g. tests, which drive
    /// the session without `engine_play`) and when playback is paused or shut
    /// down. The first frame of a new segment (spawn or post-seek) re-anchors
    /// the clock to its own PTS so the segment starts immediately instead of
    /// waiting out its initial PTS.
    fn pace_frame(&mut self, pts_us: i64) {
        loop {
            if !self.shared.playing.load(Ordering::Acquire)
                || self.shared.shutdown.load(Ordering::Acquire)
            {
                return;
            }
            if self.shared.seek_in_flight.load(Ordering::Acquire) {
                // A seek is in flight but its flush marker hasn't been reached
                // yet. The clock is frozen at the seek target, so any pre-seek
                // frame whose PTS lies beyond it would be paced forever (the
                // clock never advances to it) — skip pacing entirely and let
                // the loop drain toward the `SeekFlush` marker, which discards
                // this frame and re-arms the clock to the first post-seek
                // frame's PTS.
                return;
            }
            let now = self.clock.now_us();
            if now < 0 {
                // Clock not started (no `engine_play` yet) → no pacing.
                return;
            }
            if self.anchor_pending {
                self.anchor_pending = false;
                // A seek froze the clock at its target (`engine_seek`); re-anchor
                // to the first post-seek frame's PTS and unpause so playback
                // advances from here. mpv sets `playback_pts = video_pts` when
                // the first frame of a segment is displayed (`playloop.c:1135`)
                // and only then does `get_playback_time` start advancing past
                // `last_seek_pts`. `resume` is a no-op when the clock is running.
                self.clock.seek(Duration::from_micros(pts_us.max(0) as u64));
                self.clock.resume();
                continue;
            }
            if now >= pts_us {
                return;
            }
            // Slice the sleep so pause/shutdown stays responsive.
            std::thread::sleep(Duration::from_micros(((pts_us - now) as u64).min(10_000)));
        }
    }

    /// A seek has been issued: discard every pre-seek frame still in flight (the
    /// frame channel) and every pre-seek frame already rendered (the output
    /// queue), then arm the `SeekComplete` latch.
    ///
    /// Mirrors mpv's `mp_seek` → `reset_playback_state`: `mp_filter_reset`
    /// flushes the filter chain and `reset_video_state` (`video.c:107-110`)
    /// unrefs `next_frames[]` / `saved_frame`, discarding pre-seek output before
    /// the first post-seek frame can be displayed. All drops run here on the
    /// render thread, so GPU teardown happens on the owning thread.
    pub(crate) fn handle_seek_flush(&mut self) {
        // The channel behind the flush marker holds post-seek messages only
        // (single producer, FIFO: everything ahead of the marker is already
        // consumed). Drop early post-seek frames here — later ones still
        // complete the seek — but never swallow markers: a newer `SeekFlush`
        // just re-arms below, while an `EndOfStream` ends the new segment
        // (a seek to/past EOF yields no post-seek frame, so swallowing it
        // would park the state machine in `Seeking` with the decode thread
        // parked post-EOF and nothing left to complete the seek).
        let mut saw_eos = false;
        while let Ok(msg) = self.frame_rx.try_recv() {
            if matches!(msg, FrameMsg::EndOfStream) {
                self.handle_eof_marker();
                saw_eos = true;
            }
        }
        self.output.clear_and_drop();
        // The seek's flush marker has been processed: pre-seek frames can no
        // longer be confused with post-seek ones, so pacing may resume (the
        // first post-seek frame re-anchors the clock to its own PTS below).
        self.shared.seek_in_flight.store(false, Ordering::Release);
        // An EOS in the drain ended the segment instead of starting one: the
        // seek never completes, so leave `awaiting_seek` cleared (the next
        // seek re-arms it).
        self.awaiting_seek = !saw_eos;
        // The first post-seek frame re-anchors the clock to its own PTS so the
        // new segment starts immediately (the clock was already re-based to the
        // seek target by `engine_seek`; this covers segments whose keyframe is
        // ahead of the target).
        self.anchor_pending = true;
    }

    /// All frames have been presented (FIFO `EndOfStream` marker): end playback.
    ///
    /// Mirrors mpv's EOF path: the video driver only signals EOF once the final
    /// frame has been drained (`STATUS_DRAINING` → `STATUS_EOF`,
    /// `player/video.c:1092-1121`), and the last frame's duration is counted out
    /// before playback ends (`player/video.c:1098-1100`). Pacing already waited out
    /// that final frame in `pace_frame`, so this is the point where `Ended` /
    /// `EndOfFile` may be surfaced. `Ended` keeps `can_seek`/`can_play` true so
    /// a seek after EOF resumes decoding (the decode thread is parked in
    /// `wait_for_seek_or_shutdown`).
    fn handle_eof_marker(&mut self) {
        // The segment ended: no post-seek frame will complete an armed seek.
        self.awaiting_seek = false;
        *self.shared.state.lock() = PlaybackState::Ended;
        self.shared.event_bus.push(EngineEvent::EndOfFile);
        // Freeze the position at the end of the stream (mpv stops the video
        // clock at EOF; the reported position clamps to the file length —
        // `get_playback_time`, `playloop.c:573-586`).
        self.clock.pause();
        tracing::info!("end of stream: all frames presented");
    }

    /// Return a frame's GPU resources (runs its `recycle_drop` on this thread).
    fn recycle(&mut self, frame: OutputFrame) {
        if let Some(drop_fn) = frame.recycle_drop {
            drop_fn();
        }
        self.recycled.fetch_add(1, Ordering::Relaxed);
    }
}
