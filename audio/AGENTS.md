# `audio/` — engine-audio

`AudioBackend` trait + `NullBackend` + negotiation types; interim audible `CpalBackend` behind `cpal-output`. Canonical design: `docs/08-audio-design.md`.

## Commands (from repo root)

```sh
cargo check -p engine-audio
cargo check -p engine-audio --features cpal-output   # needs ALSA headers on Linux
cargo test -p engine-audio --no-default-features     # NullBackend unit tests
cargo test -p engine-audio --features ffmpeg --test av_sync_roundtrip
cargo test -p engine-audio --features cpal-output --test cpal_probe  # skips gracefully when headless
```

## Boundaries

- One owner per task with `core/src/sync.rs` (`docs/13-parallel-agents.md`): this crate reports device delay; `core` owns delay→clock correction.
- Native backends (PipeWire/WASAPI/AUHAL) are Phase 5, hardware-gated — not coded; their lifetime lives in the sketched `engine_audio_*` surface (`docs/08-audio-design.md` §5).

## Do NOT do here

- Enable `cpal-output` by default — default builds must never need system audio headers.
- Start native backends before Tier-1 + lavapipe unblock hardware validation (`docs/05-next-steps.md` order).
