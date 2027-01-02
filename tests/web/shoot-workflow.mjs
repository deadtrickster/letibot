#!/usr/bin/env node
/**
 * The workflow pages' shot matrix, taken through `tests/web/probe.mjs` (chrome-headless-shell over
 * CDP, no npm on the host). One picture per page per width per theme, and it exits non-zero if any
 * page overflows sideways or says anything in the console.
 *
 *     node tests/web/serve.mjs --dir ui --port 8791 --index runs.html &
 *     node tests/web/shoot-workflow.mjs --base http://127.0.0.1:8791 --out <dir> [--only name]
 *
 * The pages come from the fixture `ui/fixtures/runs.json` (real run directories): the runs list,
 * the newest failed/interrupted run, the newest done run with a session node selected, and the
 * running snapshot when the fixture carries one.
 */
import { spawnSync } from 'node:child_process';
import { mkdirSync, readFileSync } from 'node:fs';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const here = dirname(fileURLToPath(import.meta.url));
const root = resolve(here, '..', '..');
const args = process.argv.slice(2);
const flag = (name, fallback) => {
  const at = args.indexOf(`--${name}`);
  return at >= 0 && args[at + 1] ? args[at + 1] : fallback;
};
const base = flag('base', 'http://127.0.0.1:8791');
const out = resolve(flag('out', join(root, 'ui', 'shots')));
const only = flag('only', '');
mkdirSync(out, { recursive: true });

const LENSES = [
  [390, 844], [600, 900], [720, 900], [900, 1200], [1440, 900], [844, 390],
];
const THEMES = ['light', 'dark'];

const fixture = JSON.parse(readFileSync(join(root, 'ui', 'fixtures', 'runs.json'), 'utf8'));
const runs = fixture.runs || [];
const newest = (pick) => runs
  .filter(pick)
  .sort((a, b) => (b.started_ms || 0) - (a.started_ms || 0))[0];
const failed = newest((r) => ['failed', 'interrupted', 'stopped'].includes(r.state) && r.stopped_on);
const done = newest((r) => r.state === 'done');
const going = newest((r) => r.state === 'running');

// A session node of the done run, so the picture shows the answer and the session's numbers.
let doneStep = '';
if (done) {
  const doc = JSON.parse(readFileSync(join(root, 'ui', 'fixtures', 'api', `${done.run}.json`), 'utf8'));
  const node = (doc.nodes || []).find((n) => n.kind === 'session' && n.evidence && n.evidence.answer != null)
    || (doc.nodes || [])[0];
  if (node) doneStep = node.key;
}

const pages = [
  { name: 'runs', url: '/runs.html' },
];
if (failed) pages.push({ name: 'run-failed', url: `/run.html?run=${encodeURIComponent(failed.run)}` });
if (done) pages.push({ name: 'run-done', url: `/run.html?run=${encodeURIComponent(done.run)}` +
  (doneStep ? `&step=${encodeURIComponent(doneStep)}` : '') });
if (going) pages.push({ name: 'run-running', url: `/run.html?run=${encodeURIComponent(going.run)}` });

const WAIT = 'new Promise(r => { const t = setInterval(() => { if (window.__rendered) ' +
  '{ clearInterval(t); setTimeout(() => r(document.title), 400) } }, 20) })';

let bad = 0;
const shot = (page, w, h, theme) => {
  const name = `${page.name}-${w}x${h}-${theme}`;
  if (only && !name.includes(only)) return;
  const url = `${base}${page.url}${page.url.includes('?') ? '&' : '?'}theme=${theme}`;
  const file = join(out, `${name}.png`);
  const r = spawnSync(process.execPath, [
    join(here, 'probe.mjs'), url, String(w), String(h), '-', file, WAIT,
  ], { encoding: 'utf8', timeout: 90_000 });
  const lines = (r.stdout || '').split('\n').filter(Boolean);
  const verdict = lines.find((l) => l.includes('document sideways')) || '';
  const js = lines.find((l) => l.startsWith('  js:')) || '';
  const console_ = lines.filter((l) => l.includes('console:'));
  const ok = r.status === 0 && !console_.length;
  if (!ok) bad += 1;
  console.log(`${ok ? 'ok  ' : 'FAIL'} ${name}  ${verdict.trim()}${js ? '  ' + js.trim() : ''}` +
    (console_.length ? '\n    ' + console_.join('\n    ') : ''));
  if (r.status !== 0 && !verdict) console.log('    ' + (r.stderr || r.stdout || '').slice(0, 400));
};

for (const page of pages) {
  for (const [w, h] of LENSES) {
    for (const theme of THEMES) shot(page, w, h, theme);
  }
}
console.log(bad ? `${bad} picture(s) failed` : 'every picture clean');
process.exit(bad ? 1 : 0);
