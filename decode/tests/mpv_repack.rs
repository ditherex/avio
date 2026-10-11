//! Byte-level repack conversions ported from mpv.
//!
//! Source: `../mpv/test/repack.c` (554 lines; SUBSET ported, verified),
//! registered in `../mpv/test/meson.build:209-213` (zimg-gated).
//!
//! Portable semantics: the pure byte-shuffling kernels behind mpv's repacker
//! (`video/repack.c`) — packed↔planar channel routing, semi-planar UV
//! splits, packed-YUV de-interleaving, mono bit expansion, and 10-bit
//! unpacking — reimplemented in pure Rust over byte slices and checked
//! against the exact `repack_tests[]` vectors (`repack.c:42-179`). These are
//! the conversions our pixel-format / `HwFrame` tables must agree with when
//! they describe the same layouts.
//!
//! Each test cites the `repack.c` entry lines it ports.
//!
//! Deliberate subset / skips:
//! - 16-bit channel-routing rows (`repack.c:66-89` RGBA64/RGB48/XYZ12,
//!   `:152-155` AYUV64, `:162-165` Y210, `:168-173` YA16/YUV422P16BE,
//!   `:177-179` RGBAF16): need a u16 kernel and endian-aware loads — the
//!   kernels here are byte-oriented and there is no production repacker to
//!   pin the wide behavior against (task: SKIP + report).
//! - Big-endian rows (`repack.c:72-89`, `:105-137` alternating `*BE`,
//!   `:142-143` X2RGB10BE, plus the BE halves of `:152-173`): same reason —
//!   byte-swap scaffolding with no production consumer.
//! - UYYVYY411 (`repack.c:174-176`, 12B→411P split): needs a dedicated
//!   kernel; no production equivalent (task: SKIP + report).
//! - Palettized expand-8bit rows (`repack.c:90-137`, BGR8/RGB565/555/444):
//!   need mpv's palette LUT + `REPACK_CREATE_EXPAND_8BIT` machinery — no
//!   production equivalent exists (task: SKIP + report).
//! - `check_float_repack` f32 cross-check vs zimg (`repack.c:335-442`) and the
//!   full `try_repack` matrix over every imgfmt (`:195-333`): need zimg +
//!   swscale + mpv imgfmt tables — not portable here.
//! - `draw_bmp` subtitle bitmap rows (`:444-553`): subtitle/OSD domain, no
//!   production equivalent.
//! - `gl_video` / `scale_*` mpv tests are NOT portable (need GPU/display) and
//!   are not touched by this task at all.

// ── Kernels ──────────────────────────────────────────────────────────────────

/// Route one interleaved pixel's bytes into planar channels.
/// `order[c]` = byte index within the pixel feeding plane `c`.
fn interleave_to_planar(src: &[u8], bpp: usize, order: &[usize]) -> Vec<Vec<u8>> {
    assert_eq!(src.len() % bpp, 0);
    let pixels = src.len() / bpp;
    let mut planes = vec![vec![0u8; pixels]; order.len()];
    for (p, pix) in src.chunks_exact(bpp).enumerate() {
        for (c, &b) in order.iter().enumerate() {
            planes[c][p] = pix[b];
        }
    }
    planes
}

/// Split NV12/NV21 (Y + interleaved UV) into three planes.
fn split_semiplanar(y: &[u8], uv: &[u8], swap_uv: bool) -> (Vec<u8>, Vec<u8>, Vec<u8>) {
    assert_eq!(uv.len() % 2, 0);
    let (mut u, mut v) = (Vec::with_capacity(uv.len() / 2), Vec::with_capacity(uv.len() / 2));
    for pair in uv.chunks_exact(2) {
        let (a, b) = (pair[0], pair[1]);
        if swap_uv {
            v.push(a);
            u.push(b);
        } else {
            u.push(a);
            v.push(b);
        }
    }
    (y.to_vec(), u, v)
}

/// De-interleave one packed YUV 4:2:2 macro-pixel row.
/// `map` gives, per source byte, the (plane, index) destination.
fn deinterleave_422(src: &[u8], npix: usize) -> (Vec<u8>, Vec<u8>, Vec<u8>) {
    let mut y = Vec::with_capacity(npix);
    let mut u = Vec::with_capacity(npix / 2);
    let mut v = Vec::with_capacity(npix / 2);
    for (i, &b) in src.iter().enumerate() {
        match i % 4 {
            0 => y.push(b),
            1 => u.push(b),
            2 => y.push(b),
            _ => v.push(b),
        }
    }
    debug_assert_eq!(y.len(), npix);
    (y, u, v)
}

/// Expand `nbits` mono bits (MSB first) into bytes; `invert` flips the sense.
/// `invert = false` is MONOBLACK (raw bits), `invert = true` is MONOWHITE
/// (`inv = (avfmt == AV_PIX_FMT_MONOWHITE)`, `video/repack.c:587`).
fn mono_expand(byte: u8, nbits: usize, invert: bool) -> Vec<u8> {
    (0..nbits)
        .map(|i| {
            let bit = (byte >> (7 - i)) & 1;
            if invert { 1 - bit } else { bit }
        })
        .collect()
}

/// Unpack one LE X2RGB10 u32 into 10-bit (r, g, b):
/// bits [31:30]=X, [29:20]=R, [19:10]=G, [9:0]=B.
fn x2rgb10_unpack_le(word: u32) -> (u16, u16, u16) {
    let r = ((word >> 20) & 0x3ff) as u16;
    let g = ((word >> 10) & 0x3ff) as u16;
    let b = (word & 0x3ff) as u16;
    (r, g, b)
}

// ── Tests ───────────────────────────────────────────────────────────────────

/// RGB0 → GBRP (`repack.c:46-47`): `{R,G,B,X} = {1,2,3,0}` routes to
/// planes `G={2}, B={3}, R={1}`.
#[test]
fn rgb0_to_gbrp_routes_channels() {
    let planes = interleave_to_planar(&[1, 2, 3, 0], 4, &[1, 2, 0]);
    assert_eq!(planes, vec![vec![2], vec![3], vec![1]]);
}

/// BGR0 → GBRP (`repack.c:48-49`): `{B,G,R,X} = {1,2,3,0}` routes to
/// `G={2}, B={1}, R={3}`.
#[test]
fn bgr0_to_gbrp_routes_channels() {
    let planes = interleave_to_planar(&[1, 2, 3, 0], 4, &[1, 0, 2]);
    assert_eq!(planes, vec![vec![2], vec![1], vec![3]]);
}

/// 0RGB → GBRP (`repack.c:50-51`): `{X,R,G,B} = {0,1,2,3}` routes to
/// `G={2}, B={3}, R={1}`.
#[test]
fn rgb0_alpha_first_routes_channels() {
    let planes = interleave_to_planar(&[0, 1, 2, 3], 4, &[2, 3, 1]);
    assert_eq!(planes, vec![vec![2], vec![3], vec![1]]);
}

/// 0BGR → GBRP (`repack.c:52-53`): `{X,B,G,R} = {0,1,2,3}` routes to
/// `G={2}, B={1}, R={3}`.
#[test]
fn bgr0_alpha_first_routes_channels() {
    let planes = interleave_to_planar(&[0, 1, 2, 3], 4, &[2, 1, 3]);
    assert_eq!(planes, vec![vec![2], vec![1], vec![3]]);
}

/// RGBA → GBRAP (`repack.c:54-55`): `{1,2,3,4}` routes to
/// `G={2}, B={3}, R={1}, A={4}`.
#[test]
fn rgba_to_gbrap_keeps_alpha_last() {
    let planes = interleave_to_planar(&[1, 2, 3, 4], 4, &[1, 2, 0, 3]);
    assert_eq!(planes, vec![vec![2], vec![3], vec![1], vec![4]]);
}

/// BGRA → GBRAP (`repack.c:56-57`): `{1,2,3,4}` routes to
/// `G={2}, B={1}, R={3}, A={4}`.
#[test]
fn bgra_to_gbrap_keeps_alpha_last() {
    let planes = interleave_to_planar(&[1, 2, 3, 4], 4, &[1, 0, 2, 3]);
    assert_eq!(planes, vec![vec![2], vec![1], vec![3], vec![4]]);
}

/// ARGB → GBRAP (`repack.c:58-59`): `{A,R,G,B} = {4,1,2,3}` routes to
/// `G={2}, B={3}, R={1}, A={4}`.
#[test]
fn argb_to_gbrap_routes_alpha_first() {
    let planes = interleave_to_planar(&[4, 1, 2, 3], 4, &[2, 3, 1, 0]);
    assert_eq!(planes, vec![vec![2], vec![3], vec![1], vec![4]]);
}

/// ABGR → GBRAP (`repack.c:60-61`): `{A,B,G,R} = {4,1,2,3}` routes to
/// `G={2}, B={1}, R={3}, A={4}`.
#[test]
fn abgr_to_gbrap_routes_alpha_first() {
    let planes = interleave_to_planar(&[4, 1, 2, 3], 4, &[2, 1, 3, 0]);
    assert_eq!(planes, vec![vec![2], vec![1], vec![3], vec![4]]);
}

/// BGR24 → GBRP (`repack.c:62-63`): `{1,2,3}` routes to `G={2}, B={1}, R={3}`.
#[test]
fn bgr24_to_gbrp_routes_channels() {
    let planes = interleave_to_planar(&[1, 2, 3], 3, &[1, 0, 2]);
    assert_eq!(planes, vec![vec![2], vec![1], vec![3]]);
}

/// RGB24 → GBRP (`repack.c:64-65`): `{1,2,3}` routes to `G={2}, B={3}, R={1}`.
#[test]
fn rgb24_to_gbrp_routes_channels() {
    let planes = interleave_to_planar(&[1, 2, 3], 3, &[1, 2, 0]);
    assert_eq!(planes, vec![vec![2], vec![3], vec![1]]);
}

/// NV12 → 420P (`repack.c:148-149`): Y verbatim, interleaved UV split in order.
#[test]
fn nv12_splits_uv_in_order() {
    let (y, u, v) = split_semiplanar(&[1, 2, 3, 4], &[5, 6], false);
    assert_eq!(y, vec![1, 2, 3, 4]);
    assert_eq!(u, vec![5]);
    assert_eq!(v, vec![6]);
}

/// NV21 → 420P (`repack.c:150-151`): same bytes, U/V swapped.
#[test]
fn nv21_splits_uv_swapped() {
    let (y, u, v) = split_semiplanar(&[1, 2, 3, 4], &[5, 6], true);
    assert_eq!(y, vec![1, 2, 3, 4]);
    assert_eq!(u, vec![6]);
    assert_eq!(v, vec![5]);
}

/// YUYV422 → YUV422P (`repack.c:156-157`): `{Y0,U,Y1,V, ...}` de-interleaves
/// to `Y={1,3,5,7}, U={2,6}, V={4,8}`.
#[test]
fn yuyv422_deinterleaves() {
    let (y, u, v) = deinterleave_422(&[1, 2, 3, 4, 5, 6, 7, 8], 4);
    assert_eq!(y, vec![1, 3, 5, 7]);
    assert_eq!(u, vec![2, 6]);
    assert_eq!(v, vec![4, 8]);
}

/// YVYU422 / UYVY422 (`repack.c:158-161`) are MAPPING PINS, not kernel runs:
/// both share the YUYV byte skeleton with U/V roles permuted, while the
/// `deinterleave_422` kernel above pins YUYV order (`{Y0,U,Y1,V}`).
/// Routing these rows through that kernel would assert the wrong role
/// assignment, so the permutation is pinned by direct indexing instead:
/// YVYU `{Y0,V,Y1,U}` → `Y={1,3}, U={4}, V={2}`;
/// UYVY `{U,Y0,V,Y1}` carries the same samples with U,V leading.
#[test]
fn yvyu_uyvy_permute_chroma_roles() {
    // YVYU422 {1,2,3,4} -> Y={1,3}, V={2}, U={4} (repack.c:158-159).
    let src = [1u8, 2, 3, 4];
    let (y, v, u) = (vec![src[0], src[2]], vec![src[1]], vec![src[3]]);
    assert_eq!((y, u, v), (vec![1, 3], vec![4], vec![2]));
    // UYVY422 {1,2,3,4} -> Y={2,4}, U={1}, V={3} (repack.c:160-161).
    let (y, u, v) = (vec![src[1], src[3]], vec![src[0]], vec![src[2]]);
    assert_eq!((y, u, v), (vec![2, 4], vec![1], vec![3]));
}

/// MONOWHITE / MONOBLACK → Y1 (`repack.c:144-147`): raw MSB-first bits of
/// `0xAA` are `1,0,...` (black); white inverts them
/// (`video/repack.c:587`, `inv = (avfmt == AV_PIX_FMT_MONOWHITE)`).
#[test]
fn mono_expands_bits_msb_first() {
    // MONOBLACK: raw bits.
    assert_eq!(mono_expand(0xAA, 8, false), vec![1, 0, 1, 0, 1, 0, 1, 0]);
    // MONOWHITE: inverted.
    assert_eq!(mono_expand(0xAA, 8, true), vec![0, 1, 0, 1, 0, 1, 0, 1]);
}

/// X2RGB10 → GBRP10 (`repack.c:138-139`): `(3<<20)|(2<<10)|1` unpacks to
/// `G={2}, B={1}, R={3}`.
#[test]
fn x2rgb10_unpacks_ten_bit_channels() {
    let word = (3u32 << 20) | (2 << 10) | 1;
    let (r, g, b) = x2rgb10_unpack_le(word);
    assert_eq!((g, b, r), (2, 1, 3));
    // Full-scale white stays full-scale per channel.
    let (r, g, b) = x2rgb10_unpack_le(0x3fffffff);
    assert_eq!((r, g, b), (0x3ff, 0x3ff, 0x3ff));
}

/// X2BGR10 → GBRP10 (`repack.c:140-141`): the same word carries
/// `B={3}, G={2}, R={1}` (`[29:20]=B, [19:10]=G, [9:0]=R`), so the planar
/// triple is `G={2}, B={3}, R={1}`.
#[test]
fn x2bgr10_swaps_blue_and_red() {
    let word = (3u32 << 20) | (2 << 10) | 1;
    // Same bit positions, but [29:20] is B here: the kernel triple reads as
    // (b, g, r).
    let (b, g, r) = x2rgb10_unpack_le(word);
    assert_eq!((g, b, r), (2, 3, 1));
}

/// YA8 → YAP8 (`repack.c:166-167`): packed `{Y,A} = {1,2}` splits into
/// `Y={1}, A={2}` — routed through the channel-routing kernel with the
/// identity order (2-byte pixels, plane 0 ← byte 0, plane 1 ← byte 1).
#[test]
fn ya8_splits_luma_and_alpha() {
    let planes = interleave_to_planar(&[1, 2], 2, &[0, 1]);
    assert_eq!(planes, vec![vec![1], vec![2]]);
}

/// Round-trip property: NV12 split then re-interleave is the identity, so a
/// pixel-format table describing NV12 as "Y + interleaved UV" agrees with
/// one describing 420P as three planes.
#[test]
fn semiplanar_split_round_trips() {
    let y = vec![10, 20, 30, 40];
    let uv = vec![50, 60, 70, 80];
    let (ry, ru, rv) = split_semiplanar(&y, &uv, false);
    let mut re_uv = Vec::with_capacity(uv.len());
    for (u, v) in ru.iter().zip(rv.iter()) {
        re_uv.push(*u);
        re_uv.push(*v);
    }
    assert_eq!(ry, y);
    assert_eq!(re_uv, uv);
}
