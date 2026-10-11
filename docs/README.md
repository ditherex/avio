# Docs

Organized documentation for the media engine project — a from-scratch media
engine in Rust with a stable C ABI (`engine.h`, libmpv-style). The authoritative
reference implementation is the full mpv tree at `../mpv/` (sibling clone via
`./scripts/setup-mpv.sh`, not checked in).

## Doc map

| Doc | Role | Freshness |
|---|---|---|
| [00-context.md](00-context.md) | One-page agentic project brief (by reference) — start here | authoritative |
| [01-master-plan.md](01-master-plan.md) | Vision, non-negotiable principles, architecture, C ABI shape, interop matrix, phased roadmap | authoritative |
| [02-current-state.md](02-current-state.md) | What is real vs. not real today, verified baseline, known debt | authoritative (rewritten 2026-08) |
| [03-environment.md](03-environment.md) | Build env, pkg-config fix, VM hardware reality | authoritative |
| [04-decisions.md](04-decisions.md) | Decision log with rationale (newest first) | authoritative |
| [05-next-steps.md](05-next-steps.md) | Remaining work in order (headless ABI 0.5/0.6 → hardware) | authoritative (trimmed 2026-08) |
| [08-audio-design.md](08-audio-design.md) | Audio backend architecture (WASAPI/CoreAudio/PipeWire) | design, Phase 5 |
| [09-master-plan-status.md](09-master-plan-status.md) | Traceability matrix: every master-plan deliverable + status + gap list | authoritative, live |
| [10-subtitle-design.md](10-subtitle-design.md) | Subtitle architecture (libass via FFI) | design, Phase 5 |
| [11-next-feature-plan.md](11-next-feature-plan.md) | Executable blueprint: ABI 0.5 (write properties + commands) | next code work |
| [12-master-plan-0-6.md](12-master-plan-0-6.md) | Roadmap 0.5→1.0 + executable blueprint: ABI 0.6 (formats, strings, metadata; playlist is 0.7) | next code work |
| [13-parallel-agents.md](13-parallel-agents.md) | Worktree + branch + merge discipline for parallel agents | standing rules |
| [19-d3d11-first-pixels.md](19-d3d11-first-pixels.md) | Blueprint for first-ever pixels via a D3D11 backend (steps 1a-1f) | active, Windows |
| [21-d3d11-parallel-plan.md](21-d3d11-parallel-plan.md) | Parallel completion plan: tracks A–D for full video+audio end to end | active, Windows |
| [20-d3d11-windows-traps.md](20-d3d11-windows-traps.md) | **Read before writing any D3D11/DXGI code.** Measured API facts, PowerShell traps, testing traps | standing rules, Windows |
| [archive/](archive/) | Superseded snapshots + session history, kept for provenance | historical |

## Agent bootstrap

New agent or fresh box? Start at the repo root: [`AGENTS.md`](../AGENTS.md)
(canonical instructions) → [`TODO.md`](../TODO.md) (work index; `09-master-plan-status.md`
wins on conflict) → `./scripts/bootstrap.sh` (provisions Rust, native
libs, `.cargo/config.toml`, `../mpv` reference, baseline check). Script docs:
[`scripts/README.md`](../scripts/README.md).

## Reading order

1. `01-master-plan.md` — understand the product and the roadmap.
2. `02-current-state.md` — where the code actually is right now.
3. `03-environment.md` — how to build, and what this VM can/cannot validate.
4. `04-decisions.md` — why things were done the way they were.
5. `09-master-plan-status.md` — the authoritative what-is-left list.
6. Then the executable plans: `11-next-feature-plan.md` (0.5), `12-master-plan-0-6.md` (0.6).

## Conventions

- **Paths:** the workspace is flat — crates live at the repo root (`core/`,
  `ffi/`, `decode/`, …), not under `engine/`. mpv is at `../mpv/`.
- **Session discipline:** every session ends with `cargo check --workspace
  --features linux-vaapi-vulkan,libplacebo` zero errors and an update to
  `02-current-state.md` / `09-master-plan-status.md` (see `04-decisions.md`).
