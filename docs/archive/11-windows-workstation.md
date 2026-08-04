# Windows Workstation — Setup, Hardware Reality, and Phase 4/5 Work Plan (2026-08)

> Handoff for moving the hardware-gated work to a real Windows PC. Contains:
> (1) the "last response" from the session (FFI architecture + master-plan
> status), (2) the system-probe analysis of the target PC, (3) the exact
> winget install list, and (4) the ordered work plan for that machine.

---

## 1. Session recap — the last response (FFI + master-plan status)

### FFI architecture (what `ffi` actually is)

Two *distinct* FFI concerns, often conflated:

1. **FFmpeg → Rust (inbound bindings).** FFmpeg is consumed via the
   `ffmpeg-sys-next` crate — pre-generated Rust bindings to the C library.
   We never write C for FFmpeg; we call `unsafe { ffmpeg_sys_next::* }`
   directly inside `engine/decode/src/{audio,demux,decoder,hw_accel,hw_frame}.rs`.
2. **Our engine → consumers (outbound C ABI).** `engine/ffi` is the
   libmpv-analog public API, written in **Rust** as
   `#[no_mangle] pub unsafe extern "C" fn engine_create(...)` etc.
   `engine.h` is **generated** by cbindgen from the Rust source
   (`cargo xtask gen-header`; `check-header` keeps it in sync).

The **only** hand-written C file in the tree is
`engine/render/src/engine_placebo_shim.c` — a shim for **libplacebo**
(fragile struct layouts, so struct-building happens in C, not Rust). It is
not FFmpeg-related. Decision recorded in `docs/04-decisions.md`.

### Master-plan completeness — honest answer

**Not fully implemented. The headless/VM-doable half is done; the
hardware-gated half is largely NOT started.**

Done (all committed as `ed5c30f`, archived `media-engine-workspacev5.zip`):
- Public C ABI contract + generated `engine.h` (API_VERSION 0.4).
- Real playback: decode → render → output queue, seek, EOF, clock pacing,
  property getters + observe (`engine_position/duration/state`, subscribe).
- Format-coverage decode matrix (h264/mpeg4/vp8/vp9/av1) — headless.
- Audio decode + core A/V sync (`PtsQueue`/`AudioSync`/`AvSync`).
- `engine/audio` crate: `AudioBackend` trait + `NullBackend` (no platform
  backend yet).
- Subtitle design doc (libass via FFI) — design only, no code.
- CI workflow (`.github/workflows/ci.yml`) + `cargo xtask ci-matrix`.

NOT done (hardware-gated, next milestone is **Step 3 lavapipe runtime
smoke test**):
- Runtime validation of interop rows — **0/5 proven**; VAAPI→Vulkan is real
  code but compile-verified only.
- macOS/Metal and Windows/D3D interop — skeletons (Phases 3–4).
- NVDEC fast path — skeleton.
- Platform audio backends (PipeWire/WASAPI/AUHAL) — not coded.
- Subtitle rendering — doc only.
- Frame-pool reuse (Step 2C) — needs runnable libplacebo.
- Phase 6 API stabilization (freeze `ENGINE_API_VERSION` 1.0).

---

## 2. Target PC — system probe analysis

Source: system probe dump (host `prime`, Windows 11 Pro).

| Component | Result | Meaning for the engine |
|---|---|---|
| CPU | Intel Core i5-3470 @ 3.20 GHz | Ivy Bridge, 4C/4T. Plenty for D3D11VA + software decode of ≤1080p. |
| RAM | ~8 GB | Fine for dev + test fixtures. |
| GPU | Intel HD Graphics 2500 (device 0x0152) | Ivy Bridge **GT1** iGPU. No discrete GPU. |
| D3D11 | HW success, **FL 11.0**; WARP 11.1 | D3D11 native path fully supported. |
| D3D12 | **not available** | `EngineBackend::D3D12` is compile-only on this box. |
| Vulkan | **no driver** | All Vulkan rows / libplacebo render are compile-only **unless** a software ICD (SwiftShader via Vulkan SDK, or lavapipe via mesa-dist-win) is installed. |
| D3D11VA decode | H.264, MPEG-2, VC-1, WMV9 (Ivy Bridge) | **H.264 HW decode is runtime-testable** here. No HEVC/VP8/VP9/AV1 HW decode → those use the software fallback. |
| OpenGL | 3.3 Core (old 2014 driver) | Not used by the engine. |
| ANGLE | 2.1.19735 PASS (D3D11-backed) | Only relevant if a GL fallback is ever wanted. |
| Display | 1680×1050, rotated 90° | Present via swapchain works; rotation is cosmetic. |
| Debug layer | not available | Optional: enable "Graphics Tools" Windows feature for D3D11 debug layer. |
| Second adapter | Microsoft Basic Render Driver (WARP) | Software D3D11 fallback; **no** D3D11VA video decode (WARP can't). |

### What CAN be runtime-validated on this PC

- **`windows-d3d11va-d3d` interop row (Phase 4 native)** — the headline target.
  D3D11VA decodes H.264 → native D3D11 textures, present via swapchain.
- **D3D11 device creation + swapchain** (real display present).
- **WASAPI audio backend (Phase 5)** — Windows audio device exists.
- **Step 3 smoke test** (decode→import→render→acquire→release on a software
  VkImage + `pl_renderer`) **if** a software Vulkan ICD is installed — this
  would unblock frame-pool observation (Step 2C) even before Phase 4 lands.

### What CANNOT be tested here (compile-only)

- `windows-d3d11va-vulkan` (no Vulkan HW; NT-handle external-memory import
  into a *software* Vulkan is not meaningful).
- D3D12, VAAPI (Linux-only), NVDEC (no NVIDIA GPU), Metal/VideoToolbox.
- HW decode of VP8/VP9/AV1/HEVC.

---

## 3. Toolchain / library install list (winget)

### Already bundled with VS 2026 — no separate install needed

Install **VS 2026** (Community or Build Tools) with the **"Desktop
development with C++"** workload. That workload alone gives you:
- MSVC compiler (`cl.exe`) + the **Windows 11 SDK** (headers/libs).
- **CMake** (a workload component — check "C++ CMake tools for Windows").
- Optional component "**C++ Clang tools for Windows**" → `clang-cl`, `lld`,
  and `libclang.dll` (usable for `LIBCLANG_PATH` if the LLVM path below is
  skipped; standalone LLVM is the safer choice).

VS 2026 does **NOT** include: Rust, FFmpeg, pkg-config, Git (Git is only
tooling-integration; the binary is separate), or a Vulkan SDK.

### winget packages to install

```powershell
# Toolchain
winget install --id Microsoft.VisualStudio.2026.BuildTools   # or Community; verify the exact 2026 ID with `winget search visualstudio`
winget install --id Rustlang.Rustup
winget install --id LLVM.LLVM                                # libclang.dll for bindgen (ffmpeg-sys-next)
winget install --id Git.Git

# FFmpeg (via vcpkg, so ffmpeg-sys-next can link against .pc files)
winget install --id Microsoft.Vcpkg
git clone https://github.com/microsoft/vcpkg $env:USERPROFILE\vcpkg
cd $env:USERPROFILE\vcpkg; .\bootstrap-vcpkg.bat
.\vcpkg install ffmpeg:x64-windows pkgconf:x64-windows

# Optional: software Vulkan for the Step 3 smoke test / compile of Vulkan rows
winget install --id Khronos.VulkanSDK     # ships Vulkan loader + SwiftShader ICD (enable it via VK_ICD_FILENAMES)
#   Alternative: lavapipe ICD via mesa-dist-win (pal1000/mesa-dist-win)
```

### Post-install environment (PowerShell)

> **Critical:** delete the committed VM-only Cargo env pins first —
> `engine/.cargo/config.toml` hard-pins Nix-store paths with `force = true`
> (`LIBCLANG_PATH`, `PKG_CONFIG_PATH_FOR_TARGET`). On Windows those paths do
> not exist and the `force = true` means ambient env **cannot** override
> them. The CI workflow does exactly this (`rm -f engine/.cargo/config.toml`).

```powershell
Remove-Item engine\.cargo\config.toml     # or edit it to Windows paths
# Point bindgen at libclang.dll
$env:LIBCLANG_PATH = "C:\Program Files\LLVM\bin"
# Point ffmpeg-sys-next at vcpkg's pkg-config files
$env:PKG_CONFIG_PATH = "$env:USERPROFILE\vcpkg\installed\x64-windows\lib\pkgconfig"
$env:PKG_CONFIG     = "$env:USERPROFILE\vcpkg\installed\x64-windows\tools\pkgconf\pkgconf.exe"
# ffmpeg CLI (test fixtures are generated at test time) + toolchain
$env:PATH = "$env:USERPROFILE\vcpkg\installed\x64-windows\tools\ffmpeg;$env:PATH"
# Rust (MSVC toolchain links against the MSVC runtime from the VS workload)
rustup default stable-x86_64-pc-windows-msvc
```

**Verify** before starting real work:

```powershell
pkgconf --modversion libavcodec libavformat libavutil
ffmpeg -version
cargo check --workspace --no-default-features   # pure-Rust baseline, must be clean
cargo test --workspace --no-default-features    # headless tests (core/audio/ffi)
```

---

## 4. Work plan for the Windows PC (in dependency order)

1. **Environment bring-up (this session).** Install per §3, delete
   `engine/.cargo/config.toml`, run the two baseline cargo commands above.
2. **FFmpeg-gated decode tests on Windows.**
   `cargo test -p engine-decode --features ffmpeg --test format_coverage --test audio_decode`
   and `cargo test -p engine-audio --features ffmpeg`. Proves bindgen +
   vcpkg FFmpeg + the CI-equivalent path on Windows.
3. **(Optional, unblocks 2C) Step 3 software-Vulkan smoke test.** With the
   Vulkan SDK's SwiftShader (or lavapipe) as ICD: decode a Software `HwFrame`
   → VkImage → `pl_renderer` → acquire/release. First time the libplacebo
   path actually executes anywhere. Enable `libplacebo` feature + `vulkaninfo`
   shows the software device.
4. **Phase 4 — `gpu-d3d` real implementation (the machine's specialty):**
   - `D3dDevice::create_d3d11` — `D3D11CreateDevice` (FL 11.0, BGRA support);
     wrap `native_device` (AddRef) when non-NULL. (`engine/gpu-d3d/src/device.rs`)
   - `DxgiSwapchain::create_or_resize` — `IDXGIFactory2::CreateSwapChainForHwnd`
     / `ResizeBuffers`. (`engine/gpu-d3d/src/swapchain.rs`)
   - `D3dFrame` — owns an `ID3D11Texture2D` (ComPtr). (`frame.rs`)
   - `interop/windows_d3d11va_d3d.rs` — extract `ID3D11Texture2D*` +
     subresource from `AVFrame`'s D3D11VA hwframes context, AddRef, wrap in
     `D3dFrame` (zero-copy native path). (`engine/interop/src/windows_d3d11va_d3d.rs`)
   - Wire `engine_create(D3D11, device)` → real D3D11 device; present via
     swapchain. Runtime-validate with an **H.264** file (D3D11VA HW decode).
     VP8/VP9/AV1 fall back to software decode automatically.
5. **Phase 5 — WASAPI audio backend.** Implement `AudioBackend` for WASAPI in
   `engine/audio` (uses the `windows` crate — add `Win32_Media_Audio`
   features). Runtime-testable: real audio device on this PC, plus the
   `av_sync_roundtrip` capstone against the real sink.
6. **CI.** Make the `windows-d3d11va-d3d` row of `cargo xtask ci-matrix` a
   meaningful compile check on the `windows-latest` runner.
7. **Later / other machines:** `windows-d3d11va-vulkan` (needs Vulkan HW),
   D3D12 (needs WDDM 2.0 GPU), NVDEC (needs NVIDIA), Metal (needs macOS),
   subtitle rendering runtime, API 1.0 freeze.

---

## 5. Known environment gotchas on Windows

- `engine/.cargo/config.toml` Nix pins **must** be removed/edited on Windows
  (see §3). This is the #1 build-breaker.
- `ffmpeg-sys-next` uses **bindgen** → requires `LIBCLANG_PATH` → requires
  LLVM (or VS's Clang tools component) to be installed.
- `engine-render`'s build.rs probes libplacebo via pkg-config only when the
  `libplacebo` feature is on; default builds never touch it.
- Format-coverage tests **generate fixtures at test time with the `ffmpeg`
  CLI** → `ffmpeg.exe` must be on PATH (vcpkg `tools/ffmpeg` or a gyan.dev build).
- `engine-ffi` compiles cross-platform; Windows-specific code is behind
  `cfg(target_os = "windows")` in `gpu-d3d`/`interop`, so the headless
  baseline (`--no-default-features`) must stay clean before any Windows
  feature work.

---

> **ARCHIVED (2026-08).** Superseded. See `../README.md` for the current doc map. Kept verbatim for provenance/session history.
