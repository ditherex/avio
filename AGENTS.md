# AGENTS.md — Avio media engine

Shared instructions for every coding agent. `CLAUDE.md` imports this file.
Details live in `docs/` and `scripts/`. This file stays short. It changes
only after an agent makes a real mistake. Delete a line when it stops
earning its place.

## What this repo is

This repo holds a from-scratch media engine in Rust. The product is the
stable C ABI (`ffi/include/engine.h`). Rust is an implementation detail.
The product shape is a libmpv-style library. Player frontends are out of
scope. Rationale: `README.md` (Philosophy), `docs/01-master-plan.md`,
`docs/04-decisions.md` (product-shape entry).

## First run on a fresh box

1. Clone the repo. Skip this step when a checkout exists.
2. Authenticate with a token before cloning. Never commit the token. Never
   print the token.
3. Run `./scripts/bootstrap.sh`.

```sh
git config --global credential.https://git.bangersys.xyz.helper store
printf 'protocol=https\nhost=git.bangersys.xyz\nusername=bangersys\npassword=%s\n\n' \
  "$GITEA_TOKEN" | git credential approve
git clone https://git.bangersys.xyz/bangersys/avio.git && cd avio
./scripts/bootstrap.sh
```

`bootstrap.sh` installs the Rust toolchain, the native libs, and the mpv
reference. It writes the machine-specific `.cargo/config.toml`. It runs the
baseline check. The first run takes 5–15 minutes. Re-running is safe.
Details: `scripts/README.md`. It also provisions opencode skills
(`scripts/setup-skills.sh` installs project `.opencode/skills/`, global packs,
and a default `opencode.json`). Invoke skills with `@<skill-id>`.
4. Source the env file in every new shell. Regenerate the file when it is
   missing.

```sh
source /tmp/avio-env.sh
./scripts/setup-cargo-config.sh  # regenerates the env file
```

5. Use the supported environment: Replit/NixOS Linux x86_64 with nix and
   network. On other systems `bootstrap.sh` fails at `nix-env`. Install the
   native libs by hand there (`docs/03-environment.md` lists versions).
   The Windows plan lives in `docs/archive/11-windows-workstation.md`. Then run
   `setup-cargo-config.sh`, `setup-mpv.sh`, and `verify.sh` one by one.
6. Stop after a green `bootstrap.sh`. Do not reinstall anything. See
   "Current status" in `docs/03-environment.md`.

## Environment facts

Do not re-derive these facts. They cost past sessions real debugging time.

- The Rust `pkg-config` crate forwards only plain `PKG_CONFIG_PATH`. It
  ignores `PKG_CONFIG_PATH_FOR_TARGET`. The generated `.cargo/config.toml`
  sets both vars with `force = true`. `~/.bashrc` accepts no writes.
- `rustc` fails with `cannot allocate memory in static TLS block` when the
  box exports `LD_AUDIT` or `REPLIT_LD_AUDIT`. Scripts unset both vars. Every
  new shell must unset both vars too.
- This VM has no GPU, no display, and no lavapipe ICD. Check at
  compile/link and headless-test level only. Never attempt on-screen
  presentation or VAAPI decode here. See "Hardware reality" in
  `docs/03-environment.md`.
- The mpv reference source lives at `../mpv/`. Headers state what is
  legal. mpv usage states what is correct. Never re-derive color or
  interop logic from headers alone.
- `xtask` expects the workspace root as the working directory.

## Commands

Run these commands from the repo root.

```sh
cargo check --workspace --features linux-vaapi-vulkan,libplacebo  # baseline: zero errors, warnings only
cargo check --workspace                             # stub build, must be clean
cargo check --workspace --all-targets --features linux-vaapi-vulkan,libplacebo
cargo test --workspace --no-default-features        # pure-Rust headless tests
cargo test -p engine-decode --features ffmpeg --test format_coverage   # needs FFmpeg
cargo xtask gen-header    # regenerate engine.h after FFI changes
cargo xtask check-header  # must be green before stopping
```

`engine.h` is cbindgen-generated from `ffi/`. Never hand-edit it. See
`docs/archive/06-cbindgen-reconciliation.md`.

## Reading order

Read these docs before writing code.

0. `docs/00-context.md` — one-page project brief. Start here.
1. `docs/01-master-plan.md` — product and roadmap.
2. `docs/02-current-state.md` — what is real and what is not real now.
3. `docs/09-master-plan-status.md` — authoritative gap list.
4. `docs/04-decisions.md` — reasons. Newest entries first.
5. `docs/05-next-steps.md` — ordered work plan. `docs/11-abi-blueprints.md`
   (0.5–0.7, all landed) reads as history. Next is Tier-1 fallback per
   `docs/14-tier1-fallback-design.md` (steps 1–2 merged, steps 3–4 next).
6. `docs/03-environment.md`, `docs/08-audio-design.md`, and
   `docs/10-subtitle-design.md` as needed.
7. `docs/20-d3d11-windows-traps.md` is mandatory before writing any
   Windows/D3D11/DXGI code. It holds measured API facts that contradict
   the obvious reading of the headers. It holds PowerShell and testing
   traps for this box. Five D3D assumptions in this repo were wrong until
   measured on real hardware. Measure a missing fact with a throwaway
   probe. Never infer it. The full-path plan (with the landed first-pixels
   and tracks history) is `docs/22-d3d11-full-path-plan.md`.

## Session discipline

Every session follows these rules. They have no exceptions.

1. Start with the baseline `cargo check` above. It must report zero
   errors. Diagnose env drift before writing code when it does not.
2. End with the same `cargo check` at zero errors. Update
   `docs/02-current-state.md` and `docs/09-master-plan-status.md`.
   Half-written uncompiled files with no note are the most expensive
   thing to inherit.
3. Keep changes focused. Use one threading model
   (`ffi/src/playback.rs`). Report errors with return codes plus
   `engine_last_error`. See the "§8 open decisions ratified" entry in
   `docs/04-decisions.md`.

## Parallel agents

One agent uses one branch and one git worktree. Never share a checkout.

1. Read the nearest crate `AGENTS.md` before editing inside that crate.
2. Create the worktree with `git worktree add ../avio-<topic> -b
   agent/<topic>`. Merge sequentially, smallest first. See
   `docs/13-parallel-agents.md`.
3. Scope tasks to non-overlapping files. See the ownership table there.
   Sequence these hotspots: `ffi/src/lib.rs`, `ffi/include/engine.h`,
   `ffi/src/playback.rs`, `core/src/property.rs`, `core/src/params.rs`.
4. Claim work with a GitHub issue
   (`.github/ISSUE_TEMPLATE/agent-task.md`). Open a PR and complete the
   table in `.github/PULL_REQUEST_TEMPLATE.md`. Never push directly
   to `main`.
5. Never commit secrets, `*.mp4/*.mkv/*.webm` fixtures, `target/`, or the
   machine-specific `.cargo/config.toml`. Git ignores all four.
6. Resolve conflicts between files with this precedence: the task prompt
   wins, then the nearest crate `AGENTS.md`, then this root file. Safety
   and secrets always win. No lower file may loosen them.

## Ask before acting

Ask the user before widening scope: new dependencies, new API surface,
new platforms, or changes to settled verdicts in `docs/04-decisions.md`.
Reopen a settled verdict there with new evidence. Never relitigate one in
code.

## Never do these things in this VM

- Attempt on-screen presentation or VAAPI hardware decode. Both are
  impossible here.
- Do not touch the native libs after a green baseline.
- Re-derive color struct logic from libplacebo headers alone. Diff
  `../mpv/` first.
- Hand-write GPU algorithms (tone mapping, allocators, bindings,
  codecs). Bind the existing crates (reuse table in `01-master-plan.md`
  §9). Hand work covers sequences, orchestration, and ABI only
  (`04-decisions.md` bind-don't-roll entry).
- Claim GPU paths proven without validation layers on and profiler
  evidence (test-against policy, same entry).
- Commit `.cargo/config.toml`, test media, or `/tmp/` harnesses.
- Adopt wgpu, GStreamer, libmpv-wrappers, or direct codec crates as
  engine deps. Relitigate settled ecosystem calls only in `docs/04-decisions.md`
  with new evidence.
