# Next Steps — work order

> Live pointer doc. The authoritative gap list is `09-master-plan-status.md`.
> The work index is `TODO.md`. History lives in `archive/05-next-steps-v0.4.md`.
> Rewritten 2026-10-11: the old edition described ABI 0.5/0.6 as current
> work. Both landed long ago.

Constraints shape the order. This VM is headless: no GPU, no display, no
software-Vulkan ICD. Work here is compile/link checked. Runtime proof
happens on real hardware later. Cheap confidence comes first.

## Order

1. Tier-1 tails (`docs/14` step 8): lavapipe loop plus `render_frame` wiring. VM-testable.
2. Windows-box Pixel runbook (`docs/18`, `docs/22` §4): `verify.ps1`,
   Pixels 0–2, PNG artifacts plus transcripts.
3. Lavapipe Step 3: the only runtime ever feasible without real hardware.
   Unblocks frame pool 2C.
4. Box proofs for landed code (audible audio, libass raster, NVDEC driver run, HDR),
   then 1.0 freeze per `docs/11-abi-blueprints.md` Part 2.
5. License tail (`docs/26`): flip the CI gate to enforce mode once the LGPL source builds.

## Do NOT do in this VM

- Attempt on-screen presentation or VAAPI hardware decode. Both are
  impossible here.
- Touch the native libs after a green baseline (`docs/03`).
- Derive color logic from libplacebo headers alone. Diff `../mpv/` first.
