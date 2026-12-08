# Media Foundation input bridge

`system_reader::register` enables a synchronous Media Foundation Source Reader for local MP4 files. The first H.264 video and AAC audio tracks are decoded by Windows. The bridge copies CPU-visible NV12 and normalizes interleaved PCM16 to `f32`. It reports the formats accepted by the OS and uses Media Foundation presentation timestamps. Seeking flushes the Source Reader and discards video and trims audio before the new timestamp.

Windows 10 installations need Media Foundation and its H.264/AAC decoders. The bridge supports even NV12 image dimensions and stable decoded image and audio formats. It accepts compatible stride changes and rejects changes to the published frame or audio layout. If Media Foundation leaves the video color description unspecified, the bridge uses limited range and chooses BT.601 up to 576 rows or BT.709 above that.

## Safety audit

- Every reader stays on its opening thread. A successful `CoInitializeEx` is balanced on that thread, including when COM was already initialized with the requested model. If the host has a different apartment model, the reader uses that apartment without changing the host's COM count. COM interfaces drop before `MFShutdown` and before the reader's COM initialization is released.
- The URL call borrows an owned, NUL-terminated UTF-16 path through the synchronous call. The Source Reader has no application callback. Calls use live interfaces, documented selectors and initialized out slots, and take ownership of returned COM interfaces and variants through the Windows projection.
- Packed video copies use a validated NV12 extent matching the size reported by Media Foundation. The ordinary media-buffer path checks the current byte extent against the locked allocation and the Rust slice bound. A guard unlocks the buffer on success and on early return. Rust copies validated byte ranges before releasing the COM references. No raw media-buffer pointer reaches a public type.
- The `windows` dependency uses the pre-generated Win32 bindings with default features disabled. It consumes operating system interfaces and requires no COM authoring macros. [Microsoft windows-rs crate guide](https://github.com/microsoft/windows-rs/blob/ac9f713f12ba61f08ad93636c7b5d602988b8320/crates/libs/windows/readme.md)

The integration test uses the original H.264/AAC MP4 fixture to check decoded format, pixels, audio samples, timestamps, seek, rewind and exhaustion. Windows target cross-checks on Linux compile the test. The runtime test requires a Windows runner with Media Foundation installed. [Fixture provenance](../../tests/fixtures/sample.mp4.md)
