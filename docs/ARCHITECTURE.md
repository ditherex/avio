# Playback architecture proposal

A host constructs a Registry and gives it to a Player. The core owns presentation time, stream descriptions, decoded frame types, capability negotiation and playback state. Concrete components live in separately selectable packages. Hosts can register or remove factories before opening a session. Each active session retains its selected factories and instances until close. A fresh open takes a new registry snapshot.

## Data flow and ownership

A Source provides a seekable byte stream or OS resource. A demuxer produces timestamped packets with track IDs and format descriptors. Decoders turn packets into owned audio blocks or video frames. Filters transform these items and encoders consume them for export. An AudioSink consumes interleaved samples and reports played frames. A Renderer presents the most recent due frame. Audio is the master clock while a device is playing. A monotonic clock drives video-only playback. Audio buffers carry their sample rate and channel count. Video planes carry explicit dimensions, strides, matrix and quantization range. GPU frames carry a typed, reference-counted resource whose owning adapter controls device identity, synchronization and release.

Each component registers in process through safe Rust traits. A session probes capabilities, orders eligible factories by priority with a stable ID tie-breaker and reports the selected components. A plugin can supply multiple components. A platform reader that configures OS demuxing and decoding together must expose its supported input/output combinations during negotiation. The portable proof decodes PCM in RIFF/WAVE and planar video in YUV4MPEG2 using safe Rust. The core and the host API contain no format parsers.

A session owns the input cursor and all output queues. Bound the number of outstanding frames and the audio lead. Pause freezes presentation time. Seek invalidates queued work, flushes outputs and restarts the timeline at the requested position. End of playback follows input exhaustion and output drain. Resize changes the presentation surface independently of the media timeline. Deliver errors to the host and release resources on all terminal transitions.

## Platform and ABI boundaries

Windows 10 feature level 11_0 comes first. Media Foundation supplies MP4 demuxing and H.264/AAC decoding, D3D11 presents SDR frames in a resizable window, and WASAPI supplies audio and device timing. Milestone one permits CPU-visible decoded frames. Following milestones add hardware decoding and zero-copy, then Linux Vulkan and macOS Metal. HDR presentation needs separate display negotiation.

The public Rust surface is a Player and a runtime Registry. The original C interface uses opaque handles, explicit destruction, stable integer errors and a single media_ symbol prefix. Each C entry point documents ownership, threading and lifetime. Platform and C bridge packages own all unsafe operations, each with a safety rationale. Compile safe packages with forbid(unsafe_code). Plan a separately versioned C plugin table after milestone one. Keep Rust vtables inside a single Rust build.

## Acceptance

Linux runs the portable formats through public APIs against self-made, checksummed files. Compile the Windows target on Linux. Execute Windows integration tests on a Windows host using WARP, including readback for BT.601/709/2020 at both ranges and swapchain resize. Exercise MP4 playback, audio clock progression, pause/resume, seek and drain through EOF. A C integration program opens a real file, drives playback and releases the handle. Physical GPU coverage is a separate manual/nightly check. Report missing audio devices separately from a passing WASAPI execution.

Use integration tests exclusively. Examples are ordinary programs exercised from integration tests. Keep public-API fuzzers and benchmarks in separate targets. Record tested behavior and outstanding platform evidence in the README.
