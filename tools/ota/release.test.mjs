import assert from 'node:assert/strict';
import { execFile } from 'node:child_process';
import { createHash } from 'node:crypto';
import { mkdtemp, mkdir, readFile, rm, writeFile, readdir } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { dirname, join, resolve } from 'node:path';
import { test } from 'node:test';
import { promisify } from 'node:util';
import { fileURLToPath } from 'node:url';
import { prepare, seal, verifyDirectory, releases, readIndex } from './release.mjs';

const minisign = process.env.OTA_MINISIGN || 'minisign';
const exec = promisify(execFile);
const tag = 'release-2026.12.26.1';
const releaseBase = releases + 'download/' + tag + '/';

async function sandbox(t) {
  const parent = resolve(tmpdir());
  const root = await mkdtemp(join(parent, 'clearflow-ota-'));
  t.after(async () => {
    if (dirname(resolve(root)) === parent) await rm(root, { recursive: true, force: true });
  });
  return root;
}

async function createKey(root) {
  const privateKey = join(root, 'test.key');
  const rawPublicKey = join(root, 'minisign.pub');
  const publicKey = join(root, 'release.pub');
  await exec(minisign, ['-G', '-W', '-p', rawPublicKey, '-s', privateKey]);
  await writeFile(publicKey, (await readFile(rawPublicKey)).toString('base64'));
  return { privateKey, publicKey };
}

async function sign(directory, filename, version, key, timestamp = 1) {
  const path = join(directory, filename);
  const sig = path + '.sig';
  const comment = 'timestamp:' + timestamp + '\tfile:' + filename + '\tversion:' + version;
  await exec(minisign, ['-S', '-s', key, '-t', comment, '-x', sig, '-m', path]);
  const encoded = (await readFile(sig)).toString('base64');
  await writeFile(sig, encoded);
  return encoded;
}

async function createRelease(directory, key, softwareVersion, firmwareVersion, content, base = releaseBase) {
  await mkdir(directory);
  const installer = 'Clearflow_' + softwareVersion + '_x64-setup.exe';
  await writeFile(join(directory, installer), content);
  const signature = await sign(directory, installer, softwareVersion, key);
  const manifest = {
    version: softwareVersion,
    platforms: { 'windows-x86_64-nsis': { signature, url: base + installer } },
  };
  await writeFile(join(directory, 'latest.json'), JSON.stringify(manifest));
  return { installer, ...(await createFirmware(directory, key, firmwareVersion, content)) };
}

async function createFirmware(directory, key, version, content, profile = 'provisional', variant = 'panel', imageId = 1) {
  const image = 'rp2040-v2-' + profile + '-' + variant + '-' + version + '.uf2';
  const manifest = 'firmware-rp2040-v2-' + profile + '-' + variant + '.json';
  const bytes = Buffer.alloc(1024);
  for (let i = 0; i < 2; i++) {
    [0x0a324655, 0x9e5d5157, 0x2000, 0x10000000 + 256 * i, 256, i, 2, 0xe48bff56]
      .forEach((word, index) => bytes.writeUInt32LE(word, i * 512 + index * 4));
    bytes.writeUInt32LE(0x0ab16f30, i * 512 + 508);
  }
  bytes.write('HWCC:rp2040_v2B', 32);
  version.split('.').forEach((part, i) => bytes.writeUInt16LE(Number(part), 48 + i * 2));
  bytes[54] = Number(profile === 'confirmed');
  bytes[55] = imageId;
  bytes.write(content, 64);
  await writeFile(join(directory, image), bytes);
  const firmware = {
    schema: 2, board: 'rp2040_v2', outputs_confirmed: profile === 'confirmed', variant, version,
    sha256: createHash('sha256').update(bytes).digest('hex'), size: bytes.length,
  };
  // Preserve signed whitespace and newline bytes across publication.
  await writeFile(join(directory, manifest), JSON.stringify(firmware, null, 2) + '\r\n');
  const firmwareSignature = await sign(directory, manifest, version, key);
  return { image, manifest, firmwareSignature, bytes };
}

async function finish(input, output, key, batch, previous) {
  await prepare(input, output, batch, key.publicKey, previous);
  await writeFile(join(output, 'ThirdPartySources.zip'), 'test source archive');
  await sign(input, 'index.payload', '1.0.0', key.privateKey);
  await seal(input, output);
  await sign(output, 'SHA256SUMS.txt', '1.0.0', key.privateKey);
  return verifyDirectory(output, batch, key.publicKey, previous);
}

test('signed batches keep unchanged channels pinned to original assets', async t => {
  const root = await sandbox(t);
  const key = await createKey(root);
  const input = join(root, 'input');
  const first = join(root, 'first');
  const prior = join(first, 'ota.json');
  const { installer, image } = await createRelease(input, key.privateKey, '1.0.0', '1.1.0', 'one');
  const initial = await finish(input, first, key, tag);
  const second = join(root, 'second');
  const next = 'release-2026.12.27.1';
  await sign(input, installer, '1.0.0', key.privateKey, 2);
  const latest = JSON.parse(await readFile(join(input, 'latest.json')));
  latest.platforms['windows-x86_64-nsis'].url = releases + 'download/' + next + '/' + installer;
  latest.platforms['windows-x86_64-nsis'].signature = await readFile(join(input, installer + '.sig'), 'utf8');
  await writeFile(join(input, 'latest.json'), JSON.stringify(latest));
  await createFirmware(input, key.privateKey, '1.2.0', 'two');
  const updated = await finish(input, second, key, next, prior);
  assert.deepEqual(updated.channels.software, initial.channels.software);
  assert.equal(updated.channels['provisional-panel'].tag, next);
  assert.ok(!(await readdir(second)).includes(installer));
  await createFirmware(input, key.privateKey, '1.1.0', 'changed');
  await assert.rejects(prepare(input, second, next, key.publicKey, prior), /replace/);
  await createFirmware(input, key.privateKey, '0.1.0', 'older');
  await assert.rejects(prepare(input, second, next, key.publicKey, prior), /downgrade/);
  await writeFile(join(first, image), 'tamper');
  await assert.rejects(verifyDirectory(first, tag, key.publicKey), /disagrees/);
  const envelope = JSON.parse(await readFile(prior));
  envelope.payload = envelope.payload.replace('1.0.0', '9.9.9');
  await writeFile(prior, JSON.stringify(envelope));
  await assert.rejects(readIndex(prior, key.publicKey), /Signature/);
});

test('standalone signed x64 monitor preserves older clients and can be installed independently', async t => {
  const root = await sandbox(t);
  const key = await createKey(root);
  const base = fileURLToPath(new URL('../../', import.meta.url));
  const initial = join(root, 'initial');
  const previous = join(root, 'previous');
  await createRelease(initial, key.privateKey, '1.0.0', '1.1.0', 'existing');
  const before = await finish(initial, previous, key, tag);
  const input = join(root, 'monitor');
  const output = join(root, 'assets');
  const prior = join(previous, 'ota.json');
  const next = 'release-2026.12.27.1';
  await exec('python', ['-B', 'tools/sidecar.py', 'build', input], { cwd: base });
  const [name] = await readdir(input);
  const [, version] = /^Clearflow-LHM_([0-9.]+)_win-x64\.zip$/.exec(name);
  await sign(input, name, '9.99.999', key.privateKey);
  await assert.rejects(prepare(input, output, next, key.publicKey, prior), /signed version/);
  await sign(input, name, version, key.privateKey);
  await prepare(input, output, next, key.publicKey, prior);
  await exec('python', ['-B', 'tools/distribution.py', '--assets', output], { cwd: base });
  await sign(input, 'index.payload', '1.0.0', key.privateKey);
  await seal(input, output);
  await sign(output, 'SHA256SUMS.txt', '1.0.0', key.privateKey);
  const index = await verifyDirectory(output, next, key.publicKey, prior);
  assert.deepEqual(index.channels.software, before.channels.software);
  assert.deepEqual(index.channels['provisional-panel'], before.channels['provisional-panel']);
  assert.equal(index.channels.sidecar.version, version);
  assert.equal(index.channels.sidecar.tag, next);
  if (process.platform === 'win32') {
    const { stdout } = await exec('cargo', ['test', '--locked', '-p', 'bypass-gui', '--bin', 'bypass-gui',
      'signed_sidecar_install', '--', '--ignored'], {
      cwd: join(base, 'software/host-bypass-rev2'),
      env: { ...process.env, HWCC_TEST_ASSETS: output, HWCC_TEST_PUBLIC_KEY: key.publicKey },
    });
    assert.match(stdout, /signed_sidecar_install .* ok/);
  }
  const last = join(root, 'last');
  const firmware = join(root, 'firmware');
  await mkdir(firmware);
  await createFirmware(firmware, key.privateKey, '1.2.0', 'new firmware');
  const after = await finish(firmware, last, key, 'release-2026.12.27.2', join(output, 'ota.json'));
  assert.deepEqual(after.channels.sidecar, index.channels.sidecar);
  await writeFile(join(output, name), 'tampered');
  await assert.rejects(verifyDirectory(output, next, key.publicKey, prior), /Signature/);
});

test('isolates all six board variants and rejects profile or image identity mismatch', async t => {
  const root = await sandbox(t);
  const key = await createKey(root);
  const input = join(root, 'input');
  await mkdir(input);
  const variants = ['panel', 'headless', 'display-only', 'panel-dma', 'v1backport', 'v1backport-usb-recovery'];
  for (const [i, variant] of variants.entries()) {
    await createFirmware(input, key.privateKey, '0.2.1', variant, i < 4 ? 'provisional' : 'confirmed', variant, i + 1);
  }
  const output = join(root, 'assets');
  const index = await finish(input, output, key, tag);
  assert.equal(Object.keys(index.channels).length, 6);
  await createFirmware(input, key.privateKey, '0.2.1', 'wrong', 'confirmed', 'v1backport', 6);
  await assert.rejects(prepare(input, output, tag, key.publicKey), /variant/);
  const bad = join(root, 'bad');
  await mkdir(bad);
  await createFirmware(bad, key.privateKey, '0.2.1', 'bad', 'provisional', 'v1backport', 5);
  await assert.rejects(prepare(bad, output, tag, key.publicKey), /supported/);
});

test('refuses wrong signing keys, external URLs, invalid tags and unsigned extras', async t => {
  const root = await sandbox(t);
  const key = await createKey(root);
  const other = await createKey(await sandbox(t));
  const input = join(root, 'input');
  const output = join(root, 'assets');
  await createRelease(input, key.privateKey, '1.0.0', '1.0.0', 'test');
  await assert.rejects(prepare(input, output, tag, other.publicKey), /Signature/);
  await assert.rejects(prepare(input, output, '../main', key.publicKey), /tag/);
  await finish(input, output, key, tag);
  const supplement = join(output, 'ThirdPartySources.zip');
  const original = await readFile(supplement);
  await rm(supplement);
  await assert.rejects(verifyDirectory(output, tag, key.publicKey), /Unexpected/);
  await writeFile(supplement, 'changed');
  await assert.rejects(verifyDirectory(output, tag, key.publicKey), /Checksum/);
  await writeFile(supplement, original);
  await writeFile(join(output, 'unrelated.txt'), 'extra');
  await assert.rejects(verifyDirectory(output, tag, key.publicKey), /Unexpected/);
  const untrusted = join(root, 'untrusted');
  await createRelease(untrusted, key.privateKey, '1.0.0', '1.0.0', 'test', 'https://example.org/');
  await assert.rejects(prepare(untrusted, output, tag, key.publicKey), /GitHub/);
});
