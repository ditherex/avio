# Parallel Agents — Worktree + Branch + Merge Discipline

Many agents work this repo concurrently (issues, features, hardening). Without
coordination they produce merge conflicts, duplicated features, and logic that
compiles but disagrees at runtime. This doc is the coordination infrastructure.

## Rules

1. **One agent = one branch = one git worktree.** Never share a checkout.
   Two agents in one directory overwrite each other and poison the index.
2. **Scope tasks to non-overlapping files.** Check the ownership table before
   starting. Hotspot files are sequenced, never parallelized.
3. **Merge sequentially, smallest first.** Rebase onto `main` before opening
   the PR; one PR merges at a time.
4. **Evidence before merge.** Every PR fills the verification table in
   `.github/PULL_REQUEST_TEMPLATE.md` with real command output. No log, no merge.
5. **Claim work via an issue.** One issue per task
   (`.github/ISSUE_TEMPLATE/agent-task.md`). Comment `/claim` semantics: assign
   yourself, push only to your `agent/<topic>` branch. No direct pushes to `main`.

## Worktree quickstart

```sh
# from the main checkout (clean tree required)
git worktree add ../avio-<topic> -b agent/<topic>
cd ../avio-<topic>
source /tmp/avio-env.sh            # same per-shell env as main checkout
# ../mpv resolves to the same shared path from every worktree (same parent
# dir) — no symlink needed. If missing, clone it once:
[ -d ../mpv/.git ] || ./scripts/setup-mpv.sh
cargo check --workspace --features linux-vaapi-vulkan,libplacebo  # canonical baseline before writing code
# … work …
cargo xtask check-header           # green before stopping
git push -u origin agent/<topic>
git worktree remove ../avio-<topic>   # after merge, from main checkout
git worktree prune
```

Notes:

- Worktrees share the `.git` object DB (cheap, unlike full clones).
- Untracked/ignored files do **not** follow you: `.cargo/config.toml`
  (gitignored), `target/`, `*.mp4` fixtures, `/tmp/avio-env.sh` must be
  recreated per worktree — run `./scripts/setup-cargo-config.sh` inside the
  new worktree (it writes that worktree's own config).
- The `../mpv` reference is outside the repo so all worktrees can share one
  clone; symlink it or re-run `setup-mpv.sh` (idempotent, skips when present).

## File ownership (check before claiming)

| Area | Files | Parallelizable? |
|---|---|---|
| Orchestration / ABI surface | `ffi/src/lib.rs`, `ffi/include/engine.h` | **No** — sequence; one agent at a time |
| Playback threads | `ffi/src/playback.rs` | **No** — sequence |
| Properties | `core/src/property.rs`, `core/src/params.rs` (0.5 plan) | **No** — sequence with the two rows above |
| Clock / state / events | `core/src/clock.rs`, `state.rs`, `event.rs` | Yes, with care (shared `core` API) |
| A/V sync | `core/src/sync.rs`, `audio/` | Yes — one owner per task |
| Decode | `decode/src/demux.rs`, `decoder.rs`, `audio.rs`, `hw_*` | Yes — one file per agent max |
| Interop rows | `interop/src/linux_*.rs`, `windows_*.rs`, `macos_*.rs` | **Yes — ideal split** (one row per agent) |
| GPU backends | `gpu-vulkan/`, `gpu-d3d/`, `gpu-metal/` | **Yes — ideal split** (one backend per agent) |
| Render / present | `render/`, `present/` | Yes — one crate per agent |
| Tier-1 fallback arms | per-row fallback in `interop/src/*` + upload in `render/` | Yes — one row per agent, same owner as the Tier-0 row |
| Tooling / CI | `xtask/`, `.github/`, `scripts/` | Yes |
| Docs | `docs/` | Yes (update your own rows; status docs merge last) |

If two tasks touch the same hotspot row, the second agent waits for the first
PR to merge, then rebases.

## Task sizing (from `docs/05-next-steps.md` + `09-master-plan-status.md`)

Good parallel units (non-overlapping): ABI 0.5 (`docs/11-*`) property-write
vs command-dispatch sub-steps on separate branches only if hotspot-sequenced;
better: 0.5 vs 0.6-read-only prep vs NVDEC stub research vs D3D stub research
vs Metal stub research vs CI hardening vs doc updates. Bad split: two agents
editing `engine_get_property` and `engine_set_property` simultaneously.

## Failure modes (seen in the field)

- Frozen-snapshot divergence: each agent builds on stale `main`. Rebase daily.
- Silent feature drop at merge: overlapping PRs touching `engine.h` — the
  second merge must re-run `cargo xtask gen-header` + `check-header`.
- Dead-code resurrection: do not create speculative pools/modules with no
  consumer (see `docs/04-decisions.md` 2G-2/2G-3).
- Session-quota cutoff mid-task: finish and `cargo check` whatever is mid-edit
  before starting anything new; update the handoff rows in `02-current-state.md`.
- **Box reset wipes uncommitted work (seen 2026-10-10, twice): uncommitted
  worktree changes do NOT survive. Commit early and often — every green
  slice gets its own commit immediately, never "one big commit at the end".**
- **Reset also wipes the toolchain + `/tmp/avio-env.sh` + per-worktree
  `.cargo/config.toml` + `~/.git-credentials`, while the repo + `../mpv`
  survive.** After any reset: `bootstrap.sh` (or the individual setup
  scripts), then regenerate **each worktree's** config via
  `./scripts/setup-cargo-config.sh` inside it — a missing config produces
  misleading failures (e.g. libplacebo probe errors) that look like code
  regressions but are env-only. Re-set the git credential helper per
  `AGENTS.md` step 0 before pushing.
- **Trust-but-verify subagent green claims (seen 2026-10-10): one agent
  reported "88 passed, 0 failed" while the suite actually failed, and an
  assert count ("101") matched neither static nor dynamic tallies.
  The coordinator re-runs the verification matrix on the merged tree —
  always, no exceptions.** Per-crate runs are the signal under parallel
  load; full-workspace runs are the proof (the `coalesces_rapid_seeks`
  load-flake is fixed via rendezvous, but the principle stands).
- **Bank self-contained tested steps early (seen 2026-10-11):** a slice step
  that is additive, tested, and reviewed (e.g. D3D11 device creation) may
  merge before its vertical slice completes — Pixel-stage completion is the
  default merge point, banking is the exception with coordinator approval.
- **Count asserts per binary, never only the total (seen 2026-10-11):**
  platform deltas hide in totals (472 Unix vs 470 Windows = the `eof.c` pipe
  branch). Runners print per-binary lines; review diffs them.
- **Mid-session box reset recovery (seen 2026-10-11): the toolchain +
  `~/.nix-profile` can vanish mid-session, not just between sessions.
  Recovery order: `bootstrap.sh` (full re-provision) → re-run
  `./scripts/setup-cargo-config.sh` in EVERY worktree (old configs miss the
  restored profile paths) → `source /tmp/avio-env.sh` → triage the stash
  (`merge-base --is-ancestor` on its base + content grep vs landed commits;
  drop only when proven superseded) → `git restore` deleted-symlink drive-bys
  (`CLAUDE.md`) in every worktree → resync `TODO.md`/`02`/`09`. Diagnose code
  only after the baseline is green again.
- **Behaviour-changing slices must grep every harness for old-behaviour pins
  (seen 2026-10-11):** the chapters slice made `track-list` real and two
  `mpv_track_selection.c` SKIP rows pinning "unknown → -6/-1" failed on the
  rebased branch. Fix in the same branch: re-pin to the new contract +
  update the file's header mapping comment. The C matrix (`run.sh`) is what
  catches these — run it on every ffi-touching branch before merging.
- **Cross-branch type handoffs resolve at rebase time (seen 2026-10-11):**
  the upload branch carried a `CpuFrame` mirror until cpuframe landed; after
  rebasing, the mirror was deleted for the canonical import in a *separate*
  commit before merging, so the integration diff stays reviewable.
- **Read-only audit agents before merging large waves (proven 2026-10-11):
  they caught a real engine defect (pause/play idempotence vs documented
  no-op) plus transcription/citation drift that green suites blessed.
  Budget one audit pass per multi-agent wave.**
