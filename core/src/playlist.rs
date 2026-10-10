//! Ordered list of paths to play (`engine_playlist_*`, ABI 0.7).
//!
//! Control-plane only: owned by `EngineCtx` (`ffi/src/lib.rs`), never shared
//! with the decode/render threads. mpv reference: playlist core behind
//! `player/command.c:4722-4728` (verified 2026-10-10).

/// One playlist entry: the path exactly as handed to append/load.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlaylistEntry {
    /// Path exactly as handed to `append`/`load` (used for `get` + loads).
    pub path: String,
}

/// Ordered queue with a current position.
///
/// `pos` is `None` when the queue is empty (mirrors mpv `playlist-pos == -1`).
/// All index arithmetic is checked — methods return `None` instead of
/// wrapping or panicking; the FFI layer maps `None` to the error table (§6).
#[derive(Debug, Clone, Default)]
pub struct PlaylistQueue {
    entries: Vec<PlaylistEntry>,
    pos: Option<usize>,
}

impl PlaylistQueue {
    /// Empty queue with no current position.
    pub fn new() -> Self {
        Self::default()
    }
    /// Number of entries in the queue.
    pub fn len(&self) -> usize {
        self.entries.len()
    }
    /// `true` when the queue holds no entries (`pos` is `None`).
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
    /// Current index, or `None` when empty.
    pub fn pos(&self) -> Option<usize> {
        self.pos
    }
    /// Current entry, or `None` when the queue is empty.
    pub fn current(&self) -> Option<&PlaylistEntry> {
        self.pos.and_then(|p| self.entries.get(p))
    }
    /// Push `path`; returns the new entry's index. Does not move `pos`
    /// (appending never interrupts what is playing — mpv `loadfile … append`).
    pub fn append(&mut self, path: String) -> usize {
        self.entries.push(PlaylistEntry { path });
        if self.pos.is_none() {
            self.pos = Some(0);
        }
        self.entries.len() - 1
    }
    /// Replace the entry at `pos` (mpv `loadfile` default `replace`
    /// semantics, §3c). `None` when the queue is empty.
    pub fn replace_current(&mut self, path: String) -> Option<usize> {
        let p = self.pos?;
        self.entries[p].path = path;
        Some(p)
    }
    /// Index that `next` would load (`Some(0)` from empty-None bootstraps
    /// playback; see §3c). `None` when already at the last entry.
    pub fn next_index(&self) -> Option<usize> {
        match self.pos {
            None => (!self.entries.is_empty()).then_some(0),
            Some(p) => (p + 1 < self.entries.len()).then_some(p + 1),
        }
    }
    /// Index that `prev` would load (`Some(last)` from empty-None). `None`
    /// when already at the first entry.
    pub fn prev_index(&self) -> Option<usize> {
        match self.pos {
            None => self.entries.len().checked_sub(1),
            Some(p) => p.checked_sub(1),
        }
    }
    /// Move `pos` to `idx`. `None` (no move) when out of bounds.
    pub fn move_to(&mut self, idx: usize) -> Option<&PlaylistEntry> {
        if idx < self.entries.len() {
            self.pos = Some(idx);
            self.entries.get(idx)
        } else {
            None
        }
    }
    /// Entry at `idx`, or `None` when out of bounds (never panics).
    pub fn get(&self, idx: usize) -> Option<&PlaylistEntry> {
        self.entries.get(idx)
    }
    /// Empty the queue; `pos` back to `None`.
    pub fn clear(&mut self) {
        self.entries.clear();
        self.pos = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn append_returns_indices_and_sets_pos_0() {
        let mut q = PlaylistQueue::new();
        assert_eq!(q.append("a".into()), 0);
        assert_eq!(q.append("b".into()), 1);
        assert_eq!(q.pos(), Some(0));
        assert_eq!(q.len(), 2);
    }

    #[test]
    fn append_does_not_move_pos() {
        let mut q = PlaylistQueue::new();
        q.append("a".into());
        q.append("b".into());
        q.move_to(1);
        q.append("c".into());
        assert_eq!(q.pos(), Some(1));
    }

    #[test]
    fn next_prev_boundaries() {
        let mut q = PlaylistQueue::new();
        q.append("a".into());
        q.append("b".into());
        q.move_to(0);
        assert_eq!(q.prev_index(), None);
        assert_eq!(q.next_index(), Some(1));
        q.move_to(1);
        assert_eq!(q.next_index(), None);
        assert_eq!(q.prev_index(), Some(0));
    }

    #[test]
    fn empty_queue_bootstrap() {
        let mut q = PlaylistQueue::new();
        // Empty vec: no bootstrap target.
        assert_eq!(q.next_index(), None);
        assert_eq!(q.prev_index(), None);
        // Single entry at pos 0: already current, no next/prev.
        q.append("a".into());
        assert_eq!(q.next_index(), None);
        assert_eq!(q.prev_index(), None);
        // clear() → pos None; append re-establishes pos Some(0).
        q.clear();
        assert_eq!(q.pos(), None);
        q.append("a".into());
        assert_eq!(q.pos(), Some(0));
    }

    #[test]
    fn move_to_rejects_oob() {
        let mut q = PlaylistQueue::new();
        q.append("a".into());
        assert!(q.move_to(7).is_none());
        assert_eq!(q.pos(), Some(0));
    }

    #[test]
    fn replace_current_and_clear() {
        let mut q = PlaylistQueue::new();
        assert_eq!(q.replace_current("x".into()), None);
        q.append("a".into());
        assert_eq!(q.replace_current("b".into()), Some(0));
        assert_eq!(q.current().map(|e| e.path.as_str()), Some("b"));
        q.clear();
        assert_eq!(q.len(), 0);
        assert_eq!(q.pos(), None);
        assert_eq!(q.current(), None);
    }
}
