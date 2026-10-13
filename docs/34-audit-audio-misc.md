# docs/34 — audit: audio-misc (mpv `audio/`, `sub/`, `osdep/`, `ta/`, `etc/`, `fuzzers/`, `test/`, `TOOLS/`, leftovers)

READ-ONLY audit. No code touched. Pins: Avio main @ `c531cc9`, mpv ref @ `c3ac7f3`
(both verified at session start). mpv `MPV_VERSION` = `0.41.0-UNKNOWN`.
Worktree/branch: `agent/audit-misc`.

Scope note: the prompt lists `audio/resample/`, `osdep/threads*`, `osdep/terminal-*`,
`waftools/`, `DOCS/`, `tools/` — none exist under those exact names at this mpv
pin. Resample lives in `filters/f_swresample.{c,h}` (+ `test/swresample.c`);
threads are `osdep/threads-posix.{c,h}` + `threads.h` (no `threads*` beyond that);
terminal is `osdep/terminal-{dummy,unix,win}.c` + `terminal.h` (no `terminal-*` glob
file); there is no `waftools/` (build is meson-only); docs are `DOCS/` (caps) and
tooling is `TOOLS/` (caps, no `tools/`). Each is audited below under its real name.

---

## 1. Per-subdir roles + `docs/25` ruling verdicts

### 1a. `audio/out/` (drivers: `ao.c`, `ao.h`, `internal.h`, `buffer.c`, 20 `ao_*.c/m`)

- Role: one `struct ao_driver` vtable per OS audio API (push vs pull), plus the
  core (`ao.c`: device list, hotplug events, `ao_get_delay`) and the ring
  (`buffer.c`).
- `docs/25` ruling: `audio/out/ao_*.c`, `internal.h` → **PORT driver shapes into
  `docs/08`**, with `ao_sdl/ao_oss/ao_pcm/ao_lavc/ao_null(as impl)` OUT but
  null-FALLBACK behavior kept. **CONFIRMED**, with two pin defects (§5, minor).

### 1b. `audio/decode/` (`ad_lavc.c`, `ad_spdif.c`, `ad_dsd.c`)

- Role: audio decoder wrappers — `ad_lavc` (generic libavcodec audio),
  `ad_spdif` (IEC61937 passthrough mux via libavformat), `ad_dsd` (DSD).
- `docs/25` ruling: `audio/decode/` → **PORT plumbing shape into `docs/10`**.
  **DISPUTED as filed**: Avio's audio decode path is `decode/src/audio.rs`
  (libavcodec direct), and the subtitle-oriented `docs/10` contains zero
  `ad_*` cites — the ruling points at the wrong doc. De-facto stance is
  PORT-into-`decode/src/audio.rs` (custom, no per-file cites). No behavior
  defect follows (all three are thin libavcodec wrappers, nothing to port but
  "open codec, feed packets"), but the ruling line should say `decode/`, not
  `docs/10`. Minor defect §5.

### 1c. `audio/filter/` (`af_drop/format/lavcac3enc/lavfi_tempo/rubberband/scaletempo{,2}{,_internals}`)

- Role: in-graph audio filters (format convert, drop, tempo/speed, AC3 encode).
- `docs/25` ruling: `audio/filter/` is **not named** in docs/25 (only top-level
  `filters/` → REF for Tier fallback, "no filter graph in v1"). **CONFIRMED by
  omission and correct**: Avio has no audio filter graph; tempo is out of scope
  and `rubato` resampling is owned directly (`audio/src/cpal_backend.rs:50-51`).
  No defect — but recommend naming `audio/filter/` explicitly OUT in docs/25 so a
  future tempo request can't side-door through `af_scaletempo.c`.

### 1d. `audio/` top (`aframe.c/h`, `chmap*.c/h`, `chmap_sel*.c/h`, `fmt-conversion`, `format.c/h`)

- Role: audio frame container (`aframe`), channel-map tables + fallback
  selection (`chmap`, `chmap_sel`, `chmap_avchannel`), sample-format tables.
- `docs/25` ruling: covered only via ledger `docs/16` row 3 (chmap PORT as
  behavior model). **CONFIRMED**: `audio/tests/mpv_chmap.rs` ports `test_sel`
  (`test/chmap.c:158-198`); `aframe`/`format.c`/`fmt-conversion` correctly left
  as engine-owned types (`AudioFormat` in `audio/src/lib.rs`). No defect.

### 1e. resample (real location: `filters/f_swresample.{c,h}` + `test/swresample.c`)

- Role: libswresample wrapped as an `mp_filter`; `test/swresample.c`
  (`check_reference`, `:632-753`) is the oracle for downmix/rate-convert math.
- `docs/25` ruling: `filters/` → REF for Tier fallback, no graph in v1; ledger
  row 9 makes swresample PARTIAL (port `check_reference` table only).
  **CONFIRMED with one flagged divergence** (see §5 P1/F2): the ported
  `audio/tests/mpv_swresample.rs` header self-records skipping the ~30
  hand-computed downmix-coefficient rows the ledger prescribes as the downmix
  spec. Deferred table D13 already flags exactly this; no new defect, but the
  re-verdict below (§4, verdict 3) is MISMATCH-by-omission until the downmix
  slice lands.

### 1f. `sub/` decoders (`dec_sub.c/h`, `sd_ass.c`, `sd_lavc.c`, `lavc_conv.c`, `sd.h`, `sd_sbr.c`)

- Role: subtitle decode-vs-render split — `dec_sub` (track state, `sub_read_packets`,
  `sub_get_bitmaps`), `sd_ass` (text → libass), `sd_lavc` (bitmap via libavcodec),
  `lavc_conv` (SRT/SSA/MicroDVD/… → ASS events), `sd_sbr` (render-to-bitmap helper).
- `docs/25` ruling: **PORT plumbing shape into `docs/10`**. **CONFIRMED**:
  `docs/10` §2 table + lifecycle rows cite all five with verified pins
  (`sd_ass.c:44-46` struct, `:531` set_frame_size, `:781` render_frame;
  `dec_sub.h:60` `sub_read_packets`), and `render/src/ass.rs` + `render/src/subtitle.rs`
  implement the shape (one renderer, PTS-driven, `changed` gate). `sd_sbr.c`
  unmentioned anywhere in Avio — correct (internal blit helper, covered by the
  packer/draw_bmp port).

### 1g. `sub/` render (`osd.c/h`, `osd_libass.c`, `osd_state.h`, `draw_bmp.c/h`, `packer.c/h`, `img_convert.c/h`, `ass_mp.{c,h}`, `filter_{jsre,regex,sdh}.c`)

- Role: OSD/subtitle compositing (`osd_draw`, `mp_osd_res` sizing), ASS→RGBA
  raster blits (`draw_ass_rgba` in both `packer.c:154` and `draw_bmp.c:295`),
  bitmap→image blits, SDH/regex/js post-filters.
- `docs/25` ruling: `player/osd.c`, `sub/osd*.c` → **OUT (NEVER)**; "subtitle
  rendering (libass overlay) is Phase 5", "OSD chrome is not". **CONFIRMED with
  a boundary worth stating explicitly**: Avio ports the *pixel math*
  (`render/src/ass.rs:275-281` cites `packer.c:156-184` + `draw_bmp.c:304-322`,
  verified byte-identical shape incl. `v*a*chan/(255*255)` numerators) while
  leaving the OSD state machine (`osd_state.h`, `osd_render`, `--sub-pos`,
  SDH filters) out. That is the right cut — math without chrome — and the one
  deliberate deviation (premultiplied-BGRA accumulation vs mpv straight-RGBA
  working buffer, `ass.rs:278-283`) is documented at the deviation site.
  `filter_jsre/filter_regex/filter_sdh` correctly absent (player-side subtitle
  post-processing; ledger D10 parks only the SDH *expectation table* as spec).
  No defect.

### 1h. `osdep/` (timers, threads, terminal, paths, subprocess, platform shells)

- Role: platform facts — QPC/clock, thread setup, wakeup pipes (`io.c`),
  terminal backends, per-OS paths, `android/` strnlen shim, `mac/` Swift app
  shell, win32 manifests.
- `docs/25` ruling: `osdep/timer*.c`, `threads*.c`, `terminal-*.c` → **REF for
  platform facts only; Rust std owns ours**. **CONFIRMED**: no `osdep/` logic
  ported beyond the clock-arithmetic rows (`core/tests/mpv_ports_clock.rs`,
  ledger row 6, loose timekeeping bounds by design). `main-fn-*`, `mpv.rc`,
  manifest, `mac/` Swift shell, `android/` beyond strnlen all correctly OUT
  (player packaging). No defect.

### 1i. `ta/` + `mpv_talloc.h`

- Role: mpv's hierarchical allocator (`ta/ta_talloc.h`; `mpv_talloc.h` is a
  5-line shim including it).
- `docs/25` ruling: **OUT — "their allocator, Rust owns ours"**.
  **CONFIRMED**: zero `talloc` usage in Avio source (only a style prohibition in
  ledger §"never transliterate C idioms", `docs/16:765`). No defect.

### 1j. `etc/` (mpv.conf, input.conf, builtin.conf, desktop files, completions)

- Role: player option layer + config files + desktop packaging.
- `docs/25` ruling: `player/configfiles.c`, `options/`, `etc/` → **OUT (NEVER)**.
  **CONFIRMED**: Avio has no config-file surface; typed API per superpowered
  delta 3. No defect.

### 1k. `fuzzers/` + `test/` (as suite)

- Role: mpv's own harnesses (`fuzzer_{json,load,loadfile_direct,options_parser,set_property}`);
  `test/` holds both unit oracles (ported per ledger) and player-loop fixtures.
- `docs/25` ruling: **OUT as suite; selected cases ported** (`docs/17` closed →
  now ledger `docs/16` §1c/§2 + deferred `docs/18` §11). **CONFIRMED**: every
  audio/sub-relevant mpv test has a ledger disposition — chmap row 3 CLAIMED,
  swresample row 9 CLAIMED-partial, language guess-half D11 deferred, sdh-filter
  D10 deferred, codepoint-width row 14 parked. Fuzzing correctly not adopted
  (no harness in tree). No defect.

### 1l. `TOOLS/` + `DOCS/` + top-level leftovers (`misc/`, `common/`, `options/`, `include/`)

- Role: `TOOLS/` (lua helpers, osxbundle, font/glyph generators), `DOCS/`
  (man pages, interface-changes), `misc/` (bstr, json, language, charset),
  `common/` (msg, playlist, encode), `options/`, `include/mpv/`.
- `docs/25` ruling: `DOCS/`, `TOOLS/`, `etc/` → OUT ("ours live here");
  `common/`, `misc/` → REF case-by-case; `options/` → OUT; `include/mpv/`
  → MIRROR. **CONFIRMED**: `misc/language.c` half-ported (`mpv_language.rs`,
  `mp_match_lang` only, D11 defers the filename-guess half); `misc/json.c`
  rules live in ledger style notes; nothing from `TOOLS/`/`DOCS/`/`options/`
  in tree. No defect. (S
...[truncated 11928 chars]