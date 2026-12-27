export const variantIds = Object.freeze({
  panel: 1, headless: 2, 'display-only': 3, 'panel-dma': 4,
  v1backport: 5, 'v1backport-usb-recovery': 6,
});

const tag = Buffer.from('HWCC:rp2040_v2B\0', 'ascii');

export function verifyFirmwareImage(image, expectedVersion, expectedVariant, outputsConfirmed) {
  if ((expectedVariant === 'v1backport' || expectedVariant === 'v1backport-usb-recovery') && !outputsConfirmed) {
    throw new Error('Backport firmware requires the confirmed output profile.');
  }
  // PlatformIO emits consecutive 256-byte flash pages in 512-byte RP2040 UF2 blocks.
  const blocks = image.length / 512;
  const flashStart = 0x10000000;
  const journalStart = 0x101fb000;
  if (!Number.isInteger(blocks) || blocks < 2 || flashStart + blocks * 256 > journalStart) {
    throw new Error('Invalid RP2040 UF2 image size.');
  }
  let found = false;
  for (let i = 0; i < blocks; i++) {
    const block = image.subarray(i * 512, (i + 1) * 512);
    if (block.readUInt32LE(0) !== 0x0a324655 || block.readUInt32LE(4) !== 0x9e5d5157
        || block.readUInt32LE(508) !== 0x0ab16f30 || block.readUInt32LE(8) !== 0x2000
        || block.readUInt32LE(12) !== flashStart + i * 256 || block.readUInt32LE(16) !== 256
        || block.readUInt32LE(20) !== i || block.readUInt32LE(24) !== blocks
        || block.readUInt32LE(28) !== 0xe48bff56) {
      throw new Error('Unexpected RP2040 UF2 block at index ' + i);
    }
    const payload = block.subarray(32, 32 + 256);
    for (let offset = 0; offset < payload.length; offset += 32) {
      if (!payload.subarray(offset, offset + tag.length).equals(tag)) continue;
      if (found) throw new Error('Duplicate firmware release profile.');
      const version = [16, 18, 20].map(field => payload.readUInt16LE(offset + field)).join('.');
      if (version !== expectedVersion) throw new Error('UF2 firmware version mismatch: ' + version);
      if (payload[offset + 22] !== Number(outputsConfirmed)) throw new Error('UF2 output profile mismatch.');
      if (!Object.hasOwn(variantIds, expectedVariant) || payload[offset + 23] !== variantIds[expectedVariant]) {
        throw new Error('UF2 firmware variant mismatch.');
      }
      found = true;
    }
  }
  if (!found) throw new Error('UF2 does not contain the RP2040 v2 release profile.');
}
