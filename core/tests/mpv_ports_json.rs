//! Port of mpv's `json` test (`../mpv/test/json.c:1-95`, verified 2026-10-10).
//!
//! Upstream registers the test as `test('json', json)` in
//! `../mpv/test/meson.build:109-110`. It covers the mpv-node JSON
//! parse/write round-trip (`../mpv/misc/json.c`, `../mpv/misc/node.c`): all
//! 22 `entries[]` rows (`json.c:41-72`) — parse → re-serialize to the exact
//! `out_txt` → deep-compare against the `out_data` node (`json.c:74-94`).
//!
//! Verified counts (recounted from the file — the ledger §2 says "5
//! expect_fail / 4 extension" but the file holds **6** `expect_fail` rows and
//! **5** extension rows; the row lists below are authoritative):
//!
//! * Scalars: `null`, `true`, `false`, `"  123  "` → `123`,
//!   `"123.25"` → `123.250000`, string with escapes, `a\u2c29` → `aⰩ`
//!   (byte-exact, `json.c:42-50`).
//! * Arrays: `[1,2,3]`, `[ ]` → `[]` (`:51-53`).
//! * Maps: `{"a":1, "b":2}` → `{"a":1,"b":2}`, `{ }` → `{}` (`:56-58`).
//! * Failures (6): `""`, `abc`, `[1,,2]`, `[,]`, `{"a":b}`, `{1a:"b"}`
//!   (`:45-46`, `:53-54`, `:59-60`).
//! * Non-standard extensions (5): `[1,2,]` trailing comma, `{a:"b"}` bare
//!   key, `{a="b"}` / `{a ="b"}` `=` separator, `{_a12="b"}` (`:63-71`,
//!   semantics in `misc/json.c:25-30`).
//!
//! What this file does: a standalone recursive-descent parser + serializer
//! operating **only** on the existing `EngineNode` API (constructors,
//! `check_depth`) — no new production helper, no new dependency, per the
//! ownership rule. Parser semantics mirror `json_parse`
//! (`misc/json.c:189-245`): leading-whitespace skip, `null`/`true`/`false`
//! prefix literals, int-preferred number split (`strtoll` vs `strtod`,
//! longer-consumption wins, ties go int), trailing-comma tolerance,
//! bare `[A-Za-z_][A-Za-z0-9_]*` keys, `=` separators. Escape decoding
//! mirrors `mp_parse_escape` (`common/common.c:242-294`): `\" \\ \/ \b \f
//! \n \r \t` plus the `\e`/`\'` extensions, `\xHH` (2 hex digits), `\uXXXX`
//! with mandatory low-surrogate pairing for high surrogates. The serializer
//! mirrors `json_write` (`misc/json.c:294-357`, `indent == -1`): no
//! whitespace, `%f` (6-decimal) doubles, `"`/`\`/short-escape/`\u00xx`
//! string escaping with raw UTF-8 passthrough (hence `Ⱙ` survives
//! byte-exact).
//!
//! CUT / divergences (each with a reason):
//!
//! * `talloc` contexts (`json.c:78-83`) + `MAX_JSON_DEPTH` scaffolding
//!   (`misc/json.h:21` sets the limit to 50; the budget arg rides at
//!   `json.c:82`): owning `String`s need no
//!   arenas; depth is bounded at 50 here (same value) and every success row
//!   additionally asserts the parsed nesting `depth()` equals the expected
//!   node's depth (see `check_entry`).
//! * `json_write_pretty` (`misc/json.c:360-363`): no consumer in a
//!   libmpv-shape library; not ported.
//! * C `strtoll(..., 0)` base-0 quirk (`misc/json.c:223`): upstream parses
//!   `0123` as octal and accepts `0x…` hex ints. The port accepts decimal
//!   ints only (plus general floats); no test row covers the quirk.
//! * `\xHH` bytes ≥ 0x80 and lone low surrogates: mpv's `bstr` can hold
//!   invalid/CESU-8 bytes and its writer re-emits them (`misc/json.c:38-41`).
//!   `EngineNode::String` is always valid UTF-8, so these are parse errors
//!   here — no valid-UTF-8 row is affected.
//! * Literal prefix matching keeps mpv's no-word-boundary behavior
//!   (`strncmp`, `misc/json.c:200-213`); trailing input after the value is
//!   ignored like the upstream driver, which never checks the end pointer
//!   (`json.c:74-95`) — but ONLY for whitespace/punctuation tails. mpv's
//!   `strtoll`/`strtod` prefix scan (`misc/json.c:223`) consumes a numeric
//!   prefix out of an alphanumeric tail (`"123abc"` → `123`), while this
//!   port scans the whole alphanumeric token and rejects it. The
//!   `trailing_input_and_alnum_tail_semantics` test pins both halves.

use engine_core::EngineNode;

/// Parse depth limit, mirroring mpv's `MAX_JSON_DEPTH` (50,
/// `../mpv/misc/json.h:21`, verified 2026-10-10).
const MAX_JSON_DEPTH: usize = 50;

/// Parse failure modes (upstream: any `-1` return from `json_parse`).
#[derive(Debug, Clone, PartialEq, Eq)]
enum ParseError {
    UnexpectedChar { pos: usize },
    UnexpectedEof,
    InvalidNumber { token: String },
    InvalidEscape { pos: usize },
    NonUtf8Byte { pos: usize },
    DepthExceeded,
}

impl std::fmt::Display for ParseError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::UnexpectedChar { pos } => write!(f, "unexpected character at {pos}"),
            Self::UnexpectedEof => write!(f, "unexpected end of input"),
            Self::InvalidNumber { token } => write!(f, "invalid number {token:?}"),
            Self::InvalidEscape { pos } => write!(f, "invalid escape at {pos}"),
            Self::NonUtf8Byte { pos } => {
                write!(f, "non-UTF-8 byte escape at {pos} (no bstr analog)")
            }
            Self::DepthExceeded => write!(f, "nesting exceeds {MAX_JSON_DEPTH}"),
        }
    }
}

struct Parser<'a> {
    b: &'a [u8],
    pos: usize,
}

impl<'a> Parser<'a> {
    fn new(src: &'a str) -> Self {
        Self { b: src.as_bytes(), pos: 0 }
    }

    fn skip_ws(&mut self) {
        while matches!(self.b.get(self.pos), Some(b' ' | b'\t' | b'\n' | b'\r')) {
            self.pos += 1;
        }
    }

    fn peek(&self) -> Option<u8> {
        self.b.get(self.pos).copied()
    }

    fn eat(&mut self, c: u8) -> bool {
        if self.peek() == Some(c) {
            self.pos += 1;
            true
        } else {
            false
        }
    }

    /// Parse one JSON value (`json_parse`, `misc/json.c:189-245`).
    /// `depth` is the remaining nesting budget (decremented per value,
    /// mirroring `max_depth -= 1` on every `json_parse` call).
    fn value(&mut self, depth: usize) -> Result<EngineNode, ParseError> {
        if depth == 0 {
            return Err(ParseError::DepthExceeded);
        }
        self.skip_ws();
        match self.peek() {
            None => Err(ParseError::UnexpectedEof),
            // Prefix literals without word-boundary checks (`strncmp`
            // parity, `misc/json.c:200-213`).
            Some(b'n') => self.literal("null", EngineNode::Null),
            Some(b't') => self.literal("true", EngineNode::Flag(true)),
            Some(b'f') => self.literal("false", EngineNode::Flag(false)),
            Some(b'"') => self.string().map(EngineNode::String),
            Some(b'[') => self.array(depth),
            Some(b'{') => self.object(depth),
            Some(c) if c == b'-' || c.is_ascii_digit() => self.number(),
            _ => Err(ParseError::UnexpectedChar { pos: self.pos }),
        }
    }

    fn literal(&mut self, word: &str, node: EngineNode) -> Result<EngineNode, ParseError> {
        if self.b.get(self.pos..self.pos + word.len()) == Some(word.as_bytes()) {
            self.pos += word.len();
            Ok(node)
        } else {
            Err(ParseError::UnexpectedChar { pos: self.pos })
        }
    }

    /// Number split (`misc/json.c:218-242`): int preferred, longer float
    /// consumption wins. Decimal-only (see header for the base-0 divergence).
    fn number(&mut self) -> Result<EngineNode, ParseError> {
        let start = self.pos;
        while let Some(c) = self.peek() {
            if c.is_ascii_alphanumeric() || matches!(c, b'+' | b'-' | b'.') {
                self.pos += 1;
            } else {
                break;
            }
        }
        let token = std::str::from_utf8(&self.b[start..self.pos])
            .map_err(|_| ParseError::UnexpectedChar { pos: start })?;
        if let Ok(v) = token.parse::<i64>() {
            return Ok(EngineNode::Int64(v));
        }
        if let Ok(v) = token.parse::<f64>() {
            if v.is_finite() {
                return Ok(EngineNode::Double(v));
            }
        }
        Err(ParseError::InvalidNumber {
            token: token.to_owned(),
        })
    }

    /// String literal with `mp_parse_escape` decoding
    /// (`common/common.c:242-294`).
    fn string(&mut self) -> Result<String, ParseError> {
        assert!(self.eat(b'"'));
        // Scan for the terminator, aware of `\`-escapes (mirrors the
        // `read_str` scan loop, `misc/json.c:101-122`).
        let mut end = self.pos;
        loop {
            match self.b.get(end) {
                None => return Err(ParseError::UnexpectedEof),
                Some(b'"') => break,
                Some(b'\\') => {
                    end += 1; // skip the backslash …
                    if self.b.get(end).is_none() {
                        return Err(ParseError::UnexpectedEof);
                    }
                    end += 1; // … and the escaped char (or its first half)
                }
                Some(_) => end += 1,
            }
        }
        let raw = std::str::from_utf8(&self.b[self.pos..end])
            .map_err(|_| ParseError::UnexpectedChar { pos: self.pos })?;
        let mut out = String::new();
        let bytes = raw.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            let c = bytes[i];
            if c != b'\\' {
                // Raw chars (controls included — `read_str` parity); the
                // input is `&str`, so slicing at any `i` advanced by whole
                // chars stays on a boundary as long as escapes push chars.
                let ch = raw[i..].chars().next().expect("char boundary");
                out.push(ch);
                i += ch.len_utf8();
                continue;
            }
            let epos = self.pos + i;
            i += 1;
            let e = *bytes.get(i).ok_or(ParseError::UnexpectedEof)?;
            i += 1;
            match e {
                b'"' => out.push('"'),
                b'\\' => out.push('\\'),
                b'/' => out.push('/'),
                b'b' => out.push('\u{8}'),
                b'f' => out.push('\u{c}'),
                b'n' => out.push('\n'),
                b'r' => out.push('\r'),
                b't' => out.push('\t'),
                b'e' => out.push('\u{1b}'), // mpv extension
                b'\'' => out.push('\''),    // mpv extension
                b'x' => {
                    // Exactly 2 hex digits; raw byte (`common/common.c:264`).
                    let hex = raw.get(i..i + 2).ok_or(ParseError::InvalidEscape { pos: epos })?;
                    if hex.len() != 2 || !hex.bytes().all(|h| h.is_ascii_hexdigit()) {
                        return Err(ParseError::InvalidEscape { pos: epos });
                    }
                    let v = u8::from_str_radix(hex, 16)
                        .map_err(|_| ParseError::InvalidEscape { pos: epos })?;
                    i += 2;
                    if v < 0x80 {
                        out.push(v as char);
                    } else {
                        // No bstr analog: cannot hold invalid UTF-8.
                        return Err(ParseError::NonUtf8Byte { pos: epos });
                    }
                }
                b'u' => {
                    let cp = Self::hex4(raw, &mut i, epos)? as u32;
                    let cp = if (0xD800..0xDC00).contains(&cp) {
                        // High surrogate: a `\uDC00–DFFF` tail is mandatory
                        // (`common/common.c:278-287`).
                        if raw.as_bytes().get(i) == Some(&b'\\')
                            && raw.as_bytes().get(i + 1) == Some(&b'u')
                        {
                            i += 2;
                            let lo = Self::hex4(raw, &mut i, epos)? as u32;
                            if !(0xDC00..0xE000).contains(&lo) {
                                return Err(ParseError::InvalidEscape { pos: epos });
                            }
                            ((cp - 0xD800) << 10) + 0x10000 + (lo - 0xDC00)
                        } else {
                            return Err(ParseError::InvalidEscape { pos: epos });
                        }
                    } else if (0xDC00..0xE000).contains(&cp) {
                        // Lone low surrogate: mpv emits CESU-8 bytes; no
                        // valid-UTF-8 analog exists here.
                        return Err(ParseError::InvalidEscape { pos: epos });
                    } else {
                        cp
                    };
                    if cp > 0x10FFFF {
                        return Err(ParseError::InvalidEscape { pos: epos });
                    }
                    out.push(
                        char::from_u32(cp).ok_or(ParseError::InvalidEscape { pos: epos })?,
                    );
                }
                _ => return Err(ParseError::InvalidEscape { pos: epos }),
            }
        }
        self.pos = end + 1; // consume the closing quote
        Ok(out)
    }

    fn hex4(raw: &str, i: &mut usize, epos: usize) -> Result<u16, ParseError> {
        let hex = raw.get(*i..*i + 4).ok_or(ParseError::InvalidEscape { pos: epos })?;
        if hex.len() != 4 || !hex.bytes().all(|h| h.is_ascii_hexdigit()) {
            return Err(ParseError::InvalidEscape { pos: epos });
        }
        let v = u16::from_str_radix(hex, 16)
            .map_err(|_| ParseError::InvalidEscape { pos: epos })?;
        *i += 4;
        Ok(v)
    }

    /// Arrays (`read_sub` array half, `misc/json.c:135-176`).
    fn array(&mut self, depth: usize) -> Result<EngineNode, ParseError> {
        assert!(self.eat(b'['));
        let mut items = Vec::new();
        loop {
            self.skip_ws();
            if self.eat(b']') {
                break;
            }
            if !items.is_empty() && !self.eat(b',') {
                return Err(ParseError::UnexpectedChar { pos: self.pos });
            }
            self.skip_ws();
            // Trailing-comma extension (`misc/json.c:151-153`).
            if self.eat(b']') {
                break;
            }
            items.push(self.value(depth - 1)?);
        }
        Ok(EngineNode::Array(items))
    }

    /// Objects (`read_sub` object half): quoted or bare keys, `:` or `=`.
    fn object(&mut self, depth: usize) -> Result<EngineNode, ParseError> {
        assert!(self.eat(b'{'));
        let mut pairs = Vec::new();
        loop {
            self.skip_ws();
            if self.eat(b'}') {
                break;
            }
            if !pairs.is_empty() && !self.eat(b',') {
                return Err(ParseError::UnexpectedChar { pos: self.pos });
            }
            self.skip_ws();
            if self.eat(b'}') {
                break;
            }
            let key = match self.peek() {
                Some(b'"') => self.string()?,
                Some(c) if c == b'_' || c.is_ascii_alphabetic() => self.bare_id(),
                _ => return Err(ParseError::UnexpectedChar { pos: self.pos }),
            };
            self.skip_ws();
            if !self.eat(b':') && !self.eat(b'=') {
                return Err(ParseError::UnexpectedChar { pos: self.pos });
            }
            self.skip_ws();
            pairs.push((key, self.value(depth - 1)?));
        }
        Ok(EngineNode::Map(pairs))
    }

    /// Unquoted key (`read_id`, `misc/json.c:83-99`).
    fn bare_id(&mut self) -> String {
        let start = self.pos;
        while let Some(c) = self.peek() {
            if c == b'_' || c.is_ascii_alphanumeric() {
                self.pos += 1;
            } else {
                break;
            }
        }
        self.b[start..self.pos].iter().map(|&b| b as char).collect()
    }
}

/// Parse one JSON value with leading-whitespace skip (`json_skip_whitespace`
/// + `json_parse` driver shape, `json.c:78-83`). Trailing whitespace or
/// punctuation after the value is ignored, like the upstream driver, which
/// never checks the end pointer (`json.c:74-95`); alphanumeric tails are a
/// documented divergence (see the header CUT bullet).
fn parse_json(src: &str) -> Result<EngineNode, ParseError> {
    Parser::new(src).value(MAX_JSON_DEPTH)
}

/// Serialize a node (`json_write`, `misc/json.c:294-357`, `indent == -1`).
fn write_json(node: &EngineNode) -> String {
    let mut out = String::new();
    append_node(&mut out, node);
    out
}

fn append_node(out: &mut String, node: &EngineNode) {
    match node {
        EngineNode::Null => out.push_str("null"),
        EngineNode::Flag(true) => out.push_str("true"),
        EngineNode::Flag(false) => out.push_str("false"),
        EngineNode::Int64(v) => out.push_str(&v.to_string()),
        // `%f`: always 6 decimals (`misc/json.c:308`).
        EngineNode::Double(v) => out.push_str(&format!("{v:.6}")),
        EngineNode::String(s) => append_str(out, s),
        EngineNode::Array(items) => {
            out.push('[');
            for (n, item) in items.iter().enumerate() {
                if n > 0 {
                    out.push(',');
                }
                append_node(out, item);
            }
            out.push(']');
        }
        EngineNode::Map(pairs) => {
            out.push('{');
            for (n, (k, v)) in pairs.iter().enumerate() {
                if n > 0 {
                    out.push(',');
                }
                append_str(out, k);
                out.push(':');
                append_node(out, v);
            }
            out.push('}');
        }
    }
}

/// Quoted string escaping (`write_json_str`, `misc/json.c:258-283`):
/// `"`/`\` escaped, `< 0x20` via short escapes or `\u00xx` (lowercase hex,
/// `%04x` parity), everything else raw (multibyte UTF-8 passes through).
fn append_str(out: &mut String, s: &str) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
}

/// One `entries[]` row (`json.c:41-72`): source plus, unless `expect_fail`,
/// the exact re-serialized text and the deep-compared node.
struct Entry {
    src: String,
    out_txt: Option<String>,
    out_data: Option<EngineNode>,
}

impl Entry {
    fn ok(src: impl Into<String>, out_txt: impl Into<String>, out_data: EngineNode) -> Self {
        Self {
            src: src.into(),
            out_txt: Some(out_txt.into()),
            out_data: Some(out_data),
        }
    }

    fn fail(src: impl Into<String>) -> Self {
        Self {
            src: src.into(),
            out_txt: None,
            out_data: None,
        }
    }
}

fn int(v: i64) -> EngineNode {
    EngineNode::Int64(v)
}
fn float(v: f64) -> EngineNode {
    EngineNode::Double(v)
}
fn text(s: &str) -> EngineNode {
    EngineNode::String(s.to_owned())
}
fn flag(v: bool) -> EngineNode {
    EngineNode::Flag(v)
}

/// The upstream driver body (`json.c:76-93`): parse, re-serialize to the
/// exact `out_txt`, deep-compare. The case source rides on every assert
/// (the `print_conversion`-style case logging the ledger requires).
#[track_caller]
fn check_entry(e: &Entry) {
    match parse_json(&e.src) {
        Err(err) => {
            assert!(
                e.out_txt.is_none(),
                "row {:?} must parse, got {err}",
                e.src
            );
        }
        Ok(node) => {
            let want_txt = e
                .out_txt
                .as_ref()
                .unwrap_or_else(|| panic!("row {:?} must fail, parsed as {node:?}", e.src));
            let want_node = e.out_data.clone().unwrap();
            assert_eq!(
                node.depth(),
                want_node.depth(),
                "row {:?} nesting depth",
                e.src
            );
            let got_txt = write_json(&node);
            assert_eq!(&got_txt, want_txt, "row {:?} re-serialization", e.src);
            assert_eq!(node, want_node, "row {:?} deep-compare", e.src);
        }
    }
}

#[test]
fn scalars_match_json_c_42_50() {
    for e in [
        Entry::ok("null", "null", EngineNode::Null),
        Entry::ok("true", "true", flag(true)),
        Entry::ok("false", "false", flag(false)),
        // Leading/trailing whitespace is skipped (`json.c:80`).
        Entry::ok("  123  ", "123", int(123)),
        // `%f` write pins 6 decimals (`json.c:47`).
        Entry::ok("123.25", "123.250000", float(123.25)),
        // Escapes decode, `/` writes back raw (`json.c:49`). Built from
        // parts: the C `#`-stringize keeps every backslash literal, so the
        // JSON text holds `\n`, `\\`, `\/`, `\\`, `\"` in that order and the
        // value is `a`, NL, `\`, `/`, `\`, `"`. Each Rust piece below names
        // exact characters (`"\\\\"` = two backslash chars, etc.).
        Entry::ok(
            ["\"a", "\\n", "\\\\", "\\/", "\\\\", "\\\"", "\""].concat(),
            ["\"a", "\\n", "\\\\", "/", "\\\\", "\\\"", "\""].concat(),
            text(&["a\n", "\\", "/", "\\", "\""].concat()),
        ),
        // `\u2c29` → U+2C29, written back as raw UTF-8, byte-exact.
        Entry::ok("\"a\\u2c29\"", "\"aⰩ\"", text("aⰩ")),
    ] {
        check_entry(&e);
    }
    // The Ⱙ row must survive byte-exact (3-byte UTF-8 E2 B0 A9).
    let node = parse_json("\"a\\u2c29\"").unwrap();
    assert_eq!(write_json(&node).as_bytes(), "\"aⰩ\"".as_bytes());
}

#[test]
fn arrays_match_json_c_51_54() {
    for e in [
        Entry::ok(
            "[1,2,3]",
            "[1,2,3]",
            EngineNode::Array(vec![int(1), int(2), int(3)]),
        ),
        Entry::ok("[ ]", "[]", EngineNode::Array(vec![])),
        Entry::fail("[1,,2]"),
        Entry::fail("[,]"),
    ] {
        check_entry(&e);
    }
}

#[test]
fn maps_match_json_c_56_60() {
    for e in [
        Entry::ok(
            "{\"a\":1, \"b\":2}",
            "{\"a\":1,\"b\":2}",
            EngineNode::Map(vec![
                ("a".to_owned(), int(1)),
                ("b".to_owned(), int(2)),
            ]),
        ),
        Entry::ok("{ }", "{}", EngineNode::Map(vec![])),
        Entry::fail("{\"a\":b}"),
        Entry::fail("{1a:\"b\"}"),
    ] {
        check_entry(&e);
    }
}

#[test]
fn scalar_failures_match_json_c_45_46() {
    for e in [Entry::fail(""), Entry::fail("abc")] {
        check_entry(&e);
    }
}

#[test]
fn non_standard_extensions_match_json_c_63_71() {
    for e in [
        // Trailing comma (`misc/json.c:25`).
        Entry::ok("[1,2,]", "[1,2]", EngineNode::Array(vec![int(1), int(2)])),
        // Bare keys (`misc/json.c:27-29`).
        Entry::ok(
            "{a:\"b\"}",
            "{\"a\":\"b\"}",
            EngineNode::Map(vec![("a".to_owned(), text("b"))]),
        ),
        // `=` separator (`misc/json.c:26`).
        Entry::ok(
            "{a=\"b\"}",
            "{\"a\":\"b\"}",
            EngineNode::Map(vec![("a".to_owned(), text("b"))]),
        ),
        Entry::ok(
            "{a =\"b\"}",
            "{\"a\":\"b\"}",
            EngineNode::Map(vec![("a".to_owned(), text("b"))]),
        ),
        Entry::ok(
            "{_a12=\"b\"}",
            "{\"_a12\":\"b\"}",
            EngineNode::Map(vec![("_a12".to_owned(), text("b"))]),
        ),
    ] {
        check_entry(&e);
    }
}

#[test]
fn nesting_depth_is_bounded_like_max_json_depth() {
    // `MAX_JSON_DEPTH` is 50 (`misc/json.h:21`); deeper nesting fails
    // instead of recursing without bound.
    let deep = format!("{}{}{}", "[".repeat(60), "1", "]".repeat(60));
    assert_eq!(
        Parser::new(&deep).value(MAX_JSON_DEPTH),
        Err(ParseError::DepthExceeded),
        "60-deep nesting must exceed the depth budget"
    );
    let ok = format!("{}{}{}", "[".repeat(10), "1", "]".repeat(10));
    assert!(
        Parser::new(&ok).value(MAX_JSON_DEPTH).is_ok(),
        "10-deep nesting must parse"
    );
}

#[test]
fn trailing_input_and_alnum_tail_semantics() {
    // The upstream driver never checks the end pointer (`json.c:78-83`):
    // leading whitespace is skipped and anything after the value is
    // ignored. This port matches for whitespace/punctuation tails …
    for (src, want) in [
        ("123   ", int(123)),
        ("null ", EngineNode::Null),
        ("[1,2] ", EngineNode::Array(vec![int(1), int(2)])),
        ("1,", int(1)),
    ] {
        assert_eq!(parse_json(src).unwrap(), want, "tail of {src:?} ignored");
    }
    // … but DIVERGES on alphanumeric tails: upstream's `strtoll`/`strtod`
    // prefix scan (`misc/json.c:223`) consumes a numeric prefix out of an
    // alphanumeric tail (`"123abc"` → `123`), while this port scans the
    // whole alphanumeric token and rejects it.
    assert!(
        parse_json("123abc").is_err(),
        "alnum tail is a parse error here, not a strtoll prefix"
    );
    // Same divergence for the base-0 quirk: upstream reads `0x10` as hex
    // 16; this port accepts decimal ints (plus general floats) only.
    assert!(
        parse_json("0x10").is_err(),
        "hex ints are not accepted here"
    );
}

#[test]
fn parsed_fixture_depths_are_exact() {
    // `EngineNode::depth`: scalars are 0, one-level collections are 1.
    for (src, want_depth) in [
        ("null", 0),
        ("true", 0),
        ("123", 0),
        ("\"a\"", 0),
        ("[1,2,3]", 1),
        ("[ ]", 1),
        ("{\"a\":1}", 1),
        ("{ }", 1),
        ("[[1]]", 2),
        ("{\"a\":[1]}", 2),
    ] {
        let node = parse_json(src).unwrap();
        assert_eq!(node.depth(), want_depth, "depth of {src:?}");
    }
}
