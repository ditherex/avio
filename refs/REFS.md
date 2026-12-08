# Engineering references

These upstream trees are read-only local study material. Only this manifest belongs in Git. No upstream implementation was copied into the new core.

| Repository | Revision | Area inspected |
| --- | --- | --- |
| makepad/makepad | 15cf31c3a0f67f762acf7c382b8322554b6415d3 | platform/hal/src/backend/windows/d3d11/chain.rs, resize and back-buffer acquisition |
| gfx-rs/wgpu | daa1639d9241d37d13287cdb8f3e81104204e9d4 | wgpu-hal/src/auxil/dxgi/swapchain.rs, surface formats |
| google/dawn | 5f04ba4f3f67ec9c7966cec4f8e329d3bd2ccd02 | src/dawn/native/d3d/SwapChainD3D.cpp, buffer retirement before resize |
| anomalyco/rune | d0c63fe0c1cc113fa5f2d42e98ffd751a62c241b | crates/rune-headless/src/lib.rs, public headless entry points |

When refreshing, inspect the implementation and license at the new commit. Record any adapted source separately in THIRD_PARTY.md.

## Recreate an ignored reference checkout

Use the repository and revision from the table. For example, restore the pinned Makepad tree from the playback repository root.

```sh
git init refs/makepad
git -C refs/makepad remote add origin https://github.com/makepad/makepad.git
git -C refs/makepad fetch --depth 1 origin 15cf31c3a0f67f762acf7c382b8322554b6415d3
git -C refs/makepad switch --detach FETCH_HEAD
```

Check the package and file licenses at the pinned revision before adapting code. Record the upstream path, revision, copyright, and license in THIRD_PARTY.md and preserve any required notices. Use the existing playback registry and frame types when integrating a backend. Review the reference's assumptions about device ownership, swap-chain lifetime, synchronization, resize, and error handling before adapting it.
