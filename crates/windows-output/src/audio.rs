use std::marker::PhantomData;
use std::rc::Rc;

use playback_core::{AudioFormat, AudioSink, AudioSinkFactory, Error, Result};
use windows::Win32::Foundation::{ERROR_NOT_FOUND, RPC_E_CHANGED_MODE};
use windows::Win32::Media::Audio::{
    AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM,
    AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY, IAudioClient, IAudioClock, IAudioRenderClient,
    IMMDevice, IMMDeviceEnumerator, MMDeviceEnumerator, WAVEFORMATEX, eMultimedia, eRender,
};
use windows::Win32::Media::Multimedia::WAVE_FORMAT_IEEE_FLOAT;
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize,
};

use crate::backend;

/// Creates a shared-mode WASAPI output for mono and stereo interleaved f32.
#[derive(Default)]
pub struct AudioFactory;

impl AudioSinkFactory for AudioFactory {
    fn id(&self) -> &str {
        "windows.wasapi"
    }

    fn supports(&self, format: &AudioFormat) -> bool {
        wave_format(format).is_some()
    }

    fn create(&self, format: &AudioFormat) -> Result<Box<dyn AudioSink>> {
        Ok(Box::new(AudioOutput::new(format)?))
    }
}

/// Check for a default multimedia render endpoint. An explicit no-endpoint
/// response returns false, while enumeration and audio service errors propagate.
pub fn default_audio_endpoint_available() -> Result<bool> {
    let _apartment = Apartment::new()?;
    Ok(default_endpoint()?.is_some())
}

struct Apartment {
    uninitialize: bool,
    _thread: PhantomData<Rc<()>>,
}

impl Apartment {
    fn new() -> Result<Self> {
        // SAFETY: COM initialization applies to the current thread and the
        // reserved argument is null. Successful calls are balanced by Drop.
        let result = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        let uninitialize = if result == RPC_E_CHANGED_MODE {
            // The host already selected a different apartment on this thread.
            false
        } else {
            result
                .ok()
                .map_err(|error| backend("initialize COM for WASAPI", error))?;
            true
        };
        Ok(Self {
            uninitialize,
            _thread: PhantomData,
        })
    }
}

impl Drop for Apartment {
    fn drop(&mut self) {
        if self.uninitialize {
            // SAFETY: This guard is !Send, owns one successful initialization,
            // and is dropped after the COM references created under it.
            unsafe { CoUninitialize() };
        }
    }
}

fn default_endpoint() -> Result<Option<IMMDevice>> {
    // SAFETY: The caller holds an initialized COM apartment. These operations
    // create owned interfaces without aggregation or caller-owned pointers.
    let endpoint = unsafe {
        let enumerator: IMMDeviceEnumerator =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)
                .map_err(|error| backend("create WASAPI device enumerator", error))?;
        enumerator.GetDefaultAudioEndpoint(eRender, eMultimedia)
    };
    match endpoint {
        Ok(device) => Ok(Some(device)),
        Err(error) if error.code() == ERROR_NOT_FOUND.to_hresult() => Ok(None),
        Err(error) => Err(backend("get default WASAPI render endpoint", error)),
    }
}

fn wave_format(format: &AudioFormat) -> Option<WAVEFORMATEX> {
    if !matches!(format.channels, 1 | 2) || format.sample_rate == 0 {
        return None;
    }
    let bytes_per_frame = format.channels * 4;
    Some(WAVEFORMATEX {
        wFormatTag: WAVE_FORMAT_IEEE_FLOAT as u16,
        nChannels: format.channels,
        nSamplesPerSec: format.sample_rate,
        nAvgBytesPerSec: format.sample_rate.checked_mul(u32::from(bytes_per_frame))?,
        nBlockAlign: bytes_per_frame,
        wBitsPerSample: 32,
        cbSize: 0,
    })
}

/// Thread-affine WASAPI stream. The engine starts when resumed with audio queued.
pub struct AudioOutput {
    clock: IAudioClock,
    render: IAudioRenderClient,
    client: IAudioClient,
    _apartment: Apartment,
    frequency: u64,
    rate: u32,
    channels: usize,
    capacity: u32,
    submitted: u64,
    played: u64,
    anchor_position: u64,
    anchor_frames: u64,
    running: bool,
    started: bool,
}

impl AudioOutput {
    /// Open the default multimedia endpoint with playback initially paused.
    pub fn new(format: &AudioFormat) -> Result<Self> {
        let wave = wave_format(format).ok_or_else(|| {
            Error::Unsupported("WASAPI requires a mono or stereo f32 format".into())
        })?;
        let apartment = Apartment::new()?;
        let device = default_endpoint()?
            .ok_or_else(|| Error::Backend("no default WASAPI render endpoint".into()))?;
        // SAFETY: All calls run in the initialized apartment on its owner
        // thread. Wave describes the validated PCM format and lives through
        // Initialize. Service pointers are owned and have the requested type.
        let (client, render, clock, capacity, frequency) = unsafe {
            let client: IAudioClient = device
                .Activate(CLSCTX_ALL, None)
                .map_err(|error| backend("activate WASAPI client", error))?;
            client
                .Initialize(
                    AUDCLNT_SHAREMODE_SHARED,
                    AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
                    1_000_000, // 100 ms in 100-ns units
                    0,
                    &wave,
                    None,
                )
                .map_err(|error| backend("initialize shared WASAPI f32 stream", error))?;
            let render: IAudioRenderClient = client
                .GetService()
                .map_err(|error| backend("get WASAPI render service", error))?;
            let clock: IAudioClock = client
                .GetService()
                .map_err(|error| backend("get WASAPI audio clock", error))?;
            let capacity = client
                .GetBufferSize()
                .map_err(|error| backend("get WASAPI buffer capacity", error))?;
            let frequency = clock
                .GetFrequency()
                .map_err(|error| backend("get WASAPI clock frequency", error))?;
            (client, render, clock, capacity, frequency)
        };
        if frequency == 0 || capacity == 0 {
            return Err(Error::Backend(
                "WASAPI returned an empty clock or buffer".into(),
            ));
        }
        Ok(Self {
            clock,
            render,
            client,
            _apartment: apartment,
            frequency,
            rate: format.sample_rate,
            channels: usize::from(format.channels),
            capacity,
            submitted: 0,
            played: 0,
            anchor_position: 0,
            anchor_frames: 0,
            running: false,
            started: false,
        })
    }

    fn padding(&self) -> Result<u32> {
        // SAFETY: The initialized render stream is live on its owner thread.
        let padding = unsafe { self.client.GetCurrentPadding() }
            .map_err(|error| backend("query WASAPI padding", error))?;
        if padding > self.capacity || u64::from(padding) > self.submitted {
            return Err(Error::Backend(
                "WASAPI reported invalid buffer padding".into(),
            ));
        }
        Ok(padding)
    }

    fn read_clock(&mut self, padding: u32) -> Result<()> {
        let mut position = 0;
        // SAFETY: GetPosition writes one u64 to live stack storage, with the
        // optional performance-counter output omitted.
        unsafe { self.clock.GetPosition(&mut position, None) }
            .map_err(|error| backend("query WASAPI playback position", error))?;
        let delta = position.saturating_sub(self.anchor_position);
        let frames = u128::from(delta) * u128::from(self.rate) / u128::from(self.frequency);
        // The device clock can advance through underruns. Bound playback by
        // audio handed to the engine and re-anchor after a fully drained run.
        let consumed = self.submitted - u64::from(padding);
        let clock_frames = self
            .anchor_frames
            .saturating_add(frames.min(u128::from(u64::MAX)) as u64);
        self.played = self.played.max(clock_frames.min(consumed));
        if padding == 0 && self.played == self.submitted {
            self.anchor_position = position;
            self.anchor_frames = self.played;
        }
        Ok(())
    }

    fn start_if_pending(&mut self) -> Result<()> {
        if self.running && !self.started && self.submitted > self.played {
            // SAFETY: The initialized, currently stopped stream is on its
            // owning apartment and has audio queued before starting.
            unsafe { self.client.Start() }
                .map_err(|error| backend("start WASAPI stream", error))?;
            self.started = true;
        }
        Ok(())
    }

    fn stop(&mut self) -> Result<()> {
        if self.started {
            // SAFETY: The live initialized stream is running on its owner.
            unsafe { self.client.Stop() }.map_err(|error| backend("stop WASAPI stream", error))?;
            self.started = false;
        }
        Ok(())
    }
}

impl AudioSink for AudioOutput {
    fn write(&mut self, samples: &[f32]) -> Result<usize> {
        if !samples.len().is_multiple_of(self.channels) {
            return Err(Error::InvalidData(
                "WASAPI received a partial interleaved audio frame".into(),
            ));
        }
        let padding = self.padding()?;
        let frames = (samples.len() / self.channels).min((self.capacity - padding) as usize);
        if frames == 0 {
            return Ok(0);
        }
        let submitted = self
            .submitted
            .checked_add(frames as u64)
            .ok_or_else(|| Error::InvalidState("WASAPI frame count overflow".into()))?;
        if self.started {
            self.read_clock(padding)?;
        }
        let samples = &samples[..frames * self.channels];
        let bytes = std::mem::size_of_val(samples);
        // SAFETY: The requested frame count fits in the current free space.
        // GetBuffer grants exclusive access to frames * block_align bytes
        // until ReleaseBuffer, and samples has precisely that many bytes.
        unsafe {
            let output = self
                .render
                .GetBuffer(frames as u32)
                .map_err(|error| backend("acquire WASAPI render buffer", error))?;
            if output.is_null() {
                self.render
                    .ReleaseBuffer(0, 0)
                    .map_err(|error| backend("release empty WASAPI buffer", error))?;
                return Err(Error::Backend("WASAPI returned null render storage".into()));
            }
            std::ptr::copy_nonoverlapping(samples.as_ptr().cast::<u8>(), output, bytes);
            self.render
                .ReleaseBuffer(frames as u32, 0)
                .map_err(|error| backend("submit WASAPI audio", error))?;
        }
        self.submitted = submitted;
        self.start_if_pending()?;
        Ok(frames)
    }

    fn played_frames(&mut self) -> Result<u64> {
        if self.started {
            self.read_clock(self.padding()?)?;
        }
        Ok(self.played)
    }

    fn pause(&mut self) -> Result<()> {
        let was_started = self.started;
        self.stop()?;
        self.running = false;
        if was_started {
            self.read_clock(self.padding()?)?;
        }
        Ok(())
    }

    fn resume(&mut self) -> Result<()> {
        self.running = true;
        self.start_if_pending()
    }

    fn flush(&mut self) -> Result<()> {
        self.stop()?;
        // SAFETY: The stream is initialized and stopped, with no active
        // GetBuffer/ReleaseBuffer transaction on this thread.
        unsafe { self.client.Reset() }.map_err(|error| backend("reset WASAPI stream", error))?;
        self.submitted = 0;
        self.played = 0;
        self.anchor_position = 0;
        self.anchor_frames = 0;
        Ok(())
    }
}

impl Drop for AudioOutput {
    fn drop(&mut self) {
        let _ = self.stop();
    }
}
