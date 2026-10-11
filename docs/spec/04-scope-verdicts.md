# Spec 04 — Scope verdicts (what we won't build + why)

Binding rule (`docs/04-decisions.md` 2026-10): hand-written GPU algorithms are
banned (tone mapping, allocators, bindings, codecs — bind, don't roll);
sequences/orchestration/ABI are the hand-work. Test-against policy: GPU claims
need validation layers + profiler evidence, never binding existence.

## OUT-OF-SCOPE (reopen needs a `04-decisions.md` entry + new evidence)

- Multi-client, config files, full option layer, scripting/IPC/terminal,
  `CLIENT_MESSAGE`, deprecated `IDLE`/`TICK` (`docs/16` §3).
- `render.h` parity: deliberate divergence (pull-texture vs render-into-FBO)
  until S11's four conditions hold (real-GPU Tier-0/1 execution, demonstrated
  FBO need, layers+profiler evidence, retiring decision entry).
- Encode-to-file, filter-graph API, vo/GPU-concept tests (ledger §5 NOs).
- Player frontends of any kind (consumers' job — product-shape entry).

## Deferred, not cut (scheduled or parked)

- Selection surface beyond `track-list`/`track-count` (`alang/slang`, editions,
  programs): specified by the ported assertion matrix (acceptance spec for a
  future slice), unscheduled. Needs a consumer-proved reopen, not a drive-by.
- Subtitles (libass via FFI, `docs/10`): designed, Phase 5. Ownership
  (bake vs hand-over) undecided until the sub slice.
- Display-resample / `report_swap`: waits S11 evidence with the rest of render
  parity. Current contract: `acquire` returns a current frame, selection
  policy unspecified.
- Native audio backends (PipeWire/WASAPI/AUHAL): Phase 5; `cpal`+`rubato`
  interim (`cpal-output`, default off) is what links today.

## Why things were done in this order

Headless-provable control plane first (cheap confidence), then test-port
ledger (spec bank for future slices), then Tier-1 carrier/upload (highest
robustness-per-effort), now first pixels on the only box with a real testable
GPU path (D3D11 native). Hardware-gated work never burns VM budget.

## Review ask

Any NEVER-item you believe has a consumer-proved reopen case, or any DEFERRED
item you believe is actually load-bearing for first pixels. Argue with
evidence, not taste.
