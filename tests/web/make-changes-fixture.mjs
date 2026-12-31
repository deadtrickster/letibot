#!/usr/bin/env node
// Build the Changes page's fixture from a real repository: a branch of several commits off `main`,
// with the ugly cases the page must survive (a rename, a binary, a lockfile, a deleted file, a long
// path, a line longer than any card, a whitespace-only change).
//
//   node tests/web/make-changes-fixture.mjs        # writes ui/fixtures/changes.js
//
// The shape is `GET /v1/repos/{repo}/changes`'s, so the page is written against the endpoint and
// not against a mock: `range` is the whole branch, `commits[sha]` is that commit against its first
// parent, and `whitespace` is the range with `w=1`.

import { execFileSync } from 'node:child_process';
import { mkdtempSync, mkdirSync, writeFileSync, rmSync, chmodSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const here = dirname(fileURLToPath(import.meta.url));
const OUT = resolve(here, '../../ui/fixtures/changes.js');
const EMPTY_TREE = '4b825dc642cb6eb9a060e54bf8d69288fbee4904';
const MAX_FILES_WITH_HUNKS = 8;
const MAX_HUNK_LINES = 120;
const MAX_DIFF_CHARS = 20_000;
const LARGE_FILE_ROWS = 400;
const GENERATED = ['Cargo.lock', 'package-lock.json', 'pnpm-lock.yaml', 'yarn.lock', '.min.js', '.min.css', '.map'];

const GIT_ENV = {
  ...process.env,
  GIT_AUTHOR_NAME: 'Fixture',
  GIT_AUTHOR_EMAIL: 'fixture@example.invalid',
  GIT_COMMITTER_NAME: 'Fixture',
  GIT_COMMITTER_EMAIL: 'fixture@example.invalid',
  GIT_CONFIG_GLOBAL: '/dev/null',
  GIT_CONFIG_SYSTEM: '/dev/null',
};

function git(repo, args, at = '2026-01-01T00:00:00 +0000') {
  return execFileSync('git', args, {
    cwd: repo,
    env: { ...GIT_ENV, GIT_AUTHOR_DATE: at, GIT_COMMITTER_DATE: at },
    encoding: 'utf8',
    maxBuffer: 64 * 1024 * 1024,
  });
}

function put(repo, path, text) {
  const file = join(repo, path);
  mkdirSync(dirname(file), { recursive: true });
  writeFileSync(file, text);
}

const filler = (n, marker) => {
  const lines = [`// ${marker}`, ''];
  for (let i = 2; i < n; i++) lines.push(`fn filler_${i}(x: u32) -> u32 { x + ${i} }`);
  return lines.join('\n') + '\n';
};

function tail(url) {
  return url.trimEnd().replace(/\.git$/, '').split(/[/:]/).pop();
}

function isGenerated(path) {
  const name = path.split('/').pop();
  return GENERATED.some((g) => name === g || (g.startsWith('.') && name.endsWith(g)));
}

function kindOf(status) {
  return { A: 'new', D: 'deleted', R: 'renamed', C: 'copied', T: 'typechange' }[status[0]] || 'modified';
}

/** The same answer `gitdiff.rs` builds, from the same three git commands. */
function changes(repo, repoName, baseSha, headSha, whitespace, baseRef = 'main') {
  const w = whitespace ? ['-w'] : [];
  const commits = git(repo, ['--no-pager', 'log', '--shortstat', '-M', ...w, '--format=%x00%H%x00%s%x00%at%x00%an', `${baseSha}..${headSha}`]);
  const rawOut = git(repo, ['--no-pager', 'diff', '--no-color', '-M', ...w, '--raw', '-z', baseSha, headSha]);
  const numstatOut = git(repo, ['--no-pager', 'diff', '--no-color', '-M', ...w, '--numstat', '-z', baseSha, headSha]);
  const patch = git(repo, ['--no-pager', 'diff', '--no-color', '-M', ...w, '-U3', baseSha, headSha]);

  const commitRows = [];
  {
    const fields = commits.split('\0');
    for (let i = 1; i + 3 < fields.length; i += 4) {
      const [sha, subject, at, rest] = [fields[i], fields[i + 1], fields[i + 2], fields[i + 3]];
      const [author, stat] = rest.includes('\n') ? [rest.slice(0, rest.indexOf('\n')), rest.slice(rest.indexOf('\n') + 1)] : [rest, ''];
      let files = null;
      let added = null;
      let deleted = null;
      for (const part of stat.split(',')) {
        const n = Number(part.trim().split(/\s+/)[0]);
        if (Number.isNaN(n)) continue;
        if (part.includes('file')) files = n;
        else if (part.includes('insertion')) added = n;
        else if (part.includes('deletion')) deleted = n;
      }
      commitRows.push({ sha, short: sha.slice(0, 9), subject, at: Number(at.trim()), author: author.trim(), files, added, deleted });
    }
  }

  const raw = new Map();
  {
    const fields = rawOut.split('\0').filter((f) => f !== '');
    let i = 0;
    while (i < fields.length) {
      const meta = fields[i++];
      if (!meta.startsWith(':')) continue;
      const parts = meta.slice(1).split(' ');
      const status = parts[4];
      const two = status[0] === 'R' || status[0] === 'C';
      const oldPath = two ? fields[i++] : null;
      const path = fields[i++];
      raw.set(path, { status, oldPath });
    }
  }

  const numstat = [];
  {
    const fields = numstatOut.split('\0').filter((f) => f !== '');
    let i = 0;
    while (i < fields.length) {
      const [addedText, deletedText, ...rest] = fields[i++].split('\t');
      const added = addedText === '-' ? null : Number(addedText);
      const deleted = deletedText === '-' ? null : Number(deletedText);
      const pathText = rest.join('\t');
      if (pathText === '') {
        const oldPath = fields[i++];
        const path = fields[i++];
        numstat.push({ added, deleted, oldPath, path });
      } else {
        numstat.push({ added, deleted, oldPath: null, path: pathText });
      }
    }
  }

  const hunksByPath = parsePatch(patch);

  const files = [];
  let addedTotal = 0;
  let deletedTotal = 0;
  let charsLeft = MAX_DIFF_CHARS;
  let filesLeft = MAX_FILES_WITH_HUNKS;
  for (const entry of numstat) {
    addedTotal += entry.added || 0;
    deletedTotal += entry.deleted || 0;
    const meta = raw.get(entry.path) || { status: 'M', oldPath: null };
    const folded = isGenerated(entry.path)
      ? 'generated'
      : (entry.added || 0) + (entry.deleted || 0) > LARGE_FILE_ROWS
        ? 'large'
        : null;
    // Folded is why the card starts closed, not that there is nothing to open: a folded file
    // still carries its hunks, so the card's `+` has rows to show.
    let hunks = [];
    let truncated = false;
    if (filesLeft === 0 || charsLeft === 0) truncated = true;
    else {
      filesLeft -= 1;
      [hunks, truncated] = fit(hunksByPath.get(entry.path) || [], (n) => {
        charsLeft -= n;
        return charsLeft;
      });
    }
    files.push({
      path: entry.path,
      old_path: entry.oldPath || meta.oldPath || null,
      kind: kindOf(meta.status),
      added: entry.added,
      deleted: entry.deleted,
      binary: entry.added === null,
      folded,
      truncated,
      hunks,
    });
  }

  // `--abbrev-ref` names a branch only for the commit that is its tip, as git itself does.
  const atHead = headSha === git(repo, ['rev-parse', 'HEAD']).trim();
  const branch = atHead ? git(repo, ['rev-parse', '--abbrev-ref', 'HEAD']).trim() : '';
  return {
    repo: repoName,
    whitespace,
    base: { ref: baseRef, from: baseRef === 'main' ? 'branch' : 'asked', sha: baseSha },
    head: { ref: 'HEAD', branch, sha: headSha },
    merge_base: baseSha,
    commits: commitRows,
    totals: { added: addedTotal, deleted: deletedTotal, files: numstat.length },
    files,
    files_total: numstat.length,
    truncated: false,
  };
}

function fit(hunks, spend) {
  const kept = [];
  let rows = 0;
  let cut = false;
  for (const hunk of hunks) {
    if (rows >= MAX_HUNK_LINES) { cut = true; break; }
    const lines = [];
    for (const line of hunk.lines) {
      if (rows >= MAX_HUNK_LINES) { cut = true; break; }
      const left = spend(line.text.length);
      if (left < 0) { cut = true; break; }
      rows += 1;
      lines.push(line);
    }
    if (!lines.length) { cut = true; break; }
    kept.push({ ...hunk, lines });
  }
  return [kept, cut];
}

function parsePatch(patch) {
  const byPath = new Map();
  let path = '';
  let hunks = [];
  let hunk = null;
  let oldAt = 0;
  let newAt = 0;
  const flush = () => {
    if (path) byPath.set(path, hunks);
    hunks = [];
    hunk = null;
  };
  for (const line of patch.split('\n')) {
    if (line.startsWith('diff --git ')) {
      flush();
      path = line.slice('diff --git '.length).split(' b/').pop();
      continue;
    }
    // A hunk header ends the hunk before it: the second hunk's numbers are its own.
    const head = /^@@ -(\d+)(?:,(\d+))? \+(\d+)(?:,(\d+))? @@(.*)$/.exec(line);
    if (head) {
      oldAt = Number(head[1]);
      newAt = Number(head[3]);
      hunk = {
        old_start: Number(head[1]),
        old_lines: head[2] === undefined ? 1 : Number(head[2]),
        new_start: Number(head[3]),
        new_lines: head[4] === undefined ? 1 : Number(head[4]),
        heading: head[5].trim() || null,
        lines: [],
      };
      hunks.push(hunk);
      continue;
    }
    if (hunk) {
      const mark = line[0];
      const text = line.slice(1);
      if (mark === ' ') hunk.lines.push({ op: 'context', old: oldAt++, new: newAt++, text });
      else if (mark === '-') hunk.lines.push({ op: 'del', old: oldAt++, new: null, text });
      else if (mark === '+') hunk.lines.push({ op: 'add', old: null, new: newAt++, text });
      else if (mark === '\\') hunk.lines.push({ op: 'nonl', old: null, new: null, text: text.trim() });
      continue;
    }
    if (line.startsWith('+++ ')) {
      const name = line.slice(4).split('\t')[0];
      if (name !== '/dev/null') path = name.replace(/^b\//, '');
    }
  }
  flush();
  return byPath;
}

const repo = mkdtempSync(join(tmpdir(), 'letibot-changes-fixture-'));
try {
  git(repo, ['init', '--quiet', '-b', 'main']);
  put(repo, 'src/resolve.rs', filler(60, 'the branch base'));
  put(repo, 'src/old-name.rs', filler(12, 'renamed later'));
  put(repo, 'docs/notes.md', '# notes\n\none line.\n');
  put(repo, 'assets/blob.dat', Buffer.from([0x00, 0x01, 0x02, 0xff, 0x00, 0x7f]));
  put(repo, 'src/goes-away.rs', filler(214, 'deleted on the branch'));
  git(repo, ['add', '-A']);
  git(repo, ['commit', '--quiet', '-m', 'base: the repository before the branch']);
  const base = git(repo, ['rev-parse', 'HEAD']).trim();

  git(repo, ['checkout', '--quiet', '-b', 'topic']);

  // 1: a one-word change and a line added.
  put(repo, 'src/resolve.rs', filler(60, 'the branch base').replace('fn filler_5(x: u32) -> u32 { x + 5 }', 'fn checkout(x: u32) -> u32 { x + 5 }'));
  git(repo, ['add', '-A']);
  git(repo, ['commit', '--quiet', '-m', 'resolve: rename the entry point to checkout'], '2026-01-02T10:00:00 +0000');

  // 2: a lockfile nobody reads line by line.
  put(repo, 'Cargo.lock', 'version = 4\n\n[[package]]\nname = "letibot"\nversion = "0.7.2"\n');
  git(repo, ['add', '-A']);
  git(repo, ['commit', '--quiet', '-m', 'deps: bump the lockfile'], '2026-01-02T11:00:00 +0000');

  // 3: a rename with no edits, and a binary.
  git(repo, ['mv', 'src/old-name.rs', 'src/new-name.rs']);
  writeFileSync(join(repo, 'assets/blob.dat'), Buffer.from([0x00, 0x01, 0x02, 0xff, 0x00, 0x80, 0x01]));
  git(repo, ['add', '-A']);
  git(repo, ['commit', '--quiet', '-m', 'rename old-name.rs, and a picture'], '2026-01-02T12:00:00 +0000');

  // 4: a path long enough to need the middle ellipsis, and a line longer than any card.
  put(
    repo,
    'crates/bridge/src/head_api/a_really_long_module_name_that_never_fits_the_sidebar_width.rs',
    'pub const PATH_REPOS: &str = "/v1/repos";\n',
  );
  put(
    repo,
    'src/resolve.rs',
    filler(60, 'the branch base')
      .replace('fn filler_5(x: u32) -> u32 { x + 5 }', 'fn checkout(x: u32) -> u32 { x + 5 }')
      .replace('fn filler_20(x: u32) -> u32 { x + 20 }', '    let long = "when a line is longer than the card the code column scrolls on its own, the numbers stay where they are, and the reader needs to know there is more to the right";'),
  );
  git(repo, ['add', '-A']);
  git(repo, ['commit', '--quiet', '-m', 'repos: name the repository reads'], '2026-01-02T13:00:00 +0000');

  // 5: a deletion.
  rmSync(join(repo, 'src/goes-away.rs'));
  git(repo, ['add', '-A']);
  git(repo, ['commit', '--quiet', '-m', 'drop the old diff reader'], '2026-01-02T14:00:00 +0000');

  // 6: whitespace only, and a new executable.
  put(repo, 'docs/notes.md', '# notes\n\none line.\n');
  put(repo, 'docs/notes.md', '# notes\n\n  one line.  \n');
  put(repo, 'scripts/run-check.sh', '#!/bin/sh\nset -eu\n\nexec cargo test -p bridge "$@"\n');
  chmodSync(join(repo, 'scripts/run-check.sh'), 0o755);
  git(repo, ['add', '-A']);
  git(repo, ['commit', '--quiet', '-m', 'docs: whitespace, and a check script'], '2026-01-02T15:00:00 +0000');

  const head = git(repo, ['rev-parse', 'HEAD']).trim();
  const range = changes(repo, 'letibot', base, head, false);
  const whitespace = changes(repo, 'letibot', base, head, true);
  const commits = {};
  const commitsW = {};
  for (const c of range.commits) {
    const parent = git(repo, ['rev-parse', '--verify', '--quiet', `${c.sha}^`]).trim();
    const against = parent || EMPTY_TREE;
    commits[c.sha] = { ...changes(repo, 'letibot', against, c.sha, false, against === EMPTY_TREE ? 'empty tree' : against.slice(0, 9)), commit: { sha: c.sha } };
    commitsW[c.sha] = { ...changes(repo, 'letibot', against, c.sha, true, against === EMPTY_TREE ? 'empty tree' : against.slice(0, 9)), commit: { sha: c.sha } };
  }

  mkdirSync(dirname(OUT), { recursive: true });
  const banner =
    '// Generated by tests/web/make-changes-fixture.mjs from a real `git diff`; do not hand-edit.\n' +
    `// base ${base} head ${head}\n`;
  writeFileSync(OUT, banner + 'window.LETIBOT_CHANGES = ' + JSON.stringify({ range, whitespace, commits, commits_w: commitsW }, null, 1) + ';\n');
  console.log(`wrote ${OUT}`);
  console.log(`${range.commits.length} commits, ${range.files.length} files, +${range.totals.added} -${range.totals.deleted}`);
  for (const f of range.files) {
    console.log(`  ${f.kind.padEnd(8)} ${f.path} +${f.added} -${f.deleted} folded=${f.folded} hunks=${f.hunks.length}`);
  }
} finally {
  rmSync(repo, { recursive: true, force: true });
}
