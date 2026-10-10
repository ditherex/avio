# Subtitle Rendering Design — libass via FFI

Design doc for the subtitle pipeline, per master-plan §9 ("reuse libass via FFI —
don't re-derive correctness-heavy text shaping/rendering"). The decision is
recorded in `04-decisions.md` (top entry, 2026-08): an `ass_library` +
`ass_renderer` owned by the **render thread**, fed PTS-tagged subtitle events
decoded alongside video, rendered to a BGRA overlay composited with the output
texture. Implementation is Phase 5 and partly hardware-gated; this doc fixes the
architecture and ABI surface now.

Reference: `../mpv/` is the authoritative model throughout.

---

## 1. Guiding principle (same as video and audio)

Reuse the correctness-heavy parts, own the integration. Text shaping,
line-breaking, script layout, and rasterization are libass's job — as with
libplacebo for colour/conversion, re-deriving them would be a large surface of
existing work with no differentiation payoff (`01-master-plan.md` §9). What we
own is the *plumbing*: subtitle decoding, PTS timing, and the compositing
boundary — the parts that must be faithful to how our engine actually presents
video.

There is no lowest-common-denominator subtitle abstraction: text subtitles go
through libass; bitmap subtitles (PGS / DVB) go through libavcodec's decoder and
are blitted as bitmaps. The two paths converge on one overlay type.

## 2. The mpv model

mpv separates *decoding* from *rendering* subtitles:

| piece | file | role |
|-------|------|------|
| `struct dec_sub` | `sub/dec_sub.c` / `dec_sub.h` | subtitle track state; owns the active `sd_t`; `sub_read_packets`, `sub_get_bitmaps` |
| `struct sd_t` / `sd_driver` | `sub/sd.h` | per-format subtitle decoder vtable (`decode`, `get_bitmaps`, `get_frame`, …) |
| `sd_ass` | `sub/sd_ass.c` | text subtitles → libass; owns `ass_library` + `ass_renderer` (`struct sd_ass_priv`, `sd_ass.c:44-46`) |
| `sd_lavc` | `sub/sd_lavc.c` | bitmap subtitles via libavcodec (`AVSubtitle`) |
| `lavc_conv` | `sub/lavc_conv.c` | converts text subtitle formats (SRT/SSA/MicroDVD/…) into ASS events for libass |
| `osd` | `sub/osd.c` | composites subtitle/OSD bitmaps with the video frame (`osd_draw`), handles `mp_osd_res` sizing |
| `draw_bmp` | `sub/draw_bmp.c` | blits a `sub_bitmaps` set onto an `mp_image` |

Key lifecycle facts the design must mirror:

- **One `ass_renderer` per video output, sized to the frame.** `sd_ass` calls
  `ass_set_frame_size(priv, dim->w, dim->h)` (`sd_ass.c:531`) whenever the OSD
  resolution changes; rendering is `ass_render_frame(renderer, track, ts,
  &changed)` (`sd_ass.c:781`) — a call **synchronized to the video clock**, i.e.
  on the VO/render thread.
- **The renderer is threaded, the library is not.** `ass_renderer` is
  single-threaded and must be used from exactly one thread; `ass_library` is
  created once per process and can outlive tracks.
- **The track is fed PTS-tagged subtitle packets**, not wall-clock-drained:
  `sub_read_packets(sub, video_pts, force, …)` (`dec_sub.h:60`). Text tracks
  that can preload (`sub_can_preload`) are fully consumed up front (ASS is a
  timeline script, not a packet stream).
- **`changed` flag drives redraw.** `ass_render_frame` returns an image list and
  a `changed` flag; mpv only re-blits when it changes, otherwise it keeps the
  previous bitmap on screen.
- **Track selection is a demux-layer event.** `track`/`sd_t` follow the stream's
  `timed` flag; external subtitle files are loaded as tracks like any other
  stream (mpv `--sub-file`).

## 3. Where it lives in our architecture

```
decode thread (owns ffmpeg demux)          render thread (owns GPU + libass)
┌─────────────────────────────┐            ┌───────────────────────────────────┐
│ Demuxer: subtitle stream     │            │ ass_library (process-lifetime)     │
│   → decode via libavcodec    │            │ ass_renderer (sized to output)     │
│   → PTS-tagged events        │            │ render at frame PTS:               │
│                              │            │   ass_render_frame(r, track, pts)  │
│ text: lavc_conv → ASS events │ channel →  │ → BGRA overlay                      │
│ bitmap: AVSubtitle bitmaps   │            │ composite(overlay, output texture)  │
└─────────────────────────────┘            │   (engine_pl_create_output_tex RGBA8)│
                                           └───────────────────────────────────┘
```

- **Decode side:** the demuxer exposes subtitle streams (`AVMEDIA_TYPE_SUBTITLE`)
  like any other. Text subtitle packets are converted to ASS events
  (libavcodec's `ttxt_to_ass`/`sub2_ass` behavior — the `lavc_conv` analog) and
  shipped, PTS-tagged, over the same bounded channel the video frames use.
  Bitmap subtitle packets decode to `AVSubtitle` bitmaps with a PTS + duration.
  Because the decode thread must not stall on wall time, subtitle events are
  *buffered*, not paced, exactly like video frames.
- **Render side:** the render thread owns the `ass_renderer` — the same
  single-owner rule that already puts every libplacebo object on that thread.
  `ass_set_frame_size` is called on the first frame and on any resolution
  change; `ass_render_frame` is called **at the frame being presented**, using
  the frame's PTS, so subtitles always track the presented video (seek-safe:
  a seek re-renders at the new PTS, no stale subs linger).
- **Overlay compositing:** the renderer's `ASS_Image` list (BGRA, premultiplied
  alpha) is uploaded into an overlay texture and composited with the output
  texture in the same libplacebo pass that already does colour conversion. The
  `changed` flag lets the render thread skip the upload when the subtitle bitmap
  is identical to the last frame's.

## 4. Two subtitle classes, one overlay

- **Text** (SRT, SSA/ASS, SubRip, MicroDVD, TTML via libavcodec, …): decoded on
  the decode thread into an in-memory ASS track (`ass_track_set_event_timing` /
  events); the renderer rasterizes it. This is the libass path; it is 90% of
  real-world subtitles.
- **Bitmap** (PGS Blu-ray, DVB, VobSub): decoded by libavcodec into
  `AVSubtitle` rectangles and blitted directly, since libass has nothing to
  rasterize. Both produce the same `SubtitleOverlay { bgra_bytes, bbox,
  pts_us, duration_us }` handed to the compositor.

## 5. Lifecycle & threading

| object | owner | lifetime |
|--------|-------|----------|
| `ass_library` | render thread | created once per process on first `engine_set_subtitles`; destroyed on `engine_destroy` |
| `ass_renderer` | render thread | created per engine instance; destroyed on the render thread at shutdown (drop-order safety like `RenderPipelineHandle`) |
| ASS track | decode thread (written), render thread (read) | replaced on `engine_set_subtitles`; the swap is sequenced through the same channel as seek/flush markers, so the render thread never reads a half-swapped track |
| subtitle event queue | decode thread → render thread | bounded channel; overflows drop oldest (subs are best-effort, unlike audio) |

Seek = the render thread discards in-flight subtitle state and re-renders at the
new PTS; because rendering is PTS-driven there is no separate subtitle seek
path (mpv likewise just re-renders at the target time). Disabling subtitles
(`engine_subtitles_enabled(ctx, false)`) tears down the renderer and the overlay
becomes a no-op in the composite pass — no video-path churn.

## 6. ABI sketch (Phase 5 — do not implement yet)

Versioned under `ENGINE_API_VERSION`, mirroring the frame-handoff style of the
audio ABI (`08-audio-design.md` §5 — thin, C-consumer-driven, no hidden threads):

- `engine_set_subtitles(ctx, path)` → load an external subtitle file as a
  subtitle track (mpv `mpv_command_string({"sub-add", path})`).
- `engine_subtitles_enabled(ctx, bool)` → toggle the renderer (mpv `--sub-visibility`).
- `engine_subtitle_track_list(ctx)` → array of `{id, title, language, type}`
  (mpv `track-list` property filtered to `type=="sub"`).
- Events on the existing bus: `ENGINE_EVENT_SUBTITLE_TRACK_ADDED` /
  `_REMOVED` / `_CHANGED` (mpv `MPV_EVENT_TRACKS_CHANGED` granularity).
- No callback-injection API. If a host wants subtitle *text* (e.g. for their own
  UI), that is the `engine_subtitle_text_at(ctx, pts)` query — a poll, not a
  push (mpv `sub_get_text`).

## 7. Verification

- **Headless (VM-doable):** libass renders to memory without a GPU — a unit test
  can load an ASS track, render a frame at a known PTS, and assert the bitmap
  is non-empty and bounded, then render at a PTS with no active event and assert
  emptiness. Overlay compositing math (BGRA-premultiplied over NV12/RGBA) is
  tested at the byte level with synthetic overlays.
- **Hardware-gated:** on-screen compositing with a real libplacebo pipeline;
  timing checks (subtitle at 0:10 stays on screen across a seek to 0:10);
  bitmap-subtitle decode against real PGS/DVB fixtures.
- libass, like libplacebo, is *not* required for the default build: the subtitle
  path is feature-gated and the C ABI degrades to `ENGINE_ERR_NOT_BUILT` when
  absent.

---

Decision made: **libass via FFI, `ass_renderer` owned by the render thread,
PTS-driven rendering composited as a BGRA overlay in the libplacebo pass, bitmap
subtitles via libavcodec converging on one overlay type, feature-gated so the
default build stays libplacebo-only.** Alternatives 2026-10: `rassa` rejected
for now (too new, fansub-corpus risk); `cosmic-text` rejected for the engine (UI
text is consumer-side). Revisit only if a platform's API forces a
deviation (tracked in `04-decisions.md`).
