//! Port of mpv's `paths` test (`../mpv/test/paths.c:1-151`).
//!
//! Upstream registers the test as `test('paths', paths)` in
//! `../mpv/test/meson.build:129-132` (with `options/path.c` objects). The
//! exercised helpers actually live in `../mpv/misc/path_utils.h` /
//! `../mpv/misc/path_utils.c` (verified 2026-10-10): `mp_path_is_absolute`
//! (`path_utils.c:125-140`), `mp_path_join` (`:142-166`),
//! `mp_normalize_path` (URL/`-` passthrough + cwd-join + component walk,
//! `:185-260`; `..` resolves via `realpath`, `:247-261`), `mp_basename` /
//! `mp_dirname` (`:42-75`).
//!
//! What this file does: standalone Unix-only equivalents (no production path
//! helper exists in `core` — `std::path` covers the need, per the ledger)
//! running the exact Unix rows (`paths.c:46-56`, `:76-92`, `:106-142`),
//! plus a production-overlap test for `MediaInfo::filename`
//! (`core/src/property.rs:157-164`, the `mp_basename` analog with documented
//! divergences). The `getcwd`-relative `TEST_NORMALIZE(dst, "foo")` row
//! (`paths.c:81-91`) runs against an explicit tempdir cwd, never the real
//! CWD (ledger §2 row 8); the `..` row likewise uses created tempdirs so no
//! host path (`/usr/bin`) is assumed.
//!
//! CUT (deliberate, with reasons):
//!
//! * Every `#if HAVE_DOS_PATHS` row (`paths.c:57-74`, `:84-90`, `:94-106`,
//!   `:125-130`, `:143-148`): no Windows target.
//! * `mp_get_user_path` / config-dir machinery (`options/path.c:108-241`:
//!   `~`-expansion, `mp_find_config_file`): no config system in the product
//!   shape.
//! * `mp_path_exists` / `mp_isdir` / `mp_mkdirp`: filesystem probing, not
//!   pure path logic.

use std::path::PathBuf;

use engine_core::MediaInfo;

/// Unix `mp_path_is_absolute` (`path_utils.c:125-140`, non-DOS branch):
/// leading `/` only.
fn path_is_absolute(p: &str) -> bool {
    p.starts_with('/')
}

/// Unix `mp_path_join` (`path_utils.c:142-161`, non-DOS branch): empty
/// inputs pass through, absolute `p2` wins, else `/` is inserted unless
/// `p1` already ends with one.
fn path_join(p1: &str, p2: &str) -> String {
    if p1.is_empty() {
        return p2.to_owned();
    }
    if p2.is_empty() {
        return p1.to_owned();
    }
    if path_is_absolute(p2) {
        return p2.to_owned();
    }
    if p1.ends_with('/') {
        format!("{p1}{p2}")
    } else {
        format!("{p1}/{p2}")
    }
}

/// `mp_is_url` (`path_utils.c:289-305`): `scheme://` with an RFC3986-shaped
/// scheme (first char alphabetic, rest alnum or `.`/`-`/`+`).
fn is_url(p: &str) -> bool {
    let Some(sep) = p.find("://") else {
        return false;
    };
    if sep < 1 {
        return false;
    }
    let mut chars = p[..sep].chars();
    match chars.next() {
        Some(c) if c.is_ascii_alphabetic() => {}
        _ => return false,
    }
    chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '+'))
}

/// Unix `mp_normalize_path` (`path_utils.c:185-260`, non-DOS branch):
/// URLs and `-` pass through; relative paths join onto `cwd` (the injected
/// `mp_getcwd`); empty/`.` components collapse; the FIRST `..` resolves the
/// whole joined path via `realpath` (here `std::fs::canonicalize`),
/// falling back to the un-normalized path when resolution fails.
fn normalize_path(path: &str, cwd: &str) -> String {
    if is_url(path) || path == "-" {
        return path.to_owned();
    }
    let joined = if path_is_absolute(path) {
        path.to_owned()
    } else {
        path_join(cwd, path)
    };
    if joined.split('/').any(|c| c == "..") {
        return std::fs::canonicalize(&joined)
            .ok()
            .and_then(|p| p.into_os_string().into_string().ok())
            .unwrap_or(joined);
    }
    let mut out = String::new();
    for comp in joined.split('/') {
        match comp {
            "" | "." => {}
            c => {
                out.push('/');
                out.push_str(c);
            }
        }
    }
    if out.is_empty() {
        // `mp_normalize_path("/")` yields `""` upstream (empty-component
        // walk, no row pins it); `/` is the sane equivalent — noted.
        out.push('/');
    }
    out
}

/// Unix `mp_basename` (`path_utils.c:42-65`, non-DOS branch): text after
/// the last `/`, or the whole path.
fn basename(p: &str) -> &str {
    match p.rfind('/') {
        Some(i) => &p[i + 1..],
        None => p,
    }
}

/// Unix `mp_dirname` (`path_utils.c:67-75`): leading part through the final
/// separator, or `"."` when that would be empty.
fn dirname(p: &str) -> &str {
    let dir = &p[..p.len() - basename(p).len()];
    if dir.is_empty() {
        "."
    } else {
        dir
    }
}

/// Scratch dir for cwd-relative and `..` rows (created on demand, removed
/// best-effort at the end of each test that uses it).
fn scratch_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("avio-mpv-paths-{}-{tag}", std::process::id()));
    std::fs::create_dir_all(dir.join("a").join("b")).expect("scratch dirs");
    dir
}

fn drop_scratch(dir: &PathBuf) {
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn abs_rows_match_paths_c_46_47() {
    // `TEST_ABS` Unix rows only (`paths.c:46-47`).
    for (path, want) in [("/ab", true), ("ab", false)] {
        assert_eq!(path_is_absolute(path), want, "is_absolute({path:?})");
    }
}

#[test]
fn join_rows_match_paths_c_48_55() {
    // `TEST_JOIN` Unix rows (`paths.c:48-55`).
    for (a, b, want) in [
        ("", "", ""),
        ("a", "", "a"),
        ("/a", "", "/a"),
        ("", "b", "b"),
        ("", "/b", "/b"),
        ("ab", "cd", "ab/cd"),
        ("ab/", "cd", "ab/cd"),
        ("ab/", "/cd", "/cd"),
    ] {
        assert_eq!(path_join(a, b), want, "join({a:?}, {b:?})");
    }
}

// These two rows drive `..` through the `realpath`/canonicalize branch using
// a host tempdir as the cwd. `path_is_absolute` above is the POSIX
// `starts_with('/')` rule (upstream non-DOS branch), so a Windows cwd
// (`C:\...`) reads as *relative* and gets joined onto itself — a property of
// these test-local Unix helpers, not of the product (`core` has no path
// normalisation code; `std::path` covers the need, per the ledger §2 row 8).
// Upstream splits the same rows across `#if HAVE_DOS_PATHS`, and this file
// already CUTs every DOS row above ("no Windows target"), so the
// tempdir-dependent rows are Unix-gated for the same reason.
#[cfg(unix)]
#[test]
fn normalize_rows_match_paths_c_76_92_106_112() {
    // URL passthrough (`paths.c:76`) and absolute collapse rows (`:78`,
    // `:107-111`).
    for (path, want) in [
        ("https://foo", "https://foo"),
        ("/foo", "/foo"),
        ("/foo//bar", "/foo/bar"),
        ("/foo///bar", "/foo/bar"),
        ("/foo/bar/", "/foo/bar"),
        ("/foo/./bar", "/foo/bar"),
    ] {
        assert_eq!(
            normalize_path(path, "/cwd-unused"),
            want,
            "normalize({path:?})"
        );
    }
    // The `/usr/bin/..` → `/usr` row (`paths.c:78`-shape) resolves through
    // the real filesystem via the `realpath` branch, so it is rebuilt here
    // on a created temp tree (`<tmp>/usr/bin/..` → `<tmp>/usr`) instead of
    // depending on the host path.
    let usrdir = scratch_dir("usrbin");
    let bin_dotdot = format!("{}/usr/bin/..", usrdir.to_string_lossy());
    std::fs::create_dir_all(format!("{}/usr/bin", usrdir.to_string_lossy())).expect("usr/bin tree");
    assert_eq!(
        normalize_path(&bin_dotdot, "/cwd-unused"),
        format!("{}/usr", usrdir.to_string_lossy()),
        "created-tree /usr/bin/.. resolves to /usr"
    );
    drop_scratch(&usrdir);
    // `-` (stdin placeholder) passes through (`path_utils.c:190`).
    assert_eq!(normalize_path("-", "/cwd-unused"), "-");

    // `getcwd`-relative row (`paths.c:81-91` shape) with an injected
    // tempdir cwd instead of the real CWD.
    let dir = scratch_dir("rel");
    let cwd = dir.to_string_lossy().into_owned();
    assert_eq!(
        normalize_path("foo", &cwd),
        format!("{cwd}/foo"),
        "relative path joins onto the injected cwd"
    );
    drop_scratch(&dir);
}

#[cfg(unix)]
#[test]
fn normalize_dotdot_uses_created_tempdirs() {
    // `..` resolves via canonicalize (the `realpath` branch,
    // `path_utils.c:247-261`) — hermetic: the tree is created here.
    let dir = scratch_dir("dotdot");
    let cwd = dir.to_string_lossy().into_owned();
    assert_eq!(
        normalize_path(&format!("{cwd}/a/b/.."), &cwd),
        format!("{cwd}/a"),
        "a/b/.. resolves to a/"
    );
    // Unresolvable `..` falls back to the joined path unchanged
    // (`tmp_result ? tmp_result : path` parity).
    let missing = format!("{cwd}/avio-missing-sub/sub/..");
    assert_eq!(
        normalize_path(&missing, &cwd),
        missing,
        "unresolvable .. keeps the joined path"
    );
    drop_scratch(&dir);
}

#[test]
fn basename_rows_match_paths_c_114_124() {
    // `TEST_BASENAME` Unix rows (`paths.c:114-124`).
    for (path, want) in [
        ("/usr/local/bin", "bin"),
        ("/usr/local/", ""),
        ("/usr/", ""),
        ("/", ""),
        ("usr/local/bin", "bin"),
        ("usr/local/", ""),
        ("usr/", ""),
        ("usr", "usr"),
        ("", ""),
        (".", "."),
        ("..", ".."),
    ] {
        assert_eq!(basename(path), want, "basename({path:?})");
    }
}

#[test]
fn dirname_rows_match_paths_c_132_142() {
    // `TEST_DIRNAME` Unix rows (`paths.c:132-142`).
    for (path, want) in [
        ("/usr/local/bin", "/usr/local/"),
        ("/usr/local/", "/usr/local/"),
        ("/usr/", "/usr/"),
        ("/", "/"),
        ("usr/local/bin", "usr/local/"),
        ("usr/local/", "usr/local/"),
        ("usr/", "usr/"),
        ("usr", "."),
        ("", "."),
        (".", "."),
        ("..", "."),
    ] {
        assert_eq!(dirname(path), want, "dirname({path:?})");
    }
}

#[test]
fn production_filename_overlaps_basename_with_noted_divergences() {
    // `MediaInfo::filename` (`core/src/property.rs:157-164`) is the
    // production `mp_basename` analog. Shared rows agree with `basename`.
    let mut m = MediaInfo::default();
    for (path, want) in [
        ("/a/b/clip.mkv", "clip.mkv"),
        ("bare.webm", "bare.webm"),
        ("/usr/local/bin", "bin"),
    ] {
        m.path = path.into();
        assert_eq!(m.filename(), want, "filename({path:?})");
        assert_eq!(basename(path), want, "basename({path:?}) agrees");
    }
    // Divergences (documented, asserted as OUR behavior): `filename`
    // also splits on `\` so foreign paths resolve, and a trailing slash
    // falls back to the full path instead of `""`.
    m.path = "C:\\vids\\clip.mp4".into();
    assert_eq!(m.filename(), "clip.mp4");
    m.path = "/tmp/".into();
    assert_eq!(m.filename(), "/tmp/", "never empty, unlike basename");
    assert_eq!(basename("/tmp/"), "");
}
