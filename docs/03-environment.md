# Environment

> Consolidated from the two `env-setup.sh` transcripts plus live checks of this VM. **This environment is fully set up — do not reinstall anything.** The script content below is retained as a reference for re-provisioning a genuinely fresh container.

## Current status (as of the latest session)

All native libraries are **confirmed installed and working**. Do not spend time re-checking or re-installing them. The pkg-config fix described below is already baked into `.cargo/config.toml` (workspace root — gitignored, machine-specific; it is not in the repo).

## The critical environment lesson (found the hard way, twice)

This is a Replit/NixOS container. It sets `PKG_CONFIG_PATH_FOR_TARGET`, and the Rust `pkg-config` crate checks **that** variable **in preference over plain `PKG_CONFIG_PATH`**. Exporting `PKG_CONFIG_PATH` in your shell is ignored by cargo builds here.

- **Fix:** put the path in `.cargo/config.toml` (workspace root) under `[env]` with `force = true`.
- `~/.bashrc` is **read-only** in this environment — do not try to persist env vars there.

Working block (already in the repo, do not edit unless the nix store path changes):

```toml
[env]
PKG_CONFIG_PATH_FOR_TARGET = { value = "/nix/store/ws3apqqlh9qnra3b1kzh56d7w6cbz7dm-libplacebo-3.120.3/lib/pkgconfig", force = true }
```

If another pkg-config-based dependency is ever added, use the same `[env]` pattern; do not append unrelated paths to this value.

## libplacebo version — v3, not v5+

Installed version: **3.120.3** at `/nix/store/ws3apqqlh9qnra3b1kzh56d7w6cbz7dm-libplacebo-3.120.3`.

This matters for the colour API: v3 `pl_color_space` uses flat `sig_peak`/`sig_avg` fields — there is **no `.hdr` struct and no `.min_luma`** (min-luma only exists in v5+). Always check the installed version before writing colour code. See `04-decisions.md` for the implications.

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
