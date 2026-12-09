use crate::{
    AudioFormat, Error, MediaFrame, MediaInfo, PixelFormat, Result, TrackFormat, VideoFormat,
    VideoFrame,
};
use std::{
    collections::VecDeque,
    fs::File,
    io::{Read, Seek},
    path::Path,
    sync::{Arc, RwLock},
    time::Duration,
};

/// The encoded input and decoded output combinations supported by a reader.
#[derive(Clone, Copy, Debug)]
pub struct ReaderCapability {
    /// Input filename extensions, matched without regard to ASCII case.
    /// An empty list accepts any filename.
    pub extensions: &'static [&'static str],
    /// Possible decoded video layouts.
    pub video: &'static [PixelFormat],
    /// Whether the reader can produce decoded audio.
    pub audio: bool,
}

impl ReaderCapability {
    fn accepts_path(&self, path: &Path) -> bool {
        self.extensions.is_empty()
            || path
                .extension()
                .and_then(|value| value.to_str())
                .is_some_and(|extension| {
                    self.extensions
                        .iter()
                        .any(|value| value.eq_ignore_ascii_case(extension))
                })
    }

    fn accepts_output(&self, info: &MediaInfo) -> bool {
        (info.audio.is_none() || self.audio)
            && info
                .video
                .is_none_or(|format| self.video.contains(&format.pixel_format))
    }
}

/// An opaque native device shared by a compatible reader and renderer.
pub type DecodeDevice = dyn std::any::Any + Send + Sync;

/// Opens media with a component that combines demuxing and decoding.
pub trait ReaderFactory: Send + Sync {
    /// Stable component identifier.
    fn id(&self) -> &str;
    /// Higher priorities are tried first.
    fn priority(&self) -> i32 {
        0
    }
    /// Supported input/output combinations.
    fn capabilities(&self) -> &[ReaderCapability];
    /// Opens an input. Return [Error::Unsupported] to try another factory.
    ///
    /// A [crate::Player] calls this on the session's decode worker thread,
    /// which then owns, uses and drops the reader.
    fn open(&self, path: &Path) -> Result<Box<dyn Reader>>;
    /// Whether this factory can try opening input on a renderer's native device.
    fn supports_device_decode(&self) -> bool {
        false
    }
    /// Opens input for direct presentation on the supplied device.
    ///
    /// Return [Error::Unsupported] when ordinary CPU decoding should be tried.
    fn open_with_decode_device(
        &self,
        _path: &Path,
        _device: &DecodeDevice,
    ) -> Result<Box<dyn Reader>> {
        Err(Error::Unsupported(
            "reader does not share a decode device".into(),
        ))
    }
}

/// A thread-affine demuxing and decoding session.
///
/// A [crate::Player] opens, reads, seeks and drops each reader on one
/// background decode thread, so a reader never needs to be [Send].
pub trait Reader {
    /// Returns the presentation's decoded format and duration.
    fn info(&self) -> &MediaInfo;
    /// Reads a decoded item or returns `None` at input exhaustion.
    ///
    /// Emit each track in presentation order, with audio and video interleaved.
    fn next(&mut self) -> Result<Option<MediaFrame>>;
    /// Resets to an absolute presentation timestamp.
    ///
    /// A reader may return preroll video to establish the picture at this
    /// timestamp. It may also return an audio block spanning the seek point.
    fn seek(&mut self, position: Duration) -> Result<()>;
}

/// Seekable byte stream supplied to a standalone demuxer.
pub trait Source: Read + Seek {}
impl<T: Read + Seek> Source for T {}

/// Descriptor copied from the container for an encoded track.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Track {
    /// Container-assigned track identifier.
    pub id: u32,
    /// Codec identifier agreed upon by demuxers and decoders.
    pub codec: String,
    /// Expected output format from a compatible decoder.
    pub format: TrackFormat,
    /// Codec initialization bytes from the container.
    pub codec_config: Vec<u8>,
}

/// Timestamped encoded bytes belonging to one track.
#[derive(Clone, Debug)]
pub struct Packet {
    /// Container-assigned track identifier.
    pub track_id: u32,
    /// Presentation timestamp.
    pub timestamp: Duration,
    /// Decode timestamp, if separate from presentation time.
    pub decode_timestamp: Option<Duration>,
    /// Whether the packet is a random-access point.
    pub keyframe: bool,
    /// Owned encoded bytes.
    pub bytes: Vec<u8>,
}

/// Opens a standalone packet demuxer.
pub trait DemuxerFactory: Send + Sync {
    /// Stable component identifier.
    fn id(&self) -> &str;
    /// Higher priorities are tried first.
    fn priority(&self) -> i32 {
        0
    }
    /// Tests eligibility for the path before opening it.
    fn supports(&self, path: &Path) -> bool;
    /// Takes ownership of an input stream at its initial position.
    fn open(&self, path: &Path, source: Box<dyn Source>) -> Result<Box<dyn Demuxer>>;
}

/// A thread-affine container packet stream.
pub trait Demuxer {
    /// Describes the encoded tracks exposed by the container.
    fn tracks(&self) -> &[Track];
    /// Returns the presentation's duration, when known.
    fn duration(&self) -> Option<Duration>;
    /// Reads the next packet, or returns `None` at input exhaustion.
    fn next(&mut self) -> Result<Option<Packet>>;
    /// Repositions at a point from which decoding can resume.
    fn seek(&mut self, position: Duration) -> Result<()>;
}

/// Creates a standalone decoder for an encoded track.
pub trait DecoderFactory: Send + Sync {
    /// Stable component identifier.
    fn id(&self) -> &str;
    /// Higher priorities are tried first.
    fn priority(&self) -> i32 {
        0
    }
    /// Tests input codec and decoded output format.
    fn supports(&self, track: &Track) -> bool;
    /// Creates a decoder using the encoded track descriptor.
    fn create(&self, track: &Track) -> Result<Box<dyn Decoder>>;
}

/// A thread-affine decoder with presentation-ordered output.
pub trait Decoder {
    /// Decodes a packet and returns the pictures or blocks it made available.
    fn decode(&mut self, packet: Packet) -> Result<Vec<MediaFrame>>;
    /// Emits any remaining decoded output after the last packet.
    fn drain(&mut self) -> Result<Vec<MediaFrame>> {
        Ok(Vec::new())
    }
    /// Discards queued work and resets decoding after a seek.
    fn flush(&mut self) -> Result<()> {
        Ok(())
    }
}

/// Creates a filter for decoded media.
pub trait FilterFactory: Send + Sync {
    /// Stable component identifier.
    fn id(&self) -> &str;
    /// Higher priorities are tried first.
    fn priority(&self) -> i32 {
        0
    }
    /// Tests decoded input format.
    fn supports(&self, format: &TrackFormat) -> bool;
    /// Creates the requested filter.
    fn create(&self, format: &TrackFormat) -> Result<Box<dyn Filter>>;
}

/// A thread-affine decoded media transform.
pub trait Filter {
    /// Transforms owned input, optionally discarding it.
    fn process(&mut self, frame: MediaFrame) -> Result<Option<MediaFrame>>;
}

/// Creates an encoder for export.
pub trait EncoderFactory: Send + Sync {
    /// Stable component identifier.
    fn id(&self) -> &str;
    /// Higher priorities are tried first.
    fn priority(&self) -> i32 {
        0
    }
    /// Tests a decoded input format and requested codec.
    fn supports(&self, format: &TrackFormat, codec: &str) -> bool;
    /// Creates an encoder for the requested combination.
    fn create(&self, format: &TrackFormat, codec: &str) -> Result<Box<dyn Encoder>>;
}

/// A thread-affine encoder producing encoded packets.
pub trait Encoder {
    /// Encodes a decoded picture or block.
    fn encode(&mut self, frame: MediaFrame) -> Result<Vec<Packet>>;
    /// Completes encoding, emitting any remaining packets.
    fn finish(&mut self) -> Result<Vec<Packet>> {
        Ok(Vec::new())
    }
}

/// Creates a video presentation backend.
pub trait RendererFactory: Send + Sync {
    /// Stable component identifier.
    fn id(&self) -> &str;
    /// Higher priorities are tried first.
    fn priority(&self) -> i32 {
        0
    }
    /// Tests the decoded video layout and color format.
    fn supports(&self, format: &VideoFormat) -> bool;
    /// Creates a presentation surface for the given video format.
    fn create(&self, format: &VideoFormat) -> Result<Box<dyn Renderer>>;
    /// Prepares a session device that the reader can use for hardware decoding.
    fn decode_device(&self) -> Result<Option<Arc<DecodeDevice>>> {
        Ok(None)
    }
    /// Creates a surface on the exact device supplied to the reader.
    fn create_with_decode_device(
        &self,
        _format: &VideoFormat,
        _device: &DecodeDevice,
    ) -> Result<Box<dyn Renderer>> {
        Err(Error::Unsupported(
            "renderer does not share a decode device".into(),
        ))
    }
}

/// A thread-affine video presentation surface.
pub trait Renderer {
    /// Submits the newest picture due on the media timeline.
    ///
    /// Success means submitted unless [Renderer::presentation_pending] is true.
    /// A deferred backend retains at most the newest picture and retries a bounded
    /// amount of work in [Renderer::pump], including while paused. Submission
    /// means handed to the platform, not confirmation that scanout completed.
    fn present(&mut self, frame: &VideoFrame) -> Result<()>;
    /// Whether the newest submitted picture still awaits platform submission.
    ///
    /// Keep this true until successful submission, an error, or [Renderer::flush].
    /// A newer [Renderer::present] may replace the deferred picture. The player
    /// reports completion once this becomes false and retains the session through
    /// EOF while true. Hosts must keep polling and can explicitly close or seek
    /// to cancel a permanently unavailable surface; no busy retry loop is used.
    /// Synchronous renderers use the default.
    fn presentation_pending(&self) -> bool {
        false
    }
    /// Changes surface dimensions independently of the media size.
    fn resize(&mut self, width: u32, height: u32) -> Result<()>;
    /// Discards backend presentation work and clears pending completion after a discontinuity.
    fn flush(&mut self) -> Result<()> {
        Ok(())
    }
    /// Services presentation events, even when playback is paused.
    fn pump(&mut self) -> Result<()> {
        Ok(())
    }
}

/// Creates an audio output backend.
pub trait AudioSinkFactory: Send + Sync {
    /// Stable component identifier.
    fn id(&self) -> &str;
    /// Higher priorities are tried first.
    fn priority(&self) -> i32 {
        0
    }
    /// Tests compatibility with the decoded layout.
    fn supports(&self, format: &AudioFormat) -> bool;
    /// Creates a paused output with a zero played-frame counter.
    fn create(&self, format: &AudioFormat) -> Result<Box<dyn AudioSink>>;
}

/// A thread-affine audio output and device clock.
pub trait AudioSink {
    /// Submits contiguous interleaved PCM and returns the frames accepted.
    ///
    /// The sink may take fewer frames than requested and may return zero.
    fn write(&mut self, samples: &[f32]) -> Result<usize>;
    /// Returns frames from submitted PCM played since creation or flush.
    ///
    /// The counter must be monotonic and stop advancing while paused or
    /// while no submitted frames are available.
    fn played_frames(&mut self) -> Result<u64>;
    /// Stops advancement without discarding submitted PCM.
    fn pause(&mut self) -> Result<()>;
    /// Restarts advancement.
    fn resume(&mut self) -> Result<()>;
    /// Discards submitted PCM and resets the counter, preserving play mode.
    fn flush(&mut self) -> Result<()>;
}

/// Identifiers of the components negotiated for the current input.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct SelectedComponents {
    /// Combined input reader.
    pub reader: Option<String>,
    /// Standalone demuxer if the input uses a separate decoder.
    pub demuxer: Option<String>,
    /// Standalone audio decoder.
    pub audio_decoder: Option<String>,
    /// Standalone video decoder.
    pub video_decoder: Option<String>,
    /// Video output.
    pub renderer: Option<String>,
    /// Whether the reader and renderer share a native decode device.
    pub shared_video_device: bool,
    /// Audio output.
    pub audio_sink: Option<String>,
}

pub(crate) struct Entry<T: ?Sized> {
    id: String,
    priority: i32,
    factory: Arc<T>,
}

impl<T: ?Sized> Clone for Entry<T> {
    fn clone(&self) -> Self {
        Self {
            id: self.id.clone(),
            priority: self.priority,
            factory: self.factory.clone(),
        }
    }
}

#[derive(Clone, Default)]
pub(crate) struct Factories {
    readers: Vec<Entry<dyn ReaderFactory>>,
    demuxers: Vec<Entry<dyn DemuxerFactory>>,
    decoders: Vec<Entry<dyn DecoderFactory>>,
    filters: Vec<Entry<dyn FilterFactory>>,
    encoders: Vec<Entry<dyn EncoderFactory>>,
    renderers: Vec<Entry<dyn RendererFactory>>,
    audio_sinks: Vec<Entry<dyn AudioSinkFactory>>,
}

fn add<T: ?Sized>(entries: &mut Vec<Entry<T>>, entry: Entry<T>) -> Option<Entry<T>> {
    let old = remove(entries, &entry.id);
    let index = entries.partition_point(|other| other.key() < entry.key());
    entries.insert(index, entry);
    old
}

fn remove<T: ?Sized>(entries: &mut Vec<Entry<T>>, id: &str) -> Option<Entry<T>> {
    let index = entries.iter().position(|entry| entry.id == id)?;
    Some(entries.remove(index))
}

impl<T: ?Sized> Entry<T> {
    fn key(&self) -> (std::cmp::Reverse<i32>, &str) {
        (std::cmp::Reverse(self.priority), &self.id)
    }
}

macro_rules! register {
    ($doc:literal, $method:ident, $field:ident, $kind:ident) => {
        #[doc = $doc]
        pub fn $method(&self, factory: Arc<dyn $kind>) {
            let id = factory.id().to_owned();
            let priority = factory.priority();
            let replaced = {
                let mut factories = self
                    .factories
                    .write()
                    .unwrap_or_else(|state| state.into_inner());
                add(
                    &mut factories.$field,
                    Entry {
                        id,
                        priority,
                        factory,
                    },
                )
            };
            drop(replaced);
        }
    };
}

/// Shared, mutable component registrations for one or more players.
///
/// Clones share registrations. Opening a file takes a fresh snapshot, and
/// changing this registry does not affect instances in an active session.
#[derive(Clone, Default)]
pub struct Registry {
    factories: Arc<RwLock<Factories>>,
}

impl Registry {
    /// Creates an empty registry.
    pub fn new() -> Self {
        Self::default()
    }

    register!(
        "Registers or replaces a combined input reader.",
        register_reader,
        readers,
        ReaderFactory
    );
    register!(
        "Registers or replaces a demuxer.",
        register_demuxer,
        demuxers,
        DemuxerFactory
    );
    register!(
        "Registers or replaces a decoder.",
        register_decoder,
        decoders,
        DecoderFactory
    );
    register!(
        "Registers or replaces a filter.",
        register_filter,
        filters,
        FilterFactory
    );
    register!(
        "Registers or replaces an encoder.",
        register_encoder,
        encoders,
        EncoderFactory
    );
    register!(
        "Registers or replaces a video renderer.",
        register_renderer,
        renderers,
        RendererFactory
    );
    register!(
        "Registers or replaces an audio output.",
        register_audio_sink,
        audio_sinks,
        AudioSinkFactory
    );

    /// Removes all registrations with this identifier and reports whether one existed.
    pub fn remove(&self, id: &str) -> bool {
        let (reader, demuxer, decoder, filter, encoder, renderer, sink) = {
            let mut factories = self
                .factories
                .write()
                .unwrap_or_else(|state| state.into_inner());
            (
                remove(&mut factories.readers, id),
                remove(&mut factories.demuxers, id),
                remove(&mut factories.decoders, id),
                remove(&mut factories.filters, id),
                remove(&mut factories.encoders, id),
                remove(&mut factories.renderers, id),
                remove(&mut factories.audio_sinks, id),
            )
        };
        reader.is_some()
            || demuxer.is_some()
            || decoder.is_some()
            || filter.is_some()
            || encoder.is_some()
            || renderer.is_some()
            || sink.is_some()
    }

    /// Selects and creates a filter, returning its component identifier.
    pub fn create_filter(&self, format: &TrackFormat) -> Result<(String, Box<dyn Filter>)> {
        let factories = self.snapshot();
        let (entry, filter) = choose(&factories.filters, |factory| {
            factory.supports(format).then(|| factory.create(format))
        })?
        .ok_or_else(|| Error::Unsupported("no compatible filter".into()))?;
        Ok((entry.id, filter))
    }

    /// Selects and creates an encoder, returning its component identifier.
    pub fn create_encoder(
        &self,
        format: &TrackFormat,
        codec: &str,
    ) -> Result<(String, Box<dyn Encoder>)> {
        let factories = self.snapshot();
        let (entry, encoder) = choose(&factories.encoders, |factory| {
            factory
                .supports(format, codec)
                .then(|| factory.create(format, codec))
        })?
        .ok_or_else(|| Error::Unsupported(format!("no compatible encoder for {codec}")))?;
        Ok((entry.id, encoder))
    }

    pub(crate) fn snapshot(&self) -> Factories {
        self.factories
            .read()
            .unwrap_or_else(|state| state.into_inner())
            .clone()
    }
}

fn choose<F: ?Sized, T>(
    entries: &[Entry<F>],
    mut create: impl FnMut(&F) -> Option<Result<T>>,
) -> Result<Option<(Entry<F>, T)>> {
    for entry in entries {
        match create(entry.factory.as_ref()) {
            Some(Ok(instance)) => return Ok(Some((entry.clone(), instance))),
            Some(Err(Error::Unsupported(_))) | None => {}
            Some(Err(error)) => return Err(error),
        }
    }
    Ok(None)
}

type RendererSelection = (Entry<dyn RendererFactory>, Box<dyn Renderer>);

/// A decoded input chosen by negotiation and opened on the decode worker thread.
pub(crate) struct OpenedInput {
    pub info: MediaInfo,
    pub selected: SelectedComponents,
}

/// An input to try, in negotiation order. The decode worker opens it.
pub(crate) enum InputCandidate {
    Reader {
        entry: Entry<dyn ReaderFactory>,
        device: Option<Arc<DecodeDevice>>,
    },
    Demuxer(Entry<dyn DemuxerFactory>),
}

pub(crate) struct OpenedComponents {
    pub info: MediaInfo,
    pub renderer_owns_surfaces: bool,
    pub renderer: Option<Box<dyn Renderer>>,
    pub sink: Option<Box<dyn AudioSink>>,
    pub selected: SelectedComponents,
    _renderer: Option<Arc<dyn RendererFactory>>,
    _sink: Option<Arc<dyn AudioSinkFactory>>,
}

impl Factories {
    /// Negotiates host-thread outputs; `open_input` opens each candidate on the worker.
    pub(crate) fn open(
        &self,
        path: &Path,
        open_input: &mut dyn FnMut(InputCandidate) -> Result<OpenedInput>,
    ) -> Result<OpenedComponents> {
        let mut readers = self.readers.iter().peekable();
        let mut demuxers = self.demuxers.iter().peekable();
        loop {
            let use_reader = match (readers.peek(), demuxers.peek()) {
                (Some(reader), Some(demuxer)) => reader.key() <= demuxer.key(),
                (Some(_), None) => true,
                (None, Some(_)) => false,
                (None, None) => break,
            };
            let opened = if use_reader {
                let entry = readers.next().expect("selected a reader");
                self.open_reader(path, entry, open_input)
            } else {
                let entry = demuxers.next().expect("selected a demuxer");
                if entry.factory.supports(path) {
                    open_input(InputCandidate::Demuxer(entry.clone()))
                        .and_then(|input| self.outputs(input, None))
                        .map(Some)
                } else {
                    Ok(None)
                }
            };
            match opened {
                Ok(Some(components)) => return Ok(components),
                Ok(None) | Err(Error::Unsupported(_)) => {}
                Err(error) => return Err(error),
            }
        }
        Err(Error::Unsupported(format!(
            "no compatible playback components for {}",
            path.display()
        )))
    }

    /// Opens a negotiated input on the calling (decode worker) thread.
    pub(crate) fn open_input(
        &self,
        path: &Path,
        candidate: InputCandidate,
    ) -> Result<(Box<dyn Reader>, SelectedComponents)> {
        match candidate {
            InputCandidate::Reader { entry, device } => {
                let input = match &device {
                    Some(device) => entry
                        .factory
                        .open_with_decode_device(path, device.as_ref())?,
                    None => entry.factory.open(path)?,
                };
                Self::validate_reader(path, &entry, input.info())?;
                let selected = SelectedComponents {
                    reader: Some(entry.id.clone()),
                    ..Default::default()
                };
                Ok((input, selected))
            }
            InputCandidate::Demuxer(entry) => {
                let demuxer = entry.factory.open(path, Box::new(File::open(path)?))?;
                let (reader, selected) = PipelineReader::new(self, &entry, demuxer)?;
                Ok((Box::new(reader), selected))
            }
        }
    }

    fn open_reader(
        &self,
        path: &Path,
        entry: &Entry<dyn ReaderFactory>,
        open_input: &mut dyn FnMut(InputCandidate) -> Result<OpenedInput>,
    ) -> Result<Option<OpenedComponents>> {
        let factory = entry.factory.as_ref();
        let capabilities = factory.capabilities();
        if !capabilities
            .iter()
            .any(|capability| capability.accepts_path(path))
        {
            return Ok(None);
        }
        if factory.supports_device_decode()
            && let Some(renderer) = self.renderers.first()
        {
            match Self::open_device_reader(entry, renderer, open_input) {
                Ok(Some((input, output))) => {
                    return self.outputs(input, Some(output)).map(Some);
                }
                Ok(None) | Err(Error::Unsupported(_)) => {}
                Err(error) => return Err(error),
            }
        }
        let input = open_input(InputCandidate::Reader {
            entry: entry.clone(),
            device: None,
        })?;
        self.outputs(input, None).map(Some)
    }

    fn validate_reader(
        path: &Path,
        entry: &Entry<dyn ReaderFactory>,
        info: &MediaInfo,
    ) -> Result<()> {
        if entry
            .factory
            .capabilities()
            .iter()
            .any(|capability| capability.accepts_path(path) && capability.accepts_output(info))
        {
            return Ok(());
        }
        Err(Error::InvalidData(format!(
            "{} produced an undeclared format",
            entry.id
        )))
    }

    fn open_device_reader(
        entry: &Entry<dyn ReaderFactory>,
        renderer: &Entry<dyn RendererFactory>,
        open_input: &mut dyn FnMut(InputCandidate) -> Result<OpenedInput>,
    ) -> Result<Option<(OpenedInput, RendererSelection)>> {
        let Some(device) = renderer.factory.decode_device()? else {
            return Ok(None);
        };
        let input = open_input(InputCandidate::Reader {
            entry: entry.clone(),
            device: Some(device.clone()),
        })?;
        let Some(format) = input.info.video else {
            return Ok(None);
        };
        if !renderer.factory.supports(&format) {
            return Ok(None);
        }
        let output = renderer
            .factory
            .create_with_decode_device(&format, device.as_ref())?;
        Ok(Some((input, (renderer.clone(), output))))
    }

    fn outputs(
        &self,
        input: OpenedInput,
        prepared_renderer: Option<RendererSelection>,
    ) -> Result<OpenedComponents> {
        let OpenedInput { info, mut selected } = input;
        info.validate()?;
        let renderer_owns_surfaces = prepared_renderer.is_some();
        selected.shared_video_device = renderer_owns_surfaces;
        let renderer = match (prepared_renderer, info.video) {
            (Some(output), _) => Some(output),
            (None, Some(format)) if !self.renderers.is_empty() => Some(
                choose(&self.renderers, |factory| {
                    factory.supports(&format).then(|| factory.create(&format))
                })?
                .ok_or_else(|| Error::Unsupported("no compatible video output".into()))?,
            ),
            _ => None,
        };
        let sink = match info.audio {
            Some(format) if !self.audio_sinks.is_empty() => Some(
                choose(&self.audio_sinks, |factory| {
                    factory.supports(&format).then(|| factory.create(&format))
                })?
                .ok_or_else(|| Error::Unsupported("no compatible audio output".into()))?,
            ),
            _ => None,
        };
        let (renderer, renderer_factory) = match renderer {
            Some((entry, instance)) => {
                selected.renderer = Some(entry.id);
                (Some(instance), Some(entry.factory))
            }
            None => (None, None),
        };
        let (sink, sink_factory) = match sink {
            Some((entry, instance)) => {
                selected.audio_sink = Some(entry.id);
                (Some(instance), Some(entry.factory))
            }
            None => (None, None),
        };
        Ok(OpenedComponents {
            info,
            renderer_owns_surfaces,
            renderer,
            sink,
            selected,
            _renderer: renderer_factory,
            _sink: sink_factory,
        })
    }
}

const MAX_DECODED_BATCH: usize = 32;

struct TrackDecoder {
    track_id: u32,
    decoder: Box<dyn Decoder>,
    _factory: Arc<dyn DecoderFactory>,
}

struct PipelineReader {
    info: MediaInfo,
    demuxer: Box<dyn Demuxer>,
    decoders: Vec<TrackDecoder>,
    output: VecDeque<MediaFrame>,
    drain_index: Option<usize>,
    _factory: Arc<dyn DemuxerFactory>,
}

impl PipelineReader {
    fn new(
        factories: &Factories,
        entry: &Entry<dyn DemuxerFactory>,
        demuxer: Box<dyn Demuxer>,
    ) -> Result<(Self, SelectedComponents)> {
        let mut info = MediaInfo {
            duration: demuxer.duration(),
            ..Default::default()
        };
        let mut selected = SelectedComponents {
            demuxer: Some(entry.id.clone()),
            ..Default::default()
        };
        let mut decoders = Vec::new();
        for track in demuxer.tracks() {
            if match track.format {
                TrackFormat::Audio(_) => info.audio.is_some(),
                TrackFormat::Video(_) => info.video.is_some(),
            } {
                continue;
            }
            if let Some((entry, decoder)) = choose(&factories.decoders, |factory| {
                factory.supports(track).then(|| factory.create(track))
            })? {
                match track.format {
                    TrackFormat::Audio(format) => {
                        info.audio = Some(format);
                        selected.audio_decoder = Some(entry.id);
                    }
                    TrackFormat::Video(format) => {
                        info.video = Some(format);
                        selected.video_decoder = Some(entry.id);
                    }
                }
                decoders.push(TrackDecoder {
                    track_id: track.id,
                    decoder,
                    _factory: entry.factory,
                });
            }
        }
        info.validate()?;
        Ok((
            Self {
                info,
                demuxer,
                decoders,
                output: VecDeque::new(),
                drain_index: None,
                _factory: entry.factory.clone(),
            },
            selected,
        ))
    }

    fn enqueue(&mut self, frames: Vec<MediaFrame>) -> Result<()> {
        if frames.len() > MAX_DECODED_BATCH {
            return Err(Error::InvalidData(
                "decoder returned more than 32 frames in one call".into(),
            ));
        }
        self.output.extend(frames);
        Ok(())
    }
}

impl Reader for PipelineReader {
    fn info(&self) -> &MediaInfo {
        &self.info
    }

    fn next(&mut self) -> Result<Option<MediaFrame>> {
        loop {
            if let Some(frame) = self.output.pop_front() {
                return Ok(Some(frame));
            }
            if let Some(index) = self.drain_index {
                let Some(track) = self.decoders.get_mut(index) else {
                    return Ok(None);
                };
                let frames = track.decoder.drain()?;
                self.drain_index = Some(index + 1);
                self.enqueue(frames)?;
                continue;
            }
            match self.demuxer.next()? {
                Some(packet) => {
                    if let Some(track) = self
                        .decoders
                        .iter_mut()
                        .find(|track| track.track_id == packet.track_id)
                    {
                        let frames = track.decoder.decode(packet)?;
                        self.enqueue(frames)?;
                    }
                }
                None => self.drain_index = Some(0),
            }
        }
    }

    fn seek(&mut self, position: Duration) -> Result<()> {
        self.demuxer.seek(position)?;
        for track in &mut self.decoders {
            track.decoder.flush()?;
        }
        self.output.clear();
        self.drain_index = None;
        Ok(())
    }
}
