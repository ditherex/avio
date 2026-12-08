# AVFoundation input bridge

`apple_reader::register` enables local MP4 playback on macOS with the system H.264 and AAC decoders. The reader selects the first matching track of each kind, then reads actual decoded samples to negotiate video size and audio layout. It returns CPU BGRA and interleaved Float32 PCM. The video format uses decoded storage dimensions and full-range RGB. Track rotation, non-square pixel correction and HDR output are outside this bridge's SDR presentation path. [AVAssetReader](https://developer.apple.com/documentation/avfoundation/avassetreader) · [AVAssetReaderTrackOutput](https://developer.apple.com/documentation/avfoundation/avassetreadertrackoutput)

The reader keeps at most one decoded item per track while ordering video and audio by their asset presentation timestamps. A seek creates an independent reader for the requested asset time range and discards video or trims whole audio frames before the new position. Failed reader creation preserves the old reader. EOF releases the active reader, while the asset stays available for another seek. [AVAssetReader time range](https://developer.apple.com/documentation/avfoundation/avassetreader/timerange) · [Core Media time](https://developer.apple.com/documentation/coremedia/cmtime)

## Safety audit

- AVFoundation objects stay in one reader session on its opening thread. The source URL uses an owned, NUL-terminated native file path. The track is retained by its asset and the bridge passes only documented output settings. Autorelease pools surround framework operations. Dropping an active reader cancels its background read-ahead.
- The bridge validates the BGRA pixel layout and locks its native base address for read-only access. The checked dimensions, stride and byte count bound each row copy. Padding and raw buffers stay inside Core Video. A guard unlocks on return and on error. [Core Video pixel buffer](https://developer.apple.com/documentation/corevideo/cvpixelbuffer)
- The bridge checks the native PCM stream description, frame count and block-buffer extent before copying into initialized Rust storage. Core Media copies fragmented block buffers through its own API. The reader accepts finite little-endian Float32 PCM and trims on complete interleaved audio-frame boundaries. [Core Media block buffer](https://developer.apple.com/documentation/coremedia/cmblockbuffer)
- The Rust projection is `objc2` 0.6.5 and the selected 0.3.2 Apple framework wrapper crates. The dependency graph uses MIT, Apache-2.0 or Zlib licenses. The underlying codecs are provided by macOS. [objc2](https://github.com/madsmtm/objc2)

The reader was compiled with Clippy on a Debian host for `aarch64-apple-darwin` and `x86_64-apple-darwin`. Actual AVFoundation decode and seek require a native macOS runner.
