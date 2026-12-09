# Contributing

Thanks for your interest in avio. This guide explains how to propose changes.

## Before you start

- For a bug, open an issue with the bug report template. Include the platform,
  the Rust and Cargo versions, the command you ran, and the output.
- For a larger change, open a feature request first so the design can be agreed
  before you write code. The [architecture](docs/ARCHITECTURE.md) and the
  [decision records](docs/decisions/) explain the current design.
- Report security problems privately. See [SECURITY.md](SECURITY.md). Do not open
  a public issue for them.

## Development setup

avio is a Cargo workspace. It needs a recent stable Rust toolchain with edition
2024 support (Rust 1.88 or newer), `rustfmt`, and `clippy`. The C example and
Linux builds also need `clang` and `lld`. The Windows check needs the
`x86_64-pc-windows-msvc` target.

```sh
rustup component add rustfmt clippy
rustup target add x86_64-pc-windows-msvc
```

## Running the checks

Run the same gates CI runs before you open a pull request:

```sh
cargo xtask check          # formatting, Clippy with warnings denied, docs
cargo xtask test           # Rust test suites and the C example
cargo xtask windows-check  # cross-check of the Windows target
```

`cargo xtask check` and `cargo xtask test` use `--locked`, so keep `Cargo.lock`
in sync with any dependency change and commit it with the change.

## Pull requests

- Branch from `master` and open the pull request against `master`.
- Keep each pull request focused on one change. Describe what changed and why.
- Fill in the pull request template, including the checks you ran.
- Add or update tests for behaviour changes. Tests should exercise the public
  API. Tests that need hardware, a display, or an audio endpoint must say so
  and must not pass silently when the capability is missing.
- Do not commit generated build output. If you change `crates/media-capi`, regenerate
  `include/media.h` with the cbindgen command in the
  [C interface notes](crates/media-capi/README.md#regenerating-the-header) and commit
  the result. CI verifies the header against cbindgen 0.29.4.
- Keep public names stable. Renames and removals need a note in
  [CHANGELOG.md](CHANGELOG.md) under the right heading.
- Unsafe code belongs only in the platform and C bridge crates. Each `unsafe`
  block needs a safety comment that states the invariant it relies on.

## Licensing

avio is licensed under the MIT License (see [LICENSE](LICENSE)). By submitting a
contribution, you agree that it may be distributed under that license.

## Code of conduct

Participation is governed by the [Code of Conduct](CODE_OF_CONDUCT.md).
