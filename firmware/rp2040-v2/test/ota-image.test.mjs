import assert from 'node:assert/strict';
import test from 'node:test';
import { verifyProvisionalImage } from '../scripts/verify-ota-image.mjs';

function image() {
  const bytes = Buffer.alloc(1024);
  for (let i = 0; i < 2; i++) {
    const header = [0x0a324655, 0x9e5d5157, 0x2000, 0x10000000 + i * 256, 256, i, 2, 0xe48bff56];
    header.forEach((value, index) => bytes.writeUInt32LE(value, i * 512 + index * 4));
    bytes.writeUInt32LE(0x0ab16f30, i * 512 + 508);
  }
  return bytes;
}

test('only a single provisional release profile in flash with the expected version can be signed', () => {
  const bytes = image();
  const profile = Buffer.alloc(32);
  profile.write('HWCC:rp2040_v2B');
  profile[23] = 1;
  profile.writeUInt16LE(2, 18);
  profile.copy(bytes, 288); // UF2 padding is never written to flash.
  assert.throws(() => verifyProvisionalImage(bytes, '0.2.0', 'panel'), /does not contain/);
  profile.copy(bytes, 256); // Last aligned slot in the first flash page.
  verifyProvisionalImage(bytes, '0.2.0', 'panel');
  assert.throws(() => verifyProvisionalImage(bytes, '0.2.1', 'panel'), /version mismatch/);
  assert.throws(() => verifyProvisionalImage(bytes, '0.2.0', 'headless'), /variant mismatch/);
  bytes[256 + 22] = 1;
  assert.throws(() => verifyProvisionalImage(bytes, '0.2.0', 'panel'), /output profile mismatch/);
  bytes[256 + 22] = 0;
  profile.copy(bytes, 512 + 32);
  assert.throws(() => verifyProvisionalImage(bytes, '0.2.0', 'panel'), /Duplicate/);
  bytes.writeUInt32LE(0x10000000, 512 + 12);
  assert.throws(() => verifyProvisionalImage(bytes, '0.2.0', 'panel'), /Unexpected RP2040 UF2 block/);
});
