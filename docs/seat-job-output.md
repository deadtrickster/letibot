# A seat's job, seen and opened

Status: plan, then the build. Operator 12-31 ~12:2x, cc@letibot-d5d's package
`pk/39247641/seat-job-output-view`.

The operator asked, about his own seat job:

> where in letichat or letibot tui i can see this job and its stdout

`cc@dead`'s job `j23` (`env SSH_AUTH_SOCK=… ssh -A lab1x2 nice -n 10 ~/pull-from-lu3.sh`) is a row
in `seat_job` (`crates/tokencore/src/store/seat.rs:21`), written by the bridge that runs it
(`crates/bridge/src/seat_jobs.rs:31`), with its output in
`~/…/<key>.seat-jobs-cc-dead/j23.log` (`crates/bridge/src/seat.rs:113-120`). The job shows up in a
UI as the **wait** on a board row (`crates/bridge/src/head_api/seats.rs:392`, `JobFacts`), and its
bytes are visible nowhere: no route answers them, no pane draws them.

## The rule this is built to

The operator's principle, 12-31:

> these jobs are now attached as waits, so we have to have them visible

and the design rule that follows:

**Every wait a row shows opens what it waits on. The wait chip on the row IS the link.**

| wait on the row | opens |
|---|---|
| `job j23` (`TodoNeed::Job`, `TodoCondition::Job`) | that job's live output |
| `pid 4153313` (`TodoNeed::Pid`) | the process: command, elapsed, alive (phase 2) |
| `child s-…` (`TodoNeed::Child`) | the session (already a link in the TUI, `crates/tui/src/app/todos.rs:1137`) |

Both surfaces: the TUI and letichat. The TUI already does this for a **session's own** jobs
(`WaitOn::Job` → `Surface::JobOut`, `crates/tui/src/app/todos.rs:1117`,
`crates/tui/src/app/keys/panes.rs:796`). This package does **job output first**: the seat's own
jobs, whose bytes are a file on the box, and for which nothing exists today.

## What is broken today

Two facts meet badly:

- a Claude Code seat's **board** is keyed by its stable seat id, `lab2x1/cc-840cabc0-…`
  (`Seat::new(handle, id, …)`, `crates/bridge/src/seat.rs:106`);
- the same seat's **jobs** are keyed by its handle, `cc@dead` (`SeatJobs::seat`,
  `crates/bridge/src/seat_jobs.rs:34`, `Seat::new` passes `handle` in).

`JobFacts::read` is handed the board key (`seat_board_key`, `seats.rs:232`), so
`store.seat_jobs("lab2x1/cc-840cabc0-…")` was empty and the wait state on cc@dead's `j23` row read
`unknown` in production. The existing test (`crates/bridge/tests/head_api.rs:10259`) wrote its job
under the seat id too, so both sides agreed on the wrong key.

The key is one seat, one key: a bridge files its jobs under its stable id - the board's own key -
and at connect it moves the rows it wrote under its handle (the way it already moves its board,
`moved`/`moved_jobs`, `crates/bridge/src/seat.rs`). Every reader also looks under the handle, in
case the bridge has not restarted since. That is the first commit of this package on its own: the
wait state reads `ended` with its exit code on a job filed under the handle, and on one filed under
the seat's key.

## Part 1: head-api — the contract letichat is built against

Owner-only, like every other `/v1/seats/` route (`crates/bridge/src/head_api.rs:3978`, `:4084`).
The seat is resolved the way `todos_route` resolves it (`seats.rs:745`): `find_seat(id)` on the
coordinator's who list, by seat id, principal id or printed handle (`cc-dead@lab2x1`), and the seat
must be **local** to this box (`is_local`, `seats.rs:123`) — a seat on another box has no store
here and is `404 no_board`'s sibling, `404 no_jobs`.

Three routes. Names are added to `ROUTE_NAMES` (`crates/wire/src/lib.rs:20`): `seats.jobs`,
`seats.job.output` (the `/v1/info` golden `info.json` is regenerated with them).

### `GET /v1/seats/{id}/jobs`

The seat's jobs, newest first.

```json
{
  "seat": "lab2x1/cc-840cabc0-fdad-406e-9959-0ee09d541fb5",
  "jobs": [
    {
      "handle": "j23",
      "name": "pull-lab1x2-data",
      "command": "env SSH_AUTH_SOCK=*** ssh -A lab1x2 nice -n 10 ~/pull-from-lu3.sh",
      "cwd": "/home/dead",
      "state": "running",
      "running": true,
      "started_ms": 1798751234567,
      "ended_ms": 0,
      "elapsed_ms": 183000,
      "produced": 512,
      "log": "j23.log",
      "wait_rows": ["collect the package"]
    }
  ]
}
```

- `seat` is the seat's stable id — the same value `/v1/seats` lists a row by and
  `/v1/seats/{id}/todos` answers with.
- The listing is newest first, and each job is filed under the seat's own key with the handle its
  bridge spoke by read too, so a job the bridge recorded before the key moved is here. Job handles
  collide across seats (`j1` is three seats' job on this box): a handle means something only with
  its seat.

- `command` is the argv joined by one space, with **every `NAME=value` token masked** to
  `NAME=***`: the names are shown, the values never (`mask_command`, shared by both surfaces).
  Nothing else in the command line is touched: an argument is what was run.
- `log` is the file's **base name only** (`j23.log`). No filesystem path goes over the wire; the
  client never reads the file, it asks `…/output`.
- `state` is the stored word (`running`, `exited 0`, `killed by …`, `lost`); `running` is the live
  answer — `state == "running"` **and** `procs::alive(pid, start)` — so a bridge that died leaves
  no job claiming to run.
- `elapsed_ms` is `ended_ms - started_ms` for an ended job, and `now - started_ms` while it runs.
- `produced` is the stored byte count at settlement, or the log file's length while it runs.
- `wait_rows` is the title of every **open** row on this seat's board whose `when`/`needs` names
  this handle — the row the operator clicked from, read back.
- `?limit=N` (default 50, max 500).

`404 no_seat` when the coordinator knows no such seat; `404 no_jobs` when the seat is not on this
box or is a session seat (a session's jobs are its own, in the `job` table, and are read on the
wire — see *left out*).

### `GET /v1/seats/{id}/jobs/{handle}/output?from=<u64>[&follow=1]`

One window of the job's output. `from=0` (or absent) is the **tail**: the last `JOB_OUTPUT_WINDOW`
(16 KiB, `crates/harnessd/src/harness.rs:3549`) bytes. Any other `from` is a forward window from
there, clamped to the file — never refused.

```json
{
  "seat": "lab2x1/cc-840cabc0-fdad-406e-9959-0ee09d541fb5",
  "job": "j23",
  "name": "pull-lab1x2-data",
  "command": "env SSH_AUTH_SOCK=*** ssh -A lab1x2 nice -n 10 ~/pull-from-lu3.sh",
  "state": "running",
  "running": true,
  "produced": 2048,
  "from": 0,
  "to": 2048,
  "dropped": 0,
  "lines": ["…"],
  "next": null,
  "missing": false
}
```

- `lines` is the window **split into lines by the server**, so two clients cannot disagree about
  where a line ends: `\n`-split, a trailing `\r` dropped, a progress bar overwritten by `\r`
  collapsed onto one row (`progress_lines`, shared with the daemon's own windows).
- `next` is `Some(to)` when `to < produced` — the offset to ask again from — and `null` at the end.
- `dropped` is `from`: bytes that fell outside this window, so a tail is not read as the start.
- `missing` is `true` when the job's log file is not there (a `/run` cleaned since, a job that died
  before it wrote): the answer is still `200`, empty, and the client says so rather than "nothing
  was written".
- `404 no_job` for a handle this seat has no row for; `403 log_outside_rundir` when the row's
  stored `log` path is not a seat job's log — see the guard.

**`follow=1`** answers the same body as server-sent events, the way `GET /v1/seats/events` does
(`seats.rs:1813`, `reply::sse_head` + `browser::http::event` + `heartbeat`):

```
event: output
data: {"seat":"lab2x1/cc-840cabc0-…","job":"j23","name":"pull-lab1x2-data","command":"…",
       "state":"running","running":true,"produced":512,"from":0,"to":512,"dropped":0,
       "lines":[…],"next":null,"missing":false}

: keepalive                  (a comment every 15 s)

event: output
data: {…"from":512,"to":2048…}

event: end
data: {"seat":"lab2x1/cc-840cabc0-…","job":"j23","state":"exited 0","running":false,"produced":2048}
```

- The first frame is the window as asked (`from=0` = the tail). Each later frame starts where the
  one before ended (`from` = the previous `to`) and carries only what is new; a frame is sent only
  when the job has written something. The state is re-read once a second, the file every 200 ms.
- The body of a frame is the whole window answer (name, command, state, offsets, lines, `next`),
  so a client that starts on a stream and one that polls answer with one shape.
- `event: end` is sent once, when the job is no longer running **and** everything up to `produced`
  has been sent, and the stream closes. A client that reads to the end sees the whole log. A row
  that has gone from the store ends the stream with `"gone": true` and the sentence that said why.
- A stream whose job is already ended sends the tail frame and `event: end` and closes at once.

### The log guard — read the stored path, and only there

The store row carries an absolute `log` path. A reader reads **that path only** after checking its
shape (`letibot_tools::exec::seat_log::seat_job_log`):

```
<rundir>/<12 lowercase hex>.seat-jobs-<seat>/<handle>.log
```

- `<rundir>` is `letibot_tools::lifecycle::rundir()` (`crates/tools/src/lifecycle.rs:470`) — the
  one implementation both the bridge and the daemon share (`$XDG_RUNTIME_DIR/letibot`, else
  `/run/user/<uid>/letibot`). The path must equal `<rundir>/<dir>/<handle>.log` component for
  component: no `..`, no `.`, nothing outside.
- `<12 hex>` is the key the bridge put in the directory name (`crates/bridge/src/daemon.rs:59`);
  the guard checks the shape, not a recomputed value, so it does not depend on the caller knowing
  which path the bridge hashed. The directory's seat half is the bridge's handle, sanitised — the
  guard does not pin it to a seat, because the daemon reads a board's jobs by its key and the
  handle a row was written under has moved once already.
- `<handle>` is `j…` and nothing else (a `..` cannot reach the check); the file must be a regular
  file, not a symlink out of the directory, and the directory must resolve to the one under the
  rundir.
- Anything else — a path outside, a file named something else — is refused by name:
  `403 {"error":{"code":"log_outside_rundir",…}}`. The check is the same in head-api (bridge) and
  in the daemon's wire read (Part 2), one function.

### Permission

All three routes sit under `/v1/seats/`, which is behind the owner gate (`head_api.rs:3978`): a
non-owner token is `403 not_owner` like the rest. There is no per-seat grant: a seat is visible to
the owner or it is not listed. The command line is masked as above; the log path never leaves the
box.

## Part 2: the wire — what the TUI reads

The head talks the sessionlog protocol, not HTTP. Its `ReadJobOutput`
(`crates/sessionlog/src/protocol.rs:1508`) answers a **session's** job; a seat's job needs its own
read. `crates/harnessd/src/sessions.rs:7115` already sends every seat's board on
`ServerFrame::Todos { seats }`; nothing today sends that seat's jobs or their bytes.

Protocol **101 → 102** (`crates/sessionlog/src/protocol.rs:16`), with the version note, the
`compat::SINCE` row, the `wire_since` table row, the prose in `protocol/tests.rs`, the five places
`sessionlog::{event,view,scrub,testing}` guard, and `tests/wire_golden/v102/` captured by
`cargo run -p letibot-sessionlog --example wire_capture -- crates/sessionlog/tests/wire_golden/v102 102`.

1. **`ServerFrame::Todos` → `SeatBoard` gains `jobs: Vec<SeatJobEntry>`** (`serde(default,
   skip_serializing_if = "Vec::is_empty")`, so a board with no jobs is the bytes it was), filled by
   the daemon from `store.seat_jobs(board.seat)` (`crates/tokencore/src/store/seat.rs:151`) - the
   board's own key, which after the key fix is the one the bridge files its jobs under. Each entry
   is `{handle, name, command (masked), state, running, started_ms, elapsed_ms, produced}`: the
   fields head-api's listing answers with, so the chip and the pane name one job one way. The chip
   on a seat row can then read `waits on j23 · pull-lab1x2-data`, as a session row's does today.
2. **`ClientFrame::ReadSeatJobOutput { seat: String, handle: String, offset: u64 }`** — the seat
   by its board's key (`lab2x1/cc-…`), the handle, and the offset with the same meaning as
   `ReadJobOutput` (`0` = tail). The seat is in the frame because handles collide across seats.
3. **`SessionEvent::SeatJobOutput { seat, job, name, command, from, to, produced, dropped, state,
   running, lines, next }`** — `JobOutput`'s shape minus the ring's own fields, plus the seat and
   the job's own line, so a pane opened cold still names what it is watching. Answered by the
   daemon on the head's connection thread (`crates/harnessd/src/sessions.rs:6214`'s sibling),
   reading the store row and the guarded log file (`tail_file`, `seat_log.rs`, shared with the
   file half of a redirected job); the refusal is a `Warning` with code `seat_job_refused`, the
   way `ReadJobOutput` refuses.

The daemon answers only for a seat whose `seat_job` rows are in the store it serves, and only when
the row's `log` passes the guard above — a head cannot name a path.

## Part 3: the TUI

- **The chip is the link.** A seat row's `waits on j23 · pull-lab1x2-data` becomes a
  `WaitLink` like a session row's (`crates/tui/src/ui/panes/todos.rs:378`, `seat_board_lines` /
  `seat_row`): clicking it opens `Surface::JobOut` on that seat's job and asks
  `Action::ReadSeatJobOutput { seat, job, offset: 0 }`. Seat rows have no cursor today ("nothing
  here acts on one"), so a click is the door on a seat row — and `w` stays what it is on a
  session row.
- **`/job j23` opens it too**, from anywhere: the composer's `/job <handle>` is answered by the
  head before it becomes a slash when the handle is one the head knows — a session job opens
  `open_job_out` (`keys/panes.rs:796`), a seat job opens the same pane with its seat. A bare
  `/job` still goes to the daemon for the listing.
- **One pane.** `JobOut` (`crates/tui/src/app/panes.rs:455`) gains `seat: Option<String>`:
  `None` is this session's job (unchanged), `Some(seat)` is that seat's. `job_out_lines`
  (`crates/tui/src/ui/panes/jobs.rs:12`) draws the same header (the masked command, whole), the
  same window and paging; `poll_job_out` (`panes.rs:267`) follows a running seat job the way it
  follows a running session job (`JOB_OUT_FOLLOW_MS`), with `ReadSeatJobOutput` in place of
  `ReadJobOutput`. `x` (kill) refuses on a seat job — a seat's job is not this session's to kill:
  the bar says so.
- **The seat's board is drawn from `Todos`**, so `SeatBoard.jobs` is the table the chip reads; the
  pane's own answer is the live one.

## Part 4: after job output — the other two waits

Same rule, separate landings, listed here so the contract does not walk away from them:

- **`pid` wait** → `GET /v1/seats/{id}/processes/{pid}` and a `ReadProcess { pid, start }` read:
  the command line (masked the same way), the elapsed time, whether it is alive (again
  `procs::alive(pid, start)`), and the rows waiting on it. The chip opens a card, not a log.
- **`child` wait** → a seat row's `waits on …1234abcd · slug` opens that session, which a session's
  own rows already do (`open_wait`'s `WaitOn::Child`); the seat row needs the same link.
- **a session's own job in letichat** — the session board's chips (`/v1/sessions/{model}/todos`)
  wait on the `job` table, whose output is a ring in the daemon, not a file: an HTTP route for it
  needs a daemon round-trip, which is a package of its own.

## Tests (red first)

- **`crates/bridge/tests/head_api.rs`** (a seat, a board with a `job` wait, a `seat_job` row and a
  log file in a rundir-shaped temp dir):
  - `GET /v1/seats/{id}/jobs` lists the job under the seat's handle, with `wait_rows` naming the
    row, masked `command` (`env SSH_AUTH_SOCK=*** ssh …`), `log` as a basename, `running` false for
    a stored `running` row whose pid is gone;
  - `…/output` tails the file, pages with `next`, `missing` for a log not yet written, and refuses
    a stored path outside the rundir (`403 log_outside_rundir`), a `..` in the handle, a symlink
    out of it;
  - the follow stream emits `event: output` on growth, `event: end` when the job ends, and closes;
  - a non-owner token is `403 not_owner`; an unknown seat `404 no_seat`; a session seat
    `404 no_jobs`;
  - the existing wait-state test moves to the handle key and a seat-id-keyed job no longer reads as
    `unknown` when it is under the handle;
  - goldens: `seats-jobs.json`, `seats-job-output.json`, `seats-job-output-missing.json`,
    `seats-job-output-follow.sse`, and the regenerated `info.json`.
- **`crates/sessionlog`**: the version bump's own guards (a v102 head reads a 102 daemon's
  `SeatJobOutput`, a 101 head drops it), `tests/wire_golden/v102/`.
- **`crates/harnessd`**: a daemon answers `ReadSeatJobOutput` from the store and the file, refuses
  a path outside the rundir, `Todos`' `SeatBoard.jobs` carries the masked command and the live
  `running` word.
- **`crates/tui/src/app/tests/seat_job.rs`** (red first): a seat row's chip is a link and a click
  opens `Surface::JobOut` with `seat: Some("cc@dead")` and asks `ReadSeatJobOutput`; `/job j23`
  opens it; a `SeatJobOutput` event fills the pane (lines, offsets, `next`); a running seat job is
  polled, an ended one is not; `x` declines; the seat job's name is on the chip beside the handle.
- **Shots** at 80 and 120 cols into `~/letibot-build/design/ui-vetting/seat-job-output/`
  (before = `origin/main`'s head showing the seat's board with no link, after = this branch's),
  `change.md` with the operator's words, then `publish.sh` — the operator's ui-vetting OK.
- **Checks**: `~/letibot-build/bin/rcheck-iso.sh <worktree> 192.168.1.145 lab1x1
  "letibot-bridge letibot-tui letibot-sessionlog letibot-harnessd letibot-tokencore"`, nothing after
  it on the line; the TUI compiles; no test is deleted or weakened.
- **A run under test never resolves the box's live runtime dir**
  (`letibot_paths::runtime_base_for_test`): `letibot_tools::lifecycle::rundir()`,
  `bridge::daemon::rundir()` and the daemon's `placement_service::readers::rundir()` ask it, and in
  a process under test (a debug build, or `LETIBOT_REFUSE_DEFAULT_STORE` set) that would resolve
  `/run/user/<uid>` — where a running seat keeps its job logs — the answer is:
  - **cargo is running us** (`CARGO_MANIFEST_DIR` is set, so a test binary or a child it started):
    the scratch `letibot_paths::test_runtime_dir()`, `$TMPDIR/letibot-testenv-run-<pid>`, made — the
    same directory `letibot_testenv::isolate_runtime()` names and `letibot_testenv::command()` hands
    to a child, so a test that says nothing about its runtime directory still never names the live
    one, and a daemon it spawned resolves the same path;
  - **a person started a debug binary by hand**: a panic naming the variable, because that reader
    chose the directory. `LETIBOT_REFUSE_DEFAULT_STORE=0` is the way out for a debug run that drives
    the live daemon on purpose.

  `letibot_testenv::isolate()` and `isolate_data()` also set `XDG_RUNTIME_DIR` to that scratch dir,
  and the swap sets `DBUS_SESSION_BUS_ADDRESS=unix:path=/run/user/<uid>/bus` when it is unset and
  that socket exists — the scratch dir would otherwise hide the user bus a `systemd-run --user`
  (a test's memory-capped scope) reaches through `$XDG_RUNTIME_DIR/bus`. The rule's seam is
  `lifecycle::rundir_given(xdg, refuses_default, cargo)`; the tests are
  `lifecycle::tests::a_hand_started_build_under_test_refuses_the_live_runtime_dir` and
  `a_run_cargo_started_gets_a_scratch_runtime_dir_and_a_release_build_keeps_the_live_one`.
