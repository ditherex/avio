# `scripts/` — idempotent box provisioning

Fresh-box → green baseline. Full doc: `README.md` (this dir). Versions: `docs/03-environment.md`.

## Commands (from repo root)

```sh
./scripts/bootstrap.sh            # full provision; idempotent, safe to re-run
./scripts/verify.sh               # session-start check; green before writing code
./scripts/setup-cargo-config.sh   # regen .cargo/config.toml + /tmp/avio-env.sh per worktree
./scripts/setup-mpv.sh            # clone/pull ../mpv only
./scripts/setup-skills.sh         # (re)provision opencode skills: .opencode/skills + global packs + opencode.json
python3 scripts/ste-lint.py AGENTS.md CLAUDE.md <crate>/AGENTS.md  # writing-rules lint, exit 1 on hard violations
source /tmp/avio-env.sh
```

## Boundaries

- Tooling scope is parallel-safe (`docs/13-parallel-agents.md`). Each worktree needs its own generated `.cargo/config.toml` (gitignored — untracked files don't follow worktrees).
- Never hardcode `/nix/store` hashes — discover paths from `~/.nix-profile`.
- `~/.bashrc` is read-only — persist env via `/tmp/avio-env.sh` only.

## Do NOT do here

- Re-install or re-verify native libs after a green baseline.
- Commit the generated `.cargo/config.toml` (CI deletes it. See `.github/workflows/ci.yml`).
- Edit the rules inside `ste-lint.py`. Sync the file from upstream instead
  (attribution header inside). Writing rules live in
  `docs/23-agent-ready-system.md`.
