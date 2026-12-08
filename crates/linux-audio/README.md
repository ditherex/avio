# Linux audio output

Linux hosts can register `linux_audio::AudioFactory` with the playback registry using `linux_audio::register(&registry)`. The component identifies itself as `linux.pipewire`. It accepts mono or stereo interleaved f32 at 8–192 kHz and uses the PipeWire session manager's default audio routing. The system needs PipeWire 1.1 or later and a route to an audio sink.

The adapter opens the system `libpipewire-0.3.so.0` at runtime. Builds require neither PipeWire headers nor an audio server. The library graph uses the MIT-licensed PipeWire client ABI and the system loader. The adapter ships only this Rust code and has no Cargo dependencies beyond `playback-core`. [PipeWire 1.4.2 license](https://gitlab.freedesktop.org/pipewire/pipewire/-/blob/1.4.2/COPYING)

The stream starts paused. A bounded queue accepts partial writes. The clock estimates played PCM from the PipeWire graph's device latency and queue timestamps. Padding silence leaves the media counter unchanged. Pause freezes the counter and keeps pending samples. Flush discards pending PCM, resets the counter and preserves the requested playback mode.

Makepad's pinned `platform/hal/src/backend/linux/media/pulse_audio.rs` informed the review of bounded setup and callback ownership. Rune's pinned `crates/rune-media/src/audio/linux/pulse.rs` informed the review of latency queries and device teardown. The adapter uses separately declared PipeWire ABI types and contains original implementation code. [Pinned references](../../refs/REFS.md)
