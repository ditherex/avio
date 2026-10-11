//! Track-language matching ported from mpv, via the canonical implementation.
//!
//! Source: `../mpv/test/language.c:27-56` (`mp_match_lang` table, verified),
//! backed by `../mpv/misc/language.c:245-299` (`canonicalize` + `mp_match_lang`)
//! and `../mpv/misc/language.h:29-32`, registered in
//! `../mpv/test/meson.build:121-122`.
//!
//! Portable semantics: score a list of preferred languages against a track's
//! language tag. Higher is better, 0 is no match. The score feeds track
//! selection together with our [`engine_decode::demux::TrackEntry::language`]
//! (`Option<String>`): `None` — absent tag or `"und"`, which mpv drops as "no
//! language" (`demux_lavf.c:885-887`, mirrored in `decode/src/demux.rs:153-155`
//! and `stream_language` at `decode/src/demux.rs:168-188`) — never matches and
//! therefore never wins selection.
//!
//! This file carries NO local matcher: it imports [`match_lang`] and
//! [`match_lang_best`] from the canonical `engine_core::lang` module
//! (full `langmap` + `mp_match_lang` port, `core/src/lang.rs`), which the
//! `core/tests/mpv_ports_language.rs` integration file pins row-for-row.
//! An earlier revision of this file carried a local subset duplicate
//! (3-code `canonicalize` + local `match_lang`); that duplicate is deleted —
//! every case below runs against the canonical implementation.
//!
//! Deliberate subset / skips:
//! - The `mp_match_lang` table below ports 27 of upstream's 28 asserts: mpv
//!   repeats the `(["en", "fr-FR"], "fr-CA") → INT_MAX-1000-1` row
//!   (`language.c:35` and `:38`) with identical inputs; it is asserted once
//!   here. The canonical `core/tests/mpv_ports_language.rs` keeps both rows
//!   with the duplicate marked.
//! - `mp_guess_lang_from_filename` (`language.c:301-386`, 53
//!   `TEST_LANG_GUESS` rows): NOT covered here — covered by the canonical
//!   module (`engine_core::lang::guess_from_filename`) and its
//!   `core/tests/mpv_ports_language.rs` table. Subtitle selection still lives
//!   only in the `docs/10-subtitle-design.md` sketch.
//! - `gl_video` / `scale_*` mpv tests are NOT portable (need GPU/display) and
//!   are not touched by this task at all.

use engine_core::lang::{match_lang, match_lang_best};
use engine_decode::demux::{TrackEntry, TrackKind};

const INT_MAX: i32 = i32::MAX;

// ── Tests ───────────────────────────────────────────────────────────────────

/// The `mp_match_lang` assertion table (`language.c:29-56`): 28 asserts,
/// 27 unique — mpv repeats the `(["en", "fr-FR"], "fr-CA") → INT_MAX-1000-1`
/// row (`language.c:35` and `:38`), ported once since the inputs are identical.
#[test]
fn match_lang_table() {
    let cases: &[(&[&str], Option<&str>, i32)] = &[
        (&["fr-CA", "fr-FR"], Some("fr-CA"), INT_MAX),
        (&["fr-CA", "fr-FR"], Some("fra"), INT_MAX),
        (&["fr-CA", "fr-FR"], Some("fre"), INT_MAX),
        (&["fr-CA", "fr-FR"], Some("fr-FR"), INT_MAX - 1),
        (&["fr-FR", "fr"], Some("fr-CA"), INT_MAX - 1000),
        (&["fr", "fr-FR"], Some("fr-CA"), INT_MAX - 1000),
        (&["en", "fr-FR"], Some("fr-CA"), INT_MAX - 1000 - 1),
        (&["en", "fr-FR", "fr-CA"], Some("fr-CA"), INT_MAX - 2),
        (&["fr-FR"], Some("fr-CA"), INT_MAX - 1000),
        (&["eng"], Some("eng"), INT_MAX),
        (&["en"], Some("eng"), INT_MAX),
        (&["eng"], Some("en"), INT_MAX),
        (&["en"], Some("en"), INT_MAX),
        (&["pt-BR", "pt-PT", "pt"], Some("pt-PT"), INT_MAX - 1),
        (&["pt-BR", "en-US", "pt"], Some("pt-PT"), INT_MAX - 1000),
        (&["pl-PL"], Some("pol"), INT_MAX),
        (&["pl-PL"], Some("eng"), 0),
        (&["gsw-u-sd-chzh"], Some("gsw-u-sd-chzh"), INT_MAX),
        (&["gsw-u-sd"], Some("gsw-u-sd-chzh"), INT_MAX - 1000),
        (&["gsw-u-sd-chzh"], Some("gsw-u"), INT_MAX),
        (&["ax"], Some("en"), 0),
        (&["en"], Some("ax"), 0),
        (&["ax"], Some("ax"), INT_MAX),
        (&["ax"], Some(""), 0),
        (&["ax"], None, 0),
        (&[""], Some("ax"), 0),
        (&[], Some("ax"), 0),
    ];
    for (prefs, lang, expected) in cases {
        assert_eq!(
            match_lang(prefs, *lang),
            *expected,
            "match_lang({prefs:?}, {lang:?})"
        );
    }
}

/// Null / empty edges (`language.c:53-56`): missing tags, empty tags, empty
/// preference lists, and empty first subtags never match.
#[test]
fn null_and_empty_never_match() {
    assert_eq!(match_lang(&["ax"], None), 0);
    assert_eq!(match_lang(&["ax"], Some("")), 0);
    assert_eq!(match_lang(&[], Some("ax")), 0);
    assert_eq!(match_lang(&[""], Some("ax")), 0);
    // A track with no language (absent or "und" tag) scores 0 against
    // everything, so it can never outrank a real match.
    assert_eq!(match_lang(&["en", "fr", "de"], None), 0);
}

/// `TrackEntry::language` composition (`decode/src/demux.rs:153-155`):
/// `None` (absent or `"und"`) participates in selection with score 0, so the
/// best-scoring *tagged* track wins and an all-untagged list selects nothing.
#[test]
fn untagged_tracks_lose_selection() {
    // France French outranks Canadian French late in the list; the untagged
    // ("und") track never interferes.
    let langs: Vec<Option<&str>> = vec![None, Some("fr-CA"), Some("fr-FR")];
    assert_eq!(match_lang_best(&["fr-FR"], &langs), Some(2));
    assert_eq!(match_lang_best(&["fr-CA"], &langs), Some(1));
    // Preferred language absent: no positive score anywhere → no selection.
    assert_eq!(match_lang_best(&["de"], &langs), None);
    // All tracks untagged → no selection, regardless of preferences.
    let untagged: Vec<Option<&str>> = vec![None, None];
    assert_eq!(match_lang_best(&["en"], &untagged), None);
}

/// The `TrackEntry::language` field this composes with really is
/// `Option<String>`: an `"und"` tag must surface as `None`
/// (`decode/src/demux.rs:153-155`, `stream_language` at `:168-188`).
#[test]
fn track_entry_language_is_optional() {
    // Mirrors the `stream_language` contract without a live demuxer: the
    // demuxer maps a missing tag or "und" to None, everything else to Some.
    fn tag_to_language(tag: Option<&str>) -> Option<String> {
        match tag {
            Some(lang) if lang != "und" => Some(lang.to_owned()),
            _ => None,
        }
    }
    assert_eq!(tag_to_language(None), None);
    assert_eq!(tag_to_language(Some("und")), None);
    assert_eq!(tag_to_language(Some("eng")), Some("eng".to_owned()));

    let track = TrackEntry {
        index: 0,
        kind: TrackKind::Audio,
        codec_name: Some("aac".to_owned()),
        language: tag_to_language(Some("und")),
    };
    assert_eq!(track.language, None);
    assert_eq!(match_lang(&["eng"], track.language.as_deref()), 0);
}
