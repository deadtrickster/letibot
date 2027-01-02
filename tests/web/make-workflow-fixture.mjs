#!/usr/bin/env node
/**
 * The run page's fixture: the JSON `GET /v1/workflows…` answers, folded out of a REAL run
 * directory by the same rules `crates/workflow-host/src/view.rs` follows.
 *
 *     node tests/web/make-workflow-fixture.mjs <run-dirs...> [--out ui/fixtures] [--box lab2x1]
 *
 * `<run-dirs...>` are run folders as `<store>/workflows/runs/<run>` holds them — `journal.ndjson`,
 * `workflow.toml`, `steps/<index>-<attempt>/…`. Nothing is invented: the ids, the reasons, the byte
 * counts, the timings and the session ids are the runs' own, which is the only way a shot of the
 * page proves anything about a real run.
 *
 * This file is a MIRROR, not a second opinion. `view.rs` is the authority, and its own tests — the
 * `the read view` section of `crates/workflow-host/src/tests.rs` — pin every key, every state word
 * and every sentence reproduced here. When the two disagree the Rust is right and this is the bug.
 * The constants are copied from it by name so a change there is a visible change here.
 *
 * What it writes, under `--out`:
 *
 *   runs.json                 `GET /v1/workflows`                {box, runs}
 *   api/<run>.json            `GET /v1/workflows/{run}`          one run whole, DAG and evidence
 *   api/<run>/step-<i>.json   `GET /v1/workflows/{run}/steps/{k}` one step with its log window
 *   meta.json                 fixture-only: the clock the shots are taken at, and where this came from
 *
 * `alive` is measured on the machine that generates the fixture, exactly as the host measures it at
 * the read, so a snapshot taken while a driver was running says `alive: true` and stays saying it.
 */

import {
  existsSync, mkdirSync, readFileSync, statSync, writeFileSync,
} from 'node:fs';
import { basename, join, relative, resolve } from 'node:path';

// --- the constants of view.rs, by the same names ---

const TAIL = 8 * 1024;
const ANSWER_MAX = 64 * 1024;
const WINDOW = 128 * 1024;
const LINE_MAX = 200;
const FILE = 'workflow.toml';

// --- the run's own files, folded ---

/** `Proc::alive`: the pid is there AND it is the process the journal named, not a newer one. */
function alive(p) {
  if (!p || !p.pid) return false;
  try {
    const stat = readFileSync(`/proc/${p.pid}/stat`, 'utf8');
    const after = stat.slice(stat.lastIndexOf(')') + 2).split(' ');
    return after[19] === String(p.start); // field 22 of the line is the start time
  } catch {
    return false;
  }
}

function readJson(path) {
  try {
    return JSON.parse(readFileSync(path, 'utf8'));
  } catch {
    return null;
  }
}

/** `run::state_of`, as far as a reader needs it: the journal, folded into one state. */
function stateOf(dir) {
  const text = readFileSync(join(dir, 'journal.ndjson'), 'utf8');
  const st = {
    started: null,
    started_ms: 0,
    last_ms: 0,
    steps: [],
    byKey: new Map(),
    ended: null,
    parked: null,
    history: [],
    driver: null,
    badLine: 0,
  };
  let i = 0;
  for (const line of text.split('\n')) {
    if (!line.trim()) continue;
    i += 1;
    let rec;
    try {
      rec = JSON.parse(line);
    } catch (e) {
      // `Journal::read_all` refuses the whole run on a line it cannot parse, and says which.
      throw new Error(`${join(dir, 'journal.ndjson')} line ${i}: ${e.message}`);
    }
    st.last_ms = rec.at_ms;
    const e = rec.entry;
    switch (e.event) {
      case 'started':
        st.started = e;
        st.started_ms = rec.at_ms;
        st.driver = e.driver;
        break;
      case 'scheduled': {
        const s = {
          asked: { key: e.key, label: e.label ?? e.key, after: e.after ?? [], step: e.step },
          attempts: 0,
          dispatched_ms: null,
          outcome: null,
        };
        st.steps.push(s);
        st.byKey.set(e.key, s);
        break;
      }
      case 'dispatched': {
        const s = st.byKey.get(e.key);
        if (s) {
          s.attempts = e.attempt;
          s.dispatched_ms = rec.at_ms;
        }
        break;
      }
      case 'outcome': {
        const s = st.byKey.get(e.key);
        if (s) s.outcome = e.outcome;
        st.history.push({ key: e.key, at_ms: rec.at_ms });
        break;
      }
      case 'parked':
        st.parked = e.why ?? '';
        break;
      case 'resumed':
        break;
      case 'ended':
        st.ended = e;
        break;
      default:
        break;
    }
  }
  return st;
}

/** `step::look`, and the four words it answers with. */
function look(dir) {
  const result = readJson(join(dir, 'result.json'));
  if (result) return { seen: 'ended', runner: null };
  const claim = readJson(join(dir, 'claim.json'));
  if (!claim) return { seen: 'unclaimed', runner: null };
  const command = readJson(join(dir, 'command.json'));
  if (alive(claim)) return { seen: 'running', runner: command ?? null };
  const again = readJson(join(dir, 'result.json'));
  if (again) return { seen: 'ended', runner: null };
  if (command && alive(command)) return { seen: 'running', runner: command };
  return { seen: 'lost', runner: null };
}

/** The journal's `Step` is internally tagged: `{kind:"command",argv:…}` or `{kind:"session",prompt:…}`. */
const kindOf = (step) => (step.asked.step.kind === 'command' ? 'command' : 'session');

/** `Step::words` — the request in a few words, when no outcome has one. */
function stepWords(asked) {
  if (asked.kind === 'command') return asked.argv.join(' ');
  const first = (asked.prompt ?? '').split('\n')[0].trim();
  return asked.model ? `session on ${asked.model}: ${first}` : `session: ${first}`;
}

/** `progress::standing` minus the `lost` case, which only a reader can see. */
function standing(step) {
  const kind = kindOf(step);
  const o = step.outcome;
  if (!o) {
    return {
      state: step.attempts === 0 ? 'queued' : 'running',
      session: '',
      model: '',
      line: kind,
    };
  }
  if (o.kind === 'session') {
    return { state: 'done', session: o.session, model: o.model, line: line(JSON.stringify(o.answer)) };
  }
  if (o.kind === 'error') {
    return { state: 'failed', session: '', model: '', line: line(errorWords(o) + ': ' + o.why) };
  }
  return { state: 'done', session: '', model: '', line: line(commandWords(o)) };
}

const commandWords = (o) => `exit ${o.exit} after ${o.elapsed_ms} ms`;
const errorWords = (o) =>
  ({
    failed: 'failed',
    deadline: 'stopped at its deadline',
    refused: 'refused',
    bad_answer: 'answered the wrong shape',
    unknown_outcome: 'outcome unknown',
  })[o.error] ?? o.error;

/** `progress::line`: the last non-blank line, cut where a terminal line would be cut. */
function line(text) {
  const lines = String(text).split('\n');
  let last = '';
  for (let i = lines.length - 1; i >= 0; i -= 1) {
    if (lines[i].trim() !== '') {
      last = lines[i].trim();
      break;
    }
  }
  const chars = [...last];
  return chars.length <= LINE_MAX ? last : `${chars.slice(0, LINE_MAX).join('')}…`;
}

/** `view::LOST`. */
const LOST = 'its runner is gone and it left no result';

const stepDir = (run, index, attempt) => join(run, 'steps', `${index}-${Math.max(attempt, 1)}`);

/** `view::step_state` — the one place a step's word is decided, counts and nodes included. */
function stepState(run, index, step) {
  const word = standing(step).state;
  if (word === 'running' && look(stepDir(run, index, step.attempts)).seen === 'lost') return 'failed';
  return word;
}

/** `view::tone`. A non-zero exit is a result to the run and a problem to a reader. */
function tone(state, step) {
  if (state === 'queued') return 'idle';
  if (state === 'running') return 'live';
  if (state === 'failed') return 'bad';
  return step.outcome && step.outcome.kind === 'command' && step.outcome.exit !== 0 ? 'bad' : 'good';
}

/** `view::run_state`. */
function runState(st, isAlive) {
  if (st.ended && st.ended.state === 'done') return 'done';
  if (st.ended && st.ended.state === 'failed') return 'failed';
  if (!st.ended && st.parked != null) return 'stopped';
  if (!st.ended && !isAlive) return 'interrupted';
  return 'running';
}

/** `view::why`. */
function whyOf(st, isAlive) {
  if (st.ended && st.ended.state === 'failed') return st.ended.why ?? '';
  if (!st.ended && st.parked != null) return st.parked;
  if (!st.ended && !isAlive) return 'its process is gone; resume it';
  return '';
}

/** `view::standing`. */
const standingRun = (st) => {
  const isAlive = alive(st.driver);
  return { state: runState(st, isAlive), why: whyOf(st, isAlive), alive: isAlive };
};

/** `view::error_word`. */
const ERROR_WORD = {
  failed: 'failed',
  deadline: 'deadline',
  refused: 'refused_by_grant',
  bad_answer: 'no_valid_answer',
  unknown_outcome: 'outcome_unknown',
};

/** `view::tail`. */
function tail(path) {
  let all;
  try {
    all = readFileSync(path);
  } catch {
    return '';
  }
  const from = Math.max(0, all.length - TAIL);
  return all.subarray(from).toString('utf8');
}

/** `view::file_json`. */
function fileJson(path) {
  let st;
  try {
    st = statSync(path);
  } catch {
    return null;
  }
  return { name: basename(path), bytes: st.size, tail: tail(path) };
}

/** `view::window`. */
function windowOf(path, start, end) {
  let all;
  try {
    all = readFileSync(path);
  } catch {
    return null;
  }
  const to = Math.min(end, all.length);
  const from = Math.min(start, to);
  return {
    name: basename(path),
    bytes: all.length,
    start: from,
    end: to,
    text: all.subarray(from, to).toString('utf8'),
    more: to < all.length,
  };
}

/** `view::summary`. */
function summary(path) {
  const v = readJson(path);
  if (!v) return null;
  const n = (k) => (v[k] === undefined ? null : v[k]);
  return {
    session: n('session'),
    status: n('status'),
    rounds: n('rounds'),
    tool_calls: n('tool_calls'),
    model_calls: n('model_calls'),
    prompt_tokens: n('prompt_tokens'),
    cached_tokens: n('cached_tokens'),
    output_tokens: n('output_tokens'),
    wall_ms: n('wall_ms'),
  };
}

/** `view::files`. The directory is absolute because a person opens it. */
function files(dir, progress) {
  return {
    dir,
    journal: 'journal.ndjson',
    steps: 'steps',
    manifest: FILE,
    module: 'module.wasm',
    progress: progress ?? null,
  };
}

/** `grant::Manifest::parse`, far enough to read the four keys a reader is shown. */
function manifest(dir) {
  let text;
  try {
    text = readFileSync(join(dir, FILE), 'utf8');
  } catch {
    return null;
  }
  const out = { name: '', purpose: '', exec: [], session: null, progress: null };
  let inGrant = false;
  for (const raw of text.split('\n')) {
    const l = raw.trim();
    if (!l || l.startsWith('#')) continue;
    if (l === '[grant]') {
      inGrant = true;
      continue;
    }
    if (l.startsWith('[')) {
      inGrant = false;
      continue;
    }
    const eq = l.indexOf('=');
    if (eq < 0) continue;
    const key = l.slice(0, eq).trim();
    const val = l.slice(eq + 1).trim();
    const str = () => val.replace(/^"|"$/g, '');
    const list = () => {
      const inner = val.replace(/^\[|\]$/g, '').trim();
      return inner === '' ? [] : inner.split(',').map((s) => s.trim().replace(/^"|"$/g, ''));
    };
    if (inGrant) {
      if (key === 'exec') out.exec = list();
      else if (key === 'session') out.session = list();
      else if (key === 'progress') out.progress = str();
    } else if (key === 'name') out.name = str();
    else if (key === 'purpose') out.purpose = str();
  }
  return out;
}

const triggerJson = (t) => ({
  kind: !t ? 'unknown' : t.session ? 'session' : t.command ? 'cli' : 'unknown',
  command: t ? t.command ?? '' : '',
  session: t ? t.session ?? '' : '',
});

/** `view::node`. */
function node(run, index, step, endedMs) {
  const dirOf = stepDir(run, index, step.attempts);
  const { seen, runner } = look(dirOf);
  const lost = !step.outcome && seen === 'lost';
  const state = stepState(run, index, step);
  const st = standing(step);
  let error = '';
  let why = '';
  if (step.outcome && step.outcome.kind === 'error') {
    error = ERROR_WORD[step.outcome.error] ?? step.outcome.error;
    why = step.outcome.why;
  } else if (lost) {
    error = ERROR_WORD.unknown_outcome;
    why = LOST;
  }
  return {
    key: step.asked.key,
    label: step.asked.label,
    kind: kindOf(step),
    state,
    tone: tone(state, step),
    after: step.asked.after,
    model: st.model,
    session: st.session,
    attempts: step.attempts,
    started_ms: step.dispatched_ms,
    ended_ms: endedMs ?? null,
    took_ms: endedMs != null && step.dispatched_ms != null
      ? Math.max(0, endedMs - step.dispatched_ms)
      : null,
    last_line: lost ? LOST : st.line,
    error,
    why,
    evidence: evidence(run, dirOf, step, seen, runner),
  };
}

/** `view::evidence`. */
function evidence(run, dirOf, step, seen, runner) {
  const asked = step.asked.step;
  const request =
    asked.kind === 'command'
      ? {
          kind: 'command',
          argv: asked.argv,
          command: asked.argv.join(' '),
          cwd: asked.cwd ?? null,
          deadline_s: asked.deadline_s,
          idempotent: asked.idempotent,
        }
      : {
          kind: 'session',
          prompt: asked.prompt,
          model: asked.model ?? null,
          cwd: asked.cwd ?? null,
          deadline_s: asked.deadline_s,
          schema: asked.schema ?? null,
        };
  const o = step.outcome;
  let exit = null;
  let truncated = false;
  let answer = null;
  let answerTruncated = false;
  if (o && o.kind === 'command') {
    exit = o.exit;
    truncated = o.truncated;
  } else if (o && o.kind === 'session') {
    const whole = JSON.stringify(o.answer);
    answerTruncated = whole.length > ANSWER_MAX;
    answer = answerTruncated ? [...whole].slice(0, ANSWER_MAX).join('') : o.answer;
  }
  return {
    attempt: Math.max(step.attempts, 1),
    request,
    seen,
    runner: seen === 'running' && runner ? { pid: runner.pid, start: runner.start, alive: true } : null,
    exit,
    truncated,
    answer,
    answer_truncated: answerTruncated,
    session: summary(join(dirOf, 'summary.json')),
    files: {
      dir: relative(run, dirOf),
      stdout: fileJson(join(dirOf, 'stdout')),
      stderr: fileJson(join(dirOf, 'stderr')),
      answer: fileJson(join(dirOf, 'answer')),
      summary: fileJson(join(dirOf, 'summary.json')),
      result: fileJson(join(dirOf, 'result.json')),
      spec: fileJson(join(dirOf, 'spec.json')),
    },
  };
}

/** `view::count`. */
function count(run, st) {
  const c = { done: 0, running: 0, queued: 0, failed: 0 };
  st.steps.forEach((s, i) => {
    const w = stepState(run, i, s);
    if (w === 'failed') c.failed += 1;
    else if (w === 'done') c.done += 1;
    else if (w === 'queued') c.queued += 1;
    else c.running += 1;
  });
  return c;
}

/** `view::stopped_on`. */
function stoppedOn(run, st) {
  const numbered = st.steps.map((s, i) => ({ i, s }));
  let found = null;
  for (let k = numbered.length - 1; k >= 0; k -= 1) {
    if (stepState(run, numbered[k].i, numbered[k].s) === 'failed') {
      found = numbered[k];
      break;
    }
  }
  if (!found) found = numbered.find(({ i, s }) => stepState(run, i, s) === 'running') ?? null;
  if (!found) return null;
  const { i, s } = found;
  const o = s.outcome;
  const words = o
    ? o.kind === 'command'
      ? commandWords(o)
      : o.kind === 'session'
        ? `answered after ${o.elapsed_ms} ms`
        : `${errorWords(o)}: ${o.why}`
    : stepWords(s.asked.step);
  return { key: s.asked.key, kind: kindOf(s), state: stepState(run, i, s), words };
}

/** `view::row`. A run whose journal will not fold is a row that says so, not a missing run. */
function row(dir, host, at, err) {
  const when = err ? dirModifiedMs(dir) : 0;
  if (err) {
    return {
      run: basename(dir),
      workflow: 'unknown workflow',
      purpose: '',
      state: 'unreadable',
      why: err,
      box: host,
      folder: '',
      trigger: triggerJson(null),
      started_ms: when,
      updated_ms: when,
      took_ms: null,
      steps: 0,
      done: 0,
      running: 0,
      queued: 0,
      failed: 0,
      stopped_on: null,
      driver: { pid: 0, start: 0, alive: false },
      files: files(dir, null),
    };
  }
  const st = stateOf(dir);
  const c = count(dir, st);
  const { state, why, alive: isAlive } = standingRun(st);
  const m = manifest(dir);
  return {
    run: st.started.run,
    workflow: st.started.workflow,
    purpose: m ? m.purpose : '',
    state,
    why,
    box: host,
    folder: st.started.folder,
    trigger: triggerJson(st.started.trigger),
    started_ms: st.started_ms,
    updated_ms: st.last_ms,
    // A run whose driver is gone took the time to its last record, not the time since: a run that
    // died six hours ago is not six hours long. `view::took_ms`.
    took_ms: (st.ended || !isAlive ? st.last_ms : at) - st.started_ms,
    steps: st.steps.length,
    done: c.done,
    running: c.running,
    queued: c.queued,
    failed: c.failed,
    stopped_on: stoppedOn(dir, st),
    driver: { pid: st.driver.pid, start: st.driver.start, alive: isAlive },
    files: files(dir, m ? m.progress : null),
  };
}

function dirModifiedMs(dir) {
  try {
    return Math.round(statSync(dir).mtimeMs);
  } catch {
    return 0;
  }
}

/** `view::detail`. */
function detail(dir, host, at, err) {
  const out = row(dir, host, at, err);
  if (err) return out;
  const st = stateOf(dir);
  const endedAt = new Map(st.history.map((h) => [h.key, h.at_ms]));
  out.nodes = st.steps.map((s, i) => node(dir, i, s, endedAt.get(s.asked.key)));
  out.edges = st.steps.flatMap((s) => s.asked.after.map((from) => ({ from, to: s.asked.key })));
  out.args = st.started.args ?? [];
  const m = manifest(dir);
  out.grant = m ? { exec: m.exec, session: m.session } : null;
  out.module_sha256 = st.started.module_sha256;
  out.manifest_sha256 = st.started.manifest_sha256;
  out.result = st.ended && st.ended.state === 'done' ? st.ended.result ?? null : null;
  return out;
}

/** `view::step_detail`. The step is named by its index in the run document's `nodes`. */
function stepDetail(dir, index, start, end) {
  const st = stateOf(dir);
  const step = st.steps[index];
  if (!step) throw new Error(`${basename(dir)}: no step ${index} in this run`);
  const endedAt = new Map(st.history.map((h) => [h.key, h.at_ms]));
  const out = node(dir, index, step, endedAt.get(step.asked.key));
  const dirOf = stepDir(dir, index, step.attempts);
  const bytes = existsSync(join(dirOf, 'stdout')) ? statSync(join(dirOf, 'stdout')).size : 0;
  const from = Math.min(start ?? 0, bytes);
  const to = Math.min(Math.max(end ?? from + WINDOW, from), from + WINDOW);
  out.logs = {
    stdout: windowOf(join(dirOf, 'stdout'), from, to),
    stderr: windowOf(join(dirOf, 'stderr'), 0, TAIL),
    answer: windowOf(join(dirOf, 'answer'), 0, ANSWER_MAX),
    summary: readJson(join(dirOf, 'summary.json')),
    result: readJson(join(dirOf, 'result.json')),
    spec: readJson(join(dirOf, 'spec.json')),
  };
  return out;
}

// --- main ---

function main() {
  const argv = process.argv.slice(2);
  const outAt = argv.indexOf('--out');
  const out = resolve(argv[outAt + 1] ?? 'ui/fixtures');
  const boxAt = argv.indexOf('--box');
  const host = boxAt >= 0 ? argv[boxAt + 1] : 'lab2x1';
  const dirs = argv.filter((a, i) => !a.startsWith('--') && argv[i - 1] !== '--out' && argv[i - 1] !== '--box');
  if (!dirs.length) {
    console.error('usage: make-workflow-fixture.mjs <run-dir>… [--out ui/fixtures] [--box lab2x1]');
    process.exit(2);
  }
  mkdirSync(join(out, 'api'), { recursive: true });

  // The clock the shots are taken at: the last thing any of these runs wrote, plus a minute, so an
  // age reads as a minute rather than as a date and a run still going has been going a minute.
  let now = 0;
  const folded = dirs.map((d) => {
    const dir = resolve(d);
    let err = null;
    try {
      stateOf(dir);
    } catch (e) {
      err = e.message;
    }
    const r = row(dir, host, Date.now(), err);
    now = Math.max(now, r.updated_ms || 0);
    return { dir, run: r.run, doc: r, err };
  });
  const atMs = now + 60_000;

  const runs = folded
    .map((f) => row(f.dir, host, atMs, f.err))
    .sort((a, b) => (b.started_ms || 0) - (a.started_ms || 0) || (b.run > a.run ? 1 : -1));
  writeFileSync(join(out, 'runs.json'), JSON.stringify({ box: host, runs }, null, 1) + '\n');

  for (const f of folded) {
    const doc = detail(f.dir, host, atMs, f.err);
    mkdirSync(join(out, 'api', f.run), { recursive: true });
    writeFileSync(join(out, 'api', `${f.run}.json`), JSON.stringify(doc, null, 1) + '\n');
    if (!f.err) {
      (doc.nodes ?? []).forEach((n, i) => {
        writeFileSync(
          join(out, 'api', f.run, `step-${i}.json`),
          JSON.stringify(stepDetail(f.dir, i, null, null), null, 1) + '\n',
        );
      });
    }
  }

  writeFileSync(
    join(out, 'meta.json'),
    JSON.stringify(
      {
        note: 'fixture-only. The run page reads this for the clock so a shot is reproducible; the API has no such field and the page falls back to its own clock without it.',
        now_ms: atMs,
        box: host,
        made_by: 'tests/web/make-workflow-fixture.mjs',
        made_at: new Date().toISOString(),
        from: folded.map((f) => ({ run: f.run, dir: f.dir })),
      },
      null,
      1,
    ) + '\n',
  );
  console.log(
    `${runs.length} runs, ${folded.reduce((a, f) => a + (f.err ? 0 : (detail(f.dir, host, atMs).nodes ?? []).length), 0)} nodes -> ${out}`,
  );
}

main();
