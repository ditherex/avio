# Full-libmpv Parity Blueprint — Symbol Inventory + Slice Plan

> **Purpose:** The complete libmpv-parity map: every `client.h` / `render.h` /
> `render_gl.h` / `stream_cb.h` symbol row with status COVERED / GAP-planned /
> OUT-OF-SCOPE, plus the ordered slice plan for everything GAP-planned. Written
> for implementing agents to execute slice by slice without extra research —
> same executable pattern as `15-playlist-0-7.md`.
>
> **Baseline:** main @ ABI 0.7 playlist merged. Docs-ONLY work in branch
> `agent/parity-plan` (worktree `../avio-parity-plan`): touch ONLY `docs/`.
> Never touch `*.rs`, `*.c`, `*.h`, `scripts/`. No builds needed.
>
> **mpv reference:** `../mpv/` sibling checkout, shared by all worktrees.
> All line numbers below **verified 2026-10-10** against that checkout.
> Our line numbers (`ffi/src/lib.rs`, `core/src/*`) verified at commit
> `4c69040` (main).
>
> **Scope discipline:** hotspot rule (`13-parallel-agents.md`) applies to every
> slice: `ffi/src/lib.rs`, `ffi/src/playback.rs`, `core/src/property.rs`,
> `ffi/include/engine.h` = ONE writer at a time, sequenced;
> `core/src/event.rs`, `core/src/clock.rs`, new `core` files, `decode/src/*`,
> `docs/` = parallel-safe with care. `engine.h` is cbindgen-generated — never
> hand-edit; every slice that adds ABI ends with `cargo xtask gen-header` +
> `check-header`.

---

## §0 — Counts (verified, with corrections to the brief)

The brief's pre-counts were close but not exact. Verified numbers govern:

| Header | Briefed | Verified 2026-10-10 | Notes |
|---|---|---|---|
| `client.h` function exports | 49 (fn + callback-type lines) | **45 functions** (49 `MPV_EXPORT` token hits = 45 fns + 3 visibility-macro `#define`s at `:30/33/36` + 1 cplugin `MPV_DEFINE_SYM_PTR` template at `:1933`, not a real symbol) | §1a table has all 45 rows |
| `client.h` event ids | 20 | **19 ids** in `mpv_event_id` (`:1250–1378`); ids are sparse (9, 10, 12, 13, 15, 19, 23 unassigned); `IDLE`/`TICK` inside `#if MPV_ENABLE_DEPRECATED` (`:1292`, default on, `:259–260`) | §1b table has all 19 rows |
| `render.h` exports | 8 | **8** ✓ (`:578/591/613/634/661/709/722/733`) | §1c |
| `render.h` params | 25 | **25** ✓ = 21 enum values (`INVALID=0` … `SW_POINTER=20`, `:176–424`) + 1 alias macro (`DRM_OSD_SIZE`, `:431`) + 2 API-type strings (`OPENGL`/`SW`, `:468/470`) + 1 update flag (`UPDATE_FRAME`) | §1c |
| `render_gl.h` exports | 0 | **0** ✓ (5 structs only: `init_params`/`fbo`/`drm_params`/`drm_draw_surface_size`/`drm_params_v2`, `:106–199`) | §1d |
| `stream_cb.h` exports | 1 | **1** ✓ (`mpv_stream_cb_add_ro`, `:233`) | §1e |
| Ours: exported symbols | 39 `engine_*` | **35 `#[no_mangle]` items = 34 extern fns + `ENGINE_API_VERSION`** (`ffi/src/lib.rs:47,822–2048`); 9 `ENGINE_EVENT_*` ✓; 14 `ENGINE_PROPERTY_*` ✓ | §1f |

Roll-up of the 45 `client.h` functions: **40 COVERED** (15 at plan time +
S1–S4's 7 + S5's 2 + S6's 2 + S7's 4 + S8's 1 + S9's 2 + S10's 6 + S12a's
1), **0 GAP-planned**, **5 OUT-OF-SCOPE** (§3). Events 19: **16 COVERED**
(7 at plan time + S8's 4 + `HOOK` + `LOG_MESSAGE` + 3 async replies), **0
GAP-planned**, **3 OUT-OF-SCOPE**. `render.h`: **0 covered by design**
(deliberate divergence, §1c/S11). `stream_cb.h`: **1 COVERED** (S12b).

Status definitions:

- **COVERED** — an `engine_*` analog exists today; row names it with
  `file:line`. Suffix `[partial]` = subset semantics (named gap);
  `[equiv]` = same effect under our single-ctx model.
- **GAP-planned** — no analog; row names the slice (S1…S12) that adds it, with
  horizon `0.8-candidate` (fits the 0.x ABI, no design reversal) or `post-1.0`
  (needs a `04-decisions.md` gate or heavy core work first — see §3 hooks).
- **OUT-OF-SCOPE** — will not build; rationale cites the `04-decisions.md`
  entry. Reopening requires a new decision entry with new evidence, not a slice.

---

## §1a — Inventory: `client.h` functions (45 rows)

mpv line = `../mpv/include/mpv/client.h`. Ours line = this repo at `4c69040`.

| # | mpv export (line) | Status | Engine analog (file:line) / slice |
|---|---|---|---|
| 1 | `mpv_client_api_version` (:266) | COVERED | `ENGINE_API_VERSION` (`ffi/src/lib.rs:47`; `(0<<16)\|7`) |
| 2 | `mpv_error_string` (:390) | COVERED `[partial]` | `engine_last_error` (`ffi/src/lib.rs:2028`); partial: per-ctx string, no global static code→string table |
| 3 | `mpv_free` (:399) | COVERED | `engine_free` (`ffi/src/lib.rs:1796`) |
| 4 | `mpv_client_name` (:408) | COVERED | `engine_client_name` (`ffi/src/lib.rs`; static `"avio-engine"`, single-ctx) |
| 5 | `mpv_client_id` (:425) | COVERED | `engine_client_id` (`ffi/src/lib.rs`; constant 1, single-ctx) |
| 6 | `mpv_create` (:481) | COVERED `[partial]` | `engine_create` (`ffi/src/lib.rs:822`); partial: ours creates ready-to-configure (no separate `initialize` gate — see row 7) |
| 7 | `mpv_initialize` (:503) | COVERED `[partial]` | `engine_init_renderer` (`ffi/src/lib.rs:866`); partial: init covers the render pipeline only; core needs no init call |
| 8 | `mpv_destroy` (:515) | COVERED | `engine_destroy` (`ffi/src/lib.rs:840`) |
| 9 | `mpv_terminate_destroy` (:542) | COVERED `[equiv]` | `engine_destroy` (`ffi/src/lib.rs:840`); single-ctx ⇒ terminate ≡ destroy (no other clients to disconnect) |
| 10 | `mpv_create_client` (:568) | OUT-OF-SCOPE | multi-client; §3a |
| 11 | `mpv_create_weak_client` (:582) | OUT-OF-SCOPE | multi-client; §3a |
| 12 | `mpv_load_config_file` (:602) | OUT-OF-SCOPE | config-frontend NEVER; §3b |
| 13 | `mpv_get_time_ns` (:618) | COVERED | `engine_get_time_ns` (`core/src/clock.rs` epoch + thin extern; null ctx ⇒ `-1`, documented) |
| 14 | `mpv_get_time_us` (:623) | COVERED | `engine_get_time_us` (same slice as row 13) |
| 15 | `mpv_free_node_contents` (:857) | COVERED | `engine_free_node_contents` (`ffi/src/lib.rs`; recursive free + shallow reset to NONE, NULL-safe) |
| 16 | `mpv_set_option` (:883) | OUT-OF-SCOPE | full option layer cut; §3b (reopen hook documented there) |
| 17 | `mpv_set_option_string` (:892) | OUT-OF-SCOPE | same as row 16 |
| 18 | `mpv_command` (argv, :908) | COVERED | `engine_command_argv` (`ffi/src/lib.rs`; space-join + delegate to `engine_command` internals, explicit `argc`; Q1 edges ⇒ `-100`) |
| 19 | `mpv_command_node` (:948) | COVERED | `engine_command_node` (`ffi/src/lib.rs`; NODE-array ⇒ argv, MAP `_name`-only per the `:948` caveat) |
| 20 | `mpv_command_ret` (:964) | COVERED | `engine_command_ret` (`ffi/src/lib.rs`; argv in, empty-MAP result NODE out — no result-bearing commands yet) |
| 21 | `mpv_command_string` (:973) | COVERED | `engine_command` (`ffi/src/lib.rs:1634`; `command.c:7485` table cited in its doc comment) |
| 22 | `mpv_command_async` (:995) | COVERED | `engine_command_async` (`ffi/src/lib.rs`; validate + reserve + enqueue, sync-in-wait dispatch, `COMMAND_REPLY` 16) |
| 23 | `mpv_command_node_async` (:1012) | COVERED | `engine_command_node_async` (NODE validated + reduced to argv at issue; same table, `COMMAND_REPLY` 16) |
| 24 | `mpv_abort_async_command` (:1045) | COVERED | `engine_abort_async_command` (command-only mark-cancelled, in-flight runs to completion with reply suppressed, property/unknown ids silent no-ops; returns 0/`-100` — mpv returns void) |
| 25 | `mpv_set_property` (:1078) | COVERED | `engine_set_property` (`ffi/src/lib.rs:1579`; `client.c:1311` cited) |
| 26 | `mpv_set_property_string` (:1086) | COVERED | `engine_set_property_string` (`ffi/src/lib.rs:1759`; `client.c:1345` cited) |
| 27 | `mpv_del_property` (:1096) | COVERED | `engine_del_property` (`ffi/src/lib.rs`; writable DOUBLE/FLAG reset to `PlaybackParams` defaults, read-only/unknown/`pause` ⇒ `-6`) |
| 28 | `mpv_set_property_async` (:1113) | COVERED | `engine_set_property_async` (name-known validation at issue, write at pump, `SET_PROPERTY_REPLY` 17; double-valued — no `format`/`data` pair, documented) |
| 29 | `mpv_get_property` (:1134) | COVERED `[partial]` | `engine_get_property` (`ffi/src/lib.rs:1480`) + `_string` (`:1703`) + `_format` (`:1670`); partial: DOUBLE/FLAG/STRING only, no NODE/INT64 read |
| 30 | `mpv_get_property_string` (:1150) | COVERED | `engine_get_property_string` (`ffi/src/lib.rs:1703`; `client.c:1493` cited) |
| 31 | `mpv_get_property_osd_string` (:1159) | COVERED | `engine_get_property_osd_string` (`ffi/src/lib.rs`; Q2 source-grounded rules: `H:MM:SS`, `%.0f` volume, trimmed `%.4f` speed) |
| 32 | `mpv_get_property_async` (:1173) | COVERED | `engine_get_property_async` (name-known validation at issue, typed read at pump, `GET_PROPERTY_REPLY` 18 with natural-format value + status; no `format` param, documented) |
| 33 | `mpv_observe_property` (:1231) | COVERED | `engine_observe_property` (`ffi/src/lib.rs:1516`; registry `core/src/property.rs`, initial-event + `to_bits` change detection) |
| 34 | `mpv_unobserve_property` (:1244) | COVERED | `engine_unobserve_property` (`ffi/src/lib.rs:1556`; id `0` removes all, `client.c:1576–1594` parity) |
| 35 | `mpv_event_name` (:1392) | COVERED | `engine_event_name` (`ffi/src/lib.rs` over the `core/src/event.rs` table; unknown ⇒ NULL) |
| 36 | `mpv_event_to_node` (:1655) | COVERED | `engine_event_to_node` (`ffi/src/lib.rs`; lossless via additive union members, all event variants) |
| 37 | `mpv_request_event` (:1671) | COVERED | `engine_request_event` (`ffi/src/lib.rs`; push-time mask, default all-ON, `SHUTDOWN` always-on) |
| 38 | `mpv_request_log_messages` (:1687) | COVERED | `engine_request_log_messages` + `LOG_MESSAGE` 15 (wire levels minus `terminal-default`, default off, 1000/10000 bound, filter-at-push, `overflow`-prefix synthesis, `try_send`-only bridge) |
| 39 | `mpv_wait_event` (:1720) | COVERED | `engine_wait_event` (`ffi/src/lib.rs:1924`; returns 1/0/neg, `*mut` ctx for 0.7 auto-advance) |
| 40 | `mpv_wakeup` (:1735) | COVERED | `engine_wakeup` (`ffi/src/lib.rs`; coalesced wake slot, never a fake event; NULL-safe no-op) |
| 41 | `mpv_set_wakeup_callback` (:1773) | COVERED | `engine_set_wakeup_callback` (`ffi/src/lib.rs`; fires on every push/wake, mpv no-ABI-calls restriction verbatim) |
| 42 | `mpv_wait_async_requests` (:1784) | COVERED | `engine_wait_async_requests` (pumps log tap + pending requests synchronously without emptying the queue; returns 0/`-100` — mpv returns void) |
| 43 | `mpv_hook_add` (:1821) | COVERED | `engine_hook_add` + `HOOK` 14 (v1 `on_load`/`on_preloaded`/`on_loaded`, caller-thread block, 5 s auto-continue + `WARNING`, priority/registration order, drain-first) |
| 44 | `mpv_hook_continue` (:1840) | COVERED | `engine_hook_continue` (exactly-once; double/unknown-id ⇒ error, no cancel) |
| 45 | `mpv_get_wakeup_pipe` (:1902) | COVERED | `engine_get_wakeup_pipe` (`ffi/src/lib.rs`; Unix `pipe`, lazily created, Q6 pipe-not-`eventfd`; `-1` on non-Unix) |

---

## §1b — Inventory: `client.h` events (19 rows)

| mpv id (line) | Status | Engine analog / slice |
|---|---|---|
| `NONE = 0` (:1250) | COVERED | `ENGINE_EVENT_NONE 0` (`ffi/include/engine.h:50`) |
| `SHUTDOWN = 1` (:1257) | COVERED | `ENGINE_EVENT_SHUTDOWN 2` (`engine.h:54`; `EngineEvent::Shutdown`, `core/src/event.rs:67`) |
| `LOG_MESSAGE = 2` (:1261) | COVERED | `ENGINE_EVENT_LOG_MESSAGE 15` (level-filtered tap, default off; overflow synthesizes `prefix=overflow`) |
| `GET_PROPERTY_REPLY = 3` (:1266) | COVERED | `ENGINE_EVENT_GET_PROPERTY_REPLY 18` (async reply envelope: userdata + kind + natural-format value + status) |
| `SET_PROPERTY_REPLY = 4` (:1271) | COVERED | `ENGINE_EVENT_SET_PROPERTY_REPLY 17` (async reply envelope: userdata + status, no property payload, like mpv) |
| `COMMAND_REPLY = 5` (:1276) | COVERED | `ENGINE_EVENT_COMMAND_REPLY 16` (async reply envelope: userdata + status; no result node — commands return status only) |
| `START_FILE = 6` (:1281) | COVERED | `ENGINE_EVENT_START_FILE 9` (pushed pre-open; no payload — single entry, Q5 EOF-means-EOF) |
| `END_FILE = 7` (:1286) | COVERED `[equiv]` | `ENGINE_EVENT_END_OF_FILE 1` (`engine.h:52`); renamed, no reason/flags payload (mpv's `mpv_event_end_file` reason + flags ⇒ S8 only if a consumer needs the distinction; default: EOF means EOF) |
| `FILE_LOADED = 8` (:1291) | COVERED | `ENGINE_EVENT_FILE_LOADED 3` (`engine.h:56`; duration payload in union, `engine.h:207`) |
| `IDLE = 11` (:1305) | OUT-OF-SCOPE | deprecated upstream; `state == IDLE` polling covers it; §3c |
| `TICK = 14` (:1315) | OUT-OF-SCOPE | deprecated upstream; property observe covers it; §3c |
| `CLIENT_MESSAGE = 16` (:1324) | OUT-OF-SCOPE | scripting/IPC NEVER; §3b |
| `VIDEO_RECONFIG = 17` (:1335) | COVERED | `ENGINE_EVENT_VIDEO_RECONFIG 11` (pushed per video configure with width/height; codec via `video-codec`) |
| `AUDIO_RECONFIG = 18` (:1340) | COVERED | `ENGINE_EVENT_AUDIO_RECONFIG 12` (defined + mapped; backend-gated no-op while audio is `NullBackend`) |
| `SEEK = 20` (:1345) | COVERED `[partial]` | `ENGINE_EVENT_SEEK_DONE 4` (`engine.h:58`) covers completion only; seek-start edge ⇒ S8 |
| `PLAYBACK_RESTART = 21` (:1352) | COVERED | `ENGINE_EVENT_PLAYBACK_RESTART 10` (pushed on play transitions + first post-seek frame) |
| `PROPERTY_CHANGE = 22` (:1357) | COVERED | `ENGINE_EVENT_PROPERTY_CHANGED 8` (`engine.h:74`; packed `PropertyChangedData`, `engine.h:181–195`) |
| `QUEUE_OVERFLOW = 24` (:1367) | COVERED | `ENGINE_EVENT_QUEUE_OVERFLOW 7` (`engine.h:68`; `EventQueueOverflow`, `core/src/event.rs:49`) |
| `HOOK = 25` (:1374) | COVERED | `ENGINE_EVENT_HOOK 14` (name + continuation id + userdata; 5 s auto-continue) |

Event roll-up: 7 covered / 9 gap-planned / 3 out-of-scope = 19. ✓

---

## §1c — Inventory: `render.h` (8 exports + 25 params) — deliberate divergence

| mpv export (line) | Status | Position |
|---|---|---|
| `mpv_render_context_create` (:578) | DIVERGED (no analog, by design) | `engine_create` + `engine_init_renderer` own device/pipeline setup; no embedder-supplied GL context |
| `mpv_render_context_set_parameter` (:591) | DIVERGED | covered piecemeal if ever needed (ICC ⇒ render slice, not ABI) |
| `mpv_render_context_get_info` (:613) | DIVERGED | `NEXT_FRAME_INFO` need is met by acquire-before-present |
| `mpv_render_context_set_update_callback` (:634) | DIVERGED | push model: consumer polls `engine_acquire_frame` (`ffi/src/lib.rs:1817`); no callback inversion |
| `mpv_render_context_update` (:661) | DIVERGED | no update-flag protocol; a ready frame is a ready frame |
| `mpv_render_context_render` (:709) | DIVERGED | **the** architectural fork: mpv renders *into* the embedder's FBO; we hand the embedder *our* texture (`engine_frame_native_handle`, `ffi/src/lib.rs:1854`) |
| `mpv_render_context_report_swap` (:722) | DIVERGED | timing feedback lives inside our pacing (`pace_frame`); nothing to report across the ABI |
| `mpv_render_context_free` (:733) | DIVERGED | `engine_destroy` tears the pipeline down on the render thread |

The 25 params follow the exports: `API_TYPE`/`OPENGL_INIT_PARAMS`/`OPENGL_FBO`
(1–3) select the FBO model we do not offer; `FLIP_Y`/`DEPTH` (4–5) are
render-call modifiers with no render call; `ICC_PROFILE`/`AMBIENT_LIGHT` (6–7)
are future render-slice inputs, not ABI; `X11`/`WL_DISPLAY` (8–9) are hwdec
hints our interop layer owns per-platform; `ADVANCED_CONTROL`/`NEXT_FRAME_INFO`/
`BLOCK_FOR_TARGET_TIME`/`SKIP_RENDERING` (10–13) govern the update protocol we
do not have; `DRM_*` (14–16) are DRM-backend specifics; `SW_*` (17–20) describe
a software target our pull-model upload path will define when Tier 3 lands.
**None of the 25 becomes an `ENGINE_*` knob without a hardware-gated S11
proposal first** (see S11 conditions).

## §1d — Inventory: `render_gl.h` — 0 exports, nothing to map

Types/macros only (`mpv_opengl_init_params`, `mpv_opengl_fbo`,
`mpv_opengl_drm_params[_v2]`, `drm_draw_surface_size`). Consumed implicitly by
the S11 conditions; no slice references them directly.

## §1e — Inventory: `stream_cb.h` — 1 export

| mpv export (line) | Status |
|---|---|
| `mpv_stream_cb_add_ro` (`stream_cb.h:233`) | COVERED | `engine_stream_cb_add_ro` + AVIO bridge (read-only table, no in-tree network code, colliding schemes rejected, decode-thread contract, seek-to-0 probe, drop-is-close) |

## §1f — Ours: what has no mpv analog (engine-only surface, stays)

`engine_play/pause/seek/position/duration/state` (transport + pollers),
`engine_playlist_*` ×5 + `playlist-pos/count` (0.7 control-plane),
`engine_get_property_format` (format negotiation — mpv does this per-call via
`mpv_format`, we expose it), `engine_acquire_frame` + `frame_*` +
`engine_release_frame` (the pull model), `engine_init_renderer` /
`engine_renderer_ready` / `engine_backend_name` (explicit backend selection —
mpv hides this in options/VO). None of these is a parity debt; the inventory
above already accounts for every mpv row.

---

## §2 — Slice plan (merge order, smallest-first)

Sequencing constraints: S1→S2→S3→S4 are hotspot-light and may merge in any
order (rebase sequentially, smallest first). S5 precedes S6. S7 precedes the
`request_event` gating of S8's new events. S8 precedes nothing but wants S7's
mask so new events are gateable from birth. S9/S10/S12 are post-1.0 and
unordered relative to each other; all need S5 (NODE payloads). S11 runs on its
own hardware-gated track whenever a real GPU is available.

### S1 — Introspection names (`0.8-candidate`)

Closes rows 4, 5, 35 (`client_name/client_id/event_name`).
Owner files: `core/src/event.rs` (**parallel-safe**: add `event_name()` table)
+ `ffi/src/lib.rs` (**hotspot, sole writer**: 3 thin externs) + regen `engine.h`.
Design: `engine_event_name(uint32_t) -> *const c_char` (static strings, NULL
for unknown — mpv `:1392` parity); `engine_client_name -> *const c_char`
(static `"avio-engine"`); `engine_client_id -> int64_t` (constant, e.g. 1).
No state, no threads, no error paths beyond NULL-safe statics.
Tests: Rust unit — table covers all 9 events + unknown ⇒ NULL; C harness —
extend `smoke.c` with 3 asserts (no new binary).
Verification: §7 matrix (no-default-features + full-feature `cargo check`,
`cargo test`, `ffi/tests/c/run.sh` ALL GREEN, `check-header`).

### S2 — `engine_del_property` (`0.8-candidate`)

Closes row 27. Owner: `ffi/src/lib.rs` (**hotspot**) + `core/src/property.rs`
(**hotspot**) if kind metadata is needed.
Design (already proposed in `04-decisions.md`): writable DOUBLE/FLAG kinds
reset to default (`volume → 100`, `speed → 1`, `mute → false`); read-only
STRING kinds ⇒ `-6`; unknown ⇒ `-6`; null ctx ⇒ `-100`. One arm in the setter
table, no new types.
Tests: Rust unit — reset-table for volume/speed/mute + read-only rejection;
C harness — `props.c` extension (set → del → get round-trip).
Verification: §7 matrix.

### S3 — `engine_command_argv` (`0.8-candidate`)

Closes row 18. Owner: `ffi/src/lib.rs` (**hotspot**).
Design: `int engine_command_argv(ctx, const char **argv, int argc)` — joins
argv with single spaces (documented: paths with spaces round-trip only via
`engine_load_file`) and delegates to the `engine_command` internals (never
re-enters the extern — plan-11 Step 6½ rule). Null argv/argc≤0 ⇒ `-100`.
Tests: Rust unit — join + delegation codes; C harness — `smoke.c` extension
(`{"cycle","pause"}` toggles state).
Verification: §7 matrix.

### S4 — `engine_get_time_us/ns` (`0.8-candidate`)

Closes rows 13–14. Owner: `core/src/clock.rs` (**parallel-safe**: expose
monotonic `now_us/ns`) + `ffi/src/lib.rs` (**hotspot**: 2 externs).
Design: monotonic clock read (mpv `:618/623` — "global clock", not playback
position); null ctx ⇒ `-1` (mpv returns time regardless, but we have no
global instance — document the `-1` divergence).
Tests: Rust unit — `t_ns == t_us*1000 ± tolerance`, monotonic non-decreasing;
C harness — `smoke.c` extension (two reads ordered).
Verification: §7 matrix.

### S5 — NODE core: `EngineNode` + free + event_to_node (`0.8-candidate`)

Closes rows 15, 36; unlocks S6/S9/S10/S12 payloads. Owner: new
`core/src/node.rs` (**parallel-safe**) + `ffi/src/lib.rs` (**hotspot**) +
regen `engine.h`.
Design: `#[repr(C)]` tagged union mirroring `mpv_node` (`client.h:657–765` —
verify layout field-by-field: `format` discriminant, `u` union of
`string/flag/int64/double/list/byte_array`); `EngineNodeList` (num + values
pointers); alloc convention = the 0.6 `libc::malloc` + `engine_free` contract
for every string/byte-array/list the library hands out (extending the
`engine_get_property_string` precedent, `ffi/src/lib.rs:1703`); nested free
recurses. `engine_free_node_contents(EngineNode*)` mirrors `:857` (shallow
reset, keeps the struct); `engine_event_to_node(dst, event)` mirrors `:1655`
and must handle all 9 current events (VM-doable test matrix: one NODE per
event variant).
Tests: Rust unit — round-trip every node format + nested-list free (valgrind
or manual drop-count where feasible); C harness — NEW `node.c` binary (5th;
extend `run.sh` compile + run loops per `ffi/tests/c/AGENTS.md`) asserting
`event_to_node` output for a synthetic `FILE_LOADED` + `PROPERTY_CHANGED`.
Verification: §7 matrix + `node` harness green.

### S6 — `engine_command_node` + `engine_command_ret` (`0.8-candidate`, needs S5)

Closes rows 19–20. Owner: `ffi/src/lib.rs` (**hotspot**).
Design: NODE-array ⇒ argv ⇒ existing command internals (S3 join path);
NODE-map ⇒ named args only where the command table supports them (mpv `:948`
named-arg caveat applies verbatim — most commands take positional arrays).
`command_ret` returns result NODE via the S5 allocator (callers free with
`engine_free_node_contents`). Result payloads in 0.8: none yet (commands
return status only) — the NODE result is an empty map until a result-bearing
command exists; document, do not invent payloads.
Tests: Rust unit — NODE-array dispatch parity with string form for
`cycle/set/add/seek/stop/playlist-*`; C harness — `node.c` extension.
Verification: §7 matrix.

### S7 — Wakeup + request_event mask (`0.8-candidate`)

Closes rows 37, 40, 41, 45. Owner: `core/src/event.rs` (**parallel-safe**:
wake slot + enable mask) + `ffi/src/lib.rs` (**hotspot**: 4 externs + mapping
checks in `wait_event`).
Design: bus gains a wake slot (distinct from the event queue — a wake is not
an event; `wait_event` returns 0 after a wake, never a fake event). Callback
(`set_wakeup_callback`) fires on every push/wake from a non-reentrant
notifier (mpv `:1773` restrictions documented verbatim: no ABI calls from the
callback). `request_event` mask defaults all-ON for the 9 current events so
today's behaviour is unchanged; S8's new events are born gated (default ON,
maskable OFF). `get_wakeup_pipe`: Linux-first (`eventfd`), other OSes later;
headless seam = wake + zero-timeout wait (no fd needed in tests).
Tests: Rust unit — mask OFF suppresses delivery (bus-level), wake interrupts
a blocked wait (timing-tolerant: assert return, not latency); C harness —
`eof.c` extension (wakeup-callback counter + mask round-trip).
Verification: §7 matrix.

### S8 — Lifecycle + reconfig events + OSD string (`0.8-candidate`, wants S7)

Closes rows 31 + events `START_FILE/PLAYBACK_RESTART/VIDEO_RECONFIG/
AUDIO_RECONFIG` (+ seek-start edge + `END_FILE` reason, if specified).
Owner: `ffi/src/playback.rs` (**hotspot**: push sites) + `core/src/event.rs`
(**parallel-safe**: variants + C mapping) + `ffi/src/lib.rs` (**hotspot**:
`wait_event` mapping, OSD extern) + regen `engine.h`.
Design per event: `START_FILE` in `load_path` pre-open (`lib.rs:1224`
refactor neighbourhood); `PLAYBACK_RESTART` after seek-flush and at
play-from discontinuity; `VIDEO_RECONFIG` on session (re)configure when
width/height/codec differ from the running session; `AUDIO_RECONFIG` ditto
for the audio pipeline (ships with the backend — until then the push site is
a documented no-op); seek-start = bare variant with no payload (completion
keeps `SEEK_DONE` + position). `END_FILE` reason/flags: specify only if a
consumer needs it — default stays `END_OF_FILE`-means-EOF. OSD string:
per-property display rules (position/duration `H:MM:SS`, volume `%`, flag
`yes/no`, strings passthrough) — the `ENGINE_FORMAT_OSD_STRING` producers;
verify `time-pos` formatting against mpv on a real file before freezing rules
(open question Q2).
Tests: Rust unit — mapping table for every new variant; C harness —
`playlist.c` extension: 2-entry run asserts `START_FILE→FILE_LOADED…
END_OF_FILE` order + `VIDEO_RECONFIG` on the 64→80 size change (reuses the
0.7 distinguishable-fixture trick) + OSD spot-checks.
Verification: §7 matrix.

### S9 — Hooks (`post-1.0`, needs S5)

Closes rows 43–44 + `HOOK` event. Owner: `decode/src/*` (**parallel-safe**,
one file per hook point) + `ffi/src/playback.rs` (**hotspot**: block-and-wait
protocol) + `ffi/src/lib.rs` (**hotspot**: externs + event).
Design: hook points (open, seek, demux-read — enumerate in the slice PR, max
3 to start) pause the pipeline and emit `HOOK` with a continuation id;
`engine_hook_continue(id)` resumes; un-continued hooks time out (bound the
block — mpv blocks indefinitely, we do not: document the timeout
divergence). Requires the async-adjacent reply routing posture from S10's
design — read S10's decision entry first even though S10 merges separately.
Tests: Rust unit — register → hook fires → continue resumes → timeout resumes;
C harness — `node.c` extension (open-hook that rewrites nothing, just
observes). Verification: §7 matrix + pipeline-stall soak (hook registered,
never continued ⇒ bounded stall, no deadlock).

### S10 — Async family (`post-1.0`, needs S5 + §3 gate)

Closes rows 22–24, 28, 32, 42 + 3 reply events. Owner: `core/src/event.rs`
(**parallel-safe**: reply variants) + new `core/src/async_req.rs`
(**parallel-safe**: request table + cancellation) + `ffi/src/lib.rs`
(**hotspot**: 6 externs + reply emission) + regen `engine.h`.
Design: request table keyed by `reply_userdata` (issue → pending → reply |
abort); sync externs stay the fast path (async is a wrapper that posts the
reply event — never a second implementation of the operation);
`abort_async_command` marks cancelled (in-flight op runs to completion, reply
suppressed — mpv `:1045` parity); `wait_async_requests` drains pending
replies synchronously (test seam). **Gate: implement only after the §3
async-reopening decision entry lands** — the sync-bus design stands until a
consumer proves insufficiency.
Tests: Rust unit — issue/abort/complete matrix incl. double-abort + unknown-id;
C harness — `node.c` extension (async set/get round-trip with `reply_userdata`
echo). Verification: §7 matrix + reply-ordering soak.

### S11 — render.h parity conditions (hardware-gated track, no merge order)

Closes nothing today; everything in §1c stays DIVERGED until all four
conditions hold: (a) Tier-0/1 frame path executes on a real GPU (lavapipe
does not count — needs `VK_EXT_external_memory` + import, per the
`04-decisions.md` bind-don't-roll entry); (b) a consumer demonstrates the FBO
model need (embedder-owned target we must render into, not texture-grab out);
(c) validation layers clean + profiler evidence per the test-against policy
(same entry); (d) a `04-decisions.md` entry retiring the pull-model divergence
with (a)–(c) attached. Until then: no `mpv_render_*` analogs, no param
knobs. The SW-target params (17–20) may be specified earlier as part of the
Tier-3 CPU-present work — that is a render-slice input struct, not render.h
parity, and must not be named `mpv_render_*`.

### S12 — Log subscription + custom protocols (`post-1.0`)

(a) `request_log_messages` + `LOG_MESSAGE` (row 38): `tracing`→bus bridge
with level filter; default OFF (today's `WARNING`/`ERROR` + `last_error`
coverage is unchanged); needs the §3 log-stream decision (consumer-proved
need). (b) `stream_cb_add_ro` (§1e): callback table + demux registry in
`decode/`; last because it touches the demux hot path and every lifetime rule
must be proven by the S5–S10 alloc discipline first.

---

## §3 — Non-goals (needs a `04-decisions.md` entry before ANY code)

### 3a. Multi-client (rows 10–11 + `terminate_destroy` beyond destroy)

`mpv_create_client` / `mpv_create_weak_client` (+ per-client names/ids beyond
S1's constants, per-client event queues, per-client `request_event` state —
mpv `:546–553`). Our model is one `EngineCtx` = one player. Rationale hooks:
2026-10 correction entry (deliberate product cut: embeddable library,
consumer owns the frontend) + 2026-08 product-shape entry (libmpv-only).
Reopen hook: a consumer embedding two genuinely independent players in one
process with proof that two `EngineCtx`s do not suffice (they do today —
state this in the reopening entry or do not reopen).

### 3b. Scripting / IPC / config / full option layer (rows 12, 16–17 + `CLIENT_MESSAGE`)

`mpv_load_config_file`, `mpv_set_option[_string]`, `MPV_EVENT_CLIENT_MESSAGE`,
and everything behind them (lua/js scripting, JSON IPC, `input/`, terminal).
Rationale hooks: 2026-10 correction entry (survey-corrected: these DO ship
inside libmpv upstream — our exclusion is a product cut, not a technical
impossibility) + 2026-08 product-shape entry (frontends are the consumer's
job). Reopen hooks (each needs its own entry): config-file ⇒ prove an
embedder that cannot pass 3–5 explicit args instead of a file; option layer ⇒
enumerate the exact options (candidate: `hwdec`, `vo`, `audio-device`) and
show `engine_create` params cannot carry them; client-messages ⇒ a scripting
host standard we commit to (there is none — do not reopen casually).

### 3c. Deprecated-event mirrors (`IDLE`, `TICK`)

mpv marks both deprecated (`:1292–1321`) in favour of property observation —
we already have the recommended replacement (`state` observe, position
poll/observe). No decision entry can justify mirroring a deprecated API;
this is the only item in the doc that is closed without a reopen hook.

### 3d. Post-1.0 gates (all LANDED — S9/S10/S12a/S12b; S11 stays gated)

- **S10 async family:** APPROVED WITH CONDITIONS — `04-decisions.md`
  2026-10-10 async gate (wake-slot dispatch, no new threads, reserve-first,
  command-only abort, no ordering). Code still waits for slice sequencing
  (hotspot rule: `lib.rs` + new `core/src/async_req.rs`), not for design.
  → **LANDED (`agent/s9s12`):** 6 externs + reply events 16–18, `node.c`
  +81 (198/198), §7 matrix green.
- **S12a log stream:** APPROVED WITH CONDITIONS — `04-decisions.md`
  2026-10-10 log gate (wire levels, 1000/10000 bound, existing-overflow
  reuse, default-off, non-blocking bridge). Same sequencing caveat.
  → **LANDED (`agent/s9s12`):** `engine_request_log_messages` +
  `LOG_MESSAGE` 15, `node.c` +26 (95/95), §7 matrix green.
- **S9 hooks:** APPROVED WITH CONDITIONS — `04-decisions.md` 2026-10-10 hooks
  gate (`on_load`/`on_preloaded`/`on_loaded` v1, caller-thread block, 5 s
  auto-continue, property-drain-first, no invented hook points).
  → **LANDED (`agent/s9s12`):** `engine_hook_add/continue` + `HOOK` 14,
  `node.c` +31 (69/69), §7 matrix green.
- **S12b custom protocols:** APPROVED WITH CONDITIONS — `04-decisions.md`
  2026-10-10 stream-protocols gate (read-only table, no in-tree network
  code, no colliding schemes, decode-thread callback contract with flat
  no-ABI-reentry rule, URL redaction). Last in merge order: the S5–S10
  alloc/thread discipline it builds on must be proven first (§1e stands).
  → **LANDED (`agent/s9s12`):** `engine_stream_cb_add_ro` + AVIO bridge,
  `node.c` +22 end-to-end (117/117), §7 matrix green.
- **S11 render parity:** the pull-model divergence stands until conditions
  (a)–(d) all hold; the retiring entry cites measured evidence, not intent.

---

## §4 — Open questions (resolve before / during the slices that need them)

1. **Q1 — `mpv_command` argv edge semantics (S3, mpv `:908–946`).**
   Empty-args command? `argv[0]` NULL? mpv returns `MPV_ERROR_INVALID_PARAMETER`;
   we return `-100`. Trivial, but assert both in the S3 unit test so the
   divergence is pinned, not accidental.
2. **Q2 — OSD string ground truth (S8, mpv `:1159`).** `time-pos` OSD format,
   `volume` percent rendering, and chapter-aware position formats must be read
   off mpv behaviour on a real file (not headers) before freezing our display
   rules. Owner of the answer: whoever takes S8, with a fixture + `mpv` binary
   comparison note in the slice PR.
   → **RESOLVED (S8, 2026-10-10, evidence in mpv source — stronger than a
   binary spot-check, which would print the same fixed formats):** OSD strings
   go through `M_PROPERTY_PRINT` with fallback to the option type's
   `pretty_print` (`options/m_property.c:146-154`); time renders via
   `pretty_print_time` = `mp_format_time(t, false)` = `%H:%M:%S`, no fractions
   (`common/common.c:92`, `options/m_option.c:2905`); `volume` honours its
   PRINT override `"%.f"` (`player/command.c:1760`) with the `%` glyph living
   in the OSD *template* (`command.c:5099`), not the property string; `speed`
   falls back to `pretty_print_double` (`%.4f` trimmed); flags print
   `yes`/`no`. Frozen as `format_osd_time` / `format_osd_speed` /
   `property_osd_string` in `ffi/src/lib.rs`, pinned by unit + `playlist.c`
   OSD asserts.
3. **Q3 — Async-model fit with the one-threading-model rule (S10).** mpv's
   async replies ride a core thread our design forbids
   (`ffi/src/playback.rs` owns all threads; no background advance/notify
   thread — plan-15 §4a precedent). Candidate answer: async externs enqueue to
   the calling thread's next `wait_event` via the S7 wake slot (no new
   thread), with documented synchronous dispatch. If that fails review, S10
   stays post-1.0 indefinitely — the sync path is complete without it.
   → **RESOLVED (gate, 2026-10-10): candidate APPROVED WITH CONDITIONS**
   (`04-decisions.md` 2026-10-10 async gate — reserve-first, command-only
   abort, no ordering, sync stays fast path). S10 proceeds to slice
   sequencing; the "stays post-1.0" fallback is retired.
4. **Q4 — `HOOK` timeout value (S9, mpv `:1821–1840`).** mpv blocks the hook
   point until `mpv_hook_continue`; we bound it. Candidate: 5 s (matches our
   C-harness `wait_event` timeout idiom), then auto-continue + `WARNING`.
   Confirm in the S9 decision entry; the soak test pins whatever is chosen.
   → **RESOLVED (gate, 2026-10-10): 5 s bound confirmed**
   (`04-decisions.md` 2026-10-10 hooks gate — with a correction: the harness
   polls at 0.05/0.25 s, so 5 s is a liveness bound of its own, below the
   30 s `ENTRY_TIMEOUT`, not an idiom copy). Soak test pins it.
5. **Q5 — `END_FILE` reason payload (S8, mpv `:1286–1290` + `mpv_event_end_file`
   `:1505–1530`).** Our `END_OF_FILE` carries no reason. If S8 finds a
   consumer distinguishing EOF vs error-stop vs redirect, add a reason code to
   the union's reserved space (layout already reserves 64 B, `engine.h:221`) —
   else leave it. Decide during S8 spec, not after.
   → **RESOLVED (S8, 2026-10-10): left as EOF-means-EOF.** No consumer
   distinguishes the cases: natural EOF stays a bare `END_OF_FILE`; load
   failures travel via the return code + `last_error` (with `START_FILE`
   already sent — documented in `load_path`); playlist-advance failures push
   `Error` behind the in-hand `END_OF_FILE` (pre-existing 0.7 contract). The
   union keeps its 64 B reserve, so a reason code can be added additively if a
   consumer ever proves need.
6. **Q6 — `get_wakeup_pipe` portability (S7, mpv `:1902`).** `eventfd` is
   Linux-only; macOS/Windows need `pipe` + `WSAEvent` equivalents. S7 ships
   Linux-first with the other-OS primitives as follow-up rows in the same
   slice PR (no second slice — the extern signature is fixed once).
   → **RESOLVED (S7, 2026-10-10, evidence in mpv source): Unix `pipe`
   (libc `pipe` + `O_NONBLOCK` + `FD_CLOEXEC`), created lazily like mpv
   (`osdep/io.c:141`, `player/client.c:1934-1942`) — NOT `eventfd`, which is
   Linux-only with no benefit over the pipe mpv already uses on every Unix
   (macOS included via the same path). Windows named-pipe equivalent is a
   documented follow-up; the extern signature is fixed so no second slice is
   needed. Non-Unix returns `-1` (mpv returns `-1` on Windows too).**
7. **Q7 — NODE string ownership across `command_ret` results (S5/S6, mpv
   `:857–880`).** mpv result NODEs mix library-owned and caller-owned memory;
   our rule is uniform (library allocates, caller frees — the 0.6 contract).
   Verify no mpv caller-visible case breaks under the uniform rule; if one
   does, document the single exception in S6 rather than complicating S5.
   → **RESOLVED (S6): uniform rule holds, no exception.** 0.8 commands return
   status only, so the empty-MAP result is library-allocated like every other
   out-node (freed with `engine_free_node_contents`); no caller-owned memory
   crosses in either direction (inbound NODEs are copied-then-used, never
   freed).

---

## §5 — Implementation order (checklist)

- [x] Inventory verified against `../mpv` + tree at `4c69040` (2026-10-10;
      §0 corrections recorded, not silently absorbed).
- [x] S1 names (`event.rs` table + 3 externs + header regen + `smoke.c` asserts).
- [x] S2 `del_property` (setter-table arm + `props.c` round-trip).
- [x] S3 `command_argv` (join + delegate + `smoke.c` asserts).
- [x] S4 time (clock read + 2 externs + `smoke.c` asserts).
- [x] S5 NODE core (`core/src/node.rs` + free + event_to_node + NEW `node.c`).
- [x] S6 command_node/ret (`node.c` extension).
- [x] S7 wakeup + mask (`event.rs` slot + 4 externs + `eof.c` extension).
- [x] S8 lifecycle/reconfig + OSD (`playback.rs` push sites + `playlist.c` extension).
- [x] §3 decision entries for S9/S10/S12a/S12b (all four gates landed in `04-decisions.md` 2026-10-10).
- [x] S9 hooks + S10 async + S12a log tap + S12b custom protocols (all landed; S11 when (a)–(d) hold).
- [ ] Each slice: §7-style verification matrix green
      (`cargo check --workspace --no-default-features`,
      `--all-targets`, `cargo test --workspace --no-default-features`,
      full-feature baseline check, `ffi/tests/c/run.sh` ALL GREEN,
      `cargo xtask check-header`) + PR verification table
      (`13-parallel-agents.md` evidence rule); status docs (`02`, `09`) updated
      in the same PR per session discipline.

---

## Ledger: mpv test-harness ports (from `docs/16-libmpv-parity.md`, closed)

> **DOCS-ONLY plan.** Branch `agent/testplan` (worktree `../avio-testplan`),
> written against main @ `64927b0` (full `client.h` coverage merged) and
> `../mpv/` @ the same date. This file is the ledger the porting agents
> should have had: every `../mpv/test/` program surveyed, verdict
> PORTABLE-YES / PARTIAL / NO, exact target + fixture + size per row.
> **This doc ports nothing and implements nothing.** Sibling agents own the
> code: `core/tests/mpv_ports_*`, new audio+decode test files,
> `ffi/tests/c/mpv_*.c` + `run.sh` loops. Rows in their scope are marked
> CLAIMED below — the requirements here are still normative for them.

## §0 — Upstream inventory (verified, not assumed)

`../mpv/test/` contains **22 test programs** (each a `main()`), 5 helper
sources, `meson.build` (221 lines), `samples/` and `ref/`.

`test()` registrations in `meson.build`:

| Group | Entries | Gate |
|---|---|---|
| Always: chmap, swresample, gl-video, json, linked-list, timer, format, language, codepoint-width, paths | 10 | none |
| avio-crypto | 1 | `features['libcurl']` |
| libmpv file-loading, lavfi-complex, options, encode | 4 | `get_option('libmpv')` |
| libmpv-lifetime | 1 | libmpv + shared lib only |
| track-selection matrix (`samples/meson.build` foreach) | 13 | libmpv + ffmpeg ≥ 6.1 CLI |
| sdh-filter matrix ×2 (default + `_harder`) | 8 | libmpv + ffmpeg ≥ 6.1 CLI |
| img-format, scale-sws (+repack, +scale-zimg if `features['zimg']`) | 2–4 | libavutil version window (ffmpeg6/7/8 refdirs) |
| **Max total `test()` invocations** | **41** | |

`samples/`: `meson.build` (7.3 KB — **recipes, not blobs**), 5 tiny `.srt`
files (72–109 B each: `sub.srt`, `sdh_default/mixed/all/mismatch.srt`),
`img_sub.idx` (516 B) + `img_sub.sub` (4 KB, vobsub fixture for the
multiprogram `.ts`). All 13 `.mkv` + 1 `.ts` + 4 sdh `.mkv` samples are
**meson `custom_target`s generated at build time** from `ffmpeg lavfi`
(`testsrc` 1280x720 + `sine` + `-c copy` muxing) — zero committed media.

`ref/`: per-FFmpeg-version snapshot dirs `ffmpeg6/` (160 KB), `ffmpeg7/`
(160 KB), `ffmpeg8/` (180 KB): `img_formats.txt` (98–113 KB),
`repack.txt` (22–24 KB), `draw_bmp.txt` (20–22 KB), `zimg_formats.txt`
(11–13 KB); plus `repack_sws.log` / `repack_zimg.log` refs (334 B each,
compared name-for-name against `test/out/../<name>.log`).

Helpers (not tests, no rows): `test_utils.c/h` (assert macros that `abort()`
on failure + `test_open_out` + `assert_text_files_equal`), `img_utils.c/h`
(`init_imgfmts_list` — sorted list of all valid imgfmts),
`scale_test.c/h` (shared repack round-trip driver), `libmpv_common.h`
(client-harness prelude: `fail()`, `wrap_wait_event` that fails on any
error-level log, `check_*` property helpers, `initialize()` with
`vo=null ao=null`, `reload_file()`).

Our baseline (verified, grounds the "mapped-to" column; updated 2026-10-11): `ENGINE_EVENT_*`
0–18, `ENGINE_PROPERTY_*` 1–17 (`track-list`/`track-count` real since the chapters slice;
`current-tracks` still absent);
`decode/src/demux.rs` has `TrackKind`/`TrackEntry`/`StreamInfo` with language
tags, now read by the `track-list` NODE builder;
`audio/src/lib.rs` has `SampleFormat`/`AudioFormat`/`NullBackend`, **no
chmap type**; no zimg dependency anywhere; C-harness rule
(`ffi/tests/c/AGENTS.md`): new binary ⇒ extend `run.sh` compile+run loops.

Row counts: **YES 4 / PARTIAL 10 / NO 8** (of 22).

## §1 — Ledger

Verdict meanings: **YES** = pure logic with a real or clearly-addable Avio
analog — port it. **PARTIAL** = portable core + non-portable shell, or
portable logic with no consumer yet — port the stated subset / park as spec.
**NO** = do not port — rationale in §5.

| # | mpv test (LOC) | mpv source under test | Verdict | Target location | Mapped-to Avio API | Fixture | Size | Claim |
|---|---|---|---|---|---|---|---|---|
| 1 | `json.c` (95) | `misc/json.c`, `misc/node.c` (mpv-node JSON parse/write) | **YES** | `core/tests/mpv_ports_json.rs` | `core/src/node.rs` (JSON-equivalent round-trip of our node type) | none (inline strings) | S | CLAIMED-core |
| 2 | `language.c` (129) | `misc/language.c` (`mp_match_lang`, `mp_guess_lang_from_filename`) | **YES** (deferred consumer) | new `core` lang module + `core/tests/mpv_ports_language.rs` | future track-selection (`alang`/`slang`, filename lang-guess per `docs/10-subtitle-design.md`) | none (inline table) | M | LANDED-core |
| 3 | `chmap.c` (212) | `audio/chmap.c`, `chmap_avchannel.c`, `chmap_sel.c` (+ libavutil layouts) | **YES** (needs new type) | new `audio` chmap module + new audio test file | `AudioFormat` negotiation (`audio/src/lib.rs`); `AVChannelLayout` round-trip behind `ffmpeg` feature | none (layout strings) | M | CLAIMED-audio |
| 4 | `libmpv_test_file_loading.c` (65) | libmpv client: `loadfile` → `FILE_LOADED` → `END_FILE` | **YES** (already covered) | no new file — note equivalence in `ffi/tests/c/README.md` | `engine_load_file` + `engine_wait_event` (existing `smoke.c`) | lavfi regen (existing recipe) | S | CLAIMED-ffi |
| 5 | `linked_list.c` (160) | `misc/linked_list.h` (intrusive `LL_*` macros) | **PARTIAL** | `core/tests/mpv_ports_collections.rs` **iff** an intrusive-list analog exists; else drop | Rust `VecDeque`/slab used by `PlaylistQueue`/`EventBus` — port as ordering-behavior tests of the real container, NOT a macro transliteration | none | S | CLAIMED-core |
| 6 | `timer.c` (40) | `osdep/timer.c` (`mp_time_ns/sec`, `mp_time_ns_add` saturation) | **PARTIAL** | `core/tests/mpv_ports_clock.rs` | `core/src/clock.rs` monotonic epoch: port arithmetic/saturation rows exactly; timekeeping rows with loose bounds (no 10 ms exactness) | none | S | CLAIMED-core |
| 7 | `format.c` (99) | `common/common.c` (`mp_format_double`: precision/percent/plus/inf) | **PARTIAL** | `core/tests/mpv_ports_format.rs` if helper added to `core`; else extend `ffi/tests/c` OSD checks | `engine_get_property_osd_string` Q2 rules (S8: `H:MM:SS`, `%.0f` volume, trimmed `%.4f` speed) — port as behavior cases against OUR rules, not `mp_format_double` verbatim | none | S | CLAIMED-core (boundary w/ ffi — see §3) |
| 8 | `paths.c` (151) | `options/path.c` (join/abs/normalize/basename/dirname) | **PARTIAL** | `core/tests/mpv_ports_paths.rs` **iff** a path-normalize helper lands in `core`; else drop (`std::path` covers it) | Unix subset only; `#if HAVE_DOS_PATHS` rows NEVER (no Windows target) | none | S | CLAIMED-core |
| 9 | `swresample.c` (1209) | `filters/f_swresample.c` + `mp_filter` graph + `audio/aframe.c` | **PARTIAL** | new audio test file: `check_reference` table ONLY (see §2) | our mix path is rubato-based (`docs/08-audio-design.md`), not swresample — hand-computed downmix coefficients become the spec IF downmix lands; the filter-driver harness does NOT port (no `mp_filter` graph) | none (synthetic samples) | L | CLAIMED-audio |
| 10 | `libmpv_test_options.c` (139) | client options/properties round-trip | **PARTIAL** | extend `ffi/tests/c/mpv_options.c` (new) | existing props (`volume`/`speed`/`mute`/string props) — port the set→get→typed-read pattern; `screen-name`/`cursor-autohide`/`sub-pos`/`window-scale` rows have NO analog (vo/frontend) and are cut | none | S | CLAIMED-ffi |
| 11 | `libmpv_lifetime.c` (133) | libmpv create→load→destroy × dlopen cycles (+LSAN) | **PARTIAL** | `ffi/tests/c/mpv_lifetime.c` (new) | `engine_create`/`engine_load_file`/`engine_destroy` repeat cycles; NO `dlopen` in-harness (CI ASAN covers leaks); `MESON_EXE_WRAPPER`-skip pattern → headless-skip pattern | lavfi `yuvtestsrc`-equivalent regen | S | CLAIMED-ffi |
| 12 | `libmpv_test_track_selection.c` (539) | client track selection: dispositions, alang/slang, editions, programs | **PARTIAL** (deferred, biggest value) | `ffi/tests/c/mpv_track_selection.c` (new) + fixture-matrix recipe in `run.sh` | `TrackEntry` plumbing (`decode/src/demux.rs`) → future `track-list`/`current-tracks` properties; assertion matrix (§2) is the acceptance spec for that future slice | **regen-only**: lavfi `testsrc`+`sine`+`-c copy` matrix per `samples/meson.build` (13 mkv + multiprogrm ts); commit the 5 tiny `.srt` + recipe, NEVER outputs | L | CLAIMED-ffi (+decode reader in sequence) |
| 13 | `libmpv_test_sdh_filter.c` (104) | `sub-filter-sdh` subtitle filter | **PARTIAL** (deferred) | future sub-pipeline test (decode or ffi — owner TBD at sub-slice) | no sub pipeline yet (`docs/10-subtitle-design.md`); 8-cell expectation table (§2) is the acceptance spec | 4 tiny `.srt` committable as text; audio+mkv muxed at test time via lavfi | S | CLAIMED-ffi (fixture), spec parked |
| 14 | `codepoint_width.c` (103) | `misc/codepoint_width.c` (`term_disp_width`: grapheme/ANSI/width) | **PARTIAL** (no consumer) | PARKED — no file until a terminal/OSD consumer exists | no terminal OSD in a libmpv-shape library; table preserved here as spec (§2) | none | S–M | unclaimed |
| 15 | `avio_crypto.c` (216) | `demux/avio_crypto.c` (AES-CBC AVIO decrypt, HLS keys) | **NO** | — | no HLS/crypto surface; `engine_stream_cb_add_ro` registry is read-only by design | n/a | — | (would be decode; do not claim) |
| 16 | `gl_video.c` (25) | `video/out/gpu/utils.c` (`gl_video_scale_ambient_lux`) | **NO** | — | GPU/vo concept; no ambient-lux consumer; headless VM can't validate (§5) | n/a | — | — |
| 17 | `img_format.c` (223) | `video/img_format.c` + fmt-conversion + mp_image | **NO** | — | no imgfmt registry (we use `AVPixelFormat` directly); 98–113 KB per-version snapshots are version-fragile by design (§5) | n/a | — | — |
| 18 | `repack.c` (554) | `video/repack.c` + `sub/draw_bmp.c` | **NO** | — | hand-rolled pixel repacker = exactly what bind-don't-roll forbids; zimg cross-check needs a display pipeline (§5) | n/a | — | — |
| 19 | `scale_sws.c` (42) + `scale_test.c/h` | `video/sws_utils.c` via shared driver | **NO** | — | duplicates FFmpeg's own swscale tests; PNG-dump exact-compare needs an encoder path we don't have (§5) | n/a | — | — |
| 20 | `scale_zimg.c` (56) | `video/zimg.c` | **NO** | — | zimg is not a dependency; adopting it needs a `04-decisions.md` entry first (§5) | n/a | — | — |
| 21 | `libmpv_test_lavfi_complex.c` (71) | lavfi-complex filter-graph compositing via client | **NO** | — | no filter-graph/compositor API; needs full player loop + vo (§5) | n/a | — | — |
| 22 | `libmpv_encode.c` (121) | encode-to-file (`o`/`of`/`end` + lavfi load) | **NO** | — | encoding is outside the playback-library product shape (§5) | n/a | — | — |

## §2 — Exact port requirements per CLAIMED row

Sibling agents: behavior-equivalence, not line translation (§3). Case tables
below are normative — same inputs, same expected outputs, our harness shape.

**Row 1 — json.** Port all 22 `entries[]` rows (`json.c:41–72`) including the
6 `expect_fail` rows and the 5 non-standard-extension rows (`[1,2,]`,
`{a:"b"}`, `{a="b"}`, `{a ="b"}`, `{_a12="b"}`): parse → re-serialize to the
exact `out_txt` → deep-compare against the `out_data` node. Drop the
`talloc`/`MAX_JSON_DEPTH` scaffolding; use our node type + `#[test]`
functions (one per group: scalars, arrays, maps, failures, extensions).
Unicode row (`a\u2c29` → `aⰩ`) must survive byte-exact.

**Row 2 — language.** Port the full `mp_match_lang` table (`language.c:29–56`,
28 rows incl. NULL/empty edges) against whatever lang-match fn the new module
exposes, and the full `TEST_LANG_GUESS` table (`:70–126`, ~60 rows across
`.`, `[]`, `()` styles + `hi/sdh/forced/default` flag combos) against the new
filename-guess fn. Keep mpv's scoring constants (`INT_MAX`, `-1000`
etc.) only if our matcher adopts them — otherwise assert *selection
outcomes*, and note the divergence here. No fixture.

**Row 3 — chmap.** Port in two layers: (a) the `test_sel` fallback table
(`chmap.c:158–198`, ~20 rows incl. `na-` layouts and `diffn` checks `:202–206`)
against the new module — layout strings identical; (b) the
AVChannelLayout round-trip loops (`:68–150`, iterate *all* builtin/standard
layouts, tolerate only `>MP_NUM_CHANNELS`) behind the `ffmpeg` feature flag,
printing per-layout results like upstream (loop must not fail silent).
`mp_chmap_set_unknown` 2-ch + `sel_fallback` refusal (`:172–178`) ports as
unknown-layout passthrough cases.

**Row 4 — file_loading.** No code. Add a 3-line equivalence note to
`ffi/tests/c/README.md` (smoke.c already does load→`FILE_LOADED`→`END_FILE`;
upstream adds nothing except `vo=null ao=null`, which is our only mode).

**Row 5 — linked_list.** Conditional: survey `PlaylistQueue`
(`core/src/playlist.rs`) and `EventBus` (`core/src/event.rs`) containers
first. If an intrusive/ordering-sensitive container exists, port the
append/prepend/insert-before-after/remove/clear sequences as behavior tests
of THAT container (expected sequences `1,2,4`, `3,5,6,1,4,2` etc. from
`linked_list.c:75–158`). If everything is `VecDeque`, write ordering tests
for the queue and mark this row DONE-dropped — never transliterate `LL_*`
macros into Rust.

**Row 6 — timer.** Port the arithmetic block exactly (`timer.c:31–36`:
`+1.0s`, `DBL_MAX`→`INT64_MAX`, `-1e13`→`1`, overflow-near-`INT64_MAX`
saturation). Timekeeping block (`:13–26`) ports as monotonicity + ordering
asserts only (now ≥ 0, later > earlier, sec/ns consistent) — no sleep-duration
asserts (flaky under parallel `cargo test`).

**Row 7 — format.** Do NOT port `mp_format_double`'s signature. Port its
*case matrix* (values 123.456/123/±inf × precisions 0/2/6 × plus/percent/
trim flags, `format.c:8–96`) as behavior cases against our OSD formatter
**only where our Q2 rules overlap** (volume `%.0f`, speed trimmed `%.4f`,
time `H:MM:SS`); every non-overlapping case goes in a documented
`mpv-diverges` list in the test file, not in asserts. Boundary decision:
if the formatter helper lives in `core`, the test is
`core/tests/mpv_ports_format.rs`; the FFI OSD-string edges stay in
`ffi/tests/c` (owner split by file, no shared edit).

**Row 8 — paths.** Port Unix rows only (`paths.c:46–56,76–92,106–142`):
join/abs/normalize/basename/dirname. Cut all `HAVE_DOS_PATHS` rows. The
`getcwd`-relative `TEST_NORMALIZE(dst, "foo")` case ports with a tempdir, not
the real CWD. If no path helper is planned in `core`, drop the row.

**Row 9 — swresample.** Port `check_reference` (`swresample.c:633–753`)
ONLY: the ~30 hand-computed `{in, out, expected[], mix}` rows with
`VAL(n)=(n)/512` and default/normalize/levels/dolby/limit mixes become a
`#[test]` coefficient table for the future downmix path — assert the
*reference math itself* (recompute `expected_output` equivalently in Rust and
compare against the hardcoded `expected[]` to 1e-9, exactly as upstream
`:744–751` does). Everything else in the file (filter driver `:420–511`,
`cases[]` × rate/format matrix, shuffle/wide/reconfigure/reset/speed/options
loops, `check_unsupported`) does NOT port — document the cut in the test
file header with the reason (no `mp_filter` graph; rubato path per
`docs/08-audio-design.md`).

**Row 10 — options.** New `ffi/tests/c/mpv_options.c`: set→get round-trip per
format (STRING/FLAG/INT64/DOUBLE) over properties that exist
(`volume`,`speed`,`mute` + string props), typed-NODE read of a flag property
(upstream `:107–114` pattern), unknown-property ⇒ `-6` edge. Cut list (no
analog, do not fake): `screen-name`, `save-position-on-quit`,
`cursor-autohide`, `fs-screen-name`, `shuffle`, `sub-pos`, `window-scale`.
Extend `run.sh` loops (compile + run) per `ffi/tests/c/AGENTS.md`.

**Row 11 — lifetime.** New `ffi/tests/c/mpv_lifetime.c`: create → set
options → init → load lavfi → await `START_FILE`/`IDLE` → destroy, nested
repeat loops (upstream `REPEAT 2` shape, keep small for wall time); no
`dlopen`/`dlsym`, no LSAN hooks (CI sanitizers own that). lavfi source
regenerated by recipe, not committed. Extend `run.sh` loops.

**Row 12 — track_selection.** Two artifacts: (a) fixture-matrix recipe
appended to `run.sh` §3 (ffmpeg lavfi `testsrc=duration=2:size=1280x720`
mpeg2video + `sine` flac + `-f srt -i sub.srt -c copy` with the exact
`-metadata`/`-disposition`/`-map`/`-program` args from
`samples/meson.build`, outputs under `target/c-harness/fixtures/`);
(b) new `ffi/tests/c/mpv_track_selection.c` implementing the per-file
assertion branches (`libmpv_test_track_selection.c:99–507`) against
`engine_*` track properties **once those exist** — until then, land (a) +
a skipped/ignored test skeleton carrying the full branch matrix as comments,
so the future slice is mechanical. `locale*.mkv` branches keep the
`LANG=C` env + English-locale skip (upstream `:515–520`, exit 77 →
our skip pattern). Commit the 5 tiny `.srt` + `img_sub.idx` (text, ~5 KB
total) if fixtures-in-repo are ever needed; default is regen.

**Row 13 — sdh_filter.** Park the 8-cell expectation table
(`libmpv_test_sdh_filter.c:40–57`: 4 files × default/harder) verbatim in the
future sub-pipeline owner's doc (or as ignored asserts in the skeleton from
row 12b). Fixture: 4 `.srt` files are committable text; the audio+mkv mux
happens at test time. No work until the sub pipeline slice lands.

**Row 14 — codepoint_width (parked spec).** No owner, no file. Preserved
behavior table (`codepoint_width.c:27–102`): ASCII=1, CJK=2, combining=0-width
join, ZWJ-family/skin-tone/flag sequences=2, `\n`=0, `\t`=8, `\0`=0,
`\r`-resets-line, illegal bytes=width-1-each, ANSI escapes skipped, cut_pos
truncation semantics. Claim it with the future OSD/terminal slice, if any.

## §3 — Port conventions (normative for all sibling agents)

1. **Behavior-equivalence, not line translation.** Same inputs → same
   observable outputs. Never transliterate C idioms (`talloc` contexts,
   `bstr`, `MP_ARRAY_SIZE`, abort-macros) — use owning Rust types.
2. **Rust idioms.** `#[test]` fns (one per upstream group, named after the
   upstream function, e.g. `test_sel_fallback_quad`), `assert_eq!`/`assert!`
   (upstream `abort()` becomes a normal test failure with the case printed —
   keep upstream's `print_conversion`-style case logging so failures name the
   row), table-driven `&[(&str, &str)]` matrices, no `unsafe` except FFI
   edges.
3. **Our error conventions.** Rust unit/integration tests return
   `Result`/panic normally. C harnesses use return codes +
   `engine_last_error` (root AGENTS.md §8 decision) and the existing
   `common.h` wait helpers: drain loops test `== 1` (`== 0` is timeout —
   never invert), observe the mpv in-flight-delivery rule (drain before
   asserting quiet), never assert post-seek PTS proximity
   (`ffi/tests/c/AGENTS.md`).
4. **C-harness vs Rust-unit split** (`ffi/tests/c/AGENTS.md` + crate deltas):
   anything through `engine.h` from outside ⇒ `ffi/tests/c/mpv_*.c` (C11,
   `-Wall -Wextra`, `run.sh` loops extended for every new binary);
   pure logic inside a crate ⇒ that crate's `tests/` (audio/decode) or
   `core/tests/mpv_ports_*` (new dir — `core` has no `tests/` yet, unit
   tests are currently inline `#[cfg(test)]`; the `mpv_ports_*` integration
   files are the first `core/tests/` residents); never add a harness binary
   without the `run.sh` compile+run-loop edit in the same change.
5. **Fixture policy (hard).** NEVER commit `*.mp4/*.mkv/*.webm/*.ts`
   (repo `.gitignore`d + root AGENTS.md). lavfi-generatable ⇒ regen recipe
   in `run.sh` §3 (track-selection matrix included). Text refs ONLY if tiny
   (the 5 `.srt` + `.idx`, ~5 KB); mpv-scale text refs (100+ KB,
   version-pinned) are never vendored — see §5.
6. **Divergence log.** Every ported file carries a header comment listing
   CUT rows (what upstream covers that we deliberately don't) with the
   one-line reason, so the next survey doesn't re-litigate.

## §4 — Infra recommendation: NO new runner

`cargo test` + `ffi/tests/c/run.sh` already cover the whole matrix; adding a
third runner (xtask subcommand, meson shim, shared script) is rejected:

- **Rust side:** `cargo test -p engine-core --no-default-features` (new
  `core/tests/mpv_ports_*`), `cargo test -p engine-audio` (+ `--features
  ffmpeg` for the chmap AVChannelLayout loop), `cargo test -p engine-decode
  --features ffmpeg` — the existing feature-gate pattern already handles the
  ffmpeg-dependent rows. No harness needed: upstream's `test_utils`
  abort-macros map to `#[test]` panics 1:1.
- **C side:** `run.sh` already owns fixture regen + nix-lib discovery +
  compile+run loops; its AGENTS.md rule (new binary ⇒ loop edit) governs
  `mpv_*.c` additions. The only extension needed is a **fixture-matrix
  section** (row 12a recipe) — sketched, not implemented (ffi agents own
  `run.sh`):
  ```sh
  # run.sh §3b (sketch — ffi agent implements): track-selection matrix.
  # For each (name, ffmpeg-args) pair from mpv samples/meson.build:
  #   ffmpeg -v error -y -f lavfi -i testsrc=duration=2:size=1280x720 \
  #     -f lavfi -i sine=frequency=1000:duration=2 -f srt -i $FIX/src.srt \
  #     -c copy <per-sample -map/-metadata/-disposition> $FIX/<name>
  # + sdh_* (audio+srt→mkv) + multiprograms.ts (video+vobsub→ts, -program maps).
  # Gate: skip matrix (print SKIP) when ffmpeg CLI < 6.1, mirroring meson's
  # version gate; small-file asserts (`-s` non-empty) per output like §3.
  ```
- **Explicitly not built:** per-FFmpeg-version ref dirs (mpv's
  `ref/ffmpeg{6,7,8}/`); snapshot-diff harnesses (`assert_text_files_equal`
  pattern); PNG-dump compare; meson `custom_target` equivalents; shared
  xtask test plumbing. Rationale: snapshots pin us to FFmpeg internals we
  deliberately don't own (bind-don't-roll), and every ported row runs green
  headless under the two existing runners.

## §5 — NOT-porting list (with rationale)

| Test | LOC | Rationale (reopen needs a `04-decisions.md` entry + new evidence) |
|---|---|---|
| `gl_video.c` | 25 | GPU `vo` concept (`gl_video_scale_ambient_lux`). No consumer in any gpu-* crate; headless VM cannot validate beyond constant-folding. Revisit if an ambient-lux OSD feature is ever specified. |
| `scale_zimg.c` (+`scale_test` driver use) | 56 | zimg is not a dependency. Adopting it relitigates the settled ecosystem verdicts (`04-decisions.md` 2026-10 binding entries). |
| `scale_sws.c` | 42 | Duplicates FFmpeg's own swscale tests; the PNG-dump exact-pixel-compare needs an image-writer/encoder path outside our product shape. swscale is bound, not reimplemented. |
| `img_format.c` | 223 | No imgfmt registry to snapshot (we use `AVPixelFormat` directly). The 98–113 KB per-version ref files exist because FFmpeg adds formats — porting them makes us track FFmpeg internals release-by-release. |
| `repack.c` | 554 | Two cuts: pixel-repack tables (hand-rolled SIMD-style algorithms — bind-don't-roll forbids reimplementation; swscale/zimg own this) and `draw_bmp` OSD-bitmap matrix (no OSD compositor yet; claim with a future sub/OSD slice if one needs it, not before). |
| `avio_crypto.c` | 216 | AES-CBC AVIO decrypt exists only for HLS key retrieval. No HLS, no crypto surface, libcurl-gated upstream; our stream-cb registry is read-only by design (S12b). Revisit if HLS lands. |
| `libmpv_test_lavfi_complex.c` | 71 | lavfi-complex is vo/player-loop compositing (`[vid1][vid2]vstack[vo]`). No filter-graph API in the product shape; needs display + full player loop. |
| `libmpv_encode.c` | 121 | Encode-to-file (`o`/`of` options) is outside the playback-library shape (frontends/ffmpeg own encoding). |

Cut (not dropped) subsets of PORTED files, for the record: swresample's
driver+matrix loops (~1100 of 1209 lines — no filter graph); options'
vo/frontend rows (7 names); paths' DOS rows; timer's sleep-duration asserts;
format's non-overlapping precision matrix (parked as `mpv-diverges`).

## §6 — Suggested sibling sequencing

> Historical: wave 1 followed this order; the outcome is recorded in §7.

1. core agents first (rows 1,2,5,6,7,8 — no cross-crate deps; row 2's new
   module needs no FFI hotspot touch).
2. audio agents next (rows 3,9 — new module + test files, no hotspot).
3. ffi agents last for 10,11 (new `mpv_*.c` + `run.sh` loops) and the row-12
   fixture recipe + skeleton; rows 12b/13 assertions unblock only when a
   future slice adds track-list/sub properties (hotspot-sequenced then).
4. Merge order: smallest diff first per `docs/13-parallel-agents.md`; every
   change keeps `cargo check --workspace --all-targets
   --features linux-vaapi-vulkan,libplacebo` green + `cargo xtask
   check-header` green (no ABI change expected from any row here).

## §7 — Wave-1 landing record (2026-10-11)

Wave 1 executed per §6. Landed vs ledger:

| Row | Status |
|---|---|
| 1 json, 5 linked_list, 6 timer, 7 format, 8 paths | LANDED as `core/tests/mpv_ports_{json,collections,clock,format,paths}.rs` (22 tests) |
| 3 chmap, 9 swresample | LANDED as `audio/tests/mpv_{chmap,swresample}.rs` (+ pre-existing `mpv_language.rs` subset); chmap as behaviour model over channel counts, AVChannelLayout loops cut per header |
| 4 file_loading, 10 options, 11 lifetime, 21 lavfi_complex, 12 track_selection | LANDED as `ffi/tests/c/mpv_*.c` (98 static CHECK sites; all `run.sh` binaries green). Row 21 landed as input-side port (documented override of its NO verdict); row 12 with real `track-list` rows 18/23 since kinds 16–17 |
| 17 img_format, 18 repack | LANDED as `decode/tests/mpv_{img_format,repack}.rs` (ffmpeg-gated tables; execution override of their NO verdicts, audit-blessed) |
| 2 language | LANDED as `core/src/lang.rs` (module, full tables, inline tests) + `core/tests/mpv_ports_language.rs` (28 match + 53 guess file-form rows via the public `engine_core::lang` API); `audio/tests/mpv_language.rs` local subset duplicate deleted, rewired to the canonical import |
| 13 sdh_filter, 14 codepoint_width | PARKED specs, no files (unchanged) |
| 15 avio_crypto, 16 gl_video, 19 scale_sws, 20 scale_zimg, 22 encode | NOT ported, standing (§5) |

Leftovers closed this wave: row-2 file-form test (LANDED via `agent/lang`),
row-4 README equivalence note + row-12a `run.sh` §3b fixture-matrix recipe
(LANDED on `agent/ledger`: regen-only 12-mkv + ts + 4-sdh matrix per
`samples/meson.build`; default subset of 5, full behind `FULL_MATRIX=1`;
ffmpeg < 6.1 SKIP gate). No open ledger file work remains.
