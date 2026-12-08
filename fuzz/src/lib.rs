//! Exercises portable readers through the same file-based API used by hosts.

#![forbid(unsafe_code)]
#![deny(missing_docs)]

use std::fs::{self, OpenOptions};
use std::io::{ErrorKind, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use playback_core::ReaderFactory;
use raw_media::RawReaderFactory;

/// Maximum size of an input passed to the reader.
pub const INPUT_LIMIT: usize = 64 * 1024;

struct TemporaryInput(PathBuf);

impl TemporaryInput {
    fn new(data: &[u8]) -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        loop {
            let sequence = NEXT.fetch_add(1, Ordering::Relaxed);
            let name = format!("playback-fuzz-{}-{sequence}", std::process::id());
            let path = std::env::temp_dir().join(name);
            match OpenOptions::new().write(true).create_new(true).open(&path) {
                Err(error) if error.kind() == ErrorKind::AlreadyExists => continue,
                result => {
                    let mut file = result.expect("create temporary input");
                    let input = Self(path);
                    file.write_all(data).expect("write temporary input");
                    return input;
                }
            }
        }
    }
}

impl Drop for TemporaryInput {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

/// Probe, read and seek each input, accepting ordinary media errors.
pub fn exercise(bytes: &[u8]) {
    if bytes.len() > INPUT_LIMIT {
        return;
    }
    let input = TemporaryInput::new(bytes);
    let Ok(mut reader) = RawReaderFactory.open(&input.0) else {
        return;
    };

    for position in [
        Duration::ZERO,
        reader.info().duration.unwrap_or_default() / 2,
        Duration::MAX,
        Duration::ZERO,
    ] {
        if reader.seek(position).is_err() {
            break;
        }
        for _ in 0..8 {
            if !matches!(reader.next(), Ok(Some(_))) {
                break;
            }
        }
    }
}
