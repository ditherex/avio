# docs/32 — player-core audit (mpv `player/`, `demux/`, `stream/`, `filters/`, `options/`, `input/`, `include/mpv/`, `common/`, `misc/`)

- Pins verified 2026-10-13: Avio `main @ c531cc9`, mpv ref `@ c3ac7f3` (both `git rev-parse HEAD`).
- Scope: READ-ONLY audit. One new file (this one), no code/docs edits elsewhere, no Cargo/`engine.h` changes.
- Method per dir: one-line role → `docs/25` ruling confirm/dispute → every Avio cite checked at the pin → stub inventory → top-3 behavior re-verdicts.
- Worktree: `../avio-audit-core`, branch `agent/audit-core`.

## Per-dir sections

### 1. `player/` — the playback core (context, playloop, commands, client API impl, track plumbing, scripting, OSD)
- `docs/25` ruling: MIXED — `player/client.c` PORT (handle semantics); `playloop.c`, `command.c`, `audio.c`, `video.c`, `sub.c`, `external_files.c` OUT/REF (semantics compared, code never taken); `lua*`/`javascript*`/`scripting.c`, `configfiles.c`, `osd.c`, `screenshot.c`, `discnav.c`, `main.c`, `clipboard/`, `misc.c` OUT/NEVER.
- Verdict: **CONFIRM with corrections.** The split is honored in the tree (no scripting/OSD/screenshot/discnav/configfiles ports found; `grep -rln mpv_input|keycodes|ipc\.|input\.c core/ decode/ ffi/` empty). But ~15 cite lines in `core/`, `ffi/`, `docs/11`, `TODO.md` point at drifted `command.c`/`playloop.c` line numbers (table moved). Content ports are correct; line numbers are stale. Full list in §10 cite-check table (rows P1–P18).

### 2. `demux/` — container demuxers (lavf, mkv, playlist, cue, EDL, timeline, packets)
- `docs/25` ruling: `demux_lavf.c`, `demux_playlist.c`, `demux_cue.c`, `timeline.c` REF; `*mkv*`, `ebml.c`, `demux_edl.c`, `demux_disc.c`, `demux_libarchive.c` OUT (FFmpeg demuxes).
- Verdict: **CONFIRM with one stale cite.** `decode/src/demux.rs` correctly uses FFmpeg and mirrors only semantics (`und`→no-language `demux_lavf.c:885-887` exact MATCH; `demux_chapter_t` `demux.h:159-165` exact MATCH; `chapter_compare` `demux.c:4377` MATCH). One stale cite: `demux.rs:194` cites `demux_lavf.c:1584-1590` for the chapter fill loop — at the pin that range is the `probeinfo` switch; the chapter loop is `:1610-1615` (row D1).

### 3. `stream/` — stream backends (file, memory, network, custom-callback, protocols)
- `docs/25` ruling: `stream_cb` MIRROR (S12b read-only registry); `network.c`/`stream_curl.c`/`cookies.c`/`dvb*` post-1.0 OUT; cache OUT; disc transports OUT.
- Verdict: **CONFIRM.** `core/src/protocols.rs` + `decode/src/demux.rs:374-497` port the `stream_cb.h` contract with exact cites (`:106` read, `:121-126` seek, `:131-140` size, `:169-190` info table, `:208-215` open, `:233` add_ro, `:56-57` lifetime, `:225-231` duplicate rule — all MATCH); `stream_has_proto` `stream.c:953-965` MATCH (`stream_has_proto` body at `:957-965`, `strcmp` at `:963`). No network/disc/cache ports found. S12b stays read-only as ruled.

### 4. `filters/` (root-level stage) — filter graph, hwtransfer, autoconvert, decoder wrapper
- `docs/25` ruling: REF for Tier-fallback shape (`docs/14`); no filter graph in v1.
- Verdict: **CONFIRM.** No `FilterGraph`/`f_decoder`/`f_hwtransfer`/`autoconvert` port in `core/`/`decode/`/`ffi/` (only two *comment* mentions in `ffi/src/playback.rs:1626,1912` referencing `reset_playback_state → mp_filter_reset` ordering as a sequencing note — no code). No cites to fix because there are no cites; the fence holds.

### 5. `options/` — option/property/config layer (`m_config`, `m_option`, `m_property`, `options.c`)
- `docs/25` ruling: OUT/NEVER (option layer + config files).
- Verdict: **CONFIRM with one weak cite.** No option-layer port (only two comment mentions: `ffi/src/lib.rs:868` `m_option.c` min/step/max note, `:1001,1028,3475` `mp_parse_yes_no`/`m_option.c:2905` format helper — both are leaf-function facts, not layer ports; consistent with REF-case-by-case). `core/src/property.rs:82` cites `options/m_property.c m_property_read_list "count"` — the function exists at `m_property.c:568` (MATCH, line number omitted in cite so nothing to drift).

### 6. `input/` — input dispatch, commands-as-typed, events, IPC, keycodes
- `docs/25` ruling: OUT/NEVER (IPC + keyboard + terminal).
- Verdict: **CONFIRM.** Zero input-layer ports in the tree. `player/command.c` + `input/cmd.c` parity slices are semantics-only (`docs/16`), no code taken. One dead cite found via this area's state machine: `core/src/state.rs:109` references seek coalescing in `handle_seek_command` — **that symbol does not exist** in `player/*.c|*.h` at the pin (row P18; actual names: `queue_seek`, `execute_queued_seek`, `mp_seek`).

### 7. `include/mpv/` — public C API contract (`client.h`, `stream_cb.h`, `render.h`, `render_gl.h`)
- `docs/25` ruling: MIRROR `client.h` (S1–S10 + chapter/track, ABI 0.7) and `stream_cb.h` (S12b); DIVERGED `render.h`/`render_gl.h` (all backends exported instead).
- Verdict: **CONFIRM.** All sampled `client.h` cites MATCH at the pin (`:127-129` reorder, `:117-125` userdata, `:618/623` time, `:1392` event_name, `:1427-1463` log types, `:1671` request_event, `:1684-1692` request_log, `:1902` wakeup pipe, `:1019-1045` abort, `:1790-1845` hooks incl. `:1800-1808` priority). `stream_cb.h` cites all MATCH (§10 rows S1–S8). One weak range: `docs/16:255` cites `client.h:657–765` for `mpv_node` — the struct is at ~`:766+` (range starts in the doc example); harmless, owner should widen to `:657-810`. No render-API cites in area (render divergence lives outside this audit's dirs).

### 8. `common/` — shared core utils (playlist, msg/log levels, tags, stats, recorder, encode)
- `docs/25` ruling: REF case by case (port a table, never a module).
- Verdict: **CONFIRM.** Ports are tables/semantics only: `common/common.h:116-123` `track_flags` MATCH (ported as bit values `core/src/lang.rs:405`); `common/msg.c` level table MATCH (`mp_log_levels` at `:1214-1224`, cited as `:1201-1224` — 13-line lead, content MATCH, row C1 weak); `common/playlist.c:378-383` `playlist_entry_to_index → -1` MATCH (function at `:383-388`, cited range overlaps its doc comment — row C2 weak). `loadfile.c:2281-2294` EOF auto-advance MATCH (exact: `PT_NEXT_ENTRY|PT_ERROR|AT_END_OF_FILE → mp_next_file(+1)`).

### 9. `misc/` — string/path/language/JSON/node/thread utils
- `docs/25` ruling: REF case by case.
- Verdict: **CONFIRM — cleanest area.** Every sampled cite MATCHes exactly: `misc/language.c:33-237` langmap, `:239-250` canonicalize, `:252-299` mp_match_lang, `:301-386` filename guess; `misc/bstr.c:87-142` + `:47-62` + `misc/bstr.h:226-236`; `misc/path_utils.c:42-75/:92-118/:125-166/:185-260/:289-305`; `misc/json.c` + `misc/node.c` ports; `osdep/timer.c:58-68` + `osdep/timer.h:59-70`; `misc/linked_list.h` port. Test tables `test/language.c`, `test/json.c:41-72`, `test/timer.c`, `test/linked_list.c` all present with matching content.

## Cite-check table (Avio → pin @ c3ac7f3)

Legend: MATCH = content at cited lines; STALE = content moved (corrected lines given); WEAK = adjacent/overlapping; DEAD = cited content/symbol absent.

| # | Avio cite | mpv reality at pin | Verdict |
|---|---|---|---|
| P1 | `core/src/property.rs:37` `filename`, `command.c:4614` | `:4614` is clipboard key code; `{"filename", mp_property_filename}` at **`:4661`** | STALE (+47) |
| P2 | `core/src/property.rs:40` `path`, `command.c:4618` | `:4618` is clipboard; `{"path", …}` at **`:4665`** | STALE (+47) |
| P3 | `core/src/property.rs:43` `media-title`, `command.c:4619` | `:4619` is clipboard; `{"media-title", …}` at **`:4666`** | STALE (+47) |
| P4 | `core/src/property.rs:57-58`, `playlist.rs:5`, `docs/11:1145`, `docs/02:136`, `TODO.md:36` `playlist-pos` block `command.c:4722-4728` | `:4722-4728` = chapter-list/track-list/current-tracks/edition-list/playlist/playlist-path; `playlist-pos` entries at **`:4730-4734`** | STALE (+8) |
| P5 | `core/src/property.rs:61` `playlist-count` alias `command.c:4728` | `:4728` = `{"playlist", …}`; alias at **`:4734`** | STALE (+6) |
| P6 | `core/src/property.rs:64` `playlist` `command.c:4723` | `:4723` = track-list row; `{"playlist", …}` at **`:4728`** | STALE (+5) |
| P7 | `core/src/property.rs:71` `track-list` `command.c:4724` | `:4724` = current-tracks row; `{"track-list", …}` at **`:4723`** | STALE (−1) |
| P8 | `core/src/params.rs:10` softvol table `command.c:4609–4693` | that range = clipboard→chapter rows; `softvol_volume` at **`:1777-1781`**, `softvol_gain` at **`:1798-1803`** | STALE (wrong region) |
| P9 | `core/src/params.rs:33` speed `command.c:452` | `:452` = bare `return M_PROPERTY_NOT_IMPLEMENTED`; `mp_property_playback_speed` at **`:454+`** | WEAK (nearest fn +2) |
| P10 | `core/src/clock.rs:94` reset `playloop.c:266` | `:266` = track loop inside `reset_playback_state` (`:253+`); `playback_pts = MP_NOPTS_VALUE` at **`:285`** | STALE (+19, same fn) |
| P11 | `core/src/sync.rs:12` seek-clear `playloop.c:402-403` | `:402-403` = play_dir/external-track lines in `mp_seek` (`:307+`); `clear_audio_output_buffers` at **`:420`**, `reset_playback_state` at **`:422`** | STALE (+18, same fn) |
| P12 | `docs/04` SeekFlush ordering `playloop.c:290` | `:290` blank inside `reset_playback_state`; `mp_seek` at **`:307`**, clear+reset at **`:420-422`** | STALE |
| P13 | `docs/04` SeekComplete `playloop.c:1153` (`handle_playback_restart`) | `:1153` inside `handle_playback_time`; `handle_playback_restart` at **`:1170`** | STALE (+17) |
| P14 | `docs/04`, `ffi/src/playback.rs:102-105` seek clamp `command.c:5953-5960`/`:5960` | `:5953-5960` = thread-pool dispatch; `v = MPMAX(0, len + v)` at **`:6025`** (in `cmd_seek`, `:5986+`) | STALE (+65) |
| P15 | `ffi/src/playback.rs:102-105`, `docs/11:981` clamp `playloop.c:555-569` (`get_playback_time`) | `:555-569` = `get_start_time` tail + `get_current_time`; `get_playback_time` clamp at **`:573-586`** | STALE (+18, adjacent fn) |
| P16 | `docs/11:881` EOF auto-advance `playloop.c:912` | `:912` = `VO_EVENT_AMBIENT_LIGHTING_CHANGED`; EOF-status sites at `:144/:848/:927` (status comparisons, no auto-advance — that logic is `loadfile.c:2281-2294` ✓) | STALE (wrong line; claim survives via loadfile cite) |
| P17 | `docs/11` clusters `command.c:4609/4643/4690`, `:4682–4686` (playlist props), `:4874–4888` (chapter events), `:4648` (metadata), `:7485`/`:7556`/`:7790–7805` (command table), `:1760`/`:5099` (volume/OSD), `:4929–4931` (notify table) | Spot truth: `:4682-4686` = percent/time-pos rows (not playlist); `:4874-4888` = clipboard compat aliases; `:4648` blank; `:7485` mid-handler; `:7790-7805` optdef block; `:5099` = `hr-seek`; `MP_EVENT_CHANGE_PLAYLIST` notify at **`:4935-4936`** (cited `:4929-4931` = cache/WIN rows, −6) | STALE cluster |
| P18 | `core/src/state.rs:109` "seek coalescing in `handle_seek_command`" | No `handle_seek_command` in `player/*.c|*.h` at pin; actual: `queue_seek` / `execute_queued_seek` / `mp_seek` (`playloop.c:307+`) | DEAD (symbol absent) |
| D1 | `decode/src/demux.rs:194` chapters `demux_lavf.c:1584-1590` | `:1584-1590` = probeinfo switch; chapter fill loop at **`:1610-1615`** | STALE (+25) |
| C1 | `core/src/log.rs:18,122` levels `common/msg.c:1201-1224` | `mp_log_levels` table at `:1214-1224` (cited range covers its tail + `mp_mpv_log_levels`) | WEAK (content MATCH) |
| C2 | `docs/11:1145` `common/playlist.c:378–383` | `playlist_entry_to_index → -1` body at `:383-388` (cited range = its doc comment + signature) | WEAK (content MATCH) |
| S1–S8 | `stream_cb.h :106/:121-126/:131-140/:169-190/:208-215/:233/:56-57/:225-231` | All MATCH (`read_fn`, seek, size, info table, open, `mpv_stream_cb_add_ro` at `:233-234`, lifetime, duplicate-`INVALID_PARAMETER` at `:224-226`) | MATCH |
| E1+ | `player/client.c` ~25 cites (`:703-712` reserve, `:730-750` send, `:737-739` mask, `:741-745` choke, `:754-767` reply, `:913-954` wakeup/overflow/hook, `:1074-1084` run_async, `:1253-1255` abort, `:1560` change_ts, `:1576-1594` unobserve, `:1755` flush, `:1871-1936` log, `:1934-1942` pipe, `:2201-2260` protocols, `:375-379` wakeup_cb, `:392-397` wait_async, `:476-479` pipe close) | All sampled lines MATCH content | MATCH |
| H1 | hook cites (`command.c:206-217`, `:273-298` + `compare_hook`, `client.h:1790-1845`, `loadfile.c:1201-1212` + hook points `:1795/:1884/:1896/:1938/:1986/:2109/:2201`) | All MATCH (destroyed-mid-hook auto-continue, INVALID_PARAMETER continue, priority order, indefinite idle, all 7 hook points) | MATCH |
| M1 | `misc/` + `osdep/timer` + `test/` cites (~40) | All MATCH | MATCH |

Pattern: the `command.c` property table drifted **+47 lines** (clipboard block inserted above it) and `playloop.c` helpers drifted **+17–19 lines** since the cites were written (2026-10-10). Content ports are unaffected — this is a cite-hygiene defect, not a behavior defect.

## Stub inventory (area: `core/`, `decode/`, `ffi/`)

| # | Stub | Location | Verdict + reason |
|---|---|---|---|
| T1 | `DecodeError::NotBuilt` gates (no `ffmpeg` feature) | `decode/src/audio.rs:182,287,352`, `demux.rs:682,752,923,974`, `subtitle.rs:447,543,582`, `decoder.rs:988,1016,1047,1079,1264,1358`, `hw_accel.rs:243` | LEGIT — feature-gated, documented in `decode/src/lib.rs:17`; tests skip on `NotBuilt` (`is_not_built` helpers) |
| T2 | Box-gated `#[ignore]` HW proofs | `decode/src/decoder.rs:3213,3226,3596,3614` (Android/MediaCodec, VDPAU), `ffi/src/playback.rs:2566` (lavapipe Vulkan), gpu/interop `#[ignore]`s (out of player-core area, noted only) | LEGIT — each names the required HW/box; fail-closed paths covered by headless tests (`decoder.rs:2789`, `playback.rs:3975`) |
| T3 | Metal/VT `NotBuilt` stubs on Linux | `ffi/src/playback.rs:1019,1033,1096,1108` + contract test `:3975` | LEGIT — Mac-box-owned; helper-vs-import distinction documented |
| T4 | `TODO NEXT-1` review-finding tags | `ffi/src/lib.rs:1536` (panic contract), `:1584` (backend-args audit note, marked closed), `ffi/src/playback.rs:3782` (EOS-marker test) | LEGIT — active cross-refs to a review backlog item, not "not yet X" claims; no contradiction with tree reality |
| T5 | `unimplemented!` / `todo!` macros | none found in `core/`/`decode/`/`ffi/` | CLEAN — nothing to verdict |

No STALE stubs. Pause/play idempotence (the prior audit wave's defect) is confirmed landed: `engine_pause` "no-op if already paused" (`ffi/src/lib.rs:2890`) + `pause_and_play_are_idempotent_success` (`:7122`).

## Top-3 behavior re-verdicts (highest-risk ported behaviors)

### B1 — Event bus: overflow/choke/mask/wakeup/reply (`player/client.c` → `core/src/event.rs`) — MATCH
| mpv | Avio | Verdict |
|---|---|---|
| mask filters at push (`:737-739`) | `push` mask-gates; masked-off drops silently | MATCH |
| `choked=true` on append fail (`:741-745`) | `overflowed` flag set on full push (`event.rs:441`) | MATCH |
| overflow recovery when drained (`:913-925`) | `take_overflow` surfaces marker after drain (`:360-424`) | MATCH |
| `queued_wakeup` cleared even when returning event (`:954`) | documented + implemented (`:357-360`) | MATCH |
| `reserve_reply` requires `!choked` (`:703-712`) | `reserve_reply` fails when overflowed (`:457-461`) | MATCH |
| `send_reply` bypasses mask (`append_event`, `:754-767`) | `push_reply` routes through mask-gated `push` (deliberate, documented at `:479-486`) | DOCUMENTED DIVERGENCE (born-gated replies; reservation still consumed exactly once) |
| lazy wakeup pipe + 1 byte (`:1934-1942`, `osdep/io.c:141`) | lazy Unix pipe, non-blocking+cloexec (`:22-23,:566-567`) | MATCH |

### B2 — Seek: clamp/flush-once/restart (`playloop.c` + `command.c:cmd_seek` → `ffi/src/playback.rs` + `core/src/{clock,sync}.rs`) — MATCH (cites stale, behavior correct)
| mpv | Avio | Verdict |
|---|---|---|
| position clamped `[0, length]` (`get_playback_time`, **`:573-586`**, cited `:555-569`) | `clamp_seek_us` clamps absolute targets to `[0, dur]` (`playback.rs:107-112`); EOF report clamps to length (`:1965-1966`) | MATCH (fix cite P15) |
| negative from-end `MPMAX(0, len+v)` (`cmd_seek`, **`:6025`**, cited `:5960`) | `seconds.max(0.0)` floor + demuxer-side clamp (`:108-111`) | MATCH (fix cite P14); scoping correct — relative seeks bypass clamp in both (mpv `MPSEEK_RELATIVE` path, Avio absolute-only fn) |
| `mp_seek → clear_audio + reset_playback_state` (**`:307-422`**, cited `:290`/`:402-403`) | `do_seek` clears queues then blocking-`send(SeekFlush)` (`:1599-1628`); `SeekFlush` cannot drop (blocking send) | MATCH (fix cites P11/P12) |
| restart notifies once (`handle_playback_restart`, **`:1170`**, cited `:1153`) | `awaiting_seek` latch → exactly one `SeekComplete` on first post-seek frame (`:1694-1696,:1780-1796`), soak-pinned (`:2794-2867`) | MATCH (fix cite P13) |
| clock reset on new file (`playback_pts=NOPTS`, **`reset_playback_state :253+`**, cited `:266`) | `MediaClock::reset` stores `-1` + stops (`clock.rs:94-101`) | MATCH (fix cite P10) |

### B3 — Hooks + playlist-pos + observe (`command.c`/`client.h`/`loadfile.c`/`client.c` → `ffi/src/lib.rs` + `core/src/{property,playlist}.rs`) — MATCH
| mpv | Avio | Verdict |
|---|---|---|
| unknown names register, never fire (`client.h:1814-1818`) | `HOOK_POINTS` gate: 3 fire, others register silently (`lib.rs:1467-1490`) | MATCH |
| priority lower-first, ties registration order (`:1800-1808`, `compare_hook`) | `sort_by_key((priority, seq))` (`fire_hooks :2253`) | MATCH |
| double/unknown continue → INVALID_PARAMETER (`command.c:273-298`) | unknown/continued/timed-out id → `-6` NotFound (`:2220-2226`) | MATCH |
| load idles until handlers continue (`loadfile.c:1201-1212`) | caller-thread latch, **5 s auto-continue + Warning** (documented divergence, `:2245-2304`) | DOCUMENTED DIVERGENCE (mpv blocks indefinitely; we do not — gate Q4) |
| pending property values flush before hook (`client.c:922-940`) | `flush_properties()` before HOOK push (`fire_hooks :2260`) | MATCH (implemented, not just claimed) |
| destroyed-mid-hook auto-continues (`command.c:206-217`) | single-handle design; documented as unneeded (`:5874`) | DOCUMENTED DIVERGENCE |
| empty playlist-pos → `-1` (`command.c:3655-3660` ✓ MATCH) | `pos None → -1.0` (`property.rs:263`), `PlaylistQueue::pos None` when empty (`playlist.rs:16-22`), tested (`property.rs:706-747`) | MATCH (fix table cites P4) |
| observe forces initial event (`client.c:1560`) / id `0` removes all (`:1576-1594`) | `f64::NAN` initial + `unobserve(0)` removes all (`property.rs:354-383`), tested (`:557-568`) | MATCH |

Zero behavior MISMATCHes. Two deliberate divergences (reply-mask, hook timeout) + one design divergence (mid-hook destroy) are all documented at the decision site.

## Fix list with owners

| # | Fix | Owner | Severity |
|---|---|---|---|
| F1 | Refresh `command.c` property-table cites +40–47 lines: `property.rs:37/40/43` → `:4661/:4665/:4666`; `:57-64,71` → `:4723-4734`; `params.rs:10` → `:1777-1803`; `params.rs:33` → `:454+`; `docs/11` §§ (981/987-989/1145) + `docs/02:136` + `TODO.md:36` (command half) | agent/docs-cites | wrong-cite |
| F2 | Refresh `playloop.c` cites +17–19 lines: `clock.rs:94` → `:253-285`; `sync.rs:12` → `:307-422` (cite `:420-422`); `docs/04` `:290` → `:307`, `:1153` → `:1170`; `playback.rs:102-105` + `docs/11:981` → `:573-586`; `docs/04` + `playback.rs` `:5953-5960`/`:5960` → `:6025` (`cmd_seek :5986+`) | agent/docs-cites | wrong-cite |
| F3 | Refresh `docs/11` stale clusters: `:4609/4643/4690`, `:4682–4686`, `:4874–4888`, `:4648`, `:7485`, `:7556`, `:7790–7805`, `:1760`, `:5099`, `:4929–4931` → `:4935-4936`, `:912` (drop or re-point to `loadfile.c:2281-2294` only); `demux.rs:194` → `demux_lavf.c:1610-1615` | agent/docs-cites | wrong-cite |
| F4 | Fix/remove `core/src/state.rs:109` dead symbol `handle_seek_command` → `queue_seek`/`execute_queued_seek`/`mp_seek` (`playloop.c:307+`) | agent/core | wrong-cite (dead) |
| F5 | Widen `docs/16:255` node range `client.h:657–765` → `:657–810` (struct body past `:766`) | agent/docs-cites | wrong-cite (weak) |
| F6 | Adopt a cite-hygiene rule so this wave stays fixed: every `file:line` cite carries a pin date + symbol name (most already do); re-run this audit's grep set when the mpv pin bumps | process (docs/29 checklist?) | process |

Suggested process guard: pin-bump checklist item "re-verify all `command.c`/`playloop.c` line cites (tables drift fastest)".

## Defect count by severity

- **wrong-cite: 22** (P1–P17 STALE/WEAK clusters incl. docs/11 cluster as 1, P18 DEAD, D1, C1–C2 weak; E1/H1/M1/S1–S8 all MATCH, not counted)
- **stale-stub: 0** (all 5 inventory rows LEGIT or CLEAN)
- **behavior-mismatch: 0** (B1/B2/B3 all MATCH; 3 documented deliberate divergences, none undocumented)

## Box-gated unknowns (could not verify here — no GPU/display/lavapipe, per `docs/03`)

1. VAAPI/Vulkan/NVDec/D3D11/Metal/Videotoolbox paths: fail-closed shapes verified at compile/headless level only; `#[ignore]`d HW proofs pending on rigged boxes.
2. `demux_lavf.c` chapter-index mapping end-to-end (needs FFmpeg + fixtures; unit shape MATCHes `demux.c:4377`).
3. Hook-timeout 5 s behavior under a real embedder (logic reviewed, soak-pinned headless only).
4. Audio `playing_audio_pts` delay math against live sinks (formula MATCHes `player/audio.c:624-629`; numbers need Phase-5 rig).
