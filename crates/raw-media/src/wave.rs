use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::time::Duration;

use playback_core::{AudioBlock, AudioFormat, Error, MediaFrame, MediaInfo, Reader, Result};

use crate::{invalid, read_exact, unsupported};

const BLOCK_FRAMES: u64 = 256;
const MAX_CHUNKS: usize = 65_536;
const PCM_SUBFORMAT: [u8; 16] = [
    0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x10, 0x00, 0x80, 0x00, 0x00, 0xaa, 0x00, 0x38, 0x9b, 0x71,
];

pub(super) struct WaveReader {
    file: File,
    info: MediaInfo,
    format: PcmFormat,
    data_start: u64,
    frame_count: u64,
    next_frame: u64,
}

#[derive(Clone, Copy)]
struct PcmFormat {
    audio: AudioFormat,
    bytes_per_sample: usize,
    block_align: usize,
}

fn read_format(file: &mut File, size: u64) -> Result<PcmFormat> {
    if size < 16 {
        return Err(invalid("WAVE format chunk is too short"));
    }
    let mut header = [0u8; 16];
    read_exact(file, &mut header)?;
    let format_tag = u16::from_le_bytes([header[0], header[1]]);
    let channels = u16::from_le_bytes([header[2], header[3]]);
    let sample_rate = u32::from_le_bytes([header[4], header[5], header[6], header[7]]);
    let byte_rate = u32::from_le_bytes([header[8], header[9], header[10], header[11]]);
    let block_align = u16::from_le_bytes([header[12], header[13]]);
    let bits = u16::from_le_bytes([header[14], header[15]]);

    match format_tag {
        1 => {}
        0xfffe => {
            if size < 40 {
                return Err(invalid("WAVE extensible format chunk is too short"));
            }
            let mut extension = [0u8; 24];
            read_exact(file, &mut extension)?;
            let extension_size = u64::from(u16::from_le_bytes([extension[0], extension[1]]));
            if extension_size < 22 || 18 + extension_size > size {
                return Err(invalid(
                    "WAVE extensible format has an invalid extension size",
                ));
            }
            if extension[8..] != PCM_SUBFORMAT {
                return Err(unsupported("WAVE extensible format is not integer PCM"));
            }
            let valid_bits = u16::from_le_bytes([extension[2], extension[3]]);
            if valid_bits == 0 || valid_bits > bits {
                return Err(invalid(
                    "WAVE extensible format has an invalid sample width",
                ));
            }
        }
        _ => return Err(unsupported("WAVE format is not integer PCM")),
    }

    if !matches!(bits, 8 | 16 | 24 | 32) {
        return Err(unsupported(
            "WAVE PCM must use 8, 16, 24 or 32 bits per sample",
        ));
    }
    if channels > 64 {
        return Err(unsupported("WAVE PCM exceeds 64 channels"));
    }
    let bytes_per_sample = bits / 8;
    if channels == 0
        || sample_rate == 0
        || block_align != channels * bytes_per_sample
        || sample_rate.checked_mul(u32::from(block_align)) != Some(byte_rate)
    {
        return Err(invalid("WAVE PCM has an invalid sample layout"));
    }
    Ok(PcmFormat {
        audio: AudioFormat {
            sample_rate,
            channels,
        },
        bytes_per_sample: usize::from(bytes_per_sample),
        block_align: usize::from(block_align),
    })
}

impl WaveReader {
    pub(super) fn open(mut file: File) -> Result<Self> {
        let length = file.metadata().map_err(Error::Io)?.len();
        let mut header = [0u8; 12];
        read_exact(&mut file, &mut header)?;
        let riff_size = u32::from_le_bytes([header[4], header[5], header[6], header[7]]);
        let end = 8 + u64::from(riff_size);
        if end < 12 || end > length {
            return Err(invalid("RIFF size exceeds the WAVE file bounds"));
        }

        let mut format = None;
        let mut data = None;
        let mut chunk = 12;
        for _ in 0..MAX_CHUNKS {
            if chunk == end {
                break;
            }
            if end - chunk < 8 {
                return Err(invalid("WAVE chunk header is truncated"));
            }
            file.seek(SeekFrom::Start(chunk)).map_err(Error::Io)?;
            let mut header = [0u8; 8];
            read_exact(&mut file, &mut header)?;
            let size = u64::from(u32::from_le_bytes([
                header[4], header[5], header[6], header[7],
            ]));
            let start = chunk + 8;
            chunk = start + size + size % 2;
            if chunk > end {
                return Err(invalid("WAVE chunk exceeds the RIFF bounds"));
            }

            match &header[..4] {
                b"fmt " if format.is_none() => format = Some(read_format(&mut file, size)?),
                b"data" if data.is_none() => data = Some((start, size)),
                b"fmt " | b"data" => return Err(invalid("WAVE contains a duplicate PCM chunk")),
                _ => {}
            }
        }

        if chunk != end {
            return Err(unsupported("WAVE stream exceeds the 65536-chunk limit"));
        }

        let format = format.ok_or_else(|| invalid("WAVE format chunk is missing"))?;
        let (data_start, data_size) = data.ok_or_else(|| invalid("WAVE data chunk is missing"))?;
        let block_align = format.block_align as u64;
        if data_size % block_align != 0 {
            return Err(invalid("WAVE data contains an incomplete PCM frame"));
        }

        let frame_count = data_size / block_align;
        Ok(Self {
            file,
            info: MediaInfo {
                audio: Some(format.audio),
                video: None,
                duration: Some(crate::time_at(frame_count, format.audio.sample_rate, 1)),
            },
            format,
            data_start,
            frame_count,
            next_frame: 0,
        })
    }
}

impl Reader for WaveReader {
    fn info(&self) -> &MediaInfo {
        &self.info
    }

    fn next(&mut self) -> Result<Option<MediaFrame>> {
        let frames = (self.frame_count - self.next_frame).min(BLOCK_FRAMES);
        if frames == 0 {
            return Ok(None);
        }

        let offset = self.data_start + self.next_frame * self.format.block_align as u64;
        self.file.seek(SeekFrom::Start(offset)).map_err(Error::Io)?;
        let mut data = vec![0; frames as usize * self.format.block_align];
        read_exact(&mut self.file, &mut data)?;
        let samples = data
            .chunks_exact(self.format.bytes_per_sample)
            .map(decode_sample)
            .collect();
        let timestamp = crate::time_at(self.next_frame, self.format.audio.sample_rate, 1);
        self.next_frame += frames;
        Ok(Some(MediaFrame::Audio(AudioBlock {
            timestamp,
            format: self.format.audio,
            samples,
        })))
    }

    fn seek(&mut self, position: Duration) -> Result<()> {
        // Find the first sample whose timestamp, rounded up to nanoseconds, reaches position.
        let index = position.as_nanos().checked_sub(1).map_or(0, |nanos| {
            nanos * u128::from(self.format.audio.sample_rate) / crate::NANOS_PER_SECOND + 1
        });
        self.next_frame = index.min(u128::from(self.frame_count)) as u64;
        Ok(())
    }
}

fn decode_sample(bytes: &[u8]) -> f32 {
    match *bytes {
        [a] => (f32::from(a) - 128.0) / 128.0,
        [a, b] => f32::from(i16::from_le_bytes([a, b])) / 32_768.0,
        [a, b, c] => i32::from_le_bytes([0, a, b, c]) as f32 / 2_147_483_648.0,
        [a, b, c, d] => i32::from_le_bytes([a, b, c, d]) as f32 / 2_147_483_648.0,
        _ => unreachable!("validated PCM sample width"),
    }
}
