# Multi-repo packages: one task root over an org folder

Status: design, 2026-12-27. Nothing here is built. Code comes after slice 1 of
`~/letibot-build/design/project-pr-flow.md` (package from chat) and after gc-ownership-proof
(gitdir and inode records); both were still at `82de940dc` with no commits when this was read.
Code facts are from letibot `82de940dc`; Orca `61f2017` (`task-folder/`, read only); the knative
checkouts on lab2x1 (`~/Projects/knative`, read only). The Go behaviour under "How two checkouts
build together" was measured on synthetic modules in this session's scratch (appendix A), never in
a checkout.

## The ask

Operator, 2026-12-27: "interesting on multi repo tasks - precisely why i have org-wide folders in
~/projects", "say sometimes knative task needs work across knative repos", and later "sometimes a
fix to a dependency".

Two shapes, one mechanism:

- **Org members.** `~/Projects/knative` holds `eventing` (the API and library) and
  `eventing-rabbitmq` (a consumer: some two dozen packages of `knative.dev/eventing`, with
  `pkg/apis/eventing/v1` alone in 69 files, and `test/rekt/resources/...` in its e2e tests). A change
  to an eventing API needs the consumer changed and tested against it in the same task, before
  either goes upstream.
- **A dependency outside the org.** A bug in `github.com/rabbitmq/amqp091-go` or a k8s library. The
  fix belongs upstream first; our repos get a bump after it is merged or released.

A **package** stops being "a worktree of one repository" and becomes **a task root with 1..N member
checkouts, all on one branch name**. With one member it is exactly today's package.

## What is true today

| Fact | Evidence |
|---|---|
| The org folder mixes checkouts, read-only review clones and plain folders | `~/Projects/knative/{eventing,eventing-rabbitmq}` are checkouts of `knative/eventing` and `knative-extensions/eventing-rabbitmq`; `pr/eventing-rabbitmq-{1807,1814}` are clones on `pr-N` branches; `firecode/` holds `act-ci.sh` and the layer's Dockerfile. Registry: `~/.config/letibot/projects.toml:52`, `folders = { lab2x1 = "~/Projects/knative" }`. |
| The consumer pins the library to a commit | `eventing-rabbitmq/go.mod:23`: `knative.dev/eventing v0.51.1-0.20261221180207-9584c92b531d`. That sha is eventing `main` here (`9584c92b5`). No `replace` in either `go.mod`. |
| Both repositories vendor | `eventing/vendor` and `eventing-rabbitmq/vendor`, 93 M each; `vendor/modules.txt` 1574 lines. `hack/update-deps.sh` runs `go mod vendor` whenever `vendor/` exists (`vendor/knative.dev/hack/library.sh:856-866`). CI builds with `-mod=vendor`, the go default when `vendor/` is committed. |
| Upstream moves the pin by bots | All 12 newest commits touching `eventing-rabbitmq/go.mod` are "upgrade to latest dependencies" by Knative Automation (#1797 to #1829); `third_party/eventing-latest/*.yaml` move by "Update eventing nightly" (#1823, 1825, 1826, 1830). The e2e installs eventing from those YAMLs (`Makefile:341-343`). |
| knative's own tooling already knows `go.work` | `library.sh:777-802`: `go_update_deps` truncates and removes `go.work.sum`; `:859-863`: `go work vendor` when a `go.work` exists. |
| A package is one worktree of one repository | `package_worktree` (`crates/bridge/src/tools.rs:933-990`) cuts `<gc root>/<box>/<owner>/wt/<package>` on `pk/<sid8>/<package>` (`crates/tools/src/lifecycle/worktree.rs:29,137-202`). The owner row has one `repo` (`crates/tokencore/src/store/owners.rs:297`), and so has `owner.json` (`crates/tools/src/lifecycle.rs:115-126`). |
| The GC proves a worktree against that one repo, and finds worktrees one level down | `worktree_found` reads `owner.repo` for the proof (`lifecycle.rs:836-840`); `under()` lists `wt/*` with a `.git` (`worktree.rs:264-275`). A second member is a worktree of another repository: unproved against `owner.repo`, so kept for ever. |
| "A folder that is one project of several" exists in the queue, by inference | `repos_of_workspace` keeps children whose `origin` remotes share host and owner (`crates/harnessd/src/mergequeue/git.rs:164-205`). `~/Projects/knative` fails it: `knative` and `knative-extensions` are two owners. Queue verbs already take a `repository` (`mergequeue/verbs.rs:80-94`, `desk.rs:25-75`); rows carry `repository` and `owner` (`crates/tokencore/src/store/queues.rs:447-470`). |
| A VM holds one repository | `vm_copy_source` (`crates/harnessd/src/config.rs:2254-2259`); a VM child of a several-repo session is refused, "a VM holds one repository" (`crates/harnessd/src/harness/open.rs:34-75`); `own_git` gives the copy's root its own repository and nothing below it (`crates/tools/src/firecode.rs:2603-2611`, called at `:782`); only `$CARGO_HOME` is bound into a guest (`:376-382`). |
| A seat's git grants come from the workspace's own `.git` | `worktree_git_grants` (`crates/tools/src/exec/seat.rs:229-244`), `main_checkout_grant` (`crates/harnessd/src/perimeter.rs:91-99`), landing trees per `repos_of_workspace` (`harness/open.rs:6605-6616`). A task root has no `.git`: none of the three finds a member. |
| A clone's project is its origin's; a folder without `.git` is its own auto-project | `clone_origin` reads `<ws>/.git` (`crates/bridge/src/head_api/projects.rs:158-163`), `of_place` (`:337-367`). A task root would show as an auto-project named after the package. |
| Orca's task folder | One root, one `branchName`, member checkouts with `gitdirPath`, `gitMarkerInode` (`dev:ino`, inode only compared), `gitMarkerIdentityOrigin: 'creation'`, `branchCreatedByOrca` (`src/shared/project/task-folder/task-folder-types.ts:35-68`). The layout mirrors the members' deepest common ancestor, else flat unique names (`task-folder-layout-plan.ts:123-181`). An anchor checkout plus companions, and a failure takes the anchor down too (`src/main/workspaces/creation/worktree-create-task-folder.ts:22-51`). |

## How two checkouts build together (Go, measured)

The operator's phrase for it is a `replace` to `../eventing`. There is a better mechanism, and the
difference decides the publish step.

```mermaid
flowchart LR
    subgraph task[task root: the session's cwd]
        gow[go.work]
        ev[eventing/]
        rb[eventing-rabbitmq/ with its committed vendor/]
    end
    gow -->|use| ev
    gow -->|use| rb
    rb -->|packages resolve to| ev
```

Three ways to make `eventing-rabbitmq` build against the sibling `eventing`, each run on two tiny
modules in scratch with go 1.27.1 (appendix A):

| Mechanism | Builds against the sibling | Touches tracked files | Offline |
|---|---|---|---|
| `go.work` at the task root, `use ./eventing ./eventing-rabbitmq` | yes; the member's own `vendor/` is ignored in workspace mode | **none**: no `go.mod`, no `go.sum`, no `go.work.sum` | needs the module cache or a proxy once (below) |
| `go.work` with `replace knative.dev/eventing => ./eventing` | yes | none | same |
| `go.mod` `replace knative.dev/eventing => ../eventing` | **refused** until `go mod vendor` ("inconsistent vendoring"), then yes | `go.mod`, `vendor/modules.txt`, `vendor/knative.dev/eventing/**` | yes, vendored |

Two facts a reader will not guess:

1. **Workspace mode substitutes packages, not the module graph.** The import resolves to the
   sibling's directory, but loading the consumer's other dependencies still reads the *required*
   version's `go.mod` (`knative.dev/eventing@v0.51.1-....mod`) from the module cache or the proxy.
   With `GOPROXY=off` and an empty cache the build fails on that lookup. The firecode layer
   `knative-go:1.26.5` ships the toolchain and `act` only (`firecode/knative-go.Dockerfile`), and its
   profile says "vendor/ is picked up by go itself": the offline story was vendor. In workspace mode
   that story needs a cache. Measured: `GOPROXY=file:///build/go-mod/cache/download` (this box's
   `GOMODCACHE`, as a file proxy) served the lookup with no network.
2. **A fork with a renamed module path needs `replace`, not `use`.** `use ./fork` whose `go.mod` says
   `example.com/fork/lib` does not satisfy an import of `example.com/lib`; `replace example.com/lib
   => ./fork` in `go.work` does. A fork that kept its module path (the common case) needs only `use`.

`go work vendor` (Go 1.22+) writes one `vendor/` at the task root: third-party dependencies vendored,
workspace members listed under `## workspace` and not copied. With it the task root builds with
`GOPROXY=off`. It is optional: the root `vendor/` is outside every repository and weighs what the
members' vendor dirs weigh.

**Decision.** The link is a `go.work` at the task root, written by letibot from the members'
`go.mod` files. It lives outside every repository, so it cannot be committed; no tracked file
changes, so there is nothing to remove before publishing. A session that edits `go.mod` to add a
`replace` is working against the task, and the publish step says so (see "Publishing").

Other ecosystems have the same untracked local override: Cargo `[patch.<registry>]` with paths in a
`.cargo/config.toml` at the task root; npm `file:` through overrides outside the package. They are a
later slice; the shape is the same.

## The model

### The registry names the members; nothing is inferred

```toml
[project.knative]
folders = { lab2x1 = "~/Projects/knative" }
prefer = ["lab2x1"]
repo = "eventing-rabbitmq"                  # slice 1: the default member of a chat
repos = ["eventing", "eventing-rabbitmq"]   # members, in dependency order: library first
publish = "card"                            # project-pr-flow slice 2

[project.knative.member.eventing]
upstream = "knative/eventing"
fork = "deadtrickster/eventing"             # absent until the first card creates it

[project.knative.deps]                      # dependency mirrors live outside the org folder
root = "~/.local/share/letibot/deps/knative"
```

- `repos` are paths under the project folder (`eventing`), one per member, in dependency order. A
  name that is not a checkout is a start error naming the path. The inference in
  `repos_of_workspace` (same origin owner) is not extended: it would not admit knative.
- `member.<name>` carries the two remotes a PR needs: `upstream` (the base) and `fork` (the push
  target under the operator's account). Read from the checkout's remotes when absent, as Orca keeps
  a fork's parent (`repo-fork-parent.ts:5-20`).
- A **dependency member** is declared when a task adds it ("add a dependency"), cloned into
  `deps.root` as a mirror, and recorded on the package, not on the project: the org folder stays the
  operator's.

### One task root, mirroring the org layout

```
<gc root>/<box>/<owner>/wt/<package>/        the task root: a plain directory, the session's cwd
├── go.work                                  written at start from the members' go.mod
├── eventing/                                worktree of ~/Projects/knative/eventing
├── eventing-rabbitmq/                       worktree of ~/Projects/knative/eventing-rabbitmq
├── _deps/rabbitmq--amqp091-go/              a dependency member: worktree of its mirror
└── firecode/                                a folder member, copied read-only (act-ci.sh)
```

- Members keep their **relative path under the project folder**, as Orca mirrors the deepest common
  ancestor. A hand-typed `replace => ../eventing` then works, and the tree reads like
  `~/Projects/knative`.
- Every member is on the **same branch name**, `pk/<sid8>/<package>`, in its own repository. One
  name across N ref namespaces does not collide, and the owner reads the same on every PR.
- Dependency members mount under `_deps/<owner>--<repo>` (sanitized and made unique, as Orca's
  `sanitizeSegment` and `allocateUniqueRelativePath`): flat, and never mistaken for an org repo.
- Folder members (`kind: folder`) are copied, read-only. `act-ci.sh` does `cd "$(git rev-parse
  --show-toplevel)"`, so from the task root it runs per member.
- With one member the task root is skipped: slice 1's single worktree stays, unchanged (Orca's
  `forceMultiRepoLayout=false` keeps the same fast path).

### The record and the proof, per member

THE ROW FIRST, as today, then the anchor, then the companions:

1. The owner row is written with `repo` = the first member's repository (so every reader of a
   one-repo row still works) and a new `members_json`: `{name, kind, rel, repo, branch, base_sha,
   base_from, upstream, fork, gitdir, git_marker_ino, branch_created}`.
2. The anchor (the registry's `repo` member) is cut and stamped as `make_from` does today
   (`worktree.rs:137-219`): the `letibot-owner` file in the worktree's own git directory, and
   `branch.<name>.letibot-owner` in **that member's** repository config.
3. Each companion in turn, each in its own repository. A member that fails takes down every member
   made before it and the branch it created (Orca's `rollBackMaterializedTaskFolder`), and the row
   is closed with why.
4. `gitdir` and `git_marker_ino` are what gc-ownership-proof records, per member: `git rev-parse
   --git-dir` and the `dev:ino` of `<task root>/<rel>/.git`, captured at creation. At teardown the
   inode is compared, the device is not (Orca: `st_dev` changes across reboots).

The proof stays outside the tree the agent works in. A manifest at the task root is a convenience
for the prompt, never an answer.

What reads it: `worktree_found` proves each member against **its** `repo` from `members_json`;
`under()` lists a `wt/<name>` without `.git` as a task root and descends one level; `is_package_worktree`
keeps matching a task root (it is a path-shape test, `worktree.rs:62-75`); `clone_origin` of a task
root answers the project folder recorded on the row, so the package sits under `knative` and in its
room, not under an auto-project named after the package.

### The session

- `workspace` is the task root; the cwd is the task root; `git` runs per member (`git -C
  eventing-rabbitmq ...`). Tools that are keyed by repository today already take the member: the
  queue verbs' `repository` (`verbs.rs:80-94`), the diff range, the format check.
- The session's context gets a **Members** list: path, branch, base, upstream and fork, in
  dependency order, and one line: "`go.work` links them; never edit `go.mod` to point at a sibling."
- Grants, per member: `worktree_git_grants(task root)` returns one read-write grant per member's
  common dir; `main_checkout_grant` one read-only per member's main checkout; landing trees per
  member. Without them a Tight-level child in the task root could not `git commit` in any member.
- A child that is to write one member gets a worktree of **that member** (today's single-repo
  package), named `worktree: eventing`. A child worktree of a task root is not a thing.

### The VM

- `vm_copy_source` is the task root when the workspace is one. The copy carries the members with
  their `.git` files, which name host paths; `own_git` then runs **per member** (`copy/<rel>`,
  source = that member's repository), so git in each guest member has a repository of its own.
  `vm_copy_for` accepts a task root for the session itself and still refuses a plain VM child of
  one: a child names its member.
- A copy-VM session's work comes home one bundle per member: the rescue bundle (`keep::guest_bundle`,
  `firecode.rs:1543-1599`) is read from each member in the copy, and the fallback copy-out names
  `<member>/.git-own` per member.
- Offline Go: bind the box's `GOMODCACHE` read-only into the guest (the `dep_sources` seam, today
  `$CARGO_HOME` only) and set `GOPROXY=file://<that dir>,https://proxy.golang.org`. Measured: a file
  proxy at a module cache's `cache/download` serves the lookups workspace mode needs. `go work
  vendor` at the task root is the fallback for a guest with no proxy.
- The spike for slice 2 checks one thing this read could not: that `own_git`'s alternates (the
  host's objects) resolve in the guest for a member as they do for a single-repo copy today.

## The queue with N branches: each alone, in order

Our merge queue lands our own repositories; knative lands by PR. Both get N branches with one name.

For our repositories, **N entries, one per member repository, landed each alone and in dependency
order, not together.**

| | Each alone, in order (recommended) | Together (a barrier: all green before any lands) |
|---|---|---|
| What lands | The library lands when green; the consumer lands when the library has landed and its own gate is green | Either both or neither |
| What the consumer's gate proves | The real state after the library landed: its target now has the API | A stack that exists nowhere after landing |
| Go modules | Fits: a consumer requires a library by version, so a tag sits between the two landings | A tag between landings breaks "together" anyway |
| A half-landed set | Visible and recoverable: the consumer row says `waits for <entry>` | The thing the barrier exists to avoid, and cannot: two repositories are not one transaction |
| Cost | One wait edge on a row | A cross-repository lock, and a red library blocks a green consumer |

So: a new `after` column on a merge row (the entry it waits for). The consumer's row is `waiting
(after pk/.../fix in eventing)` and is not gated until the library's row is `landed`; then its base
is resolved again (`regate`) against the library's target. The library's row red or withdrawn: the
consumer's row says `blocked by <entry>`, and both are the operator's to see. Rows of one package
share `owner` (`queues.rs:460`); the board draws them as one card with a member chip each.

For knative the queue does not land. The per-member gate before a publish card is the act job run
(project-pr-flow slice 2), one per member, and the sequencing lives in the PR flow below.

## Publishing: one PR per member, in dependency order

```mermaid
sequenceDiagram
    autonumber
    actor Op as Operator
    participant S as package session (task root)
    participant HA as head-api (cards, gh)
    participant W as PR watcher
    participant GH as GitHub

    S->>HA: pr_propose(member: eventing)
    HA->>Op: card 1: eventing to knative/eventing, exact diff, act build/test/verify
    Op->>HA: Approve
    HA->>GH: push pk/.../fix to deadtrickster/eventing, PR knative/eventing#N
    HA->>W: watch #N
    S->>HA: pr_propose(member: eventing-rabbitmq, draft, depends_on: #N)
    HA->>HA: wiring check: no replace, no go.mod diff (go.work did the linking)
    HA->>Op: card 2: draft PR eventing-rabbitmq#M, "Depends on knative/eventing#N", CI expected red until the bump
    Op->>HA: Approve
    HA->>GH: push to the fork, draft PR #M
    GH-->>W: #N merged
    GH-->>W: bot PRs on eventing-rabbitmq main: "upgrade to latest dependencies", "Update eventing nightly"
    W->>S: #N merged, and main has the bump (sha)
    S->>S: git -C eventing-rabbitmq rebase onto upstream main, go test with go.work
    S->>HA: pr_update(member: eventing-rabbitmq, ready: true)
    HA->>Op: card 3: rebase diff (force-with-lease line if rewritten), ready for review
    Op->>HA: Approve
    GH-->>W: #M merged
    W->>HA: both merged, close the package, release the task root
```

Rules:

1. **Library first.** The eventing PR is opened and watched alone. The consumer PR is opened as a
   draft with `Depends on knative/eventing#N` in its body, from the same task, so the operator sees
   both on one card set and neither waits for him to remember the other.
2. **The bump is upstream's.** Once the library merges, the consumer's `go.mod` pin and `vendor/`
   move by the daily bot, and the e2e YAMLs by the nightly bot (measured above). The consumer PR
   carries **no** `go.mod` change unless it cannot wait a day; then it runs `./hack/update-deps.sh
   --upgrade` (knative's own upgrade path, `library.sh:830-845`), and re-runs it once after the bot's
   PR lands on main.
3. **The consumer's CI is red until the bump.** Its unit tests build with the vendored eventing and
   its e2e installs the released YAMLs. That is expected, said on card 2, and the row's lane is
   `waiting on #N`, not `ci_failed`.
4. **Wiring-clean.** Before any member's card is drawn, the publish step diffs `base..head` for
   `go.mod go.sum vendor/ Cargo.toml Cargo.lock .cargo/ package-lock.json yarn.lock` and shows the
   result as its own card section: `none` (the usual case with `go.work`), `bump` (the modules),
   `replace to a fork` (refused without its own line, below), `relative replace` (stripped, never
   sent: it builds nowhere else).
5. One watcher per PR (project-pr-flow slices 3-5). A member's actionable event goes to the session
   **named by member**, so a fix lands in the right checkout.

## A fix in a third-party dependency

The operator's second case: the bug is in `rabbitmq/amqp091-go`, not in a knative repo.

**The member.** "Add a dependency" takes a module path or `owner/repo`. The fork under the
operator's account is `deadtrickster/amqp091-go`; if it does not exist, creating it is a publication
and its own card line (`gh repo fork rabbitmq/amqp091-go --clone=false`). A mirror is cloned into
`deps.root` with `origin` = the fork and `upstream` = `rabbitmq/amqp091-go` (Orca keeps the fork's
parent the same way). The member is a worktree of the mirror at `_deps/rabbitmq--amqp091-go/`, on
the package's branch name, cut from `upstream/main`.

**In the task.** `go.work` gets `use ./_deps/rabbitmq--amqp091-go`, or `replace
github.com/rabbitmq/amqp091-go => ./_deps/rabbitmq--amqp091-go` if the fork renamed its module.
Every member that requires the module builds against the fix. Nothing tracked changes.

**Out, in order:**

1. **The dependency's PR first**: `deadtrickster:pk/.../fix` to `rabbitmq/amqp091-go`, its own card.
2. **A version to require.** Either the maintainers' tag (`v1.14.1`), or, with no tag, the merged
   commit as a pseudo-version (`go get github.com/rabbitmq/amqp091-go@<sha>` gives
   `v1.14.1-0.20260102...-<sha>`), which is publishable because the commit is in the module's own
   repository.
3. **The bump in every member that requires it**: `go get X@v... && ./hack/update-deps.sh`, which
   re-vendors. One bump commit per member; in knative the daily bot makes it if we wait.
4. **Then the consumer's change**, which until now built only in the task.

A pseudo-version cannot name a commit of a fork without a `replace`: the go command resolves it
against the module path's own repository. (From the modules reference; not measured here.)

**While upstream is slow.** A dependency PR can sit for weeks. Three answers, in the order we try
them:

| | When | What |
|---|---|---|
| **Wait** (default) | always | The package parks: its row says `waiting on rabbitmq/amqp091-go#K`, the close guard holds it, the task root is archived (`refs/letibot/archive/<owner>/` in each member, the mirror included). The cold watcher (project-pr-flow slice 5) wakes it on merge or tag. Our consumer PR may go out as a draft with `Depends on`. |
| **Pin to the fork commit** | only when the consumer PR's target is **our** repository: an internal build that cannot wait | `replace github.com/rabbitmq/amqp091-go => github.com/deadtrickster/amqp091-go v1.14.1-0.2026...-<sha>` plus `go mod vendor`. Publishable and buildable, vendored. Its **own card line**, never folded into a bump: the card says "points at your fork". A `go.mod` comment with the removal condition (`// letibot: pin, remove once rabbitmq/amqp091-go releases v1.14.1 (#K)`, Orca's `COMPAT(...)` with a removal condition). A ledger row with an expiry (default 30 days) and a monitor on the upstream tag or merge that files the bump as a new package. |
| **Never** | - | A `replace` to a personal fork in a PR whose target is upstream: maintainers reject it, and the card refuses the line by default. A relative `replace` in a pushed branch. A pin pushed without its card. A force-push to the fork branch a pin or an open PR names. |

## Cleanup

Every member's PR merged or closed, and its branch home (merged upstream or on the fork): per
member, `archive_and_remove` as today (`worktree.rs:328`), in each member's own repository. The task
root is removed when its last member is gone, never before: a member that is `stuck` keeps the root,
and the row says which member and why. `go.work`, `go.work.sum`, a root `vendor/` and the prompt's
manifest go with the root. Fork branch deletion is offered per member on a card (project-pr-flow
slice 6). A dependency mirror is kept while any row names it and swept after that, as a cache: it is
re-creatable from the fork, and its branches are archived first anyway.

## letichat: New chat picks the members

- New chat in a project with `repos`: a **Members** row of chips in registry order, the default
  (`repo`) preselected, each chip with `upstream` and `fork` under it. Below, **Add a dependency**:
  a module path or `owner/repo`, resolved (exists; fork exists or "will be created on your card"),
  added as a chip marked `dependency`. A preview of the task root tree, so the operator sees
  `eventing/` beside `eventing-rabbitmq/` before he starts. "In a VM" stays on.
- The package's board row is one card: a member chip each with its PR lane, and the card's lane is
  the worst member's (`needs you` if any member does), done only when every member's PR is merged or
  dropped by him.
- The project page lists a dependency member under the package, never under the project's
  checkouts.

## Not taken from Orca

Plain-folder anchors with linked entries (a project that is a folder, not a repo): our project
folder is the registry's, and folder members cover the scripts case. WSL member placement, submodule
push, `task-folder-include-copy`: none applies. Their multi-repo layout for 0-1 members: we keep
today's single worktree.

## Slices

Effort: S days, M a week or two, L a project. Slice 1 of project-pr-flow and gc-ownership-proof come
first.

| # | Slice | Size | Repo | Depends |
|---|---|---|---|---|
| 1 | **Registry and task root.** `repos`, `member.<name>`, `deps.root` in `projects.toml`. `package_worktree` makes a task root: row with `members_json`, anchor then companions, all-or-nothing rollback, per-member stamps, gitdir and inode per member. `is_task_root`; `under()`, `worktree_found` and `clone_origin` per member; seat grants per member; the Members block in the session's context. `POST /v1/sessions` takes `members: [..]`. | M | letibot (bridge, tools/lifecycle, harnessd open and perimeter, head-api projects) | project-pr-flow 1, gc-ownership-proof |
| 2 | **go.work and the VM.** `go.work` written from the members' `go.mod` (`use`, `replace` for a renamed fork); `GOMODCACHE` bound as a dep source with the file proxy; `vm_copy_source` = task root, `own_git` per member, `vm_copy_for` for a task root; `go work vendor` as the offline fallback. Spike: the alternates in the guest. | S-M | letibot (tools/firecode, harnessd/config) | 1 |
| 3 | **N branches in the queue.** `enqueue` per member (the `repository` argument exists), `after` on a merge row, `waits for` and `blocked by` states, `regate` of the consumer after the library lands, one card with member chips on the board. | M | letibot (harnessd mergequeue, tokencore queues, head-api) | 1, project-pr-flow 3 |
| 4 | **N PRs in dependency order.** `pr_propose {member, draft, depends_on}`; the wiring-clean section on the card; `Depends on` in the body; the wake when the dependency merges and the bump lands; `pr_update {member, ready}`; per-member watchers and forks on the card. | M | letibot (tools, harnessd, head-api) | 2, project-pr-flow 2, 4, 5 |
| 5 | **Dependency members.** "Add a dependency": fork card, mirror clone with `upstream`, `_deps/<owner>--<repo>` member, its PR first; the bump package (suggest-next) on merge or tag. | M | letibot (bridge, head-api), letichat (S) | 1, 4 |
| 6 | **The slow-upstream policy.** Wait (default) with the parked row; the pin card line with its removal comment, ledger row, expiry and monitor; the refusal of a fork replace on an upstream target. | S-M | letibot (tools intent, head-api) | 4, 5 |
| 7 | **letichat member picker.** Members chips, Add a dependency, the tree preview, member chips and lanes on the card, dependency members under the package. | S | letichat | 1, 3 |
| 8 | **Cleanup.** Per-member archive and prune, root removal only when empty, a stuck member keeps it, fork-branch deletion per member, mirror sweep. | S | letibot (tools/lifecycle) | 1 |
| 9 | **Other ecosystems' link.** `.cargo/config.toml` `[patch]` at the task root; npm overrides. | S | letibot | 2 |
| 10 | **Both repos under e2e.** `ko` images for the two members in one kind cluster in the VM, so the consumer's e2e runs against the task's eventing, not the nightly's. | L | firecode, knative helpers | 2, project-pr-flow 9 |

Thin path: 1, 2 and 4 give "a chat over eventing and eventing-rabbitmq that builds them together
and opens the two PRs in order". 3 and 6 are for our own repositories and the slow case.

## Open questions for the operator

1. Dependency mirrors under letibot's data dir (`~/.local/share/letibot/deps/<project>`), or a folder
   of yours (`~/Projects/_deps`) so you can open them by hand? (Default: letibot's.)
2. While upstream is slow: park and wait by default, pin to the fork only on your card and only for
   our own targets. (Default: yes.) Is 30 days the right pin expiry?
3. Should a consumer PR be opened as a draft before the library merges, or held in the task until the
   bump lands? (Default: draft, so reviewers see the shape early.)
4. Folder members: copy `firecode/` (act-ci.sh) into every knative task root read-only? (Default:
   yes.)

## Appendix A: the measurements

Scratch modules (`spill/gowork`): `lib` (`example.com/lib`), `consumer` (`example.com/consumer`,
requiring the lib, with a committed-shape `vendor/`), later `fork` (renamed module) and
`github.com/google/go-cmp v0.6.0` from this box's module cache. go 1.27.1, `GOTOOLCHAIN=local`.

| Run | Result |
|---|---|
| consumer builds from its `vendor/`, no `go.work` | `upstream-lib` |
| `go.work` (`use` both) after the lib was edited | `local-lib`; `go list -m example.com/lib` prints the path alone (a workspace module); `go env GOWORK` = the file; no `go.sum`, no `go.work.sum` written |
| same, the member's `vendor/` edited to disagree | still `local-lib`: the member's vendor is ignored |
| `-mod=vendor` with `go.work` | refused: "inconsistent vendoring ... To sync the vendor directory, run: go work vendor" |
| `go.mod` `replace => ../lib`, vendor stale, `GOWORK=off` | "inconsistent vendoring ... is replaced in go.mod, but not marked as replaced in vendor/modules.txt" |
| same after `go mod vendor` | `local-lib`; `vendor/modules.txt` gains `=> ../lib`; `vendor/example.com/lib/lib.go` changed |
| consumer with a second, non-workspace dependency, `GOPROXY=off`, empty cache | `go list -m` still resolves the lib locally; the build fails reading `example.com/lib@v0.1.0.mod` |
| same with `GOPROXY=file://<a proxy dir>,file:///build/go-mod/cache/download` | builds: `local-lib true` |
| `go.work` `replace example.com/lib => ./fork` (fork's module path renamed) | `fork-lib`; `use ./fork` alone does not satisfy the import |
| `go work vendor` at the root, then `GOPROXY=off` | builds; root `vendor/modules.txt` has `## workspace` and lists the lib without vendoring it; go-cmp vendored (240 K) |
