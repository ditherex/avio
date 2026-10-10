# Next Feature Plan — Property Write, Command System, More Properties

> **Purpose:** Implementation blueprint for the next session's code work.
> Written for an agent to execute from top to bottom without needing extra research.
> Every decision references mpv source so the agent knows *why*, not just *what*.
>
> **Baseline:** `cargo check --workspace --features linux-vaapi-vulkan,libplacebo`
> must be zero errors before starting (the canonical baseline, `AGENTS.md`).
> Run it first. If it fails, the environment drifted — diagnose before writing code.
>
> **mpv reference location:** `../mpv/` (checked in alongside this repo).

---

## Overview

The current ABI (v0.4) can: create/destroy, load/play/pause/seek, acquire/release frames,
wait_event, poll/observe `position`/`duration`/`state`.

This plan adds:
1. **`PlaybackParams`** — stored mutable properties (volume, speed, mute)
2. **New observable properties** — `volume`, `speed`, `mute` (plus mpv aliases)
3. **`engine_set_property`** — write any property by name (the missing half of observe)
4. **`engine_get_property`** — read any property by name (unified getter, replaces per-field C functions)
5. **`engine_command`** — execute commands by name string (mpv `mpv_command_string` analog)
6. ABI bump 0.4 → 0.5 (all additive)

All of this is **headless-testable** — no GPU or display server needed.

---

## Step 1 — Add `PlaybackParams` to `engine-core` (new file)

### Create `core/src/params.rs`

```rust
//! Mutable playback parameters.
//!
//! These are the *settable* properties exposed via `engine_set_property`
//! (mpv `mpv_set_property`). Unlike position/duration/state, which are
//! derived from the clock and state machine, these values are stored
//! explicitly. They take observable effect immediately (clock rate for
//! speed; event bus for all) and are wired to audio hardware in Phase 5.
//!
//! mpv reference: `MPOpts` fields `softvol_volume`, `playback_speed`,
//! `softvol_mute` (`player/command.c` property table, lines ~4609–4693).

/// Mutable playback parameters, shared across threads via `Arc<Mutex<PlaybackParams>>`.
///
/// Defaults match mpv's out-of-the-box behaviour.
#[derive(Debug, Clone)]
pub struct PlaybackParams {
    /// Soft-volume level, 0.0–200.0, default 100.0 (mpv `volume`).
    ///
    /// mpv's `volume` range is [0, 200] (`MPOpts::softvol_volume`), so the
    /// property validation in `engine_set_property` accepts [0, 200] — keep
    /// this doc and the validation in agreement.
    /// Does not touch hardware volume. Wired to the audio backend
    /// `AudioBackend::set_volume` in Phase 5.
    pub volume: f64,

    /// Playback speed multiplier, 0.01–100.0 (mpv `speed`, default 1.0).
    ///
    /// **Must** be applied to `MediaClock::set_rate` whenever it changes,
    /// so position reports advance at the correct rate for the render
    /// thread's pacing. Pitch correction is not implemented (Phase 5).
    ///
    /// mpv: `MPOpts::playback_speed`, `mp_property_playback_speed`,
    /// `command.c:452`.
    pub speed: f64,

    /// Soft-mute flag (mpv `mute`, default false).
    ///
    /// Wired to `AudioBackend::set_pause` / `set_volume(0)` in Phase 5.
    /// Currently observable only.
    pub mute: bool,
}

impl Default for PlaybackParams {
    fn default() -> Self {
        Self {
            volume: 100.0,
            speed: 1.0,
            mute: false,
        }
    }
}
```

### Update `core/src/lib.rs`

Add after the existing `pub mod` lines:

```rust
pub mod params;
pub use params::PlaybackParams;
```

---

## Step 2 — Extend `PropertyKind` with new variants

### Edit `core/src/property.rs`

**2a. Add variants to `PropertyKind`:**

```rust
pub enum PropertyKind {
    Position = 1,
    Duration = 2,
    State    = 3,
    // --- new in ABI 0.5 ---
    /// Soft-volume level 0.0–200.0, default 100.0 (mpv `volume`).
    Volume   = 4,
    /// Playback speed multiplier (mpv `speed`).
    Speed    = 5,
    /// Mute flag as 0.0/1.0 (mpv `mute`).
    Mute     = 6,
}
```

**2b. Update `from_name` to accept mpv property strings:**

```rust
pub fn from_name(name: &str) -> Option<Self> {
    match name {
        "position" | "time-pos"        => Some(Self::Position),
        "duration"                     => Some(Self::Duration),
        "state"                        => Some(Self::State),
        "volume"                       => Some(Self::Volume),
        "speed" | "playback-speed"     => Some(Self::Speed),
        "mute"                         => Some(Self::Mute),
        _ => None,
    }
}
```

The aliases (`time-pos`, `playback-speed`) mirror mpv's own property name table
(`command.c:4609, 4643, 4690`).

**2c. Update `value_for` signature** to take `params: &PlaybackParams`:

```rust
use crate::params::PlaybackParams;

pub fn value_for(
    kind: PropertyKind,
    clock: &MediaClock,
    state: &PlaybackState,
    duration_us: Option<i64>,
    params: &PlaybackParams,
) -> f64 {
    match kind {
        PropertyKind::Position => { /* existing code */ }
        PropertyKind::Duration => { /* existing code */ }
        PropertyKind::State    => state.to_c_code() as f64,
        PropertyKind::Volume   => params.volume,
        PropertyKind::Speed    => params.speed,
        PropertyKind::Mute     => if params.mute { 1.0 } else { 0.0 },
    }
}
```

**2d. Update `pump` signature** to take `params: &PlaybackParams`:

```rust
pub fn pump(
    &mut self,
    clock: &MediaClock,
    state: &PlaybackState,
    duration_us: Option<i64>,
    params: &PlaybackParams,
) -> Vec<PropertyChange> {
    let mut changes = Vec::new();
    for (id, (kind, last)) in self.observers.iter_mut() {
        let value = value_for(*kind, clock, state, duration_us, params);
        if last.is_nan() || value.to_bits() != last.to_bits() {
            *last = value;
            changes.push(PropertyChange { id: *id, kind: *kind, value });
        }
    }
    changes
}
```

**2e. Update all `pump` call sites in the test module** (they're all in `#[cfg(test)]` at the bottom of `property.rs`) — add a `&PlaybackParams::default()` argument to every `reg.pump(...)` call. Also update `value_for` calls in tests.

---

## Step 3 — Thread `PlaybackParams` through the render path

The render thread's `flush_properties` method calls `pump` directly. It needs
access to `PlaybackParams`.

### Edit `ffi/src/playback.rs`

**3a. Add `params` field to `Shared`:**

```rust
use engine_core::PlaybackParams;

struct Shared {
    // ... existing fields ...
    /// Mutable playback parameters (volume, speed, mute).
    /// Written by the C layer via `engine_set_property`; read by the render
    /// thread for property observation flushes.
    params: Arc<Mutex<PlaybackParams>>,
}
```

**3b. Add `params` to `PlaybackSession::new`** (new parameter, same pattern as `properties`):

```rust
pub(crate) fn new(
    ...,
    params: Arc<Mutex<PlaybackParams>>,
    ...,
) -> Self {
```

Pass it through to `Shared { ..., params }`.

**3c. Update `RenderThread::flush_properties`:**

```rust
fn flush_properties(&self) {
    if self.shared.properties.lock().is_empty() {
        return;
    }
    let state  = *self.shared.state.lock();
    let params = self.shared.params.lock().clone();
    let changes = self
        .shared
        .properties
        .lock()
        .pump(&self.clock, &state, self.shared.duration_us, &params);
    for change in changes {
        self.shared.event_bus.push(EngineEvent::PropertyChanged {
            id:    change.id,
            kind:  change.kind,
            value: change.value,
        });
    }
}
```

---

## Step 4 — Add `PlaybackParams` to `EngineCtx` and update `lib.rs`

### Edit `ffi/src/lib.rs`

**4a. Add import:**

```rust
use engine_core::PlaybackParams;
```

**4b. Add field to `EngineCtx`:**

```rust
pub struct EngineCtx {
    // ... existing fields ...
    /// Mutable playback parameters (volume, speed, mute).
    /// Shared with the render thread's `Shared` so both sides see the same
    /// values.
    params: Arc<Mutex<PlaybackParams>>,
}
```

**4c. Initialise in `EngineCtx::new`:**

```rust
params: Arc::new(Mutex::new(PlaybackParams::default())),
```

**4d. Pass to `PlaybackSession::new`** inside `engine_load_file`:

```rust
ctx.session = Some(PlaybackSession::new(
    ...,
    Arc::clone(&ctx.params),
    ...,
));
```

**4e. Update `EngineCtx::flush_properties`** to pass params:

```rust
fn flush_properties(&self) {
    if self.properties.lock().is_empty() {
        return;
    }
    let duration_us = self.session.as_ref().and_then(|s| s.duration_us);
    let state       = *self.state.lock();
    let params      = self.params.lock().clone();
    let changes     = self.properties.lock()
        .pump(&self.clock, &state, duration_us, &params);
    for change in changes {
        self.event_bus.push(engine_core::EngineEvent::PropertyChanged {
            id: change.id, kind: change.kind, value: change.value,
        });
    }
}
```

---

## Step 5 — Add new ABI constants

### Edit `ffi/src/lib.rs` — property constants block

```rust
pub const ENGINE_PROPERTY_POSITION: i32 = 1;
pub const ENGINE_PROPERTY_DURATION: i32 = 2;
pub const ENGINE_PROPERTY_STATE:    i32 = 3;
// --- new in ABI 0.5 ---
pub const ENGINE_PROPERTY_VOLUME:   i32 = 4;  // mpv `volume`
pub const ENGINE_PROPERTY_SPEED:    i32 = 5;  // mpv `speed` / `playback-speed`
pub const ENGINE_PROPERTY_MUTE:     i32 = 6;  // mpv `mute`
```

Bump the version constant:

```rust
pub static ENGINE_API_VERSION: u32 = (0 << 16) | 5; // 0.5
```

---

## Step 6 — Implement `engine_get_property`

A unified getter that replaces the per-function `engine_position` / `engine_duration` /
`engine_state` and also covers the new properties.

mpv analog: `mpv_get_property(ctx, name, MPV_FORMAT_DOUBLE, &out)`.

```rust
/// Read a property by name.
///
/// Supported names: `"position"` / `"time-pos"`, `"duration"`, `"state"`,
/// `"volume"`, `"speed"` / `"playback-speed"`, `"mute"`.
///
/// Returns the value on success, or -1.0 when the property is unavailable
/// (null ctx, null/unparseable name, no file loaded for position/duration,
/// unknown name).
///
/// The per-property helpers (`engine_position`, `engine_duration`,
/// `engine_state`) remain available for existing consumers.
///
/// **Null-safe from the start** (mpv `mpv_get_property` returns
/// `MPV_ERROR_INVALID_PARAMETER` for a null ctx); do not use `.expect()` here.
#[no_mangle]
pub unsafe extern "C" fn engine_get_property(
    ctx: *const EngineCtx,
    property_name: *const c_char,
) -> c_double {
    let Some(ctx) = (unsafe { ctx.as_ref() }) else { return -1.0; };
    if property_name.is_null() {
        return -1.0;
    }

    let name = match unsafe { CStr::from_ptr(property_name) }.to_str() {
        Ok(n) => n,
        Err(_) => return -1.0,
    };

    // Delegate to the internal, non-FFI reader (Step 6½ uses it too).
    ctx.property(name).unwrap_or(-1.0)
}
```

**Also add the internal reader to `impl EngineCtx`** (used by the extern above and
by `engine_command`; the extern stays a thin wrapper so no other code ever
re-enters the C surface):

```rust
/// Read a property by name as `f64` (no FFI, no C strings). `None` when
/// unavailable (unknown name, or no session for position/duration).
fn property(&self, name: &str) -> Option<f64> {
    let kind = PropertyKind::from_name(name)?;
    if matches!(kind, PropertyKind::Position | PropertyKind::Duration)
        && self.session.is_none()
    {
        return None;
    }
    let duration_us = self.session.as_ref().and_then(|s| s.duration_us);
    Some(engine_core::value_for(
        kind,
        &self.clock,
        &self.state.lock(),
        duration_us,
        &self.params.lock(),
    ))
}
```

---

## Step 6½ — Extract internal dispatch methods (prerequisite for Steps 7–8)

`engine_command` and the `"pause"` alias in `engine_set_property` must drive the
play/pause/seek logic **without re-entering the extern surface**: calling
`engine_pause(ctx)` / `engine_play(ctx)` / `engine_seek(ctx)` from inside a
function that already holds `&mut EngineCtx` derived from the same raw pointer
creates a second `&mut` to the same object — an aliasing hazard (Stacked
Borrows / Miri), not merely a style nit.

**Move the bodies of `engine_play`, `engine_pause`, and `engine_seek` (locate via
`grep -n 'pub unsafe extern "C" fn engine_' `ffi/src/lib.rs`) into `impl EngineCtx` methods, verbatim,
replacing `ctx.` with `self.` and the `.expect(...)`/`as_mut()` prologues with
nothing (callers have already validated the ctx):**

```rust
// ffi/src/lib.rs — inside `impl EngineCtx`, next to `flush_properties`.

/// Body of `engine_play`. Never re-enters the extern surface.
/// Requires `&mut self` (spawns session threads / moves the pipeline).
fn do_play(&mut self) -> c_int {
    // … existing engine_play body, `ctx.` → `self.` …
}

/// Body of `engine_pause`. `&self` is enough (locks internally).
fn do_pause(&self) -> c_int {
    // … existing engine_pause body, `ctx.` → `self.` …
}

/// Body of `engine_seek`. `&self` is enough (locks internally).
fn do_seek(&self, seconds: f64) -> c_int {
    // … existing engine_seek body, `ctx.` → `self.` …
}
```

Then thin the extern wrappers (null-return `-100` instead of panicking across
FFI — a strict improvement, mpv analog `MPV_ERROR_INVALID_PARAMETER`):

```rust
#[no_mangle]
pub unsafe extern "C" fn engine_play(ctx: *mut EngineCtx) -> c_int {
    let Some(ctx) = (unsafe { ctx.as_mut() }) else { return -100; };
    ctx.do_play()
}
// engine_pause / engine_seek: identical shape, `-100` on null ctx.
```

> `engine_seek`'s existing callers (`engine_command("seek …")`) now use
> `ctx.do_seek(…)` directly — no raw-pointer round-trip.

---

## Step 7 — Implement `engine_set_property`

mpv analog: `mpv_set_property(ctx, name, MPV_FORMAT_DOUBLE, &value)`.

**7a. Add the internal setter to `impl EngineCtx`** (no FFI, no C strings —
`engine_command`'s `set`/`add`/`cycle` reuse it):

```rust
/// Set a property by name (no FFI). Returns the ABI error code (0 on success).
/// Flushes observers so `PropertyChanged` events fire immediately, like mpv.
///
/// `&mut self` (not `&self`): the `"pause"` alias delegates to `do_play`,
/// which spawns/attaches the session threads.
fn set_property(&mut self, name: &str, value: f64) -> c_int {
    match name {
        "volume" => {
            if !(0.0..=200.0).contains(&value) {
                let e = EngineError::Other(anyhow::anyhow!("volume out of range [0, 200]"));
                self.set_error(&e); return e.c_code();
            }
            self.params.lock().volume = value;
            self.flush_properties();
            0
        }
        "speed" | "playback-speed" => {
            if !(0.01..=100.0).contains(&value) {
                let e = EngineError::Other(anyhow::anyhow!("speed out of range [0.01, 100]"));
                self.set_error(&e); return e.c_code();
            }
            self.params.lock().speed = value;
            // Apply immediately to the clock so position advances at the new
            // rate (mirrors mpv `mp_property_playback_speed` →
            // `handle_playback_time`, `player/command.c`).
            self.clock.set_rate(value);
            self.flush_properties();
            0
        }
        "mute" => {
            self.params.lock().mute = value != 0.0;
            self.flush_properties();
            0
        }
        "pause" => {
            // Alias for the `pause` property: non-zero pauses, 0 plays.
            // Delegates to the internal methods so the state machine and clock
            // update identically to `engine_pause`/`engine_play` — and does NOT
            // re-enter the extern surface (see Step 6½).
            if value != 0.0 { self.do_pause() } else { self.do_play() }
        }
        _ => {
            // Read-only or unknown.
            let e = EngineError::NotFound(format!("property '{name}' is read-only or unknown"));
            self.set_error(&e); e.c_code()
        }
    }
}
```

**7b. The extern wrapper — thin, null-safe:**

```rust
/// Set a property by name.
///
/// Supported writable properties:
/// - `"volume"` — soft volume 0.0–200.0, default 100.0 (mpv `volume`)
/// - `"speed"` / `"playback-speed"` — playback rate 0.01–100.0 (mpv `speed`)
/// - `"mute"` — 0.0 = unmuted, non-zero = muted (mpv `mute`)
/// - `"pause"` — 0.0 = play, non-zero = pause (alias; calls `do_play`/`do_pause`)
///
/// Returns 0 on success, or a negative error code:
///   -5  ENGINE_ERR_INVALID_STATE  (e.g. set pause with no file loaded)
///   -6  ENGINE_ERR_NOT_FOUND      (unknown property name)
/// -100  out-of-range value, or null ctx
///
/// mpv reference: `mpv_set_property`, `player/client.c:1311`;
/// property table `player/command.c:4609–4693`.
#[no_mangle]
pub unsafe extern "C" fn engine_set_property(
    ctx: *mut EngineCtx,
    property_name: *const c_char,
    value: c_double,
) -> c_int {
    // A null ctx cannot be reported through `set_error`; return the code.
    let Some(ctx) = (unsafe { ctx.as_mut() }) else { return -100; };
    if property_name.is_null() {
        let e = EngineError::Other(anyhow::anyhow!("null property name"));
        ctx.set_error(&e); return e.c_code();
    }

    let name = match unsafe { CStr::from_ptr(property_name) }.to_str() {
        Ok(n) => n.to_owned(),
        Err(_) => {
            let e = EngineError::InvalidState("property name not UTF-8".into());
            ctx.set_error(&e); return e.c_code();
        }
    };

    ctx.set_property(&name, value)
}
```

> `EngineError::Other` already exists (`core/src/error.rs:40`) and maps to C
> code `-100` (`error.rs:56`) — nothing to add.

---

## Step 8 — Implement `engine_command`

mpv analog: `mpv_command_string(ctx, cmd_string)`.

The command parser is intentionally minimal — only the commands needed right now.
Add more as needed; the design follows mpv's `cmd_set`, `cmd_add_cycle`,
`cmd_seek`, `cmd_quit` (`command.c:7790–7805`).

```rust
/// Execute a command from a string (mpv `mpv_command_string` analog).
///
/// Supported commands (same spelling as mpv):
///
/// | Command                        | Effect                                         |
/// |-------------------------------|------------------------------------------------|
/// | `cycle pause`                 | Toggle play ↔ pause                            |
/// | `cycle mute`                  | Toggle mute on/off                             |
/// | `set <property> <value>`      | Set a property (via `set_property`)            |
/// | `add <property> <delta>`      | Add delta to a numeric property                |
/// | `seek <seconds>`              | Seek to absolute position                      |
/// | `seek <seconds> relative`     | Seek relative to current position              |
/// | `stop`                        | Pause and seek to 0                            |
///
/// `cycle` is deliberately scoped to the two *flag* properties (pause, mute).
/// mpv's range-cycle semantics for numeric properties (e.g. `cycle volume`
/// stepping through [min,max]) need per-property cycle ranges our ABI does not
/// define yet — return `NotFound` rather than fake a 0↔1 toggle.
///
/// Returns 0 on success, negative error code on failure.
///
/// mpv reference: `mpv_command_string` → `mp_input_parse_cmd` →
/// `run_command`; command table at `command.c:7485`.
#[no_mangle]
pub unsafe extern "C" fn engine_command(
    ctx: *mut EngineCtx,
    command: *const c_char,
) -> c_int {
    let Some(ctx) = (unsafe { ctx.as_mut() }) else { return -100; };
    if command.is_null() {
        let e = EngineError::Other(anyhow::anyhow!("null command string"));
        ctx.set_error(&e); return e.c_code();
    }

    let cmd_str = match unsafe { CStr::from_ptr(command) }.to_str() {
        Ok(s) => s.to_owned(),
        Err(_) => {
            let e = EngineError::InvalidState("command string not UTF-8".into());
            ctx.set_error(&e); return e.c_code();
        }
    };

    ctx.command(&cmd_str)
}
```

**Add the internal parser to `impl EngineCtx`** — this is where the real logic
lives. `self` stays a single `&mut` borrow throughout: internal methods only
(`do_play`/`do_pause`/`do_seek`/`set_property`/`property`), **never** the extern
surface, so there is no second `&mut` aliasing the same ctx:

```rust
/// Parse and run a command string (no FFI). Returns the ABI error code.
fn command(&mut self, cmd: &str) -> c_int {
    // Tokenise: split on ASCII whitespace, same as mpv's `bstr_split_tok`.
    let tokens: Vec<&str> = cmd.split_ascii_whitespace().collect();
    if tokens.is_empty() {
        return 0; // no-op, matches mpv behaviour on empty string
    }

    match tokens[0] {
        "cycle" if tokens.len() == 2 => match tokens[1] {
            "pause" => {
                // Same decision tree as mpv's `cycle` on a flag property.
                let state = *self.state.lock();
                if state.can_pause() {
                    self.do_pause()
                } else if state.can_play() {
                    self.do_play()
                } else {
                    0 // no-op in Idle/Loading/Error
                }
            }
            "mute" => {
                let cur = self.property("mute").unwrap_or(0.0);
                self.set_property("mute", if cur == 0.0 { 1.0 } else { 0.0 })
            }
            other => {
                // mpv's numeric `cycle` uses per-property cycle ranges
                // (min/step/max, `m_option.c`); not defined in our ABI yet.
                let e = EngineError::NotFound(format!(
                    "cycle: '{other}' is not a flag property"
                ));
                self.set_error(&e); e.c_code()
            }
        },

        "set" if tokens.len() == 3 => {
            let prop_val: f64 = match tokens[2].parse() {
                Ok(v) => v,
                Err(_) => {
                    let e = EngineError::InvalidState(
                        format!("set: '{}' is not a valid number", tokens[2]),
                    );
                    self.set_error(&e); return e.c_code();
                }
            };
            self.set_property(tokens[1], prop_val)
        }

        "add" if tokens.len() == 3 => {
            let delta: f64 = match tokens[2].parse() {
                Ok(v) => v,
                Err(_) => {
                    let e = EngineError::InvalidState(
                        format!("add: '{}' is not a valid number", tokens[2]),
                    );
                    self.set_error(&e); return e.c_code();
                }
            };
            // Read current → add delta → write back (mpv `cmd_add`).
            let Some(cur) = self.property(tokens[1]) else {
                let e = EngineError::NotFound(
                    format!("add: property '{}' unavailable", tokens[1]),
                );
                self.set_error(&e); return e.c_code();
            };
            self.set_property(tokens[1], cur + delta)
        }

        "seek" if tokens.len() >= 2 => {
            let secs: f64 = match tokens[1].parse() {
                Ok(v) => v,
                Err(_) => {
                    let e = EngineError::InvalidState("seek: invalid seconds".into());
                    self.set_error(&e); return e.c_code();
                }
            };
            let relative = tokens.get(2).map(|t| *t == "relative").unwrap_or(false);
            let target = if relative {
                (self.property("position").unwrap_or(0.0) + secs).max(0.0)
            } else {
                secs
            };
            self.do_seek(target)
        }

        "stop" => {
            // Pause + seek to 0 (mpv `cmd_stop`: sets `stop_play = PT_STOP`,
            // which flushes the queue and seeks to 0; `command.c:7556`).
            self.do_pause();
            self.do_seek(0.0)
        }

        other => {
            let e = EngineError::NotFound(format!("unknown command '{other}'"));
            self.set_error(&e); e.c_code()
        }
    }
}
```

> Note the asymmetry with the draft this replaces: no `CStr::from_ptr` on a
> non-null-terminated `&str` slice, no raw-pointer re-entry while `&mut` is
> live, no dead `let set_name = other;` / `let _ = muted;`, and `cycle` no
> longer mis-toggles numeric properties.

---

## Step 9 — Update `engine.h`

Run `cargo xtask gen-header` after all Rust changes compile. But the following
must be **manually verified** in the generated output (or added to cbindgen annotations):

```c
/* ABI 0.5 additions */
#define ENGINE_PROPERTY_VOLUME 4
#define ENGINE_PROPERTY_SPEED  5
#define ENGINE_PROPERTY_MUTE   6

/* New functions */
int engine_set_property(struct engine_ctx *ctx, const char *property_name, double value);
double engine_get_property(const struct engine_ctx *ctx, const char *property_name);
int engine_command(struct engine_ctx *ctx, const char *command);
```

The `ENGINE_API_VERSION` macro will update automatically because the Rust constant
is the source of truth for cbindgen.

---

## Step 10 — Tests

### Rust unit tests — add to `ffi/src/lib.rs` (or a new `ffi/tests/` file)

```
set_volume_clamps_observers:
    create ctx, observe volume, set_property("volume", 75.0), wait_event →
    PropertyChanged(id, VOLUME, 75.0). ✓

set_speed_applies_to_clock:
    create ctx, load file, play, set_property("speed", 2.0) →
    params.speed == 2.0 AND clock.set_rate called with 2.0
    (verify clock advances at 2× by sleeping briefly and reading position). ✓

command_cycle_pause:
    load + play → command("cycle pause") → state == Paused.
    command("cycle pause") again → state == Playing. ✓

command_add_volume:
    set_property("volume", 50.0); command("add volume 10") →
    get_property("volume") == 60.0. ✓

command_set_pause_alias:
    load + play → command("set pause 1") → state == Paused. ✓

command_seek_relative:
    load + play 0.5s → command("seek 0.3 relative") →
    seek target ≈ 0.8s. ✓

command_stop:
    load + play → command("stop") → state == Seeking (async seek to 0 in
    flight; completes on the first post-seek frame), position == 0. ✓
    (The plan sketch previously said Paused — corrected 2026-10: `stop`
    issues pause + seek-to-0, and seek completion is asynchronous.)

engine_get_property_unknown_returns_minus_one:
    get_property("nonexistent") == -1.0. ✓

engine_set_property_unknown_returns_not_found:
    set_property("nonexistent", 1.0) == -6. ✓
```

### C integration test — new `prop_set_test.c` (ephemeral /tmp harness, not committed; regenerate `smoke.mp4` per `archive/07-session-summary-2026-08.md` fixture recipe)

```c
engine_ctx *ctx = engine_create(ENGINE_BACKEND_VULKAN, NULL);
engine_load_file(ctx, "smoke.mp4");

/* volume round-trip */
engine_set_property(ctx, "volume", 75.0);
assert(engine_get_property(ctx, "volume") == 75.0);

/* speed → observe */
engine_observe_property(ctx, 99, "speed");
engine_set_property(ctx, "speed", 2.0);
engine_event_t ev;
assert(engine_wait_event(ctx, &ev, 1.0) == 1);
assert(ev.event_type == ENGINE_EVENT_PROPERTY_CHANGED);
assert(ev.data.property.property_id == 99);
assert(ev.data.property.property_kind == ENGINE_PROPERTY_SPEED);
assert(ev.data.property.property_value == 2.0);

/* command */
engine_play(ctx);
engine_command(ctx, "cycle pause");
assert(engine_state(ctx) == ENGINE_STATE_PAUSED);
engine_command(ctx, "add volume 5");
assert(engine_get_property(ctx, "volume") == 80.0);

engine_destroy(ctx);
```

---

## Step 11 — Verify & update docs

```sh
# run from the avio repo root
cargo check --workspace --no-default-features           # must be zero errors
cargo check --workspace --all-targets --no-default-features
cargo test  --workspace --no-default-features           # all tests pass
cargo check --workspace --features linux-vaapi-vulkan,libplacebo  # canonical baseline
cargo xtask check-header                                 # green
```

Update `docs/02-current-state.md` (Done section, ABI 0.5 row).
Update `docs/09-master-plan-status.md` — mark:
- `engine_set_property` → **DONE**
- `engine_get_property` (unified getter) → **DONE**
- `engine_command` (string command dispatch) → **DONE**
- `volume`/`speed`/`mute` properties → **DONE (headless)**
- ABI 0.5 → **DONE**

---

## What this does NOT cover (deferred)

| Item | Why deferred |
|---|---|
| `engine_set_property_string` (string-valued props) | Needs `engine_node_t` / mpv-node-like type; not needed yet |
| `engine_command_node` (structured commands) | Same reason |
| Playlist API (`engine_playlist_append/next/prev`) | Needs `PlaybackSession` to manage a queue; separate plan |
| Chapter navigation | Needs `VideoDecoder` to expose chapter timestamps |
| Track selection (audio/subtitle stream switching) | Needs re-open or `avformat_seek` to a different stream |
| `engine_set_log_level` | Trivial; add whenever needed |
| Audio backend wiring for volume/mute/speed | Phase 5, hardware-gated |
| Speed → pitch-corrected audio | Phase 5 |
