//! C entry point for a host-supplied LLVM libFuzzer runtime.
//!
//! The sole unsafe operation borrows the input buffer for the duration of
//! the callback. The Rust reader and fuzzing logic receive a safe slice.

#![no_main]
#![deny(unsafe_op_in_unsafe_fn)]

use playback_fuzz::{INPUT_LIMIT, exercise};

/// Execute the portable reader fuzz target on one libFuzzer input.
///
/// # Safety
///
/// The caller must keep a nonempty input buffer valid and immutable for the
/// duration of the call. The buffer must contain at least `len` bytes.
#[unsafe(export_name = "LLVMFuzzerTestOneInput")]
pub unsafe extern "C" fn test_input(data: *const u8, len: usize) -> i32 {
    if data.is_null() || len == 0 || len > INPUT_LIMIT {
        return 0;
    }
    // SAFETY: The caller guarantees a valid immutable buffer of len bytes.
    // The length check above also ensures that it is smaller than isize::MAX.
    let bytes = unsafe { std::slice::from_raw_parts(data, len) };
    exercise(bytes);
    0
}
