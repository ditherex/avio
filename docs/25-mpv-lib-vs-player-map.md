# docs/25 — mpv tree map: library vs player, and what avio builds

Rule: avio builds the libmpv side, superpowered. It never builds the
player side. This doc maps every mpv top-level dir to one stance. Stances:

- **MIRROR** — port the contract, extend where named. Tests pin it.
- **PORT** — read as oracle, rewrite in idiomatic Rust. Cite file:line.
- **REF** — read for facts (flags, structs, platform behavior). No code.
- **OUT** — never build. Standing scope fence (`docs/04` NEVERs).

## Contract (MIRROR)

| mpv path | avio stance |
|---|---|
| `include/mpv/client.h` | MIRROR through S1–S10 + chapter/track (ABI 0.7). Render part diverged on purpose. Per-frame getters and D3D11/Vulkan queries landed. D3D12/Metal queries stay deferred. |
| `include/mpv/stream_cb.h` | MIRROR (S12b read-only registry). |
| `include/mpv/render.h`, `render_gl.h` | DIVERGED. Stock render API is OpenGL plus software only. Avio exports every backend instead (D3D11 now, rest per phase). |
| `player/client.c` | PORT the handle semantics (replies, userdata, lifecycle). Never the file. |

## Engine (PORT, oracle-first)

| mpv path | avio stance |
|---|---|
| `video/decode/vd_lavc.c` (get_format, frames-ctx, pool) | PORT as recipes (`decode/`, `docs/22` §1). |
| `video/d3d.c`, `video/out/d3d11/hwdec_*.c` | PORT sequences (wrap, refine, mapper). Never compile. |
| `video/out/d3d11/context.c`, `ra_d3d11.c`, `d3d11_helpers.c` | PORT sequences (swapchain, present, SRV). Present path stays ours (converter, dual-mode). |
| `video/out/gpu_next/`, `video/out/placebo/` | CONSUMED through libplacebo, not ported. mpv's wrapper stays out. |
| `video/mp_image.c`, `img_format.c`, `csputils.c`, `mp_image_pool.c` | PORT tables as test data (done for formats). Pool is Step 2C reference. |
| `video/hwdec.c`, `hwdec.h`, `video/filter/vf_d3d11vpp.c` | PORT the converter recipe (`gpu-d3d/converter.rs`). |
| `audio/out/ao_*.c`, `internal.h` | PORT driver shapes into `docs/08`. cpal interim now, natives Phase 5. |
| `audio/decode/` | PORT decoder shape into `decode/src/audio.rs`. |
| `audio/filter/`, `sub/dec_sub.c`, `sd_ass.c`, `sd_lavc.c`, `lavc_conv.c` | PORT plumbing shape into `docs/10`. libass plus libavcodec do the work. `audio/filter/` explicitly OUT (no filter graph in v1). |
| `filters/` (graph, hwtransfer, autoconvert) | REF for Tier fallback shape (`docs/14`). No filter graph in v1. |
| `demux/demux_lavf.c`, `demux_playlist.c`, `demux_cue.c`, `timeline.c` | REF. FFmpeg demuxes. Playlist and cue semantics stay ours (`core/`). |
| `osdep/timer*.c`, `threads*.c`, `terminal-*.c` | REF for platform facts only (QPC, thread setup). Rust std owns ours. |
| `common/`, `misc/` utils | REF case by case. Port a table, never a module. |

## Player (OUT, never build)

| mpv path | Why it stays out |
|---|---|
| `player/main.c`, `main-fn-*`, `mpv.rc`, manifest | Entry point and packaging of a player app. |
| `player/playloop.c` | Player-owned loop. `ffi/src/playback.rs` is ours. Semantics compared, code never taken. |
| `player/command.c`, `input/cmd.c` | Command dispatch impl. Parity slices port semantics (`docs/16`), not code. |
| `player/lua*`, `javascript*`, `scripting.c` | Scripting. NEVER. |
| `player/configfiles.c`, `options/`, `etc/` | Option layer plus config files. NEVER. |
| `player/osd.c`, `sub/osd*.c`, `sub/osd_font.otf` | OSD. NEVER. Subtitle rendering (libass overlay) is Phase 5. OSD chrome is not. Pixel math (`packer.c`, `draw_bmp.c`) is PORTed into `render/src/ass.rs` — math without chrome. |
| `player/screenshot.c`, `video/image_writer.c` | Screenshots. Player feature. |
| `player/discnav.c`, `stream/*dvd*`, `stream/*bluray*`, `stream/*cdda*` | Disc stacks. Out with DVD/Blu-ray. |
| `player/clipboard/`, `input/dnd.c`, `input/sdl_gamepad.c` | Desktop integration. Out. |
| `input/ipc*.c`, `input/input.c`, `input/keycodes.c` | IPC plus keyboard plus terminal. NEVER. |
| `stream/network.c`, `stream_curl.c`, `cookies.c`, `dvb*` | Network transports. Post-1.0. S12b covers custom IO. |
| `stream/cache.c` | Cache. Out until a protocol needs it. |
| `demux/*mkv*`, `ebml.c`, `demux_edl.c`, `demux_disc.c`, `demux_libarchive.c` | Their demuxers. FFmpeg demuxes. EDL stays a maybe. |
| `ta/`, `mpv_talloc.h` | Their allocator. Rust owns ours. |
| `video/out/opengl/`, `vo_*` terminal/kitty/sixel/drm legacy | GL shim (never), terminal outputs (player), legacy(borrow nothing). |
| `video/out/mac/`, `cocoa*`, `video/out/android*` | Platform shells of a player. Metal backend is ours separately. |
| `audio/out/ao_sdl.c`, `ao_oss.c`, `ao_pcm.c`, `ao_lavc.c`, `ao_null.c` (as impl) | SDL/OSS/PCM-file/encode/null-impl as products. Null FALLBACK behavior stays (headless). |
| `fuzzers/`, `test/` (as suite) | Their harness. Port selected cases (`docs/17` closed). Fuzzing ours stays an idea. |
| `DOCS/`, `TOOLS/`, `etc/` | Their docs and tools. Ours live here. |
| `player/audio.c`, `player/video.c`, `player/sub.c`, `player/external_files.c` | Player-core track plumbing. Semantics compared. External-files support stays backlog, not player code. |

## Superpowered deltas (what "better" means, from `docs/04`)

1. Every backend exported, not just OpenGL.
2. Dual-mode: embedder-owned target plus engine-owned window.
3. Typed API plus versioned C ABI instead of strings everywhere.
4. Reported fallbacks instead of silent ones.
5. Multi-instance device sharing instead of global state.
6. Headless by design instead of window-first.

Nothing on the OUT list may re-enter through a side door (example,
test helper, or "temporary" port). A returning item needs a `docs/04`
entry first.
