# `decode/` — engine-decode

FFmpeg wrapper: demux, decode, HW-surface extraction only. Reuse verdict: thin wrapper, never codec internals (`docs/01-master-plan.md` §9 and `docs/04-decisions.md` 2026-10 binding entry).

## Commands (from repo root)

```sh
cargo check -p engine-decode                        # stub build, no FFmpeg
cargo check -p engine-decode --features ffmpeg      # real bindings
cargo test -p engine-decode --features ffmpeg --test format_coverage
cargo test -p engine-decode --features ffmpeg --test demux_metadata
cargo test -p engine-decode --features ffmpeg --test audio_decode
cargo run -p engine-decode --example phase0_dump --features ffmpeg  # headless dump
```

## Boundaries

- One file per agent max (`docs/13-parallel-agents.md`): `src/demux.rs`, `src/decoder.rs`, `src/audio.rs`, `src/hw_accel.rs`, `src/hw_frame.rs`, `src/packet_queue.rs`.
- `ffi/src/lib.rs` reads `StreamInfo`/`Demuxer` (`MediaInfo` fill) — shape changes need the FFI reader updated in sequence.
- `CpuFrame` lives in `src/hw_frame.rs` (re-exported at the crate root) — readback arms and `render/` import it. Never create a second carrier.
- `get_format` matches per HW kind: VAAPI, CUDA, D3D11VA, VideoToolbox, MediaCodec, VDPAU. A new HW kind must extend the match. Otherwise decode falls back to software with no error and no crash.
- `decode/` emits `HwFrame`. Frame dispatch lives in `ffi/src/playback.rs` (`render_frame` ~275, with `render_vaapi` ~308 and `render_software` ~367 arms) — duplicate neither here. Per-frame tier fallback + probing pending per `docs/14` steps 3–4.

## Do NOT do here

- Add codec implementations (`openh264`, `vpx-rs`, pure-Rust H.264) — decode stays a thin FFmpeg wrapper (root rule and `docs/04-decisions.md`).
- Read `AVDictionaryEntry` lists directly. Iterate tags with the `av_dict_get` loop (`docs/11-abi-blueprints.md` §2.5).
