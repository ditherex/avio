# `scripts/windows/` - Windows provisioning

Windows counterpart of the Replit/Nix flow in `scripts/*.sh`.

**Nothing here touches the Linux scripts.** `bootstrap.sh`,
`setup-cargo-config.sh`, `setup-mpv.sh`, `setup-native.sh`, `setup-rust.sh`
and `verify.sh` are unchanged. The only file both flows write is
`.cargo/config.toml`, which is gitignored (`.gitignore` line 6) and holds
machine-specific values - so on a given machine exactly one flow's values are
the current ones.

## Quick start

```powershell
.\scripts\windows\bootstrap.ps1      # provision + verify
.\scripts\windows\verify.ps1        # just re-run the baseline
```

Verify in a bare shell; `verify.ps1` sets up its own environment.

## Scripts

| Script | Purpose |
|---|---|
| `bootstrap.ps1` | Entry point. Checks rustc, then runs the three setup scripts, then `verify.ps1`. |
| `common.ps1` | Shared discovery (`Find-MsvcToolchain`, `Find-WindowsSdk` via `Find-MsvcToolchain`, `Find-LlvmClang`) and `Enable-AvioEnv`. Dot-source, don't execute. |
| `setup-msvc-env.ps1` | Locates MSVC + Windows SDK + libclang without shelling to `VsDevCmd.bat`; sets `INCLUDE`/`LIB`/`PATH`/`LIBCLANG_PATH` for the current process. |
| `setup-ffmpeg.ps1` | Downloads, **SHA-256 verifies**, unpacks and asserts the FFmpeg development build. Idempotent. |
| `setup-cargo-config.ps1` | Writes the gitignored `.cargo/config.toml` with `FFMPEG_DIR` + `LIBCLANG_PATH` (and the `xtask` alias). |
| `verify.ps1` | The baseline, including the executed-vs-skipped check. |

## Why FFmpeg 8.1.2 and not the VM's 7.1.1

The Replit VM pins `ffmpeg-full-7.1.1-dev` (see `docs/03-environment.md`),
while this branch pins **8.1.2** deliberately.

The workspace depends on `ffmpeg-sys-next = "8.1.0"`. That crate generates
its bindings for the FFmpeg 8.1 series, so **8.1.x headers are the ones it
was written against**. bindgen compiles against whatever headers it finds,
so a 7.1 header tree still *compiles* - which is why the VM reports green -
but struct layouts and function availability differ across the 8.0/8.1
boundary. A version skew that still compiles is exactly the kind of thing
that surfaces as memory corruption at runtime rather than as a build error.

Matching the crate is the configuration with one fewer unknown. If the VM
moves to 8.1.x this becomes a non-issue; if it does not, the skew is worth
recording in `docs/03-environment.md`.

### Why not vcpkg, and why not pkg-config

`ffmpeg-sys-next` discovers libraries three ways:

| Mechanism | Why not here |
|---|---|
| `FFMPEG_DIR` | **Used.** No compiler, no build step, seconds to provision. |
| vcpkg | Works, but a cold `ffmpeg:x64-windows` build is 20–90 min. Separately, vcpkg's FFmpeg **8.1** pulls `avfilter` → `vsrc_gfxcapture` → a WinRT/MSVC-STL link conflict; taking a prebuilt avoids that entire class. |
| pkg-config | The Gyan shared package ships **no `.pc` files** (verified), so there is nothing for pkg-config to read. |

The Gyan `full_build-shared` package is chosen because it is the prebuilt
Windows FFmpeg that ships **both** `include\` headers and `lib\*.lib` MSVC
import libraries. The plain `winget`/yt-dlp FFmpeg packages ship `bin\` only
- not enough for bindgen. `setup-ffmpeg.ps1` asserts the presence of every
required header and import library and fails loudly rather than letting that
surface 90 seconds into a build as a bindgen error.

The SHA-256 is pinned in the script and checked **before** unpacking.

## Runtime DLLs

This is a *shared* build, so `bin\*.dll` must be on `PATH` when tests run -
otherwise you get a `STATUS_DLL_NOT_FOUND` at load time, not at compile
time. `Enable-AvioEnv` prepends the directory to `PATH` for the current
process, which is why tests should be run through `verify.ps1` or after
dot-sourcing `common.ps1`.

`PATH` is deliberately **not** injected via `.cargo/config.toml`: an `[env]`
entry for `PATH` would clobber the caller's whole shell.

## The skip rule

`decode/Cargo.toml` gates only the `[[example]]` with `required-features`;
the **test** targets are always compiled and self-skip at runtime when the
`ffmpeg` feature is off:

```rust
fn is_not_built(e: &impl ToString) -> bool {
    e.to_string().contains("without the 'ffmpeg' feature")
}
```

Those tests then `return` `Ok`. So `cargo test -p engine-decode` reports
**green while decoding nothing** - measured on this branch as **11 skip
lines before FFmpeg was wired, 0 after**.

`verify.ps1` therefore does not check exit codes alone. It counts the `SKIP`
lines and fails if any appear while the `ffmpeg` feature is enabled, and it
prints `EXECUTED=n FAILED=n SKIPPED=n` either way. A green that ran nothing
is the failure mode this exists to catch.

## Known Windows gaps

Not fixed here, and not in scope for this branch:

- **`core/src/sync.rs` 1us flake (fixed).** `audio_master_correction_reanchors_clock_within_tolerance`
  and `video_master_clock_correction_is_noop` asserted a `1e-6` tolerance
  against a live `Instant` and failed under parallel load on Windows
  (observed: 103/104/104 across three runs). Same family as the
  `session_coalesces_rapid_seeks` flake already admitted in `docs/02`
  known debt. Now pinned with 5 ms bands. `verify.ps1` still surfaces the
  pass/fail counts so a regression cannot hide inside a green tick.
- **No VAAPI.** `format_coverage` logs `Failed setup for format vaapi` and
  falls back to software decode. The tests pass, and the Tier-2
  software-fallback path is genuinely exercised - but it is not hardware
  coverage.
- **`interop` Windows import rows are still `NotBuilt` stubs.** `gpu-d3d`
  device creation is real (shared `VIDEO_SUPPORT|BGRA_SUPPORT` device
  behind the `d3d11` feature). The D3D11VA import/converter rows are
  Phase-4 work (Tracks B/C) and are not part of provisioning.
- **`../mpv` reference clone.** `scripts/setup-mpv.sh` is Linux-only and
  there is no Windows equivalent here. The mpv reference tree is only
  needed for porting new tests, not to build.