# Docs

Organized documentation for the media engine project (from-scratch Rust media engine, libmpv-style stable C ABI). This directory is the canonical home for project docs. The raw uploaded source files they were consolidated from are preserved (unmodified) in `attached_assets/archive/`.

| Doc | Purpose | Consolidated from |
|---|---|---|
| [01-master-plan.md](01-master-plan.md) | The plan: vision, non-negotiable principles, architecture, C ABI shape, backend matrix, render strategy, phased roadmap | `attached_assets/archive/media-engine-master-plan_*.md` (canonical copy) |
| [02-current-state.md](02-current-state.md) | What is built vs. what is still a skeleton, verified build baseline, known debt | Three Handoff-Summary txts + colour-conversion handoff |
| [03-environment.md](03-environment.md) | Native libraries, the pkg-config fix, hardware reality (headless VM) | Two `env-setup.sh` txts + live environment checks |
| [04-decisions.md](04-decisions.md) | Decision log with rationale (HDR priority, ABI choices, ash/libplacebo gotchas) | Handoff docs + session records |
| [05-next-steps.md](05-next-steps.md) | Recommended next work in order, each step with mpv references + verification commands | Analysis against `attached_assets/mpv/` |

## Related files (not consolidated — already organized)

- `replit.md` — root-level run/operate quick-reference + brief handoff (auto-displayed by Replit).
- `.agents/memory/MEMORY.md` — lightweight cross-session gotcha notes, indexed.
- `attached_assets/mpv/` — full mpv source tree (~17 MB), the authoritative reference implementation for correctness-critical work. Do not re-fetch.
- `attached_assets/archive/` — the raw uploaded `.txt`/`.md` originals (including older/duplicate drafts), kept for provenance.

## Reading order

1. `01-master-plan.md` — understand the product and the roadmap.
2. `02-current-state.md` — where the code actually is right now.
3. `03-environment.md` — how to build, and what this VM can/cannot validate.
4. `04-decisions.md` — why things were done the way they were.
5. `05-next-steps.md` — what to do next, in order.
