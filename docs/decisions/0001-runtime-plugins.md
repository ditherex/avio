# Runtime selection and ABI

**Status:** Partially implemented. In-process registry selection is implemented; a versioned dynamic C plugin loader remains proposed.

Proposed for v1. Hosts register in-process factories and can select them by capability and priority. This keeps codecs and OS dependencies outside the shared API. The application owns the registry, so two players can use different policies in one process. The Rust package graph can evolve together until the first release. A future dynamic loader must negotiate a versioned C function table with explicit allocator and lifetime rules.
