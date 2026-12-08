# Portable media fixtures

These original fixtures were generated for this repository and are licensed under MIT. They contain synthetic sample values and use no external media. The bytes were generated locally with Python's standard library, and the tests read the committed fixtures directly.

| File | SHA-256 |
| --- | --- |
| `pcm.wav` | `116bc843b7ecae6557d38578692f20ed4698c4cddef5d5f479c783540ee06ec2` |
| `planar.y4m` | `249d72f7d00d41dea6d41a1d038a93ea7805ba0d3fd3cb5458f58337ed43bc6a` |

`pcm.wav` has a RIFF/WAVE header, a 16-byte PCM format chunk, an odd-sized `JUNK` chunk containing `raw` plus a zero pad, and a data chunk. The data is 2,000 stereo frames of signed little-endian 16-bit PCM at 8,000 Hz. For frame index `i`, the left sample is `-32768 + 4096 * (i % 16)` and the right sample is `16384 - 2048 * (i % 16)`.

`planar.y4m` contains four progressive 4×2 frames at 4 frames per second in centered 8-bit 4:2:0. The stream header is `YUV4MPEG2 W4 H2 F4:1 Ip A1:1 C420jpeg XCOLORRANGE=FULL XCOLORMATRIX=BT709`. Each header terminates with LF. The frame marker is `FRAME` for each frame except index 2, which uses `FRAME XTEST=middle`. For frame index `i`, eight luma samples start at `16 + 16 * i` and increase by one. The two U samples are `100 + i` and `110 + i`. The two V samples are `140 - i` and `150 - i`.
