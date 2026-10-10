# Master Plan 0.6 — Roadmap 0.5→1.0 + ABI 0.6 Blueprint

> **Purpose:** (1) the roadmap from ABI 0.5 to the 1.0 freeze, and (2) the
> executable blueprint for **ABI 0.6 — typed property values + string
> properties**. Companion to `11-next-feature-plan.md` (ABI 0.5); the pattern is
> one plan doc per version, executed top-to-bottom.
>
> **Baseline:** `cargo check --workspace --features linux-vaapi-vulkan,libplacebo`
> must be zero errors before starting (the canonical baseline, `AGENTS.md`).
> mpv reference: `../mpv/`.

---

## Part 1 — Roadmap: ABI 0.5 → 1.0

| Version | Scope | Exit criteria (what "done" means) |
|---|---|---|
| **0.5** | Write-side properties + command dispatch (`engine_set_property`, `engine_get_property`, `engine_command`; volume/speed/mute) | `11-next-feature-plan.md` steps 1–11 green; `ENGINE_API_VERSION` = 0.5 |
| **0.6** (this plan) | Typed property values + string properties + media-metadata plumbing | string getter/setter + `format`/`codec`/`media-title`/`filename`/`path` props; tests green; 0.6 |
| **0.7** | Playlist API (`engine_playlist_append/next/prev/clear`, current-index props) **incl. EOF auto-advance** | next entry auto-plays at EOF (`STATUS_EOF`, `playloop.c:912`); playlist props mirror `command.c:4682–4686` |
| **0.8** | Chapters + track-list | chapter/track properties + seek-to-chapter; `MP_EVENT_CHANGE_PLAYLIST`/chapter events (`command.c:4874–4888`) |
| **0.9** | Subtitles (libass via FFI, `10-subtitle-design.md`) + first real audio backend (PipeWire) | rendered subtitle track + audible audio on Linux |
| **1.0** | Freeze | see criteria below |

**1.0 freeze criteria:**
1. ABI shape stable for two consecutive releases (no signature/constant changes in between).
2. Runtime-validated on ≥ 2 platforms — at least one with a real GPU/display path (hardware or lavapipe, `05-next-steps.md` Step 3/4).
3. Zero remaining headless-testable gaps: everything left on the roadmap requires a screen, audio device, or second OS.
4. Error-code table frozen; `docs/` final (roadmap rows above all DONE in `09-master-plan-status.md`).
5. The webcore compositor consumer builds against `engine.h` for playback + properties + playlist.

Version ordering rule: no version starts before its predecessor is fully green
(0.7 needs 0.6's `engine_format_t`/`engine_free` to return playlist data as
strings/ints). Each version also keeps the session discipline from
`04-decisions.md`: end with `cargo check --workspace
--features linux-vaapi-vulkan,libplacebo` zero errors + doc updates.

---

## Part 2 — ABI 0.6 Blueprint

### 2.1 What it delivers and why

Today every property is a `double` (`engine_get_property`, observe events). A
UI consumer cannot show a media title, file name, or codec string through a
double channel, and encoding strings into doubles would poison the ABI
permanently. 0.6 adds a typed value model the mpv way:

1. **`engine_format_t`** — declared value type per property (STRING / FLAG / DOUBLE; INT64/NODE reserved).
2. **`engine_get_property_string`** — string value for *any* property (mpv `mpv_get_property_string`, `player/client.c:1493`; every property stringifies via `M_PROPERTY_GET_STRING`, `options/m_property.h:72`).
3. **`engine_set_property_string`** — parse a string into the property's format (mpv `mpv_set_property_string`, `client.c:1345`).
4. **`engine_get_property_format`** — what type a property really is (mpv's `mpv_get_property` format negotiation; `M_PROPERTY_GET_TYPE`, `m_property.h:33`).
5. **`engine_free`** — frees ABI-allocated strings (mpv `mpv_free`, `client.c:2128`).
6. **New string properties** — `filename`, `path`, `media-title`, `format`, `video-codec`, `audio-codec` — backed by new decode-layer metadata plumbing.

`ENGINE_FORMAT_NODE` (mpv-node analog) is **not** implemented in 0.6 — it lands
with the playlist/track-list work (0.7/0.8) when a structured value type is
actually needed.

### 2.2 Design decisions

- **Typed reads, not a variant explosion.** The double `engine_get_property`
  stays unchanged for double-typed properties. The internal reader (Step 6 of
  plan 11, `EngineCtx::property`) returns a small enum:
  ```rust
  enum PropertyValue { Double(f64), Flag(bool), String(String) }
  ```
  The extern getters unwrap to their format. Observe events remain `f64`
  (flag → 0.0/1.0) — no observer breakage.
- **Stringification** (mpv `M_PROPERTY_GET_STRING` semantics): DOUBLE →
  decimal (`%.3f` for time-like, matching mpv `time-pos`), FLAG → `"yes"` /
  `"no"`, STRING → passthrough. Verify against mpv's output on a real file.
- **`set_property_string` parsing** (mpv `mpv_set_property_string`): DOUBLE
  props parse `f64`; FLAG props accept `yes/no/true/false/1/0` (mpv
  `mp_parse_yes_no`, `options/m_option.c`); STRING props pass through. Parse
  failure → `EngineError::InvalidState` (`-5`), like plan 11's setter.
- **Memory contract:** getters that return strings allocate with `libc::malloc`
  and fill the NUL-terminated bytes; `engine_free` calls `libc::free`. Never
  use Rust's allocator across the ABI (CString::into_raw / Box::from_raw is
  the classic footgun here).
- **Null-safety:** all new externs follow plan 11's rule — null ctx returns the
  error code (`-100`), never a panic across FFI; null `name`/`value` →
  `InvalidState`.

### 2.3 ABI surface

```c
typedef enum {
    ENGINE_FORMAT_STRING     = 1,  /* NUL-terminated char* (malloc'd; engine_free) */
    ENGINE_FORMAT_OSD_STRING = 2,  /* like STRING, prettified for display (reserved) */
    ENGINE_FORMAT_FLAG       = 3,  /* bool, stringified "yes"/"no" */
    ENGINE_FORMAT_INT64      = 4,  /* reserved for 0.7+ */
    ENGINE_FORMAT_DOUBLE     = 5,  /* double */
    ENGINE_FORMAT_NODE       = 6,  /* reserved for 0.7+ (playlist/track-list) */
} engine_format_t;

/* Declared value type of a property, or -1 if the name is unknown. */
engine_format_t engine_get_property_format(const struct engine_ctx *ctx,
                                           const char *name);

/* String value of any property. Returns 0, or a negative error code.
 * *out is malloc'd; the caller must free it with engine_free(). */
int engine_get_property_string(const struct engine_ctx *ctx, const char *name,
                               char **out);

/* Parse value per the property's format and set it. Returns 0 or an error code. */
int engine_set_property_string(struct engine_ctx *ctx, const char *name,
                               const char *value);

/* Free memory returned by the ABI (only strings from the getters above). */
void engine_free(void *ptr);
```

`ENGINE_API_VERSION` → `(0 << 16) | 6`.

### 2.4 Property format table

| Property | Format | New in 0.6? | Source / mpv ref |
|---|---|---|---|
| `position` / `time-pos` | DOUBLE | — | clock; `playloop.c:555-569` |
| `duration` | DOUBLE | — | session |
| `state` | DOUBLE | — | state machine (`int` code, kept double for observe) |
| `volume` | DOUBLE | — | `command.c` `volume` |
| `speed` / `playback-speed` | DOUBLE | — | `command.c` `speed` |
| `mute` | FLAG | — | `command.c` `mute` |
| `filename` | STRING | yes | basename of loaded path; `command.c:4614` |
| `path` | STRING | yes | path as given to `engine_load_file`; `command.c:4618` |
| `media-title` | STRING | yes | demuxer metadata tag `title`, fallback = `filename`; `command.c:4619` (`mp_property_media_title` falls back to filename) |
| `format` | STRING | yes | `AVFormatContext.iformat->name`; mpv `demuxer-lavf-format` |
| `video-codec` | STRING | yes | first video stream codec name; `avcodec_get_name` |
| `audio-codec` | STRING | yes | first audio stream codec name; mpv `audio-codec` |

`PropertyKind` grows: `Filename = 7`, `Path = 8`, `MediaTitle = 9`, `Format = 10`,
`VideoCodec = 11`, `AudioCodec = 12` (constants follow in `ffi/src/lib.rs`, and
`from_name` accepts the mpv spellings above). String-typed kinds return `None`
from the double reader — they are not double-readable.

### 2.5 Decode-layer plumbing (the only non-FFI code work)

`decode/src/demux.rs` today exposes `StreamInfo` (codec id, dims, fps — no
names) and `Demuxer` (no container name, no tags). Add:

1. **`StreamInfo.codec_name: Option<String>`** — from `avcodec_get_name(codec_id)` (FFmpeg `libavcodec/avcodec.h`).
2. **`Demuxer.format_name: Option<String>` / `long_format_name: Option<String>`** — from `fmt_ctx->iformat->name` / `->long_name`.
3. **`Demuxer.tags: Vec<(String, String)>`** — iterate `fmt_ctx->metadata` with the `av_dict_get(fmt_ctx->metadata, "", prev, AV_DICT_IGNORE_SUFFIX)` loop (FFmpeg's canonical dict-iteration idiom; never read `AVDictionaryEntry` list pointers directly).

mpv's analog is `mp_tags` on the demuxer (`demux/demux.c`) surfaced as the
`metadata` property (`command.c:4648`). We do **not** expose the `metadata` map
itself in 0.6 (needs NODE/list) — only the scalar strings that read from it.

Flow: `open_video_decoder` → `PlaybackSession` → `EngineCtx` (`engine_load_file`
stores a small `MediaInfo { format_name, tags, codec names }` for the property
readers). `media-title` lookup order mirrors mpv: `tags["title"]`, else
filename.

### 2.6 Ordered work steps

1. `decode`: add `codec_name`, `format_name`, `tags` (2.5); update `StreamInfo`/`Demuxer` construction. Unit-test extraction against a generated fixture (same trick as `decode/tests/format_coverage.rs`).
2. `core`: `PropertyKind` += six string kinds + `from_name` spellings; `EngineCtx::property` (plan 11 Step 6) returns `PropertyValue` for double/flag/string kinds.
3. `ffi`: `engine_format_t` + `ENGINE_FORMAT_*` constants; `PropertyKind::format()` table; bump version to 0.6.
4. `ffi`: `engine_get_property_format`, `engine_get_property_string`, `engine_set_property_string`, `engine_free` per 2.2/2.3; internal stringify/parse helpers.
5. `ffi`: wire `engine_load_file` to fill `MediaInfo`.
6. `cargo xtask gen-header`; manually verify the new declarations in `engine.h`.
7. Tests (below), then verify + docs (`09-master-plan-status.md` rows → DONE, `02-current-state.md`).

### 2.7 Tests & verification

Rust unit tests (headless):
- `get_property_format` returns DOUBLE for `volume`, FLAG for `mute`, STRING for `filename`/`media-title`; `-1` for unknown.
- `get_property_string("volume")` == `"75"`-ish (decimal stringify), `("mute")` == `"yes"`/`"no"`.
- `set_property_string("mute", "yes")` flips mute; `set_property_string("speed", "2")` sets rate; bad flag string → `-5`.
- `media-title` round-trip: load fixture with a `title` tag → `get_property_string("media-title")` == tag; fixture without → falls back to filename.
- `filename`/`path`/`format`/`video-codec`/`audio-codec` against fixtures.
- `engine_free` on a returned string (no double-free, no leak under the allocator).

C integration test — new `prop_str_test.c` (ephemeral /tmp harness, not committed; regenerate fixtures per `archive/07-session-summary-2026-08.md` recipe, same pattern as plan 11):
```c
engine_load_file(ctx, "smoke.mp4");
char *title = NULL;
assert(engine_get_property_string(ctx, "media-title", &title) == 0);
assert(title != NULL && strlen(title) > 0);
engine_free(title);
assert(engine_get_property_format(ctx, "mute") == ENGINE_FORMAT_FLAG);
engine_set_property_string(ctx, "mute", "yes");
assert(engine_get_property_string(ctx, "mute", &title) == 0);
assert(strcmp(title, "yes") == 0);
engine_free(title);
```

Verification (from repo root):
```sh
cargo check --workspace --no-default-features           # zero errors
cargo check --workspace --all-targets --no-default-features
cargo test  --workspace --no-default-features           # all pass
cargo check --workspace --features linux-vaapi-vulkan,libplacebo
cargo xtask check-header                                 # green
```

### 2.8 What 0.6 does NOT cover

| Item | Where |
|---|---|
| `ENGINE_FORMAT_NODE` + structured values | 0.7/0.8 (playlist, track-list) |
| `metadata` (key-value map) property | 0.8 (needs NODE/list) |
| Playlist API + EOF auto-advance | 0.7 |
| Chapters, track-list | 0.8 |
| Subtitles, real audio backend | 0.9 |
| `engine_get_property_int64` | only when an INT64 property exists |
| OSD string formatting parity with mpv | verify on a real file later (Step 3/4) |

---

## Part 3 — Relationship to other docs

- `11-next-feature-plan.md` — ABI 0.5; must land first (0.6 reuses its
  `property`/`set_property` internal methods and null-safety pattern).
- `09-master-plan-status.md` — mark 0.6 rows DONE as each step lands.
- `02-current-state.md` / `04-decisions.md` — reflect the typed-value decision
  (2.2) as a ratified decision; update the "Done" table.
- `05-next-steps.md` — 0.6 is headless-testable; the hardware-gated steps
  (3–6) remain unchanged.
