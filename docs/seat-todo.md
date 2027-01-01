# A Claude Code seat's todo board

Status: design, then the build. TODO row R144.

A Claude Code seat orchestrating leticode sessions has no board: its waits live in Monitors and in
its own memory, and nothing nags it about a plan it has stopped moving. The bridge already holds the
seat (`cc@<project>`, `crates/bridge/src/rooms.rs:214`) and its packages as heads
(`crates/bridge/src/tools.rs:37`), so the board is the session's board, kept by the seat.

## The shape

One `Seat` per bridge process: the handle, the shared store, a `TodoBoard`
(`crates/tools/src/builtins/todo.rs:20`) and a `TodoNagClock`
(`crates/harnessd/src/sessions.rs:252`). Both are the session's own types, so a row, a wait, a
notice and a status word mean one thing on both sides of the bridge - the board is not a second
vocabulary for the same plan.

Three tools, registered with the others (`crates/bridge/src/tools.rs:1023`):

| tool | answer |
|---|---|
| `todo_write` | the session's tool, the same schema and the same refusals: `todos`, `update`, `operator`, `wait_on` (`crates/tools/src/builtins/todo.rs:1799`, `1965`, `2205`). No `target`: a seat does not write onto a package's board (`ChildTodos::upsert_child` answers why). |
| `todos` | the board as it stands - rows, their needs, the version - so a restarted bridge reads back what it wrote. |
| `todo_answer` | the operator's reply to a row's question, recorded by `TodoBoard::answer_operator` (`crates/tools/src/builtins/todo.rs:630`). |

## Where the board lives

The shared store, in a table of its own: `seat_todo(seat TEXT PRIMARY KEY, todos_json TEXT NOT NULL,
updated_ms INTEGER NOT NULL)`, schema version 41, an `Additive` arm (`crates/tokencore/src/store/floor.rs:46`).

Not the `todo` table (`crates/tokencore/src/store.rs:326`) for two reasons that are the same reason:
its `session_id` is a foreign key to `session(id)` and `foreign_keys` is on at every open
(`crates/tokencore/src/store.rs:1400`), so a seat's rows need a `session` row first - and a session
row with no transcript, no hub and no daemon would list to every reader of the registry as a session
that failed. A board with no session behind it is its own table.

The write is whole on every change (`put_todos`'s contract, store.rs:3040): no delta, no reorder by
id. A bridge reads it at the seat's first use, so a restart loses nothing - and a store from before
v41 gains the table at its next open, empty.

## Which waits a seat may use

- **`child`** - a package session this bridge holds: the id `leticode_start` or `leticode_attach`
  returned. Checked against the held heads by `ChildTodos::own_child`, so a wait naming a session
  this seat does not hold is refused by name rather than armed into silence. A sibling's id, a
  room's, a queue row's: not a child of the seat, and a wait on one would never end here.
- **`job`** - an open job of one of those packages, by handle (`j…`, from `leticode_status`'s
  `jobs_open`, `crates/bridge/src/head.rs:488`) or by the name it was started under. The seat's job
  table is the union of its packages' open jobs, so the tool's own resolution
  (`crates/tools/src/builtins/todo.rs:2302`) runs unchanged. It is not what the check SUGGESTS: a
  package's job is named as that package's (`K1 is running j83509`) and what a row whose package is
  busy is offered is that package's TURN, which is a `child` wait (R156).
  - **A background task of the seat's own tool** (R406) is a `job` wait too, by its id: a Claude
    Code session's `b…` (a backgrounded command or agent) or `k…` (an MCP task), which no daemon
    runs and nothing here can see end. The id is told by its shape
    (`jobs::seat_task_shaped`: `b`/`k`, lowercase letters, digits, `-`, `_`, and a digit - a word is
    not an id), and only a SEAT's table takes one (`JobTable::seat_tasks`; a session's refuses it by
    name, `not_a_seats_board`). The seat's word is the whole record: open from the call that
    attaches the wait (`JobTable::open_task`, from `parse_waits`'s `job` and from
    `resolve_job_needs` for a `needs` entry), ended by `todo_write {"task_done": ["b…"]}`
    (`parse_task_done`, `JobTable::end_tasks`), which in the same call takes the wait off every
    open row that carried it (`TodoBoard::resolve_waits`, the daemon's sweep primitive) and says
    which; after that a wait on the id is refused as over. Between the two the seat's watcher
    lists it as running (`Seat::packages`), so the row is quiet and its leaving the list is what
    makes the row askable again. The record is the bridge process's (`Seat::tasks`) and not the
    store's: a restarted bridge has lost it, and the rows that waited read as met - the check's
    again until the seat re-attaches - which is the safe direction, since a record that outlived
    the tasks would silence their rows for good.
- **`todo`** - a row on ANOTHER board: a letibot session's of this project, or another external
  seat's, by its seat id (`lab2x1/cc-<claude session>`, or `lab2x1/s-<session>` for a session).
  `{"kind": "todo", "seat": "lab2x1/cc-9f2a…", "content": "<that
  row's exact words>"}`, or `wait_on`'s `{"content": "<your row>", "todo": {…}}`. Rows have no
  stable id, so `content` is the whole of the name. Both boards are in the one store - `seat_todo`
  for a seat, `todo` for a session - and one reader
  (`letibot_tools::builtins::todo::boards`) answers for the tool, the daemon's sweep and the
  bridge's, so a name means one thing on all three. A board this project has not got, a row that
  is not on it, and a board of ANOTHER project are all refused in the call that writes the wait:
  the same project is the folder, compared on the words each side carries (a bridge's handle names
  the folder around the repository and the repository itself; a session names its workspace). The
  edge is quiet for the plan check - the edge IS the fact, as a `room` edge's is - and it is freed
  by `Harness::resolve_ended_waits` at open and at every nag tick, with the ordinary note:
  `[todo] lab2x1/cc-9f2a… finished "<row>" - no longer a wait of <yours>`. A row struck off reads
  `struck … off`, one dropped from a replaced board `is no longer on … board`, and a board of this
  project that is gone `…'s board is gone`; a board that cannot be READ is not an ending. The seat's
  half of the same sweep is its watcher, which reads another board once a second while a row holds
  such a wait (`crates/bridge/src/seat.rs`). Lead 65.
- **`external`** - something outside letibot, in the seat's own words: a review on a forge, a
  deploy, a person's other tool. `wait_on`'s `"external": "…"` or a `needs` entry of that kind.
  Nothing here can see it end, so the check is silent on that row for `EXTERNAL_QUIET` (2h) from
  when the wait was attached, then asks about it again on the ladder, with the three acts that end
  the question: complete the row, attach the wait again (which restarts the window), or `"detach":
  true`. The stamp is `since_ms` on the edge, wall-clock, so a restart keeps the window; restating
  the same words in `needs` keeps the first stamp, and an edge with no stamp is past its window
  (R264, bounding R156's "silent until the row moves"). The board draws `waits on <what>`.
  `wait_on` steers an `external` whose words name something letibot tracks, and says what it
  became: a roster seat handle (whole word, from the room's rosters) becomes an `ask` of that seat;
  "the operator", "operator's" becomes an `operator` wait with the options `go ahead` and `hold`.
  The first thing named wins. A seat with no room keeps the seat case external, with a note.
  A daemon restart wakes a session for the same rows: `restart::Owed::plan` is filtered by
  `the_check_may_ask_about`, so an edge inside its window is not owed work at a restart either.
- **`operator`** - a question the seat asks a person. There is no card: a card is a head's frame and
  a seat has no head. The row's question is what the nag names, the seat asks in the conversation,
  and the answer arrives by `todo_answer` as the operator's own words, kept on the row as
  `TodoNeed::Answered`. A session's ask validates an option index against the card's options
  (`crates/harnessd/src/operator_ask.rs:55`); a seat's has none to validate, because there is
  nothing the person chose between. When EVERY open row waits on the operator - directly, or
  through rows that wait on rows that do - the plan is PARKED (`parked_on_the_operator`,
  `crates/tools/src/builtins/todo.rs`): the check says one line, `[todo check] parked: waiting on
  the operator's answer to "<question>"`, once and not again on the ladder, and never
  `NOTHING can start`. The answer is what wakes the seat. A plan with a row that can start, or one
  waiting on a job, a child, a peer or another board, is not parked and keeps the check it had.
   Neither a parked line nor a `waiting:` re-ask is pushed in as a prompt at all, in a seat or a
   session: `check_names_no_act` reads the two prefixes and the daemon says the line as a
   `todo_check_quiet` warning instead of spending a turn on a sentence with no act in it (R742).
- **`row` / `monitor` / `room`** - unchanged and free: the board is the same type, so an edge between
  its own rows resolves as it does in a session, and the check already honours a `Room` edge
  (`crates/tools/src/builtins/todo.rs:1014`). Nothing writes one for a seat yet: answer waits
  (`docs/answer-waits.md`, R136) are what will, and when they do this file does not change.

## A seat's own jobs, and a process it did not start

Two waits a seat has that a session does not need, because nothing else here can watch them
(R156, extended):

- **`seat_job_start {argv, cwd?, name?}`** runs a command as the SEAT's job - no shell, output to a
  file under the bridge's rundir, the row in the store's `seat_job` table under the seat's handle.
  It answers a `j…` handle, and `todo_write {'wait_on': [{'content': …, 'job': 'j9'}]}` takes it:
  the seat's open jobs are part of its job table, so the two agree. `seat_jobs` lists them with the
  state each ended in; `seat_job_kill` sends SIGKILL to that exact process. A job's end settles the
  row AND pushes a `job_ended` channel frame (`meta.source: seat`), so the seat is told the way it
  is told about a package's job.
- **`wait_on {'pid': N}`** waits on a process this host is already running - a gate somebody
  started by hand. The edge records the pid AND `/proc/<pid>/stat`'s start time, read when the row
  is written: after the number is reused, the pair no longer matches, which is the whole of what
  makes the wait exact. The seat's watcher reads the process table every pass and stops being
  quiet on the row when the process goes.

Neither kind is a session's: a daemon has its own process host, and a session that wrote one would
be asking a runtime that cannot see it.

## The once-per-change key is the PLAN
A seat is nagged once per change of its plan - its rows, their statuses and their waits
(`the_plan_as_a_key`, `crates/tools/src/builtins/todo/nag.rs`) - and not once per change of the
sentence it is spoken in. The sentence names the packages' running jobs, so a held package starting
or ending one rewrote it: twenty of those in fifteen minutes were twenty checks of one unchanged
row. `TodoNagClock::keyed_by_plan` is the switch, `said_plan` records a delivery by the plan,
and the repeat ladder paces the rest. A session keeps its sentence - its own jobs are its own work.

The sentence is also full of ages, and the clock is armed at the re-ask instant of every wait on the
board: a `child`'s quiet minutes, an `external` wait's doubling window (2 h, 6 h, 14 h). A board with
thirty outside waits therefore armed a check at every crossing, and the notice each one said was the
plan the seat had read minutes before - nine whole prompts in nine minutes over fourteen rows that had
not moved (measured live, 2026-12-31). So the seat's pass asks the clock first
(`said_this_plan_already`): a pass that finds the plan it already said says nothing and is NOT
recorded, which leaves the ladder's step where the last real delivery anchored it. The ladder remains
the only thing that says an unchanged plan twice, and it doubles per delivery.

## A package is a child until it ends, not until its turn ends

The daemon's children are the task journal's `opening` and `running` entries
(`crates/harnessd/src/sessions.rs:150`), and that row becomes `done` only when the child's turn ends
with nothing of its own left open (`harness/children.rs`, the record beside `waiting_said`). The
seat's reading is the held heads (`still_a_child`, `crates/bridge/src/seat.rs`): a package is the
seat's child while its turn runs, while it holds a job of its own, an ask, or anything the daemon's
`waiting_on` names - and, between turns, while its OWN board still has a row open. A plain turn end
frees nothing. A package ends many turns while its work runs - a turn ends to wait for a room reply,
for a check on another box, for the next wake - and each of those endings freed the row and re-asked
the seat about it (three times in twenty minutes, 2026-12-28).

What ends a `child` wait, whatever the package's board holds: this bridge stopped the session
(`leticode_stop`), its daemon closed the connection, its boot can never run, its turn ended in a
failure, or it closed out its own plan - a turn ran and ended with no open row left on its board,
which is the package's own word that it has answered. A head that has run no turn yet is a package
opening, not one that ended. Its verdict is half the pass's signature, because closing out that last
row is the change the check has to re-arm on.

`age` is how long the package has been a child, and `quiet_for` is since it last visibly worked:
its head changed, or it had a job of its own running. The room to breathe
(`CHILD_ROOM_TO_BREATHE`, thirty minutes) is measured from `quiet_for`, not `age`, so an hour-long
package that is still moving keeps the row quiet, and one quiet for thirty minutes is the *stuck*
case the notice steers to, exactly as a subagent is (`when_a_young_child_grows_up` arms that
deadline). A package held between turns is said as what it is - `ChildDoing::BetweenTurns`, "nothing
is running in it" - so the row that waits on one is not left in silence about why.

A head the bridge could not read is the exception: a daemon from a NEWER build (`protocol_skew`,
`State::unreadable_word`) or lines this build skipped (`unreadable`) mean the frames it missed may
include the turn state and the job list, so the package is a child that says `cannot say`
(`RunningChild::unknown`) and its jobs are a table that cannot vouch for its own absences
(`RunningJobs::uncertain`). Unknown is running, never ended: a row waiting on one stays quiet, and a
notice that would have read its wait as met - *in progress and waits on nothing*, or *nothing can
start* - is not said.

A daemon from an OLDER build is the other skew, and not a gap (R407): after a deploy a child daemon is
the old build until it restarts, and every frame it sends this bridge reads. So the package is read
as it is - working, between turns or quiet, on the evidence - and carries the skew as a note
(`RunningChild::older_daemon`, `older_daemon_said`): the daemon's protocol, this bridge's, and that
restarting the session picks up the new build. `leticode_status`' `protocol_skew` says the same
(`State::skew_said`). *Cannot say* is kept for a reading with a hole in it.

## How a met wait is detected

By the clock, not by a poll of the store. The seat's watcher wakes about once a second, builds the
children-and-jobs snapshot from the heads, and compares a signature of it and of the board's version
with the last pass: a change re-arms the clock (`rearm`, `crates/harnessd/src/sessions.rs:348`), and
every pass asks `due_now` (`:521`). The board is memory, the store is write-behind, and nothing a
wait does is read out of a file.

A job that ends and a turn that ends are seen the same way - the head's `jobs_open` loses the handle,
the head's `turn` stops being `Running` - so a met wait needs no event of its own. The turn end also
reaches the client as `push.rs`'s notification (`crates/bridge/src/push.rs:49`), which is the seat's
wake; the row being askable is what the nag is for.

## How the nag reaches the seat

`notifications/claude/channel`, the frame a held session's events already use
(`crates/bridge/src/push.rs:84`), with `meta.source: "seat"` and `meta.event: "todo"`. The content is
`unfinished_plan`'s sentence (`crates/tools/src/builtins/todo.rs:1159`) - the same renderer the
daemon's idle check speaks with, so the seat and a session cannot describe two plans - under a line
saying whose board it is.

The schedule is the session's, unchanged: a 60 s window (`TODO_NAG_AFTER`,
`crates/harnessd/src/sessions.rs:52`), one notice per change of it (`nag_should_arm`, `:214`), the
repeat ladder capped at 30 minutes (`said`, `:501`). *Idle* for a seat is the same fact one layer
out: a tool call the bridge serves is the seat working, so the window is armed from the last call,
where a session's is armed from the end of its turn. The watcher starts beside `push_sessions` in
`mcp.rs` (`crates/bridge/src/mcp.rs:90`), because a client that has not initialized has no channel
to push to.

**A call that only reads is not work, and never moves that window.** This seat's own panes poll
`todos` and `leticode_status` every five seconds from `session.start`
(`claude-plugin/hooks/register.tsx`), so counting a read as a turn meant a Claude Code seat was
never idle for the 60 s the check needs - the field saw thirteen open rows and no notice in an
hour. `tools::call` postpones the check for a tool that is not on `only_reads` (`crates/bridge/src/tools.rs`),
which is why a new read has to be added there and a new writer needs nothing.

**The delivery is the monitor's, and the frame is the fallback.** Claude Code delivers a channel
frame only from a server named in `--dangerously-load-development-channels`, and the plugin's server
is `plugin:leticode@leticode` - a session started with `server:leticode` (a server a bare `claude
mcp add` made) or with no flag has every frame dropped silently. So the plugin declares a second
monitor, `letibot-mcp todo-wait`, and the bridge hands the nag to it: the waiter holds a claim file
beside the seat (`crates/bridge/src/seat_nag.rs`), the watcher writes the notice into the seat's log
when the claim is held and pushes the frame when it is not. One decision, one delivery - never a
frame and a notice for the same check. The waiter keeps its own mark, so a nag is reported once even
across the monitor's hourly restart, and it never computes "due" itself: the seat's idleness is the
bridge's fact, and a second clock would be a second nag.

## Reuse, not fork

Nothing above is a second implementation of the session's rules, and that is the point of where the
code moved:

- `TodoNagClock`, `NagHold`, `QueueNews`, `the_check_may_ask_about`, `the_plan_as_checked` and
  `nag_should_arm` move from `crates/harnessd/src/sessions.rs` to
  `letibot_tools::builtins::todo` (a `nag` module there); harnessd re-exports them under their old
  names, so its tests and its idle-nag suite (`crates/harnessd/src/sessions/idle_nag.rs`) read the
  same paths and assert the same behaviour. `TODO_NAG_AFTER`, `OPERATOR_ADD_NAG_AFTER`,
  `NAG_REPEAT_CAP` and the census repeat move with them; `mergequeue::stuck::STUCK_REPEAT_MS` is
  derived from the one constant rather than owned beside it.
- `TodoWriteTool::write` becomes `pub`, and the job table it takes becomes the trait `JobTable`
  (`crates/tools/src/builtins/jobs.rs`), implemented once for a process host's `JobView` list and
  once in the bridge over its packages' open jobs. The daemon passes what it always passed.
- `TodoBoard` and `OperatorAsk` are already public; the seat uses them.

## How a head sees it

The head's todo pane draws the seats' boards beside the session's. The daemon answers
`ClientFrame::ListTodos` with `ServerFrame::Todos`, and that frame carries `seats` - one
`SeatBoard` per key in `seat_todo`, which is a seat's ID (`lab2x1/cc-…`), read by
`Store::seat_boards` and converted by
`Harness::todo_entry`, the same conversion a session's rows take. The field is `serde(default)`,
so a daemon from before it says nothing and an older head drops it (the version note at
`PROTOCOL_VERSION` 67). A seat's rows are DRAWN and are not stops: the cursor walks the session's
rows and the file's, and Enter on a seat's row is nothing, because the seat writes its own board
and the head has no door to it.

## A seat's question is a card on the daemon's main session

A seat has no head of its own, so its question to the person would be seen only by somebody
opening the todo pane. The daemon relays it instead: `crate::seat_asks` reads every seat's board
(`Store::seat_boards`), and each open `operator` row becomes a question card on the main session -
the shape `crate::queue_asks` posts for a queue session's board, because it is the same problem
one door over. The card names the seat, offers the row's options as its choices, and is typed into
the daemon's pending asks (`PendingKind::Question`), so a head that attaches later is handed it,
the waiting line counts it and the desktop notification fires.

The answer goes to the row it was asked on: the relay's sink writes the seat's stored board
(`operator_ask::settle` over `seat_todos`, then `put_seat_todos`), and the bridge adopts it on its
own slow tick - `Seat::adopt_answers`, which takes the reply onto the in-memory row and pushes the
note a waiting `todo-wait` reports. That note is what wakes the session. The relay has a clock of
its own (`Sessions::relay_seat_asks`, every `seat_asks::TICK` while a seat waits): the board it
reads belongs to another process, so nothing else in the daemon's pass is armed by it.

Only a daemon whose first session is the operator's own relays. Every daemon reads the same
`seat_todo` table, and a seat's children are each the main session of the daemon the bridge
started for them (`--parent-seat`): relayed there, the seat's question was a card on its own child
- `seat-ask:<seat>`, addressed back to the seat - that `letibot-mcp wait <child>` woke on with exit
10 and the seat could answer for the operator. `Config::is_child` on the daemon's first session is
the gate; a child's daemon arms no tick either (R404).

## Not built here

- **`/nag pause` has no seat spelling.** The clock's `hold` stays `Running`; a seat that wants
  silence marks its rows.

## The tests this design is judged by

`crates/bridge/tests/seat_todo.rs`:

- `a_seats_rows_are_written_by_the_session_tool_and_read_back_across_a_restart` - write with
  `todo_write`, drop the bridge, open another on the same store, `todos` lists the rows with their
  needs.
- `a_wait_on_a_packages_turn_is_met_when_that_turn_ends` - a row waiting on a held package's id is
  quiet while the package's turn is in flight and askable when the turn ends.
- `an_in_progress_row_with_no_wait_is_nagged_once_and_not_again_without_a_change` - one channel push
  after the window, nothing more until the board moves.
- `a_pane_polling_the_board_does_not_keep_the_check_from_coming_due` - thirteen rows and a read every
  half window: a poll is not work, and the notice still comes.
- `a_seat_writing_its_board_is_working_and_the_check_waits` - the other half: a call that does work
  postpones the check, and the notice comes once the seat stops.
- `a_packages_open_job_is_a_wait_on_that_package_and_ends_with_it`.
- `a_row_waiting_on_the_operator_is_said_parked_once_and_not_again_until_the_answer_lands` - one
  line naming the question, never `NOTHING can start`, and the row is work again once answered.
- `a_row_waiting_on_a_seat_task_is_quiet_until_the_seat_reports_it_done` (R406) - `wait_on {job:
  "b…"}` is taken by the id's shape, the row is quiet while the task is open, `task_done` takes the
  wait off and the row is asked about once more, and a later wait on the id is refused as over.
- `a_job_wait_on_what_is_neither_a_job_nor_a_seat_task_is_refused_by_name` (R406) - a word, a bare
  letter and an uppercase id are refused naming `j…` and `b…`/`k…`; a `task_done` that is not a
  list of task ids is refused saying what one is.

`crates/bridge/tests/seat_nag.rs` drives the monitor with the real `letibot-mcp`:

- `a_due_nag_reaches_a_waiting_seat_with_the_notices_own_text` - `todo-wait` ends 0 with the
  `[todo check]` sentence the frame would carry, naming the row.
- `a_seat_that_is_working_or_waiting_on_a_person_is_left_alone` - nothing while the seat calls tools
  or a row waits on an unanswered question; the waiter ends 30, and the check is then proved alive
  by the channel saying the plan once the answer lands and the waiter has gone.
- `one_nag_is_one_delivery_when_the_channel_and_the_monitor_are_both_live` - the waiter holds the
  seat, so the notice is on stdout and the channel is silent.

`crates/tokencore`: `a_seat_board_survives_a_store_that_gains_its_table` (a v40 store migrates to 41
and keeps a seat's rows). `crates/tools`: the moved nag tests, unchanged in what they assert, and
`a_plan_parked_on_the_operator_says_parked_and_never_that_nothing_can_start` /
`a_parked_plan_is_said_once_and_not_again_on_the_ladder`. `crates/tools/src/builtins/todo/tests/seat_tasks.rs`
(R406): the id's shape, a wait taken against a seat's table and refused by a daemon's with the shapes
named, the `needs` entry by the same rule, `task_done`'s own shapes and that it is a seat's door.

`crates/harnessd/src/seat_asks/tests.rs` - the question reaching the head and its answer:

- `a_seats_operator_question_is_a_card_on_the_head_and_its_answer_frees_the_row` - the card names
  the seat and offers its options, it is typed into the pending asks, and the operator's answer
  lands on the seat's row as `TodoNeed::Answered`.
- `a_question_the_seat_takes_back_is_withdrawn_from_the_head`.
- `a_seats_question_is_not_a_card_on_the_child_its_row_waits_on` - a daemon started for a seat's
  child (`--parent-seat`) posts nothing: no card on the child, nothing pending, and the question
  stays open on the seat's board.
- `the_operators_daemon_shows_the_seats_question_and_the_answer_settles_the_row` - the same board,
  the operator's own daemon: one card naming the seat, and the answer replaces the row's `operator`
  edge with `Answered` and leaves its `child` edge alone.

`crates/bridge/tests/seat_ask_on_a_child.rs`, through a real daemon and the bridge's own `wait`:
`a_wait_on_the_child_does_not_wake_on_the_seats_own_question` - a seat's row waiting on its child
and on the operator; `wait <child> --until attention` does not exit 10, the child's hub holds no
`seat-ask:` card, and `room_asks` for the seat lists nothing it can answer.
