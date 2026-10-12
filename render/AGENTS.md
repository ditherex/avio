# `render/` — engine-render (libplacebo pipeline)

Frames → libplacebo render → output texture. v1 = FFI shim (`src/engine_placebo_shim.c` + `src/ffi.rs` + `src/pipeline.rs`). v2 shader-IR replacement deferred. Pipeline spec: `docs/01-master-plan.md` §6. Upload-entry design: `docs/14-tier1-fallback-design.md` §6.

## Commands (from repo root)

```sh
cargo check -p engine-render
cargo check -p engine-render --features libplacebo
```

## Boundaries

- One crate per agent with `present/` (`docs/13-parallel-agents.md`).
- `build.rs` probes `libplacebo` + `libavutil` via pkg-config and compiles the C shim only when the feature is on — stub builds never touch C.
- Colour/HDR metadata flows unchanged through all tiers (`decode/src/hw_frame.rs`). The Tier-1/Tier-2 upload shares one render tail — no duplicated colour logic (`docs/14` §6).
- Drop order: pipeline before device (`docs/04-decisions.md` 2026-08 render entry).

## Do NOT do here

- Hand-write colour science — this crate's hand-work is sequencing around libplacebo (root rule and `docs/04-decisions.md` entry).
- Build `pl_*` structs in Rust where bindgen is fragile — thin C glue in the shim is the committed pattern, not a violation.
