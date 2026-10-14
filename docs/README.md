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
| [05-next-steps.md](05-next-steps.md) | Work order pointer (gaps live in `09`, index in `TODO`) | live |
| [08-audio-design.md](08-audio-design.md) | Audio backend architecture | design, Phase 5 |
| [09-master-plan-status.md](09-master-plan-status.md) | Traceability matrix: every deliverable plus status plus gap list | live, update every session |
| [10-subtitle-design.md](10-subtitle-design.md) | Subtitle architecture (libass through FFI) | design, Phase 5 |
| [11-abi-blueprints.md](11-abi-blueprints.md) | ABI blueprints 0.5–0.7 (all landed) | history |
| [13-parallel-agents.md](13-parallel-agents.md) | Worktree, branch, and merge discipline | standing rules |
| [14-tier1-fallback-design.md](14-tier1-fallback-design.md) | Tier-1 fallback design (steps 1–2 landed) | active |
| [16-libmpv-parity.md](16-libmpv-parity.md) | libmpv parity slices plus test-port ledger (landed) | history |
| [18-live-environment-tests.md](18-live-environment-tests.md) | Run list for machines with real hardware | active |
| [20-d3d11-windows-traps.md](20-d3d11-windows-traps.md) | Measured D3D11/DXGI facts plus PS and testing traps | standing rules, Windows |
| [22-d3d11-full-path-plan.md](22-d3d11-full-path-plan.md) | Full-path plan plus API surface plus build order, with landed first-pixels and tracks history | reference, Windows |
| [23-agent-ready-system.md](23-agent-ready-system.md) | Agent-ready standard: file layout, writing rules, lint, CI | standing rules |
| [24-dual-mode-design.md](24-dual-mode-design.md) | Dual-mode design: Mode-A export audit plus Mode-B engine-owned window | active |
| [25-mpv-lib-vs-player-map.md](25-mpv-lib-vs-player-map.md) | mpv tree map: library vs player stances per folder | standing rules |
| [26-license-posture.md](26-license-posture.md) | License audit: per-dep table, linkage proof, embedder matrix | reference |
| [27-embedder-notice.md](27-embedder-notice.md) | Embedder notice: texts to ship plus source offer | guidance |
| [28-waves-next.md](28-waves-next.md) | Wave plan: three agents plus merge order | active |
| [29-tier3-softbuffer-spike.md](29-tier3-softbuffer-spike.md) | Tier-3 `softbuffer` spike: API survey plus approval request (proposal, docs-only) | proposal |
| [30-hw-decode-linux.md](30-hw-decode-linux.md) | Linux HW decode: FFmpeg framework core plus VAAPI/VDPAU/CUDA/PRIME/vk-video map | reference |
| [30-hw-decode-windows.md](30-hw-decode-windows.md) | Windows HW decode: D3D11VA/DXVA2/D3D12/CUDA map | reference |
| [30-hw-decode-apple.md](30-hw-decode-apple.md) | Apple HW decode: VideoToolbox/MediaCodec/MMAL plus IOSurface verdict | reference |
| [31-mobile-android.md](31-mobile-android.md) | Android mobile design: Phase 7 proposal plus decision requests (proposal, docs-only) | proposal |
| [32-audit-player-core.md](32-audit-player-core.md) | Player-core audit: mpv dirs vs Avio claims, cite check, stub inventory | reference |
| [33-audit-video.md](33-audit-video.md) | Video audit: mpv `video/` vs Avio video side, cite check, stub inventory | reference |
| [34-audit-audio-misc.md](34-audit-audio-misc.md) | Audio-misc audit: mpv `audio/`/`sub/`/`osdep/` vs Avio claims | reference |
| [35-windows-coverage.md](35-windows-coverage.md) | Why `main` went red on Windows with CI off, and the compile-coverage guard | standing rules, Windows |
| [36-mpv-retention-census.md](36-mpv-retention-census.md) | mpv surface-retention census: D3D11VA native path (pool-exhaustion diff baseline) | reference |
| [37-ours-retention-census.md](37-ours-retention-census.md) | Avio surface-retention census: Tier-0 live-surface holders | reference |
| [38-win-audio-gaps.md](38-win-audio-gaps.md) | Windows audio gaps: research survey (wiring, delay, AV-sync, hotplug) | proposal |
| [38-win-decode-present-gaps.md](38-win-decode-present-gaps.md) | Windows decode/present gaps: code status plus box proof per item | proposal |
| [38-win-system-gaps.md](38-win-system-gaps.md) | Windows system gaps: what `verify.ps1` green does NOT prove | proposal |
| [archive/](archive/) | Superseded snapshots plus session history, including the frozen `spec-2026-10-11` review pack | history |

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
