# `gpu-d3d/` — engine-gpu-d3d (Windows backend, Phase 4 in progress)

D3D11/D3D12 device + DXGI swapchain. Exports `ID3D12Resource*` / `ID3D11Texture2D*`. Device creation merged (docs/19 step 1a). Swapchain/interop pending. Plan: `docs/22-d3d11-full-path-plan.md`. Machine plan: `docs/archive/11-windows-workstation.md`.

## Commands (from repo root)

```sh
cargo check -p engine-gpu-d3d   # stub on Linux (allow(unused) off-Windows); real builds on Windows CI
# Real Windows code cross-checked FROM Linux (one-time per toolchain:
# rustup target add x86_64-pc-windows-msvc — re-add after any toolchain
# reinstall, the component wipes with it).
# Compiles device.rs/frame.rs/etc for real — not the NotBuilt stub. Execution still needs the Windows box.
cargo check -p engine-gpu-d3d --features d3d11 --target x86_64-pc-windows-msvc
```

`d3d11` / `d3d12` features link `windows-rs` + `gpu-allocator` — Windows targets only.

## Boundaries

- One backend per agent with `gpu-vulkan/` + `gpu-metal/` (`docs/13-parallel-agents.md`). Prefer the same owner as the two `interop/src/windows_*.rs` rows.
- D3D11VA→D3D12 readback goes through the D3D11 staging texture — no D3D12 readback heap in v1 (`docs/14` §4b).
- Windows is last by design (messiest interop. D3D-last per `docs/09-master-plan-status.md` Principle 6 row).

## Do NOT do here

- Validate on Linux — no D3D runtime here. Compile-level only.
- Hand-write DXGI/D3D bindings — `windows-rs` owns them.
- Write D3D11/DXGI code from memory, from headers, or from the crate alone.
  Workflow is **crate → plan → probe → code** (`docs/20` Part 7): the crate
  enforces shapes for free and its `///` comments are usually accurate — read
  both first — but a method with no doc comment tells you nothing about
  runtime semantics, and that is exactly where the expensive bugs live. Probe
  before coding, record the observation in `docs/20`.
- Enable a `windows` feature you don't use, or miss one you need:
  `windows-rs` has 334 `Win32_*` feature flags and a missing flag surfaces as
  a confusing "no method named X", not a clean error (`docs/20` Part 7).
