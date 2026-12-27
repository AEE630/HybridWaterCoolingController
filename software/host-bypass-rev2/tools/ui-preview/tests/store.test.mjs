import assert from 'node:assert/strict';
import test from 'node:test';

import { makeTick } from '../fixture.js';
import { createStore } from '../../../crates/bypass-gui/frontend/store.js';

test('store keeps the newest snapshot plus a bounded ring', () => {
  const store = createStore({ capacity: 2, now: () => 1000 });
  store.ingest(makeTick({ seq: 1 }));
  store.ingest(makeTick({ seq: 2 }));
  store.ingest(makeTick({ seq: 3 }));
  const { snapshot, meta } = store.getState();
  assert.equal(snapshot.seq, 3);
  assert.equal(meta.receivedTicks, 3);
  assert.equal(meta.gap, 0);
  assert.deepEqual(store.getHistory().map((item) => item.seq), [2, 3]);
});

test('store counts seq gaps without inventing snapshots', () => {
  const store = createStore({ capacity: 8 });
  store.ingest(makeTick({ seq: 1 }));
  store.ingest(makeTick({ seq: 4 }));
  const { meta } = store.getState();
  assert.equal(meta.gap, 2);
  assert.equal(meta.receivedTicks, 2);
  assert.equal(store.getHistory().length, 2);
});

test('store ignores malformed and out-of-order payloads without throwing', () => {
  const store = createStore({ capacity: 4 });
  assert.equal(store.ingest(null), false);
  assert.equal(store.ingest({ seq: 1 }), false);
  assert.equal(store.ingest({ link: {}, seq: 'one' }), false);
  assert.equal(store.getState().meta.invalid, 3);

  store.ingest(makeTick({ seq: 2 }));
  assert.equal(store.ingest(makeTick({ seq: 1 })), false);
  assert.equal(store.getState().snapshot.seq, 2);
  assert.equal(store.getState().meta.outOfOrder, 1);
});

test('a session change clears the old ring', () => {
  const store = createStore({ capacity: 8 });
  store.ingest(makeTick({ seq: 1, sessionId: 100 }));
  store.ingest(makeTick({ seq: 2, sessionId: 100 }));
  store.ingest(makeTick({ seq: 1, sessionId: 200 }));
  assert.equal(store.getHistory().length, 1);
  assert.equal(store.getState().snapshot.session_id, 200);
  assert.equal(store.getState().meta.gap, 0);
});

test('subscribers see the new state and can unsubscribe', () => {
  const store = createStore({ capacity: 4 });
  let calls = 0;
  let lastSeq = 0;
  const off = store.subscribe(({ snapshot }) => {
    calls += 1;
    lastSeq = snapshot.seq;
  });
  store.ingest(makeTick({ seq: 1 }));
  store.ingest(makeTick({ seq: 2 }));
  off();
  store.ingest(makeTick({ seq: 3 }));
  assert.equal(calls, 2);
  assert.equal(lastSeq, 2);
});

test('higher schema versions are surfaced, not silently accepted as v1', () => {
  const store = createStore({ capacity: 4 });
  const tick = makeTick({ seq: 1 });
  store.ingest({ ...tick, schema_version: 2 });
  assert.equal(store.getState().meta.schemaVersion, 2);
  assert.equal(store.getState().meta.schemaWarning, true);
});

test('reset returns to the empty state', () => {
  const store = createStore({ capacity: 4 });
  store.ingest(makeTick({ seq: 1 }));
  store.reset();
  assert.equal(store.getState().snapshot, null);
  assert.equal(store.getHistory().length, 0);
});
