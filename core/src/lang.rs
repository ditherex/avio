//! BCP 47 language-tag helpers ported from mpv (`misc/language.c`).
//!
//! Source (all line numbers verified against `../mpv`):
//! - Canonicalization table: `misc/language.c:33-237` (`langmap`, 204 entries)
//! - Lookup: `misc/language.c:239-250` (`lang_compare` + `canonicalize`)
//! - Scoring: `misc/language.c:252-299` (`mp_match_lang`)
//! - Filename guess: `misc/language.c:301-386` (`mp_guess_lang_from_filename`)
//! - Assertion tables: `test/language.c:29-56` (`mp_match_lang`, 28 asserts)
//!   and `test/language.c:70-126` (`TEST_LANG_GUESS`, 53 rows)
//! - Flag values: `common/common.h:116-123` (`enum track_flags`)
//! - Helpers: `misc/bstr.c:87-142` (`bstrcspn`, `bstr_strip`, `bstr_split`),
//!   `misc/bstr.h:226-236` (`bstr_cut`), `misc/path_utils.c:92-118`
//!   (`split_ext`, `mp_strip_ext`), `misc/ctype.h:8-13` (`mp_isspace`,
//!   `mp_isalpha`), `misc/bstr.c:47-62` (`bstrcasecmp`)
//!
//! This module is pure logic: no threads, no I/O, no new dependencies.
//! It composes with the `"und"`/absent → [`None`] convention already used by
//! `engine_decode::demux::TrackEntry::language`
//! (`decode/src/demux.rs:153-155`, mirroring `demux_lavf.c:885-887`) and by
//! [`crate::node::TrackInfo::lang`] (`core/src/node.rs:412-413`).
//!
//! # Deliberately NOT ported (out of scope, with reasons)
//!
//! - `mp_get_user_langs` (`misc/language.h:28`, implemented per-OS in
//!   `osdep/language-posix.c:25`, `osdep/language-mac.c:25`,
//!   `osdep/language-win.c:37`): reads the OS locale environment. That is
//!   I/O / platform integration, forbidden in this pure-logic module. A
//!   future FFI/preferences layer can supply the `prefs` argument instead.
//! - Subtitle autoload priority wiring (`player/external_files.c:129-168`):
//!   consumes the guess (`mp_guess_lang_from_filename` at `:142`) together
//!   with the media filename, fuzz levels, and user `langs` to rank external
//!   files. That needs demux/filesystem context which does not exist yet
//!   (subtitle selection lives only in the `docs/10-subtitle-design.md`
//!   sketch). [`guess_from_filename`] ports the pure parser; the ranking is
//!   skipped until that context exists.
//! - Directory-prefix handling: the mpv call site passes bare directory-entry
//!   names (`external_files.c:142`, `dename` from `readdir`), so
//!   [`guess_from_filename`] likewise takes a file name, not a path. Path
//!   joining (`mp_path_join_bstr`, `external_files.c:173`) is not ported.
//!
//! # `TEST_LANG_GUESS` port coverage
//!
//! All 53 rows of `test/language.c:70-126` are ported (zero per-row skips:
//! every row exercises only the pure parser). The `NULL`-filename row
//! (`test/language.c:76`) is expressed as [`None`]. Per-category notes for
//! rows that look skippable but are not:
//! - Flags-only rows (`:119-126`, empty tag with flags set): portable — the
//!   parser accumulates flags even when no tag survives, and [`LangGuess`]
//!   carries them.
//! - Bracket/paren rows (`:95-117`): portable — the delimiter state machine
//!   (`language.c:318-327`) is pure string logic, ported exactly.
//! - Over-long/invalid rows (`:90-93`, `:105`, `:117`): portable — the
//!   length guards (`language.c:365-366`, `:378-380`) are ported exactly.

/// Full `langmap` from `misc/language.c:33-237`: (match, canonical) pairs.
///
/// Order is mpv's own (ascending by match code, as required by its `bsearch`
/// in `language.c:247`); [`canonicalize_tag`] relies on that order for
/// `binary_search`. All codes are lowercase ASCII, so byte comparison equals
/// mpv's case-insensitive `bstrcasecmp` on this table.
const LANGMAP: &[(&str, &str)] = &[
    ("aa", "aar"),
    ("ab", "abk"),
    ("ae", "ave"),
    ("af", "afr"),
    ("ak", "aka"),
    ("am", "amh"),
    ("an", "arg"),
    ("ar", "ara"),
    ("as", "asm"),
    ("av", "ava"),
    ("ay", "aym"),
    ("az", "aze"),
    ("ba", "bak"),
    ("be", "bel"),
    ("bg", "bul"),
    ("bh", "bih"),
    ("bi", "bis"),
    ("bm", "bam"),
    ("bn", "ben"),
    ("bo", "tib"),
    ("bod", "tib"),
    ("br", "bre"),
    ("bs", "bos"),
    ("ca", "cat"),
    ("ce", "che"),
    ("ces", "cze"),
    ("ch", "cha"),
    ("co", "cos"),
    ("cr", "cre"),
    ("cs", "cze"),
    ("cu", "chu"),
    ("cv", "chv"),
    ("cy", "wel"),
    ("cym", "wel"),
    ("da", "dan"),
    ("de", "ger"),
    ("deu", "ger"),
    ("dv", "div"),
    ("dz", "dzo"),
    ("ee", "ewe"),
    ("el", "gre"),
    ("ell", "gre"),
    ("en", "eng"),
    ("eo", "epo"),
    ("es", "spa"),
    ("et", "est"),
    ("eu", "baq"),
    ("eus", "baq"),
    ("fa", "per"),
    ("fas", "per"),
    ("ff", "ful"),
    ("fi", "fin"),
    ("fj", "fij"),
    ("fo", "fao"),
    ("fr", "fre"),
    ("fra", "fre"),
    ("fy", "fry"),
    ("ga", "gle"),
    ("gd", "gla"),
    ("gl", "glg"),
    ("gn", "grn"),
    ("gu", "guj"),
    ("gv", "glv"),
    ("ha", "hau"),
    ("he", "heb"),
    ("hi", "hin"),
    ("ho", "hmo"),
    ("hr", "hrv"),
    ("ht", "hat"),
    ("hu", "hun"),
    ("hy", "arm"),
    ("hye", "arm"),
    ("hz", "her"),
    ("ia", "ina"),
    ("id", "ind"),
    ("ie", "ile"),
    ("ig", "ibo"),
    ("ii", "iii"),
    ("ik", "ipk"),
    ("io", "ido"),
    ("is", "ice"),
    ("isl", "ice"),
    ("it", "ita"),
    ("iu", "iku"),
    ("ja", "jpn"),
    ("jv", "jav"),
    ("ka", "geo"),
    ("kat", "geo"),
    ("kg", "kon"),
    ("ki", "kik"),
    ("kj", "kua"),
    ("kk", "kaz"),
    ("kl", "kal"),
    ("km", "khm"),
    ("kn", "kan"),
    ("ko", "kor"),
    ("kr", "kau"),
    ("ks", "kas"),
    ("ku", "kur"),
    ("kv", "kom"),
    ("kw", "cor"),
    ("ky", "kir"),
    ("la", "lat"),
    ("lb", "ltz"),
    ("lg", "lug"),
    ("li", "lim"),
    ("ln", "lin"),
    ("lo", "lao"),
    ("lt", "lit"),
    ("lu", "lub"),
    ("lv", "lav"),
    ("mg", "mlg"),
    ("mh", "mah"),
    ("mi", "mao"),
    ("mk", "mac"),
    ("mkd", "mac"),
    ("ml", "mal"),
    ("mn", "mon"),
    ("mr", "mar"),
    ("mri", "mao"),
    ("ms", "may"),
    ("msa", "may"),
    ("mt", "mlt"),
    ("my", "bur"),
    ("mya", "bur"),
    ("na", "nau"),
    ("nb", "nob"),
    ("nd", "nde"),
    ("ne", "nep"),
    ("ng", "ndo"),
    ("nl", "dut"),
    ("nld", "dut"),
    ("nn", "nno"),
    ("no", "nor"),
    ("nr", "nbl"),
    ("nv", "nav"),
    ("ny", "nya"),
    ("oc", "oci"),
    ("oj", "oji"),
    ("om", "orm"),
    ("or", "ori"),
    ("os", "oss"),
    ("pa", "pan"),
    ("pi", "pli"),
    ("pl", "pol"),
    ("ps", "pus"),
    ("pt", "por"),
    ("qu", "que"),
    ("rm", "roh"),
    ("rn", "run"),
    ("ro", "rum"),
    ("ron", "rum"),
    ("ru", "rus"),
    ("rw", "kin"),
    ("sa", "san"),
    ("sc", "srd"),
    ("sd", "snd"),
    ("se", "sme"),
    ("sg", "sag"),
    ("si", "sin"),
    ("sk", "slo"),
    ("sl", "slv"),
    ("slk", "slo"),
    ("sm", "smo"),
    ("sn", "sna"),
    ("so", "som"),
    ("sq", "alb"),
    ("sqi", "alb"),
    ("sr", "srp"),
    ("ss", "ssw"),
    ("st", "sot"),
    ("su", "sun"),
    ("sv", "swe"),
    ("sw", "swa"),
    ("ta", "tam"),
    ("te", "tel"),
    ("tg", "tgk"),
    ("th", "tha"),
    ("ti", "tir"),
    ("tk", "tuk"),
    ("tl", "tgl"),
    ("tn", "tsn"),
    ("to", "ton"),
    ("tr", "tur"),
    ("ts", "tso"),
    ("tt", "tat"),
    ("tw", "twi"),
    ("ty", "tah"),
    ("ug", "uig"),
    ("uk", "ukr"),
    ("ur", "urd"),
    ("uz", "uzb"),
    ("ve", "ven"),
    ("vi", "vie"),
    ("vo", "vol"),
    ("wa", "wln"),
    ("wo", "wol"),
    ("xh", "xho"),
    ("yi", "yid"),
    ("yo", "yor"),
    ("za", "zha"),
    ("zh", "chi"),
    ("zho", "chi"),
    ("zu", "zul"),
];

/// Map an ISO 639 code to mpv's canonical (terminological) form.
///
/// Ports `canonicalize` (`misc/language.c:245-250`): case-insensitive lookup
/// in [`LANGMAP`]; unknown codes (including already-canonical codes such as
/// `"fre"`, and anything longer than 3 bytes) are returned unchanged.
///
/// The returned reference borrows either the input or static table data.
pub fn canonicalize_tag(tag: &str) -> &str {
    if tag.len() > 3 {
        return tag;
    }
    let mut buf = [0u8; 3];
    for (i, b) in tag.bytes().enumerate() {
        buf[i] = b.to_ascii_lowercase();
    }
    let key = &buf[..tag.len()];
    match LANGMAP.binary_search_by(|probe| probe.0.as_bytes().cmp(key)) {
        Ok(idx) => LANGMAP[idx].1,
        Err(_) => tag,
    }
}

/// Normalize a raw `language` container tag to the `TrackEntry` convention.
///
/// [`None`] (absent tag), `Some("und")` (mpv drops it as "no language",
/// `demux_lavf.c:885-887`, mirrored in `decode/src/demux.rs:186-189`), and
/// `Some("")` all normalize to [`None`]; anything else passes through.
///
/// The `"und"` comparison is exact (case-sensitive), matching the demuxer.
/// Mapping `""` to [`None`] is a strict extension of the demuxer (which never
/// produces `""` from `av_dict_get`): it keeps [`match_lang`] total over
/// tag-shaped inputs.
pub fn normalize_tag(tag: Option<&str>) -> Option<&str> {
    match tag {
        None | Some("") | Some("und") => None,
        Some(lang) => Some(lang),
    }
}

/// Split a language tag on `'-'`, mirroring `bstr_split(rest, "-", &rest)`
/// (`misc/bstr.c:130-142`) as used by `mp_match_lang`.
///
/// Leading and repeated separators collapse (the splitter skips them before
/// each segment); a trailing separator yields one final empty segment.
/// `""` yields zero segments. All split indices are ASCII `'-'` positions,
/// so slicing is always on UTF-8 boundaries.
fn split_tag(tag: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut rest = tag;
    while !rest.is_empty() {
        let stripped = rest.trim_start_matches('-');
        let end = stripped.find('-').unwrap_or(stripped.len());
        parts.push(&stripped[..end]);
        rest = &stripped[end..];
    }
    parts
}

fn eq_ci(a: &str, b: &str) -> bool {
    a.eq_ignore_ascii_case(b)
}

/// Score an ordered preference list against one track language tag.
///
/// Ports `mp_match_lang` (`misc/language.c:252-299`) with exact integer
/// semantics: higher is better, `0` is no match. The first subtag compares
/// canonically (via [`canonicalize_tag`]); later subtags compare
/// case-insensitively without canonicalization (`language.c:277`,
/// `:287`). Each unmatched/missing subtag costs 1000; earlier preferences
/// win ties through `i32::MAX - index` (`language.c:279`).
///
/// - `lang == None` ports the `!lang` early-out (`language.c:254-255`).
/// - `Some("")` ports the empty-split path (`lang_parts_n == 0`,
///   `language.c:266-268`): always `0`.
/// - An empty `prefs` slice ports a `NULL`/empty `langs` list
///   (`test/language.c:56`): always `0`.
/// - Callers must keep `prefs.len() <= i32::MAX` (as in C, where the index
///   is an `int`); realistically always true.
pub fn match_lang(prefs: &[&str], lang: Option<&str>) -> i32 {
    let lang = match lang {
        Some(l) => l,
        None => return 0,
    };
    let lang_parts = split_tag(lang);
    if lang_parts.is_empty() {
        return 0;
    }
    let mut best = 0i32;
    for (idx, pref) in prefs.iter().enumerate() {
        let pref_parts = split_tag(pref);
        let Some(first) = pref_parts.first() else {
            // Empty preference: the C loop body never runs (`part == 0`,
            // `score == 0`), then `score -= lang_parts_n * 1000 <= -1000`,
            // which can never beat the initial best of 0.
            continue;
        };
        if !eq_ci(canonicalize_tag(lang_parts[0]), canonicalize_tag(first)) {
            // First-subtag mismatch: C `break`s with `score == 0` and then
            // subtracts at least `lang_parts_n >= 1` × 1000 — never positive.
            continue;
        }
        let mut score = i32::MAX - idx as i32;
        let mut part = 1usize;
        for s in &pref_parts[1..] {
            if part >= lang_parts.len() {
                break;
            }
            if !eq_ci(lang_parts[part], s) {
                score -= 1000;
            }
            part += 1;
        }
        score -= (lang_parts.len() as i32 - part as i32) * 1000;
        best = best.max(score);
    }
    best
}

/// Select the best-matching track: the index with the highest
/// [`match_lang`] score, requiring a positive (real) match.
///
/// Ties resolve to the lowest index (first wins). Returns [`None`] when no
/// candidate scores above 0 — in particular when every candidate is
/// untagged ([`None`]), so untagged tracks never win selection.
pub fn match_lang_best(prefs: &[&str], candidates: &[Option<&str>]) -> Option<usize> {
    let mut winner: Option<(usize, i32)> = None;
    for (i, lang) in candidates.iter().enumerate() {
        let score = match_lang(prefs, *lang);
        if score > 0 && winner.map_or(true, |(_, best)| score > best) {
            winner = Some((i, score));
        }
    }
    winner.map(|(i, _)| i)
}

/// Track-role flags recovered by [`guess_from_filename`].
///
/// Bit values mirror mpv's `enum track_flags` (`common/common.h:116-123`)
/// so a future FFI/subtitle layer can pass them through unchanged. Only the
/// three suffix families the filename parser produces are represented;
/// `TRACK_VISUAL_IMPAIRED` / `TRACK_ATTACHED_PICTURE` never arise here.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct GuessFlags(u32);

impl GuessFlags {
    /// No role suffix detected.
    pub const NONE: GuessFlags = GuessFlags(0);
    /// `hi` / `sdh` / `cc` suffix (`TRACK_HEARING_IMPAIRED = 1 << 2`).
    pub const HEARING_IMPAIRED: GuessFlags = GuessFlags(1 << 2);
    /// `forced` suffix (`TRACK_FORCED = 1 << 5`).
    pub const FORCED: GuessFlags = GuessFlags(1 << 5);
    /// `default` suffix (`TRACK_DEFAULT = 1 << 6`).
    pub const DEFAULT: GuessFlags = GuessFlags(1 << 6);

    /// Raw bits (mpv-compatible values, see above).
    pub fn bits(self) -> u32 {
        self.0
    }

    /// Whether any flag is set.
    pub fn is_empty(self) -> bool {
        self.0 == 0
    }

    /// Whether `other`'s bits are all set in `self`.
    pub fn contains(self, other: GuessFlags) -> bool {
        self.0 & other.0 == other.0
    }
}

impl std::ops::BitOr for GuessFlags {
    type Output = GuessFlags;
    fn bitor(self, rhs: GuessFlags) -> GuessFlags {
        GuessFlags(self.0 | rhs.0)
    }
}

impl std::ops::BitOrAssign for GuessFlags {
    fn bitor_assign(&mut self, rhs: GuessFlags) {
        self.0 |= rhs.0;
    }
}

/// Result of [`guess_from_filename`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LangGuess<'a> {
    /// Guessed language tag (borrows the input stem), or [`None`] when no
    /// tag survives. Flags may still be set in that case.
    pub tag: Option<&'a str>,
    /// Byte offset of the `.`/`(`/`[` delimiter preceding the tag, measured
    /// in the extension-stripped, whitespace-trimmed stem — mpv's
    /// `*lang_start` (`language.c:382-383`). [`None`] ports `-1`.
    pub start: Option<usize>,
    /// Role flags from consumed suffixes (hearing-impaired / forced /
    /// default), accumulated even when [`tag`][Self::tag] is [`None`].
    pub flags: GuessFlags,
}

/// Strip the file extension, mirroring `mp_strip_ext` (`misc/path_utils.c:113-118`
/// over `split_ext`, `:92-111`): the last `.` of the dot-trimmed name, unless
/// it is the last byte (no extension → input unchanged). Skips leading dots
/// before searching, as `bstrspn(basename, ".")` does (`path_utils.c:102`).
fn strip_ext(name: &str) -> &str {
    let leading = name.len() - name.trim_start_matches('.').len();
    let base = &name[leading..];
    match base.rfind('.') {
        Some(pos) if pos + 1 < base.len() => &name[..leading + pos],
        _ => name,
    }
}

/// Guess a subtitle language tag and role flags from a subtitle file name.
///
/// Ports `mp_guess_lang_from_filename` (`misc/language.c:301-386`) over the
/// portable subset documented at the top of this module:
///
/// 1. Strip the extension ([`strip_ext`]), then ASCII-whitespace-trim the
///    stem (`bstr_strip`, `misc/bstr.c:122-128` over `mp_isspace`,
///    `misc/ctype.h:8-9`).
/// 2. Detect the delimiter from a trailing `)`/`]` (`language.c:318-327`);
///    otherwise `.`.
/// 3. Scan trailing `-`-separated subtags (`language.c:330-375`): `sdh` /
///    `hi` / `cc` set [`GuessFlags::HEARING_IMPAIRED`], `forced` sets
///    [`GuessFlags::FORCED`], `default` sets [`GuessFlags::DEFAULT`]
///    (all case-insensitive); anything else ends the scan. Subtags after
///    the first must be 1-8 ASCII letters (`language.c:365-366`).
/// 4. The surviving primary subtag must be 2-3 letters preceded by the
///    delimiter with at least one stem byte before it
///    (`language.c:378-380`).
///
/// `None` ports a `NULL` name (`test/language.c:76`): empty guess, no flags.
/// Only ASCII letters count as tag bytes (`mp_isalpha`, `misc/ctype.h:13`);
/// all derived byte indices land on ASCII bytes, hence on UTF-8 boundaries.
pub fn guess_from_filename(name: Option<&str>) -> LangGuess<'_> {
    let none_with = |flags| LangGuess {
        tag: None,
        start: None,
        flags,
    };
    let name = match name {
        Some(n) => n,
        None => return none_with(GuessFlags::NONE),
    };
    let stem = strip_ext(name).trim_matches(|c: char| {
        c == ' ' || c == '\x0c' || c == '\n' || c == '\r' || c == '\t' || c == '\x0b'
    });
    let mut flags = GuessFlags::NONE;
    if stem.len() < 2 {
        return none_with(flags);
    }
    let bytes = stem.as_bytes();

    let mut i = bytes.len() as isize - 1;
    let mut delimiter = b'.';
    if bytes[i as usize] == b')' {
        delimiter = b'(';
        i -= 1;
    }
    if bytes[i as usize] == b']' {
        delimiter = b'[';
        i -= 1;
    }

    let mut lang_length: isize = 0;
    let mut suffixes_length: isize = 0;
    loop {
        while i >= 0 && bytes[i as usize].is_ascii_alphabetic() {
            lang_length += 1;
            i -= 1;
        }

        if i >= 0 && lang_length >= 2 && bytes[i as usize] == delimiter {
            let tag = &stem[(i + 1) as usize..(i + 1 + lang_length) as usize];
            let mut matched = false;
            for suffix in ["sdh", "hi", "cc"] {
                if tag.eq_ignore_ascii_case(suffix) {
                    flags |= GuessFlags::HEARING_IMPAIRED;
                    matched = true;
                    break;
                }
            }
            if tag.eq_ignore_ascii_case("forced") {
                flags |= GuessFlags::FORCED;
                matched = true;
            }
            if tag.eq_ignore_ascii_case("default") {
                flags |= GuessFlags::DEFAULT;
                matched = true;
            }
            if matched {
                lang_length = 0;
                i -= if delimiter != b'.' { 2 } else { 1 };
                continue;
            }
        }

        // Subtags after the first are 1-8 letters (IETF language-tag syntax,
        // language.c:362-366).
        if lang_length < suffixes_length + 1 || lang_length > suffixes_length + 8 {
            return none_with(flags);
        }

        if i >= 0 && bytes[i as usize] == b'-' {
            lang_length += 1;
            i -= 1;
            suffixes_length = lang_length;
        } else {
            break;
        }
    }

    // The primary subtag is 2-3 letters, preceded by the delimiter, with at
    // least one stem byte before it (`i <= 0` rejects, language.c:378-380).
    if lang_length < suffixes_length + 2
        || lang_length > suffixes_length + 3
        || i <= 0
        || bytes[i as usize] != delimiter
    {
        return none_with(flags);
    }

    let start = i as usize;
    LangGuess {
        tag: Some(&stem[start + 1..start + 1 + lang_length as usize]),
        start: Some(start),
        flags,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const INT_MAX: i32 = i32::MAX;
    const HI: GuessFlags = GuessFlags::HEARING_IMPAIRED;
    const FORCED: GuessFlags = GuessFlags::FORCED;
    const DEFAULT: GuessFlags = GuessFlags::DEFAULT;
    const NO_FLAGS: GuessFlags = GuessFlags::NONE;

    // ── Table integrity ──────────────────────────────────────────────────

    #[test]
    fn langmap_has_all_204_entries_in_bsearch_order() {
        // 204 `{L(match), L(canonical)}` rows, language.c:33-237.
        assert_eq!(LANGMAP.len(), 204);
        // Strictly ascending match codes: what mpv's bsearch requires and
        // what binary_search_by assumes. This also implies uniqueness.
        for pair in LANGMAP.windows(2) {
            assert!(
                pair[0].0.as_bytes() < pair[1].0.as_bytes(),
                "langmap order: {:?} before {:?}",
                pair[0],
                pair[1]
            );
        }
    }

    #[test]
    fn canonicalize_spot_checks_across_table() {
        // Codes exercised by the match table plus one pair per table region.
        let cases = &[
            ("fr", "fre"),
            ("fra", "fre"),
            ("en", "eng"),
            ("pl", "pol"),
            ("pt", "por"),
            ("aa", "aar"),
            ("bod", "tib"),
            ("bo", "tib"),
            ("ces", "cze"),
            ("cs", "cze"),
            ("cym", "wel"),
            ("cy", "wel"),
            ("deu", "ger"),
            ("de", "ger"),
            ("ell", "gre"),
            ("eus", "baq"),
            ("fas", "per"),
            ("hye", "arm"),
            ("isl", "ice"),
            ("kat", "geo"),
            ("mkd", "mac"),
            ("mri", "mao"),
            ("msa", "may"),
            ("mya", "bur"),
            ("nld", "dut"),
            ("ron", "rum"),
            ("slk", "slo"),
            ("sqi", "alb"),
            ("zho", "chi"),
            ("zh", "chi"),
            ("zu", "zul"),
        ];
        for (input, expected) in cases {
            assert_eq!(
                canonicalize_tag(input),
                *expected,
                "canonicalize({input:?})"
            );
        }
        // Case-insensitive lookup, like bstrcasecmp (language.c:242).
        assert_eq!(canonicalize_tag("FR"), "fre");
        assert_eq!(canonicalize_tag("EN"), "eng");
        assert_eq!(canonicalize_tag("Fra"), "fre");
        // Already-canonical codes are not match keys: returned unchanged.
        assert_eq!(canonicalize_tag("fre"), "fre");
        assert_eq!(canonicalize_tag("eng"), "eng");
        assert_eq!(canonicalize_tag("ger"), "ger");
        // Unknown / over-long codes pass through (bsearch miss, language.c:249).
        assert_eq!(canonicalize_tag("ax"), "ax");
        assert_eq!(canonicalize_tag("engg"), "engg");
        assert_eq!(canonicalize_tag(""), "");
    }

    // ── mp_match_lang: full 28-assert table, test/language.c:29-56 ────────
    //
    // 28 asserts, 27 unique: language.c:35 and :38 assert identical inputs
    // (`(["en", "fr-FR"], "fr-CA") → INT_MAX-1000-1`); both are kept below
    // with the duplicate marked.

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
            (&["ax"], None, 0),                                    // :54
            (&[""], Some("ax"), 0),                                // :55
            (&[], Some("ax"), 0),                                  // :56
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

    #[test]
    fn null_and_empty_never_match() {
        // Edges from test/language.c:53-56.
        assert_eq!(match_lang(&["ax"], None), 0);
        assert_eq!(match_lang(&["ax"], Some("")), 0);
        assert_eq!(match_lang(&[], Some("ax")), 0);
        assert_eq!(match_lang(&[""], Some("ax")), 0);
        assert_eq!(match_lang(&["en", "fr", "de"], None), 0);
    }

    #[test]
    fn best_match_prefers_tagged_tracks() {
        // Untagged (absent/"und") candidates score 0 and never win.
        let langs: &[Option<&str>] = &[None, Some("fr-CA"), Some("fr-FR")];
        assert_eq!(match_lang_best(&["fr-FR"], langs), Some(2));
        assert_eq!(match_lang_best(&["fr-CA"], langs), Some(1));
        assert_eq!(match_lang_best(&["de"], langs), None);
        let untagged: &[Option<&str>] = &[None, None];
        assert_eq!(match_lang_best(&["en"], untagged), None);
        // First index wins ties.
        let tied: &[Option<&str>] = &[Some("en"), Some("en")];
        assert_eq!(match_lang_best(&["en"], tied), Some(0));
    }

    #[test]
    fn normalize_tag_matches_track_entry_convention() {
        assert_eq!(normalize_tag(None), None);
        assert_eq!(normalize_tag(Some("und")), None);
        assert_eq!(normalize_tag(Some("")), None);
        assert_eq!(normalize_tag(Some("eng")), Some("eng"));
        // Exact match only, like decode/src/demux.rs:188.
        assert_eq!(normalize_tag(Some("UND")), Some("UND"));
    }

    // ── mp_guess_lang_from_filename: all 53 TEST_LANG_GUESS rows ──────────
    //
    // test/language.c:70-126. `start: -1` in C ports to `None`; `""` ports
    // to `tag: None`. Skipped rows: none (every row is pure parser logic;
    // see the module docs for what around the parser is NOT ported).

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

    #[test]
    fn guess_flags_bit_values_match_mpv() {
        // common/common.h:116-123.
        assert_eq!(GuessFlags::HEARING_IMPAIRED.bits(), 1 << 2);
        assert_eq!(GuessFlags::FORCED.bits(), 1 << 5);
        assert_eq!(GuessFlags::DEFAULT.bits(), 1 << 6);
        assert!((HI | FORCED).contains(HI));
        assert!((HI | FORCED).contains(FORCED));
        assert!(!(HI | FORCED).contains(DEFAULT));
        assert!(NO_FLAGS.is_empty());
    }
}
