# Portable reader benchmarks

Run from the repository root with stable Rust.

```sh
cargo bench --manifest-path benchmarks/Cargo.toml --locked --bench portable
cargo bench --manifest-path benchmarks/Cargo.toml --locked --bench portable -- --smoke
```

The harness measures opening and decoding each committed portable fixture through EOF, and seeking and reading one item with each reader already open. It uses monotonic wall time and reports the median time per iteration after a short warmup. It measures ordinary cached-file reads. The smoke run checks that all four benchmark cases execute and applies no performance threshold.

This is a standalone Cargo workspace. Its harness uses the standard library. Criterion 0.8.2 with default features disabled still selects `serde_derive`, which brings in `unicode-ident` under `(MIT OR Apache-2.0) AND Unicode-3.0`. Using that dependency graph requires a decision to expand the license allowlist.
