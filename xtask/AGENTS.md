# `xtask/` — build tooling (header gen, CI matrix)

Three commands; CWD must be workspace root. Reconciliation history: `docs/archive/06-cbindgen-reconciliation.md`.

## Commands (from repo root)

```sh
cargo xtask gen-header     # regen ffi/include/engine.h from ffi/ via cbindgen.toml
cargo xtask check-header   # verify checked-in header matches; green before stopping
cargo xtask ci-matrix      # print cargo feature-matrix JSON for .github/workflows/ci.yml
```

## Boundaries

- Tooling is parallel-safe (`docs/13-parallel-agents.md`): whoever merges second after overlapping `engine.h` changes re-runs `gen-header` + `check-header`.
- `xtask` is never published, never linked into the engine binary (`src/main.rs` only).

## Do NOT do here

- Bypass `check-header` in CI — it fails the next PR on a stale header.
- Run from a subdirectory — workspace-root resolution is CWD-based.
