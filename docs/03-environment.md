# Environment

> Consolidated from the two `env-setup.sh` transcripts plus live checks of this VM. **This environment is fully set up — do not reinstall anything.** The script content below is retained as a reference for re-provisioning a genuinely fresh container.

## Current status (as of the latest session)

All native libraries were confirmed installed and working as of the last green
session. If `./scripts/verify.sh` is green, do not spend time re-checking or
re-installing them. If it fails (missing `.cargo/config.toml`,
`/tmp/avio-env.sh`, or `../mpv`), re-provision via `./scripts/bootstrap.sh`.
The pkg-config fix described below is baked into the generated
`.cargo/config.toml` (workspace root — gitignored, machine-specific; it is not in the repo).

## The critical environment lesson (found the hard way, three times)

This is a Replit/NixOS container. The Rust `pkg-config` crate (0.3.x) forwards
only `PKG_CONFIG_PATH_<target>` / `TARGET_PKG_CONFIG_PATH` / plain
`PKG_CONFIG_PATH` to its child probe — `PKG_CONFIG_PATH_FOR_TARGET` is
display-only (it appears in the crate's error hint, which is what misled the
earlier session into thinking the crate "prefers" it; verified against the
vendored `pkg-config-0.3.33` source, `targeted_env_var`). Exporting
`PKG_CONFIG_PATH` in your shell is still ignored by cargo builds here.

- **Fix:** put **both** `PKG_CONFIG_PATH` and `PKG_CONFIG_PATH_FOR_TARGET`
  in `.cargo/config.toml` (workspace root) under `[env]` with `force = true`.
  `./scripts/setup-cargo-config.sh` does this (it re-queries the store
  out-paths every run — never hardcode `/nix/store/<hash>` strings).
- `~/.bashrc` is **read-only** in this environment — do not try to persist env vars there.

The fix pattern (reference only — do not hand-write this file). Run
`./scripts/setup-cargo-config.sh`, which discovers the current store paths
from the installed profile and writes gitignored `.cargo/config.toml`
(`[env]` with `force = true`). Never hardcode `/nix/store/<hash>` strings;
they move on every env reset. Pattern for one entry (example hash, will differ):

```toml
[env]
PKG_CONFIG_PATH_FOR_TARGET = { value = "/nix/store/ac6zzp8z7sj0zc2njwmpv4acps028sma-libplacebo-7.349.0/lib/pkgconfig", force = true }
```

If another pkg-config-based dependency is ever added, use the same `[env]` pattern; do not append unrelated paths to this value.

- **Post-reset trap:** if `setup-cargo-config.sh` runs while
  `~/.nix-profile/bin` is still empty (profile not yet rematerialized), it
  writes a degraded config with missing pc dirs. Re-run the script after
  the profile returns, then re-verify with `pkg-config --modversion`
  before trusting a green check. Single-output packages (`libplacebo`)
  and bare-default outputs (`libva`, `vulkan-loader`) need the `out`
  fallback query — there is no `dev`/`lib` output to find.

## Native dependency versions (bumped 2026-08)

Current pinned versions in the machine-bake (newest the `stable-25_05` channel ships):

- **libplacebo 7.349.0** at `/nix/store/ac6zzp8z7sj0zc2njwmpv4acps028sma-libplacebo-7.349.0` (upstream latest is 7.360.1, one release newer, not yet in the channel).
- **libva 2.22.0-dev** (was 1.7.3-dev).
- **vulkan-loader 1.4.313.0-dev** (was 1.3.296.0-dev).
- **ffmpeg-full 7.1.1-dev** (unchanged — the channel does not ship 8.x/9.x; `ffmpeg-sys-next` 8.1.0 already supports up to FFmpeg 8.1 the moment the store catches up).

> GPL-taint warning (2026-10-12): the `ffmpeg-full` dev build carries
> `--enable-gpl` plus `--enable-version3`. That pair makes the linked
> FFmpeg GPLv3-effective. Dev builds link it dynamically and stay local
> only. Never distribute a dev build. Distributed builds must use an
> LGPL-only FFmpeg and pass `scripts/check-ffmpeg-buildconf.sh`.
> See `docs/26-license-posture.md` and `docs/27-embedder-notice.md`.
>
> Pinned LGPL source (research only, not yet built): nixpkgs 25.05 at
> rev `650e572363c091045cdbc5b36b0f4c1f614d3058`,
> `ffmpeg_7.override { withGPL = false; withVersion3 = false; }`.
> That override keeps FFmpeg 7.1.1 and drops the GPL-gated codecs.

> Version-matrix note (2026-10-11): `ffmpeg-sys-next` 8.1.0 runs bindgen
> against the locally installed headers at build time, so each environment
> is self-consistent (this VM: 7.1.1 headers → v7 bindings; the Windows
> workstation: 8.1.2 headers → v8 bindings). There is no cross-version skew
> *within* a machine. The residual risk is Rust code calling APIs that
> differ between 7.x and 8.x (e.g. `postproc`, gone in 8) — that surfaces
> as a per-machine build break, never silent corruption. Keep both
> environments building; the CI matrix owns the proof.

### libplacebo v5+ colour API (migrated from v3)

`render/src/engine_placebo_shim.c` now targets the v5+ colour API. HDR brightness lives in `pl_color_space.hdr` (`struct pl_hdr_metadata`) as **absolute cd/m²** (`min_luma`/`max_luma`/`max_cll`/`max_fall`) — the v3 flat `sig_peak`/`sig_avg` fields (relative to `PL_COLOR_SDR_WHITE`) no longer exist, and the v6+ context is a `pl_log` (the old `pl_context_create(api_ver, &params)` is gone). Always check the installed version before writing colour code. See `04-decisions.md` for the implications.

## Other persisted bits

- `LIBCLANG_PATH` for bindgen (used by `ffmpeg-sys-next`) — persisted in `.cargo/config.toml`; verify it still resolves to a valid nix store path in a new environment.
- Rust toolchain is installed manually (not via nix-env).

## Hardware reality of this VM (verified live)

- **No VAAPI-capable GPU** and **no display server**. `$DISPLAY` is set to `:0` but no X server responds on it — treat it as dead. No `vulkaninfo`/`vainfo` binaries and no software-Vulkan (lavapipe) ICDs were found.
- Consequence: the Vulkan/render/present paths can be validated **at compile and link level only**. Do not attempt real on-screen presentation here; do not burn session budget chasing it. See the guidance in `05-next-steps.md` step 3 for the only runtime smoke-test that is ever feasible in this VM.

## Verify (fresh container only)

```sh
pkg-config --modversion libavcodec libva vulkan libplacebo
cargo check --workspace --features linux-vaapi-vulkan,libplacebo   # zero errors, warnings only
```

## Reference: full env-setup script (deduplicated from the two versions)

> Run only in a genuinely fresh container. In this container: **do not run any env-setup script.**

```bash
#!/usr/bin/env bash
set -e

# Rust toolchain (installed manually in this project, not via nix-env)
#   curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y --default-toolchain stable
#   source "$HOME/.cargo/env"

nix-env -iA nixpkgs.ffmpeg-full                    # libav* dev headers + libs (engine-decode / ffmpeg-sys-next)
nix-env -iA nixpkgs.llvmPackages.libclang           # bindgen (ffmpeg-sys-next) — then set LIBCLANG_PATH
nix-env -iA nixpkgs.libva                           # VAAPI hw decode
nix-env -iA nixpkgs.libva-utils                     # optional: vainfo
nix-env -iA nixpkgs.vulkan-loader                   # Vulkan runtime loader
nix-env -iA nixpkgs.vulkan-headers                  # Vulkan headers
nix-env -iA nixpkgs.vulkan-tools                    # optional: vulkaninfo
nix-env -iA nixpkgs.vulkan-validation-layers        # optional but recommended for dev
nix-env -iA nixpkgs.libplacebo                      # render/ colour/scale/HDR FFI
nix-env -iA nixpkgs.pkg-config                      # several build.rs scripts
nix-env -iA nixpkgs.xorg.libxcb                     # XCB surface support (swapchain.rs)
nix-env -iA nixpkgs.wayland                         # Wayland surface support (swapchain.rs)
```

If any `nix-env -iA` fails with "attribute not found", search with `nix-env -qaP '.*<keyword>.*'` and swap in the correct name. After installing libplacebo, capture its exact store path and bake it into `.cargo/config.toml` per the `[env]` pattern above.
