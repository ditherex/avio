use std::ffi::c_void;
use std::ptr::{self, NonNull};
use std::sync::atomic::{AtomicU8, Ordering};

use playback_core::{AudioFormat, Error, Result};

const LINEAR_PCM: u32 = u32::from_be_bytes(*b"lpcm");
const FLOAT_PACKED: u32 = (1 << 0) | (1 << 3);
const SAMPLE_TIME_VALID: u32 = 1 << 0;
pub(super) const BUFFER_COUNT: usize = 4;

#[repr(C)]
struct StreamDescription {
    sample_rate: f64,
    format: u32,
    flags: u32,
    bytes_per_packet: u32,
    frames_per_packet: u32,
    bytes_per_frame: u32,
    channels: u32,
    bits_per_channel: u32,
    reserved: u32,
}

#[derive(Default)]
#[repr(C)]
struct Timestamp {
    sample_time: f64,
    host_time: u64,
    rate_scalar: f64,
    word_clock_time: u64,
    smpte_time: SmpteTime,
    flags: u32,
    reserved: u32,
}

#[derive(Default)]
#[repr(C)]
struct SmpteTime {
    subframes: i16,
    subframe_divisor: i16,
    counter: u32,
    kind: u32,
    flags: u32,
    hours: i16,
    minutes: i16,
    seconds: i16,
    frames: i16,
}

impl Timestamp {
    fn sample_time(&self) -> Option<f64> {
        (self.flags & SAMPLE_TIME_VALID != 0 && self.sample_time.is_finite())
            .then_some(self.sample_time)
    }
}

#[repr(C)]
struct Buffer {
    capacity: u32,
    data: *mut c_void,
    size: u32,
    user_data: *mut c_void,
    packet_description_capacity: u32,
    packet_descriptions: *mut c_void,
    packet_description_count: u32,
}

type Handle = *mut c_void;
type Callback = extern "C" fn(*mut c_void, Handle, *mut Buffer);

#[link(name = "AudioToolbox", kind = "framework")]
unsafe extern "C" {
    fn AudioQueueNewOutput(
        format: *const StreamDescription,
        callback: Callback,
        context: *mut c_void,
        run_loop: *mut c_void,
        run_loop_mode: *const c_void,
        flags: u32,
        queue: *mut Handle,
    ) -> i32;
    fn AudioQueueAllocateBuffer(queue: Handle, capacity: u32, buffer: *mut *mut Buffer) -> i32;
    fn AudioQueueEnqueueBufferWithParameters(
        queue: Handle,
        buffer: *mut Buffer,
        packet_description_count: u32,
        packet_descriptions: *const c_void,
        trim_start: u32,
        trim_end: u32,
        parameter_count: u32,
        parameters: *const c_void,
        start: *const Timestamp,
        actual_start: *mut Timestamp,
    ) -> i32;
    fn AudioQueueGetCurrentTime(
        queue: Handle,
        timeline: Handle,
        timestamp: *mut Timestamp,
        discontinuity: *mut u8,
    ) -> i32;
    fn AudioQueueStart(queue: Handle, time: *const Timestamp) -> i32;
    fn AudioQueuePause(queue: Handle) -> i32;
    fn AudioQueueStop(queue: Handle, immediate: u8) -> i32;
    fn AudioQueueReset(queue: Handle) -> i32;
    fn AudioQueueDispose(queue: Handle, immediate: u8) -> i32;
}

fn status(operation: &str, code: i32) -> Result<()> {
    if code == 0 {
        Ok(())
    } else {
        Err(Error::Backend(format!(
            "CoreAudio {operation} failed (OSStatus {code})"
        )))
    }
}

extern "C" fn release_buffer(context: *mut c_void, _: Handle, buffer: *mut Buffer) {
    // SAFETY: The queue supplies its live callback context and the returned
    // buffer. The buffer index is immutable from allocation through disposal.
    let (available, index) = unsafe { (&*context.cast::<AtomicU8>(), (*buffer).user_data.addr()) };
    available.fetch_or(1 << index, Ordering::Release);
}

pub(super) struct Queue {
    handle: NonNull<c_void>,
    available: *mut AtomicU8,
    buffers: Vec<NonNull<Buffer>>,
}

pub(super) enum Submission {
    Full,
    Scheduled(Option<f64>),
}

impl Queue {
    pub(super) fn new(format: AudioFormat, capacity: u32) -> Result<Self> {
        let channels = u32::from(format.channels);
        let description = StreamDescription {
            sample_rate: f64::from(format.sample_rate),
            format: LINEAR_PCM,
            flags: FLOAT_PACKED,
            bytes_per_packet: channels * 4,
            frames_per_packet: 1,
            bytes_per_frame: channels * 4,
            channels,
            bits_per_channel: 32,
            reserved: 0,
        };
        let available = Box::into_raw(Box::new(AtomicU8::new(0)));
        let mut handle = ptr::null_mut();
        // SAFETY: The ASBD and output pointer are live for the call. The boxed
        // context remains live until successful synchronous queue disposal.
        let result = unsafe {
            AudioQueueNewOutput(
                &description,
                release_buffer,
                available.cast(),
                ptr::null_mut(),
                ptr::null(),
                0,
                &mut handle,
            )
        };
        let queue = status("open default output", result).and_then(|()| {
            NonNull::new(handle).ok_or_else(|| Error::Backend("CoreAudio returned no queue".into()))
        });
        match queue {
            Ok(handle) => {
                let mut queue = Self {
                    handle,
                    available,
                    buffers: Vec::with_capacity(BUFFER_COUNT),
                };
                for index in 0..BUFFER_COUNT {
                    let buffer = queue.allocate(capacity, index)?;
                    queue.buffers.push(buffer);
                }
                Ok(queue)
            }
            Err(error) => {
                // SAFETY: No queue was created, so the callback cannot use
                // this pointer. It came from one Box allocation above.
                unsafe { drop(Box::from_raw(available)) };
                Err(error)
            }
        }
    }

    fn allocate(&self, capacity: u32, index: usize) -> Result<NonNull<Buffer>> {
        let mut buffer = ptr::null_mut();
        // SAFETY: This live queue owns the allocation; the out pointer is
        // writable. The new buffer is private until it is first enqueued.
        unsafe {
            status(
                "allocate output buffer",
                AudioQueueAllocateBuffer(self.handle.as_ptr(), capacity, &mut buffer),
            )?;
            let buffer = NonNull::new(buffer)
                .ok_or_else(|| Error::Backend("CoreAudio returned no output buffer".into()))?;
            (*buffer.as_ptr()).user_data = ptr::without_provenance_mut(index);
            self.release(index);
            Ok(buffer)
        }
    }

    fn available(&self) -> &AtomicU8 {
        // SAFETY: Ownership of the callback allocation lasts through Queue::drop.
        // The callback and owner access its contents only through atomics.
        unsafe { &*self.available }
    }

    fn acquire(&self) -> Option<usize> {
        let available = self.available();
        let mask = available.load(Ordering::Acquire);
        if mask == 0 {
            return None;
        }
        let index = mask.trailing_zeros() as usize;
        // Only the owner clears bits and the callback only sets them.
        available.fetch_and(!(1 << index), Ordering::AcqRel);
        Some(index)
    }

    fn release(&self, index: usize) {
        self.available().fetch_or(1 << index, Ordering::Release);
    }

    pub(super) fn submit(&self, samples: &[f32]) -> Result<Submission> {
        let Some(index) = self.acquire() else {
            return Ok(Submission::Full);
        };
        match self.enqueue(self.buffers[index], samples) {
            Ok(start) => Ok(Submission::Scheduled(start)),
            Err(error) => {
                self.release(index);
                Err(error)
            }
        }
    }

    fn enqueue(&self, buffer: NonNull<Buffer>, samples: &[f32]) -> Result<Option<f64>> {
        let mut start = Timestamp::default();
        let size = std::mem::size_of_val(samples);
        // SAFETY: The caller holds this queue's free-buffer slot. The native
        // allocation remains live and the queue will not read it before enqueue.
        unsafe {
            let buffer = &mut *buffer.as_ptr();
            if buffer.data.is_null() || size > buffer.capacity as usize {
                return Err(Error::Backend(
                    "CoreAudio output buffer is too small".into(),
                ));
            }
            ptr::copy_nonoverlapping(samples.as_ptr().cast::<u8>(), buffer.data.cast(), size);
            buffer.size = size as u32;
        }
        // SAFETY: Enqueue transfers the populated queue-owned buffer until its
        // completion callback. PCM needs no packet descriptions or parameters.
        unsafe {
            status(
                "enqueue PCM",
                AudioQueueEnqueueBufferWithParameters(
                    self.handle.as_ptr(),
                    buffer.as_ptr(),
                    0,
                    ptr::null(),
                    0,
                    0,
                    0,
                    ptr::null(),
                    ptr::null(),
                    &mut start,
                ),
            )?;
        }
        Ok(start.sample_time())
    }

    pub(super) fn sample_time(&self) -> Result<Option<f64>> {
        let mut timestamp = Timestamp::default();
        // SAFETY: The queue is live; CoreAudio writes a timestamp to this
        // stack allocation. Discontinuity tracking is omitted.
        unsafe {
            status(
                "read output clock",
                AudioQueueGetCurrentTime(
                    self.handle.as_ptr(),
                    ptr::null_mut(),
                    &mut timestamp,
                    ptr::null_mut(),
                ),
            )?;
        }
        Ok(timestamp.sample_time())
    }

    pub(super) fn start(&self) -> Result<()> {
        // SAFETY: The live queue has submitted audio, and no explicit start
        // timestamp is needed.
        status("start output", unsafe {
            AudioQueueStart(self.handle.as_ptr(), ptr::null())
        })
    }

    pub(super) fn pause(&self) -> Result<()> {
        // SAFETY: The output queue is live on its owner thread.
        status("pause output", unsafe {
            AudioQueuePause(self.handle.as_ptr())
        })
    }

    pub(super) fn reset(&self, started: bool) -> Result<()> {
        // SAFETY: The owner calls outside a callback. Immediate Stop resets
        // a running or paused queue. Reset discards buffers queued before Start.
        let result = unsafe {
            if started {
                AudioQueueStop(self.handle.as_ptr(), 1)
            } else {
                AudioQueueReset(self.handle.as_ptr())
            }
        };
        status("reset output", result)
    }
}

impl Drop for Queue {
    fn drop(&mut self) {
        // SAFETY: The owner calls synchronous disposal outside a callback.
        // Successful disposal guarantees the callback cannot use the context.
        if unsafe { AudioQueueDispose(self.handle.as_ptr(), 1) } == 0 {
            // SAFETY: The successful, synchronous disposal ended callback
            // access. This pointer still owns its original Box allocation.
            unsafe { drop(Box::from_raw(self.available)) };
        }
    }
}
