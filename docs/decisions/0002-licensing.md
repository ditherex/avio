# Code, dependencies and fixtures

**Status:** Accepted. The dependency policy is enforced by `deny.toml`; fixture provenance is recorded in `tests/fixtures/README.md`.

License original code under MIT. Admit MIT, Apache-2.0, BSD-2-Clause, BSD-3-Clause, ISC and Zlib dependencies and tools. Audit transitive dependencies and copied assets. Document source revision, attribution and selected license for vendored material. Use OS decoder APIs on Windows. Ship original small test files with provenance and SHA-256 digests. Require an explicit decision before expanding the license allowlist. Apply the exclusion of copyleft tools to CI, including fixture production. Keep signing and distribution separate from ordinary builds.

The specifically requested cbindgen generator runs as an external development executable. Record its MPL-2.0 license separately from the published libraries. Its implementation is excluded from the project dependency graph and shipped SDK.
