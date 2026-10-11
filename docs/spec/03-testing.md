# Spec 03 — Testing (runners, proof, standards)

## The two runners (no third — `docs/17` §4)

1. `cargo test`: `cargo test --workspace --no-default-features` (pure Rust,
   298 asserts / 35 suites, green) + feature-gated decode/media tests
   (`engine-decode --features ffmpeg`, incl. format matrix + 11 CpuFrame tests
   with lavfi fixture).
2. C harness: `ffi/tests/c/run.sh` (Linux) + `run.ps1` (Windows, mirrors
   recipes + matrix, `run.sh` untouched). Fixtures regen-only under
   `target/c-harness/fixtures/` (lavfi `testsrc2`/sine recipes + full 17-file
   matrix behind `FULL_MATRIX=1`); `*.mp4/*.mkv/*.ts` gitignored, never
   committed. Counts: **472 asserts Unix / 470 Windows** (delta = `eof.c`
   pipe branch: 3 Unix CHECKs vs 1 non-Unix `-1` assert — pins spec both ways).

## Standards (enforced in review)

- New binary ⇒ extend compile+run loops in the same change.
- Hardware-gated tests print EXECUTED/SKIPPED counts like headless ones — on
  the VM and CI they skip, and a skip must never look green.
- An embedder-side stress consumer (hold-N-frames + seek storm + mid-stream
  resolution change) is the standing answer to black-screen/starvation cases;
  the current harness can't produce them yet.
- Fixture recipe is `run.sh` §3 (`testsrc2 … -c:v mpeg4 -g 12 -sc_threshold 0`
  — keyframe math is load-bearing for seek asserts; wrong fixtures fail rows
  that belong to the engine).
- EXECUTED-vs-SKIPPED counts printed, never green-that-ran-nothing (53/0 on
  the decode suite is the reference example).
- Divergence logs live in file headers (CUT rows + one-line reasons).
- Windows shims (`common.h` QPC/nanosleep, `pthread_win32.h` create/join) are
  additive, Unix-identical, commented with scope.

## Port ledger status (`docs/17`, landing record §7)

22 mpv test programs: 14 landed (incl. documented overrides: `img_format`,
`repack`, `lavfi_complex`), 2 parked specs (`sdh_filter`, `codepoint_width`),
5 standing NOs (crypto, gl_video, sws, zimg, encode), row-2 language module +
file tests landed, leftovers closed. No open ledger file work.

## Review ask

Gaps between "asserted" and "proven", skipped-but-unreported rows, fixture
drift, harness portability hazards. Cite `file:line`.
