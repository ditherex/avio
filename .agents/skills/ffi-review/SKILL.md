---
name: ffi-review
description: Audit unsafe platform calls and the C interface.
---
Trace the creation and destruction of every opaque handle. Check aliasing, thread affinity, initialized output parameters, buffer lengths, integer conversions and callback lifetimes at each boundary. Every unsafe block explains the concrete caller or OS guarantee it relies on. Keep an owning crate README with the audit contract. Regenerate the C header using the pinned generator and compile an external C program against it. Exercise the supported lifecycle and documented recoverable errors.
