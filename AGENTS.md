# Development

## Active branches

Use `master` as the primary implementation and pull-request base. It was created
from `rewrite/v2` at `dd0ce36` on 2026-12-09. Keep `rewrite/v2` working during the
transition; its existing pull requests, CI and CodeRabbit reviews remain supported.
The `main` branch is the archived prototype, not the active library. Its instructions
and `engine_` API do not apply here. Verify the base explicitly rather than relying
on GitHub's default branch. Never force-push or delete either active branch.

## Implementation

Implement features from the [architecture](docs/ARCHITECTURE.md) and the [decision records](docs/decisions/). Use generic Rust names and a single media_ prefix for C exports. Build with stable Rust, edition 2024. Separate unsafe platform or ABI bridges and document every unsafe block and its crate safety contract. Use public-API integration tests only. Disable doctests and library unit harnesses. Keep fixtures small and record provenance and SHA-256. Describe platform validation with the precise runner and capability used. Each parallel contributor owns a separate checkout or worktree and a disjoint set of files.

Follow the [Google Rust Style Guide](https://google.github.io/styleguide/rustguide.html) and its referenced Rust API guidelines. Keep platform-specific ownership and resource lifetimes inside the relevant adapter. Use the pinned repositories in [refs/REFS.md](refs/REFS.md) for backend research and record provenance for adaptations.
