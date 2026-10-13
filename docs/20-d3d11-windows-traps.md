# Windows / D3D11 traps — measured, not assumed

Every item here is something that **cost real time on this branch** and that
another agent will otherwise hit again. Each entry is: what was assumed →
what is actually true → how it was measured → where the fixed code lives.

Rule this doc exists to enforce: **on Windows, do not write COM or D3D code
from memory or from headers.** Measure it with a throwaway probe, record the
observation in a comment, delete the probe. Five of the eleven D3D/DXGI
"facts" below were wrong before they were measured, and two of those wrong
facts caused silent test failures rather than compile errors.

Cites are `file:line` in this worktree unless marked otherwise. mpv cites are
against `../mpv` at `c3ac7f3`.

---

## Part 1 — The five wrong assumptions, and what the truth is

### 1.1 `SetMultithreadProtected` returns the PREVIOUS state, not success

**Assumed:** returns TRUE if the request succeeded.
**Truth:** returns the protection state *before* the call.

Measured on this box, 2026-10-11, WARP, via a throwaway
`D3D11CreateDevice` probe:

```
Set(TRUE)   -> FALSE    (default was unprotected)
Set(FALSE)  -> TRUE     (previous was the TRUE just set)
Set(TRUE)   -> FALSE    (previous was the FALSE just set)
```

**Cost:** the first draft of 1a' read `!ok.as_bool()` as "the call refused"
and rejected *every healthy device*. 8 of 11 tests went red, including every
create path that had passed before the change. Nothing about it looked like a
capability failure — it looked like "WARP is unavailable".

**Fixed at** `gpu-d3d/src/device.rs:466-519`. The return value is bound to
`_previous` and ignored, with the reasoning in the doc comment so it does not
get "fixed" back. Once the QI in `reject_singlethreaded` has succeeded, the
call has no failure mode.

### 1.2 `QueryInterface(ID3D11DeviceContext)` fails on a live device

**Assumed:** you get the immediate context by casting the device.
**Truth:** QI for `IID_ID3D11DeviceContext` returns `E_NOINTERFACE`
(0x80004002) on a WARP device — *while QI for `IUnknown` on the same object
succeeds*. The IID is not wrong: `d3d11.h:15193` defines exactly
`0xc0bfa96c,e089,44fb,8e,af,26,f8,79,61,90,da` and windows-rs 0.62 emits the
same GUID. D3D11 just does not serve that QI.

**Do not** "fix" this by changing the IID. Use
`ID3D11Device::GetImmediateContext` — a real windows-rs binding, and it
returns an owned reference (the context is a per-device singleton, so
AddRef-ing onto it and releasing exactly ours on drop is correct).

**Fixed at** `gpu-d3d/src/device.rs:156`, rationale recorded at `:140-155`.

### 1.3 `Interface::from_raw` is OWNED — it does not AddRef

**Assumed:** `from_raw` adopts a borrowed pointer.
**Truth:** it produces an owned handle that **Releases on drop without ever
AddRef-ing**. So `from_raw(...) + clone() + drop` nets **−1** against the
caller and leaves their refcount short by one.

**Symptom when it bit:** the caller's *later* drop faulted with
`STATUS_ACCESS_VIOLATION`, several lines away from the actual mistake. The
leak looked balanced.

**Correct pattern:** `from_raw_borrowed(&ptr)` (borrows, no Drop, no
refcount change) then `.clone()` (AddRefs exactly once). That one clone is
the only reference released.

**Fixed at** `gpu-d3d/src/device.rs:426` (`adopt_device`), pinned by
`drop_wrapped_device_leaves_caller_ref_alive`
(`gpu-d3d/src/device_tests.rs:100`).

### 1.4 A `SINGLETHREADED` device does not implement `ID3D11Multithread` at all

**Assumed:** single-threading would show up as some behavioural probe
(`Enter` not serialising, or the lock reporting itself unprotected).
**Truth:** `QueryInterface` for `ID3D11Multithread` returns `E_NOINTERFACE`
(0x80004002) on a device created with
`D3D11_CREATE_DEVICE_SINGLETHREADED`. Measured on WARP, same probe.

`ID3D11Device` exposes **no creation-flag getter**, so this QI failure is the
only observable signal — and it is a clean one rather than an inference.

**Fixed at** `gpu-d3d/src/device.rs:541`, pinned by
`wrap_rejects_singlethreaded_device`
(`gpu-d3d/src/device_tests.rs:283`).

### 1.5 `D3D11_FORMAT_SUPPORT_SHADER_RESOURCE` does not exist

**Assumed:** an SRV-usable format reports `SHADER_RESOURCE`.
**Truth:** there is no such constant. The flag that means "usable as an SRV"
is **`D3D11_FORMAT_SUPPORT_SHADER_SAMPLE`** (0x200).

Related type facts in the same area, all verified against windows-rs 0.62.2:

| Fact | Reality |
|---|---|
| `CheckFormatSupport` return type | plain `u32` |
| the `D3D11_FORMAT_SUPPORT_*` constants | `D3D11_FORMAT_SUPPORT(i32)` — needs `as u32` to combine |
| `D3D_FEATURE_LEVEL` derives | `PartialEq` but **not** `Ord` — compare `.0` |
| feature-level encoding | monotonic: `10_0`=0xA000, `10_1`=0xA100, `11_0`=0xB000 |

**Fixed at** `gpu-d3d/src/device.rs:566` (`check_formats`).

---

## Part 2 — windows-rs 0.62.2 signatures that differ from expectation

Verified in
`~/.cargo/registry/src/index.crates.io-*/windows-0.62.2/src/Windows/Win32/`.

- **`D3D11CreateDevice`, not `CreateDXGIDevice`.** Args: adapter is `Option<&IDXGIAdapter>`;
  `software` is a bare `HMODULE` (**not** `Option`) so a null is
  `HMODULE(std::ptr::null_mut())`; feature levels are `Option<&[D3D_FEATURE_LEVEL]>`;
  out-params are `Option<&mut Option<ID3D11Device>>`.
- **`from_raw_borrowed` is `unsafe`; `cast` and `clone` are not.** Putting an
  `unsafe` block around `cast`/`clone` produces an `unnecessary_unsafe_block`
  warning; removing it from `from_raw_borrowed` is a hard `E0133`.
- **`as_raw()` is a trait method** — it needs `use windows::core::Interface as _;`
  in scope, but only where you call it. Importing it once at module top and
  using it inside a `#[cfg(feature = "d3d11")]` impl gives a warning in the
  stub build.
- **`*_mut c_void` is not `Send`** — you cannot move a raw COM pointer into a
  `thread::spawn` closure without an explicit `transmute` to an integer.

### DXGI swapchain (step 1b, verified but not yet written)

- `CreateDXGIFactory2::<IDXGIFactory2>(DXGI_CREATE_FACTORY_FLAGS(0))`.
- `CreateSwapChainForHwnd(&device, HWND, &DXGI_SWAP_CHAIN_DESC1, None, None::<&IDXGIOutput>)`
  returns **`Result<IDXGISwapChain1>`** — there is no out-param.
- `Present(syncinterval, flags)` returns a **bare `HRESULT`**, not `Result`.
- `ResizeBuffers(...)` returns **`Result<()>`**.
- windows-rs has **no** `raw-window-handle` bridge — convert by hand:
  `RawWindowHandle::Win32(w) => HWND(w.hwnd)`.

---

## Part 3 — Testing traps

### 3.1 Holding a lock and then `join()` is a self-deadlock

The first `device_lock_serialises_across_threads` held the device lock on the
main thread and then called `worker.join()`. The worker blocks in `Enter`
waiting for the very guard the main thread still holds. **It hung forever
instead of failing**, and had to be killed from outside the process.

The correct shape — hold, let the other thread *attempt*, assert it has NOT
got in, then release and join:

```
hold lock
spawn worker -> set `attempting` -> Enter -> set `got_in` -> read flag -> Leave
wait (bounded) for `attempting`
sleep 250ms
assert !got_in          <-- the actual claim
release, set flag
join, assert worker saw the flag
```

**Every wait must be bounded** (`Instant::now() + Duration::from_secs(5)` +
sleep loop), so a regression *fails* rather than hangs. See
`gpu-d3d/src/device_tests.rs:169`.

### 3.2 A bogus COM pointer is UB, not an error — do not write that test

`wrap_rejects_bogus_pointer` and `wrap_rejects_mapped_garbage` both asserted
that a non-COM pointer comes back as an error. They do not: they abort with
`STATUS_ACCESS_VIOLATION`, because `from_raw` + `clone` AddRefs through the
pointer's vtable and a bogus vtable is undefined behaviour, not a returnable
failure. **A green result there would have been a false safety guarantee.**

The only case the wrapper can actually check is null. The `# Safety` contract
on `create_d3d11` is the real guard. Documented at
`gpu-d3d/src/device_tests.rs:34`.

### 3.3 Pin the *positive* side of a check, not just the error path

An empty `REQUIRED_FORMATS` slice would make `check_formats` a green test that
checks nothing. `required_formats_are_supported` asserts the list is
non-empty *and* contains both required entries, so emptying it can never turn
the test green.

### 3.4 Keep printing executed-vs-skipped

`cargo test` reporting "ok" says nothing about how many actually ran. Always
print `N passed / M failed / K skipped` separately. "Green that ran nothing"
is the failure mode this whole branch is trying to avoid.

### 3.5 A long `cargo test` may be a deadlock, not slowness

Run the test binary under a watchdog so a hang is distinguishable from a slow
build:

```powershell
$p = Start-Process cargo -ArgumentList "test","-p","engine-gpu-d3d","--features","d3d11" `
    -NoNewWindow -PassThru -RedirectStandardOutput "$env:TEMP\t.txt" -RedirectStandardError "$env:TEMP\t.err"
if ($p.WaitForExit(180000)) { "exit $($p.ExitCode)" } else { "DEADLOCK"; $p.Kill() }
```

---

## Part 4 — PowerShell on this box (every one of these bit)

All hit during this task. Windows scripts in this repo are kept **pure ASCII**.

1. **`$Args` collides with the automatic `$args` variable.** Assigning to it
   makes a parameter splat silently splat *nothing* — no error, just an empty
   argument list. Hit twice. Rename to `$Extra` / `$ArgList`.

2. **`Set-Content -Encoding utf8` writes a BOM.** Cargo's TOML parser rejects
   the file outright. Use
   `[System.IO.File]::WriteAllText($p, $t, (New-Object System.Text.UTF8Encoding($false)))`.

3. **Windows paths in TOML need *literal* strings** — `'C:\Users\...'`, not
   basic strings. Backslashes are escape characters in a basic string.

4. **PS 5.1 reads BOM-less files as ANSI**, mangling any non-ASCII. Hence
   "scripts stay ASCII".

5. **`find_raw_window_handle` / `Get-Command` return `$null` under
   StrictMode.** Guard the call site rather than dereferencing.

6. **Returned `@($code, $lines)` tuples unroll.** A caller reading element 0
   gets only the code and silently loses the output. Return a PSCustomObject.

7. **Untrusted-looking strings in an edit tool can leave literal XML in the
   file.** A malformed tool argument wrote a literal `</path>` into
   `device_tests.rs`; it surfaced as `expected type, found '/'`. If a type
   error mentions a tag, grep the file for it.

---

## Part 5 — Repo / environment facts

### 5.1 `../mpv` — two of the stub's citations are fabricated

`interop/AGENTS.md` requires row layout to be derived from `../mpv` usage, not
from headers. Running `./scripts/setup-mpv.sh` (works from Git Bash on
Windows) immediately paid off. `interop/src/windows_d3d11va_d3d.rs` claims:

| Stub claims | Reality |
|---|---|
| `video/decode/d3d11va.c` | **does not exist** — no D3D11VA decoder file in `video/decode/` |
| `video/out/d3d11/hwdec_d3d11va.c` | exists |
| `video/out/hwdec/hwdec_dxva2dxgi.c` | wrong dir — actually `video/out/d3d11/hwdec_dxva2dxgi.c` |

`docs/19` cites `hwdec_dxva2dxgi.c` **correctly** (as `video/out/d3d11/`), so
the blueprint is right and the stub is what drifted.

**The real recipe** (mpv reads the surface via the *plane mapper*, and gets
dimensions from `GetDesc` — not from the `AVFrame`):

```c
// mpv/video/out/d3d11/hwdec_d3d11va.c:249-252
ID3D11Texture2D *tex = (void *)mapper->src->planes[0];
ID3D11Texture2D_GetDesc(tex, &desc2d);
```

Step 1d should follow that pattern for width/height/`dxgi_format`.

### 5.2 Git Bash works on this box

`C:\Program Files\Git\bin\bash.exe` is present and functional (bash 5.3.15).
Use it for the repo's `scripts/*.sh` (e.g. `setup-mpv.sh`). Note that
`bash --version` via the WSL shim errors — call the Git Bash binary directly.

### 5.3 FFmpeg 8.1.2 specifics (binding facts, verified in headers)

- `ffmpeg-sys-next8.1.0` targets the 8.1 series. A 7.1 header tree still
  *compiles* (bindgen uses whatever it finds) but carries layout skew — the
  compile succeeding is not evidence the layout matches.
- **`ffmpeg-sys-next` does not bind `hwcontext_d3d11va.h`.** Declaring
  `AVD3D11VADeviceContext` locally with `*mut c_void` COM pointers is the
  intended workaround; do not patch the `-sys` crate.
- `AVFrame->data[0]` = `ID3D11Texture2D*`, `AVFrame->data[1]` = array index
  as `intptr_t` (`libavutil/pixfmt.h:326-336`).
- The array texture is **required** (`hwcontext_d3d11va.h:26-28`).
- **The `AVFrame` owns the reference** — `D3dFrame` must AddRef if it outlives
  the `HwFrame` (`hwcontext_d3d11va.h:123-140`). This is why step 1c needs a
  `Drop`.

### 5.4 This box

i5-3470 / Intel HD 2500 (Ivy Bridge GT1) / 8 GB. D3D11 feature level 11.0.
**No D3D12, no Vulkan ICD.** Driver 10.18.10.4252.

---

## Part 6 — Process rules that were violated and cost time

1. **Write code, then measure it — in that order, and measure the *return
   value*, not the absence of an error.** Four of the eleven D3D assumptions
   were only falsified by a probe that printed actual values.

2. **When a previously-green test goes red, suspect your own change first.**
   8/11 failing after an edit is a signal about the edit, not about the box.

3. **If a command hangs, it is a deadlock until proven otherwise.** Do not
   re-run it and wait.

4. **A test that cannot fail is worse than no test.** Both
   `device_lock_serialises_across_threads` (first draft) and the removed
   `wrap_rejects_bogus_pointer` were capable of hanging or of asserting
   nothing.

5. **Do not fabricate citations.** The withdrawn claim earlier in this task
   about avio's shim using wrong libplacebo symbols (`pl_render_create`,
   `pl_tex_av_frame_upload`) was false — both appear nowhere in the tree; the
   shim correctly uses `pl_renderer_create`, `pl_tex_upload`,
   `pl_upload_plane`. Root cause: the wrong names were put into the research
   prompt. Verify a cited symbol with `grep` before passing it on. This must
   not reach an issue tracker.

6. **Fixture recipes: `run.sh:45-48` is the source of truth**
   (`testsrc2=size=64x48:rate=25:duration=2 -c:v mpeg4 -g 12 -sc_threshold 0`).
   With x264's default GOP the `smoke.c` seek rows land at pts 0 instead of
   0.480.

7. **Harness test-count parity across platforms.** 472 vs 474 is
   `eof.c:197-222` taking a platform branch: Unix runs 3 CHECKs, non-Unix 1
   (3−1 = 2). Pinned in `ffi/tests/c/run.ps1`.

---

## Reproducing the measurements

Every hardware claim above was produced with a throwaway `#[test]` that
created the device, printed the observed values, and was then deleted. To
re-measure rather than trust this doc, write that probe again — do not read
the numbers back out of these comments as if they were a fresh observation.

---

## Part 7 — Crate-first workflow: read → plan → probe → code

The `windows` crate shows APIs and shapes, not semantics. Three tiers:

| Tier | What the crate gives you | What to do |
|---|---|---|
| 1 — Shape | Signatures, types, constants; compiler-enforced. Free. (Trap #5: a nonexistent constant fails to compile — the crate working as intended.) | Trust the compiler. |
| 2 — Contracts | `///` doc comments, usually accurate. (`from_raw` states ownership transfer in plain text — the over-release bug was three unread lines.) | Read every doc comment on every method you call, before writing the call. |
| 3 — Runtime semantics | Nothing. The crate is generated from headers, which don't encode them: `SetMultithreadProtected` returns `BOOL` with no word on its meaning; QI behaviour and `SINGLETHREADED` limits live in MS docs + driver behaviour. | You know nothing until a probe prints it. Write the throwaway probe first, code second, record in this doc third. |

Corollaries:

- **Verify primitives are the crate's real gift.** It can't tell you the answer,
  but it tells you what you're allowed to ask (`GetMultithreadProtected`
  exists at the same file:10909 as the silent setter). Read the neighbours of
  every method you use — the probe hook is usually one line away.
- **Feature flags gate existence, not behaviour.** `windows-rs` has 334
  `Win32_*` flags (`Win32_UI_WindowsAndMessaging` for `HWND`,
  `Win32_System_Com` where needed); a missing flag is a confusing "no method
  named X", not a clean error. Declare the needed set up front per step, and
  treat a missing-method error as "check features first".
- This workflow is mandatory for `gpu-d3d/` (`gpu-d3d/AGENTS.md`) and
  recommended everywhere a generated binding meets hardware.
