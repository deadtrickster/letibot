import { atom, read, update } from 'claude-code'
import type { Register } from 'claude-code'

import type { Board, BoardFile, Job, Pkg, Run, SeatTodo, Tail, TailEntry } from '../types'

const PANE = 'letibot-packages'
/** How often a pane re-reads the bridge's board. A FILE read, so a tick costs the seat nothing.
 * R400 was this cadence spent on `leticode_list` / `leticode_status` / `todos` /
 * `leticode_transcript` calls made over the seat's own MCP connection: the engine reports a
 * plugin's MCP call back into the session, so a seat that had called nothing received a stream of
 * background task completions it never asked for - for a session that had closed hours earlier. */
const POLL_MS = 5000
const RUNS_PANE = 'letibot-runs'
const TAIL_PANE = 'letibot-tail'
/** How many ring entries the tail keeps; the ring itself holds 500. */
const TAIL_KEEP = 400
/** The bridge's two files for this folder: the board it writes, and the follow request it DELETES
 * the first time that session is not held (`crates/bridge/src/panes.rs`). The bridge names them; a
 * pane finds its own by matching the `cwd` field inside and swaps the suffix for the follow, so the
 * naming rule is written once, in Rust. */
const BOARD_SUFFIX = '.board.json'
const FOLLOW_SUFFIX = '.follow.json'
/** The clocks are armed once per plugin host, not once per `session.start`. */
let pollArmed = false
const tail = atom({ plugin: 'leticode', key: 'tail' } as const, {
  session: null,
  name: '',
  entries: [],
  next: null,
  error: null,
} as Tail)
const runs = atom({ plugin: 'leticode', key: 'runs' } as const, [] as Run[])
const jobs = atom({ plugin: 'leticode', key: 'jobs' } as const, [] as Job[])
/** remote.sh jobs: ssh to every host, so polled slower than the bridge. */
const JOBS_MS = 30000
const JOBS_CMD = 'Projects/stroppy-conformity-local/bin/jobs-json.sh'
const TODOS_PANE = 'leticode-todos'
const todos = atom({ plugin: 'leticode', key: 'todos' } as const, { rows: [], error: null } as { rows: SeatTodo[]; error: string | null })

let panesDir: string | null = null
/** Where the bridge folds what these panes show: `<data dir>/panes`, the one data directory. */
async function panesDirOf($: any): Promise<string> {
  if (panesDir) return panesDir
  const { stdout } = await $.process.run(['sh', '-c', 'printf %s "${XDG_DATA_HOME:-$HOME/.local/share}"'])
  panesDir = `${stdout.trim()}/letibot/panes`
  return panesDir
}

let here: string | null = null
/** This folder, at the spelling the bridge's own process has: `pwd -P`, symlinks resolved. */
async function cwdOf($: any): Promise<string> {
  if (here) return here
  const { stdout } = await $.process.run(['sh', '-c', 'pwd -P'])
  here = stdout.trim()
  return here
}

let boardFile: string | null = null
/** This folder's board file: the one in the directory whose `cwd` is ours. Remembered, because the
 *  bridge's file name is its own rule and a pane must not guess at it - only match what is inside. */
async function boardFileOf($: any): Promise<string | null> {
  const dir = await panesDirOf($)
  const cwd = await cwdOf($)
  if (!(await $.fs.exists(dir))) return null
  const ours = async (name: string): Promise<string | null> => {
    try {
      return JSON.parse(await $.fs.read(`${dir}/${name}`))?.cwd === cwd ? `${dir}/${name}` : null
    } catch {
      return null // mid-write, or gone between the list and the read: the next poll
    }
  }
  if (boardFile) {
    const kept = await ours(boardFile.slice(dir.length + 1))
    if (kept) return kept
  }
  for (const e of await $.fs.list(dir)) {
    if (e.kind !== 'file' || !e.name.endsWith(BOARD_SUFFIX)) continue
    const found = await ours(e.name)
    if (found) {
      boardFile = found
      return found
    }
  }
  return null
}

/** The bridge's board, or `null` when it has not written one for this folder yet. */
async function readBoardFile($: any): Promise<BoardFile | null> {
  const file = await boardFileOf($)
  if (!file) return null
  try {
    return JSON.parse(await $.fs.read(file))
  } catch {
    return null
  }
}

/** Ask the bridge to fold one session's transcript into the board. The file is the board's name
 *  with the other suffix, and the bridge deletes it the first time the session is not held - which
 *  is what keeps a dead id out of every poll list, across a reconnect and across the pane. */
async function writeFollow($: any, session: string): Promise<string | null> {
  if (!boardFile) return 'the bridge has written no board for this folder, so there is nothing to ask'
  const [dir, cwd] = await Promise.all([panesDirOf($), cwdOf($)])
  const file = boardFile.replace(BOARD_SUFFIX, FOLLOW_SUFFIX)
  await $.process.run(['sh', '-c', 'mkdir -p "$1" && printf %s "$2" > "$3"', 'sh', dir, JSON.stringify({ cwd, session }), file])
  return null
}

async function refreshJobs($: any): Promise<void> {
  try {
    const { stdout: home } = await $.process.run(['sh', '-c', 'printf %s "$HOME"'])
    const script = `${home.trim()}/${JOBS_CMD}`
    // Only a machine with the stroppy campaign checkout has the jobs script.
    if (!(await $.fs.exists(script))) return
    const { stdout } = await $.process.run([script])
    const got: Job[] = JSON.parse(stdout)
    await update($, jobs, () => got)
  } catch {
    // keep the last answer
  }
}
let runsDir: string | null = null

/** Where `rrun` keeps each run's status: ~/.local/share/letibot/remote-runs. */
async function runsDirOf($: any): Promise<string> {
  if (runsDir) return runsDir
  const { stdout } = await $.process.run(['sh', '-c', 'printf %s "$HOME"'])
  runsDir = `${stdout.trim()}/.local/share/letibot/remote-runs`
  return runsDir
}

/** Every run's status file, newest first. A file mid-write is skipped until the next poll. */
async function readRuns($: any): Promise<Run[]> {
  const dir = await runsDirOf($)
  if (!(await $.fs.exists(dir))) return []
  const entries = (await $.fs.list(dir)).filter(
    (e: any) => e.kind === 'file' && e.name.endsWith('.json'),
  )
  const out: Run[] = []
  for (const e of entries) {
    try {
      out.push(JSON.parse(await $.fs.read(`${dir}/${e.name}`)))
    } catch {
      // half-written or not a run: next poll
    }
  }
  return out.sort((a, b) => (b.updated ?? 0) - (a.updated ?? 0))
}

/** Seconds as `1h02m`, `3m05s`, `42s`. */
function took(s: number): string {
  if (s >= 3600) return `${Math.floor(s / 3600)}h${String(Math.floor((s % 3600) / 60)).padStart(2, '0')}m`
  if (s >= 60) return `${Math.floor(s / 60)}m${String(s % 60).padStart(2, '0')}s`
  return `${s}s`
}
const board = atom({ plugin: 'leticode', key: 'board' } as const, {
  pkgs: [],
  at: 0,
  error: null,
} as Board)

/** A worktree's last path segment, without the `wt-` every package worktree starts with. */
function nameOf(worktree: string): string {
  const base = worktree.split('/').filter(Boolean).pop() ?? worktree
  return base.replace(/^wt-/, '')
}

/** One line, at most `n` characters. */
function line(s: string, n: number): string {
  const one = (s ?? '').replace(/\s+/g, ' ').trim()
  return one.length > n ? one.slice(0, n - 1) + '…' : one
}

/** One listing row, with the status the bridge folded into it, as the pane draws it. */
function pkgOf(s: any): Pkg {
  const st = s.status ?? {}
  const rows: { status: string }[] = st.todos ?? []
  return {
    session: s.session,
    worktree: s.worktree,
    name: nameOf(s.worktree),
    state: st.state ?? s.state,
    watchOnly: !!s.watch_only,
    closed: s.closed != null,
    asks: Array.isArray(st.pending_asks) ? st.pending_asks.length : (s.pending_asks ?? 0),
    last: st.last_message ?? s.last_message ?? '',
    waitingOn: st.waiting_on ?? (st.jobs_open ?? []).map((j: string) => `job ${j}`),
    todosDone: rows.filter(t => t.status === 'completed').length,
    todosTotal: rows.length,
    costUsd: st.spent?.cost_usd ?? null,
    rounds: st.spent?.rounds ?? null,
    // **A package is done when it has reported**: the bridge parses the brief's closing
    // report into `report`, and keeps the newest one even when words came after it.
    reported: st.report ? (st.report.commits ?? []) : null,
  }
}

/** Everything the three panes show, from one board the bridge folded: the packages, this seat's
 *  todo rows, and the followed transcript. */
async function applyBoard($: any, b: BoardFile): Promise<void> {
  await update($, board, () => ({ pkgs: (b.sessions ?? []).map(pkgOf), at: b.at ?? 0, error: null }))
  const rows: SeatTodo[] = (b.todos?.rows ?? []).map((r: any) => ({
    content: String(r.content ?? r.title ?? ''),
    status: String(r.status ?? 'pending'),
    waits: (r.needs ?? []).map((n: any) => `${n.kind ?? ''} ${n.id ?? n.pid ?? ''}`.trim()),
  }))
  await update($, todos, () => ({ rows, error: b.todos?.said ? String(b.todos.said) : null }))
  await applyTail($, b)
}

/** Arguments of a tool call as one short line: the path or command when there is one. */
function argLine(raw: string): string {
  try {
    const a = JSON.parse(raw)
    const v = a.path ?? a.command ?? a.cmd ?? a.pattern ?? a.query ?? a.url
    if (typeof v === 'string') return v
  } catch {
    // not JSON: show it as it came
  }
  return raw
}

/**
 * Put the transcript the bridge folded into the follow pane: the operator's prompts, the model's
 * answers in full, and each tool call and outcome folded to one line. Reasoning is left out. New
 * rows scroll the tail to its end, like `tail -f`. Nothing is asked for here — the ask went in the
 * follow file, and the bridge answered it in the board.
 */
async function applyTail($: any, b: BoardFile): Promise<void> {
  const t = await read($, tail)
  if (!t.session) return
  // The bridge stopped folding this session and said so once: stop following, and say it too.
  if (b.unfollowed === t.session) {
    await update($, tail, cur => ({
      ...cur,
      error: 'the session has ended; the bridge no longer folds its transcript',
    }))
    return
  }
  const tr = b.transcript
  if (!tr) {
    // A board with no transcript of ours: say what the bridge said rather than show nothing.
    if (b.said) await update($, tail, cur => ({ ...cur, error: String(b.said) }))
    return
  }
  const fresh: TailEntry[] = []
  for (const r of tr.rows ?? []) {
    if (r.kind === 'user') fresh.push({ cursor: r.i, kind: 'user', text: r.text ?? '' })
    else if (r.kind === 'assistant') {
      if (r.text) fresh.push({ cursor: r.i, kind: 'message', text: r.text })
      for (const c of r.calls ?? [])
        fresh.push({ cursor: r.i + 0.5, kind: 'tool', name: c.name, text: argLine(c.arguments ?? '') })
    } else if (r.kind === 'tool_result' && r.outcome !== 'ok')
      fresh.push({
        cursor: r.i,
        kind: 'result',
        name: r.name,
        state: r.outcome,
        text: (r.payload ?? '').split('\n')[0],
      })
  }
  if (fresh.length === 0) return
  await update($, tail, cur =>
    cur.session !== t.session
      ? cur
      : {
          ...cur,
          entries: [...cur.entries, ...fresh].slice(-TAIL_KEEP),
          next: tr.next ?? cur.next,
          error: null,
        },
  )
  void $.ui.scroll({ in: TAIL_PANE, to: 'end' })
}

/** Follow a package's session in the tail pane. The ask is a file; the bridge does the reading. */
async function follow($: any, p: Pkg): Promise<void> {
  // `next: 0` is the bridge's cue to start near the END of what it holds, not at row 0.
  await update($, tail, () => ({ session: p.session, name: p.name, entries: [], next: 0, error: null }))
  await $.ui.open({ id: TAIL_PANE, title: `${p.name} — transcript` })
  const why = await writeFollow($, p.session)
  if (why) {
    await update($, tail, cur => ({ ...cur, error: why }))
    return
  }
  await refresh($)
}

async function refresh($: any): Promise<void> {
  try {
    const r = await readRuns($)
    await update($, runs, () => r)
  } catch {
    // the runs view keeps its last answer
  }
  const b = await readBoardFile($)
  if (b) {
    await applyBoard($, b)
    return
  }
  // No board: the bridge is not publishing. Say it plainly — the clock retries on its own.
  const dir = await panesDirOf($)
  await update($, board, cur => ({
    ...cur,
    error: `no letibot board for this folder yet (${dir}): the seat is not running with the leticode bridge`,
  }))
}

export const register: Register = on => {
  on('session.start', async ($, e, next) => {
    await $.command.register({
      name: 'packages',
      description: 'Show the letibot packages this session runs, beside the chat',
    })
    await $.command.register({
      name: 'leticode-todos',
      description: "Show this seat's letibot todo board beside the chat",
    })
    await $.command.register({
      name: 'runs',
      description: 'Show remote test/build runs (rrun) beside the chat',
    })
    void $.ui.open({ id: PANE, title: 'letibot packages' })
    void $.ui.open({ id: RUNS_PANE, title: 'Runs' })
    void refresh($)
    // One pair of clocks per plugin host. A `session.start` per session would arm another each time.
    if (!pollArmed) {
      pollArmed = true
      $.clock.every(POLL_MS, () => {
        void refresh($)
      })
      void refreshJobs($)
      $.clock.every(JOBS_MS, () => {
        void refreshJobs($)
      })
    }
    return next(e)
  })

  on('command.run', { command: 'packages' }, async $ => {
    await refresh($)
    await $.ui.open({ id: PANE, title: 'letibot packages' })
    return { text: 'letibot packages pane opened.' }
  })

  on('command.run', { command: 'leticode-todos' }, async $ => {
    await refresh($)
    await $.ui.open({ id: TODOS_PANE, title: 'Todos' })
    return { text: 'Todos pane opened.' }
  })

  on('ui.render', { component: 'Pane', requestId: TODOS_PANE }, async ($, e) => {
    const { Box, Text } = $.ui.resolve(e)
    const t = await read($, todos)
    const width = Math.max(30, (e.viewport?.columns ?? 60) - 2)
    const mark = (s: string) => (s === 'completed' ? '✓' : s === 'in_progress' ? '▸' : '·')
    const color = (s: string) => (s === 'completed' ? 'green' : s === 'in_progress' ? 'yellow' : undefined)
    return (
      <Box flexDirection="column">
        {t.error && <Text color="red">{line(`todos: ${t.error}`, width)}</Text>}
        {!t.error && t.rows.length === 0 && <Text dimColor>The board is empty.</Text>}
        {t.rows.map(r => (
          <Box flexDirection="column">
            <Text color={color(r.status)} dimColor={r.status === 'completed'}>
              {line(`${mark(r.status)} ${r.content}`, width)}
            </Text>
            {r.waits.length > 0 && <Text dimColor>{line(`  waits on ${r.waits.join(' · ')}`, width)}</Text>}
          </Box>
        ))}
      </Box>
    )
  })

  on('command.run', { command: 'runs' }, async $ => {
    await refresh($)
    await refreshJobs($)
    await $.ui.open({ id: RUNS_PANE, title: 'Runs' })
    return { text: 'Runs pane opened.' }
  })

  on('ui.render', { component: 'Pane', requestId: RUNS_PANE }, async ($, e) => {
    const { Box, Text } = $.ui.resolve(e)
    const list = await read($, runs)
    const js = await read($, jobs)
    const now = Math.floor((await $.clock.now()) / 1000)
    const hostRows = js.filter(j => j.name == null)
    const jobRows = js
      .filter(j => j.name != null)
      .sort((a, b) => (a.state === 'running' ? 0 : 1) - (b.state === 'running' ? 0 : 1) || (b.updated ?? 0) - (a.updated ?? 0))
    const jobColor = (j: Job) =>
      j.state === 'running' ? 'yellow' : j.state === 'done' && j.exit === 0 ? 'green' : 'red'
    const width = Math.max(30, (e.viewport?.columns ?? 60) - 2)
    const color = (state: string) =>
      state === 'passed' ? 'green' : state === 'failed' ? 'red' : state === 'running' ? 'yellow' : undefined
    return (
      <Box flexDirection="column">
        <Text bold>remote.sh jobs</Text>
        <Text dimColor>
          {line(
            hostRows
              .map(h => `${h.host} ${h.reachable ? (h.hostLoad != null ? h.hostLoad.toFixed(1) : '?') : 'down'}`)
              .join(' · '),
            width,
          )}
        </Text>
        {jobRows.length === 0 && <Text dimColor>No recent jobs.</Text>}
        {jobRows.slice(0, 14).map(j => (
          <Box flexDirection="column">
            <Text>
              <Text color={jobColor(j)}>{j.state === 'running' ? '▸' : j.state === 'done' && j.exit === 0 ? '✓' : '✗'} </Text>
              <Text bold>{j.name}</Text>
              <Text dimColor>
                {' '}
                {j.host} {took(Math.max(0, (j.state === 'running' ? now : j.updated ?? now) - (j.started ?? now)))}
                {j.state !== 'running' && j.state !== 'done' ? ` ${j.state}` : ''}
                {j.exit != null && j.exit !== 0 ? ` exit ${j.exit}` : ''}
              </Text>
            </Text>
            {j.state === 'running' && j.last ? <Text dimColor>{line(`  ${j.last}`, width)}</Text> : null}
          </Box>
        ))}
        <Text> </Text>
        <Text bold>rrun runs</Text>
        {list.length === 0 && <Text dimColor>No remote runs yet.</Text>}
        {list.slice(0, 12).map(r => {
          const end = r.ended ?? (r.state === 'passed' || r.state === 'failed' ? r.updated : now)
          const cur = r.steps[r.step ?? 0]
          const failed = r.steps.find(s => s.state === 'failed')
          return (
            <Box flexDirection="column" marginBottom={1}>
              <Text>
                <Text bold>{r.name}</Text>
                <Text color={color(r.state)}> {r.state}</Text>
                <Text dimColor>
                  {' '}
                  {took(Math.max(0, end - r.started))} on {r.host}
                  {r.load != null && ` (load ${r.load.toFixed(1)})`}
                </Text>
              </Text>
              <Text dimColor>{line(`${r.branch} @ ${r.sha}`, width)}</Text>
              {r.steps.map((s, i) => (
                <Text color={color(s.state)} dimColor={s.state === 'waiting'}>
                  {line(
                    `${s.state === 'passed' ? '✓' : s.state === 'failed' ? '✗' : s.state === 'running' ? '▸' : '·'} ${s.cmd}` +
                      (s.started ? `  ${took((s.ended ?? now) - s.started)}` : ''),
                    width,
                  )}
                </Text>
              ))}
              {failed?.failures?.slice(0, 6).map(f => (
                <Text color="red">{line(`  ${f}`, width)}</Text>
              ))}
              {r.state === 'running' && cur && <Text dimColor>{line(`now: ${cur.cmd}`, width)}</Text>}
            </Box>
          )
        })}
      </Box>
    )
  })

  on('ui.render', { component: 'Pane', requestId: TAIL_PANE }, async ($, e) => {
    const { Box, Text } = $.ui.resolve(e)
    const t = await read($, tail)
    const width = Math.max(30, (e.viewport?.columns ?? 80) - 2)
    return (
      <Box flexDirection="column">
        {!t.session && <Text dimColor>Click a package's name in the packages pane to follow it here.</Text>}
        {t.error && <Text color="red">{line(`transcript: ${t.error}`, width)}</Text>}
        {t.entries.map(x =>
          x.kind === 'message' ? (
            <Box key={String(x.cursor)} marginTop={1}>
              <Text wrap="wrap">{x.text ?? ''}</Text>
            </Box>
          ) : x.kind === 'user' ? (
            <Box key={String(x.cursor)} marginTop={1}>
              <Text color="cyan" wrap="wrap">{`› ${line(x.text ?? '', 4 * width)}`}</Text>
            </Box>
          ) : x.kind === 'tool' ? (
            <Text key={String(x.cursor)} dimColor>
              {line(`▸ ${x.name ?? ''}  ${x.text ?? ''}`, width)}
            </Text>
          ) : (
            <Text key={String(x.cursor)} color="red">
              {line(`✗ ${x.name ?? ''} ${x.state ?? ''}  ${x.text ?? ''}`, width)}
            </Text>
          ),
        )}
      </Box>
    )
  })

  on('ui.render', { component: 'Pane', requestId: PANE }, async ($, e) => {
    const { Box, Text, Button } = $.ui.resolve(e)
    const b = await read($, board)
    const width = Math.max(30, (e.viewport?.columns ?? 60) - 2)
    const live = b.pkgs.filter(p => !p.closed)
    const done = b.pkgs.filter(p => p.closed)
    const color = (state: string) =>
      state === 'running'
        ? 'green'
        : state === 'asking'
          ? 'yellow'
          : state === 'failed'
            ? 'red'
            : state === 'done'
              ? 'cyan'
              : undefined
    // `idle` with a report is DONE; `idle` without one is a package that stopped and may want you.
    const shown = (p: Pkg) => (p.state === 'idle' && p.reported ? 'done' : p.state)

    return (
      <Box flexDirection="column">
        {b.error && <Text color="red">{line(`bridge: ${b.error}`, width)}</Text>}
        {live.length === 0 && <Text dimColor>No package running.</Text>}
        {live.map(p => (
          <Box flexDirection="column" marginBottom={1}>
            {/* A Button may not sit inside Text: the row is a Box, the name its pressable. */}
            <Box flexDirection="row">
              <Button key={`tail-${p.session}`} plain onPress={() => void follow($, p)}>
                <Text bold>{p.name}</Text>
              </Button>
              <Text>
                <Text color={color(shown(p))}> {shown(p)}</Text>
                {p.reported && p.reported.length > 0 && (
                  <Text dimColor> · {p.reported.slice(0, 3).join(' ')}</Text>
                )}
                {p.watchOnly && <Text dimColor> (watching)</Text>}
                {p.asks > 0 && <Text color="yellow"> · {p.asks} ask{p.asks > 1 ? 's' : ''}</Text>}
              </Text>
            </Box>
            {p.todosTotal > 0 && (
              <Text dimColor>
                todos {p.todosDone}/{p.todosTotal}
                {p.costUsd != null && ` · $${p.costUsd.toFixed(3)}`}
                {p.rounds != null && ` · ${p.rounds} rounds`}
              </Text>
            )}
            {p.waitingOn.length > 0 && (
              <Text dimColor>{line(`waiting on: ${p.waitingOn.join(' · ')}`, width)}</Text>
            )}
            {p.last && <Text>{line(p.last, width)}</Text>}
            <Text dimColor>{line(`attach: cd ${p.worktree} && leticode --session ${p.session}`, width)}</Text>
          </Box>
        ))}
        {done.length > 0 && (
          <Box flexDirection="column">
            <Text dimColor>finished ({done.length}):</Text>
            {done.slice(-8).map(p => (
              <Text dimColor>{line(`  ${p.name}: ${p.last}`, width)}</Text>
            ))}
          </Box>
        )}
      </Box>
    )
  })
}
