use std::cell::UnsafeCell;
use std::collections::VecDeque;
use std::ffi::{CStr, c_char, c_int, c_void};
use std::mem::size_of;
use std::ptr::{self, NonNull};
use std::time::{Duration, Instant};

use playback_core::{AudioFormat, AudioSink, Error, Result};

use crate::clock::Clock;
use crate::ffi::{self, Api, Events, Stream, StreamBuffer, ThreadLoop, Time};

const WAIT_LIMIT: Duration = Duration::from_secs(2);
const MAX_CHUNK_FRAMES: usize = 32768;

pub(super) fn supports(format: &AudioFormat) -> bool {
    matches!(format.channels, 1 | 2) && (8_000..=192_000).contains(&format.sample_rate)
}

struct Loop {
    api: &'static Api,
    handle: NonNull<ThreadLoop>,
}

impl Loop {
    fn new(api: &'static Api) -> Result<Self> {
        // SAFETY: Arguments are a static name and omitted optional properties.
        let handle = unsafe { (api.thread_loop_new)(c"playback-audio".as_ptr(), ptr::null()) };
        let handle = NonNull::new(handle).ok_or_else(|| ffi::last_error("create PipeWire loop"))?;
        let loop_ = Self { api, handle };
        // SAFETY: This is a new, owned loop on its control thread.
        ffi::check("start PipeWire loop", unsafe {
            (api.thread_loop_start)(handle.as_ptr())
        })?;
        Ok(loop_)
    }

    fn lock(&self) -> LoopLock<'_> {
        // SAFETY: The loop is live and controlled by this thread.
        unsafe { (self.api.thread_loop_lock)(self.handle.as_ptr()) };
        LoopLock(self)
    }
}

impl Drop for Loop {
    fn drop(&mut self) {
        // SAFETY: The loop is owned here, all streams are already destroyed,
        // and no loop lock is held while joining the worker thread.
        unsafe {
            (self.api.thread_loop_stop)(self.handle.as_ptr());
            (self.api.thread_loop_destroy)(self.handle.as_ptr());
        }
    }
}

struct LoopLock<'a>(&'a Loop);

impl LoopLock<'_> {
    fn wait(&self) -> Result<()> {
        // SAFETY: The loop lock is held. The API releases it during the wait
        // and reacquires it before returning.
        let result = unsafe { (self.0.api.thread_loop_timed_wait)(self.0.handle.as_ptr(), 1) };
        if result < 0
            && std::io::Error::from_raw_os_error(result.saturating_neg()).kind()
                == std::io::ErrorKind::TimedOut
        {
            return Ok(());
        }
        ffi::check("wait for PipeWire playback stream", result)
    }

    fn time(&self, stream: NonNull<Stream>) -> u64 {
        // SAFETY: The caller supplies the stream that owns this loop lock.
        unsafe { (self.0.api.stream_get_nsec)(stream.as_ptr()) }
    }

    fn status(&self, stream: NonNull<Stream>) -> Result<c_int> {
        let mut detail = ptr::null();
        // SAFETY: The stream remains live and the loop lock is held.
        let status = unsafe { (self.0.api.stream_get_state)(stream.as_ptr(), &mut detail) };
        if status == ffi::UNCONNECTED {
            return Err(Error::Backend("PipeWire stream disconnected".into()));
        }
        if status < ffi::UNCONNECTED {
            let detail = NonNull::new(detail.cast_mut()).map_or_else(
                || "unknown error".into(),
                |detail| {
                    // SAFETY: PipeWire's stream error string is valid under
                    // the loop lock until the next state transition.
                    unsafe { CStr::from_ptr(detail.as_ptr()) }
                        .to_string_lossy()
                        .into_owned()
                },
            );
            return Err(Error::Backend(format!(
                "PipeWire playback stream: {detail}"
            )));
        }
        Ok(status)
    }

    fn set_active(&self, stream: NonNull<Stream>, active: bool) -> Result<()> {
        // SAFETY: The stream remains live and the loop lock is held.
        ffi::check("change PipeWire playback state", unsafe {
            (self.0.api.stream_set_active)(stream.as_ptr(), active)
        })
    }

    fn wait_for(&self, stream: NonNull<Stream>, desired: c_int) -> Result<()> {
        let start = Instant::now();
        loop {
            let status = self.status(stream)?;
            if status == desired {
                return Ok(());
            }
            if start.elapsed() >= WAIT_LIMIT {
                return Err(Error::Backend(
                    "PipeWire playback negotiation timed out".into(),
                ));
            }
            self.wait()?;
        }
    }
}

impl Drop for LoopLock<'_> {
    fn drop(&mut self) {
        // SAFETY: This guard holds the live loop lock and releases it once.
        unsafe { (self.0.api.thread_loop_unlock)(self.0.handle.as_ptr()) };
    }
}

struct State {
    api: &'static Api,
    loop_: NonNull<ThreadLoop>,
    stream: Option<NonNull<Stream>>,
    queue: VecDeque<f32>,
    channels: usize,
    capacity: usize,
    submitted: u64,
    clock: Clock,
    active: bool,
    failure: Option<&'static str>,
}

impl State {
    fn check(&self) -> Result<()> {
        self.failure
            .map_or(Ok(()), |failure| Err(Error::Backend(failure.into())))
    }

    fn fill(&mut self, bytes: &mut [u8]) -> u64 {
        let count = bytes.len() / size_of::<f32>();
        let samples = if self.active {
            count.min(self.queue.len())
        } else {
            0
        };
        let (pcm, silence) = bytes.split_at_mut(samples * size_of::<f32>());
        for (sample, output) in self.queue.drain(..samples).zip(pcm.as_chunks_mut::<4>().0) {
            *output = sample.to_ne_bytes();
        }
        silence.fill(0);
        (samples / self.channels) as u64
    }
}

pub(super) struct Output {
    loop_: Loop,
    stream: Option<NonNull<Stream>>,
    state: Box<UnsafeCell<State>>,
    running: bool,
}

impl Output {
    pub fn new(format: &AudioFormat) -> Result<Self> {
        if !supports(format) {
            return Err(Error::Unsupported(
                "PipeWire output requires mono or stereo f32 at 8–192 kHz".into(),
            ));
        }
        let api = Api::get()?;
        let loop_ = Loop::new(api)?;
        let capacity = format.sample_rate.div_ceil(4) as usize;
        let channels = usize::from(format.channels);
        let state = Box::new(UnsafeCell::new(State {
            api,
            loop_: loop_.handle,
            stream: None,
            queue: VecDeque::with_capacity(capacity * channels),
            channels,
            capacity,
            submitted: 0,
            clock: Clock::new(format.sample_rate, capacity),
            active: false,
            failure: None,
        }));
        let mut output = Self {
            loop_,
            state,
            stream: None,
            running: false,
        };
        let guard = output.loop_.lock();
        // SAFETY: The loop is locked and the boxed callback state remains live
        // at a fixed address until the stream is destroyed.
        let stream = unsafe {
            api.new_playback_stream(
                output.loop_.handle,
                &EVENTS,
                ptr::from_ref(output.state.as_ref()).cast_mut().cast(),
            )
        }?;
        output.stream = Some(stream);
        // SAFETY: The loop lock excludes callbacks and no reference to the
        // state is retained across the connect or wait calls.
        unsafe { (*output.state.get()).stream = Some(stream) };
        // SAFETY: The newly owned stream is live under its loop lock.
        unsafe { api.connect(stream, format) }?;
        guard.wait_for(stream, ffi::PAUSED)?;
        drop(guard);
        Ok(output)
    }

    fn handle(&self) -> NonNull<Stream> {
        self.stream
            .expect("successfully constructed PipeWire output")
    }

    fn with_state<T>(&self, _guard: &LoopLock<'_>, f: impl FnOnce(&mut State) -> T) -> T {
        // SAFETY: Private callers hold this stream's loop lock, and closure
        // results cannot borrow the state. Closures do not call PipeWire.
        unsafe { f(&mut *self.state.get()) }
    }

    fn start_if_needed(&self, guard: &LoopLock<'_>, stream: NonNull<Stream>) -> Result<()> {
        let should_start = self.with_state(guard, |state| {
            self.running && !state.active && state.submitted != 0
        });
        if !should_start {
            return Ok(());
        }
        let result = guard.set_active(stream, true).and_then(|()| {
            let now = guard.time(stream);
            self.with_state(guard, |state| {
                state.active = true;
                state.clock.resume(now);
            });
            guard.wait_for(stream, ffi::STREAMING)
        });
        if result.is_err() {
            self.with_state(guard, |state| {
                state.failure = Some("PipeWire playback did not start");
            });
        }
        result
    }
}

impl AudioSink for Output {
    fn write(&mut self, samples: &[f32]) -> Result<usize> {
        let stream = self.handle();
        let guard = self.loop_.lock();
        guard.status(stream)?;
        let now = guard.time(stream);
        let frames = self.with_state(&guard, |state| {
            state.check()?;
            if !samples.len().is_multiple_of(state.channels) {
                return Err(Error::InvalidData("incomplete PipeWire PCM frame".into()));
            }
            let played = state.clock.update(now);
            let remaining = (state.capacity as u64).saturating_sub(state.submitted - played);
            let frames = (samples.len() / state.channels).min(remaining as usize);
            state.submitted = state
                .submitted
                .checked_add(frames as u64)
                .ok_or_else(|| Error::Backend("PipeWire submitted frame count overflow".into()))?;
            state.queue.extend(&samples[..frames * state.channels]);
            Ok(frames)
        })?;
        self.start_if_needed(&guard, stream)?;
        Ok(frames)
    }

    fn played_frames(&mut self) -> Result<u64> {
        let stream = self.handle();
        let guard = self.loop_.lock();
        guard.status(stream)?;
        let now = guard.time(stream);
        self.with_state(&guard, |state| {
            state.check()?;
            Ok(state.clock.update(now))
        })
    }

    fn pause(&mut self) -> Result<()> {
        let stream = self.handle();
        let guard = self.loop_.lock();
        guard.status(stream)?;
        let active = self.with_state(&guard, |state| state.active);
        if active {
            guard.set_active(stream, false)?;
            let now = guard.time(stream);
            self.with_state(&guard, |state| {
                state.active = false;
                state.clock.pause(now);
            });
            guard.wait_for(stream, ffi::PAUSED)?;
        }
        self.running = false;
        Ok(())
    }

    fn resume(&mut self) -> Result<()> {
        self.running = true;
        let stream = self.handle();
        let guard = self.loop_.lock();
        guard.status(stream)?;
        self.start_if_needed(&guard, stream)
    }

    fn flush(&mut self) -> Result<()> {
        let stream = self.handle();
        let guard = self.loop_.lock();
        guard.status(stream)?;
        guard.set_active(stream, false)?;
        self.with_state(&guard, |state| state.active = false);
        guard.wait_for(stream, ffi::PAUSED)?;
        // SAFETY: The stream is live under its loop lock. A non-draining
        // flush clears the PipeWire queues and the format converter.
        ffi::check("flush PipeWire playback stream", unsafe {
            (guard.0.api.stream_flush)(stream.as_ptr(), false)
        })?;
        self.with_state(&guard, |state| {
            state.queue.clear();
            state.submitted = 0;
            state.clock.clear();
        });
        Ok(())
    }
}

impl Drop for Output {
    fn drop(&mut self) {
        if let Some(stream) = self.stream.take() {
            let guard = self.loop_.lock();
            // SAFETY: The stream is owned here and is destroyed while the
            // loop lock and callback state are still live.
            unsafe { (guard.0.api.stream_destroy)(stream.as_ptr()) };
        }
    }
}

static EVENTS: Events = Events::new(state_changed, process);

unsafe extern "C" fn state_changed(data: *mut c_void, _: c_int, _: c_int, _: *const c_char) {
    // SAFETY: PipeWire calls this with the registered boxed state and the
    // loop lock held. Copy the handles before calling back into PipeWire.
    let (api, loop_) = unsafe {
        let state = &*(*data.cast::<UnsafeCell<State>>()).get();
        (state.api, state.loop_)
    };
    // SAFETY: The state belongs to this live threaded loop.
    unsafe { (api.thread_loop_signal)(loop_.as_ptr(), false) };
}

unsafe extern "C" fn process(data: *mut c_void) {
    // SAFETY: The stream uses non-RT callbacks. PipeWire holds the loop lock
    // and gives back the live boxed state supplied at stream creation.
    let storage = unsafe { &*data.cast::<UnsafeCell<State>>() };
    // SAFETY: Copy the stream and API without holding a state borrow across
    // any FFI call that can reenter a listener.
    let (api, stream) = unsafe {
        let state = &*storage.get();
        (state.api, state.stream)
    };
    let Some(stream) = stream else {
        return;
    };
    // SAFETY: The live stream invokes this callback to provide a buffer.
    let Some(mut buffer) = NonNull::new(unsafe { (api.stream_dequeue_buffer)(stream.as_ptr()) })
    else {
        return;
    };
    let mut time = Time::default();
    // SAFETY: The stream and buffer are live. Time provides the writable
    // prefix supported since before PipeWire 1.1.
    let (status, now) = unsafe {
        (
            (api.stream_get_time_n)(stream.as_ptr(), &mut time, size_of::<Time>()),
            (api.stream_get_nsec)(stream.as_ptr()),
        )
    };
    // SAFETY: The loop lock excludes other state access and the dequeued
    // buffer belongs to this callback until it is queued below.
    unsafe {
        let state = &mut *storage.get();
        let usable_time = status >= 0 && time.now > 0 && time.rate_num > 0 && time.rate_denom > 0;
        fill_buffer(state, buffer.as_mut(), usable_time.then_some((&time, now)));
    }
    // SAFETY: Ending the buffer borrow allows the same buffer to be returned
    // exactly once to the live stream.
    let result = unsafe { (api.stream_queue_buffer)(stream.as_ptr(), buffer.as_ptr()) };
    if result < 0 {
        // SAFETY: The callback still owns the loop lock.
        unsafe { (*storage.get()).failure = Some("PipeWire could not queue a playback buffer") };
    }
}

unsafe fn fill_buffer(state: &mut State, output: &mut StreamBuffer, time: Option<(&Time, u64)>) {
    output.size = 0;
    // SAFETY: PipeWire owns the SPA buffer and the data descriptor it exposes
    // for the mapped interleaved audio plane.
    let Some(data) = (unsafe {
        output
            .buffer
            .as_ref()
            .filter(|buffer| buffer.n_datas == 1)
            .and_then(|buffer| buffer.datas.as_ref())
    }) else {
        state.failure = Some("PipeWire returned an invalid interleaved playback buffer");
        return;
    };
    // SAFETY: There is one live chunk descriptor in the dequeued data plane.
    let Some(chunk) = (unsafe { data.chunk.as_mut() }) else {
        state.failure = Some("PipeWire playback buffer has no chunk descriptor");
        return;
    };
    chunk.offset = 0;
    chunk.size = 0;
    chunk.stride = (state.channels * size_of::<f32>()) as i32;
    chunk.flags = 0;
    let stride = chunk.stride as usize;
    let frames = (data.max_size as usize / stride).min(MAX_CHUNK_FRAMES);
    let frames = if output.requested == 0 {
        frames
    } else {
        (frames as u64).min(output.requested) as usize
    };
    if data.data.is_null() || frames == 0 {
        state.failure = Some("PipeWire playback buffer is not mapped");
        return;
    }
    // SAFETY: The mapped plane is writable through max_size bytes. The
    // bounded byte count fits within both that allocation and isize::MAX.
    let bytes = unsafe { std::slice::from_raw_parts_mut(data.data, frames * stride) };
    if let Some((time, now)) = time {
        let frames = state.fill(bytes);
        if frames != 0 {
            state.clock.schedule(time, now, frames);
        }
    } else {
        bytes.fill(0);
    }
    chunk.size = bytes.len() as u32;
    output.size = frames as u64;
}
