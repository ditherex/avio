# `interop/` — engine-interop (the core original work)

Per-(decode-surface × GPU-backend) zero-copy import shims. Only `linux_vaapi_vulkan` is real code; the rest are skeletons. Matrix: `docs/01-master-plan.md` §5; row + fallback spec: `docs/14-tier1-fallback-design.md`.

## Commands (from repo root)

```sh
cargo check -p engine-interop --features linux-vaapi-vulkan
cargo check -p engine-interop   # stub build, must be clean
```

Other rows (`linux-nvdec-vulkan`, `windows-d3d11va-*`, `macos-videotoolbox-metal`) are OS/Phase-gated — their feature builds run on target CI, not this VM.

## Boundaries

- Ideal parallel split: one row per agent (`docs/13-parallel-agents.md`): `src/linux_vaapi_vulkan.rs`, `src/linux_nvdec_vulkan.rs`, `src/windows_d3d11va_d3d.rs`, `src/windows_d3d11va_vulkan.rs`, `src/macos_videotoolbox_metal.rs`.
- Tier-1 arms live next to their Tier-0 import (`readback_*` beside `import_*`, `docs/14` §3); tier selection stays in `ffi/src/lib.rs` — no per-row prober here.
- `build.rs` emits libva search paths via pkg-config — never hardcode `/nix/store` hashes.

## Do NOT do here

- Derive row layout/sync from `../mpv` usage (`video/out/hwdec/`, `vo_gpu_next.c`), not from headers alone (root rule).
- Accept formats outside the row gate (VAAPI: NV12/P010 only) — reject as `InteropError::UnsupportedFormat` so the prober falls through (`docs/14` §4a).
