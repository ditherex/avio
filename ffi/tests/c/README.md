# C ABI harnesses (`ffi/tests/c/`)

Plain-C integration tests against the public contract (`ffi/include/engine.h`,
cbindgen-generated — never hand-edited). They recreate the `/tmp/opencode/`
harnesses lost to a VM reset (see
`docs/archive/07-session-summary-2026-08.md` §"Final verification" +
§"Environment notes"), as committed files.

## Harness x assertion matrix

| binary | asserts |
|---|---|
| `smoke` | load → play → 3 paced frames (`pts` 0.000/0.040/0.080, 64x48) → `seek(0.5)` → `SEEK_DONE pos~=0.5` → `pos_after_seek` near target → post-seek frame `pts >= 0.4` (lower bound only: the flush guarantees post-seek provenance, evict-oldest does not guarantee proximity) |
| `props` | 32 checks: pre-load sentinels (position/duration −1, `IDLE`, play/seek rejected, unknown property → −6) → post-load polls → position advance → observe initial events + duplicate-id → −5 → seek-target-while-seeking (frozen clock, play-while-seeking, coalescing settles at the LAST target) → unobserve (in-flight events KEPT per mpv, then quiet) → unobserve-unknown/all → reload resets position to 0 |
| `eof` | `seek(99.0)` on a ~2 s file clamps to duration (position poll) → rewind coalesces → play → every frame popped until `EndOfFile` (tally ≥ 40, max PTS within 0.15 of duration) → state `ENDED`, position at end → post-EOF `seek(0.5)` resumes → S7: callback install fires once + request_event edges (−6/−100/−5) → mask off suppresses an observed volume change, re-enable delivers → callback fired throughout → Unix pipe wake→POLLIN→drain→zero-wait empty |
| `node` | S6 NODE core over FFI (no fixture): `event_to_node` for synthetic `FILE_LOADED` (duration + stream counts) + `PROPERTY_CHANGED` (reply-userdata/name/value) + null/unknown edges → `command_node` ARRAY parity (`set`/`cycle-mute`, unknown → −6, result untouched) + MAP rules (`_name` runs zero-arg commands, named args → −6, missing `_name` → −100, reserved formats → −100) → `command_ret` argv + empty-MAP result → `free_node_contents` lifecycle |
| `playlist` | ABI 0.7 queue + S8 lifecycle (two 1 s fixtures, 64x48 vs 80x60): append/get/pos/count → load A asserts `START_FILE`→`FILE_LOADED` order + `VIDEO_RECONFIG` 64x48 → play → EOF(entry 0) auto-advances → `FILE_LOADED(entry 1)` + `VIDEO_RECONFIG` 80x60 + OSD spot-checks (duration `00:00:0x`, volume `100`, mute `no`, unknown → −6) → drain to EOF(1), stays `ENDED` → seek chain `SEEK_START`→`PLAYBACK_RESTART`→`SEEK_DONE ~= 0.5` → prev/clear |

Row-4 equivalence (`libmpv_test_file_loading`, no new coverage needed):
`smoke.c` already does load→`FILE_LOADED`→`END_FILE`; upstream adds nothing
except `vo=null ao=null`, which is our only mode.

## Build + run

```sh
ffi/tests/c/run.sh
```

`run.sh` (fails loudly on any failed step):

1. `cargo build -p engine-ffi --features linux-vaapi-vulkan,libplacebo`
2. Regenerates the fixture with the archived recipe —
   `ffmpeg -f lavfi -i "testsrc2=size=64x48:rate=25:duration=2" -c:v mpeg4 -g 12 -sc_threshold 0`
   — into `target/c-harness/fixtures/` (`target/` and `*.mp4` are gitignored,
   so no artifacts are ever tracked).
3. Rediscovers every runtime lib dir (hardcodes nothing): gcc and glibc
   dirs via `cc -print-file-name=` (the compiler-linked nix loader+libc is
   the only consistent libc — forcing the archived channel glibc 2.40 breaks
   with a loader/symbol mismatch, verified), the channel glibc re-queried
   via `nix-env -f ~/.nix-defexpr/channels/nixpkgs-stable-25_05 -qaP
   --out-path -A glibc` for the record, remaining `DT_NEEDED` sonames by
   constrained glob over `/nix/store/*/lib` with an `ldd` fixpoint gate —
   the run aborts if any `=> not found` remains.
4. Compiles each harness with `gcc -std=c11 -Wall -Wextra` against
   `ffi/include/engine.h`, linking the fresh `target/debug/libengine_ffi.so`.
   Native `-l` deps come from cargo's own build outputs
   (`target/debug/build/*/output`), `-L` dirs from the probed path above —
   both derived, never hardcoded.
5. Runs all three under `timeout 120` with the `LD_LIBRARY_PATH` prefix
   (any non-zero harness exit aborts the script).

On this VM, source the cargo env first (every new shell):
`source /tmp/avio-env.sh` (written by `scripts/setup-cargo-config.sh`).

## Constraints (do not break)

- Software-decode path only: no `engine_init_renderer`, no GPU, no display.
  The engine's VAAPI→software fallback emits `ENGINE_EVENT_WARNING`; the
  wait helpers in `common.h` skip it.
- `engine_wait_event` drain loops test `== 1`. `== 0` means *timeout* —
  inverting the test spins forever (the archived smoke-test hang).
- Playback is clock-paced in real time: a full 2 s play-through takes ~2 s
  of wall time; size all timeouts accordingly.
- mpv observe semantics: events queued before `engine_unobserve_property`
  are still delivered — drain in-flight events first, then assert quiet.
