# Windows compile coverage — why `main` went red without anyone noticing

Status: **deferred**, pending a coordinator decision on CI.
Scope: build/test hygiene. Not a product feature.

## The incident this records

`scripts/windows/verify.ps1` was **RED on Windows — 3 of 6 checks** — and had
been for several waves. Nothing in the repo flagged it. When the Pixel-1/2
runbook (`docs/18` §4) tried to start, it stopped at the regression gate and
could not proceed.

Four independent causes, one shared bug class (details in commit `9726a15`):

1. Both D3D11 examples gated only on `#[cfg(windows)]` — a **platform** gate.
   `cargo test --workspace --no-default-features` runs on Windows, so the real
   body compiled and every `#[cfg(feature = "d3d11")]` method in `gpu-d3d` was
   absent.
2. `nvdec_layout`, `vdpau_readback`, `nvdec_handle_from_frame` gated only on
   `feature = "ffmpeg"`, while `HwSurfaceHandle::Nvdec` / `::Vdpau` are
   `#[cfg(target_os = "linux")]`.
3. Seven NVDEC/VDPAU tests had the same missing axis.
4. Two tests asserted Linux-shaped errors against platform-split production code.

**Platform and feature are two different `cfg` axes.** A gate on one does not
imply the other.

## Why nothing caught it

CI is disabled, and even when it ran it compiled **Linux only**. On Linux,
`#[cfg(feature = "ffmpeg")]` alone is sufficient — every gated item is
`target_os = "linux"`-gated and Linux satisfies both axes at once.

So the NVDEC/VDPAU work and the D3D11VA import arm both passed every Linux
check while being uncompilable on Windows. macOS had the identical break for
the same reason; the same commit fixed it there too.

There is a second-order lesson: **`cargo check` does not compile test `cfg`**.
Check 3 (`cargo check -p engine-decode --features ffmpeg`) was green while
check 4 (`cargo test`) could not build at all. A green `check` is not evidence
about your tests on a platform you have never compiled for.

## What "add a Windows CI job" means

One more entry in `.github/workflows/ci.yml` that runs `cargo check` /
`cargo test` with `--target x86_64-pc-windows-msvc`. It does **not** need a
Windows machine — the runner cross-compiles. Precedent already in the tree:
`7dfef03 docs(gpu-d3d): record Windows cross-check from Linux
(x86_64-pc-windows-msvc target)`.

That job would have failed on the exact commits that broke `main`.

## What it would NOT buy

Honest limits, so this is not oversold:

- Cross-compiling catches **compile** errors only. It cannot run tests, open a
  window, or touch a driver.
- It proves nothing about pixels. `docs/18` §9 stands: visual proof is a PNG
  artifact plus a transcript, never a sighting. A WARP pass is never pixel
  evidence, and a compile pass is weaker still.
- It costs CI minutes on every push, and CI is currently disabled — so this
  also means re-enabling CI, which is a bigger decision than the matrix entry.

## Recommended order

1. **Cheapest, do now:** run `scripts/windows/verify.ps1` before pushing any
   change that touches `#[cfg]`-gated code, a new example, a new feature, or
   anything in `decode/`, `interop/`, `gpu-d3d/`. It is ~2 minutes on the
   baseline box and it is the real gate. See `scripts/windows/README.md`.
2. **When CI comes back:** add the `x86_64-pc-windows-msvc` matrix entry. It is
   a smoke detector for exactly the failure class above, not a proof.

## The rule that prevents the whole class

Any new `#[cfg(feature = "...")]` on a HW-surface arm, or any new platform
example, must answer: **which axis is this, and what happens on the other
three platforms?** If the code names a variant that is `target_os`-gated, it
needs the same gate. If it is an example, it needs `required-features` as well
as a `cfg(not(target_os))` stub — `required-features` is what stops
`cargo test --workspace` from trying to build it without the feature.

The Windows baseline is the only check in the repo that exercises the Windows
axis at all. Without it running, the Windows side of this codebase is
unverified by construction.
