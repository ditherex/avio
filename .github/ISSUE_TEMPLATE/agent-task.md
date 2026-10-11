---
name: Agent task
description: Scoped work unit for one parallel agent (one issue = one branch = one worktree)
labels: [agent-task]
---

## Goal (one sentence)

## Scope (non-overlapping files)

<!-- List exact files/dirs. Check docs/13-parallel-agents.md ownership table.
Hotspots (ffi/src/lib.rs, ffi/src/playback.rs, engine.h, core/src/property.rs, core/src/params.rs) must be sequenced. -->

## Plan reference

<!-- e.g. docs/11-next-feature-plan.md Step 7, or docs/09-master-plan-status.md row -->

## Verification (commands that must go green)

- [ ] `cargo check --workspace --features linux-vaapi-vulkan,libplacebo` zero errors
- [ ] `cargo test --workspace --no-default-features` all pass
- [ ] `cargo xtask check-header` green
- [ ] docs/02-current-state.md + docs/09-master-plan-status.md updated

## Branch

`agent/<topic>` via `git worktree add ../avio-<topic> -b agent/<topic>`
