import { readFileSync } from 'node:fs';
import { verifyFirmwareImage } from '../../../tools/ota/firmware-image.mjs';

const [image, variant] = process.argv.slice(2);
if (variant !== 'v1backport' && variant !== 'v1backport-usb-recovery') {
  throw new Error('Expected a v1backport firmware variant.');
}
const header = readFileSync(new URL('../include/firmware_version.h', import.meta.url), 'utf8');
const version = ['MAJOR', 'MINOR', 'PATCH'].map(part => {
  const value = header.match(new RegExp('^#define V2_FIRMWARE_' + part + ' ([0-9]+)u\\r?$', 'm'));
  if (!value || Number(value[1]) > 65535) throw new Error('Invalid firmware version part ' + part);
  return Number(value[1]);
}).join('.');
verifyFirmwareImage(readFileSync(image), version, variant, true);
console.log(version);
