# Docs

Design docs, plans, and standing rules for the media engine. Start at the
repo root (`AGENTS.md`), then read the docs in the order that file gives.
`docs/09-master-plan-status.md` wins when two docs disagree.

## Doc map

| Doc | Role | State |
|---|---|---|
| [00-context.md](00-context.md) | One-page project brief | reference |
| [01-master-plan.md](01-master-plan.md) | Vision, principles, architecture, C ABI shape, interop matrix, roadmap | reference |
| [02-current-state.md](02-current-state.md) | What is real and what is not real now, baseline, known debt | live, update every session |
| [03-environment.md](03-environment.md) | Build env, pkg-config fix, VM hardware reality | reference |
| [04-decisions.md](04-decisions.md) | Decision log with reasons, newest first | live, append only |
| [05-next-steps.md](05-next-steps.md) | Remaining work in order | live |
| [08-audio-design.md](08-audio-design.md) | Audio backend architecture | design, Phase 5 |
| [09-master-plan-status.md](09-master-plan-status.md) | Traceability matrix: every deliverable plus status plus gap list | live, update every session |
| [10-subtitle-design.md](10-subtitle-design.md) | Subtitle architecture (libass through FFI) | design, Phase 5 |
| [11-next-feature-plan.md](11-next-feature-plan.md) | Blueprint: ABI 0.5 (landed) | history |
| [12-master-plan-0-6.md](12-master-plan-0-6.md) | Roadmap 0.5→1.0 plus blueprint: ABI 0.6 (landed) | history |
| [13-parallel-agents.md](13-parallel-agents.md) | Worktree, branch, and merge discipline | standing rules |
| [14-tier1-fallback-design.md](14-tier1-fallback-design.md) | Tier-1 fallback design (steps 1–2 landed) | active |
| [15-playlist-0-7.md](15-playlist-0-7.md) | Blueprint: ABI 0.7 playlist (landed) | history |
| [16-libmpv-parity.md](16-libmpv-parity.md) | libmpv parity slices S1–S12 (landed) | history |
| [17-mpv-test-ports.md](17-mpv-test-ports.md) | mpv test-port ledger (closed) | history |
| [18-live-environment-tests.md](18-live-environment-tests.md) | Run list for machines with real hardware | active |
| [19-d3d11-first-pixels.md](19-d3d11-first-pixels.md) | First-pixels plan, D3D11 backend (landed) | history |
| [20-d3d11-windows-traps.md](20-d3d11-windows-traps.md) | Measured D3D11/DXGI facts plus PS and testing traps | standing rules, Windows |
| [21-d3d11-parallel-plan.md](21-d3d11-parallel-plan.md) | Parallel completion plan, tracks A–D (landed) | history |
| [22-d3d11-full-path-plan.md](22-d3d11-full-path-plan.md) | mpv-oracle full-path plan plus API surface plus build order | reference, Windows |
| [23-agent-ready-system.md](23-agent-ready-system.md) | Agent-ready standard: file layout, writing rules, lint, CI | standing rules |
| [24-dual-mode-design.md](24-dual-mode-design.md) | Dual-mode design: Mode-A export audit plus Mode-B engine-owned window | active |
| [24-license-posture.md](24-license-posture.md) | License audit: per-dep table, linkage proof, embedder matrix | reference |
| [25-mpv-lib-vs-player-map.md](25-mpv-lib-vs-player-map.md) | mpv tree map: library vs player stances per folder | standing rules |
| [spec/](spec/) | Frozen review pack (control plane, data plane, testing, scope, Windows) | snapshot |
| [archive/](archive/) | Superseded snapshots plus session history | history |

## Agent bootstrap

New agent or fresh box? Start at the repo root: [`AGENTS.md`](../AGENTS.md)
(shared instructions) → [`TODO.md`](../TODO.md) (work index) →
`./scripts/bootstrap.sh` (provisions Rust, native libs, `.cargo/config.toml`,
`../mpv` reference, baseline check). Script docs:
[`scripts/README.md`](../scripts/README.md).

## Reading order

1. `01-master-plan.md` — product and roadmap.
2. `02-current-state.md` — where the code stands now.
3. `03-environment.md` — how to build, and what this VM checks.
4. `04-decisions.md` — why the code looks this way.
5. `09-master-plan-status.md` — what remains.
6. Executable plans and designs as the task needs them.

## Conventions

- **Paths:** crates live flat at the repo root (`core/`, `ffi/`,
  `decode/`). mpv lives at `../mpv/`.
- **Session discipline:** every session ends with a zero-error
  `cargo check --workspace --features linux-vaapi-vulkan,libplacebo` and
  an update to `02-current-state.md` and `09-master-plan-status.md`.
- **Decisions:** append new entries at the top of `04-decisions.md`.
  Never rewrite a settled entry. Reopen one with new evidence in a new
  entry.
- **History:** a landed plan becomes history. Mark its state in the map
  above. Never delete it.
- **Writing:** docs follow `23-agent-ready-system.md`. Instructions use
  Strict style. Prose uses STE-flavored style. Lint changed docs with
  `scripts/ste-lint.py` before committing.
