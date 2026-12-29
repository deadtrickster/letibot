# Scheduler

The fleet's clock. A schedule belongs to a project and lives in that project's row of
`~/.config/letibot/projects.toml` on the hub. The hub's room coordinator fires it, beside the
placement service and only while that service holds the fleet lease, so the fleet has one clock and
one kill switch. Design: `docs/design/scheduler-and-workflows.md` (slice 1 is what is built).

## A schedule row

```toml
[scheduler]
hub = "lab2x1"                    # only this box's coordinator fires; unset fires wherever the file is

[project.letibot.schedule.NAME]
when = "cron 0 2 * * *"           # or "every 6h"; five-field cron in the hub's local time
run = { command = ["letibot", "gc", "--targets"], box = ["lab1x2", "lab1x3"] }
# or  { prompt = "...", box = "lab1x2", package = "deslop-{date}", model = "...", mode = "automode" }
# or  { prompt = "...", session = "s-1a2b3c" }   # into a session that exists: same project, or another
verify = ["same-code", "{worktree}", "{base}"]   # optional; exit 0 passes
missed = "once"                   # once (default) | skip
overlap = "skip"                  # skip is the only value built
deadline = "4h"                   # default 1h
owner = "cc@letibot"              # who gets the failure fyi and a card's ask; default operator
```

- `command`: the argv runs in the project's folder (its first repository) on each `box` in turn, the hub when none is
  named, over the ssh reach `hosts.toml` declares. A box with no folder in the row runs in `~`.
- `prompt`: a new session in the project's hub folder through the leticode start chain, its tools on
  `box` when named, in its own worktree and branch when `package` is set; or the prompt is queued
  into the named `session`. The run waits until the session needs attention. A card the session
  stops on is asked of the row's `owner` — a room ask, or a blocker in the host room when the room
  cannot hold one — and the run waits for it: only the run's deadline ends it over an open card,
  and the result names the ask that went unanswered. A failed turn or a stuck provider is a
  failure. `model` and `mode` default
  to the project row's; `model = "claude[/model]"` runs the session on Claude Code, on the hub.
- A `session` is named by title inside the project, or by its id (`s-…`) when it is another
  project's. The row is then the operator's word for that prompt: it is delivered as the schedule's
  own line, `schedule:<project>/<name>`, both the author the session reads and what the room decides
  the prompt on - no message seq is cited, because the row is the message. The room takes that basis
  only from the process this row's run started (the kernel's peer pid of the connection, checked
  against the runs the clock has going), so a seat that writes the word for itself is refused. A row
  that names a different session than the one being prompted, a row that prompts no session, and a
  row the operator has since taken away all consent to nothing.
- A prompt into a session of another project is waited for and verified in that session's folder:
  its daemon answers for it, and `wait` and `verify` are asked there, not in the hub folder the
  schedule belongs to.
- `verify` runs after a successful action: on the same box for a command, in the session's worktree
  on the hub for a prompt. Placeholders in `verify`, `command` and `prompt`: `{worktree}`, `{base}`
  (the commit the work started from), `{run}`, `{date}`.
- `missed = "once"`: slots missed while the coordinator was down fire one catch-up run. `skip`
  waits for the next slot. A schedule seen for the first time starts from now.
- `overlap = "skip"`: a slot that comes while the last run is going is recorded skipped.
- `deadline`: the run stops its own work 20 s before, then the coordinator SIGTERMs its process
  group and SIGKILLs it 10 s later. A prompt run stops the session it started; a session it only
  prompted keeps working - the run says so and leaves it, because a prompt does not own the session
  it prompted.
- A row with an unknown key or a value not built yet (`flow`, `on ...` triggers, `queue-one`) is
  refused alone and said by `letibot schedule ls`; the other rows still fire.

## Verbs and the kill switch

```
letibot schedule ls [--json]
letibot schedule run PROJECT/NAME
letibot schedule pause NAME | --all
letibot schedule resume NAME | --all
touch ~/.config/letibot/scheduler.off      # stops every fire from any shell
```

`run`, `pause` and `resume` drop a request in `<data dir>/scheduler/requests/`; the coordinator takes
it on its next tick (5 s), or at its next start, before anything fires. While `scheduler.off` exists
or `pause --all` holds, nothing fires, runs by hand included, and slots that pass are not caught up
later. A paused schedule still runs by hand. Runs already going settle either way.

## What it leaves

- `<data dir>/scheduler/state.json`: per schedule the last slot, last fire, paused flag, the run
  going (pid and start time, so a restarted coordinator watches it again) and the last outcomes.
- `<data dir>/scheduler/runs/<run>/`: `spec.json`, `log`, `result.json`.
- A row per run on the board of seat `scheduler@<hub>`, the newest 50 kept.
- On failure, deadline or a run that did not start: one `fyi` to `owner`. Success and skips are
  silent. Never an announce.

A run is `letibot-multi schedule exec <run dir>`, spawned by the coordinator from beside its own
binary (`$LETIBOT_SCHEDULER_RUNNER` overrides).

## Examples (not installed)

Nightly target cleanup on the build boxes, closing the missing `letibot-gc.timer`:

```toml
[project.letibot.schedule.gc-targets]
when = "cron 30 4 * * *"
run = { command = ["letibot", "gc", "--targets"], box = ["lab1x1", "lab1x2", "lab1x3", "arangodb1", "lab2x1"] }
deadline = "1h"
owner = "cc@letibot"
```

Nightly deslop of letibot main as a prompt, checked by `same-code` (hands-off
`tools/same-code`, installed in `~/.cargo/bin`) until flows land:

```toml
[project.letibot.schedule.deslop]
when = "cron 0 2 * * *"
verify = ["same-code", "{worktree}", "{base}"]
deadline = "4h"
owner = "cc@letibot"

[project.letibot.schedule.deslop.run]
package = "deslop-{date}"
mode = "automode"
prompt = """
Deslop pass on this worktree, per ~/Projects/hands-off/templates/deslop.md. Comments 2-3 lines,
why not how; no history, measurements or report references. Trim README to ~1k tokens. Commit
per crate as `Deslop <crate> comments`, no attribution lines. Run `same-code . {base}` before every
commit; it must exit 0. Do not push."""
```

## Not built yet

Event triggers, quiet hours, `ask` before firing, `overlap = "queue-one"`, `flow` actions, the
letichat Schedules strip and `GET /v1/projects/{name}` `schedules`, skipping a box that holds the gate
class, and running a prompt only when main moved since `deslop/last`.
