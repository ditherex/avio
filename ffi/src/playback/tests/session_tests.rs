//! Session + audio + seek-flush + Tier-3 unit tests: the threaded session
//! contract (roundtrip, seek, pacing, EOF, property flush, shutdown) with
//! channel-backed sources, plus the audio pump and Tier-3 probe mapping.

use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use crossbeam_channel::{Receiver, bounded};
use engine_audio::AudioPump;
use engine_core::{
    EngineError, EngineEvent, EventBus, MediaClock, PlaybackParams, PlaybackState, PropertyKind,
    PropertyRegistry,
};
use engine_decode::{AudioFrame, ColorMetadata, HwFrame};
use parking_lot::Mutex;

use super::super::*;
use super::{
    BlockingInterruptSource, RendezvousSource, TestAudioSource, TestSource, spawn_pump,
    synth_audio_frame, synth_frame,
};

/// Drive a full session end to end with synthetic software frames: decode
/// source → render thread → output queue → pop (what `engine_acquire_frame`
/// does) → recycle (what `engine_release_frame` does). Asserts the recycle
/// happens on the render thread (the `recycled` counter only increments
/// there).
#[test]
fn session_roundtrip_software_frames() {
    let (src_tx, src_rx) = bounded::<HwFrame>(8);
    let source = Box::new(TestSource {
        rx: src_rx,
        seek_count: Arc::new(AtomicUsize::new(0)),
    });

    let event_bus = Arc::new(EventBus::new(64));
    let state = Arc::new(Mutex::new(PlaybackState::Idle));
    let mut session = PlaybackSession::new(
        source,
        Arc::clone(&event_bus),
        Arc::clone(&state),
        Arc::new(Mutex::new(PropertyRegistry::new())),
        1,
        0,
        Some(1_000_000),
        Arc::new(AtomicBool::new(false)),
        Arc::new(MediaClock::new()),
        Arc::new(Mutex::new(PlaybackParams::default())),
    );

    session.set_playing(true);
    session.spawn();

    // Feed three frames, then EOF.
    for i in 0..3 {
        src_tx.send(synth_frame(i)).unwrap();
    }
    drop(src_tx);

    // Wait for all three frames to appear on the output queue.
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while session.output_len() < 3 && std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(
        session.output_len(),
        3,
        "all frames should reach the output queue"
    );

    // "Acquire" each frame and check its metadata (mirrors engine_acquire_frame).
    let mut frames = Vec::new();
    for expected in 0..3 {
        let frame = session.pop_output().expect("frame available");
        assert_eq!(frame.width, 64);
        assert_eq!(frame.height, 48);
        assert_eq!(frame.pts_seconds, (expected as f64) * 0.04);
        assert!(!frame.native_handle.is_null());
        frames.push(frame);
    }
    assert!(session.pop_output().is_none(), "queue drained");

    // "Release" each frame the way `engine_release_frame` does: hand it
    // back over the recycle channel. The drop closure must then run on the
    // render thread — the `recycled` counter only increments there.
    assert_eq!(session.recycled.load(Ordering::Relaxed), 0);
    for frame in frames {
        session.recycle_sender().send(frame).unwrap();
    }
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while session.recycled.load(Ordering::Relaxed) < 3 && std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(
        session.recycled.load(Ordering::Relaxed),
        3,
        "frames must be recycled back to the render thread"
    );

    // EOF is emitted by the *render* thread once the FIFO `EndOfStream`
    // marker arrives behind the final frame (mpv STATUS_DRAINING→STATUS_EOF).
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    let eof_event = loop {
        if let Some(ev) = event_bus.try_recv() {
            break ev;
        }
        if std::time::Instant::now() >= deadline {
            break EngineEvent::Shutdown;
        }
        std::thread::sleep(Duration::from_millis(5));
    };
    assert!(
        matches!(eof_event, EngineEvent::EndOfFile),
        "expected EndOfFile, got {eof_event:?}"
    );

    session.shutdown();
}

/// Drive a seek end to end: pre-seek frames land on the output queue, the
/// seek clears them (mirroring mpv `reset_playback_state`), exactly one
/// `SeekComplete` fires on the first post-seek frame, and the output queue
/// afterwards holds only post-seek frames.
///
/// Load-hardened like `session_coalesces_rapid_seeks` (same defect family:
/// the old 5 s sleep-polled pump flaked under full-workspace parallel load
/// — reproduced "expected exactly one SeekComplete event" under CPU
/// pressure on the unmodified test). Rendezvous pump via
/// [`RendezvousSource`] + [`spawn_pump`], failsafe-only 120 s bounds.
#[test]
fn session_seek_clears_output_and_emits_complete() {
    let (src_tx, src_rx) = bounded::<HwFrame>(8);
    let seek_count = Arc::new(AtomicUsize::new(0));
    let (seek_tx, seek_rx) = bounded::<()>(1);
    let source = Box::new(RendezvousSource {
        rx: src_rx,
        seek_count: Arc::clone(&seek_count),
        seek_notify: seek_tx,
    });

    let event_bus = Arc::new(EventBus::new(64));
    let state = Arc::new(Mutex::new(PlaybackState::Idle));
    let mut session = PlaybackSession::new(
        source,
        Arc::clone(&event_bus),
        Arc::clone(&state),
        Arc::new(Mutex::new(PropertyRegistry::new())),
        1,
        0,
        Some(1_000_000),
        Arc::new(AtomicBool::new(false)),
        Arc::new(MediaClock::new()),
        Arc::new(Mutex::new(PlaybackParams::default())),
    );

    session.set_playing(true);
    session.spawn();

    // Three pre-seek frames (pts 0.00 / 0.04 / 0.08).
    for i in 0..3 {
        src_tx.send(synth_frame(i)).unwrap();
    }
    // Failsafe-only bound: these frames must flow with live threads; the
    // deadline absorbs scheduling delay, not logic.
    let deadline = std::time::Instant::now() + Duration::from_secs(120);
    while session.output_len() < 3 && std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(session.output_len(), 3, "pre-seek frames should be queued");
    let recycled_baseline = session.recycled.load(Ordering::Relaxed);

    // Issue the seek, then pump post-seek frames (pts 10.0 + n*0.04) until
    // the decode loop has picked up the ctrl command — rendezvous, not
    // sleep-polling (see `spawn_pump`). The pump keeps running until
    // `SeekComplete` below: a fixed refill could be eaten whole by the
    // seek-flush drain when the render thread lags under load.
    session.set_seek_target(500_000);
    session.send_seek(500_000);
    let stop = Arc::new(AtomicBool::new(false));
    let pump = spawn_pump(
        src_tx.clone(),
        Arc::new(AtomicU64::new(250)),
        Arc::clone(&stop),
    );
    let landed = seek_rx.recv_timeout(Duration::from_secs(120));
    assert!(landed.is_ok(), "seek never reached the decode source");
    assert_eq!(seek_count.load(Ordering::Relaxed), 1, "exactly one seek");

    // Exactly one SeekComplete with the requested position.
    let deadline = std::time::Instant::now() + Duration::from_secs(120);
    let mut completes = 0usize;
    let mut saw_seek_complete = false;
    while std::time::Instant::now() < deadline {
        match event_bus.try_recv() {
            Some(EngineEvent::SeekComplete { position }) => {
                saw_seek_complete = true;
                assert_eq!(position, Duration::from_millis(500));
                completes += 1;
                // Keep draining briefly to catch duplicate emissions.
                std::thread::sleep(Duration::from_millis(20));
                while let Some(ev) = event_bus.try_recv() {
                    if let EngineEvent::SeekComplete { .. } = ev {
                        completes += 1;
                    }
                }
                break;
            }
            Some(_) => {}
            None => std::thread::sleep(Duration::from_millis(2)),
        }
    }
    assert!(saw_seek_complete, "expected exactly one SeekComplete event");
    assert_eq!(completes, 1, "SeekComplete must fire exactly once");

    // The seek is complete: stop the pump so the queue settles, then check
    // its contents. Every frame the pump sent carries pts >= 10.0.
    stop.store(true, Ordering::Release);
    let _ = pump.join();

    // The output queue must now hold only post-seek frames.
    let deadline = std::time::Instant::now() + Duration::from_secs(120);
    while session.output_len() < 3 && std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(session.output_len(), 3, "post-seek frames should be queued");
    let mut all_post_seek = true;
    while let Some(frame) = session.pop_output() {
        if frame.pts_seconds < 10.0 {
            all_post_seek = false;
        }
        session.recycle_sender().send(frame).unwrap();
    }
    assert!(
        all_post_seek,
        "output queue must not contain pre-seek frames after a seek"
    );
    assert_eq!(seek_count.load(Ordering::Relaxed), 1, "exactly one seek");

    // The pre-seek frames were dropped on the render thread (clear_and_drop).
    let deadline = std::time::Instant::now() + Duration::from_secs(120);
    while session.recycled.load(Ordering::Relaxed) < recycled_baseline + 3
        && std::time::Instant::now() < deadline
    {
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(
        session.recycled.load(Ordering::Relaxed) >= recycled_baseline + 3,
        "pre-seek frames must be recycled after a seek"
    );

    // Unblock the decode thread (blocked in next_frame) so it reaches EOF
    // and can observe the shutdown command — otherwise join() would hang.
    drop(src_tx);
    session.shutdown();
}

/// Pacing: with a running clock, the first frame of a segment re-anchors
/// the clock to its own PTS (presented immediately), but every subsequent
/// frame must NOT reach the output queue before its PTS and MUST be
/// presented once the clock passes it. Mirrors mpv's VO thread sleeping
/// until `frame->pts + duration` (`vo.c` `vo_queue_frame` / `wait_until`).
#[test]
fn session_paces_frames_against_clock() {
    let (src_tx, src_rx) = bounded::<HwFrame>(8);
    let source = Box::new(TestSource {
        rx: src_rx,
        seek_count: Arc::new(AtomicUsize::new(0)),
    });

    let event_bus = Arc::new(EventBus::new(64));
    let state = Arc::new(Mutex::new(PlaybackState::Idle));
    let clock = Arc::new(MediaClock::new());
    let mut session = PlaybackSession::new(
        source,
        Arc::clone(&event_bus),
        Arc::clone(&state),
        Arc::new(Mutex::new(PropertyRegistry::new())),
        1,
        0,
        Some(1_000_000),
        Arc::new(AtomicBool::new(false)),
        Arc::clone(&clock),
        Arc::new(Mutex::new(PlaybackParams::default())),
    );

    session.set_playing(true);
    session.spawn();
    clock.start(Duration::ZERO);

    // Let the threads settle, then feed two frames 0.6s apart:
    //   A pts=0.52 (re-anchors the clock, presents immediately)
    //   B pts=1.12 (must be held until the clock reaches it)
    std::thread::sleep(Duration::from_millis(50));
    src_tx.send(synth_frame(13)).unwrap();
    src_tx.send(synth_frame(28)).unwrap();

    // At t≈120ms the anchor frame is up but B must still be in the future.
    std::thread::sleep(Duration::from_millis(120));
    assert_eq!(
        session.output_len(),
        1,
        "frame B must not be presented before its PTS"
    );
    let first = session.pop_output().expect("anchor frame present");
    assert!((first.pts_seconds - 0.52).abs() < 1e-6, "anchor is frame A");

    // Once the clock passes B's PTS (0.6s after the anchor) it arrives.
    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    while session.output_len() < 1 && std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(session.output_len(), 1, "paced frame B should now be up");
    let second = session.pop_output().unwrap();
    assert!(
        (second.pts_seconds - 1.12).abs() < 1e-6,
        "second frame is B"
    );
    assert!(
        second.pts_seconds > first.pts_seconds,
        "frames must present in PTS order"
    );

    // Unblock the decode thread (blocked in next_frame) and shut down.
    drop(src_tx);
    session.shutdown();
}

/// `clamp_seek_us` mirrors mpv's clamp semantics: negative targets clamp to
/// 0 (`cmd_seek`, `command.c:5986-6025`) and targets past the end clamp to
/// the duration (`get_playback_time`, `playloop.c:573-586`).
#[test]
fn clamp_seek_us_clamps_to_playable_range() {
    assert_eq!(clamp_seek_us(-5.0, Some(1_000_000)), 0);
    assert_eq!(clamp_seek_us(0.0, Some(1_000_000)), 0);
    assert_eq!(clamp_seek_us(0.25, Some(1_000_000)), 250_000);
    assert_eq!(clamp_seek_us(2.0, Some(1_000_000)), 1_000_000);
    assert_eq!(clamp_seek_us(50.0, Some(1_000_000)), 1_000_000);
    // Unknown duration → only the lower bound is enforced.
    assert_eq!(clamp_seek_us(-1.0, None), 0);
    assert_eq!(clamp_seek_us(123.0, None), 123_000_000);
}

/// Rapid seeks must coalesce into the last target (mpv `queue_seek`
/// overwrites `mpctx->seek`, `playloop.c:454`): exactly one decoder seek,
/// one `SeekComplete` positioned at the final target.
///
/// Load-hardened: the decode loop only checks ctrl between frames, so the
/// test must pump frames until the seek lands — but the pump must not be
/// paced by sleeps or bounded by a tight wall-clock budget, both of which
/// flaked under full-workspace parallel load (5 s deadline, "seek never
/// coalesced"). Instead a feeder thread pumps with non-blocking sends
/// (never stalled by a full channel, never paced by a sleep) while this
/// thread rendezvous on the seek notification the source fires from inside
/// `seek()`. Completion is logical (the seek observably happened), and the
/// 120 s timeout is purely a failsafe against a genuine deadlock — orders
/// of magnitude above any scheduling delay.
///
/// The pump keeps running until `SeekComplete` is observed. That is load-
/// bearing, not just convenient: `handle_seek_flush` drains the whole frame
/// channel, including post-seek frames already forwarded. A fixed refill
/// (the old "send 4 frames") can be swallowed entirely by that drain when
/// the render thread lags under load, leaving the source exhausted and the
/// seek uncompletable. Continuous pumping guarantees a frame arrives after
/// any drain, so completion no longer depends on render/decode interleaving.
#[test]
fn session_coalesces_rapid_seeks() {
    let (src_tx, src_rx) = bounded::<HwFrame>(8);
    let seek_count = Arc::new(AtomicUsize::new(0));
    let (seek_tx, seek_rx) = bounded::<()>(1);
    let source = Box::new(RendezvousSource {
        rx: src_rx,
        seek_count: Arc::clone(&seek_count),
        seek_notify: seek_tx,
    });

    let event_bus = Arc::new(EventBus::new(64));
    let state = Arc::new(Mutex::new(PlaybackState::Idle));
    let mut session = PlaybackSession::new(
        source,
        Arc::clone(&event_bus),
        Arc::clone(&state),
        Arc::new(Mutex::new(PropertyRegistry::new())),
        1,
        0,
        Some(1_000_000),
        Arc::new(AtomicBool::new(false)),
        Arc::new(MediaClock::new()),
        Arc::new(Mutex::new(PlaybackParams::default())),
    );

    session.set_playing(true);
    session.spawn();

    // Queue three seeks before any frame wakes the decode thread, so all
    // three sit in the ctrl channel together.
    session.set_seek_target(2_500_000);
    session.send_seek(500_000);
    session.send_seek(1_500_000);
    session.send_seek(2_500_000);

    // Pump frames until the decode loop picks up the coalesced ctrl batch.
    // See `spawn_pump`: no sleep pacing, no tight wall-clock budget; the
    // main thread rendezvous on the seek notification below.
    let next_n = Arc::new(AtomicU64::new(250));
    let stop = Arc::new(AtomicBool::new(false));
    let pump = spawn_pump(src_tx.clone(), Arc::clone(&next_n), Arc::clone(&stop));
    let coalesced = seek_rx.recv_timeout(Duration::from_secs(120));
    assert!(
        coalesced.is_ok(),
        "seek never coalesced: decode thread never picked up the ctrl batch"
    );
    assert_eq!(
        seek_count.load(Ordering::Relaxed),
        1,
        "three queued seeks must collapse into one decoder seek"
    );

    // Exactly one SeekComplete, positioned at the *last* target. The pump
    // keeps running until it is observed (see doc comment): a fixed refill
    // could be eaten whole by the seek-flush drain under render lag. The
    // 120 s bound is a failsafe only (`EventBus` offers `try_recv`, so this
    // stays a poll, but completion itself is interleaving-proof).
    let deadline = std::time::Instant::now() + Duration::from_secs(120);
    let mut completes = 0usize;
    let mut saw = false;
    while std::time::Instant::now() < deadline {
        match event_bus.try_recv() {
            Some(EngineEvent::SeekComplete { position }) => {
                assert_eq!(position, Duration::from_millis(2500));
                saw = true;
                completes += 1;
                std::thread::sleep(Duration::from_millis(20));
                while let Some(ev) = event_bus.try_recv() {
                    if let EngineEvent::SeekComplete { .. } = ev {
                        completes += 1;
                    }
                }
                break;
            }
            Some(_) => {}
            None => std::thread::sleep(Duration::from_millis(2)),
        }
    }
    assert!(saw, "expected a SeekComplete");
    assert_eq!(completes, 1, "SeekComplete must fire exactly once");

    // Stop the pump (its clone of src_tx dies with the thread), then shut
    // down. Decode exits via the ctrl Shutdown, not src disconnect.
    stop.store(true, Ordering::Release);
    let _ = pump.join();
    drop(src_tx);
    session.shutdown();
}

/// Regression test for the seek/pacing deadlock: a seek freezes the clock
/// at its target, but the decode thread races up to `CAP` frames ahead, so
/// a pre-seek frame can carry a PTS *beyond* the target. Without the
/// `seek_in_flight` pacing gate such a frame is paced against the frozen
/// clock forever, the render thread never reaches the `SeekFlush` marker
/// behind it, and the seek never completes.
#[test]
fn session_seek_past_prefetch_does_not_deadlock() {
    let (src_tx, src_rx) = bounded::<HwFrame>(8);
    let seek_count = Arc::new(AtomicUsize::new(0));
    let source = Box::new(TestSource {
        rx: src_rx,
        seek_count: Arc::clone(&seek_count),
    });

    let event_bus = Arc::new(EventBus::new(64));
    let state = Arc::new(Mutex::new(PlaybackState::Idle));
    let clock = Arc::new(MediaClock::new());
    let mut session = PlaybackSession::new(
        source,
        Arc::clone(&event_bus),
        Arc::clone(&state),
        Arc::new(Mutex::new(PropertyRegistry::new())),
        1,
        0,
        Some(1_000_000),
        Arc::new(AtomicBool::new(false)),
        Arc::clone(&clock),
        Arc::new(Mutex::new(PlaybackParams::default())),
    );

    session.set_playing(true);
    session.spawn();
    clock.start(Duration::ZERO);

    // Present three frames (pts 0.0 / 0.04 / 0.08) under normal pacing.
    for i in 0..3 {
        src_tx.send(synth_frame(i)).unwrap();
    }
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while session.output_len() < 3 && std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(session.output_len(), 3, "pre-seek frames should be queued");

    // Simulate `engine_seek(0.12)`: freeze the clock at the target and arm
    // the pacing gate, exactly as the C layer does.
    clock.seek(Duration::from_micros(120_000));
    clock.pause();
    session.set_seek_target(120_000);
    session.begin_seek();
    session.send_seek(120_000);

    // A pre-seek frame already past the target (pts 0.40) sits ahead of the
    // flush marker in the frame channel. Before the fix this frame stalled
    // the render thread in `pace_frame` (the frozen clock never reaches
    // 0.40), so the `SeekFlush` behind it was never processed.
    src_tx.send(synth_frame(10)).unwrap();

    // Feed more frames until the decode loop picks up the ctrl seek and
    // pushes the flush marker (the decode loop only checks ctrl between
    // frames). The frame that lands the seek is consumed *before* the seek
    // is handled, so top up with a few more so the flush marker has
    // post-seek frames behind it.
    let mut n = 11u64;
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while seek_count.load(Ordering::Relaxed) == 0 {
        assert!(
            std::time::Instant::now() < deadline,
            "seek never reached the decode source"
        );
        src_tx.send(synth_frame(n)).unwrap();
        n += 1;
        std::thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(seek_count.load(Ordering::Relaxed), 1);
    for _ in 0..4 {
        src_tx.send(synth_frame(n)).unwrap();
        n += 1;
    }

    // The first post-seek frame re-anchors the clock and completes the seek
    // with the requested position. A hang here (5s deadline) is the bug.
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    let mut saw = false;
    while std::time::Instant::now() < deadline {
        match event_bus.try_recv() {
            Some(EngineEvent::SeekComplete { position }) => {
                assert_eq!(position, Duration::from_millis(120));
                saw = true;
                break;
            }
            Some(_) => {}
            None => std::thread::sleep(Duration::from_millis(2)),
        }
    }
    assert!(
        saw,
        "seek must complete despite a pre-seek frame past the target"
    );

    drop(src_tx);
    session.shutdown();
}

/// EOF must be surfaced by the *render* thread only after the final frame
/// was presented (mpv STATUS_DRAINING→STATUS_EOF, `player/video.c:1092-1121`),
/// not when the decoder merely runs dry. With a running clock and frames
/// spaced 0.4s apart, no EOF may appear before the last frame's PTS.
#[test]
fn session_emits_eof_after_last_frame_presented() {
    let (src_tx, src_rx) = bounded::<HwFrame>(8);
    let source = Box::new(TestSource {
        rx: src_rx,
        seek_count: Arc::new(AtomicUsize::new(0)),
    });

    let event_bus = Arc::new(EventBus::new(64));
    let state = Arc::new(Mutex::new(PlaybackState::Idle));
    let clock = Arc::new(MediaClock::new());
    let mut session = PlaybackSession::new(
        source,
        Arc::clone(&event_bus),
        Arc::clone(&state),
        Arc::new(Mutex::new(PropertyRegistry::new())),
        1,
        0,
        Some(1_000_000),
        Arc::new(AtomicBool::new(false)),
        Arc::clone(&clock),
        Arc::new(Mutex::new(PlaybackParams::default())),
    );

    session.set_playing(true);
    session.spawn();
    clock.start(Duration::ZERO);

    // Feed two frames whose PTS are 0.4s apart: A=0.20 (anchor), B=0.60.
    std::thread::sleep(Duration::from_millis(50));
    src_tx.send(synth_frame(5)).unwrap();
    src_tx.send(synth_frame(15)).unwrap();
    drop(src_tx);

    // Wait for the anchor frame to be presented (immediately, re-anchored).
    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    while session.output_len() == 0 && std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(session.output_len(), 1, "anchor frame presented");
    // B is 0.4s in the future, and the EOF marker is FIFO *behind* B, so no
    // EOF may be visible yet.
    let mut eof_yet = false;
    while let Some(ev) = event_bus.try_recv() {
        if matches!(ev, EngineEvent::EndOfFile) {
            eof_yet = true;
        }
    }
    assert!(
        !eof_yet,
        "EOF must not fire before the final frame is presented"
    );
    assert_eq!(session.output_len(), 1, "frame B must still be pacing");
    let first = session.pop_output().unwrap();
    assert!((first.pts_seconds - 0.20).abs() < 1e-6, "first frame is A");

    // Only once the clock passes B's PTS (0.6s) is B presented, and only
    // then does the render thread surface EndOfFile.
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    let eof = loop {
        if let Some(ev) = event_bus.try_recv() {
            if matches!(ev, EngineEvent::EndOfFile) {
                break true;
            }
        }
        if std::time::Instant::now() >= deadline {
            break false;
        }
        std::thread::sleep(Duration::from_millis(5));
    };
    assert!(eof, "EndOfFile must fire after the last frame is presented");

    assert_eq!(
        session.output_len(),
        1,
        "both frames must have been presented"
    );
    assert_eq!(
        *state.lock(),
        PlaybackState::Ended,
        "state must be Ended at EOF"
    );
    let last = session.pop_output().unwrap();
    assert!((last.pts_seconds - 0.60).abs() < 1e-6, "final frame is B");
    assert!(session.pop_output().is_none(), "queue fully drained");

    session.shutdown();
}

/// Observed properties are flushed by the render thread on each tick:
/// registering for `state` yields an initial event plus one per transition,
/// with no duplicates (mpv `mpv_observe_property` + per-playloop flush,
/// `mp_client_send_property_changes`). Drive the session to EOF (state
/// Idle → Ended) and check exactly those two State events arrive.
#[test]
fn session_flushes_observed_property_changes() {
    let (src_tx, src_rx) = bounded::<HwFrame>(8);
    let source = Box::new(TestSource {
        rx: src_rx,
        seek_count: Arc::new(AtomicUsize::new(0)),
    });

    let event_bus = Arc::new(EventBus::new(64));
    let state = Arc::new(Mutex::new(PlaybackState::Idle));
    let clock = Arc::new(MediaClock::new());
    let properties = Arc::new(Mutex::new(PropertyRegistry::new()));
    properties.lock().observe(77, PropertyKind::State);

    let mut session = PlaybackSession::new(
        source,
        Arc::clone(&event_bus),
        Arc::clone(&state),
        Arc::clone(&properties),
        1,
        0,
        Some(1_000_000),
        Arc::new(AtomicBool::new(false)),
        Arc::clone(&clock),
        Arc::new(Mutex::new(PlaybackParams::default())),
    );

    session.set_playing(true);
    session.spawn();

    // Feed two frames; the clock is never started, so `pace_frame` no-ops
    // and both present immediately, keeping this test cheap (no real-time
    // pacing) while still exercising the per-tick property flush.
    src_tx.send(synth_frame(5)).unwrap();
    src_tx.send(synth_frame(15)).unwrap();
    drop(src_tx);

    // Wait for the render thread to reach EOF (which sets state Ended).
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        if matches!(*state.lock(), PlaybackState::Ended) {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "state never reached Ended"
        );
        std::thread::sleep(Duration::from_millis(5));
    }

    // Settle, then collect every State property event.
    std::thread::sleep(Duration::from_millis(50));
    let mut values: Vec<f64> = Vec::new();
    while let Some(ev) = event_bus.try_recv() {
        if let EngineEvent::PropertyChanged { id, kind, value } = ev {
            assert_eq!(id, 77, "event carries the observer id");
            assert_eq!(kind, PropertyKind::State);
            values.push(value);
        }
    }

    // Idle (initial, forced on observe) then Ended at EOF — each distinct
    // value emitted at most once.
    assert_eq!(
        values,
        vec![
            PlaybackState::Idle.to_c_code() as f64,
            PlaybackState::Ended.to_c_code() as f64,
        ],
        "expected initial State event then the EOF transition, no duplicates"
    );

    session.shutdown();
}

/// A `shutdown()` while the decode thread is blocked in `next_frame` must
/// return promptly: the interrupt flag unblocks the source (for the FFmpeg
/// path this is the `AVIOInterruptCB`, which aborts `av_read_frame`), the
/// decode loop treats `DecodeError::Interrupted` as a clean stop, and
/// `join` does not hang.
#[test]
fn session_shutdown_interrupts_blocked_source() {
    let interrupt = Arc::new(AtomicBool::new(false));
    let (src_tx, src_rx) = bounded::<HwFrame>(8);
    let source = Box::new(BlockingInterruptSource {
        rx: src_rx,
        interrupt: Arc::clone(&interrupt),
    });

    let event_bus = Arc::new(EventBus::new(64));
    let state = Arc::new(Mutex::new(PlaybackState::Idle));
    let mut session = PlaybackSession::new(
        source,
        Arc::clone(&event_bus),
        Arc::clone(&state),
        Arc::new(Mutex::new(PropertyRegistry::new())),
        1,
        0,
        Some(1_000_000),
        Arc::clone(&interrupt),
        Arc::new(MediaClock::new()),
        Arc::new(Mutex::new(PlaybackParams::default())),
    );

    session.set_playing(true);
    session.spawn();

    // No frames are fed: the decode thread is blocked inside next_frame.
    // Give it a moment to reach the blocked state.
    std::thread::sleep(Duration::from_millis(100));

    // shutdown() sets the interrupt flag and must return within a bounded
    // time — a hang here would be the bug under test.
    let started = std::time::Instant::now();
    session.shutdown();
    let elapsed = started.elapsed();
    assert!(
        elapsed < Duration::from_secs(5),
        "shutdown blocked for {elapsed:?}: decode thread never left next_frame"
    );

    drop(src_tx);
}

fn attach_null_audio(
    session: &mut PlaybackSession,
    rx: Receiver<AudioFrame>,
    seek_count: Arc<AtomicUsize>,
    clock: &Arc<MediaClock>,
) {
    use engine_audio::NullBackend;
    let pump = AudioPump::new(Box::new(NullBackend::new()), Arc::clone(clock));
    session.attach_audio(Box::new(TestAudioSource { rx, seek_count }), pump);
}

/// Audio without video wiring is a no-op session: no pump, no progress.
#[test]
fn session_without_audio_reports_no_progress() {
    let (_src_tx, src_rx) = bounded::<HwFrame>(8);
    let source = Box::new(TestSource {
        rx: src_rx,
        seek_count: Arc::new(AtomicUsize::new(0)),
    });
    let session = PlaybackSession::new(
        source,
        Arc::new(EventBus::new(64)),
        Arc::new(Mutex::new(PlaybackState::Idle)),
        Arc::new(Mutex::new(PropertyRegistry::new())),
        1,
        0,
        Some(1_000_000),
        Arc::new(AtomicBool::new(false)),
        Arc::new(MediaClock::new()),
        Arc::new(Mutex::new(PlaybackParams::default())),
    );
    assert!(!session.has_audio());
    assert_eq!(session.audio_frames_written(), None);
}

/// End-to-end audio flow on the decode thread: decoded frames reach the
/// (null) backend, the progress counter observes them, and the audio
/// tail keeps draining after video already hit EOF (the parked loop
/// services audio while waiting for a seek or shutdown).
#[test]
fn session_pumps_audio_frames_to_backend() {
    let (vid_tx, vid_rx) = bounded::<HwFrame>(8);
    let (aud_tx, aud_rx) = bounded::<AudioFrame>(8);
    let source = Box::new(TestSource {
        rx: vid_rx,
        seek_count: Arc::new(AtomicUsize::new(0)),
    });

    let event_bus = Arc::new(EventBus::new(64));
    let state = Arc::new(Mutex::new(PlaybackState::Idle));
    let clock = Arc::new(MediaClock::new());
    let mut session = PlaybackSession::new(
        source,
        Arc::clone(&event_bus),
        Arc::clone(&state),
        Arc::new(Mutex::new(PropertyRegistry::new())),
        1,
        1,
        Some(1_000_000),
        Arc::new(AtomicBool::new(false)),
        Arc::clone(&clock),
        Arc::new(Mutex::new(PlaybackParams::default())),
    );
    attach_null_audio(&mut session, aud_rx, Arc::new(AtomicUsize::new(0)), &clock);
    assert!(session.has_audio());

    session.set_playing(true);
    session.spawn();

    // One video frame, then video EOF. Three 100 ms audio frames whose
    // tail outlives the video stream.
    vid_tx.send(synth_frame(0)).unwrap();
    drop(vid_tx);
    for i in 0..3 {
        aud_tx
            .send(synth_audio_frame((i as i64) * 100_000, 4800))
            .unwrap();
    }
    drop(aud_tx);

    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        if session.audio_frames_written() == Some(3) {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "audio frames never reached the backend"
        );
        std::thread::sleep(Duration::from_millis(5));
    }

    // No audio error may have fired (a decode error would warn and
    // unwire audio, failing the count above — but assert the bus carries
    // no audio warning explicitly).
    while let Some(ev) = event_bus.try_recv() {
        assert!(
            !matches!(ev, EngineEvent::Warning(_)),
            "unexpected warning during audio flow: {ev:?}"
        );
    }

    session.shutdown();
}

/// `do_seek` repositions the audio source, resets the pump (delay back
/// to zero, queue empty), un-EOFs both sides, and still emits the
/// video `SeekFlush` marker first. Deterministic: no threads, the
/// decode thread under test is driven by hand.
#[test]
fn audio_seek_resets_pump_and_repositions_source() {
    use engine_audio::NullBackend;

    let (frame_tx, frame_rx) = bounded::<FrameMsg>(8);
    let (_ctrl_tx, ctrl_rx) = bounded::<PlaybackCommand>(8);
    let (_state_tx, state_rx) = bounded::<()>(1);
    let (_aud_tx, aud_rx) = bounded::<AudioFrame>(8);
    let event_bus = Arc::new(EventBus::new(64));
    let state = Arc::new(Mutex::new(PlaybackState::Seeking));
    let clock = Arc::new(MediaClock::new());
    let shared = Arc::new(Shared {
        playing: AtomicBool::new(true),
        shutdown: AtomicBool::new(false),
        state: Arc::clone(&state),
        event_bus: Arc::clone(&event_bus),
        seek_target_us: AtomicI64::new(500_000),
        seek_in_flight: AtomicBool::new(true),
        clock: Arc::clone(&clock),
        properties: Arc::new(Mutex::new(PropertyRegistry::new())),
        duration_us: Some(1_000_000),
        params: Arc::new(Mutex::new(PlaybackParams::default())),
    });

    let video_seeks = Arc::new(AtomicUsize::new(0));
    let audio_seeks = Arc::new(AtomicUsize::new(0));
    let (_vid_tx, vid_rx) = bounded::<HwFrame>(8);

    // Pre-fill the pump with 200 ms of audio so the reset is observable.
    let mut pump = AudioPump::new(Box::new(NullBackend::new()), Arc::clone(&clock));
    pump.sync_playing(true);
    pump.feed(synth_audio_frame(0, 4800));
    pump.feed(synth_audio_frame(100_000, 4800));
    pump.poll_delay();
    assert!((pump.delay_seconds() - 0.2).abs() < 1e-9);

    let mut thread = DecodeThread {
        source: Box::new(TestSource {
            rx: vid_rx,
            seek_count: Arc::clone(&video_seeks),
        }),
        audio_source: Some(Box::new(TestAudioSource {
            rx: aud_rx,
            seek_count: Arc::clone(&audio_seeks),
        })),
        audio_pump: Some(pump),
        frame_tx,
        ctrl_rx,
        state_rx,
        shared,
        eof_reported: true,
        audio_eof_reported: true,
    };

    thread.do_seek(500_000);

    assert_eq!(video_seeks.load(Ordering::Relaxed), 1);
    assert_eq!(audio_seeks.load(Ordering::Relaxed), 1);
    assert!(!thread.eof_reported);
    assert!(!thread.audio_eof_reported);
    // Pump reset: device buffers cleared, queue empty, sync re-based.
    let pump = thread.audio_pump.as_mut().expect("pump wired");
    pump.poll_delay();
    assert_eq!(pump.delay_seconds(), 0.0);
    assert_eq!(pump.queued(), 0);
    assert_eq!(pump.written_pts_us(), 0);
    // The video flush marker still goes out on the FIFO channel.
    assert!(matches!(frame_rx.try_recv(), Ok(FrameMsg::SeekFlush)));
}

/// A seek to/past EOF queues `EndOfStream` behind the `SeekFlush` marker.
/// The flush drain must surface that marker (state `Ended` + `EndOfFile`),
/// not swallow it: a swallowed EOS leaves the state machine in `Seeking`
/// with the decode thread parked post-EOF and no frame left to complete
/// the seek (review finding TODO NEXT-1).
#[test]
fn seek_flush_preserves_eos_marker() {
    let (frame_tx, frame_rx) = bounded::<FrameMsg>(8);
    let (_recycle_tx, recycle_rx) = bounded::<OutputFrame>(16);
    let (_shutdown_tx, shutdown_rx) = bounded::<()>(1);
    let (_state_tx, state_rx) = bounded::<()>(1);
    let event_bus = Arc::new(EventBus::new(64));
    let state = Arc::new(Mutex::new(PlaybackState::Seeking));
    let clock = Arc::new(MediaClock::new());
    let shared = Arc::new(Shared {
        playing: AtomicBool::new(true),
        shutdown: AtomicBool::new(false),
        state: Arc::clone(&state),
        event_bus: Arc::clone(&event_bus),
        seek_target_us: AtomicI64::new(1_000_000),
        seek_in_flight: AtomicBool::new(true),
        clock: Arc::clone(&clock),
        properties: Arc::new(Mutex::new(PropertyRegistry::new())),
        duration_us: Some(1_000_000),
        params: Arc::new(Mutex::new(PlaybackParams::default())),
    });
    let mut render = RenderThread {
        frame_rx,
        recycle_rx,
        shutdown_rx,
        state_rx,
        output: Arc::new(OutputQueue::new(OUTPUT_QUEUE_DEPTH)),
        shared,
        renderer: Renderer::new(),
        awaiting_seek: false,
        anchor_pending: false,
        warned_error: false,
        recycled: Arc::new(AtomicUsize::new(0)),
        pushed: 0,
        clock,
    };

    // One early post-seek frame plus the segment's EOS, queued behind the
    // (already consumed) flush marker — the exact seek-to-EOF interleaving.
    frame_tx.send(FrameMsg::Frame(synth_frame(7))).unwrap();
    frame_tx.send(FrameMsg::EndOfStream).unwrap();
    render.handle_seek_flush();

    assert_eq!(*state.lock(), PlaybackState::Ended);
    assert!(
        !render.awaiting_seek,
        "EOS ends the segment: no seek is armed"
    );
    match event_bus.try_recv() {
        Some(EngineEvent::EndOfFile) => {}
        other => panic!("expected EndOfFile, got {other:?}"),
    }
}

/// Tier-3 probe order (docs/29 §2a slot beside the docs/14 Tier-0→1→2
/// decode order): an attached pipeline wins; else an attached presenter;
/// else the legacy passthrough. Pure — runs headlessly on every config.
#[test]
fn tier3_probe_order_prefers_gpu_then_cpu_then_passthrough() {
    assert_eq!(
        probe_present_tier(true, true),
        PresentTier::GpuUpload,
        "a GPU path never sinks to the CPU presenter"
    );
    assert_eq!(probe_present_tier(true, false), PresentTier::GpuUpload);
    assert_eq!(
        probe_present_tier(false, true),
        PresentTier::CpuPresent,
        "no pipeline + attached presenter selects Tier 3"
    );
    assert_eq!(probe_present_tier(false, false), PresentTier::Passthrough);
}

/// Tier-3 format gate (docs/14 §5 v1 gate): NV12/P010 accepted, everything
/// else fails closed as `InteropError` so the caller falls through —
/// never silent, never a panic. Runs headlessly on every config.
#[test]
fn tier3_format_gate_accepts_nv12_p010_only() {
    use engine_decode::CpuFrame;
    assert_eq!(
        tier3_upload_format(CpuFrame::PIX_FMT_NV12).expect("NV12"),
        Tier3Format::Nv12
    );
    assert_eq!(
        tier3_upload_format(CpuFrame::PIX_FMT_P010).expect("P010"),
        Tier3Format::P010
    );
    for pix_fmt in [0, 1, 22, 24, 157, 159, -1, 999] {
        let err = tier3_upload_format(pix_fmt).expect_err("must reject");
        assert!(
            matches!(err, EngineError::InteropError(_)),
            "wrong variant for pix_fmt {pix_fmt}: {err}"
        );
        assert!(
            err.to_string().contains("NV12/P010"),
            "diagnostic must name the gate: {err}"
        );
    }
}

/// Tier-3 argument routing (docs/29 §2a): `CpuFrame` planes/strides/dims
/// reach the present-side `present_nv12` / `present_p010` entries verbatim
/// — padded strides preserved, never re-derived. Runs headlessly on
/// every config.
#[test]
fn tier3_present_args_route_planes_strides_dims() {
    use engine_decode::CpuFrame;
    let cpu = CpuFrame::new(
        8,
        4,
        CpuFrame::PIX_FMT_NV12,
        [vec![0x11u8; 12 * 4], vec![0x22u8; 12 * 2]],
        [12, 12],
        ColorMetadata::default(),
        777,
    )
    .expect("synthetic CpuFrame must validate");
    let (y_plane, y_stride, uv_plane, uv_stride, width, height) = tier3_present_args(&cpu);
    assert_eq!((y_stride, uv_stride, width, height), (12, 12, 8, 4));
    assert_eq!(y_plane.len(), 12 * 4);
    assert_eq!(uv_plane.len(), 12 * 2);
    assert!(y_plane.iter().all(|&b| b == 0x11));
    assert!(uv_plane.iter().all(|&b| b == 0x22));
}

/// Without an attached presenter the Tier-3 branch is unreachable and
/// `render_software` keeps the legacy contract: passthrough succeeds,
/// exactly one warn fires, the second frame stays silent. Runs on every
/// config AND every `cpu-present` gate state (the presenter stays `None`
/// until the Mode-B spawn wiring lands) — this is the "default builds
/// behave exactly as before" pin.
#[test]
fn tier3_without_presenter_matches_legacy_passthrough() {
    let mut renderer = Renderer::new();
    #[cfg(feature = "cpu-present")]
    assert!(
        renderer.cpu_presenter.is_none(),
        "no spawn wiring yet: Tier-3 must stay disengaged"
    );
    assert!(!renderer.warned_software);
    let out = renderer
        .render_software(synth_frame(9))
        .expect("passthrough must succeed");
    assert!(renderer.warned_software);
    assert!(!out.native_handle.is_null());
    assert_eq!((out.width, out.height), (64, 48));
    assert_eq!(out.pts_seconds, 9.0 * 40_000.0 / 1_000_000.0);
    assert!(out.d3d_frame.is_none());
    assert!(out.recycle_drop.is_some());
    // Second frame: warned-once stays silent but still passes through.
    let out2 = renderer
        .render_software(synth_frame(10))
        .expect("passthrough must succeed");
    assert_eq!(out2.pts_seconds, 10.0 * 40_000.0 / 1_000_000.0);
}

/// `present_tier3` without an attached presenter fails clean (never a
/// panic, never silent): the `InvalidState` names the missing attachment.
/// The engage path with a live presenter is display-gated (no OS window
/// in this VM — box remainder, never attempted here).
#[cfg(feature = "cpu-present")]
#[test]
fn tier3_engage_without_presenter_fails_clean() {
    let mut renderer = Renderer::new();
    let err = renderer
        .present_tier3(&synth_frame(0))
        .err()
        .expect("must fail without a presenter");
    let msg = err.to_string();
    assert!(
        matches!(err, EngineError::InvalidState(_)),
        "wrong variant: {msg}"
    );
    assert!(
        msg.contains("no presenter"),
        "diagnostic must name the fix: {msg}"
    );
}

/// Contract the macOS `upload_readback_to_metal` tail relies on: the
/// per-plane helper rejects null device/queue/texture pointers via its
/// null guard before any dereference — fail-clean, never success, never
/// a panic. Runs here against the stub arm (identical signature to the
/// live arm, verified in `gpu-metal/src/upload.rs`); the macOS tail
/// passes the same nulls until the Phase-3 device/cache wiring provides
/// live handles. Never executes GPU work on any config.
#[test]
fn metal_upload_helper_nulls_fail_closed() {
    use engine_gpu_metal::upload::{
        blit_copy_for_plane, upload_plan_for_frame, upload_plane_to_texture, UploadPixelFormat,
    };

    let plan =
        upload_plan_for_frame(UploadPixelFormat::Nv12, 8, 4).expect("plan must validate");
    for plane in 0..2 {
        let copy = blit_copy_for_plane(&plan, plane).expect("plane < 2");
        let staging = vec![0u8; copy.source_bytes_per_image];
        assert!(
            !staging.is_empty(),
            "synthetic staging must be non-empty (dims are nonzero even)"
        );
        // SAFETY: `staging` holds exactly `source_bytes_per_image` live
        // bytes for the call duration; the three nulls are rejected by
        // the helper's guard before any dereference (both arms), so no
        // Metal work happens and no UB occurs.
        let err = unsafe {
            upload_plane_to_texture(
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &copy,
                staging.as_ptr(),
            )
        }
        .err()
        .expect("null handles must fail, never succeed");
        assert!(
            !err.to_string().is_empty(),
            "failure must carry a diagnostic"
        );
    }
}
