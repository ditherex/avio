# docs/23 — Agent-ready system: layout, writing rules, lint, CI

This doc states how this repo stays readable to coding agents. It records
decisions, not wishes. Every rule below traces to a real mistake or to
measured research (sources at the end).

## Layout

- One root file (`AGENTS.md`) holds what is true everywhere. It stays
  under 150 lines. It points at details instead of pasting them.
- Each crate dir holds one `AGENTS.md` delta with what is true only
  there. Agents read the nearest delta before editing inside that dir.
- `CLAUDE.md` imports the root file with `@AGENTS.md`. It is a real file,
  not a symlink. Symlinks break on Windows checkouts.
- `docs/README.md` indexes every doc with its state (live, reference,
  history, standing rules). `TODO.md` indexes work. `docs/09` wins
  conflicts.
- Scripts carry their own `AGENTS.md` plus `README.md`. Each script states
  its use, its inputs, and its env needs in its header comment.

## Crate file template

Every crate `AGENTS.md` follows this shape.

1. Title plus one-line role plus rationale pointer.
2. Commands (from repo root, copy-paste ready).
3. Boundaries (parallel-safe files, hotspot sequencing, ownership).
4. Do-NOT list (specific files and actions, never moods). Use no other
   shape.

## Writing rules

Two styles cover all repo text.

- **Strict** for instructions: `AGENTS.md` files, `.github` templates,
  script headers, error strings, inter-agent briefs. Short sentences (20
  words or fewer). One instruction per sentence. Active voice. No
  semicolons. One verb per action through the whole file.
- **STE-flavored** for prose: READMEs, design docs, changelogs, plans.
  Same structure as Strict. Prose may use wider word choice. Voice stays
  flat and literal.

Keep every hedge that carries confidence. Never promote `may fail` to
`failed`. Never add a fact the source did not state. Keep necessary
domain terms and define each one once.

## Lint

`scripts/ste-lint.py` checks the structural rules. It never flags hedges.
Run it on every instruction file before committing.

```sh
python3 scripts/ste-lint.py AGENTS.md CLAUDE.md <crate>/AGENTS.md
```

Exit code 1 means hard violations above baseline 0. Advisory findings
(passive voice, compound tenses) never fail the run. Fix them when the
fix is cheap. The CI `docs-lint` job gates the rewritten set
(`AGENTS.md`, `CLAUDE.md`, `docs/README.md`, `docs/23`) at baseline 0.
Crate deltas adopt the rules when edited, not in a flag day.

## CI over file

A rule that CI checks does not belong in prose. `cargo fmt --check`,
`cargo xtask check-header`, and the headless test matrix already run in
`.github/workflows/ci.yml`. The `docs-lint` job runs `ste-lint.py` over
the instruction files. Put a judgment call in `AGENTS.md` only when no
linter catches it.

## Maintenance

- Add a line only after an agent makes a real mistake. Delete a line when
  it stops earning its place. Past 150 lines the root file costs tokens
  and gains nothing.
- Never restate what the agent reads in the code (folder lists, narrated
  sources). Write down what lives in human heads only: gotchas,
  append-only dirs, fake-green tests, undocumented env fixes.
- Prune on every session close with the status docs. Stale paths are
  confidently wrong paths.

## Sources

- Open standard: `agents.md` format (Linux Foundation, Agentic AI
  Foundation). Two dozen tools read the filename.
- Practice: nested-file precedence (closest wins), Always/Ask/Never
  guardrails, 150-line budget, import-not-symlink for `CLAUDE.md`.
- Evidence: handwritten targeted files help. Generated bloat hurts (ETH
  Zurich study). Specific beats vague (GitHub, 2,500 repos, Augment
  teardown).
- Language: ASD-STE100 rule categories (structure enforced, dictionary
  direction-of-travel). Skill used: asd-ste100.
