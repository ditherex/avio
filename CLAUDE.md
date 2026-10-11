@AGENTS.md

## Claude-specific notes

Claude Code reads this file. It does not read `AGENTS.md` directly. This file
replaces a symlink. A symlink breaks on Windows checkouts without
`core.symlinks`. An import survives a normal clone.

Nothing Claude-only lives here yet. Shared rules live in `AGENTS.md`. Put
Claude-only notes under this heading when they exist.
