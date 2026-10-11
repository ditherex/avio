//! S10 pending async request table (`engine_command_async` family).
//!
//! Mirrors mpv's async dispatch posture (`player/client.c:1074-1084`
//! `run_async`, verified 2026-10-10) under the 2026-10-10 async gate
//! (`04-decisions.md`): validate + reserve-first on a table keyed by
//! `reply_userdata` (issue → pending → reply | abort), with the work
//! executing **synchronously inside the next `engine_wait_event` pump on the
//! waiting thread** (no new threads, ever).
//!
//! * [`AsyncOp`] is the validated, owned request body. Validation (pointers,
//!   UTF-8, node structure, known property) happens at *issue* time on the
//!   FFI layer; execution errors (unknown command, bad values, unavailable
//!   values) surface in the reply's error field — never as a second
//!   issue-time failure. A `CommandNode` inbound tree is already reduced to
//!   argv at issue, so the pump runs one command implementation (the gate's
//!   "never a second implementation of the operation").
//! * [`AsyncRequestTable`] is a FIFO of [`AsyncRequest`]. Multiple entries
//!   may share one `reply_userdata` (mpv aborts *all* matching ids,
//!   `client.h:1019-1045`); abort marks every matching **command** entry
//!   cancelled, and the pump drops cancelled entries without execution or
//!   reply. Property entries are never abortable (mpv registers no abort
//!   entries for property asyncs, `client.c:1253-1255` — aborting them is a
//!   silent no-op).
//! * **No ordering guarantees.** The pump drains FIFO today, but mpv states
//!   "asynchronous calls may be reordered arbitrarily" (`client.h:127-129`)
//!   and so do we: consumers match replies by `reply_userdata`, never by
//!   arrival order.
//!
//! Threading: the table lives in the FFI context and is touched only on the
//! calling thread (like `playlist` and the hook registry) — no lock, no
//! `Send`/`Sync` needs. The reply-slot reservation lives on [`crate::EventBus`]
//! (`reserve_reply` / `push_reply` / `cancel_reserve`), so a reservation is
//! always consumed exactly once: by the reply push, or by the abort/pump
//! drop.

use std::collections::VecDeque;

use crate::property::{PropertyKind, PropertyValue};

/// A validated async operation body (owned; issue-time validated).
#[derive(Debug, Clone)]
pub enum AsyncOp {
    /// `engine_command_async` / `engine_command_node_async` (the node form is
    /// reduced to argv at issue): run through the `engine_command` internals
    /// and reply `COMMAND_REPLY` with the status.
    Command {
        /// Joined-with-spaces at execution (the S3 join path).
        argv: Vec<String>,
    },
    /// `engine_set_property_async`: run through the `set_property` internals
    /// and reply `SET_PROPERTY_REPLY` with the status.
    SetProperty {
        /// Validated known at issue (`PropertyKind::from_name` is `Some`).
        name: String,
        /// Raw double (range/writability checked at execution).
        value: f64,
    },
    /// `engine_get_property_async`: read through the typed property readers
    /// and reply `GET_PROPERTY_REPLY` with the value (or a placeholder plus
    /// the error status when unavailable at execution).
    GetProperty {
        /// Validated known at issue.
        name: String,
        /// Resolved at issue so the reply carries its kind even when the
        /// value is unavailable at execution.
        kind: PropertyKind,
    },
}

/// Placeholder for a [`GetProperty`](AsyncOp::GetProperty) read that fails at
/// execution (the property became unavailable between issue and pump, e.g. a
/// session-less `time-pos` after `playlist-clear`).
///
/// Mirrors the sync channels: DOUBLE kinds read `-1.0` (the
/// `engine_get_property` unavailable sentinel), FLAG kinds read `false`,
/// STRING kinds read `""` — and NODE kinds read `""` too (there is no NODE
/// image in [`PropertyValue`]; the reply's nonzero error status carries the
/// truth and the flattening renders the empty string beside its `-1.0`
/// sentinel, exactly like a failed STRING read).
pub fn unavailable_placeholder(kind: PropertyKind) -> PropertyValue {
    match kind.format() {
        crate::property::PropertyFormat::String => PropertyValue::String(String::new()),
        crate::property::PropertyFormat::Flag => PropertyValue::Flag(false),
        crate::property::PropertyFormat::Double => PropertyValue::Double(-1.0),
        crate::property::PropertyFormat::Node => PropertyValue::String(String::new()),
    }
}

/// One pending async request.
#[derive(Debug, Clone)]
pub struct AsyncRequest {
    /// Echoed in the reply event (mpv `reply_userdata`; 0 is legal but
    /// non-replies carry 0 too — consumers check the event id first,
    /// `client.h:117-125`).
    pub userdata: u64,
    /// Validated operation body.
    pub op: AsyncOp,
    /// Set by [`AsyncRequestTable::abort_commands`]; the pump drops cancelled
    /// entries without execution or reply.
    pub cancelled: bool,
}

impl AsyncRequest {
    /// New un-cancelled request.
    pub fn new(userdata: u64, op: AsyncOp) -> Self {
        Self {
            userdata,
            op,
            cancelled: false,
        }
    }

    /// Whether [`AsyncRequestTable::abort_commands`] can cancel this entry:
    /// command ops only (mpv aborts `command_async` / `command_node_async`,
    /// never property asyncs).
    pub fn is_command(&self) -> bool {
        matches!(self.op, AsyncOp::Command { .. })
    }
}

/// FIFO of pending async requests, keyed by `reply_userdata` for abort.
#[derive(Debug, Default)]
pub struct AsyncRequestTable {
    queue: VecDeque<AsyncRequest>,
}

impl AsyncRequestTable {
    /// Empty table.
    pub fn new() -> Self {
        Self {
            queue: VecDeque::new(),
        }
    }

    /// Enqueue an issue-time-validated request (infallible: the reply slot
    /// was already reserved, so accounting stays exact).
    pub fn push(&mut self, request: AsyncRequest) {
        self.queue.push_back(request);
    }

    /// Pop the oldest pending request (the pump drains oldest-first; still no
    /// ordering promise — see the module docs).
    pub fn pop_front(&mut self) -> Option<AsyncRequest> {
        self.queue.pop_front()
    }

    /// Mark every pending **command** entry with `userdata` cancelled (mpv
    /// `mpv_abort_async_command` parity: all matching ids, command-only,
    /// silent no-op for property/unknown ids). Returns the number of entries
    /// marked (idempotent: re-marking an already-cancelled entry counts
    /// again — abort is a signal, not a state transition).
    pub fn abort_commands(&mut self, userdata: u64) -> usize {
        let mut marked = 0;
        for req in self.queue.iter_mut() {
            if req.userdata == userdata && req.is_command() {
                req.cancelled = true;
                marked += 1;
            }
        }
        marked
    }

    /// Number of pending requests (executed + cancelled-awaiting-drop).
    pub fn len(&self) -> usize {
        self.queue.len()
    }

    /// Whether no request is pending.
    pub fn is_empty(&self) -> bool {
        self.queue.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn command(ud: u64, argv: &[&str]) -> AsyncRequest {
        AsyncRequest::new(
            ud,
            AsyncOp::Command {
                argv: argv.iter().map(|s| (*s).to_owned()).collect(),
            },
        )
    }

    fn set_prop(ud: u64, name: &str, value: f64) -> AsyncRequest {
        AsyncRequest::new(
            ud,
            AsyncOp::SetProperty {
                name: name.to_owned(),
                value,
            },
        )
    }

    fn get_prop(ud: u64, name: &str, kind: PropertyKind) -> AsyncRequest {
        AsyncRequest::new(
            ud,
            AsyncOp::GetProperty {
                name: name.to_owned(),
                kind,
            },
        )
    }

    #[test]
    fn issue_pop_fifo_matrix() {
        let mut table = AsyncRequestTable::new();
        assert!(table.is_empty());
        assert_eq!(table.len(), 0);
        table.push(command(1, &["set", "volume", "75"]));
        table.push(set_prop(1, "volume", 75.0));
        table.push(get_prop(2, "volume", PropertyKind::Volume));
        assert_eq!(table.len(), 3);
        assert!(matches!(
            table.pop_front().expect("first").op,
            AsyncOp::Command { .. }
        ));
        assert!(matches!(
            table.pop_front().expect("second").op,
            AsyncOp::SetProperty { .. }
        ));
        assert!(matches!(
            table.pop_front().expect("third").op,
            AsyncOp::GetProperty { .. }
        ));
        assert!(table.pop_front().is_none());
        assert!(table.is_empty());
    }

    #[test]
    fn abort_marks_commands_only() {
        let mut table = AsyncRequestTable::new();
        table.push(command(7, &["cycle", "mute"]));
        table.push(command(7, &["stop"]));
        table.push(set_prop(7, "mute", 1.0));
        table.push(get_prop(7, "mute", PropertyKind::Mute));
        table.push(command(8, &["stop"]));
        assert_eq!(table.abort_commands(7), 2);
        let flags: Vec<bool> = table.queue.iter().map(|r| r.cancelled).collect();
        assert_eq!(flags, vec![true, true, false, false, false]);
        // The other userdata is untouched.
        assert_eq!(table.abort_commands(9), 0);
    }

    #[test]
    fn double_abort_is_stable_and_unknown_is_noop() {
        let mut table = AsyncRequestTable::new();
        table.push(command(3, &["stop"]));
        assert_eq!(table.abort_commands(3), 1);
        // Second abort re-signals the same entry (still exactly one match,
        // no error, no removal — the pump owns the drop).
        assert_eq!(table.abort_commands(3), 1);
        assert_eq!(table.len(), 1);
        // Unknown ids are silent no-ops (mpv parity).
        assert_eq!(table.abort_commands(999_999), 0);
        assert_eq!(table.len(), 1);
    }

    #[test]
    fn shared_userdata_aborts_all_matching() {
        let mut table = AsyncRequestTable::new();
        table.push(command(5, &["stop"]));
        table.push(command(5, &["stop"]));
        table.push(command(5, &["stop"]));
        assert_eq!(table.abort_commands(5), 3);
        assert!(table.queue.iter().all(|r| r.cancelled));
    }

    #[test]
    fn unavailable_placeholders_mirror_sync_sentinels() {
        assert_eq!(
            unavailable_placeholder(PropertyKind::Volume),
            PropertyValue::Double(-1.0)
        );
        assert_eq!(
            unavailable_placeholder(PropertyKind::Mute),
            PropertyValue::Flag(false)
        );
        assert_eq!(
            unavailable_placeholder(PropertyKind::Filename),
            PropertyValue::String(String::new())
        );
    }
}
