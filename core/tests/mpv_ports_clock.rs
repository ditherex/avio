//! Port of mpv's `timer` test (`../mpv/test/timer.c:1-40`, verified 2026-10-10).
//!
//! Upstream registers the test as `test('timer', timer)` in
//! `../mpv/test/meson.build:115-116`. It covers `osdep/timer.c`
//! (`mp_time_ns/sec`, `mp_time_ns_add` saturation):
//!
//! * Timekeeping block (`timer.c:13-26`): `mp_time_ns() >= 0`, advances across
//!   a 10 ms sleep, `mp_time_sec()` consistent with `MP_TIME_NS_TO_S`.
//! * Arithmetic block (`timer.c:31-36`): `mp_time_ns_add` saturation edges.
//!
//! What this file does:
//!
//! * The arithmetic block ports **exactly**: `time_ns_add` below replicates
//!   `mp_time_ns_add` (`../mpv/osdep/timer.c:58-68`) including the
//!   `MPCLAMP(timeout_sec * 1e9, -0x1p63, 0x1p63)` clamp, the `INT64_MAX`
//!   short-circuit, and the `<= -time_ns → 1` floor. Unit-word parity with
//!   `../mpv/osdep/timer.h:59-70` (`MP_TIME_S_TO_NS`, `MP_TIME_MS_TO_NS`,
//!   `MP_TIME_NS_TO_S`) is pinned as constants. It lives here (not in
//!   `core/src/`) because `core` owns an `Instant`-based wall clock, not an
//!   `int64`-ns deadline clock — per the ledger there is no production
//!   `mp_time_ns_add` analog to test.
//! * The timekeeping block ports as **loose bounds** against the real
//!   production clock (`core/src/clock.rs:20-28`, `monotonic_us`/
//!   `monotonic_ns`): now ≥ 0, later > earlier across a sleep, us/ns
//!   consistent. No sleep-*duration* asserts (flaky under parallel
//!   `cargo test` — ledger §2 row 6).
//!
//! CUT (deliberate, with reasons):
//!
//! * Exact sleep-duration asserts (`timer.c:17-25` sleeps 10 ms twice and only
//!   asserts ordering — we keep the sleeps but assert ordering only).
//! * `mp_time_ns_from_raw_time`, `mp_raw_time_ns`, Darwin/Windows hires timers
//!   (`osdep/timer.h:33-56`) — OS-backend internals; `Instant` owns this.
//! * `mp_time_init` — no init step exists for `Instant`-based clocks.

use std::time::Duration;

use engine_core::{monotonic_ns, monotonic_us};

/// Nanoseconds per second (`MP_TIME_S_TO_NS`, `osdep/timer.h:59`).
const NS_PER_S: i64 = 1_000_000_000;
/// Nanoseconds per millisecond (`MP_TIME_MS_TO_NS`, `osdep/timer.h:60`).
const NS_PER_MS: i64 = 1_000_000;

/// Standalone equivalent of mpv's `mp_time_ns_add`
/// (`../mpv/osdep/timer.c:58-68`, verified 2026-10-10).
///
/// Adds `timeout_sec` seconds to an `int64` nanosecond timestamp with
/// saturation: clamps the scaled delta to `[-2^63, 2^63]`, returns
/// `i64::MAX` on positive overflow, and floors at `1` (never returns a
/// negative or zero time — upstream `mp_assert(time_ns > 0)` precondition,
/// kept here as `debug_assert`).
fn time_ns_add(time_ns: i64, timeout_sec: f64) -> i64 {
    debug_assert!(
        time_ns > 0,
        "mpv precondition: time_ns is strictly positive"
    );
    const TWO_POW_63: f64 = 9_223_372_036_854_775_808.0; // 0x1p63
    let t = (timeout_sec * 1_000_000_000.0).clamp(-TWO_POW_63, TWO_POW_63);
    let ti = if t >= TWO_POW_63 { i64::MAX } else { t as i64 };
    if ti > i64::MAX - time_ns {
        return i64::MAX;
    }
    if ti <= -time_ns {
        return 1;
    }
    time_ns + ti
}

#[test]
fn unit_macros_match_mpv_timer_h() {
    // Factor definitions (`osdep/timer.h:59-61`): pin the values themselves,
    // not arithmetic identities over them.
    assert_eq!(NS_PER_S, 1_000_000_000, "MP_TIME_S_TO_NS factor");
    assert_eq!(NS_PER_MS, 1_000_000, "MP_TIME_MS_TO_NS factor");
    assert_eq!(NS_PER_S, 1_000 * NS_PER_MS, "s/ms factors agree");
    // The exact macro applications the `timer.c` rows depend on: the 10 ms
    // sleeps (`timer.c:17,22`), the +1 s / −20 s arithmetic edges (`:31,35`),
    // and the ns→s division (`:25`).
    assert_eq!(10 * NS_PER_MS, 10_000_000, "MP_TIME_MS_TO_NS(10)");
    assert_eq!(20 * NS_PER_S, 20_000_000_000, "MP_TIME_S_TO_NS(20)");
    assert_eq!(
        1_500_000_000i64 as f64 / NS_PER_S as f64,
        1.5,
        "MP_TIME_NS_TO_S"
    );
}

#[test]
fn arithmetic_block_matches_timer_c_31_36() {
    // `timer.c:31`: plain +1.0 s addition.
    let base: i64 = 123_456;
    assert_eq!(
        time_ns_add(base, 1.0),
        base + NS_PER_S,
        "+1.0s must add exactly 1e9 ns"
    );
    // `timer.c:32`: DBL_MAX saturates to INT64_MAX.
    assert_eq!(
        time_ns_add(base, f64::MAX),
        i64::MAX,
        "DBL_MAX must saturate to INT64_MAX"
    );
    // `timer.c:33`: hugely negative timeout floors at 1 (never ≤ 0).
    assert_eq!(
        time_ns_add(base, -1e13),
        1,
        "-1e13 s must floor at 1, never go negative"
    );
    // `timer.c:35-36`: overflow just below INT64_MAX saturates.
    let near_max: i64 = i64::MAX - 20 * NS_PER_S;
    assert_eq!(
        time_ns_add(near_max, 20.44),
        i64::MAX,
        "+20.44 s from INT64_MAX - 20 s must saturate"
    );
}

#[test]
fn timekeeping_block_loose_bounds_only() {
    // `timer.c:14-15` shape: the clock never reads negative.
    assert!(monotonic_ns() >= 0, "ns clock must be non-negative");
    assert!(monotonic_us() >= 0, "us clock must be non-negative");

    // `timer.c:17-20` shape: time advances across a sleep (ordering only —
    // no duration assert, per the flake rule).
    let now = monotonic_ns();
    std::thread::sleep(Duration::from_millis(10));
    let later = monotonic_ns();
    assert!(later > now, "ns clock must advance: {now} -> {later}");

    // `timer.c:24-25` shape: sec/ns-channel consistency. Our clock exposes
    // us + ns (no `mp_time_sec` analog); both derive from the same epoch,
    // so ns/1e9 and us/1e6 must agree within a generous bound.
    let us = monotonic_us() as f64 / 1_000_000.0;
    let ns = monotonic_ns() as f64 / 1_000_000_000.0;
    assert!(
        (ns - us).abs() < 0.05,
        "us ({us}) and ns ({ns}) channels must agree within 50 ms"
    );

    // Monotonicity across consecutive reads (no sleep): never backwards.
    let a_us = monotonic_us();
    let b_us = monotonic_us();
    assert!(b_us >= a_us, "us clock went backwards: {a_us} -> {b_us}");
}
