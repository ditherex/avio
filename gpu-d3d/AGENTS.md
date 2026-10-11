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
- **Write D3D11/DXGI code from memory or from headers.** Read
  [`docs/20-d3d11-windows-traps.md`](../docs/20-d3d11-windows-traps.md)
  first. It records five D3D "facts" that were wrong until measured on real
  hardware, each with the symptom it caused. In short:
  `SetMultithreadProtected` returns the *previous* state (not a success flag);
  `QueryInterface(ID3D11DeviceContext)` returns `E_NOINTERFACE` — use
  `GetImmediateContext`; `Interface::from_raw` is owned and does **not**
  AddRef (use `from_raw_borrowed` + `clone`); a `SINGLETHREADED` device
  does not implement `ID3D11Multithread` at all; and there is no
  `D3D11_FORMAT_SUPPORT_SHADER_RESOURCE` (it is `..._SHADER_SAMPLE`).
  If you need a fact that is not in that doc, **measure it with a throwaway
  probe** and record the observation — do not infer it.
