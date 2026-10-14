//! Shared unit-test helpers for the playback pipeline: synthetic frames,
//! channel-backed [`DecodeSource`](super::super::DecodeSource) substitutes,
//! and the seek-test frame pump.

use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::Duration;

use crossbeam_channel::{Receiver, Sender};
use engine_decode::{AudioFrame, ColorMetadata, DecodeError, HwFrame, HwSurfaceHandle};

use super::{AudioDecodeSource, DecodeSource};

pub(crate) mod render_tests;
pub(crate) mod session_tests;

/// Synthetic decoded frame with a unique PTS/frame number.
fn synth_frame(frame_number: u64) -> HwFrame {
    HwFrame::new(
        HwSurfaceHandle::Software {
            width: 64,
            height: 48,
            pix_fmt: 0,
        },
        (frame_number * 40_000) as i64,
        40_000,
        64,
        48,
        frame_number,
        ColorMetadata::default(),
    )
}

/// Synthetic NVDEC frame (Linux-only handle). No live AVFrame guard, so
/// the Tier-1 layout extraction would fail downstream — but the dispatch
/// and pipeline gates run first, which is what these tests pin.
#[cfg(target_os = "linux")]
fn synth_nvdec_frame(frame_number: u64) -> HwFrame {
    HwFrame::new(
        HwSurfaceHandle::Nvdec { cu_device_ptr: 0 },
        (frame_number * 40_000) as i64,
        40_000,
        64,
        48,
        frame_number,
        ColorMetadata::default(),
    )
}

/// Synthetic VAAPI frame (Linux-only handle). No DRM fd behind it, so
/// every render path fails cleanly — the warning-discipline probe below.
#[cfg(target_os = "linux")]
fn synth_vaapi_frame(frame_number: u64) -> HwFrame {
    HwFrame::new(
        HwSurfaceHandle::Vaapi {
            surface_id: 1,
            drm_device_fd: -1,
        },
        (frame_number * 40_000) as i64,
        40_000,
        64,
        48,
        frame_number,
        ColorMetadata::default(),
    )
}

/// Synthetic decoded audio frame: S16 stereo @ 48 kHz.
fn synth_audio_frame(pts_us: i64, nb_samples: u32) -> AudioFrame {
    AudioFrame {
        pts_us,
        sample_rate: 48_000,
        channels: 2,
        sample_fmt: 1, // AV_SAMPLE_FMT_S16
        nb_samples,
        data: vec![0u8; (nb_samples * 2 * 2) as usize],
        frame_number: 0,
    }
}

/// [`AudioDecodeSource`] backed by a channel: blocks on
/// `next_audio_frame` like a real decoder, reports EOF when the channel
/// is disconnected. Tracks seeks like [`TestSource`] does for video.
struct TestAudioSource {
    rx: Receiver<AudioFrame>,
    seek_count: Arc<AtomicUsize>,
}

impl AudioDecodeSource for TestAudioSource {
    fn next_audio_frame(&mut self) -> Result<Option<AudioFrame>, DecodeError> {
        match self.rx.recv() {
            Ok(frame) => Ok(Some(frame)),
            Err(_) => Ok(None),
        }
    }

    fn seek(&mut self, _target_us: i64) -> Result<(), DecodeError> {
        self.seek_count.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }
}

/// Test [`DecodeSource`] backed by a channel: blocks on `next_frame` like a
/// real decoder, reports EOF when the channel is disconnected. Tracks how
/// many times `seek` was called so tests can observe the seek arriving at
/// the source.
struct TestSource {
    rx: Receiver<HwFrame>,
    seek_count: Arc<AtomicUsize>,
}

/// Spawn a frame-pump thread for seek tests. The decode loop only checks
/// ctrl between frames, so frames must flow until the seek lands — and must
/// keep flowing until `SeekComplete` is observed, because
/// `handle_seek_flush` drains the whole frame channel: a fixed refill can
/// be swallowed whole when the render thread lags under load, leaving the
/// source exhausted and the seek uncompletable. Sends park (up to 10 ms)
/// instead of spinning when the channel is full, so the pump never burns a
/// core under load; completion is always driven by rendezvous
/// ([`RendezvousSource`]) or event observation, never by pump pacing.
fn spawn_pump(
    src_tx: Sender<HwFrame>,
    next_n: Arc<AtomicU64>,
    stop: Arc<AtomicBool>,
) -> JoinHandle<()> {
    std::thread::Builder::new()
        .name("seek-test-pump".into())
        .spawn(move || {
            while !stop.load(Ordering::Acquire) {
                let n = next_n.fetch_add(1, Ordering::Relaxed);
                match src_tx.send_timeout(synth_frame(n), Duration::from_millis(10)) {
                    Ok(()) => {}
                    Err(crossbeam_channel::SendTimeoutError::Timeout(_)) => {}
                    // Decode thread gone: nothing left to pump for.
                    Err(crossbeam_channel::SendTimeoutError::Disconnected(_)) => return,
                }
            }
        })
        .expect("failed to spawn pump thread")
}

/// [`TestSource`] plus a rendezvous: fires `seek_notify` from inside
/// `seek()` so a test can block on the seek observably happening instead
/// of sleep-polling a counter against a wall-clock deadline. Used by
/// `session_coalesces_rapid_seeks`, which must survive full-workspace
/// parallel test load.
struct RendezvousSource {
    rx: Receiver<HwFrame>,
    seek_count: Arc<AtomicUsize>,
    seek_notify: Sender<()>,
}

impl DecodeSource for RendezvousSource {
    fn next_frame(&mut self) -> Result<Option<HwFrame>, DecodeError> {
        match self.rx.recv() {
            Ok(frame) => Ok(Some(frame)),
            Err(_) => Ok(None),
        }
    }

    fn seek(&mut self, _target_us: i64) -> Result<(), DecodeError> {
        self.seek_count.fetch_add(1, Ordering::Relaxed);
        // Non-blocking: the rendezvous must never stall the decode thread,
        // even if a second seek somehow arrived before the test collected
        // the first notification.
        let _ = self.seek_notify.try_send(());
        Ok(())
    }
}

/// A source whose `next_frame` blocks forever unless the shared interrupt
/// flag is set — the synthetic equivalent of a decode thread stuck in
/// FFmpeg I/O that the `AVIOInterruptCB` must abort.
struct BlockingInterruptSource {
    rx: Receiver<HwFrame>,
    interrupt: Arc<AtomicBool>,
}

impl DecodeSource for BlockingInterruptSource {
    fn next_frame(&mut self) -> Result<Option<HwFrame>, DecodeError> {
        loop {
            match self.rx.recv_timeout(Duration::from_millis(10)) {
                Ok(frame) => return Ok(Some(frame)),
                Err(crossbeam_channel::RecvTimeoutError::Timeout) => {
                    if self.interrupt.load(Ordering::Acquire) {
                        return Err(DecodeError::Interrupted);
                    }
                }
                Err(crossbeam_channel::RecvTimeoutError::Disconnected) => return Ok(None),
            }
        }
    }

    fn seek(&mut self, _target_us: i64) -> Result<(), DecodeError> {
        Ok(())
    }
}

impl DecodeSource for TestSource {
    fn next_frame(&mut self) -> Result<Option<HwFrame>, DecodeError> {
        match self.rx.recv() {
            Ok(frame) => Ok(Some(frame)),
            Err(_) => Ok(None),
        }
    }

    fn seek(&mut self, _target_us: i64) -> Result<(), DecodeError> {
        self.seek_count.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }
}
