# `interop/` — engine-interop (the core original work)

Per-(decode-surface × GPU-backend) zero-copy import shims. VAAPI→Vulkan and D3D11VA→D3D11 are real code with Tier-1 readback arms. NVDEC and VideoToolbox provide readback arms today with Tier-0 still stub or gated. Matrix: `docs/01-master-plan.md` §5. Row + fallback spec: `docs/14-tier1-fallback-design.md`.

## Commands (from repo root)

```sh
cargo check -p engine-interop --features linux-vaapi-vulkan
cargo check -p engine-interop   # stub build, must be clean
```

Other rows (`linux-nvdec-vulkan`, `windows-d3d11va-*`, `macos-videotoolbox-metal`) are OS/Phase-gated — their feature builds run on target CI, not this VM.

## Boundaries

- Ideal parallel split: one row per agent (`docs/13-parallel-agents.md`): `src/linux_vaapi_vulkan.rs`, `src/linux_nvdec_vulkan.rs`, `src/windows_d3d11va_d3d.rs`, `src/windows_d3d11va_vulkan.rs`, `src/macos_videotoolbox_metal.rs`.
- The D3D11 branch owns the Windows rows: read `docs/20-d3d11-windows-traps.md` before touching them (measured API facts, mandatory).
- Tier-1 arms live next to their Tier-0 import (`readback_*` beside `import_*`, `docs/14` §3). Tier selection stays in `ffi/src/lib.rs` — no per-row prober here.
- `build.rs` emits libva search paths via pkg-config — never hardcode `/nix/store` hashes.

## Do NOT do here

- Derive row layout/sync from headers alone — diff `../mpv` usage first (`video/out/hwdec/`, `vo_gpu_next.c`). Headers say what is *legal*. mpv usage says what is *correct* (root rule). Fabricated mpv paths have shipped in stub headers before — verify every cited path exists.
- Accept formats outside the row gate (VAAPI: NV12/P010 only) — reject as `InteropError::UnsupportedFormat` so the prober falls through (`docs/14` §4a).
