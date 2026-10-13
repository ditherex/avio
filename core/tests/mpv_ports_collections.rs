//! Port of mpv's `linked-list` test (`../mpv/test/linked_list.c:1-160`).
//!
//! Upstream registers the test as `test('linked-list', linked_list)` in
//! `../mpv/test/meson.build:112-113`. It exercises the intrusive `LL_*`
//! macros (`../mpv/misc/linked_list.h`: `LL_APPEND`, `LL_PREPEND`,
//! `LL_INSERT_BEFORE`, `LL_INSERT_AFTER`, `LL_REMOVE`, `LL_CLEAR`) through
//! append/prepend/insert/remove/clear sequences, checking the expected order
//! after every step (`linked_list.c:74-158`: `1`, `1,2`, `1,2,4`,
//! `3,5,6,1,4,2`, …) with head/tail/prev/next invariant checks
//! (`do_check_list`, `:22-56`).
//!
//! Per the ledger (§2 row 5) the macros are NEVER transliterated into Rust.
//! The survey found no intrusive/ordering-sensitive container in `core`:
//!
//! * `PlaylistQueue` (`core/src/playlist.rs:20-96`) is `Vec`-backed with
//!   `append` / `replace_current` / `move_to` / `clear` / `get` — no prepend,
//!   no positional insert, no remove.
//! * `EventBus` (`core/src/event.rs`) is an append-only FIFO channel with
//!   push-time mask filtering and overflow marking.
//!
//! So this file ports the sequences as **ordering-behavior tests of the real
//! containers**: append/clear/rebuild order on the queue, positional
//! navigation over queue content matching upstream's longest expected order,
//! FIFO delivery order on the bus, and per-step pos/len/current invariant
//! checks (the `do_check_list` analog).
//!
//! CUT (DONE-dropped per the ledger, with reasons):
//!
//! * `LL_PREPEND` sequences (`:87-96`): `PlaylistQueue` has no prepend; the
//!   rebuild below appends instead, so the resulting order (`4,2,1`) differs
//!   from upstream (`1,2,4`) — asserted as OUR order, divergence noted.
//! * `LL_INSERT_BEFORE` / `LL_INSERT_AFTER` sequences (`:99-116`, `:141-158`,
//!   incl. the `3,5,6,1,4,2` → `3,4,5,2,1,6` chains): no positional-insert
//!   analog in either container. The *content* `[3,5,6,1,4,2]` reappears as
//!   queue navigation data, not as insert ops.
//! * `LL_REMOVE` sequences (`:117-140`): no remove analog (`PlaylistQueue`
//!   only empties via `clear`). Pointer-identity removal has no VLSI here.
//! * `STUPID_SHIT` address-warming helper (`:16-20`): `-Waddress` warning
//!   workaround, meaningless in Rust.
//! * NULL head/tail pointer invariants: mapped to `pos`/`len`/`current`
//!   consistency checks (see `assert_queue`).

use engine_core::{EngineEvent, EventBus, PlaylistQueue, PropertyKind};

/// `do_check_list` analog (`linked_list.c:22-56`): pos/len/current/get must
/// agree after every mutation. `want` holds the full expected order.
#[track_caller]
fn assert_queue(queue: &PlaylistQueue, want: &[&str]) {
    assert_eq!(queue.len(), want.len(), "len must match expected order");
    assert_eq!(
        queue.pos(),
        if want.is_empty() { None } else { Some(0) },
        "fresh queue sits at pos 0 (None when empty)"
    );
    for (i, path) in want.iter().enumerate() {
        assert_eq!(
            queue.get(i).map(|e| e.path.as_str()),
            Some(*path),
            "entry {i} must be {path:?}"
        );
    }
    assert_eq!(
        queue.current().map(|e| e.path.as_str()),
        want.first().copied(),
        "current must be the head entry"
    );
}

#[test]
fn append_clear_rebuild_prepend_order_intentionally_divergent() {
    // `linked_list.c:74-86`: empty → APPEND 1 → [1] → APPEND 2 → [1,2] →
    // APPEND 4 → [1,2,4] → CLEAR → empty.
    let mut queue = PlaylistQueue::new();
    assert_queue(&queue, &[]);
    queue.append("1".into());
    assert_queue(&queue, &["1"]);
    queue.append("2".into());
    assert_queue(&queue, &["1", "2"]);
    queue.append("4".into());
    assert_queue(&queue, &["1", "2", "4"]);
    queue.clear();
    assert_queue(&queue, &[]);

    // `linked_list.c:87-96` shape (PREPEND 4,2,1 → [1,2,4]): no prepend
    // exists, so the rebuild appends instead — order is OUR order [4,2,1].
    // INTENTIONAL DIVERGENCE from upstream's [1,2,4] (see the header CUT
    // bullet): the test name carries the `_intentionally_divergent` suffix
    // so the split from upstream order reads at the call site, not just in
    // prose.
    queue.append("4".into());
    assert_queue(&queue, &["4"]);
    queue.append("2".into());
    assert_queue(&queue, &["4", "2"]);
    queue.append("1".into());
    assert_queue(&queue, &["4", "2", "1"]);
    queue.clear();
    assert_queue(&queue, &[]);
}

#[test]
fn queue_navigation_covers_upstream_longest_order() {
    // `linked_list.c:114-116` expected content [3,5,6,1,4,2], exercised here
    // as navigation data: every index resolves, `move_to` lands on it, and
    // out-of-bounds moves are rejected without moving `pos`.
    let mut queue = PlaylistQueue::new();
    for v in ["3", "5", "6", "1", "4", "2"] {
        queue.append(v.into());
    }
    assert_eq!(queue.len(), 6);
    for (i, want) in ["3", "5", "6", "1", "4", "2"].iter().enumerate() {
        let entry = queue.move_to(i);
        assert_eq!(
            entry.map(|e| e.path.as_str()),
            Some(*want),
            "move_to({i}) must land on {want:?}"
        );
        assert_eq!(queue.pos(), Some(i));
        assert_eq!(queue.current().map(|e| e.path.as_str()), Some(*want));
    }
    assert!(
        queue.move_to(6).is_none(),
        "move_to past the tail is rejected"
    );
    assert_eq!(queue.pos(), Some(5), "failed move must not move pos");
    assert!(queue.get(6).is_none(), "get past the tail is None");
}

#[test]
fn event_bus_preserves_fifo_push_order() {
    // The bus is the append-only ordered container: pushes must deliver in
    // push order (the ordering property the LL sequences pin down).
    let bus = EventBus::new(8);
    for id in [3u64, 5, 6, 1, 4, 2] {
        bus.push(EngineEvent::PropertyChanged {
            id,
            kind: PropertyKind::Volume,
            value: id as f64,
        });
    }
    let mut got = Vec::new();
    while let Some(ev) = bus.try_recv() {
        match ev {
            EngineEvent::PropertyChanged { id, .. } => got.push(id),
            other => panic!("expected PropertyChanged, got {other:?}"),
        }
    }
    assert_eq!(got, vec![3, 5, 6, 1, 4, 2], "bus must deliver FIFO");
}

#[test]
fn clear_then_singleton_matches_ll_tail_rows() {
    // `linked_list.c:134-140` shape: full drain back to empty, then a fresh
    // singleton behaves like a new list.
    let mut queue = PlaylistQueue::new();
    queue.append("1".into());
    queue.append("2".into());
    queue.append("4".into());
    queue.clear();
    assert_queue(&queue, &[]);
    queue.append("2".into());
    assert_queue(&queue, &["2"]);
    queue.clear();
    assert_queue(&queue, &[]);
}
