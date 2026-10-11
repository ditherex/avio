# `ffi/` — engine-ffi (the product surface)

Stable C ABI: context lifecycle, transport controls, properties, events, frame acquire/release. Contract spec: `docs/01-master-plan.md` §4; version roadmap: `docs/12-master-plan-0-6.md` Part 1.

## Commands (from repo root)

```sh
cargo check -p engine-ffi
cargo check -p engine-ffi --features linux-vaapi-vulkan,libplacebo
cargo xtask gen-header     # after ANY FFI change
cargo xtask check-header   # must be green before stopping
ffi/tests/c/run.sh         # 10 binaries (smoke/props/eof/playlist/node + 5 mpv_*), ALL GREEN required
```

## Boundaries

- Hotspots — sequence, never parallelize (`docs/13-parallel-agents.md`): `src/lib.rs`, `src/playback.rs`, `include/engine.h`, plus `core/src/property.rs`.
- `include/engine.h` is a sequenced hotspot (`docs/13-parallel-agents.md`): change `src/`, then `cargo xtask gen-header` (`cbindgen.toml`).
- One threading model (`src/playback.rs`); error convention = return codes + `engine_last_error` (`docs/04-decisions.md` §8).
- `examples/phase1_import.rs` is hardware-gated (needs GPU + display) — do not attempt in this VM.

## Do NOT do here

- Re-enter `do_play`/`do_pause`/`do_seek` internals as extern fns; externs wrap the internals (`docs/02-current-state.md` ABI 0.5 row).
- Add scripting/IPC APIs — post-1.0 / NEVER scope (`docs/04-decisions.md` 2026-10 entries). (The S10 async family — `*_async` externs + reply events over `core/src/async_req.rs` — is LANDED, not banned: wake-slot dispatch, no new threads, sync stays the fast path.)
