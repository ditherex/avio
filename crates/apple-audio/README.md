# macOS audio output

`AudioFactory` provides the `macos.coreaudio` audio sink. It opens the default output with AudioToolbox's Audio Queue Services for mono or stereo interleaved f32 PCM. The first queued PCM starts the device after resume. Four reusable buffers provide bounded backpressure, and the callback returns buffers without allocating, taking a lock, or calling playback code.

The sink counts media frames using AudioToolbox's scheduled buffer timestamps and queue sample clock. An underrun advances the device clock through silence without advancing the media clock. Pause preserves submitted buffers and freezes reported progress. Resume restarts the queue, and flush synchronously discards queued audio and resets the media clock while preserving play mode.

The only Rust dependency is `playback-core`. The plugin links the system `AudioToolbox` framework. Audio Queue Services are available from macOS 10.5, while this Rust toolchain defaults to macOS 11.0 on Apple silicon and 10.12 on Intel.

## Safety contract

- The sink and native queue stay on their constructing thread. The callback shares only a stable atomic buffer mask with the owner.
- CoreAudio owns the buffer allocations. The owner writes only to a buffer granted at creation or returned by a completion callback. A successful enqueue transfers access back to CoreAudio.
- Synchronous disposal on the owning thread stops callback access before the callback allocation is reclaimed. If disposal fails, the allocation remains live so a late callback can safely return.

## References

The pinned Makepad Apple Audio Unit implementation was reviewed for callback lifetime and native-device ownership, and Rune's macOS AudioQueue implementation was reviewed for preallocation and synchronous teardown. The adapter implements its own scheduling and uses the AudioToolbox API directly. [Pinned reference revisions](../../refs/REFS.md) · [Apple Audio Queue Services](https://developer.apple.com/documentation/audiotoolbox/audio-queue-services)
