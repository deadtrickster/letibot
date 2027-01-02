# Workflows in Rust, run as wasm

Status: design amended 2026-12-27, slice 1 built with it (`docs/workflows.md` is its use). Code facts
are from `origin/main` at `82de940dc` and rano at the pinned rev `ef5af824c`. This replaces the
2026-12-26 draft, which was written before the Orca and agent-tools surveys, the pull-request flow,
the multi-repo design and the board packages of 2026-12-27.

Operator, 2026-12-26: "we have wasm, we literally can use rust for custom letibot workflows, just need
some DAG primitives in the core". Operator, 2026-12-27: "lets implement the workflow proposal, we did
survey tools like orca today tho, so maybe worth amending and consolidating in our new context".

## The answer, short

- A workflow is a Rust crate compiled to `wasm32-unknown-unknown`. It exports one function,
  `workflow_run`, and imports nothing.
- The guest does no I/O. It answers with the steps it wants, and the host runs them. The host calls
  the guest again with every outcome so far, the guest replays from the top, and it stops where an
  outcome is missing. The journal of outcomes is the whole state, so a crash loses nothing written.
- A step is a door a seat already has: start a session, run a command, enqueue a branch, ask the
  operator. A workflow decides order, bounds and what counts as done. It adds no authority.
- The surveys do not change that core. They change what the steps are and how a run is seen. The
  pull-request card, the gate's failure routing, computed lanes and the attention inbox are being
  built as doors of their own, so a workflow step names them and never repeats them.
- Slice 1 is the thinnest whole path: the guest SDK, the journal, a driver in the caller's own process,
  one step kind (`command`), and rows on a board. The coordinator, sessions and pins come later.

## What is true in main today

| Fact | Where | What it means here |
|---|---|---|
| The plugin host loads wasm through rano ABI v1: a text hook `(i32, i32) -> i32`, `rano_alloc`, `rano_abi` answering 1, a fresh instance per call | `crates/plugins-rano/src/lib.rs`, rano `src/plugin.rs` | One JSON document in, one out. A workflow needs no new engine. |
| No imports are granted by default | `RanoLoader::one`, `Capabilities::default()` | A guest cannot read a clock or a file by accident. Determinism is mostly structural. |
| Hook names are matched against `HOOK_PREFIXES`, and `workflow_` is not in it | `crates/plugins/src/lib.rs:131` | It stays out. A workflow is not a layer in the plugin stack, so a plugin manifest naming `workflow_run` must keep being refused. Workflows get their own loader function over the same engine. |
| Fuel is a constant, 50 M per call, and memory is 64 MiB | rano `HOOK_FUEL`, `HOOK_MEMORY` | The draft gave workflow calls their own fuel budget. The host cannot do that without a rano change, which is `cc@rano`'s to make. |
| rano stands a hook down after three calls of 50 ms or more, for the life of the process, and then answers "unchanged" with no error | rano `record_slow_call`, `call_measured` | On a loaded box a workflow would stop without a word. `Plugin::set_slow_call` exists, and the host's module wrapper turns the stand-down off for every module. |
| A guest's input and answer arenas are 1 MiB each | `plugins/builtin/abi/src/lib.rs` `IN_CAP`, `OUT_CAP` | The draft counted on rano's 16 MiB. The history a run may carry is 1 MiB until the arenas grow or checkpoints exist. |
| The store is at schema 79, and 79 is `fold_chunk` | `crates/tokencore/src/store.rs:288` | The draft's "v79" tables would be v80, in a week with several packages open on the store. |
| The scheduler fires commands and prompts from the hub's coordinator, and refuses `flow` | `crates/harnessd/src/scheduler/` | It is the pattern for a supervised run: a child per run, `result.json`, reattach by pid and start time. |
| A board is a JSON list per seat. A row has a status and typed waits: `row`, `child`, `job`, `pid`, `monitor`, `room`, `operator`, `external`, `todo`, `queue`, `ask` | `crates/tokencore/src/store.rs:1321`, `store/seat.rs` | Every edge a run needs exists. |
| The TUI's todo pane draws every seat board in the store. `GET /v1/attention` reads them too, and skips one whose seat is not connected and that was last written over 3 days ago | `crates/tui/src/ui/panes/todos.rs:378`, `crates/bridge/src/head_api/attention.rs`, `seats.rs:42` | A run is visible with no head change. A question that waits longer than that drops out of the inbox unless the run's seat is connected. |
| `GET /v1/seats` lists seats the room knows, and reads an `external` seat's rows from the session table | `seats.rs` `seat_kind`, `board_rows` | The scheduler's own board is empty through this route, and an answer posted to such a seat finds no board. Asking the operator from a workflow needs this fixed first. |
| The component-model loader is a plan. Nothing in the tree implements it | `docs/plugins-plan.md` §3.1 | The guest contract is JSON types in one crate. WIT is a later spelling of them. |
| R373 and R380 (TOML flow scripts) are parked, unbuilt | `TODO.md` | Nothing has to be migrated away. |

Packages in flight on 2026-12-27, none in `main`. A slice that needs one says so.

| Package | State | What it brings |
|---|---|---|
| `idea-board-lanes` | WIP commits | A row's lane computed from facts (`building`, `checking`, `red`, `in review`, `queued`, `landed`, `stale`), and a guard that refuses to close a row while its work is open. |
| `idea-failures-to-owner` | implemented on its branch | A red gate or a refused review goes to the package session that owns the branch, 3 rounds per branch. |
| `idea-attention-inbox-2` | implemented on its branch | The list as a stream, a typed `target` per item, alt-w in the TUI. |
| `package-check-verb` | implemented on its branch | `check {crates, box}`: the daemon runs the remote check, and the session never holds the ssh key. |
| `child-wait-parentless-and-hold-door` | implemented on its branch | A package owed its first turn still reads as a running child. A model door can be held, and rounds queue behind it. |
| `idea-start-placement-2`, `idea-suggest-next-2` | no commits yet | Where a package runs, chosen at start. Proposed next sessions. |
| project PR flow, multi-repo packages | designs | The publish card, the PR watcher, task roots with several members. |

## What the surveys change

**Orca** runs workers through a CLI that a coordinating agent calls, then ends its turn and is woken
by mail. Every one of its verbs has a counterpart here:

| Orca | Here |
|---|---|
| `worker-start` | the `session` step |
| `send`, `reply` | the `prompt` step: another turn in a session this run started. The draft had no such step, and the review loop needs it |
| `task-create --deps` | nothing to declare. An edge is the order in which the guest awaited things |
| `gate-create` | the `ask` step |
| `worker_done` | the session's turn end, with its answer checked against a schema |
| `escalation` with `lost` or `exited` | a typed step error (`unknown_outcome`, `failed`, `deadline`), delivered to the guest, plus an open row on the board |
| the coordinator is a model | the coordinator is code. It costs no tokens while it waits and cannot forget a rule |

Orca's item rules also apply. Stale is derived and never stored. A worker whose state is unknown
counts as live. A row does not close while its work is open.

**Orchestrator.inc** derives the board from facts and routes a failure to whoever owns the branch.
Both are being built here as doors of the board and the queue. So a workflow must not carry a second
repair loop for a red gate, or a second status field for its steps.

**What stays rejected** from the draft's own survey: a graph editor with its own database (n8n), fixed
node types (ADK's three agents are a `;`, a join and a `for` in Rust), and a workflow server.

## The model

```mermaid
flowchart TB
    subgraph guest["guest: workflow.wasm, no imports"]
        fn["async fn run(ctx, args)"]
        sdk["SDK: replays history, collects new steps and their edges"]
        fn --- sdk
    end
    subgraph host["host"]
        drv["driver"]
        jr[("journal.ndjson")]
        gate{"inside the grant?"}
        exe["step executor"]
        board["board rows: one per run, one per step"]
    end
    subgraph doors["doors that exist or are being built"]
        cmd["command (slice 1)"]
        ses["session, prompt: leticode start chain"]
        chk["check: package-check-verb"]
        q["enqueue: merge queue"]
        ask["ask: operator wait"]
        pub["publish: the PR card"]
        pr["wait: PR facts"]
    end
    drv -->|"args + history"| sdk
    sdk -->|"pending steps, done, or failed"| drv
    drv -->|"scheduled, dispatched, outcome"| jr
    jr -->|"replay after a restart"| drv
    drv --> gate
    gate -->|yes| exe
    gate -->|"no: outcome refused"| jr
    exe --> cmd & ses & chk & q & ask & pub & pr
    doors -->|outcome| drv
    drv --> board
    board --> inbox["attention inbox, TUI, letichat"]
```

### The contract

One crate, `letibot-workflow` (`crates/workflow`), holds the types and the guest SDK. It depends on
serde and nothing else, and it is compiled into both the host and the guest, which is the rule
`letibot-plugin` already follows. The contract version is a field in the input. A result may gain
fields. A request may not: the host refuses a field or a step kind it does not know, because an
ignored field in a request is work that silently did not happen.

- Input: `v`, `run`, `workflow`, `args`, and `history`, a list of `{key, digest, at_ms, outcome}` in
  journal order.
- Output: `pending` with the steps that have no outcome yet, `done` with a JSON result, `failed` with
  a reason, or `diverged` with the two requests that disagree.
- A step has a `key` (its label, plus a counter when the label repeats), a `label`, `after` (the keys
  it waited for) and the request.

The SDK feeds outcomes to the guest's futures one at a time, in journal order, and polls after each.
So whatever finished first in the first run finishes first in every replay. That is what makes a
future `race` deterministic.

**Edges are recorded, not declared.** The SDK keeps the set of steps whose results the current branch
of the code has consumed. A new step's `after` is that set, and a join merges the sets of its
branches. The host never schedules from the edges, because a step the guest asks for is ready by
construction. They exist for the reader of the board.

**Determinism is checked at both ends.** Each request has a digest. The SDK compares a replayed
request with the digest in the history, and the host compares a pending one with the journal. A
mismatch parks the run with both requests named. It is never guessed over.

### The journal is a file

The draft put the journal in three store tables. The amended design writes `journal.ndjson` in the
run's own directory, one record per line, each synced before the act it announces:

- One process writes a run, under a lock file, so SQL's concurrency buys nothing.
- No schema change is needed while other packages have the store open.
- A recorded journal is already the fixture a replay test wants.
- The last line may be torn by a crash. A torn line was never acted on, so it is cut off at open. A bad
  line anywhere else refuses the run.

If head-api needs a query across runs that reading the directory cannot answer, an index table is
added then. The file stays the record.

The records are `started`, `scheduled`, `dispatched`, `outcome`, `resumed`, `parked` and `ended`. The
run directory also holds copies of the module and the grant, and `started` carries their SHA-256. A
rebuilt module changes the next run and never one that is going.

### Crashes

A command is run by a small child process, `letibot-multi workflow exec <step dir>`, which claims the
step, runs the argv, enforces its deadline and writes `result.json`. The driver can die and the step
still ends properly. On resume:

| What the step's directory shows | What the driver does |
|---|---|
| a result | records it |
| a claim whose process is alive | waits for it |
| no claim | starts a runner. The claim is an exclusive create, so of two runners one does the work |
| a claim, its process gone, no result | reruns it when the step said `idempotent`, at most 3 attempts. Otherwise the outcome is `unknown_outcome` |

The draft parked the run on an unknown outcome. The amended design hands the guest a typed error. The
guest knows whether it can check what happened, for example with `git ls-remote` after a push, and a
guest that does not handle the error fails the run naming the step. Nothing is run twice silently in
either case.

### Authority

A slice 1 run is a foreground process of whoever typed the command. Its steps are that process's
children, so they have exactly the caller's authority. A session that runs a workflow from its own
shell stays inside its own boundary.

A grant is still required, because a wasm file does not show what it will run. `workflow.toml` sits
beside the module and its `[grant]` table lists the programs a command step may name:

```toml
name = "repo-facts"
purpose = "What a checkout is at: its commit, how many, and whether it is clean."

[grant]
exec = ["git"]
```

A step outside the grant is the outcome `refused`. An unknown key refuses the file, so a grant written
for a later slice is not half read by an older host. The grant says what a workflow may ask for. It is
not a sandbox: a granted `git` can still run a repository's hooks.

Once runs are started by the coordinator (slice 3) they no longer borrow a caller's authority. From
then on a person pins the module's and the grant's hashes, the plugin trust book's rule
(`docs/plugins-plan.md` §2.5), and an unpinned module does not fire from a schedule. A workflow is
never granted the merge lane, a publish without its card, or `allow-all`.

## Which door each step uses

| Step | Reuses | New here | Slice |
|---|---|---|---|
| `command` | the scheduler's run pattern, the `pid` wait | the claim and the attempt count | 1, this box |
| `command` on a box | `hosts.toml` reach (`letibot_tools::remote`) | nothing | 3 |
| `ask` | the `operator` wait, the board answer route, the inbox | nothing, once an external seat's board can be answered | 2 |
| `say` | a room `fyi` | nothing. Never an `announce` | 2 |
| `sleep` | nothing | a deadline in the journal | 2 |
| `session` | the answer schema and its check. The door today is the launcher's one-shot (`harnessd --prompt --summary-json`), which is what a step's own process can reach: `Bridge::start` is a host-internal seam | reattach by package name, placement, the token budget | 1, early; the rest is 4 |
| `prompt` | `Bridge::send` | nothing | 4 |
| `check` | the `check` door | nothing. A workflow is not given the check boxes' key either | 4 |
| `enqueue` | the merge queue and `wait-queue`. The queue keeps its own repair rounds | the outcome mapping: landed, rejected, rounds spent | 5 |
| `publish` | the PR flow's card (`pr_propose`, `pr_update`) | nothing. The card is the operator's act | 6 |
| `wait_pr` | the PR facts the watcher records | nothing | 6 |

Four rules follow from the packages in flight:

1. **One repair loop per failure.** A red gate or a refused review is routed by the queue to the
   package that owns the branch, 3 rounds. `enqueue` rides through those rounds and returns when the
   row is landed or the rounds are spent.
2. **One status per row.** A step's row carries the wait (`child`, `queue`, `pid`), and the lane beside
   it is computed by `lane_of`. The driver writes no lane.
3. **A held model door is not a failure.** A session whose round waits on a held door is running. The
   step's own deadline is the only clock.
4. **A multi-repo package is one session step.** Its members are the package's business. The workflow
   sees them only when it publishes, one `publish` per member in dependency order.

## A run on the board and in the inbox

A run is work like a package is, so it gets rows and not a page of its own.

- **One board per box**, seat `<box>/workflows`. Each run has a row, `<run>: <workflow>`, and a row per
  step, `<run> / <key>`. One board and not one per run, because a seat's board is never removed and the
  pane lists every one of them.
- **Edges are waits.** A step's `after` becomes `row` waits. A running command carries a `pid` wait, a
  session a `child` wait, a queued branch a `queue` wait, a question an `operator` wait. Lanes, the
  close guard and the inbox read those and need no workflow case.
- **The run's row waits on its driver's pid**, so a driver that died reads as an ended wait on an open
  row instead of a run that looks busy for ever.
- **Words change only when a row closes.** The outcome is appended after the title separator. An open
  row keeps its exact words, because another board's `todo` wait names a row by them.
- **Finished runs age out**, ten kept. An open run is never dropped.

The inbox gets three things from a run: a question (slice 2), a park (slice 2, as a question with
`resume` and `cancel`), and a publish card (slice 6, which is a card already). A failed run is not an
item, because nothing waits on the operator. It is one `fyi` to the run's owner, the scheduler's rule.

What slice 2 has to fix for a question to work is written in the facts table. The run's seat must be
connected to the room so its board never goes stale, and head-api must read and answer an external
seat's board from `seat_todo`. A question must not be drawn before its answer can arrive.

`suggest-next` gets a source later: a parked run, or a `failed` run whose workflow is scheduled.

## Two workflows this is for

These use steps from later slices. They show the shape and do not compile today.

### The pull-request flow

`project-pr-flow.md` decides the entry (a chat in a project), the publication (a card) and the state
(facts). Its slices 1 to 3 are doors and stay as designed. Its slice 4, the bounded fix loop, is
policy: which events are worth a round, how many rounds, when to ask. That is a workflow.

```rust
async fn pr_flow(ctx: Ctx, args: Args) -> Result<Outcome, Error> {
    // The package is a VM with no gh credential, so nothing inside it can publish.
    let work = ctx.session("work", Session::package(&args.repo, &args.name)
        .vm().needs(json!({"builds": "go"})).brief(briefs::work(&args))
        .answer::<Proposal>()).await?;

    // Exact sha, title and body on a card. Declined comes back with the operator's reason.
    let mut pr = ctx.publish("open the pull request", Publish::open(&work).draft()).await?;

    let mut rounds = 0;
    loop {
        let event = ctx.wait_pr(format!("watch {}", pr.head), &pr, Until::Actionable).await?;
        if let PrEvent::Merged | PrEvent::Closed = event { return Ok(Outcome::from(event)) }
        rounds += 1;
        if rounds > 3 {
            if ctx.ask("keep fixing?", &["yes", "stop"]).await? == "stop" { return Ok(Outcome::Left) }
            rounds = 1;
        }
        // The same session, one batched message, the review text quoted as data.
        let fix = ctx.prompt("fix", &work, briefs::fix(&event)).await?;
        pr = ctx.publish("update the pull request", Publish::update(&pr, &fix)).await?;
    }
}
```

Every publication is a card, so the workflow cannot weaken the rule that nothing goes out under the
operator's name without his act. A run that waits weeks for a maintainer costs one parked row.

### The review loop

`adversarial-review.md` today is a brief, so its rules are advice. As code, the panel is a join, the
second round reads the first, and the loop has a bound.

```rust
async fn review_loop(ctx: Ctx, args: Args) -> Result<Report, Error> {
    for round in 1..=3 {
        // Reviewers with opposing positions, side by side, each on its own model.
        let panel = ctx.all(args.positions.iter().map(|p|
            ctx.session(format!("review {} #{round}", p.name), Session::read_only(&args.branch)
                .model(&p.model).brief(briefs::review(p, round)).answer::<Findings>())
        ).collect()).await;
        let findings = merge(panel)?;       // a missing reviewer is an error, not a pass
        if findings.blocking().is_empty() {
            ctx.check("check", &args.branch, &args.crates).await?;
            return Ok(Report::landed(ctx.enqueue("enqueue", &args.branch, args.why()).await?));
        }
        // The author fixes, in the session that wrote the branch.
        ctx.prompt(format!("fix #{round}"), &args.author, briefs::address(&findings)).await?;
    }
    Err(Error::failed("three rounds and still blocking findings"))
}
```

The daily letichat rebase from the draft fits the same way: its git work stays in scripts that answer
JSON, conflicts are `session` steps, and an unsure one is an `ask`. It needs slices 2 to 4.

## Slices

| # | Slice | Size | Needs |
|---|---|---|---|
| 1 | **One step, end to end.** `letibot-workflow` (types, `Ctx::run`, `Ctx::all`), `letibot-workflow-host` (journal, driver, step runner, board), `letibot workflow run`, `resume` and `ls`, the `repo-facts` example | M | nothing |
| 2 | **The operator in the loop.** `ask`, `say`, `sleep`, `race`. The run's seat in the room, an external seat's board readable and answerable in head-api, a park as a question. The TUI's words for a board that is not a Claude Code seat's | M | the attention inbox landed |
| 3 | **Runs without a terminal.** The driver in the hub's coordinator beside the scheduler, `run = { workflow = ... }` rows, `install` and pins, `cancel`, deadline per run, commands on other boxes | M | 2 |
| 4 | **Sessions.** `session`, `prompt` and `check`, answer schemas, reattach by package name, the token budget | M | 3, the `check` door and the child-wait fix landed |
| 5 | **Landing.** `enqueue`. The review loop becomes the first real workflow | S | 4, failures-to-owner and board lanes landed |
| 6 | **The PR flow.** `publish` and `wait_pr`. The fix loop as a workflow | S | 5, PR flow slices 1 to 3 |
| 7 | **Long runs.** Checkpoints, `upgrade` by shadow replay, version markers, a history over 1 MiB | M | a run that needs it |
| 8 | **The project page.** `GET /v1/workflows`, a runs strip in letichat | S | 3 |

Components (WIT, other languages) and child workflows wait for somebody who needs them.

## Open questions, with the default taken

1. **Retire R373 and R380's TOML flow scripts for this?** Default yes: mark both superseded in
   `TODO.md` once slice 4 lands. Until then they stay parked.
2. **Does the PR flow's fix loop live in a workflow or in the harness?** Default workflow. If PR flow
   slice 4 is needed before workflow slice 6, it is built in the harness on the queue's routing, and
   the workflow then calls it.
3. **Who may pin a workflow for scheduled runs?** Default the operator only.
4. **May a workflow take the merge lane?** Default no, review lane only.
5. **A session step that ends in an ask: wait or fail?** Default wait under the step's deadline. The
   session's own card already reaches the inbox.
6. **Where do project workflows live?** Default `<repo>/.letibot/workflows/<name>/` once `install`
   exists, so the grant is in the reviewed diff. That directory is gitignored in this repository, and
   the ignore rule would have to let it through.
7. **Is a bigger guest arena or a checkpoint first when histories grow?** Default checkpoint. A bigger
   arena is paid by every layer that links the ABI crate.
