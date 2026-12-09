# Original Media Foundation probing fixtures

These tiny files contain original synthetic media and are licensed under the
repository's MIT license. Playback and CI use the committed bytes; no generator,
codec tool or Python package is required at build/test time.

| File | Bytes | SHA-256 |
| --- | ---: | --- |
| `still.avi` | 950 | `f5573a3ddfd78123a560e83f32213abc3841f97a7b5eba6ae234c9df278589b4` |
| `tone.flac` | 1741 | `64b087497424809907cb22836fa28d64b9e43805591ba2392249a27a2efcbdef` |

## FLAC

`flac` 1.4.2 (reference libFLAC encoder, BSD-3-Clause) losslessly encoded the
original [`pcm.wav`](../../../../tests/fixtures/RAW_MEDIA.md), SHA-256
`116bc843b7ecae6557d38578692f20ed4698c4cddef5d5f479c783540ee06ec2`:

```sh
flac --silent --no-padding --no-seektable --no-preserve-modtime -f \
  tests/fixtures/pcm.wav -o crates/system-reader/tests/fixtures/tone.flac
```

The source's `JUNK` chunk was intentionally not preserved. The integration test
compares all decoded samples against the public portable WAV reader.

## MJPEG AVI

An original Python wrapper made a 64 by 64 solid RGB(50,150,200) image using
Pillow 13.0.0 (`Image.new('RGB', (64, 64), (50, 150, 200))`) and encoded it with
`image.save(buffer, format='JPEG', quality=90, subsampling=2)` using Pillow's
libjpeg encoder. Pillow's HPND and libjpeg's IJG/BSD-style licenses apply to the
external generation tools, not runtime dependencies.

The wrapper wrote a little-endian RIFF AVI around this single JPEG: `avih`
uses 100,000 microseconds per frame, one video stream, one frame, flags 0x10,
and 64 by 64 dimensions. `strh` has type `vids`, handler `MJPG`, scale 1,
rate 10, length 1, quality 0xffffffff and rectangle (0,0,64,64). `strf` is a
40-byte BITMAPINFOHEADER with one plane, 24 bits, compression `MJPG` and
image size 12,288. `LIST movi` holds one `00dc` chunk; `idx1` marks it as a
keyframe (0x10), offset 4 relative to `movi`, with its exact JPEG length.
Chunks are padded to even sizes. All reserved/start/initial-frame fields
are zero. This is an actual AVI/MJPEG fixture, not a renamed MP4.

The shared baseline MP4 and portable fixtures remain unchanged. Renaming tests
copy the MP4 into unique temporary directories; their names do not claim to
convert it to MOV or any other container.
