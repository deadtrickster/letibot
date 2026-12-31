// Serve a directory over loopback for the browser tests: real HTTP, so the page has an origin, a
// content type and a same-origin data fetch, none of which `file://` gives. Node's stdlib only.
//
//   node serve.mjs --dir /path/to/ui --port 0        (prints `listening <port>`)
import { createServer } from 'node:http';
import { createReadStream, existsSync, statSync } from 'node:fs';
import { extname, join, normalize, resolve, sep } from 'node:path';

const args = process.argv.slice(2);
const flag = (name, fallback) => {
  const at = args.indexOf(`--${name}`);
  return at >= 0 && args[at + 1] ? args[at + 1] : fallback;
};

const root = resolve(flag('dir', process.cwd()));
const port = Number(flag('port', '0'));
const index = flag('index', 'preview.html');

const TYPES = {
  '.html': 'text/html; charset=utf-8',
  '.css': 'text/css; charset=utf-8',
  '.js': 'text/javascript; charset=utf-8',
  '.json': 'application/json; charset=utf-8',
  '.svg': 'image/svg+xml',
  '.png': 'image/png',
  '.wasm': 'application/wasm',
};

const server = createServer((req, res) => {
  const url = new URL(req.url, 'http://127.0.0.1');
  let path = decodeURIComponent(url.pathname);
  if (path === '/' || path === '') path = `/${index}`;
  const file = normalize(join(root, path));
  // A page test must never be able to read outside what it was given: this suite runs as the
  // person's own uid, and `/../../.ssh/id_ed25519` is a request a careless spec could make.
  if (file !== root && !file.startsWith(root + sep)) {
    res.writeHead(403, { 'content-type': 'text/plain' });
    return res.end('outside the served directory\n');
  }
  if (!existsSync(file) || !statSync(file).isFile()) {
    res.writeHead(404, { 'content-type': 'text/plain' });
    return res.end('not found\n');
  }
  // No caching and a fixed server clock: a shot taken twice must be the same page, and a stale
  // style sheet is the usual reason it is not.
  res.writeHead(200, {
    'content-type': TYPES[extname(file)] || 'application/octet-stream',
    'cache-control': 'no-store',
    'x-letibot-fixture-clock': '2026-01-01T00:00:00Z',
  });
  createReadStream(file).pipe(res);
});

server.listen(port, '127.0.0.1', () => {
  console.log(`listening ${server.address().port}`);
});
