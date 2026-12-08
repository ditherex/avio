# Portable reader fuzzing

Run the deterministic smoke target from the repository root with stable Rust.

```sh
cargo run --manifest-path fuzz/Cargo.toml --locked --release --example smoke -- 4096
```

The driver first exercises the two committed fixtures and then applies the requested number of mutations using a fixed seed. It opens each input via the public `ReaderFactory` API and exercises decoded reads and seeks. It accepts media validation errors and lets a panic fail the run. The input size and per-input decode loop are bounded. Fixture checksums and provenance are recorded in [RAW_MEDIA.md](../tests/fixtures/RAW_MEDIA.md).

## Coverage-guided driver

The optional `llvm` feature exposes the `LLVMFuzzerTestOneInput` callback. The fuzz workspace uses only the project crates. The conventional `libfuzzer-sys` dependency carries `(MIT OR Apache-2.0) AND NCSA`, so using it requires a license decision.

For an environment approved to use an external cargo-fuzz installation and Clang's libFuzzer runtime, the following Linux commands seed the corpus and ask cargo-fuzz to instrument the Rust crates. Clang supplies the driver at final link time. Generated corpus files and artifacts remain local.

```sh
mkdir -p fuzz/corpus/portable
cp tests/fixtures/pcm.wav tests/fixtures/planar.y4m fuzz/corpus/portable/
RUSTFLAGS="-Clinker=clang -Clink-arg=-fsanitize=fuzzer" \
  cargo +nightly fuzz run portable --features llvm --sanitizer none -- -runs=4096 -max_len=65536
```
