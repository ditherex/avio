//! Port of mpv's `format` test (`../mpv/test/format.c:1-99`).
//!
//! Upstream registers the test as `test('format', format)` in
//! `../mpv/test/meson.build:118-119`. It covers `mp_format_double`
//! (`../mpv/common/common.c:97-114`, verified 2026-10-10): the full case
//! matrix of values 123.456 / -123.456 / 123 / -123 / ±inf × precisions
//! 0 / 2 / 6 × plus / percent / trim flags — 80 asserts (`format.c:8-96`).
//!
//! What this file does: a standalone `format_double` replica of
//! `mp_format_double` (same `%.*f` core, same trim loop, same `%` suffix —
//! `common/common.c:100-113`) runs the **entire 80-case matrix verbatim**,
//! plus the Q2-overlap behavior cases below. It lives here (not in
//! `core/src/`) because no `mp_format_double` analog exists in `core`: the
//! FFI owns the OSD surface (`ffi/src/lib.rs`, sibling-owned) and this crate
//! must not gain a display formatter for a test.
//!
//! Overlap with OUR rules (the only rows with production meaning here):
//!
//! * Volume renders `%.0f` — i.e. `format_double(v, 0, false, false, false)`
//!   — pinned below for representative levels (mirrors the FFI `volume`
//!   OSD rule).
//! * Speed renders trimmed `%.4f` — i.e. `format_double(v, 4, false, false,
//!   true)` — pinned below against the FFI ground truth
//!   (`ffi/src/lib.rs:876-879` impl, `:7668-7675` tests: `2.0 → "2"`,
//!   `1.5 → "1.5"`, `1.23456 → "1.2346"`, `0.1 → "0.1"`).
//!
//! `mpv-diverges` list (upstream cases with NO Avio analog — documented, not
//! asserted beyond the matrix replica):
//!
//! * `plus_sign` variants: no Avio OSD rule prints a `+` sign.
//! * `percent_sign` variants: no Avio OSD rule prints `%`.
//! * Precision 2 / untrimmed precision 6: our rules use precisions 0
//!   (volume) and trimmed 4 (speed) only.
//! * `inf` rows: our time OSD maps non-finite input to `"unknown"`
//!   (`ffi/src/lib.rs:859-871`), never `"inf"`.
//! * `H:MM:SS` time rendering (`mp_format_time`, `common/common.c:92-95):
//!   a different function, owned by the FFI (`format_osd_time`,
//!   `ffi/src/lib.rs:859-871`, tested at `:7660-7665`); the FFI OSD-string
//!   edges stay in `ffi/tests/c` per the boundary split.
//! * NaN: absent from the mpv matrix; ours maps it to `"unknown"` for time.

/// Standalone equivalent of mpv's `mp_format_double`
/// (`../mpv/common/common.c:97-114`).
///
/// `format!("{val:.prec$}")` is C's `%.*f`; the `+` flag is `%+.*f`; the
/// trim loop strips trailing `0`s then a trailing `.`; `%` appends last —
/// including for `inf`, exactly like upstream.
fn format_double(
    val: f64,
    precision: usize,
    plus_sign: bool,
    percent_sign: bool,
    trim: bool,
) -> String {
    let mut s = if plus_sign {
        format!("{val:+.precision$}")
    } else {
        format!("{val:.precision$}")
    };
    if trim {
        while s.ends_with('0') && s.len() > 1 {
            s.pop();
        }
        if s.ends_with('.') {
            s.pop();
        }
    }
    if percent_sign {
        s.push('%');
    }
    s
}

struct Case {
    val: f64,
    precision: usize,
    plus: bool,
    percent: bool,
    trim: bool,
    want: &'static str,
}

const F: bool = false;
const T: bool = true;

/// The full `format.c:8-96` matrix: 10 value/precision groups × 8
/// (plus, percent, trim) flag combos = 80 rows.
const MATRIX: &[Case] = &[
    // `format.c:8-15`: 123.456, prec 0.
    Case {
        val: 123.456,
        precision: 0,
        plus: F,
        percent: F,
        trim: F,
        want: "123",
    },
    Case {
        val: 123.456,
        precision: 0,
        plus: F,
        percent: F,
        trim: T,
        want: "123",
    },
    Case {
        val: 123.456,
        precision: 0,
        plus: F,
        percent: T,
        trim: F,
        want: "123%",
    },
    Case {
        val: 123.456,
        precision: 0,
        plus: F,
        percent: T,
        trim: T,
        want: "123%",
    },
    Case {
        val: 123.456,
        precision: 0,
        plus: T,
        percent: F,
        trim: F,
        want: "+123",
    },
    Case {
        val: 123.456,
        precision: 0,
        plus: T,
        percent: F,
        trim: T,
        want: "+123",
    },
    Case {
        val: 123.456,
        precision: 0,
        plus: T,
        percent: T,
        trim: F,
        want: "+123%",
    },
    Case {
        val: 123.456,
        precision: 0,
        plus: T,
        percent: T,
        trim: T,
        want: "+123%",
    },
    // `format.c:17-24`: -123.456, prec 0 (plus is a no-op on negatives).
    Case {
        val: -123.456,
        precision: 0,
        plus: F,
        percent: F,
        trim: F,
        want: "-123",
    },
    Case {
        val: -123.456,
        precision: 0,
        plus: F,
        percent: F,
        trim: T,
        want: "-123",
    },
    Case {
        val: -123.456,
        precision: 0,
        plus: F,
        percent: T,
        trim: F,
        want: "-123%",
    },
    Case {
        val: -123.456,
        precision: 0,
        plus: F,
        percent: T,
        trim: T,
        want: "-123%",
    },
    Case {
        val: -123.456,
        precision: 0,
        plus: T,
        percent: F,
        trim: F,
        want: "-123",
    },
    Case {
        val: -123.456,
        precision: 0,
        plus: T,
        percent: F,
        trim: T,
        want: "-123",
    },
    Case {
        val: -123.456,
        precision: 0,
        plus: T,
        percent: T,
        trim: F,
        want: "-123%",
    },
    Case {
        val: -123.456,
        precision: 0,
        plus: T,
        percent: T,
        trim: T,
        want: "-123%",
    },
    // `format.c:26-33`: 123.456, prec 2.
    Case {
        val: 123.456,
        precision: 2,
        plus: F,
        percent: F,
        trim: F,
        want: "123.46",
    },
    Case {
        val: 123.456,
        precision: 2,
        plus: F,
        percent: F,
        trim: T,
        want: "123.46",
    },
    Case {
        val: 123.456,
        precision: 2,
        plus: F,
        percent: T,
        trim: F,
        want: "123.46%",
    },
    Case {
        val: 123.456,
        precision: 2,
        plus: F,
        percent: T,
        trim: T,
        want: "123.46%",
    },
    Case {
        val: 123.456,
        precision: 2,
        plus: T,
        percent: F,
        trim: F,
        want: "+123.46",
    },
    Case {
        val: 123.456,
        precision: 2,
        plus: T,
        percent: F,
        trim: T,
        want: "+123.46",
    },
    Case {
        val: 123.456,
        precision: 2,
        plus: T,
        percent: T,
        trim: F,
        want: "+123.46%",
    },
    Case {
        val: 123.456,
        precision: 2,
        plus: T,
        percent: T,
        trim: T,
        want: "+123.46%",
    },
    // `format.c:35-42`: -123.456, prec 2.
    Case {
        val: -123.456,
        precision: 2,
        plus: F,
        percent: F,
        trim: F,
        want: "-123.46",
    },
    Case {
        val: -123.456,
        precision: 2,
        plus: F,
        percent: F,
        trim: T,
        want: "-123.46",
    },
    Case {
        val: -123.456,
        precision: 2,
        plus: F,
        percent: T,
        trim: F,
        want: "-123.46%",
    },
    Case {
        val: -123.456,
        precision: 2,
        plus: F,
        percent: T,
        trim: T,
        want: "-123.46%",
    },
    Case {
        val: -123.456,
        precision: 2,
        plus: T,
        percent: F,
        trim: F,
        want: "-123.46",
    },
    Case {
        val: -123.456,
        precision: 2,
        plus: T,
        percent: F,
        trim: T,
        want: "-123.46",
    },
    Case {
        val: -123.456,
        precision: 2,
        plus: T,
        percent: T,
        trim: F,
        want: "-123.46%",
    },
    Case {
        val: -123.456,
        precision: 2,
        plus: T,
        percent: T,
        trim: T,
        want: "-123.46%",
    },
    // `format.c:44-51`: 123.456, prec 6 (trim bites here).
    Case {
        val: 123.456,
        precision: 6,
        plus: F,
        percent: F,
        trim: F,
        want: "123.456000",
    },
    Case {
        val: 123.456,
        precision: 6,
        plus: F,
        percent: F,
        trim: T,
        want: "123.456",
    },
    Case {
        val: 123.456,
        precision: 6,
        plus: F,
        percent: T,
        trim: F,
        want: "123.456000%",
    },
    Case {
        val: 123.456,
        precision: 6,
        plus: F,
        percent: T,
        trim: T,
        want: "123.456%",
    },
    Case {
        val: 123.456,
        precision: 6,
        plus: T,
        percent: F,
        trim: F,
        want: "+123.456000",
    },
    Case {
        val: 123.456,
        precision: 6,
        plus: T,
        percent: F,
        trim: T,
        want: "+123.456",
    },
    Case {
        val: 123.456,
        precision: 6,
        plus: T,
        percent: T,
        trim: F,
        want: "+123.456000%",
    },
    Case {
        val: 123.456,
        precision: 6,
        plus: T,
        percent: T,
        trim: T,
        want: "+123.456%",
    },
    // `format.c:53-60`: -123.456, prec 6.
    Case {
        val: -123.456,
        precision: 6,
        plus: F,
        percent: F,
        trim: F,
        want: "-123.456000",
    },
    Case {
        val: -123.456,
        precision: 6,
        plus: F,
        percent: F,
        trim: T,
        want: "-123.456",
    },
    Case {
        val: -123.456,
        precision: 6,
        plus: F,
        percent: T,
        trim: F,
        want: "-123.456000%",
    },
    Case {
        val: -123.456,
        precision: 6,
        plus: F,
        percent: T,
        trim: T,
        want: "-123.456%",
    },
    Case {
        val: -123.456,
        precision: 6,
        plus: T,
        percent: F,
        trim: F,
        want: "-123.456000",
    },
    Case {
        val: -123.456,
        precision: 6,
        plus: T,
        percent: F,
        trim: T,
        want: "-123.456",
    },
    Case {
        val: -123.456,
        precision: 6,
        plus: T,
        percent: T,
        trim: F,
        want: "-123.456000%",
    },
    Case {
        val: -123.456,
        precision: 6,
        plus: T,
        percent: T,
        trim: T,
        want: "-123.456%",
    },
    // `format.c:62-69`: 123, prec 6 (whole values trim to bare ints).
    Case {
        val: 123.0,
        precision: 6,
        plus: F,
        percent: F,
        trim: F,
        want: "123.000000",
    },
    Case {
        val: 123.0,
        precision: 6,
        plus: F,
        percent: F,
        trim: T,
        want: "123",
    },
    Case {
        val: 123.0,
        precision: 6,
        plus: F,
        percent: T,
        trim: F,
        want: "123.000000%",
    },
    Case {
        val: 123.0,
        precision: 6,
        plus: F,
        percent: T,
        trim: T,
        want: "123%",
    },
    Case {
        val: 123.0,
        precision: 6,
        plus: T,
        percent: F,
        trim: F,
        want: "+123.000000",
    },
    Case {
        val: 123.0,
        precision: 6,
        plus: T,
        percent: F,
        trim: T,
        want: "+123",
    },
    Case {
        val: 123.0,
        precision: 6,
        plus: T,
        percent: T,
        trim: F,
        want: "+123.000000%",
    },
    Case {
        val: 123.0,
        precision: 6,
        plus: T,
        percent: T,
        trim: T,
        want: "+123%",
    },
    // `format.c:71-78`: -123, prec 6.
    Case {
        val: -123.0,
        precision: 6,
        plus: F,
        percent: F,
        trim: F,
        want: "-123.000000",
    },
    Case {
        val: -123.0,
        precision: 6,
        plus: F,
        percent: F,
        trim: T,
        want: "-123",
    },
    Case {
        val: -123.0,
        precision: 6,
        plus: F,
        percent: T,
        trim: F,
        want: "-123.000000%",
    },
    Case {
        val: -123.0,
        precision: 6,
        plus: F,
        percent: T,
        trim: T,
        want: "-123%",
    },
    Case {
        val: -123.0,
        precision: 6,
        plus: T,
        percent: F,
        trim: F,
        want: "-123.000000",
    },
    Case {
        val: -123.0,
        precision: 6,
        plus: T,
        percent: F,
        trim: T,
        want: "-123",
    },
    Case {
        val: -123.0,
        precision: 6,
        plus: T,
        percent: T,
        trim: F,
        want: "-123.000000%",
    },
    Case {
        val: -123.0,
        precision: 6,
        plus: T,
        percent: T,
        trim: T,
        want: "-123%",
    },
    // `format.c:80-87`: +inf, prec 6 (precision/trim are no-ops on inf).
    Case {
        val: f64::INFINITY,
        precision: 6,
        plus: F,
        percent: F,
        trim: F,
        want: "inf",
    },
    Case {
        val: f64::INFINITY,
        precision: 6,
        plus: F,
        percent: F,
        trim: T,
        want: "inf",
    },
    Case {
        val: f64::INFINITY,
        precision: 6,
        plus: F,
        percent: T,
        trim: F,
        want: "inf%",
    },
    Case {
        val: f64::INFINITY,
        precision: 6,
        plus: F,
        percent: T,
        trim: T,
        want: "inf%",
    },
    Case {
        val: f64::INFINITY,
        precision: 6,
        plus: T,
        percent: F,
        trim: F,
        want: "+inf",
    },
    Case {
        val: f64::INFINITY,
        precision: 6,
        plus: T,
        percent: F,
        trim: T,
        want: "+inf",
    },
    Case {
        val: f64::INFINITY,
        precision: 6,
        plus: T,
        percent: T,
        trim: F,
        want: "+inf%",
    },
    Case {
        val: f64::INFINITY,
        precision: 6,
        plus: T,
        percent: T,
        trim: T,
        want: "+inf%",
    },
    // `format.c:89-96`: -inf, prec 6.
    Case {
        val: f64::NEG_INFINITY,
        precision: 6,
        plus: F,
        percent: F,
        trim: F,
        want: "-inf",
    },
    Case {
        val: f64::NEG_INFINITY,
        precision: 6,
        plus: F,
        percent: F,
        trim: T,
        want: "-inf",
    },
    Case {
        val: f64::NEG_INFINITY,
        precision: 6,
        plus: F,
        percent: T,
        trim: F,
        want: "-inf%",
    },
    Case {
        val: f64::NEG_INFINITY,
        precision: 6,
        plus: F,
        percent: T,
        trim: T,
        want: "-inf%",
    },
    Case {
        val: f64::NEG_INFINITY,
        precision: 6,
        plus: T,
        percent: F,
        trim: F,
        want: "-inf",
    },
    Case {
        val: f64::NEG_INFINITY,
        precision: 6,
        plus: T,
        percent: F,
        trim: T,
        want: "-inf",
    },
    Case {
        val: f64::NEG_INFINITY,
        precision: 6,
        plus: T,
        percent: T,
        trim: F,
        want: "-inf%",
    },
    Case {
        val: f64::NEG_INFINITY,
        precision: 6,
        plus: T,
        percent: T,
        trim: T,
        want: "-inf%",
    },
];

#[test]
fn full_matrix_matches_format_c_8_96() {
    assert_eq!(MATRIX.len(), 80, "10 groups × 8 flag combos");
    for c in MATRIX {
        assert_eq!(
            format_double(c.val, c.precision, c.plus, c.percent, c.trim),
            c.want,
            "val={} prec={} plus={} percent={} trim={}",
            c.val,
            c.precision,
            c.plus,
            c.percent,
            c.trim
        );
    }
}

#[test]
fn overlapping_q2_osd_rules() {
    // Volume renders `%.0f` (prec 0, no trim, no affixes).
    for (level, want) in [(76.4, "76"), (100.0, "100"), (0.5, "0"), (199.6, "200")] {
        assert_eq!(
            format_double(level, 0, false, false, false),
            want,
            "volume OSD rule for {level}"
        );
    }
    // Speed renders trimmed `%.4f` — FFI ground truth
    // (`ffi/src/lib.rs:7668-7675`).
    for (speed, want) in [
        (2.0, "2"),
        (1.0, "1"),
        (1.5, "1.5"),
        (0.0, "0"),
        (1.23456, "1.2346"),
        (0.1, "0.1"),
    ] {
        assert_eq!(
            format_double(speed, 4, false, false, true),
            want,
            "speed OSD rule for {speed}"
        );
    }
}
