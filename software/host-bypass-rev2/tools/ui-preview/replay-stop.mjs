// Rust supplies snapshots on either side of the real boot permission ACK.
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { createBoardClient } from '../../crates/bypass-gui/frontend/board.js';

const [before, receipt, after] = JSON.parse(readFileSync(0, 'utf8'));
const sent = [];
const client = createBoardClient({
  async invoke(name, args) {
    if (name === 'board_status') return { ok: true, value: sent.length ? after : before };
    sent.push(args);
    return { ok: true, value: receipt };
  },
}, { confirm: async () => true });
await client.refresh();
const result = await client.request('stop');
assert.deepEqual(sent.map((args) => args.request.action), ['set_write_permission', 'stop']);
assert.equal(result.ok, true);
process.stdout.write(JSON.stringify(sent[1]));
