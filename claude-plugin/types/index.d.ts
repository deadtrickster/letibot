/** One letibot session the leticode bridge holds, as the pane draws it. */
export type Pkg = {
  session: string
  worktree: string
  name: string
  state: string
  watchOnly: boolean
  closed: boolean
  asks: number
  last: string
  waitingOn: string[]
  todosDone: number
  todosTotal: number
  costUsd: number | null
  rounds: number | null
  /** The commits its closing report named, when it has reported: the package is DONE. */
  reported: string[] | null
}

/** What the pane knows: the packages, when it last asked, and why the last ask failed. */
export type Board = { pkgs: Pkg[]; at: number; error: string | null }

/** One tool call inside a folded run, as the bridge's conversation carries it. */
export type ToolItem = { name: string; arg: string; state?: string; why?: string }

/** How many calls of one tool a folded run made. */
export type ByCount = { name: string; n: number }

/** One conversation row the bridge folded: a prompt, assistant prose, or a run of tool and reasoning rows. */
export type ConversationRow =
  | { kind: 'user'; text: string }
  | { kind: 'assistant'; text: string }
  | {
      kind: 'tools'
      calls: number
      by: ByCount[]
      thinking: number
      failed?: number
      live?: boolean
      items?: ToolItem[]
    }

export type ToolsRow = Extract<ConversationRow, { kind: 'tools' }>

/**
 * What the bridge folds into `<data dir>/panes/<folder>.board.json` (R400): the answers these panes
 * used to ask for over the seat's own MCP connection, published as a file instead. `todos`,
 * `transcript` and `conversation` are absent when nothing asked for them; `said` is why the bridge
 * could not answer, and `unfollowed` the session it stopped folding - said once, and the follow
 * request that asked for it is gone by then. See `crates/bridge/src/panes.rs`.
 */
export type BoardFile = {
  cwd: string
  at: number
  /** This seat's printed handle `name@box`, live as its label or title moves. */
  handle?: string
  sessions?: any[]
  todos?: any
  transcript?: any
  conversation?: ConversationRow[]
  said?: string
  unfollowed?: string
}

/** One step of a remote run, as the host's runner recorded it. */
export type RunStep = {
  cmd: string
  state: string
  started?: number
  ended?: number
  exit?: number
  failures?: string[]
}

/** A remote test/build run (`rrun`), read from ~/.local/share/letibot/remote-runs/NAME.json. */
export type Run = {
  name: string
  host: string
  branch: string
  sha: string
  state: string
  started: number
  updated: number
  ended?: number
  load?: number | null
  step?: number
  steps: RunStep[]
}

declare module 'claude-code' {
  interface PluginState {
    leticode: {
      board: Board
      handle: string
      runs: Run[]
      tail: Tail
      jobs: Job[]
      todos: { rows: SeatTodo[]; error: string | null }
    }
  }
}

/** One entry of the followed session's conversation, as the tail draws it. */
export type TailEntry = ConversationRow

/** The session the transcript pane follows, and what it has read of it so far. */
export type Tail = {
  session: string | null
  name: string
  entries: TailEntry[]
  next: number | null
  error: string | null
}

/** A remote.sh job on a campaign host, or a host's own row (hostLoad, reachable). */
export type Job = {
  host: string
  name?: string
  state?: string
  exit?: number | null
  started?: number
  updated?: number
  cmd?: string
  last?: string
  hostLoad?: number | null
  reachable?: boolean
}

/** One row of this seat's letibot todo board (the `todos` tool). */
export type SeatTodo = { content: string; status: string; waits: string[] }
