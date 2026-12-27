//! Snapshot storage: the newest `TickDto` plus a drop-oldest ring of recent
//! snapshots. The tick task is the only writer; IPC commands only read.
//!
//! The ring is what `get_wire` pages through (raw-byte windows live inside each
//! snapshot), which is why this store owns its own lock and never nests inside
//! the engine lock.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, TryLockError};
use std::time::{Duration, Instant};

use serde::Serialize;

use crate::dto::{TickDto, WireEntryDto};

/// Drop-oldest cap, in whole per-tick windows. Same number the debug station
/// used for `MAX_PENDING_WIRE_SNAPSHOTS`.
pub const SNAPSHOT_RING_CAPACITY: usize = 256;
/// Largest per-tick wire window the frozen contract allows (`WIRE_ENTRIES_PER_TICK`).
pub const WIRE_ENTRIES_PER_TICK: usize = 64;
/// Largest answer `get_wire` will build (`MAX_WIRE_LIMIT`).
pub const MAX_WIRE_LIMIT: usize = 4096;
/// How long [`lock_now`] keeps trying the non-blocking path before it gives up and waits.
///
/// The wait is **not** bounded: after this timeout the caller falls back to a plain
/// blocking `lock()` and waits for the holder however long that takes. So the guard buys
/// "a contended lock costs at most this much polling, then behaves like `lock()`"; it does
/// **not** turn a wedged holder into a late tick. (The earlier comment claimed the latter;
/// the M2 cross-audit found the fallback. The fallback stays deliberate: returning without
/// the guard would have to fabricate a snapshot or skip a tick, and waiting is the honest
/// answer when the holder does finish.)
pub const LOCK_TIMEOUT: Duration = Duration::from_millis(500);

/// Label a recorded byte unit by its **leading two bytes**: `A5 5A` control, `5A A5` telemetry,
/// `5A A6` debug, anything else `"none"`.
///
/// This describes the first two bytes of the recorded unit and is *not* a claim that the unit is
/// one whole frame. It cannot be: an Rx unit is whatever one `read()` returned, so a single unit can
/// hold several frames, a frame plus the start of the next, or a fragment — and a Tx unit is the
/// whole 8-byte control frame by construction. A unit that merely *begins* with a sync pair is
/// labelled from those two bytes all the same: deriving anything more here would mean a second
/// framer in the GUI, which could then disagree with the library about what the board sent.
///
/// Shared by both engines so a synthetic unit and a real one cannot be labelled differently.
// A release build's only possible caller is the serial engine: the fixture that labels its own
// units is not compiled there, and D3 keeps it that way.
#[cfg_attr(not(debug_assertions), allow(dead_code))]
pub fn wire_tag(bytes: &[u8]) -> &'static str {
    match bytes {
        [0xA5, 0x5A, ..] => "ctrl",
        [0x5A, 0xA5, ..] => "telem",
        [0x5A, 0xA6, ..] => "dbg",
        _ => "none",
    }
}

/// Lock with a bounded wait; unpoison on panic, then fall back to blocking.
pub fn lock_now<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    let deadline = Instant::now() + LOCK_TIMEOUT;
    loop {
        match mutex.try_lock() {
            Ok(guard) => return guard,
            Err(TryLockError::Poisoned(poisoned)) => return poisoned.into_inner(),
            Err(TryLockError::WouldBlock) => {
                if Instant::now() >= deadline {
                    return mutex
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                }
                std::thread::sleep(Duration::from_millis(1));
            }
        }
    }
}

#[derive(Default)]
struct Inner {
    latest: Option<Arc<TickDto>>,
    ring: VecDeque<Arc<TickDto>>,
}

pub struct SnapshotStore {
    inner: Mutex<Inner>,
    seq: AtomicU64,
    capacity: usize,
}

impl SnapshotStore {
    pub fn new(capacity: usize) -> Self {
        Self {
            inner: Mutex::new(Inner::default()),
            seq: AtomicU64::new(0),
            capacity: capacity.max(1),
        }
    }

    /// Tick sequence number: monotonic, starting at 1. The frontend uses gaps to
    /// tell "UI fell behind" from "board went silent".
    pub fn next_seq(&self) -> u64 {
        self.seq.fetch_add(1, Ordering::Relaxed) + 1
    }

    pub fn publish(&self, snapshot: Arc<TickDto>) {
        let mut inner = lock_now(&self.inner);
        inner.latest = Some(Arc::clone(&snapshot));
        if inner.ring.len() >= self.capacity {
            inner.ring.pop_front();
        }
        inner.ring.push_back(snapshot);
    }

    pub fn latest(&self) -> Option<Arc<TickDto>> {
        lock_now(&self.inner).latest.clone()
    }

    /// Oldest-first page of recorded wire units, deduplicated across overlapping
    /// windows by the tap's monotonic ordinal `n`. Shape follows the debug
    /// station's `get_wire` reply.
    ///
    /// The page never crosses a session boundary. Every reconnect re-stamps
    /// `TickDto::session_id`, and the tap's own `total` and ordinal `n` restart at
    /// 0 for the new serial session; merging the previous session's windows would
    /// therefore page one session's units under another session's `total` (and
    /// dedupe the new session's `n = 1` against the old session's `n = 1`). Only
    /// windows carrying the newest snapshot's session id are read, and the reply's
    /// `total` / `missed` are the newest window's own.
    pub fn wire_page(&self, limit: Option<usize>) -> WirePage {
        let limit = limit
            .unwrap_or(WIRE_ENTRIES_PER_TICK)
            .clamp(1, MAX_WIRE_LIMIT);
        let inner = lock_now(&self.inner);
        let newest = inner.ring.back().map(|snapshot| &snapshot.wire);
        let session = inner.ring.back().map(|snapshot| snapshot.session_id);
        let mut picked: Vec<WireEntryDto> = Vec::new();
        let mut floor: Option<u64> = None;
        for snapshot in inner.ring.iter().rev() {
            if Some(snapshot.session_id) != session {
                continue;
            }
            for entry in snapshot.wire.entries.iter().rev() {
                if picked.len() >= limit {
                    break;
                }
                if floor.is_some_and(|highest| entry.n >= highest) {
                    continue;
                }
                floor = Some(entry.n);
                picked.push(entry.clone());
            }
            if picked.len() >= limit {
                break;
            }
        }
        picked.reverse();
        let (cached_total, cached_windows) = inner
            .ring
            .iter()
            .filter(|snapshot| Some(snapshot.session_id) == session)
            .fold((0usize, 0usize), |(entries, windows), snapshot| {
                (entries + snapshot.wire.entries.len(), windows + 1)
            });
        match newest {
            Some(window) => WirePage {
                capacity: window.capacity,
                total: window.total,
                missed: window.missed,
                returned: picked.len(),
                limit,
                cached_windows,
                cached_entries: cached_total,
                truncated: cached_total > picked.len(),
                entries: picked,
            },
            // Nothing has ticked yet: zeros, not an empty list that could read
            // as an idle port.
            None => WirePage {
                capacity: 0,
                total: 0,
                missed: 0,
                returned: 0,
                limit,
                cached_windows: 0,
                cached_entries: 0,
                truncated: false,
                entries: Vec::new(),
            },
        }
    }
}

/// Reply shape of `get_wire` (frozen key names, legacy field order).
#[derive(Debug, Clone, Serialize)]
pub struct WirePage {
    pub capacity: usize,
    pub total: u64,
    pub missed: u64,
    pub returned: usize,
    pub limit: usize,
    pub cached_windows: usize,
    pub cached_entries: usize,
    pub truncated: bool,
    pub entries: Vec<WireEntryDto>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dto::{Engine, WireDto};

    fn snapshot(seq: u64) -> Arc<TickDto> {
        snapshot_in_session(0, seq, seq)
    }

    /// One window stamped with a shell session id. `total` is the tap's own
    /// per-session counter, so a reconnect starts it over at the same time the
    /// ordinal `n` starts over — the exact shape `wire_page` must not merge.
    fn snapshot_in_session(session_id: u64, n: u64, total: u64) -> Arc<TickDto> {
        let mut dto = TickDto::idle(Engine::Mock);
        dto.session_id = session_id;
        dto.seq = n;
        dto.wire = WireDto {
            capacity: SNAPSHOT_RING_CAPACITY,
            total,
            missed: 0,
            entries: vec![WireEntryDto {
                n,
                t: n * 50,
                dir: "rx",
                tag: "telem",
                len: 24,
                hex: "5a a5".to_string(),
            }],
        };
        Arc::new(dto)
    }

    /// One window carrying several tap ordinals, so a page can be tested against a window
    /// that is itself larger than the requested limit.
    fn window_in_session(session_id: u64, ordinals: &[u64]) -> Arc<TickDto> {
        let total = ordinals.last().copied().unwrap_or(0);
        let mut dto = TickDto::idle(Engine::Mock);
        dto.session_id = session_id;
        dto.seq = total;
        dto.wire = WireDto {
            capacity: SNAPSHOT_RING_CAPACITY,
            total,
            missed: 0,
            entries: ordinals
                .iter()
                .map(|n| WireEntryDto {
                    n: *n,
                    t: n * 50,
                    dir: "rx",
                    tag: "telem",
                    len: 24,
                    hex: "5a a5".to_string(),
                })
                .collect(),
        };
        Arc::new(dto)
    }

    #[test]
    fn seq_is_monotonic_from_one() {
        let store = SnapshotStore::new(4);
        assert_eq!(store.next_seq(), 1);
        assert_eq!(store.next_seq(), 2);
    }

    #[test]
    fn ring_drops_the_oldest_window() {
        let store = SnapshotStore::new(2);
        for seq in 1..=3 {
            store.publish(snapshot(seq));
        }
        let page = store.wire_page(None);
        assert_eq!(page.cached_windows, 2);
        assert_eq!(page.total, 3);
        assert_eq!(page.entries.len(), 2);
        assert_eq!(page.entries[0].n, 2);
        assert_eq!(page.entries[1].n, 3);
        assert!(!page.truncated);
    }

    #[test]
    fn wire_page_returns_the_newest_units_up_to_the_limit() {
        let store = SnapshotStore::new(8);
        for seq in 1..=5 {
            store.publish(snapshot(seq));
        }
        let page = store.wire_page(Some(2));
        assert_eq!(page.limit, 2);
        assert_eq!(page.returned, 2);
        assert_eq!(
            page.entries.iter().map(|e| e.n).collect::<Vec<_>>(),
            vec![4, 5]
        );
        assert!(page.truncated);
    }

    /// The limit is enforced *inside* one window, not only between windows. The older test
    /// above publishes one entry per window, so a page that ignored the inner break would
    /// still return exactly `limit` entries there. Here the newest window alone is larger
    /// than the page, and the page must stop at its newest `limit` units instead of carrying
    /// the whole window.
    #[test]
    fn a_window_larger_than_the_page_limit_is_cut_inside_the_window() {
        let store = SnapshotStore::new(8);
        store.publish(window_in_session(3, &[1, 2, 3]));
        store.publish(window_in_session(3, &[4, 5, 6, 7, 8]));
        let page = store.wire_page(Some(2));
        assert_eq!(page.limit, 2);
        assert_eq!(page.returned, 2, "the page carried a whole window past its own limit");
        assert_eq!(
            page.entries.iter().map(|e| e.n).collect::<Vec<_>>(),
            vec![7, 8],
            "the newest units were not the ones kept, or they were not oldest-first"
        );
        assert_eq!(page.cached_entries, 8);
        assert_eq!(page.cached_windows, 2);
        assert!(page.truncated);

        // With a limit that covers both windows the page still spans them, lowest first.
        let page = store.wire_page(None);
        assert_eq!(page.returned, 8);
        assert_eq!(
            page.entries.iter().map(|e| e.n).collect::<Vec<_>>(),
            vec![1, 2, 3, 4, 5, 6, 7, 8]
        );
        assert!(!page.truncated);
    }

    /// `get_wire`'s caller-supplied limit is clamped to the frozen range at the one entry
    /// point. A zero asks for one unit (not an empty page), and a huge request is capped at
    /// [`MAX_WIRE_LIMIT`] rather than amplified into the reply's `limit` field.
    #[test]
    fn the_page_limit_is_clamped_to_one_and_to_the_frozen_maximum() {
        let store = SnapshotStore::new(4);
        for n in 1..=3 {
            store.publish(snapshot(n));
        }
        let zero = store.wire_page(Some(0));
        assert_eq!(zero.limit, 1, "a zero limit became an empty page instead of one unit");
        assert_eq!(zero.returned, 1);
        assert_eq!(zero.entries.iter().map(|e| e.n).collect::<Vec<_>>(), vec![3]);

        let huge = store.wire_page(Some(usize::MAX));
        assert_eq!(
            huge.limit, MAX_WIRE_LIMIT,
            "the call site's limit was amplified past the frozen cap"
        );
        assert_eq!(huge.returned, 3, "the whole ring still fits under the cap");
        assert!(!huge.truncated);
    }

    /// A reconnect re-stamps `session_id` and the tap restarts `total` and the
    /// ordinal `n` at 0. The page must not carry the previous session's units —
    /// in particular it must not dedupe the new session's `n = 1` against the old
    /// session's `n = 1`, which would answer "one unit, total 1" while the ring
    /// still held three old windows.
    #[test]
    fn a_new_session_never_merges_the_previous_sessions_wire_windows() {
        let store = SnapshotStore::new(8);
        for n in 1..=3 {
            store.publish(snapshot_in_session(7, n, n));
        }
        store.publish(snapshot_in_session(8, 1, 1));
        let page = store.wire_page(None);
        assert_eq!(page.total, 1, "the reply's total is the new session's own counter");
        assert_eq!(page.cached_windows, 1, "a previous session's windows were paged as this one's");
        assert_eq!(page.cached_entries, 1);
        assert_eq!(page.returned, 1);
        assert_eq!(
            page.entries.iter().map(|e| e.n).collect::<Vec<_>>(),
            vec![1],
            "the old session's units (or a dedupe against their ordinals) survived the boundary"
        );
        assert!(!page.truncated, "one window is not truncated against three stale ones");

        // Within the new session the ordinary oldest-first page still works, and a
        // second window with no new unit is deduped by `n` as before.
        store.publish(snapshot_in_session(8, 2, 2));
        store.publish(snapshot_in_session(8, 2, 2));
        let page = store.wire_page(None);
        assert_eq!(page.cached_windows, 3);
        assert_eq!(page.cached_entries, 3);
        assert_eq!(
            page.entries.iter().map(|e| e.n).collect::<Vec<_>>(),
            vec![1, 2],
            "dedupe inside one session is still by the tap ordinal"
        );
        assert_eq!(page.total, 2);
    }

    #[test]
    fn empty_store_reports_zeros() {
        let store = SnapshotStore::new(4);
        let page = store.wire_page(None);
        assert_eq!(page.capacity, 0);
        assert_eq!(page.cached_windows, 0);
        assert!(page.entries.is_empty());
    }

    /// The tag is a fact about two bytes, not a decode: leading bytes alone decide it, a fragment
    /// that merely begins with a sync pair is still labelled, and nothing shorter than two bytes is
    /// guessed at.
    #[test]
    fn wire_tag_labels_a_unit_from_its_leading_two_bytes_and_nothing_more() {
        use bypass_core::{ControlPacket, TELEM_SYNC0, TELEM_SYNC1};
        assert_eq!(
            wire_tag(&ControlPacket::new(10, 20, 30, 0x03, 4).encode()),
            "ctrl"
        );
        assert_eq!(wire_tag(&[TELEM_SYNC0, TELEM_SYNC1, 0, 0]), "telem");
        assert_eq!(wire_tag(&[0x5A, 0xA6, 0x03, b'a']), "dbg");
        // A continuation or a resynchronised tail is labelled from the same two bytes.
        assert_eq!(wire_tag(&[0xA5, 0x5A]), "ctrl");
        for none in [
            Vec::new(),
            vec![0xA5],
            vec![0xA5, 0x5B],
            vec![0x5A, 0x5A],
            vec![0x5A, 0xA5 ^ 0xFF],
            b"st own=host".to_vec(),
        ] {
            assert_eq!(wire_tag(&none), "none", "{none:02X?} was given a frame tag");
        }
    }
}
