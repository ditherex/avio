# ABI 0.7 Blueprint — Playlist + EOF Auto-Advance

> **Purpose:** Implementation blueprint for the ABI 0.7 code work, written for
> an agent to execute from top to bottom without extra research. Same pattern
> as `11-next-feature-plan.md` (ABI 0.5) and `12-master-plan-0-6.md` Part 2
> (ABI 0.6): one plan doc per version.
>
> **Baseline:** `cargo check --workspace --features linux-vaapi-vulkan,libplacebo`
> must be zero errors before starting (the canonical baseline, `AGENTS.md`).
> Run it first. If it fails, the environment drifted — diagnose before writing code.
>
> **mpv reference location:** `../mpv/` (sibling of the repo, shared by all
> worktrees). Citations below were **verified** against the sibling checkout
> on 2026-10-10 (implementing branch `agent/0-7-impl`); corrected line
> numbers replace the stale 0.6-roadmap numbers from the first draft.
>
> **Scope discipline:** docs ONLY in the plan's own branch
> (`agent/0-7-plan`); the implementing agent owns the sequenced hotspots
> (`ffi/src/lib.rs`, `ffi/src/playback.rs`, `core/src/property.rs`,
> `ffi/include/engine.h` — `13-parallel-agents.md` ownership table). Do NOT
> hand-edit `engine.h` (cbindgen-generated).

---

## Overview

Today the engine plays one file per context: `engine_load_file` replaces the
session outright, and `handle_eof_marker` (`ffi/src/playback.rs:852`) is
terminal — state `Ended`, one `EndOfFile` event, clock frozen. There is no
queue, no "current index", no auto-advance.

This plan adds:

1. **`PlaylistQueue`** — pure control-plane queue in `engine-core`
   (`entries: Vec<String>`, `pos: Option<usize>`), owned by `EngineCtx`.
2. **Two observable properties** — `playlist-pos` (DOUBLE, `-1` when empty),
   `playlist-count` (DOUBLE), on the existing double channel (observe works
   unchanged).
3. **Five ABI functions** — `engine_playlist_append/next/prev/clear/get`
   (all additive; `get` reuses the 0.6 `libc::malloc` + `engine_free`
   contract, so **no NODE type is needed in 0.7**).
4. **EOF auto-advance** — the entry after the one that hit EOF loads and
   auto-plays. Driven by the C event path (`engine_wait_event`), **not** by
   the render thread (see §4 for why).
5. **Four command strings** — `playlist-next`, `playlist-prev`,
   `playlist-clear`, `loadfile` (thin delegates to the same internals).
6. ABI bump 0.6 → 0.7 (all additive — one deliberate exception: none; even
   `engine_wait_event` keeps its signature since it already takes
   `*mut EngineCtx`, `ffi/src/lib.rs:1599`).

All of this is **headless-testable** — no GPU or display server needed.

---

## Step 1 — Survey: the mpv model (verify each line when `../mpv` lands)

| mpv piece | location (verified 2026-10-10) | what it tells us |
|---|---|---|
| EOF → next file | `player/loadfile.c:2281–2294` (`run_playloop`: `stop_play == AT_END_OF_FILE` → `mp_next_file(+1)` → `play_current_file`); `STATUS_EOF` sites `player/playloop.c:144/848/927` (drained-signal plumbing) | EOF is a *drained* signal (final frame presented first — our `handle_eof_marker` already mirrors this), and the core — not the video driver — decides what plays next |
| Playlist property table | `player/command.c:4722–4728` | `playlist-pos` / `playlist-pos-1` / `playlist-current-pos` / `playlist-playing-pos` scalar properties; `playlist-count` is an alias of `playlist/count` (line 4728). Empty-pos is `-1`: `mp_property_playlist_pos_x` returns `pos < 0 ? -1 : pos + base` (`command.c:3655–3660`), and `playlist_entry_to_index` returns `-1` for NULL/not-on-list (`common/playlist.c:378–383`) — confirmed |
| Playlist-change events | `player/command.c:4929–4931` (notify table; event enum `player/command.h:111`) | what mpv emits on playlist mutation (`MP_EVENT_CHANGE_PLAYLIST` family) — **assigned to 0.8**, see §9 |
| Client event surface | `player/client.c` (`append_event`/`send_event` ringbuffer, `mpv_wait_event`) | `wait_event` stays a pure dequeue in mpv; our advance-inside-`wait_event` (§4) is a *documented divergence* forced by the no-new-threads rule, not mpv parity |

Design consequences taken from this survey:

- EOF fires **once per entry, after the final frame drains** — auto-advance
  must not skip or duplicate that event. The 0.7 sequence at a boundary is
  `EndOfFile(entry N)` → `FileLoaded(entry N+1)`, state `Ended` → `Playing`
  (transient, observable via property flush like every other transition).
- Playlist state is **control-plane**, not render-plane: mpv's core (not its
  `vo`) owns the playlist. Ours lives in `EngineCtx`, never in `Shared`.
- No new event type is needed to express the boundary — the two existing
  events compose. A dedicated playlist-changed event waits for NODE in 0.8.

---

## Step 2 — Core design: `PlaylistQueue` ownership + `PropertyKind` additions

### 2a. New file `core/src/playlist.rs` (pure logic, no FFI, no threads)

```rust
//! Ordered list of paths to play (`engine_playlist_*`, ABI 0.7).
//!
//! Control-plane only: owned by `EngineCtx` (`ffi/src/lib.rs`), never shared
//! with the decode/render threads. mpv reference: playlist core behind
//! `player/command.c:4722-4728` (verified 2026-10-10).

/// One playlist entry: the path exactly as handed to append/load.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlaylistEntry {
    pub path: String,
}

/// Ordered queue with a current position.
///
/// `pos` is `None` when the queue is empty (mirrors mpv `playlist-pos == -1`).
/// All index arithmetic is checked — methods return `None` instead of
/// wrapping or panicking; the FFI layer maps `None` to the error table (§6).
#[derive(Debug, Clone, Default)]
pub struct PlaylistQueue {
    entries: Vec<PlaylistEntry>,
    pos: Option<usize>,
}

impl PlaylistQueue {
    pub fn new() -> Self { Self::default() }
    pub fn len(&self) -> usize { self.entries.len() }
    pub fn is_empty(&self) -> bool { self.entries.is_empty() }
    /// Current index, or `None` when empty.
    pub fn pos(&self) -> Option<usize> { self.pos }
    pub fn current(&self) -> Option<&PlaylistEntry> {
        self.pos.and_then(|p| self.entries.get(p))
    }
    /// Push `path`; returns the new entry's index. Does not move `pos`
    /// (appending never interrupts what is playing — mpv `loadfile … append`).
    pub fn append(&mut self, path: String) -> usize {
        self.entries.push(PlaylistEntry { path });
        if self.pos.is_none() {
            self.pos = Some(0);
        }
        self.entries.len() - 1
    }
    /// Replace the entry at `pos` (mpv `loadfile` default `replace`
    /// semantics, §3c). `None` when the queue is empty.
    pub fn replace_current(&mut self, path: String) -> Option<usize> {
        let p = self.pos?;
        self.entries[p].path = path;
        Some(p)
    }
    /// Index that `next` would load (`Some(0)` from empty-None bootstraps
    /// playback; see §3c). `None` when already at the last entry.
    pub fn next_index(&self) -> Option<usize> {
        match self.pos {
            None => (!self.entries.is_empty()).then_some(0),
            Some(p) => (p + 1 < self.entries.len()).then_some(p + 1),
        }
    }
    /// Index that `prev` would load (`Some(last)` from empty-None). `None`
    /// when already at the first entry.
    pub fn prev_index(&self) -> Option<usize> {
        match self.pos {
            None => self.entries.len().checked_sub(1),
            Some(p) => p.checked_sub(1),
        }
    }
    /// Move `pos` to `idx`. `None` (no move) when out of bounds.
    pub fn move_to(&mut self, idx: usize) -> Option<&PlaylistEntry> {
        if idx < self.entries.len() {
            self.pos = Some(idx);
            self.entries.get(idx)
        } else {
            None
        }
    }
    pub fn get(&self, idx: usize) -> Option<&PlaylistEntry> {
        self.entries.get(idx)
    }
    /// Empty the queue; `pos` back to `None`.
    pub fn clear(&mut self) {
        self.entries.clear();
        self.pos = None;
    }
}
```

Notify rule (mpv parity, cheap): every mutation (`append`, `replace_current`,
`move_to`, `clear`) is followed by `EngineCtx::flush_properties` at the FFI
layer, so observed `playlist-pos`/`playlist-count` emit `PropertyChanged`
exactly like `volume`/`speed`/`mute` do (plan 11, Step 7a).

### 2b. `PropertyKind` += two DOUBLE kinds (sequenced hotspot `core/src/property.rs`)

```rust
pub enum PropertyKind {
    // … 1–12 unchanged …
    /// Current playlist index as f64, -1.0 when the queue is empty
    /// (mpv `playlist-pos`, `command.c:4722-4728`; empty → -1 confirmed at
    /// `command.c:3655-3660`).
    PlaylistPos = 13,
    /// Number of playlist entries as f64, 0.0 when empty
    /// (mpv `playlist-count`, alias of `playlist/count`,
    /// `command.c:4728` — verified).
    PlaylistCount = 14,
}
```

- `from_name`: `"playlist-pos" => PlaylistPos`, `"playlist-count" => PlaylistCount`.
  (If `../mpv` shows further aliases in the cited range, add them here —
  nowhere else.)
- `format()`: both fall into the existing `_ => PropertyFormat::Double` arm —
  **no `PropertyFormat` change, no NODE, no observer breakage**. Their
  `value_for` reads need the queue, so `value_for`/`value_for_typed` gain a
  `playlist: &PlaylistQueue` parameter (same threading-through pattern as
  plan 11 Step 2c for `params`): `PlaylistPos → pos.map(|p| p as f64).unwrap_or(-1.0)`,
  `PlaylistCount → len() as f64`. Update all call sites
  (`EngineCtx::property`/`property_typed`, render-thread `flush_properties`,
  `EngineCtx::flush_properties`, and the `#[cfg(test)]` callers).
- `ffi/src/lib.rs` constants block:
  ```rust
  pub const ENGINE_PROPERTY_PLAYLIST_POS: i32 = 13;   // mpv `playlist-pos`
  pub const ENGINE_PROPERTY_PLAYLIST_COUNT: i32 = 14; // mpv `playlist-count`
  ```
- Bump: `pub static ENGINE_API_VERSION: u32 = (0 << 16) | 7; // 0.7`
  (`ffi/src/lib.rs:47` today reads `| 6`).

### 2c. `EngineCtx` owns the queue (control plane stays on the calling thread)

```rust
// ffi/src/lib.rs — inside `EngineCtx`, next to `media: Option<MediaInfo>`.
/// Ordered play queue (ABI 0.7). Touched only on the calling thread —
/// never shared with the decode/render threads (§4).
playlist: PlaylistQueue,
```

Initialise with `PlaylistQueue::new()` in `EngineCtx::new`. No `Arc`, no
`Mutex`: every accessor (`append/next/prev/clear/get`, the property readers,
the `wait_event` advance in §4) already runs on the calling thread with
`&mut`/`&` access to the ctx — matching how `media` is owned today.

---

## Step 3 — ABI surface (all additive)

```c
/* ABI 0.7 additions (engine.h, cbindgen-generated — verify after gen-header) */
#define ENGINE_PROPERTY_PLAYLIST_POS   13
#define ENGINE_PROPERTY_PLAYLIST_COUNT 14

/* Append path to the queue. Returns the new entry's index (>= 0),
 * or a negative error code. Never interrupts playback. */
int engine_playlist_append(struct engine_ctx *ctx, const char *path);

/* Load + auto-play the next / previous entry relative to the current
 * position (from empty: next loads index 0, prev loads the last index).
 * Returns 0 on success, or a negative error code. */
int engine_playlist_next(struct engine_ctx *ctx);
int engine_playlist_prev(struct engine_ctx *ctx);

/* Stop playback, drop the session, empty the queue. Returns 0. */
int engine_playlist_clear(struct engine_ctx *ctx);

/* Path of entry `index` as a malloc'd NUL-terminated string (the 0.6
 * contract: caller frees with engine_free). Returns 0, or a negative
 * error code (out-of-bounds = ENGINE_ERR_NOT_FOUND). */
int engine_playlist_get(const struct engine_ctx *ctx, int index, char **out);
```

No new `ENGINE_EVENT_*`, no struct layout change, no NODE/INT64 activation
(`ENGINE_FORMAT_NODE/INT64` stay reserved — §9).

### 3a. Shared load path (refactor first, then playlist is small)

`engine_load_file` (`ffi/src/lib.rs:948–1066`) today inlines ~120 lines:
interrupt flag → `open_video_decoder` → shutdown old session → stream/codec
split → metadata-only `Demuxer` open → `ctx.media` fill → `PlaybackSession::new`
→ clock reset → warning → state `Paused` + `FileLoaded` + flush. `next`/`prev`/
auto-advance repeat all of it except the tail. **Extract verbatim** into an
internal (cf. plan 11 Step 6½ — internals, never extern re-entry):

```rust
// ffi/src/lib.rs — inside `impl EngineCtx`.

/// Load `path` as the current entry's media (no FFI, no C strings).
/// Replaces the session exactly like `engine_load_file` does today, then
/// either parks Paused (`autoplay == false`, the `engine_load_file` contract)
/// or keeps Playing (`autoplay == true`, the advance/next/prev contract).
/// Requires `&mut self` (replaces the session, spawns threads on autoplay).
/// Caller owns playlist bookkeeping (`replace_current`/`move_to`) and the
/// surrounding `flush_properties`.
fn load_path(&mut self, path: &str, autoplay: bool) -> c_int {
    // … existing engine_load_file body, `path: &str` in place of the
    // C-string prologue; tail:
    //   if autoplay { self.do_play() } else { /* Paused + FileLoaded, as today */ }
}
```

`engine_load_file` becomes: null/UTF-8 prologue → playlist bookkeeping
(empty → `append`; non-empty → `replace_current`) → `load_path(path, false)`.
`next`/`prev`/auto-advance become: resolve index → `move_to` → `load_path(path, true)`.

`can_load` (`core/src/state.rs:53`) already permits load from every state
except `Loading` (and `Idle` allows the first load) — set `Loading` while the
decoder opens inside `load_path` so a concurrent load attempt fails `-5`
instead of interleaving two opens (re-entrant-load guard; `engine_load_file`
gets this for free from the same refactor).

### 3b. The five functions (thin externs, null-safe per plan 11)

- `engine_playlist_append`: null ctx → `-100`; null path → `Other`, `-100`;
  non-UTF-8 → `InvalidState`, `-5`; empty string → `InvalidState`, `-5`
  (an entry that can never open is a queue poison — reject at the gate).
  Else `playlist.append`, `flush_properties`, return the index.
- `engine_playlist_next` / `prev`: null ctx → `-100`. Resolve
  `next_index`/`prev_index`; `None` (empty queue or already at the end/start)
  → distinguish: empty queue → `NotFound` `-6` ("playlist is empty"); at the
  end/start → `InvalidState` `-5` ("already at last/first entry") — the two
  cases need different consumer recovery, so they get different codes (§6).
  Else `move_to` + `load_path(path, true)`; return its code (0 on success;
  on open failure the queue position has still moved — document, see §6).
- `engine_playlist_clear`: null ctx → `-100`. Shutdown + drop session
  (same `old.shutdown()` pattern as load), `media = None`,
  `playlist.clear()`, `clock.reset()`, state `Idle`, `flush_properties`
  (pos → `-1`, count → `0` fire for observers). Returns 0 — even with no
  session and an empty queue (clear is idempotent, like mpv `playlist-clear`).
- `engine_playlist_get`: null ctx → `-100`; null `out` → `-5`; `index < 0`
  or `>= len` → `-6`. Else `libc::malloc` copy of the entry path (the exact
  0.6 getter pattern — `CString` → `malloc` → NUL bytes, never
  `CString::into_raw`), `*out` set, return 0.

### 3c. `engine_load_file` ↔ playlist bookkeeping (the one semantic decision)

`engine_load_file(path)` = mpv `loadfile` default (`replace`): queue empty →
`append(path)` (pos 0); queue non-empty → `replace_current(path)` (pos
unchanged). Rationale: repeated direct loads must not grow the queue
unboundedly, and the current index must keep pointing at what is playing —
otherwise `playlist-pos` lies after every direct load. `append` mode stays
available via `engine_playlist_append` + `next` (mpv `loadfile … append`).

Bootstrap rule: from `pos == None`, `next()` loads index 0 and `prev()`
loads the last index (both auto-play). Without this, a playlist built purely
by `append` could never start (state `Idle`, no session, `engine_play`
rejects with `-5`).

### 3d. `engine_command` additions (same parser, four arms)

```
// in EngineCtx::command, alongside cycle/set/add/seek/stop:
"playlist-next"               → self.playlist_next_internal()
"playlist-prev"               → self.playlist_prev_internal()
"playlist-clear"              → self.playlist_clear_internal()
"loadfile" <path> [append]    → append ? (append + no interrupt)
                                         : (replace-current + load_path(autoplay=false))
```

Internals are the same `&mut self` methods the externs wrap (plan 11 Step 6½
rule: commands never re-enter the extern surface). `loadfile` paths with
spaces are unsupported through the string parser (ASCII-whitespace tokeniser,
plan 11 Step 8) — documented limitation; C callers use `engine_load_file`.
`playlist-shuffle` is **not** added (needs RNG + index-remap semantics —
0.8 candidate, §9).

---

## Step 4 — Threading integration: EOF auto-advance without touching the render thread

### 4a. The decision: `handle_eof_marker` does NOT change

`handle_eof_marker` (`ffi/src/playback.rs:852–860`) stays terminal: state
`Ended`, one `EndOfFile` push, clock frozen. Three reasons, all load-bearing:

1. The render thread must never open a demuxer (blocking I/O on the pacing
   thread) and must never replace the session it runs in (self-join
   deadlock: `PlaybackSession::shutdown` joins the calling thread's own
   worker threads).
2. The one-threading-model rule (`ffi/src/playback.rs` owns all threads;
   `core/thread_model.rs` stays deleted) forbids a background "advance
   thread" — and a second demux-open racing the old session's shutdown would
   need one.
3. `Shared` is per-session (`PlaybackSession::new` builds a fresh one), so
   any playlist state cached there would go stale across the very session
   swap it is supposed to drive. The queue lives in `EngineCtx` (§2c), where
   the swap happens.

Auto-advance is therefore layered in the **C event path**: it executes on
the thread that dequeues `EndOfFile`. This is a documented divergence from
mpv (whose core thread drives the advance; survey §1) — the price of
no-new-threads, stated plainly in `engine_wait_event`'s doc comment.

### 4b. The mechanism: advance inside `engine_wait_event`

`engine_wait_event` already takes `*mut EngineCtx` (`ffi/src/lib.rs:1599`;
today it degrades to `as_ref`). After dequeuing an event:

```rust
// ffi/src/lib.rs — inside engine_wait_event, after `ctx.event_bus.wait(timeout)`
// yields `Some(EndOfFile)` and BEFORE mapping it into `out`:
if matches!(ev, EndOfFile) && *ctx.state.lock() == PlaybackState::Ended {
    // Stale-EOF guard (§4c): only the current session's EOF advances.
    if let Some(idx) = ctx.playlist.next_index() {
        // Best-effort: open failure leaves state Ended/Error + an Error
        // event behind the EndOfFile the caller is about to receive.
        ctx.playlist.move_to(idx);
        let path = /* cloned entry path */;
        let rc = ctx.load_path(&path, /* autoplay */ true);
        if rc != 0 {
            *ctx.state.lock() = PlaybackState::Error;
            ctx.event_bus.push(EngineEvent::Error(/* from last_error */));
        }
    }
}
// … then map EndOfFile into `out` and return 1, as today …
```

Consumer-visible sequence for a 2-entry list: `END_OF_FILE` (entry 0) →
`FILE_LOADED` (entry 1, already `Playing` — the load tail auto-played) →
frames of entry 1 → `END_OF_FILE` (entry 1, no next: state stays `Ended`).
A consumer that only pops frames and never drains events sees no advance —
documented: **event delivery drives the advance** (the bounded bus already
requires draining; undrained queues trip `QUEUE_OVERFLOW` today).

Latency note for the doc comment: the `wait_event` call that returns EOF
also performs a synchronous demux open (same cost class as
`engine_load_file`; interrupt-safe via the per-session interrupt flag).
`timeout == 0` polling callers pay it too — stated, not hidden.

Null-ctx hardening (rides along, one line): `as_ref().expect(...)` →
`as_mut()` returning `-100` on null (strict improvement per plan 11 Step 6½;
`wait_event` joins the null-safe set from the `02-current-state.md` debt row).

### 4c. Stale-EOF guard (why `state == Ended` is sufficient — no generation counter)

`EndOfFile` events carry no session id, so a manually-triggered
`next`/`prev`/`clear`/seek between EOF-push and EOF-dequeue could
double-advance. The guard is the state check, and it is airtight against
every interleaving:

| interleaving | state at dequeue | advance? | correct? |
|---|---|---|---|
| no manual op | `Ended` | yes → next | ✓ |
| manual `next`/`prev` already advanced | `Playing` | no | ✓ (already on the next entry) |
| manual `next` then pause | `Paused` | no | ✓ |
| `clear` | `Idle` | no | ✓ |
| post-EOF `seek(0.5)` resume (the `eof.c` pattern) | `Seeking`/`Paused`/`Playing` | no | ✓ (user took over) |
| advance target failed to open | `Error` | no | ✓ (stops; §6) |
| two entries end in quick succession | first stale EOF sees `Playing` (second entry) | no; second EOF drives | ✓ exactly-once per entry |

`Ended` is only re-entered by a *new* EOF push (render thread, current
session), which brings its own fresh `EndOfFile` event — so every entry
advances exactly once. No generation counter, no event-enum change.

### 4d. `seek_in_flight` discipline across the swap

`seek_in_flight` lives in per-session `Shared` (`playback.rs:200`) and gates
the render thread's pacing (`pace_frame`, `:781`) until the seek flush is
processed. The advance path shuts down the old session (joining both workers,
exactly like `engine_load_file`'s `old.shutdown()`) *before* constructing
the new one — so no gate value can leak across entries: the new `Shared`
starts `false`, the new render thread paces from the new entry's first
frame. No change to `begin_seek`/`handle_seek_flush`/`wait_for_seek_or_shutdown`.

### 4e. Output-queue reuse (nothing to reuse — and one documented hazard)

Each `PlaybackSession` builds fresh bounded channels + `OutputQueue::new(3)`
(`playback.rs:919–949`); the advance path drops the old session with the old
queue. Frames acquired but not released across an advance hit the
**pre-existing cross-session release hazard** (identical in
`engine_load_file` reload today): `engine_release_frame` routes through
`ctx.session`'s recycle channel, so a late release lands in the *new*
session's recycle bin. 0.7 does NOT change the frame struct or add a
generation guard — it documents the rule (*drain or release all frames
before advancing; behaviour on violation is best-effort recycle, never
memory-unsafety*) and records a frame-generation guard as an open question
(§10). No new hazard class is introduced.

### 4f. `FILE_LOADED` + auto-play tail

`load_path(path, autoplay=true)` ends with the standard tail: `media` filled
for the new entry (so `filename`/`media-title`/codecs switch to entry N+1 —
0.6 readers need no change), state `Paused`, `FileLoaded` push, `flush_properties`
(state + duration + pos/count observers fire), then `do_play()` → `Playing`
+ threads spawned. `do_play` from `Paused` with a fresh session always
succeeds (`can_play` includes `Paused`; clock `start`s from zero) — the only
failure path is a session-spawn panic, which is a bug, not a return code.

---

## Step 5 — Error convention mapping (§8 ratified: codes + `engine_last_error`)

| situation | code | `last_error` set? |
|---|---|---|
| success (`next`/`prev`/`clear`/`get`) | `0` | no (unchanged) |
| `append` success | new entry index `>= 0` | no |
| null `ctx` (any of the five) | `-100` | no (no ctx to record on; plan 11 precedent) |
| null `path` / null `out` | `-100` (`Other`) | yes |
| non-UTF-8 / empty `path` | `-5` (`InvalidState`) | yes |
| `get` index `< 0` or `>= len` | `-6` (`NotFound`) | yes |
| `next`/`prev` on an empty queue | `-6` (`NotFound`, "playlist is empty") | yes |
| `next` at last entry / `prev` at first | `-5` (`InvalidState`, "already at …") | yes |
| `next`/`prev`/`loadfile` target fails to open | the `load_path` code (`-1/-2/-5…`) | yes (from the open path); queue position has **already moved** — document that recovery is `prev` (or re-`append`), not retry |
| auto-advance target fails to open | n/a (no caller): state → `Error`, `Error` event queued behind the in-hand `EndOfFile` | yes |
| `clear` | `0` always (idempotent) | no |

`engine_playlist_get` on a string property follows the 0.6 double-reader
rule in reverse: it is the *only* string-typed playlist access (pos/count
stay DOUBLE, §2b), so no `PropertyValue` plumbing changes.

---

## Step 6 — Header regen

```sh
# from the avio repo root, after all Rust changes compile
cargo xtask gen-header    # regenerate ffi/include/engine.h from ffi/
cargo xtask check-header  # must be green before stopping
```

Manually verify in the generated output (cbindgen renders `pub const …: i32`
as `#define`s, as in 0.5/0.6):

```c
#define ENGINE_PROPERTY_PLAYLIST_POS 13
#define ENGINE_PROPERTY_PLAYLIST_COUNT 14

int engine_playlist_append(struct engine_ctx *ctx, const char *path);
int engine_playlist_next(struct engine_ctx *ctx);
int engine_playlist_prev(struct engine_ctx *ctx);
int engine_playlist_clear(struct engine_ctx *ctx);
int engine_playlist_get(const struct engine_ctx *ctx, int index, char **out);
```

plus `ENGINE_API_VERSION` encoding `(0 << 16) | 7`. No new event defines, no
struct changes — if the diff shows either, something leaked across the §9 line.

---

## Step 7 — Tests

### Rust unit tests (headless, no GPU)

`core/src/playlist.rs` `#[cfg(test)]` (pure logic, no fixtures):

```
append_returns_indices_and_sets_pos_0:
    append("a") == 0, append("b") == 1; pos == Some(0), len == 2. ✓

append_does_not_move_pos:
    append x2, move_to(1), append("c") → pos still Some(1). ✓

next_prev_boundaries:
    [a,b], move_to(0): prev_index None, next_index Some(1);
    move_to(1): next_index None, prev_index Some(0). ✓

empty_queue_bootstrap:
    fresh: next_index None… wait — empty vec: next_index None (no entries).
    append("a") → next_index None at pos 0 (single entry, already current). ✓
    (Bootstrap-from-None only arises after clear+append or move… cover:
    clear() → pos None; append → pos Some(0).)

move_to_rejects_oob:
    [a]: move_to(7) → None, pos unchanged Some(0). ✓

replace_current_and_clear:
    replace on empty → None; on [a] → Some(0), current path updated;
    clear → len 0, pos None, current None. ✓
```

`core/src/property.rs` additions: `from_name("playlist-pos") == PlaylistPos`,
`format()` is `Double` for both kinds (extend the `format_table_matches_plan_12`
test — rename to cover the 0.7 rows).

`ffi/src/lib.rs` `#[cfg(test)]` (hand-filled ctx, no fixture — the plan 12
`MediaInfo`-by-hand pattern, `lib.rs:2009`):

```
playlist_pos_count_properties:
    ctx with playlist [a,b] pos 0 → property("playlist-pos") == 0.0,
    property("playlist-count") == 2.0; empty ctx → -1.0 / 0.0. ✓

playlist_append_next_prev_clear_codes:
    append → 0, 1; next at end → -5; prev at start → -5; next/prev on
    empty → -6; clear → 0 + state Idle. ✓
    (next/prev *loads* need fixtures — code-path assertions only here;
    real loads belong to the C harness below.)

playlist_get_oob_and_null:
    get(-1)/get(99) → -6; null out → -5. ✓

stale_eof_guard_table:
    should_auto_advance(Ended, has_next) == true;
    (Playing|Paused|Seeking|Idle|Error, _) == false;
    (Ended, no next) == false. ✓
    (Implement the guard as a tiny pure fn so this test exists.)

command_playlist_wiring:
    command("playlist-clear") == 0; command("playlist-bogus") == -6;
    command("loadfile") (no path) == -5. ✓
```

### C integration test — new `playlist.c` (4th binary; extend `run.sh` loops)

Per `ffi/tests/c/AGENTS.md`, a new binary **must** extend `run.sh`'s compile
(`for t in smoke props eof` → add `playlist`) and run (`run_one` + final
echo) loops — do both in the same change.

Fixtures (regenerated per run, `target/c-harness/fixtures/`, never committed —
`*.mp4` is gitignored): **two** files from the archived recipe
(`archive/07-session-summary-2026-08.md` fixture recipe, same as `run.sh:45`):
`playA.mp4` (`testsrc2=size=64x48:rate=25:duration=1`) and `playB.mp4`
(`size=80x60:rate=25:duration=1`, **different size** so the entries are
distinguishable via acquire width/height, not just PTS). 1 s each keeps the
full two-entry play-through ≈ 2 s wall time (clock-paced in real time —
`ffi/tests/c/README.md` constraints apply: `wait_event` loops test `== 1`,
skip `WARNING`s via the `common.h` helpers, drain in-flight events).

```c
engine_ctx *ctx = engine_create(ENGINE_BACKEND_VULKAN, NULL);

/* build the queue */
assert(engine_playlist_append(ctx, pathA) == 0);
assert(engine_playlist_append(ctx, pathB) == 1);
assert(engine_get_property(ctx, "playlist-count") == 2.0);
assert(engine_get_property(ctx, "playlist-pos") == 0.0);

/* string access */
char *p0 = NULL;
assert(engine_playlist_get(ctx, 0, &p0) == 0 && strstr(p0, "playA.mp4"));
engine_free(p0);
assert(engine_playlist_get(ctx, 7, &p0) == -6);

/* start via next-bootstrap… actually pos==0 already: next() → entry 1? No:
 * begin at entry 0: engine_playlist_prev → -5 (at first); use load of entry 0
 * via next-from-None? pos is 0, not None. Simplest start: engine_load_file(A)
 * (replace-current keeps pos 0), then engine_play. */
/* … play entry 0 to EOF, expect auto-advance: */
engine_event_t ev;
drain_until(ctx, &ev, ENGINE_EVENT_END_OF_FILE);   /* entry 0 ends */
assert(engine_wait_event(ctx, &ev, 5.0) == 1);     /* FILE_LOADED, entry 1 */
assert(ev.event_type == ENGINE_EVENT_FILE_LOADED);
assert(engine_state(ctx) == ENGINE_STATE_PLAYING); /* auto-played */
assert(engine_get_property(ctx, "playlist-pos") == 1.0);
/* entry 1 is 80 wide — first acquired frame proves the new session: */
frame = engine_acquire_frame(ctx); assert(frame_width == 80);
/* … drain entry 1 to EOF: last entry → stays ENDED, no further advance … */
drain_until(ctx, &ev, ENGINE_EVENT_END_OF_FILE);
assert(engine_state(ctx) == ENGINE_STATE_ENDED);
assert(engine_get_property(ctx, "playlist-pos") == 1.0);

/* manual prev reloads entry 0 and auto-plays */
assert(engine_playlist_prev(ctx) == 0);
assert(engine_state(ctx) == ENGINE_STATE_PLAYING);

/* clear stops everything */
assert(engine_playlist_clear(ctx) == 0);
assert(engine_state(ctx) == ENGINE_STATE_IDLE);
assert(engine_get_property(ctx, "playlist-count") == 0.0);
assert(engine_get_property(ctx, "playlist-pos") == -1.0);

engine_destroy(ctx);
```

Also assert the 0.6 interplay once: after advance, `media-title`/`path`
reflect entry 1 (the `media` refill in `load_path`, §4f) — one
`engine_get_property_string(ctx, "path", …)` + `strstr "playB"` check.

### Verification (from repo root — same matrix as plans 11/12)

```sh
cargo check --workspace --no-default-features           # zero errors
cargo check --workspace --all-targets --no-default-features
cargo test  --workspace --no-default-features           # all pass
cargo check --workspace --features linux-vaapi-vulkan,libplacebo  # canonical baseline
ffi/tests/c/run.sh                                      # smoke + props + eof + playlist ALL GREEN
cargo xtask check-header                                # green
```

---

## Step 8 — Docs updates (same PR, no exceptions per `AGENTS.md` session discipline)

1. `docs/02-current-state.md` — Done table: new row for the 0.7 playlist
   API (append/next/prev/clear/get, pos/count, EOF auto-advance,
   headless-verified); NOT-real table unchanged (no GPU touched); null-ctx
   debt row: `engine_wait_event` joins the null-safe set (§4b).
2. `docs/09-master-plan-status.md` — §4: new DONE row for the playlist API +
   `ENGINE_API_VERSION` 0.7; §7 Phase 6 row: "currently 0.6" → 0.7;
   VM-doable list: 0.7 item → DONE with harness + unit-test proof.
3. `TODO.md` — move item 1 (0.7 blueprint) to DONE-checked; NEXT renumbers
   (Tier-1 Linux becomes item 1).
4. `docs/05-next-steps.md` — only if it names 0.7 as pending; otherwise leave
   to the coordinator (status docs merge last, `13-parallel-agents.md`).

---

## Step 9 — The 0.7 / 0.8 event line (drawn here, held in review)

Doc 12 reserves `ENGINE_FORMAT_NODE` for "0.7/0.8 (playlist, track-list)"
(§2.8) and assigns `MP_EVENT_CHANGE_PLAYLIST`/chapter events to 0.8 (Part 1
row). **0.7 deliberately does not activate NODE**, and this is why it still
ships a complete playlist:

| need | 0.7 answer (no NODE) | 0.8 answer (NODE) |
|---|---|---|
| current index / length | `playlist-pos` / `playlist-count` (DOUBLE, observe-able) | unchanged |
| entry paths | `engine_playlist_get(i, out)` (0.6 malloc contract) | plus `playlist` list property (NODE) |
| boundary signalling | `EndOfFile` → `FileLoaded` composition (§4b) | plus dedicated playlist-changed event (`MP_EVENT_CHANGE_PLAYLIST`, `command.c:4929–4931` analog) |
| metadata map | — (0.6 scalar strings only) | `metadata` property (needs NODE/list) |
| chapters / track-list | — | chapter/track properties + seek-to-chapter |
| shuffle / loop | — (`playlist-shuffle`, `loop-playlist` deferred) | decide per mpv semantics then |

Review gate for the implementing PR: if the diff activates
`ENGINE_FORMAT_NODE`, adds an `ENGINE_EVENT_*`, or changes any struct
layout, it has crossed into 0.8 — split the PR.

---

## What 0.7 does NOT cover (deferred, with homes)

| Item | Home |
|---|---|
| `ENGINE_FORMAT_NODE` + `playlist` list property | 0.8 |
| `metadata` key-value map property | 0.8 (needs NODE/list) |
| Dedicated playlist-changed event | 0.8 (`MP_EVENT_CHANGE_PLAYLIST`, `command.c:4929–4931` / `command.h:111`) |
| `playlist-shuffle`, `loop-playlist` | 0.8 (needs shuffle RNG + loop-mode semantics) |
| Skip-broken-entry on advance failure (0.7 stops in `Error`, §6) | 0.8 or NEVER — decide in `04-decisions.md` with mpv evidence |
| Frame-generation guard for cross-session release (§4e) | hardening pass (pre-existing class, not 0.7's to fix) |
| Chapters, track-list, seek-to-chapter | 0.8 (roadmap row) |
| Subtitles, real audio backends | 0.9 (unchanged) |
| `engine_get_property_int64` | only when an INT64 property exists (unchanged from §2.8) |
| OSD string formatting parity | Step 3/4 hardware runtime (unchanged) |

---

## Step 10 — Open questions (resolve before / during implementation)

1. **[Verified 2026-10-10]** `playlist-pos`/`playlist-count` spellings and
   empty-queue values (`command.c:4722–4728`): empty-pos is `-1`
   (`mp_property_playlist_pos_x`, `command.c:3655–3660`; `playlist-count` is
   an alias of `playlist/count`). Sibling scalars in range (`playlist-pos-1`,
   `playlist-current-pos`, `playlist-playing-pos`) are 0.8 candidates, not
   mirrored in 0.7.
2. **[Verified 2026-10-10]** `STATUS_EOF` advance site: mpv advances in
   `run_playloop` (`player/loadfile.c:2281–2294`), on the drained-EOF signal
   our `handle_eof_marker` implements — no separate keep-playing window, so
   no gapless pre-roll gap to file. 0.7 still accepts a demux-open gap
   between entries (synchronous open inside `wait_event`, §4b).
3. `next`/`prev` while `Seeking`: `load_path` shuts down the session
   mid-seek (same as `engine_load_file` today — `can_load` includes
   `Seeking`). Keep, or return `-5` until `SEEK_DONE`? Recommend keep
   (matches load semantics; note the choice in the PR).
4. Demux-open latency inside `wait_event` (§4b): acceptable as specified, or
   should the advance instead surface a `Loading` state + require the *next*
   `wait_event` call to complete it? Recommend as-specified (single call,
   no half-states); revisit only with measured stall evidence.
5. `engine_load_file` during `Playing` with a non-empty playlist replaces
   the current entry mid-play (§3c) — matches mpv `loadfile`, but confirm no
   harness depends on load-then-append ordering.

---

## Implementation order (checklist for the implementing agent)

- [x] Baseline green + `../mpv` present; every draft **[TODO-verify]**
      corrected in-branch (2026-10-10; see header note).
- [ ] `core/src/playlist.rs` + unit tests (`cargo test -p engine-core`).
- [ ] `core/src/property.rs`: kinds 13–14, `from_name`, threaded-through
      `value_for`/`value_for_typed` (+ test updates).
- [ ] `ffi/src/lib.rs`: constants, version bump, `playlist` field,
      `load_path` refactor (no behaviour change — harnesses still green),
      five externs, four command arms, `wait_event` advance + null-hardening.
- [ ] `cargo xtask gen-header`; verify the §6 declarations in `engine.h`.
- [ ] `ffi/tests/c/playlist.c` + `run.sh` fixture/binary/run loops.
- [ ] Full §7 verification matrix; `ffi/tests/c/run.sh` all four green.
- [ ] §8 doc updates in the same PR; PR fills the `.github/PULL_REQUEST_TEMPLATE.md`
      verification table with real command output (`13-parallel-agents.md`).
