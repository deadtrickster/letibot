# Failures and review comments back to the owning package

The idea is Orchestrator.inc/Orca's: a failure belongs to whoever owns the branch, and the
route back to them should not need a person to re-brief the package by hand.

Today a branch's landing gate goes red and the row is parked `failed`: the operator's project
session is told (`queue_emergency_notices`, `ring_the_projects`), the row says why, and the
package that wrote the branch is told nothing. A review rejection is delivered to the child that
enqueued the branch, and when that child is gone it falls to the root or to a live session of the
workspace, or is written down as an owed debt. In both cases a package whose session has ended is
not reached, and a person re-briefs it.

## The rule

- When a branch's landing gate goes red (`merge_queue.state = failed`), or its review is refused
  with comments, the queue sends **the package session that owns the branch** one focused message.
- The package session is used when it is **live in this daemon** or **can be reopened** from the
  store (`Registry::resumable` → `create`, the same door `ring_project` uses).
- **At most `[queue] package_rounds` automatic round trips per branch** (default 3). A round trip
  is a message that was delivered. When the budget is spent, the queue does what it did before -
  the root/workspace fallback, the owed refusal, the operator warning - and raises one warning that
  the branch's budget is spent.
- **Never for a branch with no owning package.** A branch nobody's package owns is today's path
  exactly: no message, no counter, no warning.

## Who owns a branch

Three facts name an owner, tried in this order. The first that names a package session wins.

1. The session that put the row up (`review_queue.session_id`) when that session is a package.
2. The owner directory of the row's worktree: `<gc root>/<box>/<session>/wt/<package>` is the tree
   `lifecycle::worktree::make_from` cut for `<session>`, and that id is the package.
3. The branch name: `pk/<sid8>/<name>` (`lifecycle::worktree::branch_name`) carries the last eight
   characters of the owner session's id. The session whose id has that tail, and which is a
   package, is the owner.

A session is a package when its owner row is `owner.kind = 'package'` (`OwnerKind::Package`) or its
`session.origin` is `package` - the two places the same fact is written, one by the bridge before
the session exists and one by the daemon at open. A subagent, a reviewer, the queue's own session
and an operator's session are not packages.

## What the package is told

**Gate red** (`mergequeue::package::gate_message`). The message leads with the branch, the merge
row and the target, then:

- the failing step's command and its place in the run (`2 of 5`);
- **the failing tests, grouped by the message they printed** - one line per distinct panic or
  assert text, the tests that printed it, and the first lines of it (the `panicked at file:line`
  head and the message). A target that failed without naming a test says so;
- **the log path**: the gate keeps the failing step's log at
  `<landing root>/gate-logs/<landing tree>-step<N>.log` instead of deleting it, and the message
  names it. When the log cannot be read the step's stored excerpt is quoted instead;
- the ask: *fix on this branch, commit, push, re-enqueue* - the same three acts the review queue
  already answers by itself (a new head goes back to review).

**Review comments** (`mergequeue::package::review_message`). The reviewer's reasons as a list, the
head they were written at, the row's id, and the same ask. This replaces the generic refusal for a
package-owned branch: `deliver_refusal` is not run when the package route delivered, so a package
never gets both.

## Where it hooks

- Gate red: `RepoQueue::gating_to` on a move to `MergeState::Failed` (one choke point for a lone
  landing, a train's park and a bisection's park).
- Review comments: `review::verdict`'s `Decision::Reject` arm, before `deliver_refusal`.
- The budget and the once-per-failure marks are `queue_told` rows, so they survive a restart:
  `pkgrt:<repository>:<branch>` counts round trips (`tell_again`), `pkgfail:…` and `pkgrev:…` mark
  one failure sent once, and `pkgspent:<repository>:<branch>` marks the operator warning.

The door (`QueueDoor`) answers the two questions the queue cannot:
`owning_package(branch, session_id, worktree)` (`mergequeue::package::owner_of_row` over the
store) and `reopen_session(id)`. A door with no sessions answers `None` / `Err` by default, so
every fixture that has no packages keeps today's path and nothing changes under it.

On a split store the door's store file is the shared one: `owner` rows are there and `session`
rows are not, so the owner row is what names a package (and the branch tail is found by scanning
`store.owners()`); the `session.origin` arm answers on a single file.

## Not changed

- The red target's emergency notices and `ring_the_projects` stay as they are.
- A branch with no owning package: `deliver_refusal`, the owed debt and the operator warning are
  untouched.
- The operator's verbs (`/queue veto`, `approve`, `rm`) and the reviewer's verdict itself.
- The store's schema: the counter is a `queue_told` row, the message is a session command.

## Tests

- `package::tests`: owner resolution by session, worktree and branch tail (`owner_of`,
  `is_package_session`); a non-package session is nobody's owner; a branch no package owns is
  not routed and spends nothing; one failure is told once; a package that is not live is reopened
  before it is told; one that cannot be reopened spends nothing; the budget spends only on
  delivery and stops at N, the warning once; the gate message groups two tests that printed one
  message and names the log, and quotes the row's excerpt when the log cannot be read; a review
  message quotes the reasons.
- `serve/tests.rs`: a landing gate goes red for a package branch → one message on the package
  session, with the failing test and the log path, and the package reopened; a second pass sends
  nothing; a branch no package owns gets nothing.
- `review/tests.rs`: a rejection on a package branch goes to the package (reopened when it is not
  live) and `deliver_refusal` does not send a second one.
- Not yet covered by a test: the `package_rounds_spent` warning raised through `route_gate` and
  `route_review`, and a rejection on a branch no package owns keeping `deliver_refusal` (the
  `PackageDoor` fixture always owns).
