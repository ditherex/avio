# docs/24 — License posture audit (proposal for docs/04)

Status: proposal. This file changes no code. It relicenses nothing. The coordinator promotes the entry at the end into `docs/04` after review.

Scope: copyright posture only. Patent notes stay brief. This file gives no legal advice. Embedders check with counsel before shipping.

## Upstream models

### mpv

mpv ships GPLv2+ by default. Source: `../mpv/Copyright`. The `gpl` meson option defaults to true. Source: `../mpv/meson.options:2`. GPL-gated features leave the build under `-Dgpl=false`. Examples in `../mpv/meson.build` include cdda, dvbin, dvdread, and dvdnav. GPL-only files stay listed in `../mpv/Copyright`. Examples: `ao_jack.c`, `ao_oss.c`, `stream/dvb*`, `vo_x11.c`, and `vo_vdpau.c`. The stated intent of LGPL mode is libmpv use. The same file warns that linked libraries still shape the final license. It names a GPL-built FFmpeg as the example.

### VLC

libVLC and libVLCCore carry LGPLv2+. Sources: VideoLAN LGPL press releases for the engine and the modules. Most playback modules moved to LGPL after 230 plus author consents. Interface, scripting, server, and converter modules stay GPL. Some modules never moved. Examples: DVD playback and teletext. VLC notes that some platforms are de facto GPLv3 through dependency licenses. Closed apps must use LGPL plugins only and must link dynamically.

## This box: per-dep table

| Dep | Version here | License | Evidence |
| --- | --- | --- | --- |
| avio workspace | 0.1.0 | MIT OR Apache-2.0 | root `Cargo.toml:22` |
| FFmpeg, nix ffmpeg-full | 7.1.1 | GPLv3 effective | buildconf flags below plus FFmpeg `LICENSE.md` |
| libx264, via FFmpeg | 2025-01-03 unstable | GPLv2 | NEEDED of libavcodec plus FFmpeg `LICENSE.md` GPLv2 list |
| libx265, via FFmpeg | 4.1 | GPLv2 | NEEDED of libavcodec plus FFmpeg `LICENSE.md` GPLv2 list |
| libplacebo | 7.349.0 | LGPLv2.1 or later | upstream README plus pkg-config probe |
| libva | 2.22.0 | MIT family | intel libva COPYING |
| vulkan-loader | 1.4.313.0 | Apache-2.0 | Khronos `LICENSE.txt` |
| libass, planned, not linked | 0.17.1 in store | ISC | upstream history, recheck at integration |

Evidence commands and results:

```sh
ffmpeg -buildconf | tr ' ' '\n' | grep -E "enable-gpl|enable-version3|enable-nonfree|libx264|libx265|libsmbclient|opencore"
# --enable-gpl --enable-version3 --disable-nonfree
# --enable-libx264 --enable-libx265 --enable-libsmbclient
# --enable-libopencore-amrnb --enable-libopencore-amrwb

ldd /nix/store/ggq65j3373qmp6vs45dy4vdp2wdjcl7f-ffmpeg-full-7.1.1-lib/lib/libavcodec.so.61 | grep -E "x264|x265"
# libx264.so.164 => ...-x264-0-unstable-2025-01-03-lib/...
# libx265.so.215 => ...-x265-4.1/...

pkg-config --modversion libavcodec libavformat libavutil libplacebo
# 61.19.101, 61.7.100, 59.39.100, 7.349.0
```

Why GPLv3 effective: the buildconf carries `--enable-gpl` and `--enable-version3`. It also carries `--enable-libsmbclient`. FFmpeg `LICENSE.md` puts smbclient under GPLv3. It puts Apache-2.0 libs such as opencore under version3 as well. The combined FFmpeg is therefore GPLv3. Nonfree stays off through `--disable-nonfree`.

## Linkage finding

ffmpeg-sys-next 8.1.0 links FFmpeg from pkg-config with plain link lines. See `build.rs:1009`. Static link needs `CARGO_FEATURE_STATIC`. Our `decode/Cargo.toml` enables no such feature. The FFmpeg lib dir holds 24 shared objects and zero static archives. Static linking is impossible in this box. The built example `target/debug/examples/phase0_dump` lists versioned FFmpeg shared objects in DT_NEEDED. ldd resolves each to the nix GPL FFmpeg path. The same closure pulls libx264 and libx265. Result: each dev build here dynamically links GPLv3-effective FFmpeg. Dev builds ship to nobody, so no copyleft obligation fires yet. Each distributed build inherits this shape unless the FFmpeg build changes.

```sh
readelf -d target/debug/examples/phase0_dump | grep -E "NEEDED.*av|NEEDED.*placebo"
# libavutil.so.59, libavformat.so.61, libavcodec.so.61
ldd target/debug/examples/phase0_dump | grep -E "avcodec|x264|x265"
# libavcodec.so.61 => ...-ffmpeg-full-7.1.1-lib/...
# libx264.so.164 => ...-x264-0-unstable-2025-01-03-lib/...
# libx265.so.215 => ...-x265-4.1/...
```

## Embedder matrix

| Engine | FFmpeg | Link | Result for embedder |
| --- | --- | --- | --- |
| MIT OR Apache-2.0 | LGPL-only, no gpl, no nonfree | dynamic | Closed app stays possible. Ship LGPL texts. Offer FFmpeg source. Keep the FFmpeg library replaceable. |
| MIT OR Apache-2.0 | LGPL-only, no gpl, no nonfree | static | Closed app stays possible with relinkable objects. Ship LGPL texts. Offer FFmpeg source. This path costs more. |
| MIT OR Apache-2.0 | GPL build, current dev shape | dynamic | Combined work falls under GPL. Closed distribution breaks the license. Open the app under GPL or swap the FFmpeg build. |
| MIT OR Apache-2.0 | GPL build, current dev shape | static | Same GPL result with tighter coupling. Open the app under GPL or swap the FFmpeg build. |

App-store notes: LGPL needs a replaceable library. Locked stores block replacement. VLC moved libVLC to LGPL in 2011 to 2012 partly for store compat. GPL apps faced store removal before. Check each target store before promising closed distribution.

Patent note: codec patents sit apart from copyright. H.264 and HEVC need patent grants no matter which copyright license covers the code. The FFmpeg copyright license gives no patent grant. OS hardware decode paths move the implementation but move no patent rights by themselves. Seek advice before shipping software or hardware codecs in patent-active regions.

## Recommendation

Option A, recommended: keep MIT OR Apache-2.0. Require LGPL-only FFmpeg in distributed builds. Link dynamically. Open checks: pin an LGPL FFmpeg source and record its buildconf. Add a CI gate that fails on `--enable-gpl` or `--enable-nonfree` in the linked FFmpeg. Label the nix ffmpeg-full dev build as GPL-tainted and non-distributable in `docs/03`. Write the embedder notice text with the texts to ship and the source offer wording.

Option B: accept GPL. Relicense the engine to a GPL-compatible license. Open checks: secure contributor agreement first. State that the closed-embedder story drops out of `docs/01`. Record the relicense decision in `docs/04`.

Option C: keep MIT OR Apache-2.0 and ship no FFmpeg. Embedders bring their own FFmpeg and take the license result. Open checks: define the FFmpeg ABI floor the engine supports. Test the engine against an LGPL-only FFmpeg build. State that a GPL FFmpeg makes the combined work GPL.

## Proposed docs/04 entry

The coordinator promotes this text after review. It relabels nothing by itself.

```text
## 2026-10-11 — License posture: audit findings, no relicense

Finding: dev builds link GPLv3-effective FFmpeg dynamically. The nix
ffmpeg-full 7.1.1 build carries --enable-gpl plus --enable-version3
plus --enable-libsmbclient. FFmpeg LICENSE.md makes that combination
GPLv3. ldd proves libx264 and libx265 ride along. No GPL code is
vendored. No distribution happens from dev builds.

Rule: distributed builds require LGPL-only FFmpeg (no --enable-gpl,
no --enable-nonfree) over dynamic link. The nix dev build is
GPL-tainted and non-distributable. A CI gate must check the linked
buildconf. See docs/24 for the per-dep table and embedder matrix.

Open: pin the LGPL FFmpeg source, add the CI gate, label the dev
build in docs/03, write the embedder notice. No relicense happens
without an explicit decision entry.
```

## Open checks: outcomes (2026-10-12)

LGPL source pin: nixpkgs 25.05 at rev
`650e572363c091045cdbc5b36b0f4c1f614d3058` holds FFmpeg 7.1.1,
the same version as the dev `ffmpeg-full` build. No stock attribute
is LGPL-only. The `generic.nix` builder defaults to `withGPL = true`
and `withVersion3 = true`. The LGPL form needs the override
`ffmpeg_7.override { withGPL = false; withVersion3 = false; }`.
That override drops the GPL-gated codecs (x264, x265, and xvid,
among others), the version3-gated libs (opencore AMR and
vo-amrwbenc), and samba. It keeps FFmpeg 7.1.1. Research only.
No nix env changed. Nothing rebuilt.

Buildconf gate: `scripts/check-ffmpeg-buildconf.sh` reads
`ffmpeg -buildconf` and prints CLEAN or TAINTED with the flags
behind the verdict. TAINTED means `--enable-gpl` or `--enable-nonfree`
is present. Report mode exits 0. Enforce mode exits 1 on TAINTED.
The linked dev build prints TAINTED in both modes, as expected.
CI runs the script in report mode in the ffmpeg-gated job.

Dev-build label: `docs/03-environment.md` marks the `ffmpeg-full`
dev build as GPL-tainted and non-distributable next to the pinned
versions. It records the LGPL pin beside the warning.

Embedder notice: `docs/27-embedder-notice.md` holds the texts to
ship, the source offer wording, per-matrix guidance, and store notes.
