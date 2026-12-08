use std::fs::File;
use std::io::{BufRead, BufReader, Seek, SeekFrom};
use std::time::Duration;

use playback_core::{
    ColorMatrix, ColorRange, Error, MediaFrame, MediaInfo, PixelFormat, Reader, Result, VideoData,
    VideoFormat, VideoFrame, VideoPlane,
};

use crate::{NANOS_PER_SECOND, invalid, read_exact, time_at, unsupported};

const MAX_HEADER_BYTES: usize = 4096;
const MAX_FRAME_BYTES: u64 = 64 * 1024 * 1024;
const MAX_FRAME_COUNT: usize = 1_000_000;

pub(super) struct PlanarReader {
    file: BufReader<File>,
    info: MediaInfo,
    format: PlanarFormat,
    offsets: Vec<u64>,
    next_frame: usize,
}

#[derive(Clone, Copy)]
struct PlanarFormat {
    video: VideoFormat,
    fps_numerator: u32,
    fps_denominator: u32,
}

impl PlanarFormat {
    fn parse(header: &[u8]) -> Result<Self> {
        let mut parts = header
            .split(|byte| *byte == b' ')
            .filter(|part| !part.is_empty());
        if parts.next() != Some(b"YUV4MPEG2") {
            return Err(invalid("Y4M stream signature is invalid"));
        }
        let mut width = None;
        let mut height = None;
        let mut rate = None;
        let mut interlace = None;
        let mut chroma = None;
        let mut matrix = None;
        let mut range = None;

        for part in parts {
            let value = &part[1..];
            match part[0] {
                b'W' if width.is_none() => width = Some(positive_number(value)?),
                b'H' if height.is_none() => height = Some(positive_number(value)?),
                b'F' if rate.is_none() => rate = Some(frame_rate(value)?),
                b'I' if interlace.is_none() => interlace = Some(value),
                b'C' if chroma.is_none() => chroma = Some(value),
                b'W' | b'H' | b'F' | b'I' | b'C' => {
                    return Err(invalid("Y4M header contains a duplicate stream field"));
                }
                b'X' => {
                    if let Some(value) = part.strip_prefix(b"XCOLORRANGE=") {
                        if range.is_some() {
                            return Err(invalid("Y4M header contains a duplicate color range"));
                        }
                        range = Some(match value {
                            b"LIMITED" => ColorRange::Limited,
                            b"FULL" => ColorRange::Full,
                            _ => return Err(unsupported("Y4M color range is unsupported")),
                        });
                    }
                    if let Some(value) = part.strip_prefix(b"XCOLORMATRIX=") {
                        if matrix.is_some() {
                            return Err(invalid("Y4M header contains a duplicate color matrix"));
                        }
                        matrix = Some(match value {
                            b"BT601" => ColorMatrix::Bt601,
                            b"BT709" => ColorMatrix::Bt709,
                            b"BT2020" => ColorMatrix::Bt2020,
                            _ => return Err(unsupported("Y4M color matrix is unsupported")),
                        });
                    }
                }
                _ => {}
            }
        }

        if !matches!(interlace, None | Some(b"p" | b"?")) {
            return Err(unsupported("Y4M interlaced video is unsupported"));
        }
        if !matches!(chroma, None | Some(b"420" | b"420jpeg")) {
            return Err(unsupported("Y4M requires 8-bit centered 4:2:0 chroma"));
        }

        let width = width.ok_or_else(|| invalid("Y4M width is missing"))?;
        let height = height.ok_or_else(|| invalid("Y4M height is missing"))?;
        let (fps_numerator, fps_denominator) =
            rate.ok_or_else(|| invalid("Y4M frame rate is missing"))?;
        let layout = Self {
            video: VideoFormat {
                width,
                height,
                pixel_format: PixelFormat::Yuv420p,
                matrix: matrix.unwrap_or(ColorMatrix::Bt601),
                range: range.unwrap_or(ColorRange::Limited),
            },
            fps_numerator,
            fps_denominator,
        };
        let pixels = u64::from(width) * u64::from(height);
        if pixels > MAX_FRAME_BYTES || layout.frame_bytes() > MAX_FRAME_BYTES {
            return Err(unsupported("Y4M frame exceeds the 64 MiB limit"));
        }
        Ok(layout)
    }

    fn frame_bytes(self) -> u64 {
        self.plane_sizes()
            .into_iter()
            .map(|(width, height)| u64::from(width) * u64::from(height))
            .sum()
    }

    fn plane_sizes(self) -> [(u32, u32); 3] {
        let (width, height) = (self.video.width, self.video.height);
        let chroma = (width.div_ceil(2), height.div_ceil(2));
        [(width, height), chroma, chroma]
    }

    fn timestamp(self, index: usize) -> Duration {
        time_at(index as u64, self.fps_numerator, self.fps_denominator)
    }
}

fn positive_number(bytes: &[u8]) -> Result<u32> {
    if bytes.is_empty() || !bytes.iter().all(u8::is_ascii_digit) {
        return Err(invalid(
            "Y4M stream numbers must be positive decimal integers",
        ));
    }
    let value = std::str::from_utf8(bytes)
        .expect("decimal ASCII")
        .parse::<u32>()
        .map_err(|_| invalid("Y4M stream number is out of bounds"))?;
    if value == 0 {
        return Err(invalid("Y4M stream numbers must be nonzero"));
    }
    Ok(value)
}

fn frame_rate(bytes: &[u8]) -> Result<(u32, u32)> {
    let delimiter = bytes
        .iter()
        .position(|byte| *byte == b':')
        .ok_or_else(|| invalid("Y4M frame rate must have a numerator and denominator"))?;
    Ok((
        positive_number(&bytes[..delimiter])?,
        positive_number(&bytes[delimiter + 1..])?,
    ))
}

fn read_header(file: &mut BufReader<File>, header: &mut Vec<u8>) -> Result<()> {
    header.clear();
    loop {
        let available = file.fill_buf().map_err(Error::Io)?;
        if available.is_empty() {
            return Err(invalid("Y4M header is truncated"));
        }
        let newline = available.iter().position(|byte| *byte == b'\n');
        let size = newline.map_or(available.len(), |offset| offset + 1);
        if header.len() + size > MAX_HEADER_BYTES {
            return Err(invalid("Y4M header exceeds the 4096-byte limit"));
        }
        let data = &available[..newline.unwrap_or(size)];
        if !data.iter().all(|byte| matches!(byte, b' '..=b'~')) {
            return Err(invalid("Y4M header contains nonprintable bytes"));
        }
        header.extend_from_slice(data);
        file.consume(size);
        if newline.is_some() {
            return Ok(());
        }
    }
}

impl PlanarReader {
    pub(super) fn open(file: File) -> Result<Self> {
        let length = file.metadata().map_err(Error::Io)?.len();
        let mut file = BufReader::new(file);
        let mut header = Vec::new();
        read_header(&mut file, &mut header)?;
        let format = PlanarFormat::parse(&header)?;
        let frame_bytes = format.frame_bytes();
        let mut offset = header.len() as u64 + 1;
        let mut offsets = Vec::new();

        while offset < length {
            if offsets.len() == MAX_FRAME_COUNT {
                return Err(unsupported("Y4M stream exceeds one million frames"));
            }
            read_header(&mut file, &mut header)?;
            let marker = header.split(|byte| *byte == b' ').next();
            if marker != Some(b"FRAME") {
                return Err(invalid("Y4M frame marker is invalid"));
            }
            if header
                .split(|byte| *byte == b' ')
                .skip(1)
                .any(|part| part.starts_with(b"I"))
            {
                return Err(unsupported(
                    "Y4M per-frame interlace fields are unsupported",
                ));
            }

            let data_offset = offset
                .checked_add(header.len() as u64 + 1)
                .ok_or_else(|| invalid("Y4M frame position overflows"))?;
            offset = data_offset
                .checked_add(frame_bytes)
                .filter(|end| *end <= length)
                .ok_or_else(|| invalid("Y4M frame payload is truncated"))?;
            offsets.push(data_offset);
            file.seek_relative(frame_bytes as i64).map_err(Error::Io)?;
        }

        let duration = format.timestamp(offsets.len());
        Ok(Self {
            file,
            info: MediaInfo {
                audio: None,
                video: Some(format.video),
                duration: Some(duration),
            },
            format,
            offsets,
            next_frame: 0,
        })
    }
}

impl Reader for PlanarReader {
    fn info(&self) -> &MediaInfo {
        &self.info
    }

    fn next(&mut self) -> Result<Option<MediaFrame>> {
        let Some(&offset) = self.offsets.get(self.next_frame) else {
            return Ok(None);
        };
        self.file.seek(SeekFrom::Start(offset)).map_err(Error::Io)?;
        let mut planes = Vec::with_capacity(3);
        for (width, height) in self.format.plane_sizes() {
            let stride = width as usize;
            let mut bytes = vec![0; stride * height as usize];
            read_exact(&mut self.file, &mut bytes)?;
            planes.push(VideoPlane {
                width,
                height,
                stride,
                bytes,
            });
        }
        let timestamp = self.format.timestamp(self.next_frame);
        self.next_frame += 1;
        Ok(Some(MediaFrame::Video(VideoFrame {
            timestamp,
            format: self.format.video,
            data: VideoData::Cpu(planes),
        })))
    }

    fn seek(&mut self, position: Duration) -> Result<()> {
        let numerator = position.as_nanos() * u128::from(self.format.fps_numerator);
        let denominator = NANOS_PER_SECOND * u128::from(self.format.fps_denominator);
        self.next_frame = (numerator / denominator).min(self.offsets.len() as u128) as usize;
        Ok(())
    }
}
