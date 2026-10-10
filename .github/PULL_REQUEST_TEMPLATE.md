## Linked issue

Closes #

## What changed (files)

## Verification (paste real output, not "it works")

```
cargo check --workspace --features linux-vaapi-vulkan,libplacebo
# …paste tail…

cargo test --workspace --no-default-features
# …paste tail…

cargo xtask check-header
# engine.h is up to date ✓
```

- [ ] Rebased onto current `main`; merge conflicts resolved
- [ ] `engine.h` regenerated via `cargo xtask gen-header` if `ffi/` changed (never hand-edited)
- [ ] `docs/02-current-state.md` + `docs/09-master-plan-status.md` updated
- [ ] No secrets, media fixtures, `target/`, or `.cargo/config.toml` committed
