use std::hint::black_box;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use playback_core::ReaderFactory;
use raw_media::RawReaderFactory;

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../tests/fixtures")
        .join(name)
}

fn measure(name: &str, samples: usize, iterations: u32, mut operation: impl FnMut()) {
    for _ in 0..iterations {
        operation();
    }

    let mut times = Vec::with_capacity(samples);
    for _ in 0..samples {
        let start = Instant::now();
        for _ in 0..iterations {
            operation();
        }
        times.push(start.elapsed() / iterations);
    }

    times.sort_unstable();
    println!(
        "{name}: {:?}/iteration (median of {samples} samples)",
        times[samples / 2]
    );
}

fn main() {
    let smoke = std::env::args().any(|argument| argument == "--smoke");
    let (samples, iterations) = if smoke { (3, 10) } else { (31, 500) };

    for (name, filename, milliseconds) in [("wave", "pcm.wav", 125), ("y4m", "planar.y4m", 500)] {
        let path = fixture(filename);
        measure(
            &format!("{name}/open_and_read"),
            samples,
            iterations,
            || {
                let mut reader = RawReaderFactory.open(black_box(&path)).unwrap();
                while let Some(frame) = reader.next().unwrap() {
                    black_box(frame);
                }
            },
        );

        let mut reader = RawReaderFactory.open(&path).unwrap();
        let position = Duration::from_millis(milliseconds);
        measure(
            &format!("{name}/seek_and_read"),
            samples,
            iterations,
            || {
                reader.seek(black_box(position)).unwrap();
                black_box(reader.next().unwrap().unwrap());
            },
        );
    }
}
