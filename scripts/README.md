# Scripts

Idempotent, re-runnable setup for this repo on Replit/NixOS boxes (and any
fresh container). Run from the **repo root**. No root/sudo required.

| Script | What it does |
|---|---|
| `bootstrap.sh` | Full provision: Rust → native libs → cargo config → mpv clone → verify |
| `setup-rust.sh` | rustup stable toolchain only (§2.1 of the workspace handoff) |
| `setup-native.sh` | `nix-env` native libs: FFmpeg, libclang, libva, Vulkan, libplacebo, pkg-config, xcb, wayland |
| `setup-cargo-config.sh` | Writes gitignored `.cargo/config.toml` with `[env] force=true` pins discovered from the installed profile (never hardcodes `/nix/store` hashes) |
| `setup-mpv.sh` | Clones `https://github.com/mpv-player/mpv.git` to `../mpv` (sibling, `--depth 1`); pulls if present |
| `setup-skills.sh` | Provisions opencode skills from git (no npm): project `.opencode/skills/` (rust packs) + global `~/.config/opencode/skills` (7 packs + STE100 + pstack/poteto + agents); writes default `opencode.json` if absent |
| `verify.sh` | Toolchain + pkg-config + baseline `cargo check` + `xtask check-header` |

```sh
./scripts/bootstrap.sh        # fresh box / after env reset: the only command you need
./scripts/verify.sh           # every session start: must be green before writing code
./scripts/setup-mpv.sh        # re-clone / update the mpv reference only
```

## Environment model

Wiped on reset: `$HOME/.cargo`, `$HOME/.rustup`, `/tmp/*`, `~/.nix-profile`.
Survives: the workspace tree (this repo, `../mpv`, `target/`).

So after a reset: Rust + nix profile + `/tmp` helpers are gone, but repos and
build caches remain. `bootstrap.sh` recreates exactly the wiped parts.

Per-shell requirements (scripts export these; every new shell needs them):

```sh
unset LD_AUDIT REPLIT_LD_AUDIT          # else rustc dies in static TLS
export PATH="$HOME/.cargo/bin:$PATH"
```

`~/.bashrc` is read-only on this box — do not try to persist env there.
Use `/tmp/avio-env.sh` (written by `setup-cargo-config.sh`) and source it:

```sh
source /tmp/avio-env.sh
```

## Why `.cargo/config.toml` is generated, not committed

The Rust `pkg-config` crate honors `PKG_CONFIG_PATH_FOR_TARGET` over
`PKG_CONFIG_PATH`, and this container sets the former. The generated config
overrides it with `force = true` (see `docs/03-environment.md`). Store paths
move every reset, so the script discovers them from `~/.nix-profile` instead
of pinning `/nix/store/<hash>` strings. The file is gitignored (see
`.gitignore`) and CI deletes it (see `.github/workflows/ci.yml`).
