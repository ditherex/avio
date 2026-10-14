use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;

use crossbeam_channel::{Receiver, Sender, bounded};
use engine_audio::AudioPump;
use engine_core::{EventBus, MediaClock, PlaybackParams, PlaybackState, PropertyRegistry};
use engine_gpu_d3d::{D3d12Device, D3dDevice};
use parking_lot::Mutex;

use super::decode_thread::DecodeThread;
use super::render_thread::RenderThread;
use super::renderer::Renderer;
use super::sources::{AudioDecodeSource, DecodeSource};
use super::{FrameMsg, OutputFrame, OutputQueue, PlaybackCommand, Shared};
use super::{FRAME_CHANNEL_DEPTH, OUTPUT_QUEUE_DEPTH};

// ── PlaybackSession ─────────────────────────────────────────────────────────

/// Owns one decode thread + one render thread plus their queues and channels.
///
/// Audio (when wired via [`PlaybackSession::attach_audio`]) rides the decode
/// thread — there is no third thread (docs/04 S10).
pub(crate) struct PlaybackSession {
    shared: Arc<Shared>,
    source: Option<Box<dyn DecodeSource + Send>>,
    audio_source: Option<Box<dyn AudioDecodeSource + Send>>,
    audio_pump: Option<AudioPump>,
    /// Shared written-frames counter, kept after the pump moves to the decode
    /// thread so the caller can observe audio progress headlessly.
    audio_progress: Option<Arc<AtomicU64>>,
    /// Cancellation flag shared with the decode source (installed as FFmpeg's
    /// `AVIOInterruptCB`). Set by [`PlaybackSession::shutdown`] so a decode
    /// thread blocked in demux I/O aborts promptly instead of hanging `join`.
    interrupt: Arc<AtomicBool>,
    frame_tx: Sender<FrameMsg>,
    frame_rx: Receiver<FrameMsg>,
    ctrl_tx: Sender<PlaybackCommand>,
    ctrl_rx: Receiver<PlaybackCommand>,
    shutdown_tx: Sender<()>,
    shutdown_rx: Receiver<()>,
    recycle_tx: Sender<OutputFrame>,
    recycle_rx: Receiver<OutputFrame>,
    output: Arc<OutputQueue>,
    /// One wake channel per worker thread (capacity 1 each), registered at
    /// spawn. `wake_threads` pings all of them on play/pause.
    state_txs: Mutex<Vec<Sender<()>>>,
    renderer: Option<Renderer>,
    threads: Vec<JoinHandle<()>>,
    pub(crate) video_streams: u32,
    pub(crate) audio_streams: u32,
    pub(crate) duration_us: Option<i64>,
    /// Number of frames returned to the render thread via the recycle channel
    /// (observable for tests/debugging).
    pub(crate) recycled: Arc<AtomicUsize>,
}

impl PlaybackSession {
    /// Build a session (no threads yet — spawned by [`PlaybackSession::spawn`]
    /// on the first `engine_play`).
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        source: Box<dyn DecodeSource + Send>,
        event_bus: Arc<EventBus>,
        state: Arc<Mutex<PlaybackState>>,
        properties: Arc<Mutex<PropertyRegistry>>,
        video_streams: u32,
        audio_streams: u32,
        duration_us: Option<i64>,
        interrupt: Arc<AtomicBool>,
        clock: Arc<MediaClock>,
        params: Arc<Mutex<PlaybackParams>>,
    ) -> Self {
        let (frame_tx, frame_rx) = bounded(FRAME_CHANNEL_DEPTH);
        let (ctrl_tx, ctrl_rx) = bounded(8);
        let (shutdown_tx, shutdown_rx) = bounded(1);
        let (recycle_tx, recycle_rx) = bounded(16);

        let shared = Arc::new(Shared {
            playing: AtomicBool::new(false),
            shutdown: AtomicBool::new(false),
            state,
            event_bus,
            seek_target_us: AtomicI64::new(0),
            seek_in_flight: AtomicBool::new(false),
            clock,
            properties,
            duration_us,
            params,
        });

        Self {
            shared,
            source: Some(source),
            audio_source: None,
            audio_pump: None,
            audio_progress: None,
            interrupt,
            frame_tx,
            frame_rx,
            ctrl_tx,
            ctrl_rx,
            shutdown_tx,
            shutdown_rx,
            recycle_tx,
            recycle_rx,
            output: Arc::new(OutputQueue::new(OUTPUT_QUEUE_DEPTH)),
            state_txs: Mutex::new(Vec::new()),
            renderer: None,
            threads: Vec::new(),
            video_streams,
            audio_streams,
            duration_us,
            recycled: Arc::new(AtomicUsize::new(0)),
        }
    }

    // ── Accessors used by the C layer ─────────────────────────────────────

    pub(crate) fn set_playing(&self, value: bool) {
        self.shared.playing.store(value, Ordering::Release);
    }

    pub(crate) fn is_playing(&self) -> bool {
        self.shared.playing.load(Ordering::Acquire)
    }

    pub(crate) fn set_seek_target(&self, target_us: i64) {
        self.shared
            .seek_target_us
            .store(target_us, Ordering::Release);
    }

    /// Signal the render thread that a seek is in flight (`engine_seek`):
    /// pacing is suspended until the seek's `SeekFlush` marker is processed.
    pub(crate) fn begin_seek(&self) {
        self.shared.seek_in_flight.store(true, Ordering::Release);
    }

    /// Wake both worker threads so they re-check `playing` (used on play/pause).
    pub(crate) fn wake_threads(&self) {
        let txs = self.state_txs.lock();
        for tx in txs.iter() {
            let _ = tx.try_send(());
        }
    }

    pub(crate) fn send_seek(&self, target_us: i64) {
        let _ = self.ctrl_tx.send(PlaybackCommand::Seek { target_us });
    }

    pub(crate) fn pop_output(&self) -> Option<OutputFrame> {
        self.output.pop()
    }

    pub(crate) fn recycle_sender(&self) -> Sender<OutputFrame> {
        self.recycle_tx.clone()
    }

    pub(crate) fn output_len(&self) -> usize {
        self.output.len()
    }

    /// Attach the audio pump + source at session start (before [`spawn`](PlaybackSession::spawn)).
    ///
    /// Best-effort by construction: a session without audio simply has none
    /// and every audio touch on the decode thread no-ops. The C layer calls
    /// this once from `load_path` when the file carries an audio stream.
    pub(crate) fn attach_audio(
        &mut self,
        source: Box<dyn AudioDecodeSource + Send>,
        pump: AudioPump,
    ) {
        self.audio_progress = Some(pump.progress_handle());
        self.audio_source = Some(source);
        self.audio_pump = Some(pump);
    }

    /// Whether an audio pump is wired (an audio stream was found at load).
    pub(crate) fn has_audio(&self) -> bool {
        self.audio_pump.is_some()
    }

    /// Cumulative audio frames handed to the backend, if audio is wired.
    /// Reads the pump's shared counter, so it works after `spawn` moved the
    /// pump onto the decode thread.
    pub(crate) fn audio_frames_written(&self) -> Option<u64> {
        self.audio_progress
            .as_ref()
            .map(|p| p.load(Ordering::Relaxed))
    }

    // ── Lifecycle ─────────────────────────────────────────────────────────

    /// Attach the render pipeline created by `engine_init_renderer` so it is
    /// moved into the render thread (and dropped there) at spawn.
    #[cfg(feature = "libplacebo")]
    pub(crate) fn attach_pipeline(&mut self, pipeline: Option<Box<crate::RenderPipelineHandle>>) {
        match &mut self.renderer {
            Some(r) => r.attach_pipeline(pipeline),
            None => {
                let mut r = Renderer::new();
                r.attach_pipeline(pipeline);
                self.renderer = Some(r);
            }
        }
    }

    /// Attach the shared D3D11 device (cloned at spawn) so it moves into the
    /// render thread at spawn. Mirrors `attach_pipeline`.
    pub(crate) fn attach_d3d11_device(&mut self, device: Option<D3dDevice>) {
        match &mut self.renderer {
            Some(r) => r.attach_d3d11_device(device),
            None => {
                let mut r = Renderer::new();
                r.attach_d3d11_device(device);
                self.renderer = Some(r);
            }
        }
    }

    /// Attach the wrapped D3D12 device (cloned at spawn) so it moves into
    /// the render thread at spawn. Mirrors `attach_d3d11_device`.
    pub(crate) fn attach_d3d12_device(&mut self, device: Option<D3d12Device>) {
        match &mut self.renderer {
            Some(r) => r.attach_d3d12_device(device),
            None => {
                let mut r = Renderer::new();
                r.attach_d3d12_device(device);
                self.renderer = Some(r);
            }
        }
    }

    /// Attach the CPU presenter slot (cloned at spawn) so it moves into
    /// the render thread at spawn. Mirrors `attach_d3d12_device`. Ships
    /// empty (`None`) until the Mode-B window wiring lands with a live
    /// presenter — the forwarder alone changes no behavior. Gated like the
    /// `Renderer` method and the `CpuPresenter` type: without
    /// `cpu-present` neither exists.
    #[cfg(feature = "cpu-present")]
    pub(crate) fn attach_cpu_presenter(
        &mut self,
        presenter: Option<engine_present::CpuPresenter>,
    ) {
        match &mut self.renderer {
            Some(r) => r.attach_cpu_presenter(presenter),
            None => {
                let mut r = Renderer::new();
                r.attach_cpu_presenter(presenter);
                self.renderer = Some(r);
            }
        }
    }

    /// Spawn the worker threads. Idempotent (safe to call on resume).
    ///
    /// Must be called after `playing` is set so the threads start working.
    pub(crate) fn spawn(&mut self) {
        if !self.threads.is_empty() {
            return;
        }

        let source = self.source.take().expect("session already spawned");
        let renderer = self.renderer.take().unwrap_or_else(Renderer::new);

        let (decode_wake_tx, decode_wake_rx) = bounded(1);
        let (render_wake_tx, render_wake_rx) = bounded(1);
        self.state_txs
            .lock()
            .extend([decode_wake_tx, render_wake_tx]);

        let decode = DecodeThread {
            source,
            audio_source: self.audio_source.take(),
            audio_pump: self.audio_pump.take(),
            frame_tx: self.frame_tx.clone(),
            ctrl_rx: self.ctrl_rx.clone(),
            state_rx: decode_wake_rx,
            shared: Arc::clone(&self.shared),
            eof_reported: false,
            audio_eof_reported: false,
        };
        let render = RenderThread {
            frame_rx: self.frame_rx.clone(),
            recycle_rx: self.recycle_rx.clone(),
            shutdown_rx: self.shutdown_rx.clone(),
            state_rx: render_wake_rx,
            output: Arc::clone(&self.output),
            shared: Arc::clone(&self.shared),
            renderer,
            awaiting_seek: false,
            anchor_pending: true,
            warned_error: false,
            recycled: Arc::clone(&self.recycled),
            pushed: 0,
            clock: Arc::clone(&self.shared.clock),
        };

        self.threads.push(
            std::thread::Builder::new()
                .name("engine-decode".into())
                .spawn(move || decode.run())
                .expect("failed to spawn decode thread"),
        );
        self.threads.push(
            std::thread::Builder::new()
                .name("engine-render".into())
                .spawn(move || render.run())
                .expect("failed to spawn render thread"),
        );
    }

    /// Signal shutdown and join both threads. All GPU teardown happens on the
    /// render thread before this returns. Idempotent.
    pub(crate) fn shutdown(&mut self) {
        if self.threads.is_empty() {
            return;
        }
        // Signal the FFmpeg interrupt callback FIRST, so a decode thread
        // blocked in demux I/O (`av_read_frame`, `avformat_seek_file`) aborts
        // and can observe the ctrl Shutdown instead of hanging `join`.
        self.interrupt.store(true, Ordering::Release);
        self.shared.shutdown.store(true, Ordering::Release);
        let _ = self.ctrl_tx.send(PlaybackCommand::Shutdown);
        let _ = self.shutdown_tx.send(());
        for handle in self.threads.drain(..) {
            let _ = handle.join();
        }
        tracing::info!("playback session shut down");
    }
}
