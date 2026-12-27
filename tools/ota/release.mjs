import { execFile } from 'node:child_process';
import { createHash } from 'node:crypto';
import { createReadStream } from 'node:fs';
import { copyFile, lstat, mkdir, mkdtemp, readFile, readdir, rm, writeFile } from 'node:fs/promises';
import { join } from 'node:path';
import { tmpdir } from 'node:os';
import { fileURLToPath } from 'node:url';
import { promisify } from 'node:util';
import { variantIds, verifyFirmwareImage } from './firmware-image.mjs';

export const repo = 'AEE630/HybridWaterCoolingController';
export const releases = 'https://github.com/' + repo + '/releases/';
const digestPattern = /^[0-9a-f]{64}$/;
const tagPattern = /^release-\d{4}\.\d{2}\.\d{2}\.[1-9]\d*$/;
const variants = new Map();
for (const variant of Object.keys(variantIds)) {
  for (const profile of ['confirmed', 'provisional']) {
    if (profile === 'provisional' && variant.startsWith('v1backport')) continue;
    variants.set(profile + '-' + variant, { profile, variant });
  }
}

const exec = promisify(execFile);
const versionPattern = /^(0|[1-9]\d{0,4})\.(0|[1-9]\d{0,4})\.(0|[1-9]\d{0,4})$/;
const metadataLimit = 8192;
const firmwareLimit = 2 * (0x101fb000 - 0x10000000);

function versionParts(version) {
  if (typeof version !== 'string' || !versionPattern.test(version)) {
    throw new Error('Expected a stable three-part version.');
  }
  const parts = version.split('.').map(Number);
  if (parts.some((part) => part > 65535)) {
    throw new Error('Version part exceeds 65535.');
  }
  return parts;
}

function isOlder(candidate, current) {
  const previous = versionParts(current);
  const next = versionParts(candidate);
  const difference = next.findIndex((part, index) => part !== previous[index]);
  return difference !== -1 && next[difference] < previous[difference];
}

async function readSmall(path) {
  const info = await lstat(path);
  if (!info.isFile() || info.size < 1 || info.size > metadataLimit) {
    throw new Error('Invalid release metadata size: ' + path);
  }
  return readFile(path, 'utf8');
}

function unwrapMinisign(encoded) {
  const text = encoded.trim();
  if (text.length > metadataLimit || !/^[A-Za-z0-9+/]+={0,2}$/.test(text)) {
    throw new Error('Invalid Tauri-encoded signature or public key.');
  }
  const bytes = Buffer.from(text, 'base64');
  if (bytes.toString('base64') !== text) throw new Error('Invalid Tauri base64 encoding.');
  return bytes.toString('utf8');
}

async function describe(path) {
  const hash = createHash('sha256');
  let size = 0;
  for await (const chunk of createReadStream(path)) {
    size += chunk.length;
    hash.update(chunk);
  }
  if (size === 0) throw new Error('Empty release file.');
  return { digest: hash.digest('hex'), size };
}

async function file(input, name) {
  const path = join(input, name);
  if (!(await lstat(path)).isFile()) throw new Error('Expected a regular file: ' + name);
  return { name, path, entry: await describe(path) };
}

async function verifySignature(file, signatureFile, publicKey, minisign) {
  const encoded = (await readSmall(signatureFile.path)).trim();
  const signature = unwrapMinisign(encoded);
  const decodedPath = publicKey + '.minisig';
  await writeFile(decodedPath, signature);
  try {
    await exec(minisign, ['-V', '-H', '-q', '-p', publicKey, '-m', file.path, '-x', decodedPath],
      { windowsHide: true, timeout: 60_000 });
  } catch (error) {
    if (error.code === 'ENOENT') throw new Error('Minisign executable was not found.');
    throw new Error('Signature verification failed for ' + file.name);
  }
  return { encoded, comment: signature.split(/\r?\n/)[2] };
}

async function inspectSoftware(input, name, key, minisign, base) {
  const manifest = await file(input, name);
  const release = JSON.parse(await readSmall(manifest.path));
  versionParts(release.version);
  const platform = 'windows-x86_64-nsis';
  const fileName = 'Clearflow_' + release.version + '_x64-setup.exe';
  const platforms = Object.keys(release.platforms || {});
  const update = release.platforms?.[platform];
  if (platforms.length !== 1 || update?.url !== new URL(fileName, base).href) {
    throw new Error('latest.json must point to the matching Windows x64 NSIS file at the pinned GitHub Release.');
  }
  const installer = await file(input, fileName);
  if (installer.entry.size > 128 * 1024 * 1024) throw new Error('Installer exceeds 128 MiB.');
  const signature = await file(input, fileName + '.sig');
  const verified = await verifySignature(installer, signature, key, minisign);
  const fields = verified.comment.replace(/^trusted comment: /, '').split('\t');
  const versions = fields.filter((field) => field.startsWith('version:'));
  if (update.signature !== verified.encoded || versions.length !== 1 || versions[0] !== 'version:' + release.version) {
    throw new Error('Installer signature or signed version disagrees with latest.json.');
  }
  return { channel: 'software', version: release.version, payload: installer, metadata: [manifest, signature] };
}

async function inspectSidecar(input, name, key, minisign, checkSources) {
  const match = /^Clearflow-LHM_([0-9.]+)_win-x64\.zip$/.exec(name);
  if (!match) throw new Error('Invalid sidecar package name.');
  const version = match[1];
  versionParts(version);
  const payload = await file(input, name);
  if (payload.entry.size > 32 * 1024 * 1024) throw new Error('Sidecar exceeds 32 MiB.');
  const signature = await file(input, name + '.sig');
  const verified = await verifySignature(payload, signature, key, minisign);
  const fields = verified.comment.replace(/^trusted comment: /, '').split('\t');
  const versions = fields.filter(field => field.startsWith('version:'));
  if (versions.length !== 1 || versions[0] !== 'version:' + version) throw new Error('Sidecar signed version mismatch.');
  const script = fileURLToPath(new URL('../sidecar.py', import.meta.url));
  const args = ['-B', script, 'verify', payload.path, version];
  if (checkSources) args.push('--sources', join(input, 'ThirdPartySources.zip'));
  await exec('python', args, { windowsHide: true, timeout: 60_000 });
  return { channel: 'sidecar', version, payload, metadata: [signature] };
}

async function inspectFirmware(input, name, key, minisign, profile, variant) {
  const manifest = await file(input, name);
  const signature = await file(input, name + '.sig');
  await verifySignature(manifest, signature, key, minisign);
  const release = JSON.parse(await readSmall(manifest.path));
  versionParts(release.version);
  if (Object.keys(release).length !== 7 || release.schema !== 2 || release.board !== 'rp2040_v2'
      || release.variant !== variant || release.outputs_confirmed !== (profile === 'confirmed')
      || !digestPattern.test(release.sha256) || !Number.isSafeInteger(release.size)
      || release.size < 1 || release.size > firmwareLimit) {
    throw new Error('Firmware profile or manifest is invalid: ' + name);
  }
  const image = await file(input, 'rp2040-v2-' + profile + '-' + variant + '-' + release.version + '.uf2');
  if (release.size !== image.entry.size || release.sha256 !== image.entry.digest) {
    throw new Error('Firmware image disagrees with its signed manifest: ' + image.name);
  }
  verifyFirmwareImage(await readFile(image.path), release.version, variant, release.outputs_confirmed);
  return { channel: profile + '-' + variant, version: release.version, payload: image, metadata: [manifest, signature] };
}

export function validateTag(tag) {
  if (typeof tag !== 'string' || !tagPattern.test(tag)) throw new Error('Invalid release tag.');
}

export function assetNames(channel, version) {
  versionParts(version);
  if (channel === 'sidecar') {
    const name = 'Clearflow-LHM_' + version + '_win-x64.zip';
    return [name, name + '.sig'];
  }
  if (channel === 'software') {
    const installer = 'Clearflow_' + version + '_x64-setup.exe';
    return [installer, 'latest.json', installer + '.sig'];
  }
  if (!variants.has(channel)) throw new Error('Unknown firmware channel: ' + channel);
  const manifest = 'firmware-rp2040-v2-' + channel + '.json';
  return ['rp2040-v2-' + channel + '-' + version + '.uf2', manifest, manifest + '.sig'];
}

async function withKey(publicKey, run) {
  const scratch = await mkdtemp(join(tmpdir(), 'hwcc-verify-'));
  try {
    const key = join(scratch, 'minisign.pub');
    await writeFile(key, unwrapMinisign(await readSmall(publicKey)));
    return await run(key, process.env.OTA_MINISIGN || 'minisign');
  } finally {
    await rm(scratch, { recursive: true, force: true });
  }
}

// One envelope avoids mixing a moving latest pointer with a detached index signature.
export async function readIndex(path, publicKey) {
  if ((await lstat(path)).size > 32768) throw new Error('Index too large.');
  const { payload, signature } = JSON.parse(await readFile(path, 'utf8'));
  if (typeof payload !== 'string' || typeof signature !== 'string') throw new Error('Invalid index.');
  await withKey(publicKey, async (key, minisign) => {
    await writeFile(key + '.payload', payload);
    await writeFile(key + '.sig', signature);
    await verifySignature({ path: key + '.payload', name: 'ota.json' }, { path: key + '.sig' }, key, minisign);
  });
  const index = JSON.parse(payload);
  validateTag(index.release);
  if (index.schema !== 1 || !Object.keys(index.channels).length || Object.keys(index).length !== 3) throw new Error('Invalid index.');
  for (const [name, entry] of Object.entries(index.channels)) {
    if (Object.keys(entry).length !== 3) throw new Error('Invalid channel.');
    validateTag(entry.tag);
    assetNames(name, entry.version);
    if (typeof entry.sha256 !== 'string' || !digestPattern.test(entry.sha256)) throw new Error('Invalid digest.');
  }
  return index;
}

async function inspect(input, tag, publicKey, checkSources = false) {
  validateTag(tag);
  const names = await readdir(input);
  const base = releases + 'download/' + tag + '/';
  return withKey(publicKey, async (key, minisign) => {
    const items = [];
    const monitors = names.filter(name => name.startsWith('Clearflow-LHM_') && !name.endsWith('.sig'));
    if (monitors.length > 1) throw new Error('Multiple sidecar packages.');
    if (monitors.length) items.push(await inspectSidecar(input, monitors[0], key, minisign, checkSources));
    if (names.includes('latest.json')) {
      items.push(await inspectSoftware(input, 'latest.json', key, minisign, base));
    }
    for (const [channel, { profile, variant }] of variants) {
      const name = 'firmware-rp2040-v2-' + channel + '.json';
      if (names.includes(name)) items.push(await inspectFirmware(input, name, key, minisign, profile, variant));
    }
    if (!items.length) throw new Error('No supported OTA manifest.');
    return items;
  });
}

export async function prepare(input, output, tag, publicKey, previousPath) {
  const previous = previousPath ? await readIndex(previousPath, publicKey) : null;
  if (previous?.release === tag) throw new Error('Release already published.');
  const channels = { ...previous?.channels };
  const files = [];
  for (const { channel, version, payload, metadata } of await inspect(input, tag, publicKey)) {
    const old = channels[channel];
    if (old && isOlder(version, old.version)) throw new Error('Cannot downgrade ' + channel);
    if (old?.version === version) {
      if (old.sha256 !== payload.entry.digest) throw new Error('Cannot replace published bytes: ' + channel);
      continue;
    }
    channels[channel] = { version, tag, sha256: payload.entry.digest };
    files.push(payload, ...metadata);
  }
  if (!files.length) throw new Error('No new versions to publish.');
  await mkdir(output);
  for (const item of files) await copyFile(item.path, join(output, item.name));
  await writeFile(join(input, 'index.payload'), JSON.stringify({ schema: 1, release: tag, channels }));
}

async function sums(directory) {
  const files = (await readdir(directory)).filter(name => !['SHA256SUMS.txt', 'SHA256SUMS.txt.sig'].includes(name));
  const lines = [];
  for (const name of files.sort()) {
    lines.push((await file(directory, name)).entry.digest + '  ' + name);
  }
  return lines.join('\n') + '\n';
}

export async function seal(input, output) {
  const payload = await readFile(join(input, 'index.payload'), 'utf8');
  const signature = (await readSmall(join(input, 'index.payload.sig'))).trim();
  await writeFile(join(output, 'ota.json'), JSON.stringify({ payload, signature }));
  await writeFile(join(output, 'SHA256SUMS.txt'), await sums(output));
}

export async function verifyDirectory(output, tag, publicKey, previousPath) {
  const index = await readIndex(join(output, 'ota.json'), publicKey);
  if (index.release !== tag) throw new Error('Wrong release tag.');
  const previous = previousPath ? await readIndex(previousPath, publicKey) : null;
  const expected = new Set(['ThirdPartySources.zip', 'ota.json', 'SHA256SUMS.txt', 'SHA256SUMS.txt.sig']);
  const updated = new Set();
  for (const item of await inspect(output, tag, publicKey, true)) {
    const entry = index.channels[item.channel];
    if (entry?.tag !== tag || entry.version !== item.version || entry.sha256 !== item.payload.entry.digest) {
      throw new Error('Index mismatch: ' + item.channel);
    }
    for (const upload of [item.payload, ...item.metadata]) expected.add(upload.name);
    updated.add(item.channel);
  }
  for (const [name, entry] of Object.entries(index.channels)) {
    if (entry.tag === tag && !updated.has(name)) throw new Error('Missing channel: ' + name);
    if (previous && entry.tag !== tag && JSON.stringify(previous.channels[name]) !== JSON.stringify(entry)) {
      throw new Error('Invalid inherited channel: ' + name);
    }
  }
  for (const [name, old] of Object.entries(previous?.channels ?? {})) {
    const current = index.channels[name];
    if (!current || (updated.has(name) && !isOlder(old.version, current.version))) {
      throw new Error('Missing or stale channel: ' + name);
    }
  }
  const names = await readdir(output);
  if (names.length !== expected.size || names.some(name => !expected.has(name))) throw new Error('Unexpected release assets.');
  const checksums = await file(output, 'SHA256SUMS.txt');
  if (await sums(output) !== await readSmall(checksums.path)) throw new Error('Checksum mismatch.');
  await withKey(publicKey, async (key, minisign) => {
    await verifySignature(checksums, await file(output, 'SHA256SUMS.txt.sig'), key, minisign);
  });
  return index;
}

if (import.meta.main) {
  const [action, input, output, tag, key, previous] = process.argv.slice(2);
  if (action === 'prepare') await prepare(input, output, tag, key, previous);
  else if (action === 'seal') await seal(input, output);
  else if (action === 'verify') await verifyDirectory(output, tag, key, previous);
  else throw new Error('Expected prepare, seal or verify.');
}
