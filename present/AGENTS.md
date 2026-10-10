# `present/` — engine-present (swapchain / surface)

Native swapchain + `raw-window-handle` surface per OS. C-ABI `VkImage` handoff done + headless-verified; on-screen present is hardware-gated (`docs/05-next-steps.md` Step 4).

## Commands (from repo root)

```sh
cargo check -p engine-present
cargo check -p engine-present --features vulkan
```

`d3d11` / `d3d12` / `metal` features build on their target-OS CI only.

## Boundaries

- One crate per agent with `render/` (`docs/13-parallel-agents.md`).
- Surfaces come from `raw-window-handle` (`src/surface.rs`) — no hand-written window-system bindings (bind-don't-roll, `docs/04-decisions.md`).
- Real compositor wiring is Phase 2 completion on hardware (`docs/09-master-plan-status.md` §7).

## Do NOT do here

- Attempt on-screen presentation in this VM (`docs/05-next-steps.md` Step 4 runs it on hardware).
- Claim the vertical slice proven without validation layers on + profiler zero-copy evidence (`docs/04-decisions.md` test-against policy).
