# Avio Spec Pack — for external review (Neo)

> Prepared 2026-10-11 on `main` for file:line review. Each file states what
> the code **is**, what is **proven**, what is **planned**, and **why**.
> Review ask per file: list issues, improvements, and anything better —
> cite `file:line` in this worktree for every claim, as established practice.
> Unverifiable claims will be sent back.
>
> Map: `00` this index · `01` control plane (ABI/threads/events) ·
> `02` data plane (decode→GPU→screen) · `03` testing (runners/proof) ·
> `04` scope verdicts (what we won't build + why) · `05` Windows handoff
> (machine envelope + proven + next).
>
> Normative project docs (conflicts: these win in this order): `docs/09-master-plan-status.md`
> (gap list) → `docs/04-decisions.md` (why) → `docs/01-master-plan.md` (goal).
> This pack **summarizes**; it overrules nothing.

## Status snapshot (the numbers behind every file)

- ABI: `ENGINE_API_VERSION` 0.7 · properties kinds 1–17 · events 0–18
  (`ffi/include/engine.h`, cbindgen-generated, `cargo xtask check-header` green).
- Toolchains: Rust 1.99.0 (profiles keep default unwind — `catch_unwind` works;
  never set `panic = "abort"` without revisiting the FFI contract) · VM
  FFmpeg 7.1.1-dev · Windows FFmpeg 8.1.2 shared (per-env bindgen,
  self-consistent) · baseline OS: Windows 10 Insider 10.0.26100 (video
  decode/processing interfaces need Win8+ — probed at `engine_create`).
- libmpv parity: 40/45 `client.h` functions, 16/19 events, `stream_cb.h` 1/1,
  `render.h` 0/8 diverged by design (`docs/16-libmpv-parity.md` §0).
- Proof: 298 headless Rust asserts / 0 failed (35 suites,
  `cargo test --workspace --no-default-features`); C harness 472 asserts Unix /
  470 Windows, 0 failed, 10/10 binaries (`ffi/tests/c/run.sh`, `run.ps1`).
- Platforms runtime-proven: **0**. No pixel, no sound, on any machine, ever.
