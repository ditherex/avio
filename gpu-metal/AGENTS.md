# `gpu-metal/` — engine-gpu-metal (macOS-only skeleton)

`MTLDevice` + command queue + `CAMetalLayer` presentation; exports `MTLTexture`. Skeleton (Phase 3). Plan: `docs/05-next-steps.md` Step 5.

## Commands (from repo root)

```sh
cargo check -p engine-gpu-metal   # stub on Linux; real builds on macOS CI
```

`metal` feature links `objc2-metal` + `objc2-foundation` — macOS targets only. Without it every call returns `GpuMetalError::NotBuilt`.

## Boundaries

- One backend per agent (`docs/13-parallel-agents.md`); prefer the same owner as `interop/src/macos_videotoolbox_metal.rs`.
- Cleanest interop story (IOSurface) — validates the ABI is genuinely platform-agnostic once running.

## Do NOT do here

- Validate on Linux — a macOS machine is required.
- Hand-write Metal bindings — `objc2-metal` owns them.
