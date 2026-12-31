#!/usr/bin/env node
// Build the diff card's hard cases in a scratch repository and write the card's fixture from
// `git diff`, so every number on the card is git's and the rows add up to the header.
//
//   node tests/web/make-diff-fixture.mjs        # writes ui/fixtures/diff-card.js
//
// The fixture is committed: the shot harness runs in a container with no git in it, and a page
// under file:// cannot fetch JSON. It is written as a JS file that sets one global.

import { execFileSync } from 'node:child_process';
import { mkdtempSync, mkdirSync, writeFileSync, rmSync, chmodSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const here = dirname(fileURLToPath(import.meta.url));
const OUT = resolve(here, '../../ui/fixtures/diff-card.js');

// Fixed author, dates and no local config: the same run gives the same file.
const GIT_ENV = {
  ...process.env,
  GIT_AUTHOR_NAME: 'Fixture',
  GIT_AUTHOR_EMAIL: 'fixture@example.invalid',
  GIT_COMMITTER_NAME: 'Fixture',
  GIT_COMMITTER_EMAIL: 'fixture@example.invalid',
  GIT_AUTHOR_DATE: '2026-01-01T00:00:00 +0000',
  GIT_COMMITTER_DATE: '2026-01-01T00:00:00 +0000',
  GIT_CONFIG_GLOBAL: '/dev/null',
  GIT_CONFIG_SYSTEM: '/dev/null',
};

function git(repo, args) {
  return execFileSync('git', args, { cwd: repo, env: GIT_ENV, encoding: 'utf8' });
}

function put(repo, path, text) {
  const file = join(repo, path);
  mkdirSync(dirname(file), { recursive: true });
  writeFileSync(file, text);
}

/** A Rust-looking file with `n` filler lines, so a hunk can sit far from another hunk. */
function rustFile(n, marker) {
  const lines = ['use std::path::Path;', '', '// ' + marker, ''];
  for (let i = lines.length; i < n; i++) lines.push(`fn filler_${i}(x: u32) -> u32 { x + ${i} }`);
  return lines.join('\n') + '\n';
}

/** src/resolve.rs: 60 lines, the four hard lines at 6, 10, 11 and 44. */
function resolveSource(over) {
  const lines = ['use std::path::Path;', '', '// the branch base', ''];
  for (let i = 4; i < 60; i++) lines.push(`fn filler_${i}(x: u32) -> u32 { x + ${i} }`);
  lines[5] = over.base;
  lines[9] = over.trailing;
  lines[10] = over.tabbed;
  lines[43] = over.longLine;
  if (over.extra) lines.splice(44, 0, over.extra);
  return lines.join('\n') + '\n';
}

const RESOLVE_BASE = {
  base: '    let base = resolve(worktree);',
  trailing: '    let trailing = "";',
  tabbed: '    let tabbed = 0;',
  longLine: '    let merge_base = git(worktree, &["merge-base"]);',
};
const RESOLVE_HEAD = {
  base: '    let base = checkout(worktree);',
  trailing: '    let trailing = "note "; ',
  tabbed: '\tlet tabbed = 1;\t/* end */',
  longLine:
    '    let long = "when a line is longer than the card the code column scrolls on its own, the numbers stay where they are, and the reader needs to know there is more to the right";',
  extra: '    let added_after_long_run = true;',
};

const repo = mkdtempSync(join(tmpdir(), 'letibot-diff-fixture-'));
try {
  git(repo, ['init', '--quiet', '-b', 'main']);

  // --- base -------------------------------------------------------------------
  put(repo, 'src/resolve.rs', resolveSource(RESOLVE_BASE));
  put(repo, 'src/old-name.rs', rustFile(12, 'renamed later'));
  put(repo, 'src/renamed-and-edited.rs', rustFile(20, 'renamed and edited'));
  put(repo, 'src/goes-away.rs', rustFile(214, 'deleted in the head commit'));
  put(repo, 'src/no-eof-newline.txt', 'first line\nsecond line\n');
  put(repo, 'docs/blob.dat', Buffer.from([0x00, 0x01, 0x02, 0xff, 0xfe, 0x00, 0x7f, 0x80]));
  git(repo, ['add', '-A']);
  git(repo, ['commit', '--quiet', '-m', 'base']);
  const base = git(repo, ['rev-parse', 'HEAD']).trim();

  // --- head -------------------------------------------------------------------
  // Two hunks a long unchanged run apart: a one-word change, a trailing space, a tab,
  // and a line longer than any card.
  put(repo, 'src/resolve.rs', resolveSource(RESOLVE_HEAD));

  git(repo, ['mv', 'src/old-name.rs', 'src/new-name.rs']);
  git(repo, ['mv', 'src/renamed-and-edited.rs', 'src/edited-name.rs']);
  put(repo, 'src/edited-name.rs', rustFile(20, 'renamed, and one line changed').replace('fn filler_5(x: u32) -> u32 { x + 5 }', 'fn filler_5(x: u32) -> u32 { x + 50 }'));

  rmSync(join(repo, 'src/goes-away.rs'));

  // No newline at the end of file, as its own hard case.
  put(repo, 'src/no-eof-newline.txt', 'first line\nsecond line changed');

  // A new file with the executable bit.
  put(repo, 'scripts/run-check.sh', '#!/bin/sh\nset -eu\n\nexec cargo test -p bridge \"$@\"\n');
  chmodSync(join(repo, 'scripts/run-check.sh'), 0o755);

  // A binary that changed.
  writeFileSync(join(repo, 'docs/blob.dat'), Buffer.from([0x00, 0x01, 0x02, 0xff, 0xfe, 0x00, 0x7f, 0x81, 0x00]));

  git(repo, ['add', '-A']);
  git(repo, ['commit', '--quiet', '-m', 'the change the card shows']);
  const headSha = git(repo, ['rev-parse', 'HEAD']).trim();

  const patch = git(repo, ['diff', '--no-color', '--no-ext-diff', '-U3', '--find-renames', base, headSha]);
  const fixture = parsePatch(patch);

  const banner =
    '// Generated by tests/web/make-diff-fixture.mjs from a real `git diff`; do not hand-edit.\n' +
    `// base ${base} head ${headSha}\n`;
  mkdirSync(dirname(OUT), { recursive: true });
  writeFileSync(OUT, banner + 'window.LETIBOT_DIFF_FIXTURE = ' + JSON.stringify(fixture, null, 1) + ';\n');

  const files = fixture.files.length;
  const rows = fixture.files.reduce((n, f) => n + f.hunks.reduce((m, h) => m + h.lines.length, 0), 0);
  console.log(`wrote ${OUT}`);
  console.log(`${files} files, ${rows} diff rows`);
  for (const f of fixture.files) {
    const add = f.hunks.reduce((n, h) => n + h.lines.filter((l) => l.kind === 'add').length, 0);
    const del = f.hunks.reduce((n, h) => n + h.lines.filter((l) => l.kind === 'del').length, 0);
    console.log(
      `  ${f.kind.padEnd(7)} ${f.path}${f.renamed_from ? ' (was ' + f.renamed_from + ')' : ''}` +
        ` +${add} -${del} hunks=${f.hunks.length} binary=${f.binary}`,
    );
  }
} finally {
  rmSync(repo, { recursive: true, force: true });
}

/** Parse `git diff -p` output into files, hunks and rows. Paths in this fixture are ASCII. */
function parsePatch(patch) {
  const files = [];
  let file = null;
  let hunk = null;
  let oldNo = 0;
  let newNo = 0;

  for (const raw of patch.split('\n')) {
    if (raw.startsWith('diff --git ')) {
      // A binary file has no ---/+++ lines, so the path comes from the header.
      const m = /^diff --git a\/(\S+) b\/(\S+)$/.exec(raw);
      file = {
        path: m ? m[2] : null,
        renamed_from: null,
        kind: 'modified',
        binary: false,
        mode: null,
        hunks: [],
      };
      files.push(file);
      hunk = null;
      continue;
    }
    if (!file) continue;

    if (raw.startsWith('rename from ')) {
      file.renamed_from = raw.slice('rename from '.length);
      file.kind = 'renamed';
      continue;
    }
    if (raw.startsWith('rename to ')) {
      file.path = raw.slice('rename to '.length);
      continue;
    }
    if (raw.startsWith('new file mode ')) {
      file.kind = 'new';
      file.mode = raw.slice('new file mode '.length);
      continue;
    }
    if (raw.startsWith('deleted file mode ')) {
      file.kind = 'deleted';
      file.mode = raw.slice('deleted file mode '.length);
      continue;
    }
    if (raw.startsWith('Binary files ')) {
      file.binary = true;
      continue;
    }
    if (raw.startsWith('--- ')) {
      if (!file.path) {
        const p = raw.slice(4).replace(/^[ab]\//, '').replace(/\t.*$/, '');
        if (p !== '/dev/null') file.path = p;
      }
      continue;
    }
    if (raw.startsWith('+++ ')) {
      const p = raw.slice(4).replace(/^[ab]\//, '').replace(/\t.*$/, '');
      if (p !== '/dev/null') file.path = p;
      continue;
    }
    if (raw.startsWith('@@')) {
      const m = /^@@ -(\d+)(?:,(\d+))? \+(\d+)(?:,(\d+))? @@(.*)$/.exec(raw);
      if (!m) continue;
      oldNo = Number(m[1]);
      newNo = Number(m[3]);
      hunk = {
        old_start: Number(m[1]),
        old_count: m[2] === undefined ? 1 : Number(m[2]),
        new_start: Number(m[3]),
        new_count: m[4] === undefined ? 1 : Number(m[4]),
        heading: m[5] ? m[5].trim() : null,
        lines: [],
      };
      file.hunks.push(hunk);
      continue;
    }
    if (!hunk) continue;

    const mark = raw[0];
    const text = raw.slice(1);
    if (mark === ' ') {
      hunk.lines.push({ kind: 'ctx', old: oldNo++, new: newNo++, text });
    } else if (mark === '-') {
      hunk.lines.push({ kind: 'del', old: oldNo++, new: null, text });
    } else if (mark === '+') {
      hunk.lines.push({ kind: 'add', old: null, new: newNo++, text });
    } else if (mark === '\\') {
      // "\ No newline at end of file": the renderer gives it its own row.
      hunk.lines.push({ kind: 'nonl', old: null, new: null, text: text.trim() });
    }
  }

  return {
    generated_by: 'tests/web/make-diff-fixture.mjs',
    files: files.filter((f) => f.path),
  };
}
