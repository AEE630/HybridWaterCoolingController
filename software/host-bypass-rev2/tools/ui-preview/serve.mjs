/**
 * Zero-dependency static server for the preview page.
 *
 *   node tools/ui-preview/serve.mjs [port]
 *
 * It serves the repository root so `tools/ui-preview/index.html` can import the
 * real `crates/bypass-gui/frontend` modules unchanged. The preview lives outside
 * `frontendDist` and is never part of the Tauri bundle.
 */
import { createServer } from 'node:http';
import { readFile, stat } from 'node:fs/promises';
import { extname, join, resolve, sep } from 'node:path';
import { fileURLToPath } from 'node:url';

const here = fileURLToPath(new URL('.', import.meta.url));
const root = resolve(here, '..', '..');
const port = Number(process.argv[2] || process.env.PORT || 4173);
const host = '127.0.0.1';

const MIME = {
  '.html': 'text/html; charset=utf-8',
  '.js': 'text/javascript; charset=utf-8',
  '.mjs': 'text/javascript; charset=utf-8',
  '.css': 'text/css; charset=utf-8',
  '.json': 'application/json; charset=utf-8',
  '.svg': 'image/svg+xml',
  '.png': 'image/png',
  '.ico': 'image/x-icon',
  '.map': 'application/json; charset=utf-8',
};

function send(res, status, body, type = 'text/plain; charset=utf-8') {
  res.writeHead(status, {
    'Content-Type': type,
    'Cache-Control': 'no-store',
    'X-Content-Type-Options': 'nosniff',
  });
  if (body !== null && body !== undefined) res.end(body);
  else res.end();
}

const server = createServer(async (req, res) => {
  if (req.method !== 'GET' && req.method !== 'HEAD') {
    send(res, 405, 'method not allowed');
    return;
  }
  let pathname;
  try {
    const url = new URL(req.url || '/', `http://${host}`);
    pathname = decodeURIComponent(url.pathname);
  } catch {
    send(res, 400, 'bad request');
    return;
  }
  if (pathname === '/' || pathname === '') {
    res.writeHead(302, { Location: '/tools/ui-preview/index.html' });
    res.end();
    return;
  }
  const relative = pathname.replace(/^\/+/, '');
  const target = resolve(join(root, relative));
  if (target !== root && !target.startsWith(root + sep)) {
    send(res, 403, 'forbidden');
    return;
  }
  try {
    const info = await stat(target);
    if (!info.isFile()) {
      send(res, 404, 'not found');
      return;
    }
    const body = req.method === 'HEAD' ? null : await readFile(target);
    send(res, 200, body, MIME[extname(target).toLowerCase()] || 'application/octet-stream');
  } catch (error) {
    if (error && error.code === 'ENOENT') send(res, 404, 'not found');
    else send(res, 500, 'internal error');
  }
});

server.on('error', (error) => {
  if (error && error.code === 'EADDRINUSE') {
    console.error(`port ${port} is already in use; try: node tools/ui-preview/serve.mjs ${port + 1}`);
    process.exitCode = 1;
    return;
  }
  console.error(error);
  process.exitCode = 1;
});

server.listen(port, host, () => {
  const url = `http://${host}:${port}/tools/ui-preview/index.html`;
  console.log(`UI preview: ${url}`);
  console.log('Ctrl+C to stop. This page is outside the Tauri frontendDist.');
});
