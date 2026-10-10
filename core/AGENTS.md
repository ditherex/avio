# `core/` — engine-core

Orchestrator: clock, state machine, event bus, properties, A/V sync primitives. Canonical rationale: `docs/04-decisions.md` (§8: threading model, error convention).

## Commands (from repo root)

```sh
cargo check -p engine-core
cargo test -p engine-core --no-default-features
```

## Boundaries

- `src/property.rs` + `src/params.rs` are hotspots (`docs/13-parallel-agents.md`): sequence with `ffi/src/lib.rs` — one agent at a time, never parallel with an FFI property change.
- `src/clock.rs`, `src/state.rs`, `src/event.rs`, `src/sync.rs`, `src/async_req.rs` are parallelizable with care (shared `core` API surface).
- The single threading model lives in `ffi/src/playback.rs`; `core/thread_model.rs` was deleted (2G-2) — do not reintroduce a second one.

## Do NOT do here

- Add a `PropertyKind` without updating the `ffi` format table + `engine.h` regen in the same sequenced change (`docs/12-master-plan-0-6.md` §2.4 pattern).
- Own audio-device delay here; `core` consumes delay→clock correction, `audio/` reports the delay.
