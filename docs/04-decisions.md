# Decisions Log

Recorded decisions with rationale. New entries go on top. Dates are approximate (session dates).

## 2026-10-14 — `d3d11-sw-upload` feature lights the Tier-2 arm on the box

The Tier-2 D3D11 arm needs `to_cpu_frame` (`engine-decode/ffmpeg`), but
no ffi-visible cfg distinguishes "box with sysroot" from the
sysroot-free msvc cross-check — the linux-features proxy stays off on
Windows builds, so the arm compiled out where it is needed. New
box-only feature `d3d11-sw-upload = ["engine-decode/ffmpeg"]`,
deliberately NOT implied by `d3d11` (same non-coupling rule as the
interop rows): the cross-check omits it and stays green, the box
enables `--features d3d11,d3d11-sw-upload` for Pixel-1. Widens feature
surface by one additive flag; no new externs, no default change, Linux
builds never enable it.

## 2026-10-13 — Box-validation player harness (example, not product)

`ffi/examples/d3d11_player/` (Pixel-1/2 runbook runner: winit window +
file path in, playback + present out, driven entirely through the public
C ABI) is test tooling that unblocks the "moving video on screen"
evidence `docs/18` §4 requires — Track C never named its present binary,
so the runbook was blocked. This is NOT a shipped player and changes
nothing about the NEVER fence: no CLI product, no playlist UI, no config,
no scripting, no IPC, no bindings. Allowed under the standing
per-API-embedding-examples rule (2026-10-11 direction entry), same as the
Pixel-0 `d3d11_window` harness. Windows + `d3d11`-gated (stub `main`
elsewhere); needs the Windows box with the FFmpeg 8.1 shared build, so it
is msvc-compile-checked here and run only there. No new dependencies
(winit stays dev-only, `rlib` added to `ffi` crate-types for example
linkage only — cdylib/staticlib outputs unchanged).

## 2026-10-13 — Approved: Android Phase 7, D1–D5 all (design `docs/31`)

User approved the full decision list: D1 platform adoption as Phase 7
(post-Phase-4, pre-1.0-freeze), D2 NDK toolchain + `cargo-ndk`, D3
device/emulator box procurement, D4 `ndk`/`jni` as direct deps, D5 phase
number. Constraints carried forward: FFmpeg-mediacodec decode (NDK-direct
rejected for v1 — no mpv oracle), Vulkan/`ANativeWindow` present
(Tier-1-readback-first; no GLES backend, no ANGLE — standing verdicts),
C ABI `.so` only with no Java/Kotlin surface (bindings stay NEVER-scope).
Slice 1 (decode shape, NDK-stubbed) tasked; NDK-backed code waits for the
toolchain wave that can compile it.

## 2026-10-13 — Approved: `objc2-quartz-core` for `CAMetalLayer` present

User approved the Metal wave's request: `CAMetalLayer` is not in
`objc2-metal`, so the Mac-box implementation wave vendors
`objc2-quartz-core` at implementation time. No action in this VM.

## 2026-10-13 — VDPAU: Tier-1-style arm approved (decode + readback + upload, no GL mapper)

User delegated ("include it") and coordinator rules: VDPAU lands as a
readback-first arm — FFmpeg `vdpau` device + `get_format` + download
(`av_hwframe_transfer_data` / surface-bits) into the shared
`render_software_upload` tail. This needs NO GL context and triggers
none of the GL-verdict machinery (VDPAU has no Vulkan mapper upstream;
mpv's VDPAU is GL/X11-gated). A zero-copy VDPAU→GL mapper stays OUT.
Queued behind the Android decode slice (one `decode/` owner at a time);
box proof needs VDPAU-capable (Nouveau) hardware.

## 2026-10-13 — Gate: CUDA-on-Windows hole recorded (fail-closed, no code yet)

Finding (`docs/30-hw-decode-windows.md` §6): the `Nvdec` kind claims
"Linux + Windows" but the handle variant, extraction arm, interop row,
and render arm are all Linux-gated — Windows CUDA negotiates, then fails
closed at extraction. mpv wires CUDA platform-agnostically
(`vd_lavc.c:386`, `hwdec_cuda.c` with GL/VK-only interop) and has NO
CUDA→D3D11 mapper either, so there is no upstream shape to port.

Rule: no Windows-CUDA code without NVIDIA-box evidence plus a new entry
here first. Options when it is needed: a CUDA→D3D11 mapper row (new
interop module, box-proven), or narrowing the kind to Linux-only.
Fail-closed-today stays until one of those lands with evidence.

## 2026-10-12 — License follow-ups closed, enforce-mode tail remains open

The four open checks from the 2026-10-11 license entry are done.
The LGPL source pin is recorded. The buildconf script exists with report
mode in CI. The dev-build label lives in docs/03. The embedder notice
lives in docs/27. See docs/26 Open checks outcomes. Tail: flip the CI
gate to enforce mode once the LGPL source builds.

## 2026-10-12 — D3D12 v1 is staging-upload, not native decode interop

D3D12 v1 reuses the D3D11 decode path end to end: D3D11VA decode →
D3D11 staging readback → `CpuFrame` → `CreateCommittedResource` upload
→ present. No D3D12 readback heap. No native D3D12 decode interop. No
D3D12 frame pool. This matches `docs/14` §4b ("D3D11VA→D3D12 readback
goes through the D3D11 staging texture"). A readback heap or native
interop needs its own entry with measured evidence that staging
misses a shipped target. The baseline HD2500 box has no D3D12, so v1
proof needs newer hardware or stays code-complete plus cross-compile.

## 2026-10-11 — License posture: audit findings, no relicense

Finding: dev builds link GPLv3-effective FFmpeg dynamically. The nix
ffmpeg-full 7.1.1 build carries `--enable-gpl` plus `--enable-version3`
plus `--enable-libsmbclient`. FFmpeg `LICENSE.md` makes that combination
GPLv3. `ldd` proves libx264 and libx265 ride along. No GPL code is
vendored. No distribution happens from dev builds.

Rule: distributed builds require LGPL-only FFmpeg (no `--enable-gpl`,
no `--enable-nonfree`) over dynamic link. The nix dev build is
GPL-tainted and non-distributable. A CI gate must check the linked
buildconf. See `docs/26-license-posture.md` for the per-dep table and
embedder matrix.

Open: pin the LGPL FFmpeg source, add the CI gate, label the dev build
in `docs/03`, write the embedder notice. No relicense happens without an
explicit decision entry.

## 2026-10-11 — Direction: export-all-APIs + dual-mode; scope fence holds; license question recorded

Context: a "better libmpv" review proposed a wide program (CLI player,
scripting, IPC, Tauri plugin, bindings in eight languages, DVD/Blu-ray,
sandboxed decoders). This entry adopts the compatible core and holds the
existing scope fence. No new gate was needed for the adoptions (they match
`01`/`04`); the fence cites the standing NEVERs.

Adopted (all Rust-idiomatic; ports follow Rust idioms and the
`windows-rs` patterns in `docs/20`, never C-isms):

- Every internal GPU API becomes an external render target. D3D11 and
  Vulkan exist or are in build; D3D12 and Metal follow their phases. The
  embedder owns the device. mpv exposes only OpenGL plus software; that
  gap is the reason this engine exists.
- Dual mode. Mode A: embedder owns the device and target (requirements
  query, explicit sync, color contract — `docs/22` §3). Mode B: the engine
  owns the window from a raw window handle (`present/` owns it;
  `d3d11_window.rs` is the first instance). Both modes stay covered.
- Typed API plus versioned C ABI (shipped through 0.7). Explicit handles
  and multi-instance sharing stay design goals. Fallback reasons surface
  through `WARNING` today; a machine-readable `hw-tier` prop stays
  deferred to 0.8.
- The engine stays headless: no window is needed to run it (servers,
  thumbnailing, tests). Custom-IO protocols stay read-only (S12b).
  Per-API embedding examples land with their phases.

Still out (standing NEVERs, no relitigation in code): CLI player binary,
scripting/Lua, JSON IPC socket, config files, Tauri plugin, full binding
suites, mpv.conf/Lua compat layer, DVD/Blu-ray structure, network
protocols beyond S12b, out-of-process decoder sandbox (recorded as a
post-1.0 idea only).

License: recorded as an open question, not a decision. Facts: avio is
MIT OR Apache-2.0 (workspace root). mpv is GPLv2+ by default. No GPL code
is vendored (existing rule stands). The FFmpeg build-flag audit (GPL
components in the linked FFmpeg, dynamic-linking posture, embedder
guidance) runs on `agent/license-posture` and returns a proposed entry.
No relicense happens without an explicit decision entry.

## 2026-10-10 — Gate: hooks S9 APPROVED WITH CONDITIONS (hook list + timeout + protocol)

Context: S9 was the only post-1.0 slice with no decision entry at all
(`16-libmpv-parity.md` §3d: "the slice PR writes one before code"). This entry
is that gate: it unblocks S9 design, subject to the conditions below. All mpv
lines verified 2026-10-10 against `../mpv`.

mpv evidence:

- The hook set is **load-lifecycle only**. Call sites in `loadfile.c`:
  `on_load` (`:1884`, before anything is done), `on_load_fail` (`:1896`),
  `on_preloaded` (`:1938`, after open, before track selection),
  `on_loaded` (`:1986`, after load, before playback start),
  `on_unload` (`:2109`), `on_before_start_file` (`:1795`),
  `on_after_end_file` (`:2201`). Documented in `DOCS/man/input.rst:2040-2093`.
  There are **no** seek hooks and **no** demux-read hooks upstream.
- C API: `mpv_hook_add` (`client.h:1821`), `mpv_hook_continue` (`client.h:1840`).
  Unknown names never fire but registration succeeds (`client.h:1814-1818`);
  hooks cannot be removed, only auto-removed with the handle
  (`client.h:1792-1796`); a handle destroyed mid-hook auto-continues
  (`command.c:206-217`); double/unknown-id continue is
  `MPV_ERROR_INVALID_PARAMETER` (`command.c:273-298`); there is no
  cancel/stop (`client.h:1826-1830`). Priority: lower runs first, ties in
  registration order (`client.h:1800-1808`, `command.c:compare_hook`).
- Blocking model: `process_hooks` idles the load path until every handler
  continues (`loadfile.c:1201-1212`); mpv blocks **indefinitely**.
- Property drain: pending observed-property values are flushed before the hook
  is delivered (`client.c:922-940` `hook_pending` path;
  `input.rst:2034-2039`). During `on_load`, property *sets* are legal and
  expected (stream-URL redirect, `input.rst` `on_load` section) — the
  no-ABI-calls restriction (`client.h:1741-1756`) applies to the S7 wakeup C
  callback, **not** to hook handling.

Decision: S9 is approved with this shape:

- **v1 hook points (max 3):** `on_load`, `on_preloaded`, `on_loaded`, mapped
  onto `load_path` (`ffi/src/lib.rs:1265`): `on_load` before the demux open
  (pre-`open_video_decoder`), `on_preloaded` after stream/codec probing before
  session spawn, `on_loaded` after the session is built before first play.
  Follow-ups needing **no new gate** (separate PRs, hotspot-sequenced):
  `on_load_fail` (demux retry only if the handler rewrote the path/URI),
  `on_unload` (session-shutdown path), `on_before_start_file` /
  `on_after_end_file` (around the `START_FILE` / `END_OF_FILE` pushes).
- **Blocking thread:** the thread driving `load_path` (the caller's extern
  thread) blocks on a continuation latch — never the decode/render threads.
  Emit `HOOK` with `(name, continuation id, hook_add reply_userdata)`, wait,
  resume. Flush pending property-change events **before** emitting `HOOK`.
- **Timeout: 5 s, then auto-continue + `WARNING`.** mpv blocks indefinitely;
  we do not (a dead embedder must not wedge a load forever). 5 s is far above
  normal sub-second continue latency and below the 30 s `ENTRY_TIMEOUT`
  harness bound (`ffi/tests/c/playlist.c:26`); the soak test
  (registered-never-continued ⇒ bounded stall, no deadlock) pins the value.
  (Correction to `16` Q4's phrasing: the harness polls at 0.05/0.25 s — 5 s
  is its own bound justified by liveness, not a copy of a harness idiom.)
- **Continue semantics:** `engine_hook_continue(id)` resumes exactly once;
  double/unknown-id/wrong-ctx ⇒ error; no cancel. `engine_hook_add(
  reply_userdata, name, priority)` mirrors the priority/ordering rules above.

Consequences — code agents MUST: push `HOOK` through the S7 enable mask (born
gated, default ON); extend `engine_event_to_node` to the new variant (S5 rule:
every event is node-serialisable); implement continue as id-lookup + unblock
only, holding no lock the hook-point wait needs (plan-11 Step 6½ rule:
externs delegate to internals, never re-enter externs — S3 precedent).
Code agents MUST NOT: block decode/render threads on a hook; invent
seek/demux-read/other non-upstream hook points (bind-don't-roll); mirror
mpv's indefinite block; call `engine_hook_add`/`engine_hook_continue` from
inside the S7 wakeup C callback.

## 2026-10-10 — Gate: async family S10 APPROVED WITH CONDITIONS (wake-slot dispatch, no new threads)

Context: `16` Q3 asked whether async replies can fit the one-threading-model
rule (`playback.rs` owns all threads; no background notify thread — plan-15
§4a precedent). This entry answers yes and unblocks S10, with conditions. mpv
lines verified 2026-10-10 against `../mpv`.

mpv evidence:

- Async = validate + reserve + enqueue + reply-as-event: `run_async`
  (`client.c:1074-1084`) reserves a reply slot (`reserve_reply`,
  `client.c:704-712` — fails `MPV_ERROR_EVENT_QUEUE_FULL` when full/choked)
  then `mp_dispatch_enqueue`s the work onto the core thread. Our core thread
  is not an API-serving thread (decode/render only; loads run on the caller
  thread), so the enqueue target differs — see decision.
- Abort is command-only: `mpv_abort_async_command` filters on
  `MPV_EVENT_COMMAND_REPLY` (`client.c:1253-1255`); property asyncs register
  no abort entries, so aborting them is a silent no-op. Abort is itself
  asynchronous: in-flight work runs to completion, the reply is suppressed
  (`client.h:1019-1045`); effective only between issue-return and reply
  (`client.h:1038-1042` race note — quote it in the extern docs).
- No ordering: "asynchronous calls may be reordered arbitrarily"
  (`client.h:127-129`); order needs explicit reply-waiting.
- Reply shapes (`client.h:1595-1617` data table + `mpv_event_command`
  `client.h:1574-1586`): `COMMAND_REPLY` carries a result node,
  `GET_PROPERTY_REPLY` carries `mpv_event_property`, `SET_PROPERTY_REPLY`
  carries nothing (absent from the table ⇒ NULL); `error` carries status
  (`client.h:1589-1594`). `reply_userdata` echoes the request value; 0 is
  legal but non-replies also carry 0, so consumers must check the event id
  first (`client.h:117-125`).
- `mpv_wait_async_requests` drains pending replies without emptying the queue
  (`client.c:392-397`) — the headless test seam.

Decision: the Q3 wake-slot dispatch candidate is **approved**:

- `engine_command_async` / `_node_async` / `set_property_async` /
  `get_property_async` validate + reserve a reply slot immediately (fail
  closed with the queue-full code when choked — `client.h:1697` precedent),
  enqueue onto a pending-request table keyed by `reply_userdata`
  (new `core/src/async_req.rs`, parallel-safe), and the work executes
  **synchronously inside the next `engine_wait_event` pump on the waiting
  thread**, posting the reply event and firing the S7 wake slot. Divergence
  from mpv (core-thread-concurrent dispatch) is documented on the externs:
  dispatch is synchronous-in-wait. **No new threads, ever.**
- Sync externs stay the fast path; async is a wrapper that posts a reply
  event, never a second implementation of the operation (S10 slice design
  stands). `engine_wait_async_requests` pumps synchronously without emptying
  the queue. `engine_abort_async_command(id)` mirrors upstream exactly:
  pending command ops marked cancelled, in-flight runs to completion with the
  reply suppressed, property/async-unknown ids are silent no-ops.

Consequences — code agents MUST: reserve-before-enqueue; route replies
through `EventBus` under the S7 mask (reply events born gated, default ON);
keep the `reply_userdata = 0` caveat in user docs. Code agents MUST NOT:
spawn threads for dispatch; reimplement operation logic in the async path;
destroy or interrupt in-flight work on abort; promise any completion order.

## 2026-10-10 — Gate: log subscription S12a APPROVED WITH CONDITIONS (levels, bound, default-off)

Context: the 2026-10 async entry kept `LOG_MESSAGE` out ("tracing internally,
`WARNING`/`ERROR` + `last_error` cover the embedder-visible subset") pending
consumer-proved need. That need is now stipulated for post-1.0 embedder
debuggability (a library without a log tap leaves hosts blind to demux/
filter warnings `last_error` never surfaces). This entry sets the terms so
S12a needs no further design. mpv lines verified 2026-10-10.

mpv evidence:

- Wire vocabulary (`client.h:1680-1683`): `no fatal error warn info v debug
  trace`, default `no` (off), plus `terminal-default`; unknown string ⇒
  `MPV_ERROR_INVALID_PARAMETER` (`client.c:1871-1889`). Backing tables
  `mp_log_levels` / `mp_mpv_log_levels` (`msg.c:1198-1221`); `status`/`stats`
  map to numeric 0, never emitted. Numeric ids
  `NONE/FATAL/ERROR/WARN/INFO/V/DEBUG/TRACE` (`client.h:1459-1474`).
- Bounded buffer with level-dependent sizing: 1000 entries, 10000 when the
  level is `V` or noisier (`client.c:1894-1897`); delivery through the same
  bounded per-client queue with the `choked` overflow protocol
  (`client.c:141`, `:718-747`, `:916-919`). Overflow re-tags the prefix as
  `"overflow"` with an informative text (`client.h:1442-1445`).
- Payload shape: single line + trailing newline, `prefix`/`level`/`text` +
  numeric level (`client.h:1447-1456`, `client.c:1911-1934`).

Decision: S12a approved with:

- **Levels:** same wire strings (minus `terminal-default` — we have no
  terminal/options layer; requesting it ⇒ invalid-parameter). `tracing`
  mapping, documented on the extern: `fatal`/`error`→ERROR, `warn`→WARN,
  `info`→INFO, `v`/`debug`→DEBUG, `trace`→TRACE. Default `no` (off); today's
  `WARNING`/`ERROR` + `last_error` coverage is unchanged, and enabling the
  stream never re-routes internal logging — it only adds the event tap.
- **Bound + overflow:** bounded log channel sized per the 1000/10000
  precedent; overflow drops and surfaces through the **existing** `EventBus`
  overflow flag + single `QUEUE_OVERFLOW` (`core/src/event.rs:203-204`) — no
  second overflow mechanism. Overflow marker reuses prefix `"overflow"`.
  Level filter applies at **push** time (S7 mask precedent).
- **Performance note (binding):** the bridge push is `try_send`-only —
  render/decode threads never block on a full log buffer. Verbose levels on
  hot paths can choke the bus and fail async reservations with queue-full
  (`client.h:287-294`, `:1697`); user docs must say: enable `debug`/`trace`
  only while draining.

Consequences — code agents MUST: filter at push; payload = owned
`prefix`/`level`/`text` strings under the `engine_free` contract; keep the
bridge off the decode/render hot-path locks. Code agents MUST NOT: change
`tracing` routing when disabled; emit multi-line payloads; log URLs with
credentials (see S12b entry); block any producer on the log channel.

## 2026-10-10 — Gate: custom stream protocols S12b APPROVED WITH CONDITIONS (read-only registry, contracts)

Context: `mpv_stream_cb_add_ro` (`stream_cb.h:233`) is the last extensibility
frontier (`16` §1e) — it touches the demux hot path, so it waits until the
S5–S10 alloc discipline is proven. This entry approves the shape and states
the thread-safety contract the future FFI agent inherits. Header lines
verified 2026-10-10 against `../mpv/include/mpv/stream_cb.h`.

mpv evidence:

- Callback table `mpv_stream_cb_info` (`:158-180`): `read_fn` + `close_fn`
  mandatory; `seek_fn` / `size_fn` / `cancel_fn` (since API 1.106) optional
  with defined absent-behaviour (seek/size ⇒ `UNSUPPORTED`). `read` has
  blocking-`read(2)` semantics, short reads allowed, 0 = EOF (`:96-111`).
- `open_fn` fills the info struct during the call only (`:196-214`); duplicate
  protocol ⇒ `MPV_ERROR_INVALID_PARAMETER` (`:225-231`); read-only only
  (`:216-218`).
- Lifetime: stream valid until **we** call close; the consumer cannot close
  directly; a dead backing store means error-returns until we give up
  (lifetime section, `:53-71`). Protocols outlive the registering handle,
  dying with the core (`:73-95` — ours: dying with the `EngineCtx` destroy).
- Re-entrancy: callbacks **must not invoke libmpv APIs** (deadlock) except
  across different instances (`:38-45`) — with our single-ctx model the
  exception cannot occur, so the prohibition is flat. `cancel_fn` runs on a
  separate thread and must not block (`:166-179`). A seek-to-0 probe after
  open tests seekability (`:114-128`) — the demux agent must issue it.

Decision: S12b approved with:

- **Registry scope:** a read-only protocol table owned by `decode/` mapping
  scheme → `(user_data, open_fn)`; per-open cookie + callback set exactly
  like `mpv_stream_cb_info`. **No network code in-tree** — transports live
  in FFmpeg lavf or the consumer's callbacks; our code is AVIO-style glue
  (open/read/seek/size/close/cancel) plus the registry. No scheme allow-list:
  open registration, but any scheme colliding with built-in handling
  (`file`, FFmpeg-native `http(s)`, …) is rejected with invalid-parameter
  (duplicate rule, `:225-231`); the consumer owns its scheme namespace.
- **Thread-safety contract (binding on the FFI agent):** callbacks run on the
  decode thread; they must not call any `engine_*` function (flat, no
  cross-instance exception); `cancel_fn` must be non-blocking and callable
  from any thread; cookie lifetime ends at our `close_fn` call — refcount or
  cancellation semantics per the header's guidance if the provider can
  outlive its resources.
- **Security notes (binding):** never log full URLs — any error/`last_error`
  text redacts to scheme+host (no userinfo/query credentials); document that
  custom schemes receive no sandboxing from us (a malicious `open_fn` runs
  with host privileges — the embedder vets providers).

Consequences — code agents MUST: keep the table read-only-shaped (no write
callbacks — upstream `ro` only); issue the seek-to-0 probe; route the opened
stream through the normal demux path so EOF/seek semantics stay mpv-faithful.
Code agents MUST NOT: add socket/TLS/HTTP code to the tree; accept colliding
schemes; call back into the ABI from any stream callback; log raw URLs.

## 2026-10-10 — Scope fence: what the S9/S10/S12 gates do NOT reopen (S11, plugins, config)

These gates approve three parity slices. They change nothing about NEVER-scope;
code agents must not read approval as creep:

- **S11 render parity stays hardware-gated and DIVERGED.** No `mpv_render_*`
  analogs, no render-param knobs, until all four `16` §S11 conditions hold
  (real-GPU Tier-0/1 execution, demonstrated FBO-model need, validation-layers
  + profiler evidence, retiring decision entry). Software-target inputs may
  arrive as a Tier-3 input struct only, never named `mpv_render_*`.
- **`open_cplugin` stays NEVER.** The plugin entry (`mpv_open_cplugin`,
  `scripting.c:308-309` `MPV_DLOPEN_FN` via `dlsym`) exists to load scripting
  plugins — inside the scripting/IPC NEVER cut (2026-08 product-shape +
  2026-10 correction entries). No `dlopen` host in-tree.
- **`load_config_file` (`client.h:602`) and `set_option*` (rows 16–17) stay
  NEVER** under the same entries; their reopen hooks (prove an embedder need
  explicit args cannot carry) are unmet by anything here.
- **Multi-client (`create_client`/`create_weak_client`, `client.h:568/582`),
  `CLIENT_MESSAGE`, deprecated `IDLE`/`TICK`:** unchanged — §3a/3b closed,
  §3c closed without a reopen hook. A second `EngineCtx` remains the answer
  to "two players in one process".

## 2026-10 — Bind, don't hand-roll: scope of the reuse rule (+ test-against policy)

Affirmed (verified 2026-10: every reuse binding is both declared AND used —
`ash` in `gpu-vulkan/src/{device,frame,swapchain}.rs` + `present/src/presenter.rs`
+ `interop/src/linux_vaapi_vulkan.rs`, `windows`/`objc2-metal` behind their
feature gates, `gpu_allocator::vulkan::Allocator` owned by `VulkanDevice`,
`raw-window-handle` throughout `present/`, FFmpeg behind `decode`,
`cpal`/`rubato` behind `cpal-output`; FFmpeg build confirmed with
`--enable-libdav1d`, so Tier-2 AV1 needs no direct dep). The rule, stated
precisely so agents stop at the right line:

- **Banned:** hand-written GPU algorithms — tone mapping, color science,
  texture-sharing protocols, memory allocators, window-system bindings,
  codec internals. If a mature crate/C-lib owns it, depend on it.
- **Required hand-work (the actual product):** the *sequences and
  orchestration* no library provides — per-pair import steps (export surface →
  image with modifiers → plane binding → sync), present blit loops, clock/
  threading/sync state machines, and the C ABI design itself. A binding
  existing never means integrated: `gpu-allocator` is wired yet frame-pool
  reuse (Step 2C) is still NOT STARTED — crates don't do the work for us.
- **Glue exception:** thin hand-written bridges where bindgen is fragile
  (`render/src/engine_placebo_shim.c` builds `pl_*` structs in C) are *using*
  the library, not reimplementing it. Same allowance for future libass glue.
- **Test-against policy (new):** bindings are proven only against real
  implementations — validation layers ON for every debug GPU run (wired at
  Phase-1 hardware time, not here), lavapipe/SwiftShader as the CI
  software-Vulkan floor (Step 3), and zero-copy claimed only with profiler
  evidence (`05-next-steps.md` Steps 3–4 verification updated accordingly).
  Correctness comes from usage patterns validated against `../mpv`
  (`vo_gpu_next.c`, `hwdec/*`), never from a binding's existence.

## 2026-10 — libmpv diff: two unbucketed items (per-symbol audit vs `../mpv`)

A per-symbol audit of our 22-function ABI 0.4 against libmpv's 45 `client.h`
functions found two items with no roadmap bucket:

- **Async request/reply plumbing** (`mpv_command_async`, `mpv_set/get_property_async`,
  `mpv_abort_async_command`, `mpv_wait_async_requests`, reply events
  `MPV_EVENT_COMMAND_REPLY`/`GET_PROPERTY_REPLY`/`SET_PROPERTY_REPLY`) →
  **post-1.0 decision, not 0.5–0.9.** Our event bus is synchronous push by
  design (`04-decisions.md` threading entry); async-over-C adds a request-table
  + cancellation + reply-routing layer the 0.x ABI does not need. Revisit only
  if a consumer proves sync dispatch insufficient.
- **`mpv_del_property`** → **fold into ABI 0.5** (one-line addition to plan 11's
  setter table: unknown/writable-name handling already exists; deletion is only
  meaningful once set exists). Proposed, not yet in `11-next-feature-plan.md`.
- Adjacent: log-message subscription (`MPV_EVENT_LOG_MESSAGE`) stays out —
  `tracing` internally, `WARNING`/`ERROR` + `engine_last_error` cover the
  embedder-visible subset (post-1.0 call if a log stream is ever wanted).

## 2026-10 — Correction: scripting/IPC/config ship *inside* libmpv (survey of `../mpv` @ 0.41)

Ground-truth survey (634 C/H/M/Swift files, ~232.6k lines — supersedes the
older 606/221k count): `meson.build` compiles `input/` (incl. IPC), `player/`
scripting (`lua.c`/`javascript.c`), `osdep/terminal-*`, and config parsing
**into the `libmpv` shared library**; the `mpv` binary is effectively just
`main()`. So the 2026-08 product-shape rationale ("an embedding host never gets
those from libmpv anyway") is factually wrong: a host *can* drive scripting,
client messages, and config files through `client.h` (`mpv_load_config_file`,
`MPV_EVENT_CLIENT_MESSAGE`, script-message commands).

What stands unchanged is the **scope decision itself**: we will not offer
scripting/IPC/config/terminal APIs (no `mpv_load_config_file`,
`mpv_create_client`, `MPV_EVENT_CLIENT_MESSAGE` analogs) — now justified as a
deliberate product cut (embeddable library, consumer owns the frontend), not as
a technical impossibility. Same for the full option layer (`mpv_set_option*`),
multi-client handles, OSD, and explicit hwdec selection.

Coverage snapshot from the per-symbol audit (ABI 0.4 vs libmpv client API 2.5):
**6/45 functions** (8 counting partials), **5/19 events** (mpv IDs have gaps —
do not map to a dense enum), **~4/21 error codes**, **0/10 formats** (everything
is `double` until 0.6), **0/8 render.h symbols** (FBO model replaced by
texture-grab). Property surface for parity: ~170 `command.c` table entries from
160 `mp_property_*` handlers; 87 commands in `mp_cmds[]`. Our roadmap (0.5→0.9)
covers the playback core of that; the rest is NEVER-scope above.

## 2026-10 — Ecosystem fit: what we adopt, reject, or defer (Tier ladder + no-wgpu + cpal interim)

Full per-layer mapping was worked out against the crates.io/C ecosystem (FFmpeg,
wgpu, libplacebo, VideoToolbox/MediaFoundation/VA-API bindings, cpal, libass,
streaming libs) and the real `../mpv` checkout. Rules below are binding; proposing
otherwise means reopening this entry with new evidence.

- **Runs-anywhere = Tier ladder, not "HW decode everywhere".** HW decode is
  per-silicon-per-codec (old iGPUs are H.264-only; Vulkan Video needs modern
  drivers), so Tier 0 can never cover "any device". The guarantee is playback
  anywhere: Tier 0 HW→zero-copy (Phases 1–4) → Tier 1 HW→readback→upload
  (fallback arm in each `interop/` row — design pending, headless-doable, highest
  robustness-per-effort) → Tier 2 SW decode→upload (`HwFrame::Software` path,
  half-built, never executed) → Tier 3 CPU present (`softbuffer`, last resort).
  Per-codec runtime probing selects the tier (study `mediadecode-ffmpeg`'s probe
  order). Tier 2, not Tier 0, is the "any device" answer.
- **wgpu rejected as core renderer.** It is a lowest-common-denominator layer
  (violates `01-master-plan.md` principle #2), breaks Tier 0 (HAL-only import,
  external textures DX12+Metal-only, fast API churn, no D3D11 backend — and our
  Windows target is D3D11/FL 11.0), and yields `wgpu::Texture` where our
  compositor contract needs native handles. Narrow Tier-3 evaluation only, and
  even there `softbuffer` is the default candidate. Same verdict for `naga`
  (wgpu-only), `glow`/`glutin`/`ANGLE` (no raw-GL path), `Geyser` (not ready).
  `surfman` skipped (context manager, not renderer; surfaces come from
  `raw-window-handle`).
- **libplacebo stays (v1); WGSL rewrite stays v2.** The "no Rust story" claim is
  false for us: `render/src/engine_placebo_shim.c` + `render/src/ffi.rs` +
  `render/src/pipeline.rs` is the committed pattern and tracks v7. `librashader`
  rejected for the engine (consumer-side FX).
- **Decode backbone stays `ffmpeg-sys-next`.** Rejected: `ffmpeg-next` 9
  (maintenance-only), `rsmpeg` (revisit on FFmpeg-major need only), direct
  codec crates (`openh264`/`libde265`/`vpx-rs` — FFmpeg covers them),
  pure-Rust H.264 (not production), GStreamer (heavier, placeholder Vulkan),
  libmpv/VLC wrappers (wrapping mpv contradicts the project). dav1d comes via
  the FFmpeg build, not direct. Study list: `cros-codecs` (post-1.0 native Linux
  path), `vk-video` (H.264-only today), `symphonia` (pure-Rust audio path).
- **Native HW APIs at their phases:** `objc2-video-toolbox`/`core-video`
  (Phase 3), `windows` Media Foundation/D3D11 (Phase 4; expect AV1→SW routing
  and D3D11↔DX12 sync pain per prior art), QSV/AMF/CUDA stay via FFmpeg.
- **Audio interim: `cpal` + `rubato` first, native backends after.** `08-audio-
  design.md` stays the target (PipeWire/WASAPI/AUHAL), but today we ship
  silence (`NullBackend`). `cpal` buys audible audio on all three OSes fast;
  `rubato` covers device-rate resampling (mandatory). `rodio`/`kira` rejected
  (we own the trait); direct Opus deferred.
- **Subtitles: libass stays; `rassa` rejected for now** (too new, fansub-corpus
  risk); `cosmic-text` rejected for the engine (UI text is consumer-side).
- **Windowing: `winit` as dev-dependency only** (harnesses/examples); the library
  takes `raw-window-handle` surfaces. Streaming/adaptive (DASH/HLS/RTSP/WebRTC)
  is post-1.0, not 0.5–1.0.

## 2026-08 — Audio decode + A/V sync core + format coverage + subtitle doc + CI (Step 2G-4/5/6)

- **`AudioFrame` carries raw `AVSampleFormat` as an `i32`, and the backend layer maps it — not the decode layer.** `AudioFrame.sample_fmt` keeps the FFmpeg enum value so `engine-decode` stays a thin wrapper; `audio/`'s `SampleFormat` enum (`#[repr(i32)]`, values = `AV_SAMPLE_FMT_*`) owns the `bytes_per_sample`/`is_planar` mapping for negotiation. The decode crate's `bytes_per_sample()` helper keeps a non-ffmpeg fallback table so the crate compiles without the `ffmpeg` feature.
- **A/V sync lives in `engine-core` and is backend-agnostic by design.** `core` must not depend on `decode`/`audio` (audio depends on both), so `PtsQueue<T>`/`AudioSync`/`AvSync` deal in PTS integers + seconds + a `TimedChunk` trait; `engine-decode` implements `TimedChunk for AudioFrame` (legal: decode already depends on core). The ffi layer wires `PtsQueue<AudioFrame>` → `AudioBackend` concretely. `playing_audio_pts = written PTS − sink delay` (mpv `ao->pts − ao_get_delay`), correction re-anchors the clock only when audio is master and `|desync| > 40 ms`.
- **AAC overshoot is expected, not a bug.** AAC encodes 1024-sample frames, so 1 s@44.1 kHz yields ~45056 samples (44 × 1024); decode tests must tolerate the padding rather than assert exact 44100.
- **Feature-gate integration tests that decode real media.** `audio/`'s `av_sync_roundtrip` test is `required-features = ["ffmpeg"]` so `cargo test --workspace --no-default-features` stays pure-Rust (the `ffmpeg_available()` CLI check alone is insufficient — a present CLI + absent feature panics on `NotBuilt`).
- **CI deletes the VM-only `.cargo/config.toml` in jobs that need native deps.** Its Nix-store `LIBCLANG_PATH`/`PKG_CONFIG_PATH_FOR_TARGET` pins are `force = true`, so ambient env cannot override them; the workflow removes the file and locates libclang dynamically instead of fighting the pin with `--config`. The feature-matrix job is best-effort (`continue-on-error`) because native-feature configs are runner-dependent (see `03-environment.md`).
- **xtask expects CWD = workspace root** (it uses `current_dir()` as the workspace root for `cbindgen.toml`/`ffi/`). CI runs `cargo run -p xtask -- check-header` from the repo root.

## 2026-08 — Property observe (Step 2G-1) + seek/pacing deadlock fix + `thread_model.rs` removed

- **Observe = per-observer registry keyed by id, flushed per tick; getters and observers share one `value_for`.** `engine_observe_property(ctx, id, name)` registers `(PropertyKind, last_value)` in `core::property::PropertyRegistry`; a pump flushes changed values onto the event bus (bit-wise `to_bits` change detection, `f64::NAN` forces the initial event — mpv sends the current value on observe). Getters and observers both call `engine_core::value_for`, so a polled and an observed value can never disagree. `engine_unobserve_property(ctx, id)` removes one; id `0` removes all (mpv `mpv_unobserve_property`, `client.c:1576-1594`). Events already queued before unobserve are **not** withdrawn — exactly like mpv, which only unregisters the observer.
- **The `EngineEventData` union payload must be a single packed struct, not separate members.** The first version used separate `property_id`/`property_kind`/`property_value` fields; because they are union members they all live at offset 0 and overwrite each other. The payload is now one `PropertyChangedData` struct member.
- **A seek freezes the clock, so the render thread must not pace pre-seek frames past the target.** `engine_seek` pauses the clock at the target (mpv reports `last_seek_pts`); the decode thread races up to `CAP` frames ahead, so a pre-seek frame can carry a PTS beyond the target and `pace_frame` would sleep against the frozen clock forever — never reaching the blocking `SeekFlush` send (`do_seek`), deadlocking the seek (observed deterministically for seeks issued ≥ ~250 ms in). Fixed with a shared `seek_in_flight` atomic: `engine_seek` arms it, `pace_frame` returns immediately while armed (pre-seek frames are discarded, not presented), `handle_seek_flush` clears it, and `do_seek`'s error path releases it. Pre-seek output is still discarded by `handle_seek_flush`'s `output.clear_and_drop()`, so no stale frame is ever presented.

## 2026-08 — Product shape = libmpv-style library; the player frontend is out of scope

From the full-source analysis of `../mpv/` (606 files, ~221k lines; surveys of `video/`, `filters/`, `player/`, `demux/`-adjacent plumbing, the public API in `include/mpv/*.h`, options/input/threading):

- **Where the "mpv vs libmpv" line actually is:** there is **no** split in the playback engine. `mpv` (the binary) and `libmpv` (the library) share the *identical* core — `MPContext` + `playloop.c` + demux/decode/filters/VO/AO + `command.c` (`player/`). The separation is only the layer attached around that shared core:
  - **mpv binary** = shared core + a *frontend*: terminal UI, keybindings (`input/`), config-file loading (frontend half of `options/`), lua/js scripting, JSON IPC server.
  - **libmpv** = shared core + the *public C API* instead of that frontend: `player/client.c` (implements `client.h`) and `video/out/libmpv/render.c` (implements `render.h`). The embedder drives the same core via `mpv_command`/`mpv_wait_event`/render API; no auto-play, no terminal.
- **Decision: this project is libmpv-only.** Our `engine.h` is the analog of libmpv's `client.h` + `render.h`; our `core/` + `ffi/` map to the shared core + the client-API layer. Everything from mpv's *app* side — input keybindings, terminal, config-file auto-loading, JSON IPC, scripting — is **permanently out of scope**, not "later". Embedding hosts get none of that from libmpv anyway; they drive via the API.
- **Frontends/UI are the consumer's job.** An mpv-like UI or frontend (CLI player, GUI, web player) is a *product someone else builds on top of our library*, exactly as apps are built on top of libmpv today. We ship the embeddable library usable in various places; we do not ship a player application. Consumers bind `engine.h` and bring their own presentation/compositor/UI.
- **Consequences for the gap list:** `input/`, the config-frontend half of `options/`, and the scripting dirs are removed from the traceability matrix (`docs/09-master-plan-status.md`). What remains of "the libmpv layer" on our side is completing the `client.h` contract in `ffi/` (property observe → set/get property → command-as-node → wakeup callbacks → hooks) plus the render-API contract (our `engine_acquire_frame` texture-grab model vs mpv's render-into-your-FBO callback model).

## 2026-08 — Master-plan §8 open decisions ratified

These close out the remaining "don't defer these" decisions from `01-master-plan.md` §8. Full traceability: `docs/09-master-plan-status.md`.

- **Subtitle rendering = libass via FFI.** Same rationale as libplacebo: text shaping/rendering is correctness-heavy existing work, not differentiation (`01-master-plan.md` §9). Lifecycle: an `ass_library` + `ass_renderer` owned by the **render thread** (like the libplacebo pipeline), fed PTS-tagged subtitle events decoded alongside video, rendered to a BGRA overlay composited with the output texture. ABI sketch (future, Phase 5): `engine_set_subtitles(ctx, path)`, `engine_subtitles_enabled(ctx, bool)`, and the existing event bus carries `ENGINE_EVENT_SUBTITLE_TRACK_*` changes. Full design doc pending (`docs/10-subtitle-design.md`).
- **`engine_wait_event` threading model = blocking-wait-with-timeout over a bounded typed channel, no injected callbacks.** A consumer may block on `wait(timeout)` or poll via `try_recv`; producers push non-blocking and overflow surfaces as `ENGINE_EVENT_QUEUE_OVERFLOW`. This mirrors mpv's `mpv_wait_event` (a poll on a wakeup pipe) and keeps the Rust-side UI integration natural (async-channel compatible) without exposing any callback-based API across the C boundary.
- **Error handling convention = return codes (negative = error) + `engine_last_error(ctx)` C string; no out-parameters.** Applied uniformly since the first slice; now formally ratified. `ffi/src/lib.rs` design-rule #2.

## 2026-08 — Dead `core/thread_model.rs` (`ThreadSet`/`ShutdownToken`)

`playback.rs` spawns the decode/render threads directly with its own `Shared`/shutdown channels; the planned `ThreadSet` orchestrator is unused. Decision: **do not delete without a consumer** — next touch (Step 2G) either migrates `playback.rs` onto it or removes it, so the tree has exactly one threading model. **RESOLVED (2026-08, Step 2G-2):** deleted — `playback.rs` is the one threading model.

## 2026-08 — Phase-1 playback queue + seek

- **Two-thread model (decode + render) with a FIFO frame channel.** The decode thread owns FFmpeg demux/decode; the render thread owns the libplacebo pipeline, the output queue, and the recycle channel, so every GPU resource is torn down on its owning thread. mpv's structural equivalent is the filter chain + `vo` thread boundary.
- **`SeekFlush` uses a blocking `send`, never `try_send`.** The flush marker must be FIFO-ahead of every post-seek frame; a `try_send` against a full channel silently drops the marker and the render thread keeps stale pre-seek frames (this was the original end-to-end seek bug). Mirrors mpv `mp_seek` → `reset_playback_state` → `mp_filter_reset` ordering (`playloop.c:307`, `video.c:98-110`).
- **The output queue evicts the oldest frame when full** (freshest wins), matching mpv vo semantics. Consequence for un-paced decode: after a seek the caller may pop a frame near EOF rather than the exact target PTS, because decode races ahead before the caller acquires. The C smoke test therefore asserts only a lower bound on post-seek PTS (the flush clears the queue, so anything popped after `seek_done` is genuinely post-seek). Clock pacing is future work.
- **`SeekComplete` fires exactly once**, on the render thread, when the first post-seek frame arrives; the reported position is read from `seek_target_us`. Mirrors mpv `handle_playback_restart` (`playloop.c:1170`). The `awaiting_seek` latch is armed by `SeekFlush` and cleared by the first frame, so it cannot double-fire.
- **Demux seek is mpv-faithful:** `avformat_seek_file` with `AVSEEK_FLAG_BACKWARD` first, retry without the flag on failure — `demux_lavf.c:1827-1828` and `1877-1883`. Previously passed `0` (forward/any), which could seek past the target keyframe. Verified: `seek(500_000)` snaps to pts=0.480, the keyframe before the target.
- **Frame lifetime guard:** the decode crate attaches a refcounted `AVFrame` clone (`AvFrameGuard`) to each `HwFrame` so the backing VAAPI surface / software buffer stays alive until the interop + render pipeline is done with it; the old "unref immediately" behavior returned the surface to the pool too early.
- **`av_buffer_ref` NULL guard in `hw_accel.rs`:** software decode uses a null `av_hw_device_ctx`, and `av_ref()` must return NULL rather than dereferencing it, keeping `avctx->hw_device_ctx` NULL for the FFmpeg software path.
- **`shutdown()` is interruptible via an `AVIOInterruptCB` cancellation flag.** The decode thread can be blocked inside `av_read_frame`/`avformat_seek_file` on an unresponsive source, so `shutdown()` (and thus `engine_destroy`) could hang. Fix: a shared `Arc<AtomicBool>` flag is installed on the demuxer's `fmt_ctx` via `AVIOInterruptCB`; `shutdown()` sets it first, FFmpeg aborts I/O with `AVERROR_EXIT`, and the demux maps that to `DecodeError::Interrupted` — which the decode loop treats as a clean stop (mpv semantics: `AVERROR_EXIT` is a stop signal, not an error, `demux/demux.c`/`stream/stream.c` interrupt-callback pattern). The flag also outlives the format context: the demuxer's `Drop` closes `fmt_ctx` before the `Arc` field drops. Regression-tested by `session_shutdown_interrupts_blocked_source` (a source that blocks until the flag is set, asserting shutdown returns < 5s).

## 2026-08 — Clock pacing + seek hardening + EOF deferral (Steps 2B/2D)

- **The render thread is the pacing point, not the decode thread.** Decode races ahead into the bounded frame channel; `pace_frame` sleeps until the clock reaches each frame's PTS before presenting. This is mpv's VO-thread model (`vo.c` `vo_queue_frame` sets `wakeup_pts = frame->pts + MPMAX(frame->duration, 0)` at `:877-890`; `wait_until` sleeps at `:905-916`). Do not gate decode on the clock — it would defeat the decode-ahead buffering that keeps the pipeline fed.
- **First-frame-of-segment clock re-anchor (`anchor_pending`).** On spawn and after every `SeekFlush`, the first presented frame re-anchors the `MediaClock` to its own PTS, so post-seek playback starts immediately at the keyframe rather than waiting out the gap between the seek target and the keyframe. (mpv likewise starts the video clock at the first frame of a segment.)
- **Absolute seeks clamp to `[0, duration]`** when the duration is known (`clamp_seek_us`): mirrors `get_playback_time` clamping the reported position to `[0, length]` (`playloop.c:573-586`) and `cmd_seek`'s `v = MPMAX(0, len + v)` (`command.c:6025`). When duration is unknown, clamp below 0 only; the demuxer clamps within its own range.
- **Rapid seeks coalesce to the last target.** `handle_seek_command` drains the ctrl channel and keeps only the newest `target_us`, performing one decoder seek — mpv `queue_seek` overwrites `mpctx->seek` rather than enqueueing (`playloop.c:454`). A trailing seek always wins; the source sees exactly one seek.
- **EOF is a render-thread event (`Ended` + `EndOfFile` + clock pause), deferred behind the final frame.** The decode thread pushes a FIFO `EndOfStream` marker (blocking send, which is also provably unblocked by shutdown since the render thread drains its channel on exit). Only after every frame has been paced/presented does the render thread end playback — mpv `STATUS_DRAINING` → `STATUS_EOF`, with the last frame's duration counted out first (`video.c:1092-1121`). `Ended` keeps `can_seek`/`can_play` true so a post-EOF seek resumes decoding (decode parks in `wait_for_seek_or_shutdown`).
- **Audio backends follow the video "expose real backends" rule** via a single `AudioBackend` trait modeled on mpv's `struct ao_driver` (`audio/out/internal.h:130-199`), push/pull split, PTS-tagged frames, delay-exposing state. See `docs/08-audio-design.md`.
- **Frame-pool reuse (Step 2C) is hardware-gated.** Texture handle reuse is only observable through the runnable libplacebo path (`RenderOutput::create_output_tex` + `engine_placebo_shim.c`), which this VM cannot run; a headless test could only assert handle equality on the synthetic path, which exercises nothing real. The earlier "(VM-doable)" label was wrong; deferred until Step 3's lavapipe runtime exists.

## 2026-08 — Property/state queries + event-queue overflow + seek clock-freeze (Step 2F)

- **Pollable state surfaced over the C ABI (`engine_position` / `engine_duration` / `engine_state` + `ENGINE_STATE_*`).** Consumers previously had no way to query position except waiting for events. `engine_position` mirrors mpv's `time-pos` property: while a seek is in flight it reports the seek target (mpv `last_seek_pts`, `playloop.c:550-552`), and the value clamps to `[0, duration]` (`get_playback_time`, `playloop.c:573-586`); -1.0 when no file is loaded. `engine_state` returns the stable `PlaybackState` code so a UI can poll instead of only consuming events. Additive → API version `0.2 → 0.3`.
- **The clock is frozen at the seek target for the duration of a seek; the first post-seek frame unpauses and re-anchors it.** Previously the clock kept running during the decode+flush window, so by the time `SEEK_DONE` fired `engine_position` reported ~0.25s past the target (observed `0.760` for a seek to `0.5`). Fix: `engine_seek` re-bases then `pause()`s the clock; the render thread's `anchor_pending` path now always re-anchors to the first post-seek frame's PTS and `resume()`s (no-op when already running). This is exactly mpv: position = `last_seek_pts` while seeking, `playback_pts = video_pts` once the frame is displayed (`playloop.c:1135`). Regression-tested by `props_test.c` (`pos_after_seek=0.500`; ephemeral `/tmp` harness, wiped on reset).
- **A fresh `load_file` resets the clock.** `MediaClock::reset()` returns the clock to its initial stopped state; without it a newly loaded file reported the previous file's position (mpv resets `playback_pts = MP_NOPTS_VALUE` before starting a file, `playloop.c:253-285`).
- **A full event bus is no longer a silent drop.** `push` records overflow when `try_send` fails; the consumer surfaces a single `ENGINE_EVENT_QUEUE_OVERFLOW` once the queue drains — mpv's `choked` flag and `MPV_EVENT_QUEUE_OVERFLOW` recovery in `send_event` (`client.c:720-735`) and `mpv_wait_event` (`client.c:913-925`).
- **`play`/`pause`/`seek`/`load_file` are accepted while `Seeking`.** A seek is asynchronous; mpv's command dispatcher accepts these in any core state and coalesces consecutive seeks (`queue_seek` overwrites `mpctx->seek`). The seek's completion lands in whatever play/pause state the user left the engine in (`resumed` flag). Unit-tested in `state.rs`.



- **HDR metadata follows libplacebo v5+ semantics (migrated 2026-08, v3→7.349).** `pl_color_space.hdr` (`struct pl_hdr_metadata`) holds **absolute cd/m²**: `max_luma`/`min_luma` from mastering-display metadata, `max_cll`/`max_fall` from content light levels (informational — libplacebo ignores CLL for tone-mapping). The v3 model (relative `sig_peak`/`sig_avg`, mastering "overriding" MaxCLL) is gone; this supersedes the earlier v3 priority decision. Sanity check mirrors `pl_map_hdr_metadata` exactly (`max_luma < 5.0 || min_luma >= max_luma` → 0).
- **`pl_frame_from_avframe()` direct-call was REJECTED.** mpv itself does not use it — it has no live `AVFrame` at render time, keeping an `mp_image_params` abstraction like our `ColorMetadata`, and it populates colour fields via the `pl_*_from_av` helpers (`mp_image.c:1122-1130`). Additionally it would map NV12 as 2 planes while our render path wraps NV12 as a single multi-plane VkImage. Field-by-field construction is the mpv-matching approach.
- **`hdr_min_luma` is now live** (v5+ `pl_hdr_metadata.min_luma`); it was reserved/unused under v3. Wired end-to-end from `ColorMetadata` → `engine_pl_render_image`.
- **Non-HDR frames leave `pl_color_space.hdr` zeroed** (memset of the frame struct), so libplacebo's tone-mapping is never triggered for SDR content. (Supersedes the v3 explicit `sig_peak = sig_avg = 0`.)
- **libplacebo v6+ context is a `pl_log`.** `pl_context_create(api_ver, &params)` no longer exists; create a `pl_log` via `pl_log_create(api_ver, &params)` (compat alias `pl_context`). Types `pl_vulkan`/`pl_tex`/`pl_fmt`/`pl_renderer` are now typedefs (`pl_vulkan_t` etc.) — anonymous `struct pl_vulkan` etc. are gone. See `03-environment.md` for pinned versions.

## 2026-08 — Render pipeline design

- **Write a small C shim for the libplacebo FFI** (`engine_placebo_shim.c`) instead of hand-rolling raw Rust bindgen bindings — avoids replicating fragile struct layouts (`pl_vulkan`, `pl_renderer`, `pl_tex`, `pl_frame` construction happens in C). This was the plan when the shim was created.
- **Drop-order safety:** `RenderPipelineHandle` declares `pipeline` before `device`, so libplacebo wrappers release before the `VkInstance`/`VkDevice` they reference is destroyed (use-after-free prevention).
- **`engine-render` `cc` is a non-optional build-dependency.** The build.rs referenced it unconditionally; making it optional broke default `cargo check --workspace`.

## Earlier sessions — Build / environment

- **pkg-config on Replit/NixOS:** `PKG_CONFIG_PATH_FOR_TARGET` is authoritative over `PKG_CONFIG_PATH`; override it in `.cargo/config.toml` `[env]` with `force = true` (see `03-environment.md`). `~/.bashrc` is read-only.
- **ash 0.38 API change:** extension-loader methods (`destroy_swapchain`, `destroy_surface`, `acquire_next_image`, `create_swapchain`, `get_swapchain_images`) no longer take the device/instance handle as the first argument. "Wrong number of arguments" on ash extension calls ⇒ same class of issue; check `Cargo.lock` ash version against the call signature.
- **`OwnedFd::from_raw_fd`** needs `use std::os::fd::FromRawFd as _;` in scope (missing-trait-import failure mode in `hw_accel.rs`).
- **Invalid escape sequences** in generated Rust string literals (`\ ` backslash-space meant to be `\t`), plus stray curly quotes / em-dashes — a recurring copy-paste failure mode.
- **`AVMasteringDisplayMetadata`/`AVContentLightMetadata` are manual `repr(C)` structs** (stable FFmpeg ABI), not bound by `ffmpeg-sys-next`.

## Process / policy

- **Headless-VM policy:** compile/link verification only. Do not attempt real presentation or VAAPI decode here; reframe "run on hardware" as "verify logical/structural correctness as far as the environment allows". (`vainfo`/`vulkaninfo`/`$DISPLAY` may all be dead in this VM — verified live.)
- **mpv source is the authoritative reference** for correctness-critical interop/colour work (`../mpv/`). Headers tell you what is *legal* to call; mpv's usage (`vo_gpu_next.c`, `mp_image.c`) tells you what is *correct*. Do not re-derive struct-filling logic from headers alone.
- **`engine.h` is hand-maintained after cbindgen** (custom preamble, `_pad` field, `ENGINE_EVENT_*` macros). Edits are by hand in that style; reconciling with cbindgen is open debt (see `05-next-steps.md` step 1).
- **Session-quota pattern:** every session so far has been cut off by usage limits, usually right before a batch of new files. When running low: finish and `cargo check` whatever is mid-edit before starting anything new, and update the handoff docs with precise state. Half-written uncompiled files with no note are the most expensive thing to inherit.
- **Verify before stopping:** always end with `cargo check --workspace --features linux-vaapi-vulkan,libplacebo` (zero errors) and update `docs/02-current-state.md` / `docs/09-master-plan-status.md`.
