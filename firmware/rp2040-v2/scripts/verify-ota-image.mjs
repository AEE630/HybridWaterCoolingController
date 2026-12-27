import { readFileSync } from 'node:fs';
import { pathToFileURL } from 'node:url';

import { verifyFirmwareImage } from '../../../tools/ota/firmware-image.mjs';

export function verifyProvisionalImage(image, version, variant = 'panel') {
  verifyFirmwareImage(image, version, variant, false);
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  const header = readFileSync(new URL('../include/firmware_version.h', import.meta.url), 'utf8');
  const version = ['MAJOR', 'MINOR', 'PATCH'].map(part => {
    const value = header.match(new RegExp('^#define V2_FIRMWARE_' + part + ' ([0-9]+)u\\r?$', 'm'));
    if (!value || Number(value[1]) > 65535) throw new Error('Invalid firmware version part ' + part);
    return Number(value[1]);
  }).join('.');
  verifyProvisionalImage(readFileSync(process.argv[2]), version, process.argv[3]);
  console.log(version);
}
