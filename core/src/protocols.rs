//! S12b core foundation: custom stream-protocol registry.
//!
//! mpv precedent (verified 2026-10-10 against `../mpv`):
//!
//! * Callback shape: `include/mpv/stream_cb.h` — `read_fn` (`:106`, mandatory,
//!   `read(2)`-in-blocking-mode semantics, short reads allowed, 0 = EOF),
//!   `seek_fn` (`:121-126`, optional; mpv seeks to 0 right after open to probe
//!   seekability, `MPV_ERROR_UNSUPPORTED` when unseekable), `size_fn`
//!   (`:131-140`, optional, `MPV_ERROR_UNSUPPORTED` when unknown), `close_fn`
//!   (`:146-148`, mandatory — *"The close callback will terminate the stream
//!   instance"*), `cancel_fn` (`:153-155`, optional, called from a separate
//!   thread, must not block), the `mpv_stream_cb_info` table (`:169-190`),
//!   `open_fn` (`:208-215`, receives the full URI *with* protocol prefix,
//!   fills the table, `0` on success), and `mpv_stream_cb_add_ro` (`:233`).
//! * Registration: `player/client.c:2201-2240` — NULL `open_fn` rejected,
//!   duplicate protocol rejected (`MPV_ERROR_INVALID_PARAMETER`), protocol
//!   already served by a built-in stream rejected via `stream_has_proto`
//!   (`stream/stream.c:953-965`, `strcmp` per built-in protocol list), lookup
//!   by exact `strcmp` (`mp_streamcb_lookup`, `client.c:2242-2260`).
//! * Lifetime: *"A stream remains valid until its close callback has been
//!   called"* (`stream_cb.h:56-57`).
//!
//! Scope in this crate: registry + validation + handler/byte-source traits
//! only. **No in-tree handlers, no network code, no demux touch** —
//! `decode/` owns the demux hot path and the sequenced decode-side agent must
//! consult this registry at open time. Thread-safety contract for the
//! FFI/decode agents, in full:
//!
//! * [`ProtocolRegistry`] is an owned struct with no interior mutability:
//!   `register` takes `&mut self`, `lookup`/`open` take `&self`. Register on
//!   one thread (typically the API thread, behind the single session lock in
//!   `ffi/src/playback.rs`); if the registry must be visible to the demux
//!   thread, the session layer shares it behind its own lock (`Mutex` /
//!   `RwLock`) or an `Arc`. There is deliberately **no** `unregister` — mpv
//!   keeps callbacks *"registered until the mpv core is [terminated]"*
//!   (`stream_cb.h:224-226`), so removal races cannot exist.
//! * Handlers are `Send + Sync` and byte sources are `Send` because `open`
//!   runs on the demux thread while `register`/`lookup` may run on the API
//!   thread. Handler code must **never re-enter the engine ABI** from
//!   `open`/`read`/`seek` (mpv's no-lib-calls-from-callbacks rule) and must
//!   **never block indefinitely** (mpv's cancel-callback rule, applied here to
//!   every method: the demux thread cannot be held hostage).
//! * Dropping the [`ByteSource`] **is** close (the mandatory `close_fn`
//!   analog): handler authors implement cleanup in `Drop`. A source stays
//!   valid until dropped, mirroring `stream_cb.h:56-57`.
//! * Built-in collision: this registry knows no built-ins (in-tree handlers:
//!   none yet). The decode-side agent must ALSO reject at `register` — or at
//!   least refuse to prefer at `open` — any scheme its demux already serves,
//!   mirroring mpv's `stream_has_proto` check (`client.c:2216-2217`).

use std::collections::HashMap;
use std::sync::Arc;

/// Failure modes for protocol registration, lookup, open, and I/O.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProtocolError {
    /// Scheme violates the syntax rules (see [`validate_scheme`]).
    InvalidScheme,
    /// `register` found the scheme already present (mpv
    /// `MPV_ERROR_INVALID_PARAMETER` on duplicates, `client.c:2210-2216`).
    /// The previous handler is kept.
    AlreadyRegistered,
    /// No handler is registered for this (well-formed) scheme.
    UnknownScheme,
    /// The URL has no usable `scheme://` shape (missing separator or empty
    /// scheme). Checked before scheme syntax: `"://x"` is `InvalidUrl`, while
    /// `"1bad://x"` is [`ProtocolError::InvalidScheme`].
    InvalidUrl,
    /// The handler refused this URL (mpv `MPV_ERROR_LOADING_FAILED` from
    /// `open_fn`, `stream_cb.h:213-214`).
    OpenFailed,
    /// A `read` failed (mpv surfaces read errors as demux failure; the byte
    /// count contract — short reads allowed, 0 = EOF — lives on
    /// [`ByteSource::read`]).
    ReadFailed,
    /// A `seek` failed or the source is unseekable (mpv
    /// `MPV_ERROR_UNSUPPORTED` from `seek_fn`, `stream_cb.h:121-126`).
    SeekFailed,
}

impl std::fmt::Display for ProtocolError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidScheme => write!(f, "invalid protocol scheme"),
            Self::AlreadyRegistered => write!(f, "protocol already registered"),
            Self::UnknownScheme => write!(f, "unknown protocol scheme"),
            Self::InvalidUrl => write!(f, "invalid URL"),
            Self::OpenFailed => write!(f, "protocol handler refused the URL"),
            Self::ReadFailed => write!(f, "stream read failed"),
            Self::SeekFailed => write!(f, "stream seek failed or unsupported"),
        }
    }
}

impl std::error::Error for ProtocolError {}

/// Validate a protocol scheme for [`ProtocolRegistry::register`].
///
/// Rules (URI-scheme syntax, RFC 3986 §3.1, tightened to one spelling):
///
/// * non-empty, first byte ASCII lowercase alpha (`a`–`z`);
/// * remaining bytes ASCII lowercase alphanumeric or `+`, `-`, `.`.
///
/// Uppercase is rejected rather than folded: mpv matches protocols with
/// `strcmp` (`client.c:2212`, `stream.c:963`), so `Foo` and `foo` are
/// different protocols there and would be different registrations here —
/// forcing lowercase keeps one canonical spelling per protocol instead of two
/// confusing entries.
pub fn validate_scheme(scheme: &str) -> Result<(), ProtocolError> {
    let mut bytes = scheme.bytes();
    match bytes.next() {
        Some(b'a'..=b'z') => {}
        _ => return Err(ProtocolError::InvalidScheme),
    }
    if bytes.all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'+' | b'-' | b'.')) {
        Ok(())
    } else {
        Err(ProtocolError::InvalidScheme)
    }
}

/// Split `scheme://rest`, validating the scheme.
///
/// Returns `(scheme, rest-after-` `"://"`)`. The scheme keeps its exact bytes
/// (no case folding — see [`validate_scheme`]). Errors: [`ProtocolError::InvalidUrl`]
/// when there is no `"://"` separator or the scheme is empty;
/// [`ProtocolError::InvalidScheme`] when the scheme is non-empty but
/// ill-formed.
pub fn split_scheme(url: &str) -> Result<(&str, &str), ProtocolError> {
    match url.find("://") {
        Some(i) => {
            let (scheme, rest) = url.split_at(i);
            if scheme.is_empty() {
                return Err(ProtocolError::InvalidUrl);
            }
            validate_scheme(scheme)?;
            Ok((scheme, &rest[3..]))
        }
        None => Err(ProtocolError::InvalidUrl),
    }
}

/// An open custom-protocol stream: the `read`/`seek`/`size` side of
/// `mpv_stream_cb_info` (`stream_cb.h:169-190`).
///
/// Object-safe so handlers return `Box<dyn ByteSource>`. Dropping the source
/// **is** close (the mandatory `close_fn` analog — implement cleanup in
/// `Drop`); a source is valid until dropped (`stream_cb.h:56-57`).
///
/// All methods run on the demux thread: never re-enter the engine ABI, never
/// block indefinitely (see the module-level contract).
pub trait ByteSource: Send {
    /// Read up to `buf.len()` bytes, returning the count (the `read_fn`
    /// analog, `stream_cb.h:106`: `read(2)`-in-blocking-mode semantics —
    /// short reads allowed, **`0` means EOF**). Errors as
    /// [`ProtocolError::ReadFailed`].
    fn read(&mut self, buf: &mut [u8]) -> Result<usize, ProtocolError>;

    /// Seek to an absolute byte offset (the `seek_fn` analog,
    /// `stream_cb.h:121-126`). Defaults to [`ProtocolError::SeekFailed`):
    /// unseekable unless overridden — mpv likewise treats a missing/failed
    /// seek as unsupported, probed by a seek-to-0 right after open.
    fn seek(&mut self, _offset: u64) -> Result<(), ProtocolError> {
        Err(ProtocolError::SeekFailed)
    }

    /// Total size in bytes, or `None` when unknown (the `size_fn` analog,
    /// `stream_cb.h:131-140`: optional, unknown-size is a normal case, not an
    /// error).
    fn size(&self) -> Option<u64> {
        None
    }

    /// Interrupt any current or future `read`/`seek` (the `cancel_fn` analog,
    /// `stream_cb.h:153-155`, since API 1.106).
    ///
    /// mpv calls this from a separate thread and it must not block; here the
    /// demux layer calls it (on the demux thread) when shutdown is observed
    /// *before* issuing a read, then aborts the read with `AVERROR_EXIT`.
    /// A provider blocked *inside* a read cannot be preempted without a
    /// helper thread (which the one-threading-model rule forbids), so
    /// providers must keep reads short or self-interrupting — `cancel` is
    /// best-effort, exactly like mpv's. Defaults to a no-op (pure in-memory
    /// sources need nothing).
    fn cancel(&self) {}
}

/// A custom-protocol handler factory: the `open_fn` side of
/// `mpv_stream_cb_info` (`stream_cb.h:208-215`).
///
/// `Send + Sync` because `open` runs on the demux thread while registration
/// lives on the API thread. Like mpv's `open_fn`, `open` receives the **full
/// URL with protocol prefix** and fills in per-stream state by returning a
/// source with its own callbacks (here: a trait object instead of a callback
/// table, so each stream instance can still carry different behavior).
pub trait ProtocolHandler: Send + Sync {
    /// Open `url` (full URL, prefix included). `Err(ProtocolError::OpenFailed)`
    /// — or a more specific variant — refuses the URL (mpv
    /// `MPV_ERROR_LOADING_FAILED`).
    fn open(&self, url: &str) -> Result<Box<dyn ByteSource>, ProtocolError>;
}

/// Scheme → handler registry (S12b core).
///
/// Owned struct, no threads, no globals. `register` takes `&mut self`;
/// `lookup`/`open` take `&self`. See the module-level thread-safety contract
/// for how the FFI/decode agents must share this with the demux thread.
#[derive(Default)]
pub struct ProtocolRegistry {
    handlers: HashMap<String, Arc<dyn ProtocolHandler>>,
}

impl ProtocolRegistry {
    /// Empty registry with no handlers (in-tree handlers: none yet — the
    /// decode-side agent consults this at demux-open time).
    pub fn new() -> Self {
        Self {
            handlers: HashMap::new(),
        }
    }

    /// Register `handler` for `scheme` (the `mpv_stream_cb_add_ro` analog,
    /// `stream_cb.h:233`, `client.c:2201-2240`).
    ///
    /// Validates syntax ([`validate_scheme`]); rejects duplicates, keeping the
    /// previous handler ([`ProtocolError::AlreadyRegistered`]). No removal API
    /// by design (mpv parity — see the module docs). The decode-side agent
    /// must additionally reject schemes its demux already serves
    /// (`stream_has_proto`, `client.c:2216-2217`).
    pub fn register(
        &mut self,
        scheme: &str,
        handler: Arc<dyn ProtocolHandler>,
    ) -> Result<(), ProtocolError> {
        validate_scheme(scheme)?;
        if self.handlers.contains_key(scheme) {
            return Err(ProtocolError::AlreadyRegistered);
        }
        self.handlers.insert(scheme.to_owned(), handler);
        Ok(())
    }

    /// Look up the handler for `scheme` (exact bytes, no case folding — mpv
    /// `mp_streamcb_lookup`, `client.c:2242-2260`). Returns `None` on a miss.
    pub fn lookup(&self, scheme: &str) -> Option<Arc<dyn ProtocolHandler>> {
        self.handlers.get(scheme).cloned()
    }

    /// Whether `scheme` (exact bytes) is registered.
    pub fn contains(&self, scheme: &str) -> bool {
        self.handlers.contains_key(scheme)
    }

    /// Number of registered schemes.
    pub fn scheme_count(&self) -> usize {
        self.handlers.len()
    }

    /// Open `url` through its scheme's handler: split + validate
    /// ([`split_scheme`]), look up ([`ProtocolError::UnknownScheme`] on miss),
    /// then delegate to [`ProtocolHandler::open`] with the **full URL**.
    pub fn open(&self, url: &str) -> Result<Box<dyn ByteSource>, ProtocolError> {
        let (scheme, _) = split_scheme(url)?;
        let handler = self
            .handlers
            .get(scheme)
            .ok_or(ProtocolError::UnknownScheme)?;
        handler.open(url)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    /// Canned-byte source: returns `data` once, then EOF (0).
    struct Canned {
        data: Vec<u8>,
        pos: usize,
    }

    impl ByteSource for Canned {
        fn read(&mut self, buf: &mut [u8]) -> Result<usize, ProtocolError> {
            let rest = &self.data[self.pos..];
            let n = rest.len().min(buf.len());
            buf[..n].copy_from_slice(&rest[..n]);
            self.pos += n;
            Ok(n)
        }
    }

    /// Handler recording the exact URL it was opened with.
    struct Stub {
        data: Vec<u8>,
        seen: Mutex<Vec<String>>,
    }

    impl Stub {
        fn new(data: &[u8]) -> Self {
            Self {
                data: data.to_vec(),
                seen: Mutex::new(Vec::new()),
            }
        }
    }

    impl ProtocolHandler for Stub {
        fn open(&self, url: &str) -> Result<Box<dyn ByteSource>, ProtocolError> {
            self.seen.lock().unwrap().push(url.to_owned());
            Ok(Box::new(Canned {
                data: self.data.clone(),
                pos: 0,
            }))
        }
    }

    struct Refuser;

    impl ProtocolHandler for Refuser {
        fn open(&self, _url: &str) -> Result<Box<dyn ByteSource>, ProtocolError> {
            Err(ProtocolError::OpenFailed)
        }
    }

    #[test]
    fn scheme_validation_edges() {
        for ok in ["foo", "a", "x1", "my-proto+v2.0", "a.b-c+d9", "z9+z9.z-z9"] {
            assert!(validate_scheme(ok).is_ok(), "{ok:?}");
        }
        for bad in [
            "",
            "1abc",  // must start with alpha
            "+abc",  // must start with alpha
            "-abc",  // must start with alpha
            ".abc",  // must start with alpha
            "UPPER", // lowercase-only canonical spelling
            "Foo",   // mixed case rejected
            "has space",
            "with/slash",
            "with:colon",
            "with?query",
            "under_score", // RFC 3986 scheme has no '_'
            "trail ",
            "é",
        ] {
            assert_eq!(
                validate_scheme(bad),
                Err(ProtocolError::InvalidScheme),
                "{bad:?}"
            );
        }
    }

    #[test]
    fn split_scheme_edges() {
        assert_eq!(split_scheme("foo://bar/baz"), Ok(("foo", "bar/baz")));
        assert_eq!(split_scheme("foo://"), Ok(("foo", "")));
        assert_eq!(split_scheme("a+b.c-d://x"), Ok(("a+b.c-d", "x")));
        // "://" inside the rest is fine — split at the first separator.
        assert_eq!(split_scheme("foo://a://b"), Ok(("foo", "a://b")));
        assert_eq!(split_scheme(""), Err(ProtocolError::InvalidUrl));
        assert_eq!(split_scheme("noscheme"), Err(ProtocolError::InvalidUrl));
        assert_eq!(split_scheme("foo:/single"), Err(ProtocolError::InvalidUrl));
        assert_eq!(split_scheme("://x"), Err(ProtocolError::InvalidUrl));
        assert_eq!(split_scheme("1bad://x"), Err(ProtocolError::InvalidScheme));
        assert_eq!(split_scheme("UPPER://x"), Err(ProtocolError::InvalidScheme));
    }

    #[test]
    fn register_lookup_and_dup() {
        let mut reg = ProtocolRegistry::new();
        assert_eq!(reg.scheme_count(), 0);
        assert!(!reg.contains("demo"));
        assert!(reg.lookup("demo").is_none());

        let stub = Arc::new(Stub::new(b"hi"));
        reg.register("demo", stub.clone()).unwrap();
        assert!(reg.contains("demo"));
        assert_eq!(reg.scheme_count(), 1);
        assert!(reg.lookup("demo").is_some());
        // Lookup is exact bytes (mpv strcmp parity): no case folding.
        assert!(reg.lookup("DEMO").is_none());

        // Duplicate keeps the previous handler.
        let other = Arc::new(Stub::new(b"bye"));
        assert_eq!(
            reg.register("demo", other),
            Err(ProtocolError::AlreadyRegistered)
        );
        assert_eq!(reg.scheme_count(), 1);

        // Invalid schemes never enter the table.
        assert_eq!(
            reg.register("", stub.clone()),
            Err(ProtocolError::InvalidScheme)
        );
        assert_eq!(
            reg.register("1bad", stub.clone()),
            Err(ProtocolError::InvalidScheme)
        );
        assert_eq!(reg.scheme_count(), 1);
    }

    #[test]
    fn open_dispatches_full_url_and_reads_to_eof() {
        let mut reg = ProtocolRegistry::new();
        let stub = Arc::new(Stub::new(b"hello"));
        reg.register("demo", stub.clone()).unwrap();

        let mut src = reg.open("demo://host/path").unwrap();
        // Handler saw the full URL with prefix (mpv open_fn parity).
        assert_eq!(stub.seen.lock().unwrap().as_slice(), ["demo://host/path"]);

        let mut buf = [0u8; 64];
        let n = src.read(&mut buf).unwrap();
        assert_eq!(&buf[..n], b"hello");
        // EOF is 0, not an error.
        assert_eq!(src.read(&mut buf).unwrap(), 0);
        // Defaults: unseekable, unknown size (mpv missing-seek/size parity).
        assert_eq!(src.seek(0), Err(ProtocolError::SeekFailed));
        assert_eq!(src.size(), None);
    }

    #[test]
    fn open_miss_and_malformed_urls() {
        let mut reg = ProtocolRegistry::new();
        reg.register("demo", Arc::new(Stub::new(b"x"))).unwrap();
        assert_eq!(
            reg.open("other://x").map(|_| ()),
            Err(ProtocolError::UnknownScheme)
        );
        assert_eq!(
            reg.open("noscheme").map(|_| ()),
            Err(ProtocolError::InvalidUrl)
        );
        assert_eq!(reg.open("").map(|_| ()), Err(ProtocolError::InvalidUrl));
        assert_eq!(reg.open("://x").map(|_| ()), Err(ProtocolError::InvalidUrl));
        assert_eq!(
            reg.open("1bad://x").map(|_| ()),
            Err(ProtocolError::InvalidScheme)
        );
    }

    #[test]
    fn handler_refusal_propagates() {
        let mut reg = ProtocolRegistry::new();
        reg.register("nope", Arc::new(Refuser)).unwrap();
        assert_eq!(
            reg.open("nope://x").map(|_| ()),
            Err(ProtocolError::OpenFailed)
        );
    }

    #[test]
    fn seekable_source_override() {
        struct Seekable {
            len: u64,
            pos: u64,
        }
        impl ByteSource for Seekable {
            fn read(&mut self, buf: &mut [u8]) -> Result<usize, ProtocolError> {
                if self.pos >= self.len {
                    return Ok(0);
                }
                let n = ((self.len - self.pos) as usize).min(buf.len());
                buf[..n].fill(0xAB);
                self.pos += n as u64;
                Ok(n)
            }
            fn seek(&mut self, offset: u64) -> Result<(), ProtocolError> {
                if offset > self.len {
                    return Err(ProtocolError::SeekFailed);
                }
                self.pos = offset;
                Ok(())
            }
            fn size(&self) -> Option<u64> {
                Some(self.len)
            }
        }
        struct Factory;
        impl ProtocolHandler for Factory {
            fn open(&self, _url: &str) -> Result<Box<dyn ByteSource>, ProtocolError> {
                Ok(Box::new(Seekable { len: 10, pos: 0 }))
            }
        }
        let mut reg = ProtocolRegistry::new();
        reg.register("seek", Arc::new(Factory)).unwrap();
        let mut src = reg.open("seek://x").unwrap();
        assert_eq!(src.size(), Some(10));
        src.seek(0).unwrap(); // mpv's post-open seekability probe
        let mut buf = [0u8; 4];
        assert_eq!(src.read(&mut buf).unwrap(), 4);
        src.seek(8).unwrap();
        assert_eq!(src.read(&mut buf).unwrap(), 2);
        assert_eq!(src.read(&mut buf).unwrap(), 0);
        assert_eq!(src.seek(11), Err(ProtocolError::SeekFailed));
    }
}
