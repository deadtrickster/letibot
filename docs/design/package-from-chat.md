# A package from chat: slice 1 of the pull-request flow, the wire contract

Status: built on the letibot side (2026-12-27, branch `pk/74585800/project-pr-slice1`); the letichat
side of it is the New chat form, to be built from this page. The flow this is the first slice of is
`~/letibot-build/design/project-pr-flow.md` (A's entry, C's publication, B's facts); this page is
what the fork needs and nothing of what comes later. Every key here is additive: a client that
knows none of them starts a session exactly as it did, and `PROTOCOL_VERSION` did not move.

What slice 1 gives: **start a chat in a project from letichat, it is a real letibot session on its
own branch and worktree of one of the project's checkouts, in a VM, and it is on the project
board.** Slices 2 and 3 (the publish card, PR facts on the row) are not built and not here.

## The registry: `repo`

A project's folder may be a PARENT of several checkouts (`~/Projects/knative` holds
`eventing-rabbitmq`, `firecode`, `pr/`). The row says which one a package is cut from:

```toml
[project.knative]
folders = { lab2x1 = "~/Projects/knative" }
repo = "eventing-rabbitmq"      # optional: the checkout inside the folder a package is cut from
```

- One path segment. Anything else (`a/b`, `../x`, `/abs`, `~/x`, a blank) refuses the whole file by
  the project and the key (`GET /v1/projects` answers `500 registry_unreadable` with the sentence),
  like a `prefer` for a box the row has no folder on.
- **Older daemons keep parsing the file.** The key is read by head-api's projects reader
  (`crates/bridge/src/head_api/projects.rs`, `RawDef.repo`) and by nothing else: the scheduler's
  reader of the same file (`crates/harnessd/src/scheduler/config.rs`, `RawProject`) has no
  `deny_unknown_fields`, and neither has head-api's. `deny_unknown_fields` sits only on a
  `[project.NAME.schedule.X]` row and on its `run` table, where a misspelt guard must refuse. A
  daemon from before this key ignores it (`scheduler::config::tests::
  a_repo_key_under_a_project_is_left_alone_and_its_schedules_still_parse` pins that).
- It is the project's default for EVERY start of that project, a plain chat included: a chat in
  `~/Projects/knative` without it would open in a folder that is not a repository.

## Reading: `GET /v1/projects` and `GET /v1/projects/{name}`

Both rows carry `"repo": "eventing-rabbitmq"` (string) or `"repo": null` when the row has no key.
The one project's page also carries what the New chat form's picker lists:

```json
"repos": [
  {"box": "lab2x1", "name": "eventing-rabbitmq", "path": "/home/dead/Projects/knative/eventing-rabbitmq"}
]
```

- Every directory directly under the project's folder on THIS box that holds a `.git` (a clone, or
  a linked worktree whose `.git` is a file), by name.
- `[]` when the folder is itself a checkout (its subfolders are its own tree: a start there sends
  no `repo`), when it holds none, or when the folder is on another box - only this box can look.
- The picker: offer `repos` by `name`, preselect the one equal to `repo`, else the first. When
  `repos` is `[]`, draw no picker and send no `repo`.

## Starting: `POST /v1/sessions`

Owner-only, as before. The body gains three keys beside `project`/`folder`, `host`, `model`, `mode`
and `prompt`:

```json
{
  "project": "knative",
  "repo": "eventing-rabbitmq",
  "package": "fix-requeue",
  "vm": false,
  "prompt": "Requeue deliveries after a channel closes."
}
```

| key | meaning | default |
|---|---|---|
| `repo` | one path segment under the folder (the project's folder when `project` is named): the checkout the session works in | the row's `repo` |
| `package` | a name: the session is a PACKAGE - a worktree `<gc root>/<box>/<sid>/wt/<package>` on branch `pk/<sid8>/<package>`, cut from the checkout's queue target (`origin/<target>` after a fetch, else the local `<target>`; `[queue] target`, else `main`/`master`) - the same cut `leticode_start` makes, owner row first | absent: a chat in the folder as it is |
| `vm` | `true`: the session's tools run in a firecode VM; `false`: on the box | absent: `true` for a package, `false` for a chat (on this box); on another `host`, that box's `[seat] default` |

- `package` is letters, digits, `-`, `_` and `.`; other characters become `-`. A blank
  one is no `package`: a plain chat. The name is the worktree's directory and the branch's last segment.
- A package on this box with no `vm` runs in a VM: a package has no head to answer a card, and its
  work belongs in the guest. A VM this box cannot start falls back to this box, and the answer
  says so in `warnings` (`code: "seat_host"`).
- `vm: true` with a `host` other than `local` is a guest on that machine (`placement:
  "vm:<host>"`); `host` alone is that machine (`"host:<host>"`).
- `package` with `"engine": "claude"` is `400 invalid_request`: Claude Code runs its own tools in
  the folder as it is.

Refusals, all before anything is cut (`{"error":{"code","message"}}`, the message in the daemon's
words):

| status | code | when |
|---|---|---|
| 400 | `invalid_request` | `vm` not a boolean; `package` or `repo` not a string; `package` without a letter or digit; `repo` not one path segment; `package` with `engine: claude`; the body's other rules (`project` and `folder` together, ...) |
| 400 | `unknown_repo` | `repo` names no checkout under the folder on this box; the message lists what the folder holds |
| 400 | `unknown_project`, `no_folder_on_host`, `unknown_host`, `unknown_folder` | as before |
| 502 | `start_failed` | the start chain's own refusal: a checkout with no queue target, a mode or model this box cannot answer, a daemon that holds the folder at another placement (`vm` asked, a daemon already up there on the box) |

A `repo` on another box is the start chain's to check: this box cannot look under a folder there.

### `201`: the session row, live

The row `GET /v1/sessions` spells for the session, live, with these keys - each on every session
row now (`GET /v1/sessions`, the project page's `sessions`, the wake's answer), `null` rather than
left out when it does not apply:

```json
{
  "id": "s-1798388276974585800", "title": "fix-requeue", "model_id": "fix-requeue@lab2x1",
  "workspace": "/home/dead/.cache/letibot/gc/lab2x1/s-1798388276974585800/wt/fix-requeue",
  "host": "local",
  "placement": "firecode",
  "state": "idle", "live": true, "remote_control": true,
  "package": "fix-requeue",
  "branch": "pk/74585800/fix-requeue",
  "repo": "/home/dead/Projects/knative/eventing-rabbitmq",
  "project": "knative",
  "queued": ["model", "mode", "brief"],
  "base_sha": "82de940dc0c462c560e1f728cc0576173598d129", "base_from": "origin/main"
}
```

| key | meaning |
|---|---|
| `placement` | where the session's tools run, from the daemon's own record beside its socket: `host` (this box), `firecode` (a VM on this box), `host:<name>`, `vm:<name>`; `null` when no record does - *not known*, not *here* |
| `package`, `branch`, `repo` | the package the session is: its name, its branch, and the checkout both were cut from (the absolute path). `null` for a chat |
| `queued` | on a start whose tools run elsewhere: the steps waiting for the session's worker - the model, the mode and the brief, in the order the daemon applies them. The row's `state` is `idle` while they wait; the chat sends nothing more, the brief runs when the VM is up |
| `base_sha`, `base_from` | on a package's start: the commit the branch was cut at and where it came from (`origin/main`, `main`, ...) |
| `warnings` | `[{code, said}]`, only when something was refused and worked around: a VM this box could not start (`seat_host`), a config section skipped, a board row the daemon refused (`board_row_refused`) |

The other keys are as before (`id`, `title`, `model_id`, `llm`, `host`, `state`, `live`,
`remote_control`, `last_activity_ms`, `open_cards`, `board_cards`, `held`, `project`). A chat that
sends a message addresses the session by `model_id`, as before.

## The board row

A package's start writes one row on the package session's OWN board - the operator's, through the
frame its daemon applies, so the daemon knows it and the idle check treats it like any operator
row - and the project page reads each session's board, which is what puts the package on the
project board (`GET /v1/projects/{name}` → `board: [{"seat","name","rows"}]`, `open_rows` counts
it):

```json
{"content": "fix-requeue — pk/74585800/fix-requeue on eventing-rabbitmq",
 "status": "in_progress", "by": "operator", "when": null, "needs": []}
```

- The title is the package's name; the detail (` — ` and after, `todo_title`'s split) is the branch
  on the checkout.
- `in_progress` when the start sent a `prompt`, `pending` when it did not. The session can mark it
  done like any operator row; it is the row a later slice hangs PR facts on.
- It lands when the session's worker applies the frame - at once on this box, when the VM is up
  for a VM session. `GET /v1/sessions/{model}/todos` reads it back; a refusal is a `warnings`
  entry on the `201`, and the session stands.

## What letichat builds

The New chat form of `Projects/NewSession.tsx`:

1. Load `GET /v1/projects/{name}`. Draw a **repo picker** from `repos` (`name`s; preselect
   `repo`), or none when `repos` is `[]`.
2. A **package name** field (default: a slug of the brief - letters, digits, `-`). Empty sends no
   `package`: a plain chat.
3. An **in a VM** toggle, on by default. On: send no `vm` (the daemon's default is the VM for a
   package). Off: send `"vm": false`.
4. Send the body above with the brief as `prompt`. On `201`, open the session by `model_id`; show
   `package`, `branch`, `repo` and `placement` in its header, a notice for `queued` ("the brief
   runs when the VM is up") and one per `warnings` entry. On a `400`, show the message.

Not in this slice, and not to be built against: the publish card (`pr_propose`), PR facts on the
row, the cold watcher, start-from-issue, the Go placement need.

## Where it is

- `crates/bridge/src/head_api.rs`: `sessions_start_route`, `start_want`, `placement_ask`,
  `package_row`, `board_row`; unit tests in `start_tests`.
- `crates/bridge/src/tools.rs`: `start_from_chat` takes `package` and the store, and cuts through
  `package_worktree_in` - the function `Bridge::package_worktree` is now a call to.
- `crates/bridge/src/fleet.rs`: `HeadRow` carries `placement` and `Package {name, branch, repo}`,
  from the owner row (`package_of`).
- `crates/bridge/src/head_api/projects.rs`: `RawDef.repo`, `checkouts_under`, the `repo` and `repos`
  keys of a project row.
- End to end: `crates/bridge/tests/head_api.rs::
  a_package_is_started_from_the_chat_on_its_own_branch_and_on_the_board`; the row's goldens
  (`tests/fixtures/head_api/sessions-*.json`) carry the new keys.
