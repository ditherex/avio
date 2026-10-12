# `ffi/tests/c/` — C11 ABI harnesses

Plain-C integration tests against `ffi/include/engine.h`. Local spec: `README.md` (assertion matrix). Run recipe: `run.sh`.

## Commands (from repo root)

```sh
ffi/tests/c/run.sh   # builds cdylib + fixtures, compiles + runs all 10 binaries (smoke/props/eof/playlist/node + 5 mpv_*); ALL GREEN required
ffi/tests/c/run.ps1  # Windows mirror (same recipes + matrix); run.sh itself is Linux-only and stays untouched
```

`run.sh` compiles with `cc -std=c11 -Wall -Wextra -Iffi/include`, linking the freshly built `engine-ffi` cdylib plus native `-l` deps derived from cargo's own build outputs (never hardcoded). Assert counts are per-binary (472 Unix / 470 Windows — the delta is the `eof.c` pipe branch). Never compare only the total.

## Boundaries

- Binaries + fixtures live under `target/c-harness/` (gitignored). `*.mp4` is never committed — fixtures regen via the `ffmpeg testsrc2` recipe in `run.sh`.
- Software-decode path only: no `engine_init_renderer`, no GPU/display (`README.md` constraints).
- `engine_wait_event` drain loops test `== 1`. `== 0` is timeout — inverting the test spins forever.

## Do NOT do here

- Hand-compile harnesses against a stale `.so` — always rebuild via `run.sh` first.
- Assert post-seek frame PTS proximity — evict-oldest guarantees post-seek provenance, not proximity (`README.md` smoke row).
- Add a harness binary only with its `run.sh` (+ `run.ps1`) compile + run loops extended in the same change.
