# Avio rewrite handoff for Viktor

`ditherex/avio` uses `master` as the primary branch for the clean-sheet playback library. Haseeb selected it on 2026-12-09, and it was created from `rewrite/v2` at `dd0ce36`. Keep `rewrite/v2` working during the transition. The old prototype remains archived on `main`. This handoff records historical desktop-renderer work separately from standing repository policy and outstanding acceptance. On 2026-12-09 Haseeb sent this handoff to Viktor and assigned Viktor ownership of both review and implementation; work is not limited to the historical renderer session.

| Area | Available in the rewrite | Remaining acceptance |
| --- | --- | --- |
| Core and API | Rust player and registry, original `media_` C ABI, WAV and Y4M playback | Release baseline and versioned dynamic plugin interface |
| Windows | Media Foundation MP4, D3D11, opt-in D3D12 and GDI, WASAPI implementation | Physical DXVA and D3D12, successful WASAPI device playback |
| Linux | Native Wayland and X11 Vulkan, opt-in X11 GLES and software video, PipeWire | Physical devices, XWayland session, standalone desktop OpenGL |
| macOS | AVFoundation MP4, AppKit/Metal and CoreAudio implementations | GUI Metal output and a real audio endpoint |
| wgpu | Opt-in Linux Vulkan adapter, merged in [PR #12](https://github.com/ditherex/avio/pull/12) at `dd0ce36` and included in `master` | Hardware, native Wayland and other platforms |

## Branches, review, and recovery

Use `master` as the implementation and PR base for new work; target it explicitly when opening a PR. Existing work targeting `rewrite/v2` remains supported during the transition. Haseeb authorized Viktor to review, implement fixes, and merge sound PRs into `master` or `rewrite/v2` after review findings are addressed and checks are green on the exact head. Do not delete, force-push, or silently retarget existing contributor branches. Give parallel contributors separate checkouts and disjoint ownership. Historical session-specific delegation is not a restriction on future contributors. The checked-in [AGENTS.md](../AGENTS.md) and [repository skills](../.agents/SKILLS.md) govern implementation and coverage. Use conventional commit subjects such as `feat(windows): add an output adapter` and `docs: record native validation`. Keep `main` review-only until Haseeb explicitly authorizes a merge there.

The 15-minute `pr-maintainer` routine watches ready PRs, checks CI and repository rules, and skips quietly when nothing changed. It reviews PRs, may squash-merge sound green PRs into `master` or `rewrite/v2`, and reports in `#avio-dev`; it never merges into `main`. Viktor now owns review **and implementation**. Haseeb stopped using Codex on 2026-12-09; Viktor owns implementation rather than delegating `@codex` fix requests. The earlier missing cloud environment ([response on #13](https://github.com/ditherex/avio/pull/13#issuecomment-7521607881)) is historical context, not a current setup requirement. Coordinate with the existing routine and other active contributors to avoid duplicate fixes, reviews, merge attempts, or workflow dispatches.

[PR #14](https://github.com/ditherex/avio/pull/14) merged on 2026-12-09 and introduced CodeRabbit auto-review for PRs targeting `rewrite/v2`. The current configuration explicitly includes both `master` and `rewrite/v2`. Keep contributor branches up to date so their heads include `.coderabbit.yaml`. Do not assume auto-review ran: inspect its status and request `@coderabbitai review` when needed. CodeRabbit suggestions supplement maintainer review; skipped reviews are not approval.

The transcript records two simultaneous deletions of multiple GitHub refs under actor `ditherex`, at 04:59:59 UTC and 13:10:00 UTC. Both included `rewrite/v2`. Only `main`, `agent/aspect-sar`, and `agent/d3d11-t3` were reported to survive both. Viktor reported restoring `rewrite/v2` twice, most recently at `58a9e1e` after #7. An automated Gitea push mirror from `git.bangersys.xyz/bangersys/avio` is a plausible explanation. The timing, old Gitea remote, and deletion pattern support the hypothesis. The GitHub actor field alone does not identify the process. Haseeb subsequently confirmed that the Gitea push mirror is off (2026-12-09); that confirmation is not an independent inspection of the VM. The VM operator was asked to inspect push mirrors, cron, timers, and hooks for pushes using `--mirror` or `--prune`, disable a confirmed destructive automation, and preserve the Gitea repository and history. Haseeb approved deletion/force-push protection for both `master` and `rewrite/v2`. The GitHub App returned HTTP 403 when changing the default branch and creating the ruleset. GitHub's default is still `main` at this revision: Haseeb must set it to `master` and install the protections in Settings. These repository-file changes do not change GitHub settings; verify both settings separately.

From an existing checkout with a clean worktree, check the GitHub ref, fetch it explicitly, and advance an existing local branch only by fast-forward. Run this as one block; the subshell stops on any failure before using a stale tracking ref and does not change the caller's shell options.

```sh
(
set -eu
case "$(git remote get-url origin)" in
  https://github.com/ditherex/avio|https://github.com/ditherex/avio.git|git@github.com:ditherex/avio.git|ssh://git@github.com/ditherex/avio.git) ;;
  *) printf '%s\n' 'Stop: origin must point to the canonical ditherex/avio GitHub repository.' >&2; exit 1 ;;
esac
git status --short
git ls-remote --exit-code origin refs/heads/master
git fetch origin refs/heads/master:refs/remotes/origin/master
git switch master
git merge --ff-only refs/remotes/origin/master
git log -1 --oneline
)
```

If the local branch is absent, use `git switch --track -c master origin/master` after the fetch. If the remote ref is absent or the history diverges, preserve the worktree and local refs, record the observed state, and coordinate recovery. For an expected developer push, use the feature branch explicitly, such as `git push -u origin HEAD:refs/heads/feat/my-backend`.

For an existing transition PR based on `rewrite/v2`, use the same guarded fetch and fast-forward procedure with `rewrite/v2` in place of `master`; do not reset it to `master` or overwrite contributor work. Both active branches trigger push/PR CI and CodeRabbit. Strict self-hosted WASAPI runs accept only trusted push/manual events on these two exact branch refs, never pull-request refs. Prefer `gh workflow run playback.yml --ref master -f require_wasapi=true` for new validation.

## Architecture and scope

The original plan put D3D11 first and proposed a broad GPU and audio HAL, native codecs where mature, Android, iOS, web, and an extensive release and conformance phase. The clean architecture proposal landed at `2361e33` before the implementation in #2. The latest scope excludes third-party playback engines, runtime loading of those engines, and compatibility headers or shims. The public C ABI is original and uses `media_` throughout. Reviews citing the archived prototype's `ffi/`, `gpu-vulkan/`, or `engine.h` paths apply to `main`. Review findings against the actual target branch before porting a fix. [Architecture baseline](https://github.com/ditherex/avio/commit/2361e33) · [Architecture](ARCHITECTURE.md) · [Runtime plugins ADR](decisions/0001-runtime-plugins.md) · [Licensing ADR](decisions/0002-licensing.md) · [Windows hardware video ADR](decisions/0003-windows-hardware-video.md)

- `playback-core` owns the safe player, media and frame types, timeline, bounded queues, seek, pause, drain, and dispatch. A host supplies an in-process `Registry`. Opening a session takes a snapshot, probes capabilities, orders eligible factories by priority and stable identifier, and reports which components were selected. The audio device clock leads when present. Video-only playback uses the monotonic clock.
- Demuxers, decoders, renderers, audio sinks, filters, and encoders belong in plugins. The registry exposes standalone demuxer and decoder factories as well as filter and encoder APIs. The shipping input plugins use the `Reader` path, including OS readers that combine demux and decode. The core does not parse formats, embed codecs, or ship a filter, encoder, export pipeline, or dynamic plugin loader. Typed GPU frame ownership remains with platform adapters.
- `playback` is the Rust facade. `PlayerBuilder::new()` adds standard platform outputs and `PlayerBuilder::headless()` supplies the available readers for frame-consuming hosts or explicit plugin registration. `media-capi` and `include/media.h` use opaque thread-affine handles, integer results, caller-owned error buffers, explicit destruction, and panic boundaries. Keep Rust vtables inside one build. A future dynamic loader needs a separately versioned C function table and explicit allocation and lifetime rules. [Original C interface](../crates/media-capi/README.md)

## Pull requests and playback evidence

| PR | Historical result on `rewrite/v2` (inherited by `master`) | Scope |
| --- | --- | --- |
| [#2](https://github.com/ditherex/avio/pull/2) | Merged `c10cdb8` | Registry and player, portable readers, original Rust and C playback, initial Windows Media Foundation, D3D11 and WASAPI |
| [#3](https://github.com/ditherex/avio/pull/3) | Merged `8134bfd` | Acceptance evidence and remaining milestones |
| [#4](https://github.com/ditherex/avio/pull/4) | Merged `c6f5e47` | Hosted WASAPI coverage reporting and strict optional audio-equipped run |
| [#5](https://github.com/ditherex/avio/pull/5) | Merged `14c0dd2` | Windows audio-only and video-only examples with existing integration coverage from that PR |
| [#6](https://github.com/ditherex/avio/pull/6) | Merged `e782b8b` | Shared-device D3D11 hardware-video path, Linux Vulkan and PipeWire, macOS AVFoundation, Metal and CoreAudio, native macOS CI |
| [#7](https://github.com/ditherex/avio/pull/7) | Merged `58a9e1e` | License allowlist update, stale CI branch cleanup, backward seek regression coverage |
| [#9](https://github.com/ditherex/avio/pull/9) | Merged `d8fd024` | Native Wayland Vulkan with stable xdg-shell and X11 fallback |
| [#10](https://github.com/ditherex/avio/pull/10) | Merged `3b09c23` | Opt-in native Windows D3D12, CPU-frame upload and hosted WARP example |
| [#11](https://github.com/ditherex/avio/pull/11) | Merged `4b2a1ac` | Opt-in Linux EGL/OpenGL ES renderer on X11 |
| [#8](https://github.com/ditherex/avio/pull/8) | Merged `15873d2` | Explicit Linux X11 and Windows GDI software renderer and example |
| [#12](https://github.com/ditherex/avio/pull/12) | Merged `dd0ce36` | Opt-in Linux wgpu Vulkan renderer, fallback and drain fixes, public-API and Xvfb/Lavapipe coverage |

PR #12 merged into `rewrite/v2` as `dd0ce36`, the starting point of `master`. The earlier [maintainer review](https://github.com/ditherex/avio/pull/12#issuecomment-7521600787) is historical, not an open-PR blocker. The merged source includes deferred-frame/drain and fallback fixes, feature-enabled public-API tests, the Xvfb/Lavapipe CI script, and dependency provenance. This branch-policy update does not revalidate physical-device acceptance.

Evidence below is separated by source: checked-in implementations are not proof of device execution; CI proves only the commands and capabilities actually exercised; historical graphical experiments are author reports, not independently reproduced acceptance for this revision.

For #13's original head `a1c0f7f`, quality and Linux/Windows integration passed. The macOS job in [Actions run 48088759731](https://github.com/ditherex/avio/actions/runs/48088759731) was initially cancelled with zero steps: missing validation, not a compiler/test defect. Its requested rerun completed successfully on 2026-12-09. Any later revision still needs complete green checks on its own final head.

- **Portable and C.** Original PCM RIFF/WAVE and YUV4MPEG2 4:2:0 run through the Rust and external C headless entry points. The C integration program builds against the committed cbindgen header. The three original fixtures carry SHA-256 and generation provenance. [Fixtures](../tests/fixtures/README.md) · [C commands](../crates/media-capi/README.md)
- **Windows 10 and later.** Media Foundation opens the H.264/AAC MP4 and presents through a D3D11 feature-level 11_0 window, preferring hardware with WARP fallback. Hosted WARP verifies CPU-frame SDR conversion for BT.601, BT.709, and BT.2020 at limited and full range, readback, and resize. The shared-device path can negotiate an H.264/NV12 texture on the same D3D11 device and feed it to the D3D11 video processor without a CPU pixel upload. Negotiation and fallback are covered by existing integration tests and cross-checks. Physical-adapter acceptance still needs Windows GPU decode-engine or Media Foundation tracing, output validation, and seek/resize evidence. D3D12 is opt-in with a separate swap chain, CPU conversion and upload, and queue-fence lifetimes. The hosted Windows Server 2022 WARP example presents decoded MP4 frames. D3D12 hardware, HDR, and D3D12 decoder-surface import remain outside the verified path. [Windows output](../crates/windows-output/README.md) · [D3D12](../crates/windows-d3d12/README.md)
- **Windows audio.** WASAPI shared mode opens a default multimedia render endpoint and reports device progress. Hosted Windows Server 2022 and 2025 ran the audio services and reported zero sound devices. Their WASAPI and C audio paths skipped. Full acceptance requires the existing device-clock and C playback cases on an audio-equipped Windows runner. [Acceptance procedure](ROADMAP.md#1-windows-sdr-playback-and-portable-readers) · [Windows output validation](../crates/windows-output/README.md#validation)
- **Linux native Vulkan and audio (historical author-reported experiments).** Debian 13 x86-64, Mesa Lavapipe, Xvfb and headless Weston/Pixman verified X11 and native Wayland. Weston ran with `DISPLAY` unset. An invalid Wayland socket exercised X11 fallback. The runs covered pause, resize, EOF, sampled image and letterbox pixels, and Vulkan synchronization validation. The X11 path can accept an XWayland display. Physical GPUs and XWayland session coverage remain outstanding. PipeWire reached drain through a private virtual route. A real audio endpoint remains outstanding. Linux ships the portable input readers. [Vulkan validation](../crates/linux-video/README.md#validation) · [PipeWire](../crates/linux-audio/README.md)
- **Linux OpenGL ES and X11/Windows software (historical author reports; hosted GDI is CI evidence).** The opt-in GLES example uses EGL 1.5, OpenGL ES 3 and XCB, and was verified with Mesa llvmpipe and Xvfb. Readback covered padded/odd-sized YUV420p, NV12, RGBA8 and BGRA8 plus black bars across resize. The CPU software adapter uses X11 TrueColor or Win32 GDI. Xvfb 16- and 24-bit visuals presented all fixture frames and passed pixel readback across resize. Hosted GDI presented all four fixture frames and completed the Media Foundation MP4 example. These are explicit registry choices. [GLES validation](../crates/linux-gl/README.md#validation) · [Software validation](../crates/software-video/README.md#validation)
- **macOS.** Native macOS-15 CI builds and runs headless MP4 playback through EOF with AVFoundation. The output plugins implement Mac AppKit/Metal presentation on the main GUI thread and CoreAudio Audio Queue Services. Cross-checks cover Apple Silicon and Intel. On-screen Metal presentation and actual CoreAudio endpoint playback remain to be verified in a native GUI/audio session. [AVFoundation](../crates/apple-reader/README.md) · [Metal](../crates/apple-video/README.md) · [CoreAudio](../crates/apple-audio/README.md)
- **wgpu (merged in #12; software-device coverage is not hardware acceptance).** The optional `wgpu-video` adapter in #12 enables wgpu 31.0 with Vulkan and WGSL on Linux, uses a host-owned window, and uploads CPU-visible SDR frames for GPU conversion and scaling. The X11 example reached EOF on Xvfb and Lavapipe. Readback covered odd-sized limited-range YUV420p, padded NV12/RGBA8/BGRA8 and three window sizes while paused. Vulkan validation reported no diagnostics. Hardware, native Wayland, WebGPU/wasm, D3D, Metal, GPU-surface import, HDR, and automatic device recovery remain outside this adapter's verified scope. [PR #12 and run instructions](https://github.com/ditherex/avio/pull/12)

## Commands Viktor can run

Use stable Rust, edition 2024. Check the local toolchain with `rustup check` and `rustc --version`, then run from the repository root.

```sh
cargo xtask check
cargo xtask test
rustup target add x86_64-pc-windows-msvc
cargo xtask windows-check
cargo run --locked -p playback --example play -- --headless tests/fixtures/planar.y4m
```

On Windows, use an x64 Visual Studio developer PowerShell with the Windows SDK available. The audio example defaults to the PCM fixture and requires a default multimedia output. `--warp` explicitly selects software D3D for deterministic video playback. You can omit it to try the hardware path. The two D3D examples use the MP4 fixture by default and disable device audio. The GDI example defaults to the Y4M fixture and can play H.264 MP4 via Media Foundation. Examples accept a file path, as applicable.

```powershell
cargo run --locked -p playback --example windows_audio
cargo run --locked -p playback --example windows_video -- --warp tests/fixtures/sample.mp4
cargo run --locked -p playback --example windows_d3d12 -- --warp tests/fixtures/sample.mp4
cargo run --locked -p playback --example software_video -- tests/fixtures/sample.mp4
cargo run --locked -p playback --example play -- tests/fixtures/sample.mp4
$env:MEDIA_REQUIRE_WASAPI = '1'
cargo xtask test
```

Use the last two lines on the audio-equipped host. Require both `WASAPI execution passed using the default render endpoint` and `C_WASAPI=passed`. The trusted-branch strict CI job can be enabled for a Windows x64 runner labeled `media-wasapi`. The combined `play` example accepts `pause`, `resume`, `seek SECONDS`, and `quit` in an interactive terminal.

On Linux, run these with the appropriate runtime display or audio service. Vulkan needs a suitable ICD. Set `WAYLAND_DISPLAY` in a Wayland session, or use an X11 `DISPLAY`. The GLES and software examples need X11. The PipeWire example uses the default route in the existing session.

```sh
cargo run --locked -p playback --example play -- tests/fixtures/planar.y4m
cargo run --locked -p playback --example play -- tests/fixtures/pcm.wav
cargo run --locked -p playback --example gles -- tests/fixtures/planar.y4m
cargo run --locked -p playback --example software_video -- tests/fixtures/planar.y4m
```

The wgpu X11 example command for the #12 source is `cargo run --locked -p wgpu-video --features vulkan --example play_wgpu -- tests/fixtures/planar.y4m`.

On a native macOS host with working developer tools, use `cargo xtask check` and `cargo xtask test`, then `cargo run --locked -p playback --example play -- --headless tests/fixtures/sample.mp4` for AVFoundation. Use the same command without `--headless` in a GUI session on an audio-equipped, Metal-capable host for the outstanding output check. [Current examples and platform requirements](../README.md)

## Historical Codex Cloud setup (not required)

Codex is no longer used as of 2026-12-09. Viktor uses a dedicated worker for implementation. The historical machine setup below does not establish a published, reusable environment and must not be assumed present on a new worker; do not treat Codex environment publication as a blocker.

The historical onboarding configured `install_script` for setup and `start_skill` for activation and validation. It was tested in a clean checkout of `rewrite/v2` at `c10cdb8` with the Linux Rust integration tests and Windows MSVC all-target type check. That historical machine was reported to have `/workspace/.media-tools/install.sh`, `env.sh`, and `start.md` outside the repository; these paths are not guaranteed on a new worker. The setup script is for Debian trixie amd64. It uses a SHA-256-checked Rust installer, a signed Debian apt source, and roots Rust and LLVM under `/workspace/.media-tools`. It installs stable Rust, rustfmt, Clippy, the Windows MSVC target standard library, and extracts Clang, LLD and LLVM 19 tools without system-wide installation. Activation sets the Cargo/Rustup directories, tool and library search paths, Clang/LLD Linux flags, `llvm-ar`, and `lld-link` for the Windows target.

```sh
cd /workspace/avio
# If activation is missing and the historical setup script is present:
# bash /workspace/.media-tools/install.sh
source /workspace/.media-tools/env.sh
cargo test --workspace --tests --locked
cargo check --workspace --all-targets --target x86_64-pc-windows-msvc --locked
```

The library needs no service startup for these checks. A Linux cross-check cannot link/execute Windows examples or exercise the Windows SDK, GPU, or audio endpoint. Use a native runner for those. Linux Xvfb, Weston, Vulkan software/validation tools and virtual audio used for manual validation are task preparation outside the baseline setup script.

Draft save, working-machine validation, publication, and verification in a later task are distinct steps. Publication of the historical draft and a later task restored from that publication remain unverified. Publication is a user action in Codex Cloud environment settings. In a new task, use the attached checkout, verify the active branch and activation path, then verify access for the exact GitHub operation needed. Git reads can use managed HTTPS authentication even when no token variable is visible. Reuse that authentication, and treat read, push, and API access as separate capabilities.

## Engineering policy and pinned references

Follow the Google Rust Style Guide and its referenced Rust API Guidelines. Use public API documentation, checked arithmetic, bounded queues and owned resources. Prefer generic code, package, and component names and a single neutral `media_` prefix for exported C functions. Safe core crates forbid unsafe code. Keep unavoidable unsafe in dedicated OS/GPU and C bridges, add a concrete `// SAFETY:` rationale for every block, and document the crate's ownership and threading contract. Keep adapters responsible for their own platform lifetimes. [Repository instructions](../AGENTS.md) · [Google Rust Style Guide](https://google.github.io/styleguide/rustguide.html) · [Rust API Guidelines](https://rust-lang.github.io/api-guidelines/)

All tests are public-API integration tests. Keep unit-test harnesses and doctests disabled and put runnable documentation in examples. There is no standing renderer exemption from coverage: follow the rust-library and platform-backend skills, add reproducible public-API coverage for behavior changes, and record the runner and actual capability exercised. Historical manual experiments do not replace regression tests. This handoff-only revision changes no runtime behavior. `cargo xtask check` checks formatting, warning-free Clippy and docs. `cargo xtask test` runs the Rust integration suites and builds/runs the external C host. CI uses deny, advisory audit, and compiler-based `unsafe_code` diagnostics on native Linux and cross-checked Windows. The original request named cargo-geiger. The actual unsafe gate records compiler diagnostics via `--force-warn=unsafe_code`. Semver comparison applies when a published release baseline exists. [Playback workflow](../.github/workflows/playback.yml) · [Quality workflow](../.github/workflows/quality.yml)

Original code is MIT. The current `deny.toml` allowlist entries are MIT, Apache-2.0, BSD-2-Clause, BSD-3-Clause, ISC, Zlib, CC0-1.0 and Unicode-3.0. **Owner decision (chat, 2026-12-08 10:20 UTC):** Haseeb said “yeah do that add those” about adding CC0-1.0 and Unicode-3.0. Viktor implemented that decision in [PR #7](https://github.com/ditherex/avio/pull/7); the PR did not itself grant policy authority. This dated owner-chat attribution is recorded here because the chat has no repository permalink. The earlier wgpu dependency evaluation had rejected those terms, including CC0 terms from `hexf-parse` and Unicode terms from `unicode-ident`. Check the resolved graph and features for every target. Keep GPL, LGPL, and AGPL code, dependencies, and toolchains out of this rewrite and its CI. FFmpeg is excluded, including user-installed copies, runtime loading, and CI fixture generation. The explicitly requested pinned cbindgen 0.29.4 is MPL-2.0 and runs as a standalone development tool outside the library graph and distributed SDK. OS frameworks provide compressed-codec implementation for desktop MP4 readers. [Effective allowlist](../deny.toml) · [Third-party record](../THIRD_PARTY.md) · [Licensing ADR](decisions/0002-licensing.md)

The four original project skills are MIT and versioned in the checkout. They cover Rust library APIs, backend work, FFI review, and dependency/fixture review. Discovery used the MIT vercel-labs `skills` CLI 1.10.1. No external skill pack was installed. Review and pin an exact source and scripts before adding one. [Skill inventory](../.agents/SKILLS.md)

| Checkout and upstream URL | Exact revision | Use and adaptation rule |
| --- | --- | --- |
| `refs/makepad` · [makepad/makepad](https://github.com/makepad/makepad.git) | `15cf31c3a0f67f762acf7c382b8322554b6415d3` | Study D3D11, Metal, OpenGL/GLES, WebGL and Android Vulkan. The pinned D3D11 chain informs resize and back-buffer acquisition. Per-file MIT/Apache-2.0 adaptation is permitted after verification and attribution. |
| `refs/wgpu` · [gfx-rs/wgpu](https://github.com/gfx-rs/wgpu.git) | `daa1639d9241d37d13287cdb8f3e81104204e9d4` | Study HAL device/queue and swap-chain design for Vulkan, D3D12, Metal and GL, including DXGI surface formats and Naga. Per-file MIT/Apache-2.0 adaptation is permitted after verification and attribution. The pinned reference tree and crate dependency releases have separate versioning. |
| `refs/dawn` · [google/dawn](https://github.com/google/dawn.git) | `5f04ba4f3f67ec9c7966cec4f8e329d3bd2ccd02` | Study BSD-3-Clause C++ backend behavior and workarounds, especially DXGI buffer retirement and synchronization. Reimplement the needed behavior in Rust. Dawn is study-only under project policy. |
| `refs/rune` · [anomalyco/rune](https://github.com/anomalyco/rune.git) | `d0c63fe0c1cc113fa5f2d42e98ffd751a62c241b` | Study GPU rendering structure, native audio lifetimes, public headless entry points, and render-to-PNG patterns. Per-file MIT adaptation is permitted after verification and attribution. |

Keep these checkouts shallow, detached at their recorded commit, ignored, and read-only as study sources. For a missing checkout, initialize its path, add the matching HTTPS URL as `origin`, fetch the exact SHA with `git fetch --depth 1 origin SHA`, and detach at `FETCH_HEAD`. Only `refs/REFS.md` is tracked there. Adapt permitted files to this architecture and preserve their license and copyright notices. Record the path, revision, copyright, and selected license in `THIRD_PARTY.md`. [Reference checkout recipe](../refs/REFS.md)

## Remaining roadmap

1. Start with strict WASAPI acceptance on an audio-equipped Windows x64 machine with an x64 Visual Studio developer shell, Windows SDK, and a default multimedia render endpoint. Run `$env:MEDIA_REQUIRE_WASAPI = '1'` and `cargo xtask test`. For the optional hosted workflow, register that machine as a self-hosted runner labeled `media-wasapi` and run `gh workflow run playback.yml --ref master -f require_wasapi=true`. Capture both the Rust endpoint/device-clock result and `C_WASAPI=passed`. Remaining device gaps include Windows shared GPU decode and hardware D3D12, physical Linux Vulkan/GLES and PipeWire devices, XWayland, and macOS on-screen Metal plus CoreAudio. Track real-device results separately from WARP, Mesa software devices, virtual sinks, compile checks, and skips.
2. Evaluate standalone desktop OpenGL 3.3+ separately from Linux EGL/GLES. Future Linux hardware decode and zero-copy, macOS surface import and hardware decode, HDR, broader presentation conformance, dynamic plugin ABI, and release naming/versioning need their own decisions and acceptance evidence. Keep cross-platform considerations for Android, iOS, and web/wasm as future design work. The current Linux/Vulkan wgpu adapter gives no mobile/web or general cross-platform coverage.
3. Keep portable-reader fuzzing and benchmarking in standalone workspaces. The deterministic smoke and a 4,096-iteration coverage-guided Linux smoke have run, using Clang's external libFuzzer runtime for coverage. Adding the conventional `libfuzzer-sys` dependency would require an NCSA license decision. The actual benchmark is a standard-library harness for opening/decoding and seeking two portable fixtures. The older plan named optional Criterion and frame upload, conversion and presentation measurements. Those benchmarks and the Criterion dependency are outside the implemented harness. Unicode-3.0 is now allowed, so any future Criterion proposal should re-audit its current graph and follow an authorized scope. [Fuzz commands](../fuzz/README.md) · [Benchmark commands](../benchmarks/README.md) · [Milestones](ROADMAP.md)
