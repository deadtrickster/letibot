# Package: one unit of review, test and delivery

Status: design, 2026-12-28. Operator seed: *"maybe the todo board needs to gain a concept of
packages, or rather letibot gains it, as a review, test and delivery unit"*, and the two additions
of the same day: *"an agent per package as owner"*, and *"the owner is NOT the implementer — it is
like an engineering manager"*.

## Summary

Today a "package" is a worktree, a branch and a session started by `leticode_start`, and everything
around it — checks, review, stacking, landing, deploy, reports — is stitched together by a
coordinator seat by hand (`~/letibot-build/design/stack31.md` is that hand-work, as a markdown file
updated every hour). The facts already exist in the store: the `owner(kind=package)` row, the
`holding` rows, `review_queue` / `merge_queue` rows with their verdicts and shas, check verdicts (the
`check` door, `docs/check-door.md`), the board tables. What does not exist is a **state ladder over
those facts** and a **wait on it**.

This design adds one concept, `Package`: a row with a delivery state, the evidence each state change
needs, one owner agent driving it, and a board wait that ends when the package's state changes — not
when one of its children happens to end a turn. Everything else stays: the queue still gates and
lands, the check door still runs checks, `deploy.sh` still deploys. The package is the thing they
all point at.

No new concepts beyond Package. Every mechanism below is an existing one, named: `owner` /
`holding` (schema 48, `crates/tokencore/src/store/owners.rs`), `queue_transition` (append-only,
trigger-guarded), the `check` door, the `todo`/`seat_todo` boards and their waits, `subagent_run`,
head-api's `/v1/projects` and attention list, and the room.

## The unit

A Package is identified by the id the bridge already mints at start — `pk/<sid8>/<name>` — which is
already the `owner.id` (`OwnerKind::Package`), the branch name and the gc directory name. The
package outlives any session: sessions come and go; the row, the branch and the board stay.

One table carries the ladder:

```
package(
  id           TEXT PRIMARY KEY,  -- = owner.id = branch tail; no new identity
  repo         TEXT NOT NULL,     -- as owner.repo
  target       TEXT NOT NULL,     -- the branch it lands onto
  state        TEXT NOT NULL,     -- the ladder word below
  next         TEXT,              -- one sentence: the next step, written by whoever moved it
  owner_session TEXT,             -- the current owner agent; NULL before one is seated
  head_sha     TEXT,              -- tip of the package branch, as last recorded
  base_sha     TEXT,              -- the cut, as the bridge records it today
  check_json   TEXT,              -- latest check verdict: run handle, per-crate counts, NEW names
  review_id    TEXT,              -- review_queue row when enqueued
  merge_id     TEXT,              -- merge_queue row when queued
  landed_sha   TEXT,              -- mirrored from owner.landed_sha when the queue proves it
  deployed_json TEXT NOT NULL DEFAULT '{}',  -- per box: {flavour, sha, at}
  caps_json    TEXT NOT NULL DEFAULT '{}',   -- item cap, child cap, silence bound
  created_ms, state_ms, updated_ms INTEGER
)
```

plus `package_transition`, an append-only journal of every state move with `by` and `why` — the
same shape and the same `RAISE(ABORT)` triggers as `queue_transition`. The transition journal is
the record; the `package` row is its projection. Nothing else is duplicated: the branch lives in
git, the worktree and VM in `holding`, the verdict text in `review_queue`, the gate output in
`merge_queue` / `target_health`. A package row that disagrees with those rows is wrong, and the
daemon fixes the row from them, never the other way.

**Integrity rule: the model proposes, the daemon proves.** A state word is never taken on the
owner's say-so; a move is accepted only when the evidence row it names exists and matches (the
check job's verdict at the current `head_sha`, the `review_queue` verdict at `reviewed_sha`, the
`merge_queue.landed_sha`). This is the queue's `approved_sha` semantics and the lifecycle's
"proof lives on the resource" rule, applied to delivery state.

## The ladder

| state | moved by | evidence the daemon checks |
|---|---|---|
| `briefed` | coordinator, at `leticode_start` with a package name | the brief and base cut, both already written by the start path |
| `working` | owner, on first item | at least one open item on the package board |
| `pushed` | owner, after an implementer pushes | `head_sha` on `origin/<branch>` — the daemon reads git, not the model |
| `checked` | owner, via the `check` door | the door's verdict: per-crate counts, NEW failure names, fmt/lock/clippy, at `head_sha`. Red is also recorded — `checked` carries red or green in `check_json`; green is what unlocks the next rung |
| `reviewed` | the queue's reviewer (or the coordinator for a small change) | `review_queue.verdict = accept` at `reviewed_sha == head_sha` |
| `stacked` | the queue, at enqueue (or the coordinator's stack pick) | a `merge_queue` row naming the branch |
| `landed` | the queue | `merge_queue.landed_sha` — the same proof that already fills `owner.landed_sha` |
| `deployed` | whoever runs the deploy, verified by the owner | per box: the build's binary sha recorded against the box; the package is `deployed` when every box its brief names has a row whose sha matches the build of `landed_sha` |
| `closed` | owner, after the report | the report artifact id; the owner row then follows its normal close/settle/reap path unchanged |

Two rules keep the ladder honest:

- **A push invalidates the rungs above it.** A new `head_sha` moves `checked`/`reviewed` back to
  `pushed`, exactly as a new push invalidates a queue approval.
- **A package can be parked in any state with a `blocked` reason** in `next` ("deploy blocker:
  letichat filter owed in PROD first"). Parking is a transition with a why, journalled like any
  other; it is not a new state. Stacks today record these blockers in prose in `stack31.md`; here
  they are what the attention list rings.

`stack31.md`'s vocabulary maps onto this directly: GREEN is `checked(green)`, READY is
`reviewed`-or-better, "IN FLIGHT" is `working`, "DEPLOY BLOCKER" is a parked `landed`.

## Roles: coordinator → owner → implementer

**The coordinator seat** (today `cc@letibot-d5d`) splits the operator's intent into packages and is
the only seat that: writes the brief and starts the owner, picks stack order, approves landings
(the queue's approve/land verbs stay the operator's/lead's), adjudicates scope collisions between
packages, triggers deploys, and decides parked packages. It records: the brief, `owner_session`,
stack order, and deploy runs. It stops: tracking state, relaying checks, waking sleepers, noticing
silence, writing per-package reports.

**The package owner** is one agent session per package, a manager, not an implementer. It:

- breaks the brief into **items** — rows on the package's board (below) — and briefs one
  implementer child per item;
- holds **scope** (the package's crates/files, from the brief) and **caps** (below);
- watches children, unblocks them, and restarts dead ones (`task_resume`, then a fresh child on the
  same item if the resume refuses);
- reviews each child's diff and its red-then-green evidence before accepting the item — this is an
  internal rung, not the queue's review; the queue's reviewer stays;
- runs the `check` door for the package tip and records the verdict (`checked`);
- asks the coordinator to enqueue/land, and only then;
- verifies the deploy for its package (the deployed sha covers its `landed_sha`) and files the
  final report (artifact + the DM the rules already require), then closes.

It never writes the fix itself, never pushes its own commits, and never touches the queue's verbs
directly. What it records: items and their status, `head_sha`, check verdicts, `next`, the report
id.

**Implementers** are ordinary leticode children (host or firecode VM) working on the package's
worktree and branch, one item each. They commit, test per the brief, and report to the owner. They
do not enqueue, deploy, or report to the operator — `gap-followups` (12-27, VM packages probing the
host to "push") is what happens when a brief makes a worker responsible for delivery.

**Owner failure.** The owner is a session; sessions die (the 12-28 02:3x rm-guard blast stopped
~33 at once). Recovery works because none of the state lives in the owner: the ladder and evidence
are on the package row, the items are on the package board, the work is on the pushed branch. The
coordinator starts a fresh owner on the same package id; the daemon moves `owner_session` and
journals `owner: old -> new, why`. The new owner reads the row, the board and the branch and
continues from the recorded state — an owner that died with unpushed work in its worktree is the
one case that costs the package, and the `holding` rows say which worktree to look in. A package
whose owner has been dead past the silence bound raises an alert (below), so handover is a
coordinator decision, not a discovery.

## Items, caps, silence (folding package-age-alerts-and-caps)

**Items** are board rows on the **package board**: a `seat_todo` row keyed by the package's own id,
using the seat-board table exactly as a Claude seat uses it — rows, waits, `changed_json`, whole-row
writes. Items live there rather than on the owner session's own board so they survive the owner,
and so `todo` waits from other boards can name them by seat key like any other board.

- **Item count** is `open/total` on that board — one number on the package card and in the report.
- **Caps**: `caps_json` holds `child_cap` (concurrent implementers; enforced at the owner's child
  spawn, the same place `session.subagent_cap` already bites) and `item_cap` (open items before
  the owner must finish or split before adding more — the 12-27 pattern of one brief accreting
  G5-G8 rows forever is what this bounds).
- **Silence**: the package's `updated_ms` and the owner's activity (turns, checks, item moves) feed
  one bound, `silence_ms`. A `checked`-or-earlier package silent past its bound raises an attention
  row naming the state it froze in — this is the 12-28 06:0x entry (three packages idle 3 h after
  their checks ended) and the age alerts, computed from the row instead of from the operator
  noticing. The check door's job settlement already wakes the owner; the alert is the backstop for
  a wake that was lost with a daemon.

## The board: one row per package

The coordinator's board carries **one row per live package**: content `pk/<sid8>/<name> — <state>,
<next>`, `in_progress`, and a wait on the package itself:

```
"wait_on": [{"content": "...", "package": "pk/54052870/queue-stall-fix"}]
```

The `package` wait resolves against the package row, like the existing `queue` wait resolves
against a merge row: the row stays quiet while the state is unchanged, and wakes on a state
transition, a `blocked` reason appearing, or a silence alert. It does **not** wake at a child's
turn end — that misfire (gap-followups 12-28 01:4x: a child wait released at every turn end, the
plan check re-asking a package three times in twenty minutes) is the bug this wait exists to kill.
On the wire this is one additive `needs` word on `TodoEntry` (protocol bump + `wire_golden/v<N>`);
the TUI's todos pane draws a state glyph and the `next` sentence.

Implementer children never appear on the coordinator's board; they appear under their package when
a head expands it (the bridge already lists a seat's packages as heads).

## The queue and stacks consume packages

The queue's contract barely changes, because it already has the halves:

- **Enqueue gains a precondition**: the branch's package must be `checked(green)` at the branch's
  tip, or the enqueue refuses with what is missing. The check door is already built
  (`pk/76409100`, `docs/check-door.md`); this closes the loop the door opened — counts stop living
  in DMs and become the evidence the queue reads. `queue enqueue`'s existing `todo` link (the plan
  row that waits on the queue row) gains the package id the same way.
- **Failures already route to the owning package** (`idea-failures-to-owner`, fbfc60da9: a red gate
  or refused review is routed to the owning package, bounded rounds). With the package row that
  routing has an address that outlives any session.
- **Stacks**: `stack31.md` today is the coordinator hand-assembling an order, rebasing each branch
  onto the previous, and re-gating. The merge queue already understands branch-on-branch stacks
  (`mergequeue/serve.rs` `stacks_on`: a branch cut from another's work rebases first, a red stack
  bisects). What the package row adds is the candidate set with machine-readable standing: "every
  package in `reviewed` onto target X, ordered by the coordinator's pick" replaces the hand-kept
  GREEN list, and the rebase chain is the `base_sha` edges the queue already reads. The stack's own
  record stays the queue rows; the markdown file stops being the source of truth.
- **Landing** writes `landed_sha` where it does today; the package mirror and the wake follow.

## Deploy and close

`deploy.sh` stays what it is: build the flavours, rsync, restart the room daemon, print
`bin=<sha> room=<sha>` per box. The change is what happens with that output: each per-box line is
recorded (`package record deploy <box> <flavour> <sha>`), and every package at `landed` whose
`landed_sha` is in the deployed build moves to `deployed` for that box. Verification is arithmetic,
not hope: the recorded sha equals the build of the tip (the 12-27 rule — *cc@dead refuses a swap
whose image commit differs from the reported tip* — as a daemon check instead of a human one). The
rm-guard blast (12-28 02:3x: a deploy replaced the binary under live packages and refused all
their Bash) is visible in this model as exactly what it was: packages in `working` whose boxes'
deploy transition should have been gated on them; `deployed_json` plus the board makes "which
packages are live on which build" one query. A package reaches `closed` when its report artifact is
filed and its brief's boxes all show `deployed`; then the owner ends and the existing close →
settle → reap path runs untouched.

## letichat

- **Projects hub**: today `/v1/projects` groups sessions and seats by folder. It gains the
  package as the unit it should have shown all along: one card per package — name, state chip,
  `next`, owner handle, age, `items n/m`, and the evidence line (check counts at sha…, verdict,
  landed sha, deployed boxes). Sessions fold under the package instead of the project listing
  every worktree session flat.
- **Attention list** (`head_api/seats.rs`): package rows that need a human — a `blocked` reason, a
  red check with no owner activity, a silence alert, an owner handover, a deploy held by a
  blocker. This is where "the counts live in DMs" ends: the same numbers ride the row.
- **Boards panel**: the coordinator's one-row-per-package board renders as it does for any seat
  board; the state glyph matches the TUI's.

## What the seat stops doing by hand

| today (from stack31.md, gap-followups, deploy.sh) | with the package |
|---|---|
| tracking 15–30 branches in a markdown file, updated by hand | package rows; the board and Projects show state + `next` |
| relaying check requests by DM because native seats cannot use the ssh key | the owner calls the `check` door; the verdict is evidence on the row |
| waking packages whose background check ended (three sat 3 h on 12-28) | the check job settles the package wait; the owner wakes |
| the plan check re-asking on every child turn end | the `package` wait holds until the state moves |
| deciding GREEN/READY/IN FLIGHT from memory and DMs | the ladder, each rung proven by a row |
| hand-assembling stack order, rebase chains and re-gates | `reviewed` packages + the queue's own stack machinery |
| chasing deploy blockers across DMs ("letichat filter in PROD first") | a journalled `blocked` reason on the row, on the attention list |
| eyeballing `bin= room=` sha lines after `deploy.sh` | recorded per-box shas checked against the landed build |
| writing each package's report by collecting its DMs | the owner files it; the row carries the artifact id |
| noticing stalled or dead-owner packages | silence and age alerts off `updated_ms` |
| re-briefing and restarting dead implementers, by memory | the owner sees items and children on the package board and restarts |
| remembering which caps each door/seat can take | `caps_json` per package, enforced at child spawn |

## Data and migration

New: `package`, `package_transition`, the package-keyed `seat_todo` rows (no schema — the table is
keyed by a free-text seat), and one additive `needs` word on `TodoEntry` (wire bump + corpus, TUI
marker → `letibot-tui` in the check and 80/200 shots, per the standing rules). No change to
`owner`, `holding`, `session`, `review_queue`, `merge_queue` — the joins are `package.id =
owner.id`, `package.branch = merge_queue.branch`, `package.review_id = review_queue.id`. Add a
`package_id` column to the queue tables only when a query needs one; branch is a sufficient join
for v1.

Backfill, in one additive schema arm:

1. every `owner(kind=package)` not yet `settled` gets a `package` row; state inferred — branch on
   origin → `pushed`; a check verdict findable → `checked`; a `merge_queue` row → `stacked`;
   `landed_sha` set → `landed`; else `briefed`/`working` by whether the session ever committed.
   Inferred rows say `inferred` in their first transition's `why`, so nothing pretends to evidence
   it does not have.
2. coordinator `seat_todo` rows waiting on `child` where the child is a package session are
   rewritten to the `package` wait (one sweep; both wait kinds keep working, new rows prefer
   `package`).
3. settled owners are not backfilled; a view reads the old rows for history.

Coexistence: every existing path keeps working untouched — the queue lands branches whether or not
a package row exists; the precondition only bites once a package row names the branch. The
coordinator can adopt packages one at a time; a packageless branch is gated exactly as it is today.

## The first slice

**Slice 1 — the row, the wait, the view.** The `package` table and journal, backfilled from the
27 live package owners; the `package` wait on boards; state and `next` projected onto the TUI todos
pane, head-api and the attention list; transitions recorded (not yet enforced) by the queue's own
moves (enqueue, verdict, landing) and by a minimal `package` tool with three verbs the coordinator
can call today: `status`, `advance` (with the daemon's proof check), `block`. The coordinator
remains the interim owner — no new agent role in this slice.

Why this slice: it deletes the markdown tracking file, the re-ask storm, and the "what is READY"
question — the three hand-jobs that repeat hourly — and it lays the join keys every later slice
hangs on, with zero behaviour change for anything that has no package row. The `check` door
(already pushed) drops its counts into `check_json` as a two-line follow-on once it lands.

Later slices, in order: **2** the owner agent (manager brief, package board items, child caps,
restart-on-death, check door + record as the owner's move); **3** the queue precondition and the
stack candidate view, coordinator lands by stack instead of by list; **4** deploy recording and
per-box verification, closing the ladder; **5** the Projects-hub card and attention rows beyond the
list. Slices 2–4 each remove a named hand-job from the table above; none of them can start before 1
exists.

## Open questions

- Stack identity: the coordinator's stack pick is today a decision in prose. v1 keeps it there
  (`next` on a coordinator row); a real stack object is deferred until the queue's batched landings
  need one.
- Multiple packages on one branch (`deslop-2026-12-28b` is 39 commits touching everything, landed
  last by itself): the model holds it as one package with many items; the reverse (two packages,
  one branch) stays unsupported — one branch per package is what makes the evidence join work.
- Reviewer identity for the small fix package where the coordinator reviews directly: allowed, and
  journalled as `by = coordinator`, so the row never claims a reviewer that did not review.
