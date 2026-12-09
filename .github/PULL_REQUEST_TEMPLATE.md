## Summary

<!-- What changed and why. Link the issue if there is one. -->

## Type of change

- [ ] Bug fix
- [ ] Feature
- [ ] Documentation or tooling
- [ ] Breaking change (public API, C ABI, or behaviour)

## Checks

- [ ] `cargo xtask check` passes
- [ ] `cargo xtask test` passes
- [ ] `cargo xtask windows-check` passes, or the change does not touch Windows code
- [ ] `Cargo.lock` is committed if dependencies changed
- [ ] `include/media.h` is regenerated if `crates/media-capi` changed
- [ ] `CHANGELOG.md` has an entry under Unreleased, if the change is user-visible

## Hardware or platform testing

<!-- Say which platform, device, display, or audio endpoint you exercised, or write "none". -->
