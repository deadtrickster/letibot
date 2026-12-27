# A board row's lane, computed from facts

Status: design, then the build. Package `idea-board-lanes` (2026-12-27).

A todo row that waits on a package (`child` edge) or a merge-queue row (`queue` edge) says `in
progress` until somebody edits it. The facts already say where the work is: the package's session is
running, its `rcheck` is going, the gate is red with a failing test's name, the branch is in review
or has landed. This note is the derived LANE those facts spell, and the rule that keeps it out of
the store.

## Decisions

### Derived, never stored

A row's `status` is the row's own word (the model's or the operator's) and stays the stored truth.
The lane is computed on every read from the facts and is never written to `todo.todos_json` or
`seat_todo.todos_json`: no schema version moves, no column is added, no `PROTOCOL_VERSION` bump. The
stored status is the override - a row marked `completed`, `cancelled` or `postponed` draws no lane
whatever its package or branch is doing, and a lane never changes `status`. The row's mark in the
pane stays the stored status's (`[ ]`, `[~]`, `[x]`, `[p]`); the lane is the word beside it.

### What a lane is

One closed set of words (`crates/sessionlog/src/lane.rs`, `LaneState`):

| lane | the fact | the detail drawn beside it |
|---|---|---|
| `building` | the tied package's session is running (`SessionBrief.status.running`) and has moved since its branch last moved, or has no review/merge row | empty |
| `checking` | the merge row is `gating` and its gate is running (`QueueMerge::running_gate`), or the package's running job names `rcheck` | the gate step (`<command> (2 of 4)`) or the job's slug/command |
| `red` | the gate failed, timed out, conflicted, was blocked, or the branch landed locally with the push failed; a review was rejected | the failing test's name from the gate step's output (`first failing test \`name\``), else the failure in the queue's words |
| `in review` | the review row is `waiting` or `reviewing` | `waiting for a reviewer`, or `reviewing · <reviewer>` |
| `queued` | the merge row is `queued` (approved, waiting its turn), or the review is `approved` with no merge row yet | `waiting for the gate` |
| `landed` | the merge row is `landed` (the queue's word that the commit is on `origin/<target>`), or a `withdrawn` row whose evidence says it is already on the target | `<branch> on <target>` |
| `stale` | a non-terminal lane whose fact has not moved for `LANE_STALE_MS` (2 h), or a package session idle that long | what stood still and how long (`queued 3h`) |

A GitHub PR fact for the same repository and branch is one more source (`LanePr`, below): a merged
PR is `landed`, a PR whose checks are red is `red` (the failing check's name), a closed PR is `red`
(`closed without merging`), an approved open PR is `queued`, a draft PR is `building`, an open PR is
`in review`.

`landed_local` is NOT `landed`: the push to `origin` failed, so the branch is on the local target
only. It reads `red` with `landed locally; push to origin failed`.

### Which row is tied to what

- `queue` edge: the merge row by that id; its review row by `review_id`.
- `child` edge: the package session by that id; its newest review row (`created_ms`) and that row's
  newest merge row; its running jobs (`job.session_id`).
- A row with both uses the `queue` edge (the more specific fact).
- No edge of either kind: no lane. A row that waits on a job, a row, a peer, a monitor or a person
  is unchanged.

### Precedence

For a `queue` edge the merge row's state is the lane, then the review row's when the merge row is
`moved` or `withdrawn` without a landed note. A PR fact for the branch (matched through the merge
row's or review row's `repository` and `branch`) competes with those: a terminal PR lane (`landed`,
`red`) wins over the queue's, and an active PR lane (`in review`, `queued`, `building`) speaks only
where the queue has no lane.

For a `child` edge:

1. A running `rcheck` job or a running session that is newer than the newest review/merge row's
   last move is `checking` / `building` (the package has moved on to new work).
2. The newest review/merge row's lane (`landed`, `red`, `checking`, `in review`, `queued`), with
   the PR fact for that review's branch competing as it does for a `queue` edge.
3. A running `rcheck` job on an idle session is `checking`.
4. A running session is `building`.
5. A session whose last activity is older than `LANE_STALE_MS` is `stale`.
6. Otherwise no lane.

### The PR fact input

`LanePr` (`crates/sessionlog/src/lane.rs`) is the forge's word for one branch:

- `repository`, `branch`: the key. A PR is matched to a row through the merge row's or review row's
  `repository` and `branch`, never by PR number alone.
- `head_sha`: the commit the facts were read at, so a stale fact is known for a fact about another
  commit.
- `number`, `state` (`open` | `draft` | `merged` | `closed`), `checks` (`none` | `pending` | `green`
  | `red`), `review` (`pending` | `approved` | `changes_requested`), `failing_check` (the red check's
  name, when the watcher has one), `at_ms` (when the watcher read it).

Where it comes from: a PR watcher (not built here) that reads `gh pr view` per repository and branch
and feeds the facts to the heads. The heads fill `LaneFacts.prs`; until the watcher exists the slice
is empty and no lane reads a PR. The same slice is what the close guard reads for an open PR, so a
watcher is the only piece the guard waits on for that blocker.

A non-terminal lane is replaced by `stale` when its own fact's clock (`state_ms`, the gate's
`started_ms`, the session's last activity) is older than `LANE_STALE_MS`; `landed` and `red` are
terminal and never stale. `LANE_STALE_MS` is 2 h, the same quiet window `EXTERNAL_QUIET` uses for a
row that waits on something outside the machine.

## Where the facts are read

| fact | where | who reads it |
|---|---|---|
| session running, last activity | `SessionBrief.status.running`, `moved_ms` / `status.last_ms` | TUI: its `sessions` list. head-api: `fleet::briefs` per workspace socket, falling back to the store row's `last_activity_ms` |
| a package's running `rcheck` | `JobEntry.running` + slug/command, or `Store::jobs(child)` | TUI: its `jobs` (the `child` tag names the child session). head-api: the store's `job` table by child id |
| merge/review rows, the running gate | `QueueSnapshot` (`QueueMerge`, `QueueReview`, `running_gate`) | TUI: `App::queues_all`. head-api: `letibot_harnessd::mergequeue::snapshot` over the store |
| the failing test's name | `MergeGateStep.output` (the gate's own excerpt, `first failing test \`…\``) | the same snapshot |

No head runs git for a lane: `landed` is the queue's word (`landed`), and a branch the queue settled
as already on its target is `landed` from that row's evidence. A branch no queue row knows about has
no landed fact to read, and reads `building`/`stale` from its session alone.

## Marking a row done: refused while work is open

A row marked `completed` while its work is still live is the same lie as a stale lane, so the close
is guarded by one rule beside the lane's (`close_blockers`, `crates/sessionlog/src/lane.rs`). A row
already finished has no blockers; an open row has a blocker for each of:

| blocker | when | the refusal's words |
|---|---|---|
| live worker | a `child` edge's session is running (`SessionBrief.status.running`), a `job` edge's job is running, or the row's `when` job is running | `child <id> is still running` / `job <handle> is still running` |
| open PR | a PR fact for the row's branch is `open` or `draft` | `PR #<n> (open) is open` / `PR #<n> (draft) is open` |
| active wait | the row waits on the operator, a peer's `ask`, a monitor, a room item that is working, another board's row (`todo`), an `external` wait, a `pid`, an unknown edge, another row on the board that is not done, or a merge-queue row that is `queued`/`gating`/`blocked` | `waits on <what>` |

A met wait is no blocker: a finished child or job, a landed/withdrawn queue row, an `owed` or
`answered` edge, a `room` item that is not working, and a `row` edge whose row is done. A door that
cannot see a fact (`CloseFacts` returns `None`) does not block on it: the guard refuses only what it
can prove is open, so a head without the queue, the job table or the forge facts never blocks a row
it cannot see. `CloseFacts for LaneFacts` answers all four from the facts a head already has.

Forcing it: the close is refused unless the caller passes `force: true` AND a non-empty `reason`.
The forced close goes through, and the reason is recorded as a warning on the session's hub
(`todo_forced_done`: the row's content and the reason) and in the tool result's text. The board
itself stays the truth: nothing about the force is stored on the row.

Doors (each calls `close_blockers` with the facts it holds, and refuses before the write):

- `todo_write` (`crates/tools/src/builtins/todo.rs`): `force` and `reason` are top-level arguments;
  a newly completed row (in `todos`, `update` or `operator`) is checked against a `CloseGuard`
  callback the runtime supplies. The tool cannot depend on `sessionlog` (sessionlog's `tools`
  feature depends on tools), so the rule is reached through that callback, implemented by the
  daemon and the bridge over `sessionlog::lane::close_blockers`.
- TUI `/todo done N` and the `x` toggle on an operator row: refused with the blockers, unless
  `/todo done N force <reason>`; the reason rides `Action::SetOperatorTodos` to the daemon.
- head-api `PATCH /v1/sessions/{model}/todos` and `PATCH /v1/seats/{id}/todos`: `409` with
  `{"error":{"code":"open_work","message":...,"blockers":[...]}}` unless `force: true` and `reason`
  are in the body. A session's forced close carries the reason in the `forced` field of
  `SetOperatorTodos`; a Claude Code seat's rides the filed act, and the note its bridge gives the
  seat says it.
- A Claude Code seat's own `todo_write` runs the same tool with the bridge's guard. A seat has no
  session log, so its record is the `forced` list in the tool's answer.

A row restated `completed` in `todos` with its waits left out is still checked with the waits it had.
The daemon trusts the head's refusal: it does not re-check `SetOperatorTodos`, it records what was
forced (`forced` is an additive, defaulted key).

## How it is drawn

One pure function, `lane_of(&TodoEntry, &LaneFacts)` (`lane_of_edges` for a store row), is the only
reader of the rules; every head calls it.

- **TUI board pane** (`crates/tui/src/ui/panes/todos.rs`): the lane's words are appended to the row's
  content after ` · ` (`fix login · building`), before the `— model` author. Seat boards draw the
  same suffix on their rows, and the row's overlay names it in its header. `App::lane_facts` builds
  the facts from `queues_all`, `sessions`, `subagents` and `jobs` once per pane draw, so the lane
  follows the snapshot the pane already refreshes and needs no new event.
- **head-api board rows** (additive keys, omitted when no lane): `GET /v1/sessions/{model}/todos`
  and `GET /v1/seats/{id}/todos` add
  - `"lane"`: the state word (`building`, `checking`, `red`, `in_review`, `queued`, `landed`, `stale`);
  - `"lane_detail"`: the detail, when there is one;
  - `"lane_since_ms"`: the fact's clock (Unix ms), when known.

  A row with no tied edge, or a finished/postponed row, carries none of the three, so the existing
  goldens do not move. The keys are additive: `HEAD_API_PROTOCOL` and the route names stay as they
  are.

## Tests

- `sessionlog` `lane::tests::*`: each lane from a fact (a running package, a running gate, a red
  gate naming its failing test, a review, a queued row, a landed row, a stale row), `landed_local`
  red, a withdrawn row already on the target landed, a finished row with no lane, a package that
  moved on after its branch landed, and a `QueueSnapshot` turned into facts. For the added scope:
  each PR lane (open, draft, red naming its check, approved, merged, closed), a PR for another
  branch not matching, a terminal PR beating a gating/queued merge row, an active PR speaking where
  the queue has no lane, and the close guard's blockers (a running child/job/`when` job, an open
  queue row, an open PR, a wait by shape, an open board row, a done row's none, a door that cannot
  see a fact, `close_edges` over a wire row's needs, `LaneFacts` answering the guard).
- `tui` `app::tests::board_lanes::*`: the board pane draws the lane beside a row tied to a queue row
  and beside a seat's row tied to a package; a completed row draws none; the overlay names it.
- `bridge` `tests/head_api.rs`: `GET /v1/sessions/{model}/todos` and `GET /v1/seats/{id}/todos`
  carry `lane`/`lane_detail` on a row tied to a queue row, and a row with no edge carries none.

## What is left

- A seat board row whose package lives in another folder has no session fact in this head: the lane
  falls back to the queue row alone.
- No daemon pushes a board on a queue move: the TUI recomputes from the snapshot it already
  refreshes, and head-api computes per read. A head that never receives `Queues` has no queue facts
  to draw a queue lane from.
- No PR watcher yet: `LaneFacts.prs` is empty at every head, so no lane and no close guard reads a
  PR fact. The input is designed (`LanePr`) and the rules are tested; the watcher is what fills it.
- The close guard's `CloseFacts` in the daemon and the bridge is wired to the facts each holds; a
  door with no fact source (a bare tool in a test) does not block on what it cannot see.
