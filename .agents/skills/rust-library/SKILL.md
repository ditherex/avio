---
name: rust-library
description: Develop and review public APIs and integration tests in this workspace.
---
Read docs/ARCHITECTURE.md and the owning package's public types. Give each value a clear owner and each fallible operation a documented error path. Prefer typed media formats, checked arithmetic, bounded allocations and per-session state. Local names describe behavior. Add coverage through a caller in tests/ using only the public API. Put executable documentation in examples/. Run cargo xtask check and cargo xtask test.
