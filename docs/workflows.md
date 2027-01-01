# Workflows

A workflow is a Rust program compiled to `wasm32-unknown-unknown` that says what to run and in what
order. The host runs it, writes every step to a journal, and can take the run up again after a
crash. The module itself has no files, no network and no clock: a step is the only thing it can ask
for. The design and the later slices are in [design/wasm-workflows.md](design/wasm-workflows.md).

Two kinds of step exist today: a command, which runs a program, and a session, which asks a model
and waits for its answer.

## Run one

```sh
cd plugins/examples/repo-facts
cargo build --release --target wasm32-unknown-unknown
cd ~/some/checkout
letibot workflow run --manifest .../repo-facts/workflow.toml .../repo_facts.wasm
```

The result is JSON on stdout. Progress is on stderr.

A workflow can be named instead of pointed at. `workflow install DIR` copies a built module and its
`workflow.toml` into the box's library under the name the manifest gives it, and `workflow run
repo-facts` then finds it — in `$LETIBOT_WORKFLOWS/<name>`, in `./plugins/workflows/<name>`, or in
the library. A folder with no built module says so; the CLI never builds.

| verb | what it does |
|---|---|
| `workflow run [--manifest FILE] MODULE\|NAME [ARGS...]` | start a run in this folder |
| `workflow resume RUN` | take up a run whose process is gone |
| `workflow watch [RUN] [--once] [--json]` | where a run stands, one line per step, redrawn as it changes |
| `workflow ls [--json]` | every run on this box, newest first |
| `workflow install DIR` | put a built workflow in the library, where its name finds it |

Exit status: 0 done, 1 failed, 2 not run, 3 stopped without an end, 4 still running — and only
`watch --once` answers 4, about a run in flight.

## What it may do

`workflow.toml` beside the module, or the file `--manifest` names, is the grant:

```toml
name = "repo-facts"
purpose = "What a checkout is at."

[grant]
exec = ["git"]
session = ["glm"]
progress = "progress.json"
```

`exec` lists the programs a command step may start. A step that names another one is not run, and the
workflow gets a `refused` error. A key this host does not know refuses the whole manifest.

`session` is what allows a session step at all, and lists the models it may name. `session = []`
allows a session on the box's own default model and refuses one that names a model; with no `session`
key, no session runs. A session is a real one: it has the authority of whoever started the run, over
the providers their own turns use, and it costs what a turn of that model costs.

`progress` names one file, written in the run's own folder, that says where every node of the run
stands. See [Watching one](#watching-one).

The grant limits what the module can ask for. It is not a sandbox around the program: a granted
program runs with the authority of whoever started the run, and `sh` in the list grants everything.
The same is true of a session: it is a session of this box, and what it can do is what a session of
this box can do.

## Write one

```rust
use letibot_workflow::export_workflow;
use letibot_workflow::guest::{Command, Ctx, Error};

async fn count(ctx: Ctx, _args: Vec<String>) -> Result<u64, Error> {
    let git = |w: &[&str]| Command::new(std::iter::once("git").chain(w.iter().copied()));
    let head = ctx.run("head", git(&["rev-parse", "HEAD"])).await?.text()?;
    ctx.run("count", git(&["rev-list", "--count", &head]).idempotent()).await?.json()
}

export_workflow!(count);
```

- Steps asked for before either is awaited run side by side, up to 8 at once. `ctx.all` waits for a
  list of them. A bound lower than 8 is the workflow's own: ask `ctx.all` for N, await them, then
  ask for the next N. The host's 8 is a ceiling, not a promise of concurrency.
- A step's edges come from the code: it depends on the steps its branch had awaited.
- `.deadline_s(n)` stops the command and its process group. `.dir(path)` sets the folder.
- `.idempotent()` says the command may run again when its outcome was lost.
- The function runs again from the top after each step, with the recorded outcomes. It has to ask
  for the same steps given the same outcomes, so nothing in it may depend on chance.
- 64 KiB of a command's stdout reaches the workflow. The whole of it is in the step's folder.

### A session step

```rust
use letibot_workflow::guest::{Ctx, Error, Session};
use serde_json::json;

async fn triage(ctx: Ctx, args: Vec<String>) -> Result<String, Error> {
    let asked = Session::new(format!(
        "Review branch {}. Answer {{\"verdict\": \"keep\" or \"drop\"}} and say why.",
        args[0]
    ))
    .model("glm")
    .answer(json!({
        "type": "object",
        "required": ["verdict"],
        "properties": { "verdict": { "type": "string", "enum": ["keep", "drop"] } },
    }))
    .deadline_s(3600);
    let said = ctx.session("triage", asked).await?;
    Ok(format!("{} said {}", said.session(), said.text()))
}
```

- The brief is one turn: what the session needs to know goes in the prompt, because it has no other
  way to hear from the workflow.
- `.answer(SCHEMA)` is checked by the host before the workflow sees the answer, in this subset of
  JSON Schema: `type`, `required`, `properties`, `items`, `enum`, `additionalProperties`, and `$ref`
  to a definition in the same document, with `description` as documentation. Any other keyword
  refuses the step — a schema whose meaning the host would skip is not a check. An answer that is
  not JSON, or not that shape, is a `bad_answer` step error, journaled like any other. The session
  is not asked again.
- `.model(m)` names the door; absent is the box's default, and `progress.json` says which of the two
  a node used by leaving `model` empty.
- `.deadline_s(n)` is the only clock a session has: one waiting on a held door is running, not
  failed. At the deadline its process is stopped and the step is `deadline`. The session it started
  stays in the store either way, and its id is in the step's folder.
- `Answered::json::<T>()` gives the answer as the type the workflow asked for, `Answered::session()`
  the id of the session that gave it.
- 64 KiB of the answer reaches the workflow. A longer one is a file the session writes and the step's
  folder keeps.
- The one that ships is `plugins/workflows/branch-triage`: it reads a repository's unreviewed branch
  ledger rows, one session each, at most `--max` of them at a time, and writes every verdict back
  with the run's own name as the reviewer, so a row can be traced to the session that decided it.
  The shape a reviewer answers in is the ledger's own `ledger.py schema --json`, so the file that is
  the contract stays the only copy of it and the plugin holds no second version.

  ```sh
  letibot workflow run branch-triage \
    --ledger ~/Projects/hands-off/fleet/branch-ledger/ledger.jsonl \
    --repo letibot/letibot --max 3 --model deepseek
  ```

  `--max` is how many reviewers run at once, `--limit M` stops the run at M rows (every unreviewed
  row, when it is not given), and `--model` has to be a door the manifest's `session` list names.
  A ledger usually has far more unreviewed rows than one sitting of reviewing is worth, so a first
  run names `--limit 3` and reads back what came back. What can still be lost is read first, then
  the oldest row. After each verdict the ledger's own `md` is rebuilt, so the document a person
  reads is never behind the record. A row whose session answered the wrong shape is left unreviewed
  and named in the run's result: the next run puts it to a session again.

The other one that ships is `plugins/workflows/pipeline-audit`: it walks a system-decomposition
audit folder as the files in it say, so an audit is a run and not a hand-driven fan-out.
`stages.json` names the stages and the brief each stage agent is given, `stage.schema.json` the
shape its report has to be in, `clusters.json` the code areas the suspects are fixed in and which
stages' suspects each is handed, `fix.schema.json` the shape a fix report has to be in, and
`publish.sh` rebuilds and republishes the page. Every stage that is not a context node
(`"audited": false`) gets one session; the suspects those answers carry are gathered into the
clusters that name their stage, and each cluster with suspects gets one fix session;
`publish.sh` runs last, once.

```sh
letibot workflow run pipeline-audit \
  --audit ~/Projects/hands-off/fleet/designs/pipeline-memory --max 4 --model deepseek
```

`--max` is how many sessions run at once and `--model` has to be a door the manifest's `session`
list names. `--stage s01-router,s02-ingest` asks only those stages, `--no-fix` stops after the
stage pass, and `--no-publish` leaves the page alone. The sessions write the files
(`<id>/stage.json`, `<id>/notes.md`, `<cluster>/fix.json`): the page reads the files, and a
workflow can ask for nothing but commands and sessions. What the run keeps is each answer's
shape, and a report that does not arrive in it is named in the result rather than asked again.
The schemas are read from the folder, so the file that is the contract stays the only copy of it:
the documentation keys the host's checker does not know (`$schema`, `title`) are dropped, and a
keyword it would not enforce stops the run before a session is spent rather than after every
answer is refused. A stage whose suspects no cluster claims is listed in the result, and so is a
cluster that names no stage or whose stage never answered. Resume asks no finished stage or
cluster again; a second `run` is a second pass over the folder.

## Watching one

`progress = "progress.json"` writes the run's picture in the run's own folder, after every step that
starts and every step that ends:

```json
{"schema": 1, "run": "branch-triage-20270101-120000-4f2a",
 "workflow": "branch-triage", "box": "lab2x1", "state": "running", "updated_ms": 1767100000000,
 "nodes": [
   {"key": "list", "kind": "command", "state": "done", "session": "", "model": "",
    "last_line": "exit 0 after 12 ms", "started_ms": 1767099989000, "updated_ms": 1767099990000},
   {"key": "read letibot/letibot:branch:pk/foo", "kind": "session", "state": "running",
    "session": "", "model": "deepseek", "last_line": "session",
    "started_ms": 1767099995000, "updated_ms": 1767099995000}]}
```

The run's `state` is `running`, `done`, `failed` or `parked`, with `why` when it has a reason. A
node's is `queued`, `running`, `done` or `failed`. A session node carries the id of the session that
answered and `last_line`, which is its answer as one line; a command's `last_line` is its exit and
how long it took. `started_ms` is when the step's own attempt was handed to a runner, and
`updated_ms` when the journal said the last thing about it — the run's start for a node nothing has
touched yet. It is a picture, not a record: the journal is the truth, and the run goes on when the
picture cannot be written.

`letibot workflow watch [RUN]` draws that picture in a window: the run on one line with a
`done/total` counter, and one line per step — its state, the model that answered it, how long it has
taken, and the key the workflow gave it, which for a reviewer is the ledger row it read.

```text
branch-triage-20270101-120000-4f2a  branch-triage  running  2/9 done
  done     -                           0s  review-shape
  done     -                           0s  list
  done     deepseek                    1m04s  read letibot/letibot:branch:pk/foo
  running  deepseek                    0m41s  read letibot/letibot:branch:pk/bar
  queued   -                             -  read letibot/letibot:branch:pk/baz
```

It prints the block again whenever the picture changes and stops when the journal says the run has
ended — nothing is cleared or moved, so it reads the same in a plain window, in a pipe and in a log.
`--once` prints it as it stands; `--json` prints the file itself. Exit status is the run's: 0 done,
1 failed, 3 stopped or interrupted, and 4 for a run that is still going — a case only `--once` can
answer, since without it the watcher stays until the run has ended. `ls` is the same truth about
every run at once.

## After a crash

A step is journaled before it starts and runs in a process of its own, so it finishes when the
driver dies. `resume` then reads its result, waits for it, or starts it when nothing had. A step
that was running and left no result is not run again: the workflow gets `unknown_outcome` and
decides. An idempotent step is tried up to 3 times. A session is never tried again on its own: the
session it opened is in the store, and a second one would do the work twice.

A run stops, and stays open, when a replay asks for something else than the journal has, when its
history passes 1 MiB, or when one replay costs more fuel than a call has.

## Where it is

- `<store>/workflows/runs/<run>/`: the module, the manifest, `journal.ndjson`, `progress.json` when
  the workflow asked for one, and a folder per step with its full output — `stdout` and `stderr` for
  a command, `answer`, `stderr` and the session's `summary.json` for a session. The store is
  `$LETIBOT_STORE`, else the data directory. Nothing deletes a run yet.
- The board of the seat `<box>/workflows`: a row per run and one per step, with the edges between
  them. The ten newest finished runs stay on it.
