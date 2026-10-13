//! Port of mpv's `language` test (`../mpv/test/language.c:1-129`, verified 2026-10-11).
//!
//! Upstream registers the test as `test('language', language)` in
//! `../mpv/test/meson.build:121-122`. It covers `misc/language.c`
//! (`mp_match_lang` scoring + `mp_guess_lang_from_filename` parsing):
//!
//! * `mp_match_lang` table (`language.c:29-56`): 28 asserts, 27 unique —
//!   mpv repeats the `(["en", "fr-FR"], "fr-CA") → INT_MAX-1000-1` row
//!   (`:35` and `:38`); both are kept below with the duplicate marked.
//! * `TEST_LANG_GUESS` table (`:70-126`): 53 rows across `.` (`:70-93`),
//!   `[]` (`:95-105`), `()` (`:107-117`) styles plus flags-only rows
//!   (`:119-126`, empty tag with `hi`/`forced`/`default` combos).
//!
//! Verified counts (recounted from the file — the ledger §2 says "~60"
//! guess rows but the file holds **53** `TEST_LANG_GUESS` call rows plus
//! the `#define` at `:60`; the row lists below are authoritative).
//!
//! What this file does: exercises the production module
//! (`core/src/lang.rs`, full `langmap` + `mp_match_lang` + filename guess)
//! **through its public `engine_core::lang` API only** — no local
//! reimplementation. The case tables are sourced from the module's inline
//! tests (`match_lang_full_table`, `guess_from_filename_full_table`), which
//! are line-faithful to upstream; this file re-asserts them as an
//! integration boundary so the public contract is pinned independently of
//! the unit tests.
//!
//! Scoring constants (`INT_MAX`, `-1000` per unmatched/missing subtag):
//! our matcher adopts mpv's exact integer semantics
//! (`core/src/lang.rs::match_lang`), so exact-score asserts are valid here
//! — **no divergence**. `start: -1` in C ports to `start: None`; `""`
//! ports to `tag: None`; `NULL` filename ports to `None` (`:76`).
//!
//! CUT / divergences (each with a reason):
//!
//! * `mp_get_user_langs` (OS locale reads): no analog — platform I/O,
//!   out of scope for this pure-logic module (see `lang.rs` header).
//! * Subtitle autoload priority wiring (`player/external_files.c:129-168`):
//!   needs demux/filesystem context that does not exist yet; only the pure
//!   parser (`guess_from_filename`) is covered here.
//! * `talloc` context (`language.c:58`): owning `&str` borrows need no
//!   arena; upstream `abort()` becomes normal test failures with the case
//!   printed.

use engine_core::lang::{
    canonicalize_tag, guess_from_filename, match_lang, match_lang_best, normalize_tag, GuessFlags,
};

const INT_MAX: i32 = i32::MAX;
const HI: GuessFlags = GuessFlags::HEARING_IMPAIRED;
const FORCED: GuessFlags = GuessFlags::FORCED;
const DEFAULT: GuessFlags = GuessFlags::DEFAULT;
const NO_FLAGS: GuessFlags = GuessFlags::NONE;

/// Full `mp_match_lang` table (`language.c:29-56`): 28 rows incl. the
/// `:35`/`:38` duplicate, kept to stay line-faithful.
#[test]
fn match_lang_full_table() {
    let cases: &[(&[&str], Option<&str>, i32)] = &[
        (&["fr-CA", "fr-FR"], Some("fr-CA"), INT_MAX), // :29
        (&["fr-CA", "fr-FR"], Some("fra"), INT_MAX),   // :30
        (&["fr-CA", "fr-FR"], Some("fre"), INT_MAX),   // :31
        (&["fr-CA", "fr-FR"], Some("fr-FR"), INT_MAX - 1), // :32
        (&["fr-FR", "fr"], Some("fr-CA"), INT_MAX - 1000), // :33
        (&["fr", "fr-FR"], Some("fr-CA"), INT_MAX - 1000), // :34
        (&["en", "fr-FR"], Some("fr-CA"), INT_MAX - 1000 - 1), // :35
        (&["en", "fr-FR", "fr-CA"], Some("fr-CA"), INT_MAX - 2), // :36
        (&["fr-FR"], Some("fr-CA"), INT_MAX - 1000),   // :37
        // :38 duplicates :35 exactly; kept to stay line-faithful.
        (&["en", "fr-FR"], Some("fr-CA"), INT_MAX - 1000 - 1), // :38
        (&["eng"], Some("eng"), INT_MAX),                      // :39
        (&["en"], Some("eng"), INT_MAX),                       // :40
        (&["eng"], Some("en"), INT_MAX),                       // :41
        (&["en"], Some("en"), INT_MAX),                        // :42
        (&["pt-BR", "pt-PT", "pt"], Some("pt-PT"), INT_MAX - 1), // :43
        (&["pt-BR", "en-US", "pt"], Some("pt-PT"), INT_MAX - 1000), // :44
        (&["pl-PL"], Some("pol"), INT_MAX),                    // :45
        (&["pl-PL"], Some("eng"), 0),                          // :46
        (&["gsw-u-sd-chzh"], Some("gsw-u-sd-chzh"), INT_MAX),  // :47
        (&["gsw-u-sd"], Some("gsw-u-sd-chzh"), INT_MAX - 1000), // :48
        (&["gsw-u-sd-chzh"], Some("gsw-u"), INT_MAX),          // :49
        (&["ax"], Some("en"), 0),                              // :50
        (&["en"], Some("ax"), 0),                              // :51
        (&["ax"], Some("ax"), INT_MAX),                        // :52
        (&["ax"], Some(""), 0),                                // :53
        (&["ax"], None, 0),                                    // :54 (NULL)
        (&[""], Some("ax"), 0),                                // :55
        (&[], Some("ax"), 0),                                  // :56 (empty langs)
    ];
    assert_eq!(cases.len(), 28);
    for (prefs, lang, expected) in cases {
        assert_eq!(
            match_lang(prefs, *lang),
            *expected,
            "match_lang({prefs:?}, {lang:?})"
        );
    }
}

/// NULL/empty edges (`language.c:53-56`): missing tags, empty tags, empty
/// preference lists, and empty first subtags never match.
#[test]
fn null_and_empty_never_match() {
    assert_eq!(match_lang(&["ax"], None), 0);
    assert_eq!(match_lang(&["ax"], Some("")), 0);
    assert_eq!(match_lang(&[], Some("ax")), 0);
    assert_eq!(match_lang(&[""], Some("ax")), 0);
    assert_eq!(match_lang(&["en", "fr", "de"], None), 0);
}

/// Selection outcomes: untagged (absent/`"und"`) candidates score 0 and
/// never win; ties resolve to the lowest index.
#[test]
fn best_match_selects_tagged_tracks() {
    let langs: &[Option<&str>] = &[None, Some("fr-CA"), Some("fr-FR")];
    assert_eq!(match_lang_best(&["fr-FR"], langs), Some(2));
    assert_eq!(match_lang_best(&["fr-CA"], langs), Some(1));
    assert_eq!(match_lang_best(&["de"], langs), None);
    let untagged: &[Option<&str>] = &[None, None];
    assert_eq!(match_lang_best(&["en"], untagged), None);
    let tied: &[Option<&str>] = &[Some("en"), Some("en")];
    assert_eq!(match_lang_best(&["en"], tied), Some(0));
}

/// `normalize_tag` keeps the `TrackEntry` convention (`decode/src/demux.rs`):
/// absent, `"und"`, and `""` all normalize to `None`.
#[test]
fn normalize_tag_matches_track_entry_convention() {
    assert_eq!(normalize_tag(None), None);
    assert_eq!(normalize_tag(Some("und")), None);
    assert_eq!(normalize_tag(Some("")), None);
    assert_eq!(normalize_tag(Some("eng")), Some("eng"));
    // Exact match only, like the demuxer.
    assert_eq!(normalize_tag(Some("UND")), Some("UND"));
}

/// `canonicalize_tag` spot checks: codes exercised by the match table plus
/// one pair per table region. Already-canonical codes pass through.
#[test]
fn canonicalize_spot_checks() {
    let cases = &[
        ("fr", "fre"),
        ("fra", "fre"),
        ("en", "eng"),
        ("pl", "pol"),
        ("pt", "por"),
        ("bo", "tib"),
        ("bod", "tib"),
        ("cs", "cze"),
        ("ces", "cze"),
        ("cy", "wel"),
        ("cym", "wel"),
        ("de", "ger"),
        ("deu", "ger"),
        ("zh", "chi"),
        ("zho", "chi"),
    ];
    for (input, expected) in cases {
        assert_eq!(
            canonicalize_tag(input),
            *expected,
            "canonicalize({input:?})"
        );
    }
    assert_eq!(canonicalize_tag("FR"), "fre");
    assert_eq!(canonicalize_tag("fre"), "fre");
    assert_eq!(canonicalize_tag("eng"), "eng");
    assert_eq!(canonicalize_tag("ax"), "ax");
}

/// Full `TEST_LANG_GUESS` table (`language.c:70-126`): all 53 rows —
/// `.` style (`:70-93`), `[]` style (`:95-105`), `()` style (`:107-117`),
/// flags-only rows (`:119-126`). Skipped rows: none.
#[test]
fn guess_from_filename_full_table() {
    // (filename, expected tag, expected start, expected flags)
    let cases: &[(Option<&str>, Option<&str>, Option<usize>, GuessFlags)] = &[
        (Some("foo.en.srt"), Some("en"), Some(3), NO_FLAGS), // :70
        (Some("foo.eng.srt"), Some("eng"), Some(3), NO_FLAGS), // :71
        (Some("foo.e.srt"), None, None, NO_FLAGS),           // :72
        (Some("foo.engg.srt"), None, None, NO_FLAGS),        // :73
        (Some("foo.00.srt"), None, None, NO_FLAGS),          // :74
        (Some("foo.srt"), None, None, NO_FLAGS),             // :75
        (None, None, None, NO_FLAGS),                        // :76 (NULL)
        (Some("foo.en-US.srt"), Some("en-US"), Some(3), NO_FLAGS), // :78
        (Some("foo.en-US.hi.srt"), Some("en-US"), Some(3), HI), // :79
        (Some("foo.en-US.sdh.srt"), Some("en-US"), Some(3), HI), // :80
        (Some("foo.en-US.forced.srt"), Some("en-US"), Some(3), FORCED), // :81
        (
            Some("foo.en-US.forced.sdh.srt"),
            Some("en-US"),
            Some(3),
            HI | FORCED,
        ), // :82
        (
            Some("foo.en-US.sdh.forced.srt"),
            Some("en-US"),
            Some(3),
            HI | FORCED,
        ), // :83
        (
            Some("foo.en-US.default.srt"),
            Some("en-US"),
            Some(3),
            DEFAULT,
        ), // :84
        (
            Some("foo.en-US.default.sdh.srt"),
            Some("en-US"),
            Some(3),
            HI | DEFAULT,
        ), // :85
        (
            Some("foo.en-US.sdh.default.srt"),
            Some("en-US"),
            Some(3),
            HI | DEFAULT,
        ), // :86
        (
            Some("foo.en-simple.srt"),
            Some("en-simple"),
            Some(3),
            NO_FLAGS,
        ), // :87
        (Some("foo.sgn-FSL.srt"), Some("sgn-FSL"), Some(3), NO_FLAGS), // :88
        (
            Some("foo.gsw-u-sd-chzh.srt"),
            Some("gsw-u-sd-chzh"),
            Some(3),
            NO_FLAGS,
        ), // :89
        (Some("foo.en-.srt"), None, None, NO_FLAGS),         // :90
        (Some("foo.en-US-.srt"), None, None, NO_FLAGS),      // :91
        (Some("foo.en-aaaaaaaaa.srt"), None, None, NO_FLAGS), // :92
        (Some("foo.en-0.srt"), None, None, NO_FLAGS),        // :93
        (Some("foo[en].srt"), Some("en"), Some(3), NO_FLAGS), // :95
        (Some("foo[en-US].srt"), Some("en-US"), Some(3), NO_FLAGS), // :96
        (Some("foo[en-US][hi].srt"), Some("en-US"), Some(3), HI), // :97
        (Some("foo[en-US][sdh].srt"), Some("en-US"), Some(3), HI), // :98
        (
            Some("foo[en-US][forced].srt"),
            Some("en-US"),
            Some(3),
            FORCED,
        ), // :99
        (
            Some("foo[en-US][forced][sdh].srt"),
            Some("en-US"),
            Some(3),
            HI | FORCED,
        ), // :100
        (
            Some("foo[en-US][sdh][forced].srt"),
            Some("en-US"),
            Some(3),
            HI | FORCED,
        ), // :101
        (
            Some("foo[en-US][default].srt"),
            Some("en-US"),
            Some(3),
            DEFAULT,
        ), // :102
        (
            Some("foo[en-US][default][sdh].srt"),
            Some("en-US"),
            Some(3),
            HI | DEFAULT,
        ), // :103
        (
            Some("foo[en-US][sdh][default].srt"),
            Some("en-US"),
            Some(3),
            HI | DEFAULT,
        ), // :104
        (Some("foo[].srt"), None, None, NO_FLAGS),           // :105
        (Some("foo(en).srt"), Some("en"), Some(3), NO_FLAGS), // :107
        (Some("foo(en-US).srt"), Some("en-US"), Some(3), NO_FLAGS), // :108
        (Some("foo(en-US)(hi).srt"), Some("en-US"), Some(3), HI), // :109
        (Some("foo(en-US)(sdh).srt"), Some("en-US"), Some(3), HI), // :110
        (
            Some("foo(en-US)(forced).srt"),
            Some("en-US"),
            Some(3),
            FORCED,
        ), // :111
        (
            Some("foo(en-US)(forced)(sdh).srt"),
            Some("en-US"),
            Some(3),
            HI | FORCED,
        ), // :112
        (
            Some("foo(en-US)(sdh)(forced).srt"),
            Some("en-US"),
            Some(3),
            HI | FORCED,
        ), // :113
        (
            Some("foo(en-US)(default).srt"),
            Some("en-US"),
            Some(3),
            DEFAULT,
        ), // :114
        (
            Some("foo(en-US)(default)(sdh).srt"),
            Some("en-US"),
            Some(3),
            HI | DEFAULT,
        ), // :115
        (
            Some("foo(en-US)(sdh)(default).srt"),
            Some("en-US"),
            Some(3),
            HI | DEFAULT,
        ), // :116
        (Some("foo().srt"), None, None, NO_FLAGS),           // :117
        (Some("foo.hi.forced.srt"), None, None, HI | FORCED), // :119
        (Some("foo.forced.hi.srt"), None, None, HI | FORCED), // :120
        (Some("foo.hi.default.srt"), None, None, HI | DEFAULT), // :121
        (Some("foo.default.hi.srt"), None, None, HI | DEFAULT), // :122
        (Some("foo.default.forced.srt"), None, None, DEFAULT | FORCED), // :123
        (Some("foo.hi.srt"), None, None, HI),                // :124
        (Some("foo.forced.srt"), None, None, FORCED),        // :125
        (Some("foo.default.srt"), None, None, DEFAULT),      // :126
    ];
    assert_eq!(cases.len(), 53);
    for (filename, tag, start, flags) in cases {
        let guess = guess_from_filename(*filename);
        assert_eq!(guess.tag, *tag, "tag for {filename:?}");
        assert_eq!(guess.start, *start, "start for {filename:?}");
        assert_eq!(guess.flags, *flags, "flags for {filename:?}");
    }
}

/// Flag bit values mirror mpv's `enum track_flags`
/// (`common/common.h:116-123`) so a future FFI/subtitle layer can pass
/// them through unchanged.
#[test]
fn guess_flags_bit_values_match_mpv() {
    assert_eq!(GuessFlags::HEARING_IMPAIRED.bits(), 1 << 2);
    assert_eq!(GuessFlags::FORCED.bits(), 1 << 5);
    assert_eq!(GuessFlags::DEFAULT.bits(), 1 << 6);
    assert!((HI | FORCED).contains(HI));
    assert!((HI | FORCED).contains(FORCED));
    assert!(!(HI | FORCED).contains(DEFAULT));
    assert!(NO_FLAGS.is_empty());
}
