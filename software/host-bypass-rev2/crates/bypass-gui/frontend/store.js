/**
 * The single snapshot source (67 §4.2): newest tick + a drop-oldest ring used
 * for the 60 s sparklines and the evidence drawer's raw-frame list. Views never
 * call ingest; only the Tauri event channel or the preview harness does.
 */

// The longest record window is 300 s (P1-B). The ring keeps that much at
// 20 Hz so a window switch can read older ticks instead of inventing them.
export const DEFAULT_RING_CAPACITY = 6001; // 300 s inclusive at 20 Hz

function isObject(value) {
  return value !== null && typeof value === 'object' && !Array.isArray(value);
}

function initialMeta() {
  return {
    receivedTicks: 0,
    invalid: 0,
    outOfOrder: 0,
    gap: 0,
    lastSeq: 0,
    sessionId: null,
    firstReceivedAt: null,
    lastReceivedAt: null,
    schemaVersion: null,
    schemaWarning: false,
  };
}

export function createStore(options = {}) {
  const capacity =
    Number.isInteger(options.capacity) && options.capacity > 0 ? options.capacity : DEFAULT_RING_CAPACITY;
  const now = typeof options.now === 'function' ? options.now : () => Date.now();
  const listeners = new Set();
  let latest = null;
  let ring = [];
  let historyTimeOrdered = true;
  let meta = initialMeta();

  function snapshotMeta() {
    return { ...meta };
  }

  function getState() {
    return { snapshot: latest, meta: snapshotMeta() };
  }

  function notify() {
    for (const listener of [...listeners]) {
      try {
        listener(getState());
      } catch {
        // One broken consumer must not stop ingestion. Views report their own
        // errors through the console, not through this loop.
      }
    }
  }

  /**
   * Accept one tick payload. Returns true when the snapshot became the newest.
   * Shape checks are minimal and never throw: a malformed payload is counted
   * and ignored, so the UI can keep showing the previous good snapshot.
   */
  function ingest(payload, ingestOptions = {}) {
    if (!isObject(payload) || !isObject(payload.link)) {
      meta.invalid += 1;
      return false;
    }
    if (typeof payload.seq !== 'number' || !Number.isFinite(payload.seq)) {
      meta.invalid += 1;
      return false;
    }
    const receivedAt =
      typeof ingestOptions.receivedAt === 'number' ? ingestOptions.receivedAt : now();
    const previous = latest;
    const sessionId = typeof payload.session_id === 'number' ? payload.session_id : null;
    const sessionChanged = previous !== null && sessionId !== null && previous.session_id !== sessionId;

    if (sessionChanged) {
      ring = [];
      historyTimeOrdered = true;
      meta.lastSeq = 0;
      meta.gap = 0;
    }

    const previousSeq = sessionChanged ? 0 : meta.lastSeq;
    if (previous && previousSeq > 0 && payload.seq <= previousSeq) {
      // Older than the newest snapshot: keep the newest, count the anomaly.
      meta.outOfOrder += 1;
      return false;
    }

    if (previousSeq > 0 && payload.seq > previousSeq + 1) {
      meta.gap += payload.seq - previousSeq - 1;
    }

    latest = payload;
    if (!Number.isFinite(payload.produced_at_ms) ||
        (ring.length && payload.produced_at_ms < ring[ring.length - 1].produced_at_ms)) {
      historyTimeOrdered = false;
    }
    ring.push(payload);
    if (ring.length > capacity) ring.splice(0, ring.length - capacity);

    meta.receivedTicks += 1;
    meta.lastSeq = payload.seq;
    meta.sessionId = sessionId;
    meta.firstReceivedAt = meta.firstReceivedAt === null ? receivedAt : meta.firstReceivedAt;
    meta.lastReceivedAt = receivedAt;
    if (typeof payload.schema_version === 'number') {
      meta.schemaVersion = payload.schema_version;
      if (payload.schema_version > 1) meta.schemaWarning = true;
    }
    notify();
    return true;
  }

  function subscribe(listener) {
    if (typeof listener !== 'function') return () => {};
    listeners.add(listener);
    return () => {
      listeners.delete(listener);
    };
  }

  /** Read-only view of the buffered snapshots, oldest first. Do not mutate. */
  function getHistory() {
    return ring;
  }

  function reset() {
    latest = null;
    ring = [];
    historyTimeOrdered = true;
    meta = initialMeta();
    notify();
  }

  return { ingest, subscribe, getState, getHistory, isHistoryTimeOrdered: () => historyTimeOrdered, reset, capacity };
}
