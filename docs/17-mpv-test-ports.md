# mpv Test-Harness Port Ledger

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
