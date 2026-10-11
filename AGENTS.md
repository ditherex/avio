# AGENTS.md — Avio media engine

Canonical agent instructions. Tool-agnostic (OpenCode, Claude Code, Codex,
Cursor, Copilot, Jules, Gemini CLI). Keep this file short; details live in
`docs/` and `scripts/` via progressive disclosure.

## What this repo is

From-scratch media engine in Rust, **stable C ABI (`ffi/include/engine.h`) is
the product** (see the Philosophy section of `README.md`, `docs/01-master-plan.md`). Rust is an
implementation detail. Product shape = libmpv-only library; player frontends
are out of scope (the "Product shape = libmpv-style library" entry in `docs/04-decisions.md`).

## First thing on a fresh box / after env reset

0. Clone (private repo — token first; skip if already checked out):

```sh
git config --global credential.https://git.bangersys.xyz.helper store
printf 'protocol=https\nhost=git.bangersys.xyz\nusername=bangersys\npassword=%s\n\n' \
  "$GITEA_TOKEN" | git credential approve   # token from your forge account; never commit/print it
git clone https://git.bangersys.xyz/bangersys/avio.git && cd avio
```

1. Provision:

```sh
./scripts/bootstrap.sh
```

This installs the Rust toolchain (rustup stable), native libs (nix),
writes the machine-specific `.cargo/config.toml` (gitignored), clones the
mpv reference to `../mpv`, and runs the baseline check. ~5–15 min first run
(longer with cold compile cache), idempotent — safe to re-run.
Details: `scripts/README.md`.

Every new shell needs the env: `source /tmp/avio-env.sh`
(regenerate with `./scripts/setup-cargo-config.sh` if it is missing).

Supported environment: Replit/NixOS Linux x86_64 with nix + network.
Elsewhere (macOS/Windows/local Linux) `bootstrap.sh` fails at `nix-env` —
install the native libs by hand (`docs/03-environment.md` versions; Windows
plan: `docs/archive/11-windows-workstation.md`), then run
`setup-cargo-config.sh`, `setup-mpv.sh`, `verify.sh` individually.

If `bootstrap.sh` just ran green, **do not reinstall anything**
(see "Current status" in `docs/03-environment.md`).

## Environment facts (do not re-derive)

- Replit/NixOS container. The Rust `pkg-config` crate forwards only plain
  `PKG_CONFIG_PATH` (not `PKG_CONFIG_PATH_FOR_TARGET`, which is display-only);
  the fix lives in generated `.cargo/config.toml` `[env]` with `force = true`
  (both vars). `~/.bashrc` is read-only.
- `rustc` fails with `cannot allocate memory in static TLS block` when
  `LD_AUDIT`/`REPLIT_LD_AUDIT` is set — scripts unset both; every new shell
  must too.
- Headless VM: no GPU, no display, no lavapipe ICD. Validate at
  **compile/link + headless-test level only**. Never attempt on-screen
  presentation or VAAPI decode here (the "Hardware reality" section of `docs/03-environment.md`).
- mpv reference source is at `../mpv/` (sibling of this repo, cloned by
  `scripts/setup-mpv.sh`). Headers say what is *legal*; mpv usage says what
  is *correct*. Never re-derive color/interop logic from headers alone.
- `xtask` expects CWD = workspace root.

## Canonical commands (run from repo root)

```sh
cargo check --workspace --features linux-vaapi-vulkan,libplacebo  # baseline: zero errors, warnings only
cargo check --workspace                             # stub build, must be clean
cargo check --workspace --all-targets --features linux-vaapi-vulkan,libplacebo
cargo test --workspace --no-default-features        # pure-Rust headless tests
cargo test -p engine-decode --features ffmpeg --test format_coverage   # needs FFmpeg
cargo xtask gen-header    # regenerate engine.h after FFI changes
cargo xtask check-header  # must be green before stopping
```

`engine.h` is cbindgen-**generated** from `ffi/`; never hand-edit
(`docs/archive/06-cbindgen-reconciliation.md`).

## Reading order (before writing code)

0. `docs/00-context.md` — one-page project brief (start here)
1. `docs/01-master-plan.md` — product + roadmap
2. `docs/02-current-state.md` — what is real vs not real right now
3. `docs/09-master-plan-status.md` — authoritative gap list
4. `docs/04-decisions.md` — why (newest first)
5. `docs/05-next-steps.md` — ordered work plan. `docs/11-next-feature-plan.md`
   (0.5), `docs/12-master-plan-0-6.md` (0.6) and `docs/15-playlist-0-7.md`
   (0.7) are DONE — read as history; next is Tier-1 fallback per
   `docs/14-tier1-fallback-design.md` (steps 1–2 merged, steps 3–4 next).
6. `docs/03-environment.md` + `docs/08-audio-design.md` +
   `docs/10-subtitle-design.md` as needed
7. **`docs/20-d3d11-windows-traps.md` — mandatory before writing any
   Windows/D3D11/DXGI code.** Measured API facts that contradict the obvious
   reading of the headers, plus the PowerShell and testing traps on this box.
   Five D3D assumptions in this repo were wrong until measured on real
   hardware. If a fact you need is not in that doc, measure it with a
   throwaway probe rather than inferring it. First-pixels plan:
   `docs/19-d3d11-first-pixels.md`; parallel execution plan (tracks A–D):
   `docs/21-d3d11-parallel-plan.md`; mpv-oracle full-path plan (decode →
   present, API surface, build order): `docs/22-d3d11-full-path-plan.md`.

## Session discipline (every session, no exceptions)

1. Start: run the baseline `cargo check` above. If not zero-errors, diagnose
   env drift before writing code.
2. End: same `cargo check` zero errors **and** update `docs/02-current-state.md`
   + `docs/09-master-plan-status.md`. Half-written uncompiled files with no
   note are the most expensive thing to inherit.
3. Keep changes focused; one threading model (`ffi/src/playback.rs`); error
   convention = return codes + `engine_last_error` (the "§8 open decisions
   ratified" entry in `docs/04-decisions.md`).

## Parallel agents (many agents, one repo)

- Each crate dir has its own `AGENTS.md` delta — read the nearest one before editing anything inside it.
- **One agent = one branch = one git worktree.** Never share a checkout:
  `git worktree add ../avio-<topic> -b agent/<topic>`. Merge sequentially,
  smallest first. See `docs/13-parallel-agents.md`.
- Scope tasks to non-overlapping files (see ownership table there). Hotspots
  requiring sequencing: `ffi/src/lib.rs`, `ffi/include/engine.h`,
  `ffi/src/playback.rs`, `core/src/property.rs`, `core/src/params.rs`.
- Claim work via a GitHub issue (`.github/ISSUE_TEMPLATE/agent-task.md`);
  open a PR with the verification table filled
  (`.github/PULL_REQUEST_TEMPLATE.md`).
  No direct pushes to `main`.
- Never commit secrets, `*.mp4/*.mkv/*.webm` fixtures, `target/`, or the
  machine-specific `.cargo/config.toml` (all gitignored).
- Precedence when files disagree: your task prompt > the nearest crate
  `AGENTS.md` on conventions > this root file — except safety/secrets, where
  this root always wins and no lower file may loosen it.

## Do NOT do in this VM

- On-screen presentation / VAAPI hardware decode (impossible here).
- Re-install or re-verify native libs after a green baseline.
- Re-derive color struct logic from libplacebo headers alone — diff `../mpv/` first.
- Hand-write GPU algorithms (tone mapping, allocators, bindings, codecs) —
  bind the existing crates (see reuse table in `01-master-plan.md` §9); hand
  work is sequences/orchestration/ABI only (`04-decisions.md` bind-don't-roll entry).
- Claim GPU paths proven without validation layers on + profiler evidence
  (test-against policy, same entry).
- Commit `.cargo/config.toml`, test media, or `/tmp/` harnesses.
- Adopt wgpu / GStreamer / libmpv-wrappers / direct codec crates as engine deps,
  or relitigate settled ecosystem calls — binding verdicts live in
  `docs/04-decisions.md` (2026-10 entry); reopen there with new evidence.
