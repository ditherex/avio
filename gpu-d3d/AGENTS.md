# `gpu-d3d/` — engine-gpu-d3d (Windows-only skeleton)

D3D11/D3D12 device + DXGI swapchain; exports `ID3D12Resource*` / `ID3D11Texture2D*`. Skeleton (Phase 4) — real code lands on Windows hardware. Plan: `docs/05-next-steps.md` Step 6; machine plan: `docs/archive/11-windows-workstation.md`.

## Commands (from repo root)

```sh
cargo check -p engine-gpu-d3d   # stub on Linux (allow(unused) off-Windows); real builds on Windows CI
```

`d3d11` / `d3d12` features link `windows-rs` + `gpu-allocator` — Windows targets only.

## Boundaries

- One backend per agent with `gpu-vulkan/` + `gpu-metal/` (`docs/13-parallel-agents.md`); prefer the same owner as the two `interop/src/windows_*.rs` rows.
- D3D11VA→D3D12 readback goes through the D3D11 staging texture — no D3D12 readback heap in v1 (`docs/14` §4b).
- Windows is last by design (messiest interop; D3D-last per `docs/09-master-plan-status.md` Principle 6 row).

## Do NOT do here

- Validate on Linux — no D3D runtime here; compile-level only.
- Hand-write DXGI/D3D bindings — `windows-rs` owns them.
