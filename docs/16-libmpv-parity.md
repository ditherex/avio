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

Roll-up of the 45 `client.h` functions: **15 COVERED** (incl. documented
partials/equivalents), **25 GAP-planned** (slices S1–S10 + S12a below), **5
OUT-OF-SCOPE** (§3). Events 19: **7 COVERED**, **9 GAP-planned**, **3
OUT-OF-SCOPE**. `render.h`: **0 covered by design** (deliberate divergence,
§1c/S11).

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
| 4 | `mpv_client_name` (:408) | GAP-planned → **S1** (`0.8`) | trivial: single ctx ⇒ static name string; no core work |
| 5 | `mpv_client_id` (:425) | GAP-planned → **S1** (`0.8`) | trivial: single ctx ⇒ constant id; no core work |
| 6 | `mpv_create` (:481) | COVERED `[partial]` | `engine_create` (`ffi/src/lib.rs:822`); partial: ours creates ready-to-configure (no separate `initialize` gate — see row 7) |
| 7 | `mpv_initialize` (:503) | COVERED `[partial]` | `engine_init_renderer` (`ffi/src/lib.rs:866`); partial: init covers the render pipeline only; core needs no init call |
| 8 | `mpv_destroy` (:515) | COVERED | `engine_destroy` (`ffi/src/lib.rs:840`) |
| 9 | `mpv_terminate_destroy` (:542) | COVERED `[equiv]` | `engine_destroy` (`ffi/src/lib.rs:840`); single-ctx ⇒ terminate ≡ destroy (no other clients to disconnect) |
| 10 | `mpv_create_client` (:568) | OUT-OF-SCOPE | multi-client; §3a |
| 11 | `mpv_create_weak_client` (:582) | OUT-OF-SCOPE | multi-client; §3a |
| 12 | `mpv_load_config_file` (:602) | OUT-OF-SCOPE | config-frontend NEVER; §3b |
| 13 | `mpv_get_time_ns` (:618) | GAP-planned → **S4** (`0.8`) | `core/src/clock.rs` read + thin extern; no core work |
| 14 | `mpv_get_time_us` (:623) | GAP-planned → **S4** (`0.8`) | same slice as row 13 |
| 15 | `mpv_free_node_contents` (:857) | GAP-planned → **S5** (`0.8`, NODE core) | needs the `EngineNode` ABI type first; frees what S5/S6 allocate |
| 16 | `mpv_set_option` (:883) | OUT-OF-SCOPE | full option layer cut; §3b (reopen hook documented there) |
| 17 | `mpv_set_option_string` (:892) | OUT-OF-SCOPE | same as row 16 |
| 18 | `mpv_command` (argv, :908) | GAP-planned → **S3** (`0.8`) | argv→string bridge over `engine_command` (`ffi/src/lib.rs:1634`); no NODE |
| 19 | `mpv_command_node` (:948) | GAP-planned → **S6** (`0.8`, needs S5) | NODE in/out; command table shared with `engine_command` |
| 20 | `mpv_command_ret` (:964) | GAP-planned → **S6** (`0.8`, needs S5) | argv in, NODE result out |
| 21 | `mpv_command_string` (:973) | COVERED | `engine_command` (`ffi/src/lib.rs:1634`; `command.c:7485` table cited in its doc comment) |
| 22 | `mpv_command_async` (:995) | GAP-planned → **S10** (`post-1.0`) | async family; §3 gate applies |
| 23 | `mpv_command_node_async` (:1012) | GAP-planned → **S10** (`post-1.0`) | same slice |
| 24 | `mpv_abort_async_command` (:1045) | GAP-planned → **S10** (`post-1.0`) | same slice (cancellation table) |
| 25 | `mpv_set_property` (:1078) | COVERED | `engine_set_property` (`ffi/src/lib.rs:1579`; `client.c:1311` cited) |
| 26 | `mpv_set_property_string` (:1086) | COVERED | `engine_set_property_string` (`ffi/src/lib.rs:1759`; `client.c:1345` cited) |
| 27 | `mpv_del_property` (:1096) | GAP-planned → **S2** (`0.8`) | setter-table one-liner; `04-decisions.md` already proposed folding it in (2026-10 async entry) |
| 28 | `mpv_set_property_async` (:1113) | GAP-planned → **S10** (`post-1.0`) | same slice |
| 29 | `mpv_get_property` (:1134) | COVERED `[partial]` | `engine_get_property` (`ffi/src/lib.rs:1480`) + `_string` (`:1703`) + `_format` (`:1670`); partial: DOUBLE/FLAG/STRING only, no NODE/INT64 read |
| 30 | `mpv_get_property_string` (:1150) | COVERED | `engine_get_property_string` (`ffi/src/lib.rs:1703`; `client.c:1493` cited) |
| 31 | `mpv_get_property_osd_string` (:1159) | GAP-planned → **S8** (`0.8`, needs OSD-format decision) | `ENGINE_FORMAT_OSD_STRING` reserved with no producers; needs display-format rules per property |
| 32 | `mpv_get_property_async` (:1173) | GAP-planned → **S10** (`post-1.0`) | same slice |
| 33 | `mpv_observe_property` (:1231) | COVERED | `engine_observe_property` (`ffi/src/lib.rs:1516`; registry `core/src/property.rs`, initial-event + `to_bits` change detection) |
| 34 | `mpv_unobserve_property` (:1244) | COVERED | `engine_unobserve_property` (`ffi/src/lib.rs:1556`; id `0` removes all, `client.c:1576–1594` parity) |
| 35 | `mpv_event_name` (:1392) | GAP-planned → **S1** (`0.8`) | trivial static table over the 9 `ENGINE_EVENT_*`; unknown ⇒ NULL |
| 36 | `mpv_event_to_node` (:1655) | GAP-planned → **S5** (`0.8`, NODE core) | serialises our `engine_event_t` into NODE; test against every event variant |
| 37 | `mpv_request_event` (:1671) | GAP-planned → **S7** (`0.8`) | per-event enable mask checked in `engine_wait_event` mapping (`ffi/src/lib.rs:1924`); default-on for today's 9 |
| 38 | `mpv_request_log_messages` (:1687) | GAP-planned → **S12a** (`post-1.0`, decision-gated) | `tracing` bridge + `LOG_MESSAGE` event; `04-decisions.md` keeps it out until a consumer proves need |
| 39 | `mpv_wait_event` (:1720) | COVERED | `engine_wait_event` (`ffi/src/lib.rs:1924`; returns 1/0/neg, `*mut` ctx for 0.7 auto-advance) |
| 40 | `mpv_wakeup` (:1735) | GAP-planned → **S7** (`0.8`) | interrupt the blocking `wait_event` (our bus already supports timeout; needs a wake slot distinct from events) |
| 41 | `mpv_set_wakeup_callback` (:1773) | GAP-planned → **S7** (`0.8`) | C callback invoked on push; must not re-enter ABI (document the mpv restriction verbatim) |
| 42 | `mpv_wait_async_requests` (:1784) | GAP-planned → **S10** (`post-1.0`) | no-op until S10 exists; ships in the async slice |
| 43 | `mpv_hook_add` (:1821) | GAP-planned → **S9** (`post-1.0`) | needs hook points in demux/decode + `HOOK` event + continue protocol |
| 44 | `mpv_hook_continue` (:1840) | GAP-planned → **S9** (`post-1.0`) | same slice |
| 45 | `mpv_get_wakeup_pipe` (:1902) | GAP-planned → **S7** (`0.8`, platform-gated) | fd-pollable wakeup; Linux-first (`eventfd`/pipe), other OSes follow their primit
...[truncated 14434 chars]