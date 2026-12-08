//! Runtime reader for integer PCM in RIFF/WAVE and progressive 8-bit 4:2:0 Y4M.

#![forbid(unsafe_code)]
#![deny(missing_docs)]

mod wave;
mod y4m;

use std::fs::File;
use std::io::{self, Read, Seek};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use playback_core::{
    Error, PixelFormat, Reader, ReaderCapability, ReaderFactory, Registry, Result,
};

use wave::WaveReader;
use y4m::PlanarReader;

const NANOS_PER_SECOND: u128 = 1_000_000_000;

/// Add the portable reader to a registry.
pub fn register(registry: &Registry) {
    registry.register_reader(Arc::new(RawReaderFactory));
}

/// Reads integer PCM from WAV files and centered YUV 4:2:0 video from Y4M files.
pub struct RawReaderFactory;

impl ReaderFactory for RawReaderFactory {
    fn id(&self) -> &str {
        "raw-media"
    }

    fn capabilities(&self) -> &[ReaderCapability] {
        const CAPABILITIES: &[ReaderCapability] = &[
            ReaderCapability {
                extensions: &["wav", "wave"],
                video: &[],
                audio: true,
            },
            ReaderCapability {
                extensions: &["y4m"],
                video: &[PixelFormat::Yuv420p],
                audio: false,
            },
        ];
        CAPABILITIES
    }

    fn open(&self, path: &Path) -> Result<Box<dyn Reader>> {
        if !path.metadata().map_err(Error::Io)?.is_file() {
            return Err(unsupported("portable input requires a regular file"));
        }
        let mut file = File::open(path).map_err(Error::Io)?;
        let mut signature = [0; 12];
        read_exact(&mut file, &mut signature)?;
        file.rewind().map_err(Error::Io)?;

        if signature.starts_with(b"RIFF") && signature.ends_with(b"WAVE") {
            return Ok(Box::new(WaveReader::open(file)?));
        }
        if signature.starts_with(b"YUV4MPEG2") {
            return Ok(Box::new(PlanarReader::open(file)?));
        }
        Err(unsupported("file is neither RIFF/WAVE nor YUV4MPEG2"))
    }
}

fn read_exact(reader: &mut impl Read, bytes: &mut [u8]) -> Result<()> {
    reader.read_exact(bytes).map_err(|error| {
        if error.kind() == io::ErrorKind::UnexpectedEof {
            invalid("media file ended unexpectedly")
        } else {
            Error::Io(error)
        }
    })
}

fn time_at(index: u64, numerator: u32, denominator: u32) -> Duration {
    let nanos = (u128::from(index) * u128::from(denominator) * NANOS_PER_SECOND)
        .div_ceil(u128::from(numerator));
    // WAV sample counts fit in u32 and the Y4M index has at most one million entries.
    Duration::new(
        (nanos / NANOS_PER_SECOND) as u64,
        (nanos % NANOS_PER_SECOND) as u32,
    )
}

fn invalid(message: &str) -> Error {
    Error::InvalidData(message.into())
}

fn unsupported(message: &str) -> Error {
    Error::Unsupported(message.into())
}
