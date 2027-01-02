# knative-pr-loop: the Knative first look as one workflow with a real DAG

Status: built 2027-01-02, branch-only. The module is `plugins/workflows/knative-pr-loop`, its scripts
are `plugins/workflows/knative-pr-loop/bin/`, and its contract is `crates/letibot/tests/workflow_knative.rs`.
Nothing here is wired into `~/.config/letibot/projects.toml` yet: §8 is the entry that replaces the
two live ones, and swapping it is the operator's act.

The decision it implements: the Knative review chain — `knative/review-intake` firing
`knative/review-firstlook` out of a pending file — becomes one wasm workflow with a real DAG, where
every node that touches a pull request's tree runs in an untrusted VM with the cluster kernel, and
every node leaves JSON evidence for a shared run page. Operator confirmed it on 2027-01-02.

## The answer, short

- One wasm workflow, one run per schedule tick: intake, then per item a chain of nodes, then a draft
  first look in the operator's voice, then one row in front of the operator.
- Nothing of a pull request runs on lab2x1. `bin/vm.sh` is the only place the firecode flags are
  written, and they are `--untrusted --net --kernel k8s`; `bin/guest.sh` refuses a guest that was not
  started that way, before it reads a line of the tree.
- Every node writes structured evidence — status, commands with exit codes and timings, log paths,
  and the facts a reviewer needs (`untrusted`, `kernel_requested`, `kernel_release`) — into
  `<out>/<run id>/<node>.json` and into the run's result.
- The loop never writes to GitHub. Not a comment, not a review, not a label. It writes a draft file
  and puts one row on a board.
- `--plan` prints the DAG from the definition and asks for nothing, so a person can see what a run
  would do before it has a VM.

## What it replaces, and why the shape changed

| Today | Where | What the workflow does instead |
|---|---|---|
| `knative/review-intake`, every 2h, a shell script writing `review-intake.pending` | `~/letibot-build/bin/review-intake.sh`, `[project.knative.schedule.review-intake]` | Node 1 (`intake`), the same reads, with the state as a TSV that carries `pending` and `done` so a run that dies mid-chain is retried instead of lost. |
| `knative/review-firstlook`, fired off that file, one long prompt | `[project.knative.schedule.review-firstlook]` | The eleven-node chain per pull request. The prompt's rules are now either a node's argument, a schema the answer is checked against, or a refusal. |
| `act` and the cluster loop, run by hand and written up in `docs-local/full-loop-1.md` | eventing-rabbitmq | The `act`, `e2e` and `proof` nodes, in the guest, with the same pinned versions and the same command list. |
| "act: NOT run", a sentence in a review | `~/letibot-build/reviews/knative-eventing-rabbitmq-1807.md` | A node with `status: "skipped"` and a `why`, in evidence the page draws. |

One schedule entry, one run, one journal: `letibot workflow watch RUN` shows where the nodes stand and
the evidence folder shows what each one ran. The old chain had two entries, a file between them, and
no way to say what it had not done.

## The DAG

The table in `NODES` (`src/lib.rs`) is the only place the shape is written. `--plan` prints it; the
run walks it. `<repo>#<n>` is the item's tag — `eventing-rabbitmq#1807`.

| # | Node | Kind | After | What it is |
|---|---|---|---|---|
| 1 | `intake` | command | — | the open pull requests and issues, diffed against the heads already seen |
| 2 | `vm up <tag>` | command | 1 | make the worktree from the base branch and start this PR's own untrusted VM |
| 3 | `checkout <tag>` | command | 2 | `git fetch pull/N/head` and check it out, inside the guest |
| 4 | `unit <tag>` | command | 3 | `go build`, `go vet`, `go test -race` |
| 5 | `act <tag>` | command | 4 | the repository's own actions under `act`, and which jobs `act` cannot run |
| 6 | `files <tag>` | command | 3 | the changed files, read from GitHub with no write verb |
| 7 | `proof plan <tag>` | session | 5, 6 | does the diff change observable behaviour, and the script that would show it |
| 8 | `e2e <tag>` | command | 7 | kind, Eventing, the operator, this PR's broker, one event delivered |
| 9 | `proof <tag>` | command | 8 | run the plan's script against the cluster that is up |
| 10 | `vm down <tag>` | command | 9 | stop the VM, whatever the nodes above it said |
| 11 | `draft <tag>` | session | 10 | the first look, in the operator's voice, from the evidence on disk |
| 12 | `check draft <tag>` | command | 11 | the draft file exists, its size and its hash |
| 13 | `decision <tag>` | session | 12 | one row for the operator: post it, hold it, or ask the author |
| 14 | `mark <tag>` | command | 13 | write the head back as reviewed |

An issue takes the short chain: `draft`, `check draft`, `decision`, `mark`, hanging off `intake`. No
VM, no build, no cluster: an issue has no tree to run.

Two things about the order are load-bearing rather than stylistic:

- `vm down` follows the last node that could use the cluster, and it runs whether the build was red
  or green. It is decided on the `booted` fact the `vm up` node reports — whether that node reached
  `firecode up` — and not on the node's status: a guest that refused the marker check is a VM that
  exists and must be stopped, while a node that died in the worktree clone booted nothing.
- `draft` runs even when the whole tree side was skipped. The chain did this before it had a VM at
  all — the 1807 review says "act: NOT run" — and a first look written from the diff and CI, saying
  what did not run, is worth more than no look. What it may not do is *imply* it ran: the brief
  carries the `failed node:` lines and the skipped list, and the draft names them.

A node that ran and found the build red (`status: "fail"`) does not stop the chain and does not fail
the run. A node that could not run at all (`failed`) or that was refused on the isolation rule
(`refused`) stops the tree side and keeps the head from being marked reviewed.

## Where a pull request's code runs

`cc@letibot`, firecode #13986: a plain firecode VM on this box holds agent logins and reaches the
LAN, so a repository's code must never run in one. The loop's whole tree side is built on that:

```text
firecode up   --untrusted --net --kernel k8s --mem 16384 --vcpu 8 --project <worktree>
firecode exec --untrusted --net --project <worktree> [--add-dir <dir>] -- bash bin/guest.sh <stage> ...
firecode down --project <worktree>
```

- `--untrusted`: no config drive, no credentials, no host env, no relays, nothing copied out.
- `--net`: egress only — the module proxy, the kind images, the operator manifests.
- `--kernel k8s`: firecode main `52ad380`. The kernel with the netfilter modules kube-proxy needs,
  which is what replaced the hand-written DNAT workaround (`service-proxy.sh`, `proxy-loop.sh`) the
  first hand run needed. It is a constant of this workflow and **not a flag**: `--kernel` is not one
  of its arguments, and passing `--kernel stock` is refused as "not a word of this workflow". A run
  that could choose another kernel would only fail more quietly, with kube-proxy in
  CrashLoopBackOff and a review that says nothing about it.
- `--no-jail` does not appear in this package and must not.
- The host side touches the base branch only. `vm up` clones `--branch main` and never fetches a
  `pull/*` ref on the host; the fetch happens inside the guest (`checkout`).
- `--checkout` is **the loop's own folder** (`~/Projects/knative/pr/loop`), never a folder a person
  works in. `vm up` asks git whether a path already holds a tree
  (`git -C <path> rev-parse --git-dir`) instead of testing `-d <path>/.git`: a linked worktree keeps
  its `.git` as a `gitdir:` file, which the filesystem test reads as "no repo", so it cloned into a
  directory that exists and git answered 128. Both PR chains died that way on the 2027-01-02 tick.
  A path that exists, is not empty and is not a repository is refused with that as its `why`: the loop
  clones where it lives, it does not clear somebody's directory. A worktree of a person's own cannot
  be driven from here either, because `git checkout main` fails when main is checked out in another
  tree, so sharing a folder would fail for a reason that has nothing to do with the pull request.
- The draft and decision nodes get the **evidence and nothing else**. The checkout's path is masked to
  `<checkout>` in the node lines a brief carries, and the brief says not to read, list or search a
  tree of the pull request. On the first tick a draft node read a path out of the `vm up` evidence,
  opened the worktree that was still sitting there and wrote "re-read this run against the checkout
  at ..." into the review. A path in evidence is a record of what ran somewhere else, not a place to
  open.
- `--untrusted` copies nothing out, so nothing is copied out. The scripts print one `LOOP_JSON` event
  line per step on stdout and their human log to stderr; `vm.sh` keeps the stderr in a host file and
  assembles the envelope. `Ran::text()` errors on a truncated stdout, so a node that floods is
  reported as one that did not answer, not as one that passed.
- Each node's evidence records `untrusted`, `kernel_requested` (what was asked for) and
  `kernel_release` (`uname -r`, what the machine says it is). The `vm up` node also records `booted`:
  whether it reached `firecode up`, which is what the next node's teardown is decided on.

`guest.sh` re-checks the marker itself, before any stage: it reads `/opt/firecode/run/env`
(`FIRECODE_RUN_ENV` names it where there is no such path) and refuses unless it says
`FIRECODE_UNTRUSTED=1`. That is the same check `act-ci.sh` in the knative layer makes, and it is the
reason a wrong `vm.sh` cannot quietly run a repository's code on the host.

## The evidence

Every node answers with one JSON object; every command node also writes it to
`<out>/<run id>/<slug>.json`, where the slug is the node key lowercased with spaces and `#` turned
into `-` (`unit-eventing-rabbitmq-1807.json`). The `node` field inside the file is the human key and
not the slug: a script names its file from `--node <slug>` and writes the label handed with
`--node-label <key>`, so one node is one string on the run page and one name in the folder.

```json
{
  "schema": 1,
  "node": "unit eventing-rabbitmq#1807",
  "kind": "command",
  "stage": "unit",
  "status": "pass",
  "untrusted": true,
  "kernel_requested": "k8s",
  "kernel_release": "6.18.0",
  "go": "go1.26.5 linux/amd64",
  "vm": { "project": "/home/dead/Projects/knative/pr/eventing-rabbitmq-1807", "vcpu": 8, "mem_mb": 16384, "net": true },
  "commands": [{ "argv": "go build ./...", "exit": 0, "elapsed_ms": 52450 }],
  "skipped": [{ "name": "style", "why": "reviewdog needs a token the guest does not have" }],
  "facts": { "delivered": true, "broker_url": "http://broker-ingress..." },
  "notes": ["the cluster was already up; reusing it"],
  "log_paths": ["/home/dead/letibot-build/reviews/loop/<run>/unit-....firecode.log"],
  "started_ms": 1767369600000,
  "elapsed_ms": 52450,
  "exit": 0,
  "why": ""
}
```

`status` is one of `pass`, `fail`, `skipped`, `refused`, `missing`, `failed`. The last three are
different things and the run page should draw them differently:

- `fail` — it ran and found something wrong. That is the review's content.
- `skipped` — it was not run, and says why (`--no-act`, `act` cannot run that job, no `ko` in the guest).
- `refused` — the isolation rule stopped it. Nothing after it in the tree ran.
- `missing` — a file the loop asked for is not there (a draft the session claimed and did not write).
- `failed` — the step could not run or answered the wrong shape, with the host's own words in `why`.

The run's result is one document: `intake` (new, updated, items), `items[]` with each item's `nodes`,
`skipped`, `verdict`, `draft` path and `decision`, `notes`, and `posted_to_github: false`. The run
page reads either the result or the per-node files; they are the same contract, and the fields the
host knows (`exit`, `elapsed_ms`) are merged into the script's own JSON rather than replacing it.

Four rules the evidence exists to hold, each with a test:

- a draft is a file, not a claim. `check draft` reads the path the loop asked for and reports bytes
  and sha256; `item.draft` is only set when the session passed *and* the check passed.
- a draft never lands on top of the last one's text. The file is
  `<review-dir>/<prefix>-<repo>-<number>.<run id>.md`, and `check draft` moves a
  `<prefix>-<repo>-<number>.latest.md` symlink onto it when, and only when, the check passed. The
  drafts folder is not versioned, so an overwrite is a loss: on the first tick a second chain wrote
  over the operator's own first look of #1807 and the earlier text is gone. A person and a run page
  read `.latest.md`; the per-run files are what makes "what did the loop say at 20:04" answerable.
- a session that answers `posted: true` is refused where it stands. The loop never posts.
- a head is written back as reviewed (`mark`) only when no node was `refused` or `failed` and the
  draft was checked. A red build is not a reason to look at the same head again in two hours; a VM
  that would not run untrusted is.

## Node 13 is a session, and what changes when a `decision` wait lands

The store's board waits are `row`, `child`, `job`, `pid`, `monitor`, `room`, `operator`, `external`,
`todo`, `queue`, `ask` (`crates/tokencore/src/store.rs`). There is no `decision` kind, and a wasm
guest has no board door at all: it asks for `command` and `session` steps and nothing else. So the
node that asks the operator is a session: it puts one row on its own board with an `operator` wait
and three options (post the draft, hold it, ask the author for tests), waits, and answers with what
the row said. `decision.asked`, `decision.row`, `decision.question` and `decision.reply` are what the
run records, and `decision.session` names the session so the row can be opened.

When a `decision` wait kind lands in the store, and the workflow host grows a step for it, node 13
becomes that step and the session disappears: no model call, no seat, no deadline held open by a
conversation that is only waiting. What must not change is what the run records — the same four
fields — so the run page and `mark`'s rule are unaffected. The `DECISION_S` bound (4h) goes with it:
a wait in the store does not need a session kept alive for the operator's clock.

## The state file

`--state` is one TSV, and it is the loop's only memory:

```text
knative-extensions/eventing-rabbitmq#1807	26c7325fe0e0	done
knative-extensions/eventing-rabbitmq#1814	8ec76e790000	pending
```

- `intake` reports an item when its line is missing (new), its sha differs (updated), or its status
  is not `done` (unfinished). It rewrites the file with every open item as `pending`, plus the lines
  of items that are no longer open and never finished.
- `mark` sets a line to `done`, and only runs when the chain actually completed.
- Both writes take `flock` on `<state>.lock`. The loop walks up to `--max` items at once, so several
  chains reach `mark` in the same moment, and `mark` is a read-modify-write of the whole file: without
  the lock, sixteen marks at once left as few as eight lines, and the item whose line was lost is
  reviewed again two hours later with nothing said about it. `flock` is released when the writer dies,
  so there is no stale lock to clear. (A `mkdir` lock was tried first and admits two waiters in the
  same millisecond on this box — measured, not assumed.)
- One line per key, and one item per key per scan. GitHub's `/issues` endpoint answers with pull
  requests as well (every PR is an issue there, and the key that says so is `pull_request`, not
  `pull`), so a loop that reads `/pulls` and `/issues` sees the same number twice, once with a head
  and once without. `intake` filters on `pull_request`, and keeps the first sighting of a key in a
  scan; `keep_one` replaces a key's line rather than adding one. Without both, a tick reports more
  items than the repository has (7 where eventing-rabbitmq had 5), the dupe's chain writes over the
  real chain's draft, and `mark`, which removes every line matching the key before writing one
  `done`, marks a pull request reviewed because an issue was.
- One run at a time per state file. `intake` reads the file before the chains run and rewrites it
  afterwards, so a second run over the same `--state` at the same time could drop the first one's
  marks. One schedule entry per state file and `missed = "skip"` is what holds that; if a second
  repository wants the same file, give it its own.
- So a run that dies between `intake` and `mark` loses nothing: the head is still `pending`, and the
  next tick picks it up. A closed pull request nobody reviewed stays on the list until somebody does.
- `--all` reports every open item regardless of state, which is what a first run wants.

## The one schedule entry

This replaces `[project.knative.schedule.review-intake]` and
`[project.knative.schedule.review-firstlook]` in `~/.config/letibot/projects.toml`. Both go; one
comes in.

```toml
# The Knative first look, end to end: intake, an untrusted kernel-k8s VM per pull request, a draft in
# the operator's voice, and one row for the operator to decide. `docs/design/knative-pr-loop.md`.
[project.knative.schedule.review-loop]
when = "cron 0 */2 * * *"
missed = "skip"
deadline = "6h"
owner = "cc@letibot"
run = { command = ["/home/dead/.local/bin/letibot", "workflow", "run", "knative-pr-loop", "--repo", "knative-extensions/eventing-rabbitmq", "--bin", "/home/dead/letibot-build/workflows/knative-pr-loop/bin", "--state", "/home/dead/.local/state/letibot/knative-pr-loop/seen.tsv", "--out", "/home/dead/letibot-build/reviews/loop", "--review-dir", "/home/dead/letibot-build/reviews", "--checkout", "/home/dead/Projects/knative/pr/loop", "--max", "2", "--model", "mia"], box = ["lab2x1"] }
```

- `box = ["lab2x1"]` is a key **of the `run` table**, not of the schedule row. The scheduler accepts
  `when`, `run`, `verify`, `missed`, `overlap`, `deadline` and `owner` and refuses a row for anything
  else — a first version of this entry that put `box` at the row level was refused with
  `unknown field 'box'` and simply never armed, which is the one failure mode `schedule ls` shows and
  a parse check does not. The workflow starts its own firecode VMs, so it runs on the box, not in a
  VM: `vm` is not a field at all.
- `--model mia`, and `mia` is in the grant's `session` list. A loop that fires every two hours runs
  through the weekday peak, where the cloud doors are rationed or off-limits, and the drafts do not
  need them; `glm-coding` also carries a weekly limit. `--model` has to be a door the grant names, so
  the grant had to gain `mia` for the entry to be able to ask.
- `deadline = "6h"` bounds the whole run. The `decision` node waits up to 4h for an answer; a tick
  that runs over 6h is stopped with its journal intact and `letibot workflow resume RUN` takes it up.
- `missed = "skip"`: a box that was asleep does not need three back-to-back cluster loops.
- To watch a second repository, add a second entry with a second `--repo` and its own `--state`, or
  pass `--repo` twice and give them one state file (it keys on `owner/repo#N`).

### Swapping the live schedule

The two rows the loop replaces (`review-intake`, `review-firstlook`) are the tail of
`~/.config/letibot/projects.toml`. The swap is: back it up first, replace those rows with the entry
above, and prove the new file differs from the backup only there:

```sh
cd ~/.config/letibot
cp -a projects.toml "projects.toml.bak-pre-review-loop-$(date +%Y%m%d-%H%M%S)"
# edit: the two rows out, the entry above in
python3 -c "import tomllib;d=tomllib.load(open('projects.toml','rb'));\
print(sorted(d['project']['knative']['schedule']))"      # must print ['review-loop']
diff "projects.toml.bak-pre-review-loop-"* projects.toml  # must touch the knative rows and nothing else
```

The diff is the step that matters. `projects.toml` holds every project's schedule, and a candidate
built from a copy taken hours earlier will silently drop whatever the operator changed since — it did
here, and only the backup-to-new diff showed it. There is no reload verb: the scheduler reads the
file, so `letibot schedule ls` is both the check and the answer — it lists `knative/review-loop` with
its next fire, and prints `refused: schedule …` for a row it could not parse.

Before the entry is armed, once on lab2x1:

```sh
# 0. the launcher to name: ~/.local/bin/letibot. deploy.sh rsyncs `scripts/letibot` into
#    ~/.local/bin (its own comment: "`letibot` is the launcher the `dep` above has just written
#    into ~/.local/bin"), and that one has the `workflow` arm and forwards to letibot-multi.
#    Do NOT put ~/bin/letibot in the entry: it is a symlink to the live checkout's scripts/letibot,
#    which sits on whatever branch the operator has checked out and had no `workflow` arm at all.
# 1. the module, beside its manifest, under the name `run` looks for
~/letibot-build/bin/deploy.sh workflows <worktree>          # builds on the build box, rsyncs the .wasm
letibot workflow install ~/letibot-build/wasm/knative-pr-loop
# 2. the scripts the grant's `bash` steps run. deploy.sh carries the module and its manifest only,
#    so this is the one step it does not do.
install -d -m 755 ~/letibot-build/workflows/knative-pr-loop
cp -a plugins/workflows/knative-pr-loop/bin ~/letibot-build/workflows/knative-pr-loop/bin
# 3. the state file's folder, and one dry run to see the DAG
mkdir -p ~/.local/state/letibot/knative-pr-loop
letibot workflow run knative-pr-loop --plan --repo knative-extensions/eventing-rabbitmq \
  --bin ~/letibot-build/workflows/knative-pr-loop/bin \
  --state ~/.local/state/letibot/knative-pr-loop/seen.tsv \
  --out ~/letibot-build/reviews/loop --review-dir ~/letibot-build/reviews \
  --checkout ~/Projects/knative/pr/loop
```

The guest's `e2e` stage wants `kind`, `ko`, `kubectl` and `docker` in the guest. The knative layer
(`firecode layer inherit ~/Projects/knative/eventing-rabbitmq`) carries Go; the cluster tools are
what the hand run installed by hand. A stage that finds one missing reports
`status: "skipped"` with the reason rather than installing it silently — the follow-up is to put them
in the layer so the e2e node has them the way it has `go`.

### The first live tick, 2027-01-02 20:00

The entry was armed for one hour before it was paused again. Run `wf-knative-pr-loop-1798916403958`,
26 steps, and what it found:

- intake reported 7 items where the repository had 5 (2 pull requests, 3 issues), because `/issues`
  answers with pull requests too. The dupe's chain wrote over the operator's own first look of #1807,
  and `~/letibot-build/reviews` is not versioned, so that text is gone. Fixed: the `pull_request`
  filter, one item per key per scan, per-run draft names, and a `.latest.md` pointer that only a pass
  moves.
- both `vm up` nodes died at exit 128 on the operator's hand-made worktrees: `-d .git` on a linked
  worktree is false. Fixed: `rev-parse --git-dir`, a refusal instead of a clone into a directory the
  loop does not own, and a `--checkout` folder of the loop's own.
- one draft node read a pull request's worktree on the host, because a path in the `vm up` evidence
  was still sitting there. Fixed: the path is masked in the briefs and the rule is said out loud.
- what held: no VM booted (`booted: false` on both), so no PR code was fetched or run anywhere; no
  GitHub write of any kind, in any of the 26 steps' `commands`; and every item stayed `pending` in the
  state file, so pausing the entry lost nothing.

## What judges it, and from where

Two halves, and neither of them needs the cluster.

- `crates/letibot/tests/workflow_knative.rs` builds the guest and drives it against a fake `gh` and a
  fake firecode runner: the shape `--plan` prints, the untrusted argv on every node that touches a
  pull request's tree, the refusal of a guest that is not untrusted, an answer of the wrong shape, a
  red build that is review input rather than a failed run, a draft that was never written, and an
  unchanged head that costs nothing. Eleven tests, and they are what the merge gate runs.
- `tests/knative-pr-loop.sh` runs the four scripts themselves, with no VM, no `gh` and no cargo: the
  guest's refusal of both a missing marker and a marker that says `FIRECODE_UNTRUSTED=0`, that `vm.sh`
  is the only writer of the firecode argv and that every `up` and `exec` it writes carries
  `--untrusted` and never `--no-jail`, the draft check's three statuses with the hash and the human
  node key it reports, the state file's line format and the fact that a second `mark` replaces rather
  than appends, and that the table above names every node `NODES` defines. Thirty-two checks, run from
  `SUITES` in `crates/tools/tests/shell_suites.rs`.
- `scripts/check-fmt.sh` shfmt-checks a workflow plugin's `bin/` beside `scripts/`, so this loop's
  bash is held to the same rule as the launchers, and shellcheck says nothing about any of the five.

## What this loop does not do

- It does not post to GitHub, and its grant is `bash` and `gh` where the only `gh` calls are `api`
  reads and `pr diff --name-only`. A post is the operator's, off a draft.
- It does not merge, enqueue or approve anything. The merge queue is a different door.
- It does not run PR code on a host or in a trusted VM, and it does not fetch a `pull/*` ref on the
  host. `guest.sh` refuses, and the tests assert the refusal.
- It does not choose its kernel. `--kernel k8s` or nothing.
- It does not re-ask a session that answered the wrong shape. The node says `failed` with the host's
  words and the run moves on to the decision, because the operator is the one who decides what to do
  about a broken node.

## Known limits, said plainly

| Limit | Where | What it costs |
|---|---|---|
| `plugins/**/bin/*.sh` is `bash -n`-checked only | `scripts/check-fmt.sh` shfmt-checks `scripts/*.sh` and nothing else, and lab2x1 has no `shfmt` or `shellcheck` on PATH | Four hundred lines of shell with no style gate. Either install shfmt on the box or add a `SUITES` entry in `crates/tools/tests/shell_suites.rs` for a `tests/knative-pr-loop.sh`; the second edits an existing test file, which is cc@letibot's call. |
| `deploy.sh` installs the module and manifest, not the scripts | `~/letibot-build/bin/deploy.sh`, `workflow_build` | One manual `cp -a` per deploy, until deploy grows a step for a workflow's `bin/`. |
| The launcher installed on lab2x1 has no `workflow` arm | `~/bin/letibot` → `~/Projects/letibot/letibot/scripts/letibot`, measured 2027-01-03 | `letibot workflow run` is refused there today, so the cron entry needs a release-build and install of letibot on the box before it can fire — not only the module. |
| The `after` edges of `--plan` are the maximal chain; a run that skips `proof` records `vm down` after `e2e` | `src/lib.rs`, `review()` | The board's shape varies with what ran. That is honest, but it means the plan and the board are not identical documents. |
| `e2e` reuses a cluster that is already up, per project directory | `bin/guest.sh` | A second run over the same worktree is fast, and is testing a cluster that a previous run configured. `vm down` stops the VM, which takes the cluster with it. |
| The e2e manifests, versions and the event type are pinned in `guest.sh` from the 2027-01-02 hand run | `bin/guest.sh`, `KIND_NODE_IMAGE` and friends | A pin that drifts from the repository's own `go.mod` shows as a red e2e, not as a silent lie. The pins move with the tree, not with the loop. |
| One `--out` folder per run, no pruning | `--out` | Reviews and logs accumulate. A cron `find -mtime +30 -delete` over `~/letibot-build/reviews/loop` is the whole answer, and belongs to whoever arms the entry. |
