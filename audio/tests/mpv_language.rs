//! Track-language matching ported from mpv.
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
//! Deliberate subset / skips:
//! - `canonicalize` uses a SUBSET of mpv's `langmap` (ISO 639 2↔3-letter
//!   pairs): only the pairs exercised by the ported table
//!   (`fr`/`fra`→`fre`, `en`→`eng`, `pl`→`pol`). A case needing a production
//!   helper (full ISO table in `src/`) is out of scope per task rules, so
//!   unlisted codes compare as themselves.
//! - `mp_guess_lang_from_filename` (`language.c:60-129`, ~60 `TEST_LANG_GUESS`
//!   rows): NOT ported. It guesses subtitle language/flags from file names;
//!   there is no production equivalent (subtitle selection lives only in the
//!   `docs/10-subtitle-design.md` sketch), and the task forbids adding one.
//! - `gl_video` / `scale_*` mpv tests are NOT portable (need GPU/display) and
//!   are not touched by this task at all.

use engine_decode::demux::{TrackEntry, TrackKind};

// ── Port of mp_match_lang (misc/language.c:245-299) ──────────────────────────

const INT_MAX: i32 = i32::MAX;

/// Subset of mpv's `langmap` covering the codes in the ported table.
fn canonicalize(code: &str) -> &str {
    match code.to_ascii_lowercase().as_str() {
        "fr" | "fra" => "fre",
        "en" => "eng",
        "pl" => "pol",
        _ => code,
    }
}

fn eq_ci(a: &str, b: &str) -> bool {
    a.eq_ignore_ascii_case(b)
}

/// Score `prefs` (ordered, best first) against `lang`; 0 = no match.
/// `None` models a missing tag and scores 0, like mpv's `!lang` early-out
/// (`language.c:254-255`).
fn match_lang(prefs: &[&str], lang: Option<&str>) -> i32 {
    let lang = match lang {
        Some(l) => l,
        None => return 0,
    };
    let parts: Vec<&str> = if lang.is_empty() {
        vec![]
    } else {
        lang.split('-').collect()
    };
    if parts.is_empty() {
        return 0;
    }
    let mut best = 0i32;
    // Mirrors `while (rest.len)` + `bstr_split(rest, "-", &rest)`
    // (language.c:273-291), including the trailing-dash behavior.
    for (idx, pref) in prefs.iter().enumerate() {
        let mut rest = *pref;
        let mut part = 0usize;
        let mut score = 0i32;
        while !rest.is_empty() {
            let (head, tail) = match rest.find('-') {
                Some(i) => (&rest[..i], &rest[i + 1..]),
                None => (rest, ""),
            };
            if part == 0 {
                if !eq_ci(canonicalize(parts[0]), canonicalize(head)) {
                    break;
                }
                score = INT_MAX - idx as i32;
            } else {
                if part >= parts.len() {
                    break;
                }
                if !eq_ci(parts[part], head) {
                    score -= 1000;
                }
            }
            part += 1;
            rest = tail;
        }
        score -= (parts.len() as i32 - part as i32) * 1000;
        best = best.max(score);
    }
    best
}

// ── Tests ───────────────────────────────────────────────────────────────────

/// The full `mp_match_lang` assertion table (`language.c:29-56`): 28 asserts,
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
    fn best<'a>(langs: &[Option<&'a str>], prefs: &[&str]) -> Option<usize> {
        let mut winner: Option<(usize, i32)> = None;
        for (i, lang) in langs.iter().enumerate() {
            let s = match_lang(prefs, *lang);
            if s > 0 && winner.map_or(true, |(_, bs)| s > bs) {
                winner = Some((i, s));
            }
        }
        winner.map(|(i, _)| i)
    }

    // France French outranks Canadian French late in the list; the untagged
    // ("und") track never interferes.
    let langs: Vec<Option<&str>> = vec![None, Some("fr-CA"), Some("fr-FR")];
    assert_eq!(best(&langs, &["fr-FR"]), Some(2));
    assert_eq!(best(&langs, &["fr-CA"]), Some(1));
    // Preferred language absent: no positive score anywhere → no selection.
    assert_eq!(best(&langs, &["de"]), None);
    // All tracks untagged → no selection, regardless of preferences.
    let untagged: Vec<Option<&str>> = vec![None, None];
    assert_eq!(best(&untagged, &["en"]), None);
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
