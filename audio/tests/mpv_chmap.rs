//! Channel-layout fallback selection ported from mpv.
//!
//! Source: `../mpv/test/chmap.c` (212 lines, verified), backed by
//! `../mpv/audio/chmap_sel.c:24-328` (replacement tables, `mp_chmap_is_better`,
//! `mp_chmap_sel_fallback`), `../mpv/audio/chmap.c:28-113` (speaker ids +
//! standard layout table), `../mpv/audio/chmap.h:29-73` (speaker-id enum,
//! `MP_NUM_CHANNELS = 64`), registered in `../mpv/test/meson.build:76-84`.
//!
//! Portable semantics: given a *requested* layout and the set of layouts a
//! device supports, which layout should be adopted? This is the math behind
//! our [`engine_audio::AudioBackend::init`] negotiation — a backend that
//! cannot do the requested channel count falls back and echoes the adopted
//! format. Our [`engine_audio::AudioFormat`] carries only a channel *count*,
//! so the port models mpv layouts as speaker sets, runs mpv's exact fallback
//! ordering, and ties the outcome back to adopted channel counts.
//!
//! Deliberate subset / skips:
//! - `test_av_channel_layout_to_mp_chmap` / `test_mp_chmap_to_av_channel_layout`
//!   (`chmap.c:35-150`): NOT ported. They iterate FFmpeg's
//!   `av_channel_layout_standard` table via libavutil; `engine-audio` has no
//!   `ffmpeg-sys-next` dependency, so there is nothing to round-trip against.
//!   The channel-count side (`mp_chmap_from_channels`, `chmap.c:104-113`) IS
//!   ported below (`default_layout_channel_counts`).
//! - `gl_video` / `scale_*` mpv tests are NOT portable (need GPU/display) and
//!   are not touched by this task at all.
//!
//! No production helper was needed: the whole model lives in this file (the
//! task forbids creating `src/` helpers; cases needing one would be skipped).

use engine_audio::{AudioFormat, SampleFormat};

// ── Speaker ids (mpv audio/chmap.h:32-64; spares 18-28 unnamed) ─────────────

const FL: u8 = 0;
const FR: u8 = 1;
const FC: u8 = 2;
const LFE: u8 = 3;
const BL: u8 = 4;
const BR: u8 = 5;
const FLC: u8 = 6;
const FRC: u8 = 7;
const BC: u8 = 8;
const SL: u8 = 9;
const SR: u8 = 10;
const TFL: u8 = 12;
const TFR: u8 = 14;
const TBL: u8 = 15;
const TBR: u8 = 17;
const DL: u8 = 29;
const DR: u8 = 30;
const SDL: u8 = 33;
const SDR: u8 = 34;
const NA: u8 = 64;

fn speaker_id(token: &str) -> u8 {
    match token {
        "fl" => FL,
        "fr" => FR,
        "fc" => FC,
        "lfe" => LFE,
        "bl" => BL,
        "br" => BR,
        "flc" => FLC,
        "frc" => FRC,
        "bc" => BC,
        "sl" => SL,
        "sr" => SR,
        "tfl" => TFL,
        "tfr" => TFR,
        "tbl" => TBL,
        "tbr" => TBR,
        "dl" => DL,
        "dr" => DR,
        "sdl" => SDL,
        "sdr" => SDR,
        "na" => NA,
        _ => panic!("unknown speaker token in test: {token}"),
    }
}

// ── ChMap (mpv struct mp_chmap subset) ───────────────────────────────────────

#[derive(Debug, Clone, PartialEq, Eq)]
struct ChMap {
    sp: Vec<u8>,
}

impl ChMap {
    fn parse(s: &str) -> ChMap {
        ChMap {
            sp: s.split('-').map(speaker_id).collect(),
        }
    }

    /// All-`NA` map with `n` channels (`mp_chmap_set_unknown`, chmap.c:231-240).
    fn unknown(n: usize) -> ChMap {
        ChMap { sp: vec![NA; n] }
    }

    /// Validity (`mp_chmap_is_valid`, chmap.c:125-136): non-empty, ids in
    /// range, no duplicated real speaker (`NA` may repeat).
    fn is_valid(&self) -> bool {
        if self.sp.is_empty() {
            return false;
        }
        let mut seen = [false; 65];
        for &s in &self.sp {
            if s as usize >= seen.len() || seen[s as usize] {
                return false;
            }
            if s != NA {
                seen[s as usize] = true;
            }
        }
        true
    }

    /// Unknown = all-`NA` and valid (`mp_chmap_is_unknown`, chmap.c:145-152).
    fn is_unknown(&self) -> bool {
        self.sp.iter().all(|&s| s == NA) && self.is_valid()
    }

    /// Speaker mask, `NA` ignored; unknown maps become `(1 << num) - 1`
    /// (`mp_chmap_to_lavc_unchecked`, chmap.c:248-264).
    fn mask(&self) -> u64 {
        if self.sp.len() > 64 {
            return 0;
        }
        if self.is_unknown() {
            return if self.sp.len() == 64 {
                u64::MAX
            } else {
                (1u64 << self.sp.len()) - 1
            };
        }
        let mut mask = 0u64;
        for &s in &self.sp {
            if s < 64 {
                mask |= 1u64 << s;
            }
        }
        mask
    }

    /// Speakers of `self` missing from `other` (`mp_chmap_diffn`, chmap.c:357-362).
    fn diffn(&self, other: &ChMap) -> u32 {
        ((self.mask() ^ other.mask()) & self.mask()).count_ones()
    }

    fn equals_reordered(&self, other: &ChMap) -> bool {
        let mut a = self.sp.clone();
        let mut b = other.sp.clone();
        a.sort_unstable();
        b.sort_unstable();
        a == b
    }

    fn remove_na(&self) -> ChMap {
        ChMap {
            sp: self.sp.iter().copied().filter(|&s| s != NA).collect(),
        }
    }

    /// Standard layout with `n` channels, else unknown
    /// (`mp_chmap_from_channels` + `default_layouts`, chmap.c:112-122 and
    /// chmap.c:217-224).
    fn from_channels(n: usize) -> ChMap {
        match n {
            1 => ChMap { sp: vec![FC] },
            2 => ChMap { sp: vec![FL, FR] },
            3 => ChMap {
                sp: vec![FL, FR, LFE],
            },
            4 => ChMap {
                sp: vec![FL, FR, FC, BC],
            },
            5 => ChMap {
                sp: vec![FL, FR, FC, BL, BR],
            },
            6 => ChMap {
                sp: vec![FL, FR, FC, LFE, BL, BR],
            },
            7 => ChMap {
                sp: vec![FL, FR, FC, LFE, BC, SL, SR],
            },
            8 => ChMap {
                sp: vec![FL, FR, FC, LFE, BL, BR, SL, SR],
            },
            _ => ChMap::unknown(n),
        }
    }
}

// ── Fallback selector (mpv audio/chmap_sel.c) ───────────────────────────────

/// `speaker_replacements` (chmap_sel.c:24-31): 5.1 <-> 5.1(side),
/// 7.1 <-> 7.1(rear-ext, SDL/SDR).
const REPLACEMENTS: [([u8; 2], [u8; 2]); 2] = [([SL, SR], [BL, BR]), ([SL, SR], [SDL, SDR])];

fn replace_speakers(map: &ChMap, from: &[u8], to: &[u8]) -> Option<ChMap> {
    if !map.is_valid() {
        return None;
    }
    let mut out = map.sp.clone();
    let mut replaced = false;
    for s in out.iter_mut() {
        for (i, &f) in from.iter().enumerate() {
            if *s == f {
                *s = to[i];
                replaced = true;
                break;
            }
        }
    }
    if !replaced {
        return None;
    }
    let cand = ChMap { sp: out };
    cand.is_valid().then_some(cand)
}

/// `mp_chmap_diffn_r` (chmap_sel.c:218-243): minimum `diffn` over the base map
/// plus one variant per replacement entry, plus the stereo-for-mono special
/// case. Per entry, mpv's `replace_speakers` (chmap_sel.c:35-60) tries
/// `list[1]→list[0]` first and takes it on any hit — the reverse direction
/// runs only when the first replaces nothing — so we mirror that priority
/// with `or_else` instead of minimizing over both directions.
fn diffn_r(a: &ChMap, b: &ChMap) -> u32 {
    let mut best = a.diffn(b);
    for (x, y) in &REPLACEMENTS {
        // list[0]=x, list[1]=y; dir 0 replaces y→x, dir 1 x→y (chmap_sel.c:41).
        let variant = replace_speakers(a, y, x).or_else(|| replace_speakers(a, x, y));
        if let Some(ar) = variant {
            best = best.min(ar.diffn(b));
        }
    }
    let mono = ChMap { sp: vec![FC] };
    let stereo = ChMap { sp: vec![FL, FR] };
    if *b == mono && *a == stereo {
        best = 0;
    }
    best
}

/// `preferred_remix` (chmap_sel.c:64-83): mono plays perfectly as stereo.
fn is_preferred_remix(src: &ChMap, dst: &ChMap) -> bool {
    let mono = ChMap { sp: vec![FC] };
    let stereo = ChMap { sp: vec![FL, FR] };
    src.remove_na().equals_reordered(&mono) && dst.remove_na().equals_reordered(&stereo)
}

/// `mp_chmap_is_better` (chmap_sel.c:248-305).
fn is_better(req: &ChMap, old: &ChMap, new: &ChMap) -> bool {
    if old.sp.is_empty() {
        return true;
    }
    if *req == *old {
        return false;
    }
    if *req == *new {
        return true;
    }
    let old_pref = is_preferred_remix(req, old);
    let new_pref = is_preferred_remix(req, new);
    if old_pref && !new_pref {
        return false;
    }
    if !old_pref && new_pref {
        return true;
    }
    let old_lost_r = diffn_r(req, old);
    let new_lost_r = diffn_r(req, new);
    if new_lost_r != old_lost_r {
        return new_lost_r < old_lost_r;
    }
    let old_p = old.remove_na();
    let new_p = new.remove_na();
    let perfect_r_new = new_lost_r == 0 && new_p.sp.len() <= old_p.sp.len();
    let perfect_r_old = old_lost_r == 0 && old_p.sp.len() <= new_p.sp.len();
    if perfect_r_new != perfect_r_old {
        return perfect_r_new;
    }
    let (old_lost, new_lost) = (req.diffn(old), req.diffn(new));
    if new_lost != old_lost {
        return new_lost < old_lost;
    }
    if new_p.sp.len() != old_p.sp.len() {
        return new_p.sp.len() < old_p.sp.len();
    }
    new.sp.len() < old.sp.len()
}

#[derive(Default)]
struct Selector {
    maps: Vec<ChMap>,
}

impl Selector {
    /// `mp_chmap_sel_add_map` validity gate (chmap_sel.c:99-113): invalid
    /// maps are refused. Returns whether the set grew (mirrors the
    /// `num_chmaps > count` assertion in `test_sel`, chmap.c:25).
    fn add_map(&mut self, map: ChMap) -> bool {
        if !map.is_valid() {
            return false;
        }
        self.maps.push(map);
        true
    }

    /// `mp_chmap_sel_fallback` (chmap_sel.c:308-328): unknown candidates are
    /// skipped; `None` when nothing is selectable.
    fn fallback(&self, req: &ChMap) -> Option<ChMap> {
        let mut best = ChMap { sp: vec![] };
        for e in &self.maps {
            if e.is_unknown() {
                continue;
            }
            if is_better(req, &best, e) {
                best = e.clone();
            }
        }
        (!best.sp.is_empty()).then_some(best)
    }
}

fn select(input: &str, layouts: &[&str]) -> Option<ChMap> {
    let mut s = Selector::default();
    for l in layouts {
        assert!(s.add_map(ChMap::parse(l)), "test layout must be valid: {l}");
    }
    s.fallback(&ChMap::parse(input))
}

// ── Tests ───────────────────────────────────────────────────────────────────

/// Every `test_sel` row of `chmap.c:158-197` (order-sensitive: several rows
/// pin down order-independence by listing candidates both ways).
#[test]
fn fallback_selection_table() {
    let cases: &[(&str, &str, &[&str])] = &[
        ("5.1", "7.1", &["7.1"]),
        ("7.1", "5.1", &["5.1"]),
        ("7.1(wide-side)", "7.1", &["7.1"]),
        ("7.1(wide-side)", "5.1(side)", &["7.1", "5.1(side)"]),
        ("3.1", "5.1", &["7.1", "5.1", "2.1", "stereo", "mono"]),
        ("5.1", "7.1(rear)", &["7.1(rear)"]),
        ("5.1(side)", "5.1", &["5.1", "7.1"]),
        ("5.1", "7.1(alsa)", &["7.1(alsa)"]),
        ("mono", "stereo", &["stereo", "5.1"]),
        ("stereo", "stereo", &["stereo", "5.1"]),
        ("5.1(side)", "7.1(rear)", &["stereo", "7.1(rear)"]),
        (
            "7.1",
            "fl-fr-lfe-fc-bl-br-flc-frc",
            &["fl-fr-lfe-fc-bl-br-flc-frc", "3.0(back)"],
        ),
        ("quad", "quad(side)", &["quad(side)", "stereo"]),
        ("quad", "quad(side)", &["quad(side)", "7.0"]),
        ("quad", "quad(side)", &["7.0", "quad(side)"]),
        ("quad", "7.1(wide-side)", &["7.1(wide-side)", "stereo"]),
        ("quad", "7.1(wide-side)", &["stereo", "7.1(wide-side)"]),
        ("quad", "fl-fr-sl-sr", &["fl-fr-fc-bl-br", "fl-fr-sl-sr"]),
        (
            "quad",
            "fl-fr-bl-br-na-na-na-na",
            &["fl-fr-bl-br-na-na-na-na", "quad(side)", "stereo"],
        ),
        (
            "quad",
            "fl-fr-bl-br-na-na-na-na",
            &["stereo", "quad(side)", "fl-fr-bl-br-na-na-na-na"],
        ),
        (
            "fl-fr-fc-lfe-sl-sr",
            "fl-fr-lfe-fc-bl-br-na-na",
            &["fl-fr-lfe-fc-bl-br-na-na", "fl-fr-lfe-fc-bl-br-sdl-sdr"],
        ),
        (
            "fl-fr-fc-lfe-sl-sr",
            "fl-fr-lfe-fc-bl-br-na-na",
            &["fl-fr-lfe-fc-bl-br-sdl-sdr", "fl-fr-lfe-fc-bl-br-na-na"],
        ),
        (
            "na-fl-fr",
            "na-fl-fr",
            &[
                "na-fl-fr-na",
                "fl-na-fr",
                "na-fl-fr",
                "fl-fr-na-na",
                "na-na-fl-fr",
            ],
        ),
    ];
    // Named-layout lookup shared with the tie-in test below.
    fn layout(name: &str) -> &str {
        match name {
            "mono" => "fc",
            "stereo" => "fl-fr",
            "2.1" => "fl-fr-lfe",
            "3.0(back)" => "fl-fr-bc",
            "3.1" => "fl-fr-fc-lfe",
            "quad" => "fl-fr-bl-br",
            "quad(side)" => "fl-fr-sl-sr",
            "5.1" => "fl-fr-fc-lfe-bl-br",
            "5.1(alsa)" => "fl-fr-bl-br-fc-lfe",
            "5.1(side)" => "fl-fr-fc-lfe-sl-sr",
            "6.1(back)" => "fl-fr-fc-lfe-bl-br-bc",
            "7.0" => "fl-fr-fc-bl-br-sl-sr",
            "7.1" => "fl-fr-fc-lfe-bl-br-sl-sr",
            "7.1(alsa)" => "fl-fr-bl-br-fc-lfe-sl-sr",
            "7.1(wide-side)" => "fl-fr-fc-lfe-flc-frc-sl-sr",
            "7.1(rear)" => "fl-fr-fc-lfe-bl-br-sdl-sdr",
            _ => name, // already an explicit speaker list
        }
    }
    for (input, expected, candidates) in cases {
        let cand: Vec<&str> = candidates.iter().map(|c| layout(c)).collect();
        assert_eq!(
            select(layout(input), &cand),
            Some(ChMap::parse(layout(expected))),
            "fallback for {input} from {candidates:?}"
        );
    }
}

/// `mp_chmap_diffn` asymmetry (`chmap.c:199-206`): speakers of `a` missing
/// from `b`; 3.1 ⊆ 6.1(back) but not vice versa.
#[test]
fn diffn_counts_missing_speakers_asymmetrically() {
    let a = ChMap::parse("fl-fr-fc-lfe"); // 3.1
    let b = ChMap::parse("fl-fr-lfe"); // 2.1
    assert_eq!(a.diffn(&b), 1); // fc missing
    let c = ChMap::parse("fl-fr-fc-lfe-bl-br-bc"); // 6.1(back)
    assert_eq!(a.diffn(&c), 0); // every 3.1 speaker is in 6.1(back)
    assert_eq!(c.diffn(&a), 3); // bl, br, bc missing
}

/// Unknown device layouts are never selected and the request is left
/// untouched (`chmap.c:172-178`).
#[test]
fn unknown_candidate_is_rejected_and_request_survives() {
    let mut s = Selector::default();
    assert!(s.add_map(ChMap::unknown(2)));
    let req = ChMap::parse("fl-fr-fc-lfe-bl-br"); // 5.1
    let before = req.clone();
    assert_eq!(s.fallback(&req), None);
    assert_eq!(req, before, "failed fallback must not rewrite the request");
}

/// `test_sel`'s `num_chmaps > count` gate: invalid maps (empty, duplicated
/// speakers) are refused (`mp_chmap_sel_add_map` + `is_valid`).
#[test]
fn invalid_maps_are_refused() {
    let mut s = Selector::default();
    assert!(!s.add_map(ChMap { sp: vec![] }));
    assert!(!s.add_map(ChMap::parse("fl-fl"))); // duplicate speaker
    assert!(s.add_map(ChMap::parse("fl-fr")));
    assert_eq!(s.maps.len(), 1);
}

/// Default layout for a bare channel count (`mp_chmap_from_channels`,
/// `chmap.c:104-124`): the count-only negotiation our [`AudioFormat`]
/// performs. 1-8ch map to the standard layouts; anything else is unknown.
#[test]
fn default_layout_channel_counts() {
    for n in 1..=8usize {
        let m = ChMap::from_channels(n);
        assert!(!m.is_unknown(), "{n}ch must have a standard layout");
        assert_eq!(m.sp.len(), n);
    }
    // 0ch is empty/invalid in mpv too (is_valid requires num > 0);
    // anything above 8ch is unknown (chmap.c:217-224, 231-240).
    assert!(!ChMap::from_channels(0).is_valid());
    for n in [9usize, 16, 64] {
        assert!(
            ChMap::from_channels(n).is_unknown(),
            "{n}ch has no standard layout"
        );
    }
    // Spot-check the canonical defaults (default_layouts, chmap.c:112-122).
    assert_eq!(ChMap::from_channels(1), ChMap::parse("fc"));
    assert_eq!(ChMap::from_channels(2), ChMap::parse("fl-fr"));
    assert_eq!(ChMap::from_channels(6), ChMap::parse("fl-fr-fc-lfe-bl-br"));
    assert_eq!(
        ChMap::from_channels(8),
        ChMap::parse("fl-fr-fc-lfe-bl-br-sl-sr")
    );
}

/// Tie-in to our negotiation types: a 4-channel request against device
/// layouts {8, 6, 3, 2, 1}ch adopts 6ch (`chmap.c:162` picks 5.1 for 3.1),
/// and the adopted [`AudioFormat`] echoes that count — the
/// `AudioBackend::init` fallback contract.
#[test]
fn fallback_drives_adopted_channel_count() {
    let mut s = Selector::default();
    for l in [
        "fl-fr-fc-lfe-bl-br-sl-sr",
        "fl-fr-fc-lfe-bl-br",
        "fl-fr-lfe",
        "fl-fr",
        "fc",
    ] {
        assert!(s.add_map(ChMap::parse(l)));
    }
    let adopted = s.fallback(&ChMap::parse("fl-fr-fc-lfe")).unwrap();
    assert_eq!(adopted.sp.len(), 6);
    let fmt = AudioFormat {
        sample_rate: 48_000,
        channels: adopted.sp.len() as u32,
        format: SampleFormat::Float,
    };
    assert_eq!(fmt.channels, 6);
    assert_eq!(fmt.bytes_per_frame(), 6 * 4);
}
