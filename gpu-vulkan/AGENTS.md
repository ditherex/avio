# `gpu-vulkan/` — engine-gpu-vulkan (ash backend)

Vulkan device/queues/swapchain + `gpu-allocator` façade; exports `VkImage` handles to the C ABI. Slice: `docs/01-master-plan.md` Phase 1; validation: `docs/05-next-steps.md` Steps 3–4.

## Commands (from repo root)

```sh
cargo check -p engine-gpu-vulkan
cargo check -p engine-gpu-vulkan --features vulkan
```

Without the feature every call returns `GpuError::NotBuilt` — stub builds stay green anywhere.

## Boundaries

- Ideal parallel split: one backend crate per agent (`docs/13-parallel-agents.md`) — this crate vs `gpu-d3d/` vs `gpu-metal/`.
- `ash` + `gpu-allocator` are wired (`VulkanDevice` owns the `Allocator`) — yet frame-pool reuse (Step 2C) is still NOT STARTED; crates don't do the work (`docs/04-decisions.md`).
- `VkImage` release contract: `UNDEFINED` layout + no semaphore (`render/src/pipeline.rs`:~348 doc, ~413–419 code; `docs/14` §6).

## Do NOT do here

- Hand-write memory allocators — `gpu-allocator` owns that.
- Expect runtime validation here — the Phase-1 hardware gate (`docs/05-next-steps.md` Steps 3–4) hasn't run; validation layers get wired then.
