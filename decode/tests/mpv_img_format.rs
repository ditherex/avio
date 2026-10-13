//! Pixel-format table round-trips ported from mpv.
//!
//! Source: `../mpv/test/img_format.c` (223 lines, verified) with the format
//! enumeration from `../mpv/test/img_utils.c` (63 lines) / `img_utils.h`
//! (24 lines), registered in `../mpv/test/meson.build:195-199` (ffmpeg-gated,
//! ref-file `img_formats.txt` per libavutil version).
//!
//! Portable semantics: a pixel format's descriptor properties (component
//! count, chroma subsampling, planar/RGB/alpha flags, component depth) must
//! round-trip through `av_pix_fmt_desc_get` / `av_pix_fmt_desc_get_id`, and
//! the id must survive verbatim in our
//! [`engine_decode::HwSurfaceHandle::Software`] handle — the decode-side
//! equivalent of mpv's `pixfmt2imgfmt`/`imgfmt2pixfmt` round-trip
//! (`img_format.c:32`, `video/fmt-conversion.h`). HW formats carrying
//! `AV_PIX_FMT_FLAG_HWACCEL` tie to the `get_format` selection in
//! `decode/src/decoder.rs:101-175`.
//!
//! The ffmpeg-dependent tests are `#[cfg(feature = "ffmpeg")]`-gated (like
//! `decode/tests/format_coverage.rs`'s skip rules); the handle/metadata tests
//! run in every build so this file is never an empty run.
//!
//! Deliberate subset / skips:
//! - Full `imgfmts[]` dump vs `test/ref/ffmpeg*/img_formats.txt`
//!   (`img_format.c:30-222`): NOT ported. It needs mpv's own imgfmt tables
//!   (`video/img_format.c`, `video/fmt-conversion.c`) + libplacebo; we assert
//!   the descriptor properties of a curated table instead.
//! - Stride/plane allocation cross-check vs `AVFrame` (`img_format.c:135-164`),
//!   `mp_get_regular_imgfmt` decomposition (`:166-183`), ambiguous-alias scan
//!   (`:209-215`): need mpv image allocation / tables that do not exist here.
//! - `gl_video` / `scale_*` mpv tests are NOT portable (need GPU/display) and
//!   are not touched by this task at all.

use engine_decode::{ColorMetadata, HwFrame, HwSurfaceHandle};

// ── Always-on: handle + metadata semantics ───────────────────────────────────

#[test]
fn software_handle_preserves_pix_fmt_id() {
    // The decode-side pixfmt round-trip: whatever id the decoder reports is
    // what the interop layer sees (mirrors pixfmt2imgfmt/imgfmt2pixfmt being
    // inverse in img_format.c:32, 212).
    for pix_fmt in [0, 2, 23, 25, 30] {
        let frame = HwFrame::new(
            HwSurfaceHandle::Software {
                width: 128,
                height: 128,
                pix_fmt,
            },
            1_000_000,
            40_000,
            128,
            128,
            7,
            ColorMetadata::default(),
        );
        match frame.handle {
            HwSurfaceHandle::Software {
                pix_fmt: got,
                width,
                height,
            } => {
                assert_eq!(got, pix_fmt);
                assert_eq!((width, height), (128, 128));
            }
            #[allow(unreachable_patterns)]
            _ => panic!("expected software handle"),
        }
        assert!((frame.pts_seconds() - 1.0).abs() < 1e-12);
    }
}

#[test]
fn color_metadata_defaults_are_neutral() {
    // Fresh metadata carries no color claims (AVCOL_* unspecified = 0/None),
    // so the render shim falls back to its defaults.
    let m = ColorMetadata::default();
    assert_eq!(m.color_primaries, 0);
    assert_eq!(m.color_trc, 0);
    assert_eq!(m.colorspace, 0);
    assert_eq!(m.color_range, 0);
    assert_eq!(m.chroma_location, 0);
    assert!(m.hdr10.is_none());
}

// ── FFmpeg-gated: descriptor property table ──────────────────────────────────

#[cfg(feature = "ffmpeg")]
mod ffmpeg_desc {
    use ffmpeg_sys_next as ffi;

    struct Expect {
        fmt: ffi::AVPixelFormat,
        name: &'static str,
        nb_components: u8,
        log2_chroma_w: u8,
        log2_chroma_h: u8,
        planar: bool,
        rgb: bool,
        alpha: bool,
        depth: i32,
    }

    /// Curated subset of the `imgfmts[]` enumeration (`img_utils.c:41-63`):
    /// one 420/422/444 planar, one semi-planar pair, packed RGB(A), and
    /// 10/16-bit + planar-RGB depths.
    const TABLE: &[Expect] = &[
        Expect {
            fmt: ffi::AVPixelFormat::AV_PIX_FMT_YUV420P,
            name: "yuv420p",
            nb_components: 3,
            log2_chroma_w: 1,
            log2_chroma_h: 1,
            planar: true,
            rgb: false,
            alpha: false,
            depth: 8,
        },
        Expect {
            fmt: ffi::AVPixelFormat::AV_PIX_FMT_YUV422P,
            name: "yuv422p",
            nb_components: 3,
            log2_chroma_w: 1,
            log2_chroma_h: 0,
            planar: true,
            rgb: false,
            alpha: false,
            depth: 8,
        },
        Expect {
            fmt: ffi::AVPixelFormat::AV_PIX_FMT_YUV444P,
            name: "yuv444p",
            nb_components: 3,
            log2_chroma_w: 0,
            log2_chroma_h: 0,
            planar: true,
            rgb: false,
            alpha: false,
            depth: 8,
        },
        Expect {
            fmt: ffi::AVPixelFormat::AV_PIX_FMT_NV12,
            name: "nv12",
            nb_components: 3,
            log2_chroma_w: 1,
            log2_chroma_h: 1,
            planar: true,
            rgb: false,
            alpha: false,
            depth: 8,
        },
        Expect {
            fmt: ffi::AVPixelFormat::AV_PIX_FMT_NV21,
            name: "nv21",
            nb_components: 3,
            log2_chroma_w: 1,
            log2_chroma_h: 1,
            planar: true,
            rgb: false,
            alpha: false,
            depth: 8,
        },
        Expect {
            fmt: ffi::AVPixelFormat::AV_PIX_FMT_RGB24,
            name: "rgb24",
            nb_components: 3,
            log2_chroma_w: 0,
            log2_chroma_h: 0,
            planar: false,
            rgb: true,
            alpha: false,
            depth: 8,
        },
        Expect {
            fmt: ffi::AVPixelFormat::AV_PIX_FMT_BGR24,
            name: "bgr24",
            nb_components: 3,
            log2_chroma_w: 0,
            log2_chroma_h: 0,
            planar: false,
            rgb: true,
            alpha: false,
            depth: 8,
        },
        Expect {
            fmt: ffi::AVPixelFormat::AV_PIX_FMT_RGBA,
            name: "rgba",
            nb_components: 4,
            log2_chroma_w: 0,
            log2_chroma_h: 0,
            planar: false,
            rgb: true,
            alpha: true,
            depth: 8,
        },
        Expect {
            fmt: ffi::AVPixelFormat::AV_PIX_FMT_BGRA,
            name: "bgra",
            nb_components: 4,
            log2_chroma_w: 0,
            log2_chroma_h: 0,
            planar: false,
            rgb: true,
            alpha: true,
            depth: 8,
        },
        Expect {
            fmt: ffi::AVPixelFormat::AV_PIX_FMT_YUV420P10LE,
            name: "yuv420p10le",
            nb_components: 3,
            log2_chroma_w: 1,
            log2_chroma_h: 1,
            planar: true,
            rgb: false,
            alpha: false,
            depth: 10,
        },
        Expect {
            fmt: ffi::AVPixelFormat::AV_PIX_FMT_YUV444P16LE,
            name: "yuv444p16le",
            nb_components: 3,
            log2_chroma_w: 0,
            log2_chroma_h: 0,
            planar: true,
            rgb: false,
            alpha: false,
            depth: 16,
        },
        Expect {
            fmt: ffi::AVPixelFormat::AV_PIX_FMT_GBRP,
            name: "gbrp",
            nb_components: 3,
            log2_chroma_w: 0,
            log2_chroma_h: 0,
            planar: true,
            rgb: true,
            alpha: false,
            depth: 8,
        },
        Expect {
            fmt: ffi::AVPixelFormat::AV_PIX_FMT_GBRAP,
            name: "gbrap",
            nb_components: 4,
            log2_chroma_w: 0,
            log2_chroma_h: 0,
            planar: true,
            rgb: true,
            alpha: true,
            depth: 8,
        },
    ];

    fn desc_of(fmt: ffi::AVPixelFormat) -> ffi::AVPixFmtDescriptor {
        let ptr = unsafe { ffi::av_pix_fmt_desc_get(fmt) };
        assert!(!ptr.is_null(), "no descriptor for {fmt:?}");
        unsafe { *ptr }
    }

    fn flag(desc: &ffi::AVPixFmtDescriptor, bit: i32) -> bool {
        desc.flags & bit as u64 != 0
    }

    #[test]
    fn descriptor_properties_match_table() {
        for e in TABLE {
            let d = desc_of(e.fmt);
            let name = unsafe { std::ffi::CStr::from_ptr(d.name) };
            assert_eq!(name.to_str().unwrap(), e.name, "{:?}", e.fmt);
            assert_eq!(d.nb_components, e.nb_components, "{}", e.name);
            assert_eq!(d.log2_chroma_w, e.log2_chroma_w, "{}", e.name);
            assert_eq!(d.log2_chroma_h, e.log2_chroma_h, "{}", e.name);
            assert_eq!(
                flag(&d, ffi::AV_PIX_FMT_FLAG_PLANAR),
                e.planar,
                "{}",
                e.name
            );
            assert_eq!(flag(&d, ffi::AV_PIX_FMT_FLAG_RGB), e.rgb, "{}", e.name);
            assert_eq!(flag(&d, ffi::AV_PIX_FMT_FLAG_ALPHA), e.alpha, "{}", e.name);
            for c in 0..e.nb_components as usize {
                assert_eq!(d.comp[c].depth, e.depth, "{}.comp[{c}]", e.name);
            }
        }
    }

    #[test]
    fn descriptor_id_round_trips() {
        // pixfmt2imgfmt/imgfmt2pixfmt inverse (img_format.c:32 + :209-215):
        // every table format maps back to itself.
        for e in TABLE {
            let back = unsafe { ffi::av_pix_fmt_desc_get_id(desc_ptr(e.fmt)) };
            assert_eq!(back, e.fmt, "{}", e.name);
        }
    }

    fn desc_ptr(fmt: ffi::AVPixelFormat) -> *const ffi::AVPixFmtDescriptor {
        unsafe { ffi::av_pix_fmt_desc_get(fmt) }
    }

    #[test]
    fn semiplanar_uv_shares_one_plane() {
        // NV12/NV21 chroma components live interleaved in plane 1
        // (counterpart of the repack NV12→420P split cases).
        for fmt in [
            ffi::AVPixelFormat::AV_PIX_FMT_NV12,
            ffi::AVPixelFormat::AV_PIX_FMT_NV21,
        ] {
            let d = desc_of(fmt);
            assert_eq!(d.comp[0].plane, 0, "{fmt:?} luma plane");
            assert_eq!(d.comp[1].plane, 1, "{fmt:?} U plane");
            assert_eq!(d.comp[2].plane, 1, "{fmt:?} V plane");
            assert_eq!(d.comp[1].step, 2, "{fmt:?} U step");
            assert_eq!(d.comp[2].step, 2, "{fmt:?} V step");
            assert_ne!(
                d.comp[1].offset, d.comp[2].offset,
                "{fmt:?} U/V byte offsets differ"
            );
        }
    }

    #[test]
    fn none_has_no_descriptor() {
        let ptr = unsafe { ffi::av_pix_fmt_desc_get(ffi::AVPixelFormat::AV_PIX_FMT_NONE) };
        assert!(ptr.is_null());
    }

    #[test]
    fn hw_formats_carry_hwaccel_flag() {
        // The formats our get_format callback selects (decoder.rs:101-175).
        for fmt in [
            ffi::AVPixelFormat::AV_PIX_FMT_VAAPI,
            ffi::AVPixelFormat::AV_PIX_FMT_CUDA,
        ] {
            let d = desc_of(fmt);
            assert!(
                flag(&d, ffi::AV_PIX_FMT_FLAG_HWACCEL),
                "{fmt:?} must be flagged HWACCEL"
            );
        }
    }
}

// ── V9: live-decoder spot-checks (EXPECT-REVALIDATION) ───────────────────────
//
// `docs/18-live-environment-tests.md` §12 V9: the curated table above pins
// descriptor *properties* only — no snapshot, no real-frame formats. The box
// session re-runs the checks below on real iron:
//
// * Software half (runs headless wherever the ffmpeg CLI exists): decode one
//   lavfi frame and assert the reported `pix_fmt` resolves to a descriptor
//   with the geometry this table assumes. This is the VM-doable agreement
//   pin between live decoder output and the curated rows.
// * Hardware half (box-gated): same fixture decoded through VAAPI / NVDEC /
//   D3D11VA / VideoToolbox must report the matching HW `pix_fmt` (VAAPI /
//   CUDA / D3D11VA / VIDEOTOOLBOX) with `hwdec_failed() == false`
//   (no-fallback-warning rule, docs/18 §5 T1 / §10). Those rows live in
//   `interop/tests/tier1_readback_box.rs` next to the readback arms that
//   consume the frames — this file only records the recipe so the two stay
//   in sync:
//
// ```sh
// ffmpeg -hide_banner -loglevel error -y \
//   -f lavfi -i "testsrc2=size=320x240:rate=30:duration=2" \
//   -c:v mpeg4 -pix_fmt yuv420p -g 12 "$OUT/v9.mp4"
// cargo test -p engine-interop --test tier1_readback_box -- --ignored --nocapture
// ```
//
// Fixtures are regenerated into a temp dir at test time (never committed).

#[cfg(feature = "ffmpeg")]
mod live_spotcheck {
    use engine_decode::{HwAccelKind, HwSurfaceHandle, VideoDecoder};
    use std::process::Command;
    use std::sync::atomic::AtomicBool;
    use std::sync::Arc;

    fn ffmpeg_available() -> bool {
        Command::new("ffmpeg")
            .arg("-version")
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false)
    }

    #[test]
    fn software_frame_pixfmt_agrees_with_descriptor_table() {
        if !ffmpeg_available() {
            eprintln!("SKIP: no ffmpeg CLI");
            return;
        }
        let dir = std::env::temp_dir().join(format!("engine-v9-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("v9.mp4");
        let status = Command::new("ffmpeg")
            .args(["-hide_banner", "-loglevel", "error", "-y"])
            .args([
                "-f",
                "lavfi",
                "-i",
                "testsrc2=size=320x240:rate=30:duration=2",
            ])
            .args(["-c:v", "mpeg4", "-pix_fmt", "yuv420p", "-g", "12"])
            .arg(path.to_str().unwrap())
            .output()
            .expect("ffmpeg spawn failed");
        if !status.status.success() {
            eprintln!("SKIP: mpeg4 encoder missing");
            return;
        }
        let interrupt = Arc::new(AtomicBool::new(false));
        let mut dec = VideoDecoder::open(
            path.to_str().unwrap(),
            HwAccelKind::Software,
            None,
            interrupt,
        )
        .expect("software open must succeed");
        let frame = dec
            .decode_one_frame()
            .expect("decode must succeed")
            .expect("fixture must yield a frame");
        assert!(!dec.hwdec_failed(), "software path never trips the HW gate");
        match frame.handle {
            HwSurfaceHandle::Software {
                width,
                height,
                pix_fmt,
            } => {
                assert_eq!((width, height), (320, 240), "dims agree with container");
                // The reported id must resolve to a real descriptor whose
                // geometry matches a curated-table row family (3-component
                // 8-bit planar here — the repack-kernel arity assumption).
                let ptr =
                    unsafe { ffmpeg_sys_next::av_pix_fmt_desc_get(std::mem::transmute(pix_fmt)) };
                assert!(
                    !ptr.is_null(),
                    "live pix_fmt {pix_fmt} must have a descriptor"
                );
                let d = unsafe { *ptr };
                assert_eq!(d.nb_components, 3, "live pix_fmt {pix_fmt}");
                eprintln!("V9-sw: live pix_fmt {pix_fmt} ({:?}) 320x240", unsafe {
                    std::ffi::CStr::from_ptr(d.name)
                });
            }
            #[allow(unreachable_patterns)]
            other => panic!("software decode must yield a software handle, got {other:?}"),
        }
    }
}

#[cfg(not(feature = "ffmpeg"))]
#[test]
fn live_spotcheck_skips_without_feature() {
    eprintln!("SKIP: V9 live spot-check needs the decode `ffmpeg` feature (box: `cargo test -p engine-decode --features ffmpeg --test mpv_img_format`)");
}
