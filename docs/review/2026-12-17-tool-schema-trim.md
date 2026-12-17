# Trimming the tool schemas every session pays for — a proposal (R579)

**Proposal only: no behaviour change in this branch.** Measured 2026-12-17 from the real
`stable_prefix` rows on lab2x1 (`~/.local/share/letibot/projects/*.db`) and the tool sources in
this tree.

## Headline

| measure | current | after top-15 text trims | after trims + slimmer default seat |
|---|---:|---:|---:|
| tool schemas decoded (UTF-8 bytes, 48-tool sample row) | 105,806 | 92,954 | 67,276 |
| `stable_prefix.tools_json` stored (UTF-8 bytes / chars) | 111,595 / 111,220 | 98,621 / 98,384 | 71,213 / 71,043 |
| estimated tokens at 4 bytes/token (schemas + 21,386-char system) | ~33.3k | ~30.1k | ~23.2k |

The samples disagree with the brief by one tool: the rows that measure **111,220** characters
(111,595 UTF-8 bytes) hold **48** tool schemas; a row with the optional `web_fetch` seated holds
**49** and measures 112,309 characters (112,686 bytes). `web_fetch` is included as the 49th row in
the table below and is left untrimmed in the totals. The 21 KB system prompt is unchanged here.

## Method

- **Source of truth:** the stored `tools_json` array in `stable_prefix` rows
  `a31faac1…` (e78429c392db, 48 tools) and `4f11a6d5…` (42ce9f1aae08, 49 tools with `web_fetch`).
  The stored column is JSON-escaped; the tool schema strings are the inner JSON documents the
  dialect renders (`crates/dialect-qwen/src/render.rs`, `crates/dialect-glm/src/render.rs`).
- **Description bytes:** UTF-8 bytes of `function.description`.
- **Parameter schema bytes:** UTF-8 bytes of the complete `function.parameters` JSON, including
  property names, types, enums, required lists and every per-parameter description.
- **Total bytes / tokens:** UTF-8 bytes of the complete tool schema string (wrapper keys + name +
  description + parameters); estimated tokens = total / 4. Wrapper overhead is ~85–100 bytes/tool.
- **Seat codes:** `L` = leticode coding seat (the default root host session; **all 49 rows** are
  seated there). Other codes name additional seats/roles that seat the tool: `C` coder subagent
  (`roles/coder.md` over `m2_coder`), `E` explore/reviewer subagent (`roles/explore.md`,
  `roles/reviewer.md`), `M` m1 orchestrator (`Seat::Orchestrator`), `P` planner, `R` researcher,
  `Rn` runner, `G` gatekeeper, `N` notes keeper, `Q` review queue. `web_search`/`web_fetch` are
  conditional on the daemon flags; self verbs (`reseat_self`, `compact_self`, `nag_pause_self`)
  are universal on conversational seats; `flowy` is root-only; `host` is VM/guest-only and is not
  in this host sample. Membership is effective after `Profile::narrow`: `roles/coder.md` still
  names `hosts` and `task_resume`, but `m2_coder` no longer lists them, so `Profile::narrow`
  intersects them out and a coder child does not seat them today.
- All bytes are measured, not estimated from source. Rewrite savings are computed by replacing
  the exact strings in the parsed schemas and re-serialising the whole 48-tool array.

## 1. Every seated tool, by size

| # | tool | description bytes | parameter bytes | total bytes | est. tokens | seats/roles | description source |
|---:|---|---:|---:|---:|---:|---|---|
| 1 | `todo_write` | 1,279 | 8,184 | 9,562 | 2,390 | L, M, R, Q | `crates/tools/src/builtins/todo.rs` |
| 2 | `task` | 2,620 | 5,053 | 7,760 | 1,940 | L, C | `crates/tools/src/builtins/task.rs` |
| 3 | `monitor` | 1,784 | 5,295 | 7,183 | 1,796 | L, Rn, G | `crates/tools/src/builtins/monitor.rs` |
| 4 | `bash` | 3,618 | 3,207 | 6,918 | 1,730 | L, C, E, Rn, G | `crates/tools/src/builtins/bash.rs` |
| 5 | `task_start` | 1,233 | 4,673 | 5,999 | 1,500 | L, C | `crates/tools/src/builtins/task.rs` |
| 6 | `room` | 779 | 2,624 | 3,490 | 872 | L, M, Q | `crates/tools/src/builtins/room.rs` |
| 7 | `flowy` | 1,131 | 1,861 | 3,078 | 770 | L, M, P, R, Q | `crates/flowy/src/tool.rs` |
| 8 | `notes` | 1,180 | 1,668 | 2,934 | 734 | L, C, N | `crates/tools/src/builtins/notes.rs` |
| 9 | `fanout` | 795 | 2,005 | 2,887 | 722 | L, Rn | `crates/tools/src/builtins/fanout.rs` |
| 10 | `queue` | 1,080 | 1,524 | 2,692 | 673 | L | `crates/tools/src/builtins/queue.rs` |
| 11 | `scenario` | 746 | 1,828 | 2,667 | 667 | L, Rn | `crates/tools/src/builtins/scenario.rs` |
| 12 | `screen` | 771 | 1,559 | 2,417 | 604 | L | `crates/tools/src/builtins/screen.rs` |
| 13 | `host_changelog` | 753 | 1,456 | 2,304 | 576 | L | `crates/tools/src/builtins/changelog.rs` |
| 14 | `ask_user_question` | 778 | 1,358 | 2,234 | 558 | L | `crates/tools/src/builtins/intent/ask.rs` |
| 15 | `read` | 782 | 1,349 | 2,216 | 554 | L, C, E, M, P, R, Rn, G, N, Q | `crates/tools/src/builtins/read.rs` |
| 16 | `config` | 780 | 1,328 | 2,195 | 549 | L, M, Q | `crates/tools/src/builtins/config.rs` |
| 17 | `plugin` | 778 | 1,282 | 2,147 | 537 | L | `crates/tools/src/builtins/plugin.rs` |
| 18 | `job_list` | 1,421 | 599 | 2,109 | 527 | L, Rn, G | `crates/tools/src/builtins/jobs.rs` |
| 19 | `transcript` | 606 | 1,332 | 2,035 | 509 | L | `crates/tools/src/builtins/transcript.rs` |
| 20 | `decisions` | 526 | 1,407 | 2,023 | 506 | L | `crates/tools/src/builtins/decisions.rs` |
| 21 | `host_config` | 704 | 1,225 | 2,021 | 505 | L | `crates/tools/src/builtins/host_config.rs` |
| 22 | `edit` | 721 | 1,209 | 2,015 | 504 | L, C | `crates/tools/src/builtins/edit.rs` |
| 23 | `digest` | 626 | 1,217 | 1,934 | 484 | L | `crates/tools/src/builtins/digest.rs` |
| 24 | `task_model` | 932 | 742 | 1,765 | 441 | L | `crates/tools/src/builtins/task.rs` |
| 25 | `grep` | 669 | 953 | 1,707 | 427 | L, C, E, M, P, R, Rn, G, N, Q | `crates/tools/src/builtins/grep.rs` |
| 26 | `hosts` | 798 | 762 | 1,648 | 412 | L | `crates/tools/src/builtins/hosts.rs` |
| 27 | `task_result` | 900 | 352 | 1,346 | 336 | L, C, Q | `crates/tools/src/builtins/task.rs` |
| 28 | `pkill` | 787 | 469 | 1,346 | 336 | L | `crates/tools/src/builtins/pkill.rs` |
| 29 | `plugin_hooks` | 861 | 274 | 1,228 | 307 | L | `crates/tools/src/builtins/plugin.rs` |
| 30 | `task_message` | 734 | 373 | 1,200 | 300 | L, C, Q | `crates/tools/src/builtins/task.rs` |
| 31 | `job_wait` | 639 | 439 | 1,167 | 292 | L, Rn, G | `crates/tools/src/builtins/jobs.rs` |
| 32 | `ps` | 578 | 505 | 1,166 | 292 | L | `crates/tools/src/builtins/ps.rs` |
| 33 | `job_extend` | 636 | 410 | 1,137 | 284 | L, Rn, G | `crates/tools/src/builtins/jobs.rs` |
| 34 | `web_fetch` | 646 | 330 | 1,066 | 266 | L, C, E, M, P, R, G, Q | `crates/tools/src/builtins/external/web.rs` |
| 35 | `job_kill` | 639 | 330 | 1,058 | 264 | L, Rn, G | `crates/tools/src/builtins/jobs.rs` |
| 36 | `web_search` | 482 | 451 | 1,024 | 256 | L, C, E, M, P, R, G, Q | `crates/tools/src/builtins/external/web.rs` |
| 37 | `harness` | 579 | 271 | 938 | 234 | L | `crates/tools/src/builtins/harness_view.rs` |
| 38 | `skill` | 406 | 407 | 909 | 227 | L | `crates/tools/src/builtins/skill.rs` |
| 39 | `write` | 576 | 239 | 901 | 225 | L, C | `crates/tools/src/builtins/write.rs` |
| 40 | `glob` | 477 | 302 | 864 | 216 | L, C, E, M, P, G, N, Q | `crates/tools/src/builtins/glob.rs` |
| 41 | `job_output` | 334 | 420 | 845 | 211 | L, Rn, G | `crates/tools/src/builtins/jobs.rs` |
| 42 | `merge_gate` | 509 | 141 | 741 | 185 | L | `crates/tools/src/builtins/merge_gate.rs` |
| 43 | `nag_pause_self` | 243 | 395 | 733 | 183 | L, C, E, M, P, R, G, Q | `crates/tools/src/builtins/session_self.rs` |
| 44 | `reseat_self` | 292 | 272 | 656 | 164 | L, C, E, M, P, R, G, Q | `crates/tools/src/builtins/session_self.rs` |
| 45 | `task_resume` | 367 | 157 | 616 | 154 | L | `crates/tools/src/builtins/task.rs` |
| 46 | `lsp` | 228 | 242 | 554 | 138 | L | `crates/tools/src/builtins/lsp.rs` |
| 47 | `job_resume` | 297 | 157 | 545 | 136 | L, Rn, G | `crates/tools/src/builtins/jobs.rs` |
| 48 | `todo_read` | 320 | 52 | 462 | 116 | L, M, R, Q | `crates/tools/src/builtins/todo.rs` |
| 49 | `compact_self` | 179 | 158 | 430 | 108 | L, C, E, M, P, R, G, Q | `crates/tools/src/builtins/session_self.rs` |
| | **48-tool row total** (excluding `web_fetch`) | **38,953** | **62,516** | **105,806** | **26,452** | | |
| | **all 49 rows incl. `web_fetch`** | **39,599** | **62,846** | **106,872** | **26,718** | | |

`stable_prefix.tools_json` for the 48-tool row is 111,220 characters (111,595 UTF-8 bytes): the
5,789-byte difference from the 105,806 schema bytes is outer JSON quoting/escaping of the array of
schema strings; the model pays the unescaped inner schema bytes. 27 of the 49 tools are under 2 KB;
the top 5 are 37,422 bytes (35.4% of the 48-tool row). `room`'s 2,624 parameter bytes are mostly
the 31-value `verb` enum and 24 property names — only 893 bytes of it are descriptions (the
parameter JSON is under its 2,450-byte test cap by 30 compact bytes after the proposed trims).

## 2. Top 15 rewrites

Rules applied: keep every fact needed to call the tool (arguments, units, limits, return shape,
the one non-obvious rule); cut tutorials, history, repeated examples and prose that restates
parameter names; no content claims, no dates or versions (clause 6, `crates/tools/src/schema.rs`).
Text in each cell is the exact current and proposed description text (line breaks shown as
`<br>`); parameter rows are the exact property descriptions changed, grouped where the same
schema object is duplicated. Unchanged structural JSON is not reprinted. All proposed top-level
descriptions were checked against the four clause-6 lint rules (paths, endpoints, content claims,
years/versions) and pass; see Risks for the tests that must be updated or kept true.


### todo_write — the board write and the duplicated `wait_on` subtree

**Measured:** 9,562 bytes total (1,279 description + 8,184 parameters) → **8,158 bytes** (1,196 + 6,865); **saves 1,404 bytes (~351 tokens, 14.7%)**.

The description is short-ish; the bytes are in `wait_on`, which is cloned at the top level and inside every `todos[]` row (the same property descriptions appear twice). The proposed trims apply to both copies; a structural `$ref`/shared-schema change would remove another ~2,407 bytes (the inner copy of `wait_on`) and is **not** counted here.

| description | current text | proposed text | bytes saved |
|---|---|---|---:|
| full description | Write the session's todo list: one row per step, in order, the step being worked on marked `in_progress` and finished ones `completed`. Send the WHOLE list every time — a row you leave out STAYS on the board, and only the operator can remove one: retire a row by marking it `completed`. A matching trimmed text moves that row and its edges; a new one adds a row. To move ONE row without re-sending the list, name it in `update`.<br><br>A row the OPERATOR postponed comes back `[p]`: it is theirs, not work you are asked for, and `postponed` is not a status you may send.<br><br>Length is never refused; a row over 4096 bytes, or a write past 256 open rows, is refused.<br><br>A row that repeats an OPEN row already on the board is refused and names it: restate it with `update`, or attach its wait with `wait_on`.<br><br>A row may WAIT — on another row, a child, a job, a monitor, a queue row, another board's row (`todo`) or the operator's answer (`needs`), each written INSIDE its own row as a `wait_on`. A top-level `wait_on` is for a row already on the board. An operator wait is a card on their screen: they pick an option, answer, or abstain — and an abstention is an answer, so proceed and state the assumption you proceed on. `wait_on`'s `ask` asks ANOTHER SESSION the same way, in a room. | Write the session's todo list: one row per step, in order, the step being worked on marked `in_progress` and finished ones `completed`. Send the WHOLE list every time — an omitted row STAYS on the board, and only the operator removes one: mark it `completed` to retire. A row with the same trimmed text moves in place with its edges; a new one adds a row; `update` changes one row without resending the list.<br><br>Rows the OPERATOR wrote are theirs, not work you are asked for; a postponed row comes back `[p]`, and `postponed` is not a status you may send.<br><br>Length is never refused; a row over 4096 bytes, or a write past 256 open rows, is refused. A row repeating an OPEN row is refused and names it: restate it with `update` or attach its wait with `wait_on`.<br><br>A row may WAIT inside its own `wait_on` on another row, a child, a job, a monitor, a queue row, another board's row (`todo`) or the operator's answer (`needs`); a top-level `wait_on` is for a row already on the board. An operator wait is a card: the person chooses, answers, or abstains — an abstention is an answer, so proceed and state the assumption you proceed on. `wait_on`'s `ask` asks another session the same way, in a room. | 85 |
| parameter description | current text | proposed text | bytes saved |
|---|---|---|---:|
| `operator` | Rows the OPERATOR wrote, whose STATE you change: quote `content` exactly as the reply shows it. It never adds a row and never removes one. | Rows the OPERATOR wrote: quote `content` exactly; `status` is the only state you change. Never adds or removes a row. | 21 |
| `update` | ONE OR MORE OF YOUR OWN ROWS, by exact quote of `content`. Status only: it never adds or removes a row, and an edge goes on with `wait_on` beside it, in the same call. | ONE OR MORE OF YOUR OWN ROWS, by exact `content`. Status only; never adds or removes a row. Put an edge on with `wait_on` beside it in the same call. | 18 |
| `todos` | Your plan, in the order to do them. An entry may carry its own `wait_on`. With `target`, an upsert of your rows on that child's board, never a replace. | Your plan, in order; an entry may carry its own `wait_on`. With `target`, upserts your rows on that child's board, never replaces. | 21 |
| `todos[].content` | The step, as a TITLE: the pane cuts a long one at its right edge, so the part worth reading whole goes after ` — ` here as the DETAIL it draws after the title. Stored exactly as written, to 4096 bytes. | The step as a TITLE; put text worth reading whole after ` — ` as the detail the pane draws after the title. Stored exactly as written, to 4096 bytes. | 52 |
| `todos[].wait_on` | What THIS row waits for, written on it — the same keys the top-level `wait_on` takes, and the preferred form: the wait travels with the row it is for. | What THIS row waits for: the same keys as top-level `wait_on`; preferred, as the wait travels with its row. | 45 |
| `todos[].needs` | What this row waits for: a plain string is another row's exact `content`; the tagged form names a `child` ("id"), a `job` ("handle"), a `monitor` ("name"), the `operator` ("question": …, "options": […], at least two), `external` ("what": …), `pid` ("pid": N), `queue` ("id") — or `todo` ("seat": "lab2x1/cc-…", "content": …) for another board's row. A row naming nothing is ready at once; a name matching no row, or two, blocks it and the check says which. An `ask` is NOT spellable here: only `wait_on` may ask. | What this row waits for: a plain string is another row's exact `content`; a tagged object names `child` (`id`), `job` (`handle`), `monitor` (`name`), `operator` (`question`, `options` &gt;=2), `external` (`what`), `pid` (`pid`), `queue` (`id`), or `todo` (`seat`, `content`). Naming nothing is ready at once; unknown or ambiguous names block and are reported. `ask` is not spellable here. | 161 |
| `wait_on` | Edges on rows: another row of this board (`row`), a `job` (handle), a `child` (id), a `monitor` (name), the `operator`'s answer, another session's (`ask`), outside this machine (`external`), a `pid`, a merge-queue row (`queue`), another board's row (`todo`), or `detach: true`. Send BESIDE `todos` or `update`: one call is one write, and a wait that cannot resolve writes neither. | Edges on rows: `row`, `job`, `child`, `monitor`, `operator`, `ask`, `external`, `pid`, `queue`, `todo`, or `detach: true`. Send BESIDE `todos`/`update`: one call is one write; an unresolvable wait writes neither. | 168 |
| `wait_on` subtree (top-level and `todos[]` copy, ×2) | Your row, quoted exactly as the list shows it. | Your row, quoted exactly as shown. | 24 |
| `wait_on` subtree (top-level and `todos[]` copy, ×2) | Another row of THIS board, by its exact `content`: a name matching no row is refused, and a row that would wait its own way back is refused. | Another row of THIS board, by its exact `content`; unknown names and self-waits are refused. | 96 |
| `wait_on` subtree (top-level and `todos[]` copy, ×2) | A job's handle (`j…`) or its name in `job_list`; on a Claude Code seat, also one of its own background task ids (`b…`, `k…`) — quiet until you report it done with `task_done`. | A job handle (`j…`) or its `job_list` name; on a Claude Code seat, also its background task id (`b…`, `k…`), quiet until `task_done`. | 88 |
| `wait_on` subtree (top-level and `todos[]` copy, ×2) | A monitor, by the `name` it was armed under: the row is quiet until it fires or ends. | A monitor `name`; the row is quiet until it fires or ends. | 54 |
| `wait_on` subtree (top-level and `todos[]` copy, ×2) | A merge-queue row, by the id `queue` with `action: "enqueue"` answered (`m-…`): the row waits on that branch landing. | A merge-queue row id (`m-…`) from `queue enqueue`; waits on that branch landing. | 78 |
| `wait_on` subtree (top-level and `todos[]` copy, ×2) | Ask a SESSION a question and wait on its answer. The room holds the ask and nags the peer's own board until it answers, so the row is released by `room`'s `answer` (or `decline`) and by nothing else - not by chat, not by a timeout: a peer that stopped is escalated to the operator, never settled. The same question asked twice is one ask. | Ask a SESSION and wait on its answer. Only `room` `answer`/`decline` releases the row — never chat or a timeout; a stopped peer escalates to the operator. A repeated question is one ask. | 300 |
| `wait_on` subtree (top-level and `todos[]` copy, ×2) | The peer: a top-level session's id or handle on this host. Not a subagent, the operator, or yourself. | The peer: a top-level session id or handle on this host. Not a subagent, operator, or yourself. | 12 |
| `wait_on` subtree (top-level and `todos[]` copy, ×2) | Where to ask. Omit for the room `say` would use (your project's, or `host` with no project). The peer must be able to see it. | Where to ask; omit for the room `say` would use (project, or `host` with none). The peer must see it. | 48 |
| `wait_on` subtree (top-level and `todos[]` copy, ×2) | The question, in your own words. It is said as a message addressed to the peer, and the row keeps it. | The question in your words, sent as a message to the peer; the row keeps it. | 50 |
| `target` | A child of yours instead of your own board, by the id `task` handed back: an upsert of your rows there, never a replace — its own rows, the operator's and every other author's are untouched. | A child's board instead of your own, by the `task` id: upserts your rows there, never replaces; its own rows, the operator's and others' stay untouched. | 40 |
| `task_done` | Background tasks of YOUR OWN that ended, by id (`b…`, `k…`) — a Claude Code seat's, which nothing here can see end. Their waits come off the rows, and those rows are asked about again. Rides with `update` in one write. | Background tasks of YOUR OWN that ended, by id (`b…`, `k…`) from a Claude Code seat. Their waits come off the rows and those rows are re-asked; rides with `update` in one write. | 43 |


### task — delegation; roles/doors middle is runtime operator data and stays

**Measured:** 7,760 bytes total (2,620 description + 5,053 parameters) → **5,927 bytes** (2,047 + 3,793); **saves 1,833 bytes (~458 tokens, 23.6%)**.

Only the static head and tail are rewritten; the configured roles + model-door middle is operator data and is left byte-for-byte (lint skips it via `description_to_lint`). Parameter trims apply to the shared `task`/`task_start` argument set (both schemas, so `task_start` saves them too).

| description | current text | proposed text | bytes saved |
|---|---|---|---:|
| head (before configured roles/doors) | Start a subtask in a subagent. Give `prompt` (the subtask); optionally `role` to pick the subagent's profile, `access` to narrow it BELOW your own permissions (`read-only` for a survey that must not write; or `no-write`, `no-exec`, `no-network`), `where` (`host`, the default, or `firecode` for a VM), and `model` to run the child on a different model than yours (`local`, or `PROVIDER/MODEL` — an unknown name or a missing key is refused at the spawn, naming the fix). A subagent inherits your permissions and can only be given less, never more. This returns as soon as the subagent has STARTED, with a handle — a subagent is minutes of work and this call does not wait for it, so the rest of your calls run while it does.  | Start a subagent subtask. Give `prompt`; optionally `role` (permitted roles below), `access` (narrow below your permissions: `read-only`, or comma-separated `no-write`, `no-exec`, `no-network`; never widens), `where` (`host` default, `firecode` VM, or `host:NAME`), and `model` (`local` or `PROVIDER/MODEL`; unknown names refuse at spawn). Returns at once with a handle while the child runs.  | 336 |
| tail (after configured roles/doors) | Its completion reaches you automatically — when your current turn ends, or at once if a todo row needs it or wake is "now". `task_result` shows its state or re-reads its answer. When the work is in ANOTHER repository than the one this session is in, give `worktree`: the child then opens in that tree, its own project read-write with no card, instead of in yours, where every file of its work would be outside its view. **A child that writes code must be told, in its prompt, to END with the repository's own format check (`sh scripts/check-fmt.sh &lt;the ref it was cut from&gt;` in this tree)**: code a child has written, built and TESTED can still be unformatted, because `cargo fmt` is in no brief and CI's `Format (the files this change touches)` job is the only thing that reads it. The same one line goes for `cargo test --workspace --no-run` when the child changes a type's SHAPE — one change reaches callers in crates the child never ran. | Its completion reaches you automatically — when your current turn ends, or at once if a todo row needs it or wake is "now". `task_result` shows its state or re-reads its answer. When the work is in ANOTHER repository, give `worktree`: the child opens there as its own project, read-write with no card, and that repository's main checkout is readable; in yours every file of its work would be outside its view. **A child that writes code must be told to END with the repository's own format check (`sh scripts/check-fmt.sh &lt;the ref it was cut from&gt;` in this tree)**, and `cargo test --workspace --no-run` when it changes a type's SHAPE: a tested child can still be unformatted or break callers it never ran. | 237 |

The roles/doors middle between head and tail is unchanged (it is read from `Config` at open; ~947 bytes in the sample row's description).

| parameter description | current text | proposed text | bytes saved |
|---|---|---|---:|
| `access` | Narrow the subagent below your own permissions: `read-only` (no write, exec or network), or any of `no-write`, `no-exec`, `no-network`, comma-separated. Omit to inherit yours unchanged. Cannot widen. **`read-only` removes `bash`, so a child asked to review a branch cannot run `git status` or `git diff` and judges from the files alone — for a reviewer pass `no-write` instead**, which keeps the shell and takes only the pen. | Narrow below your own permissions: `read-only` (no write, exec or network), or comma-separated `no-write`, `no-exec`, `no-network`. Omit to inherit; never widens. **`read-only` removes `bash`, so a reviewer cannot run `git status` or `git diff`; pass `no-write` instead** to keep the shell. | 137 |
| `where` | `host` (the default: your own boundary), `firecode` (a VM: a copy of this workspace, permission checks off inside, so a child there asks nobody), or `host:NAME` — a machine the operator declared for this box, where the child's tools (bash, read, write, jobs) run over ssh while its model connection stays here. Call `hosts` to see which machines are declared, and `hosts {probe: true}` to see which is least loaded. Placement never changes permissions. | `host` (default: your own boundary), `firecode` (a VM copy of this workspace, permission checks off inside), or `host:NAME` (a declared machine: tools run over ssh, model stays here). Call `hosts` to list machines and `hosts {probe: true}` for load. Placement never changes permissions. | 168 |
| `verify` | With `where: firecode`: a shell command firecode runs in the child's project AFTER the child finishes and before its VM stops - the e2e or test command that says whether the work is done. Its exit status is the verdict, reported in the child's answer with its log; the child is told nothing it can fake. Refused without `where: firecode`. | With `where: firecode`: a shell command run in the child's project AFTER it finishes and before the VM stops; its exit status is the verdict, reported with its log. Refused otherwise. | 155 |
| `repo` | With `where: firecode`: the repository the VM copies, relative to the session root or absolute. A VM holds one repository, so it is required when the session root holds several. Refused without `where: firecode`. | With `where: firecode`: the repository the VM copies (relative or absolute). Required when the session root holds several; refused otherwise. | 71 |
| `worktree` | The tree the child works in, when the work is in ANOTHER repository than the one this session is in: a checkout that already exists (absolute, or relative to the session root), or a path that is not there yet, to be created as a worktree of `repository` on `branch`. The child opens there as its own project, read-write with no card, and that repository's main checkout is readable. Refused with a VM placement, which works on a copy. | For work in ANOTHER repository: an existing checkout (absolute or relative to the session root) or a path to create as a worktree of `repository` on `branch`. The child opens there as its own project, read-write with no card; the main checkout is readable. Refused with a VM placement. | 149 |
| `repository` | With `worktree`, when that path is to be CREATED: the repository to cut it from, relative to the session root or absolute. The runner creates the worktree before the child starts, and refuses a path that is already there. | With `worktree` to CREATE: repository to cut from (relative or absolute); refuses a path that already exists. | 112 |
| `branch` | With `worktree` and `repository`: the branch the created worktree is cut on. Omit for `agent/&lt;slug&gt;`. | With `worktree` and `repository`: branch to cut on. Omit for `agent/&lt;slug&gt;`. | 25 |
| `model` | Run the child on a different model than yours (`local`, or `PROVIDER/MODEL` — an unknown name or a missing key is refused at the spawn, naming the fix). | Run the child on another model: `local` or `PROVIDER/MODEL`; unknown names refuse at spawn. | 63 |
| `slug` | A short name for the child (letters, digits, `-`), your word for the work — `task_result`, `task_message` and `job_kill` take it in place of the handle. Defaults to a derivation from the prompt; made unique among your subagents. | A short child name (letters, digits, `-`) accepted by `task_result`, `task_message` and `job_kill` in place of the handle; defaults to a unique derivation from the prompt. | 59 |
| `wake` | `later` says you do not need waking for it: the answer is shown at your next turn and a `wait` does not hold on it. `now`: the moment it finishes, even mid-turn. Absent (the default): its end wakes you. | `later`: no wake needed — answer shows at your next turn and `wait` does not hold on it. `now`: wake the moment it finishes, even mid-turn. Absent: its end wakes you. | 34 |
| `skills` | Skills this child is STARTED with: each body is preloaded into its prompt, on top of the index every session gets. A name that matches nothing is refused before the child starts. | Skills preloaded into this child's prompt in addition to the index; an unknown name refuses before the child starts. | 62 |
| `perimeter` | The `[perimeter.&lt;name&gt;]` table this child is started on, from `leticode.toml`. A child starts from YOUR perimeter and may only narrow it; anything wider than you hold is the operator's answer and not yours, so ask with `widen`. | `[perimeter.&lt;name&gt;]` from `leticode.toml`; the child starts from YOUR perimeter and may only narrow it. Wider access needs `widen` (a card for the operator). | 70 |
| `widen` | What this child needs BEYOND your own perimeter, and why. A child starts from your perimeter and may only narrow it, so anything here that you do not already hold is put to the operator as a card - even at allow-all, because widening a perimeter is not a mode's call. Granted, it lands on that child only; its own children inherit at most it. | What the child needs BEYOND your perimeter, and why; anything you do not already hold goes to the operator as a card, even at allow-all. Applies only to this child; its own children inherit at most it. | 141 |
| `widen.secrets` | Named secrets it may carry. The names are `github`. | Named secrets it may carry: `github`. | 14 |


### monitor — the cross-turn watch surface

**Measured:** 7,183 bytes total (1,784 description + 5,295 parameters) → **4,701 bytes** (957 + 3,650); **saves 2,482 bytes (~620 tokens, 34.6%)**.

The description keeps every watch kind (the `the_description_names_every_condition_in_the_schema` test requires each backticked name). Parameter descriptions carry most of the size and are rewritten one-for-one.

| description | current text | proposed text | bytes saved |
|---|---|---|---:|
| full description | Watch one condition ACROSS turns and be told when it fires — unlike `job_wait`, which blocks inside this turn. Give `name` (yours, and only one monitor may hold a name at a time) and exactly one of: `job` (a job leaving the running state), `scope` (a cgroup emptying), `path` (a file or directory appearing, vanishing, or changing size or modification time), `port` (a loopback TCP port becoming listenable, or with `port_state: "closed"`, stopping), `timer_ms` (a timer), `command` (a command exiting — a health check, not a place to run work; with `until: true` it is re-run until it exits 0, every `every_s` seconds), `pid` (a process, by pid — resolved to its start time now, so a reused pid is not it) or `process` (every process of this user whose command line contains the string, found ONCE now — this daemon, its ancestors and its protected processes are removed before matching, so it cannot find itself — and then watched by pid and start time until all are gone; `pkill` lists the same set) or `github` (a pull request or issue, through the operator's `gh`: closed, merged, its checks finishing, a review, a new comment, or CodeRabbit's review). Optionally `owner` to say which scope reaps it (`turn`, `session` — the default — or a named scope that already exists), `ttl_ms`, which is capped, and `repeat`; `action: "renew"` extends it and `action: "retire"` ends it. On a placed session `pid` and `process` watch that machine's processes, resolved and polled there. Or `plugin` — a condition a layer answers (`{"plugin": "coderabbit", "args": {"pr": "o/r#24"}}`), whose look, interval and firing are the layer's. `job_list` shows every monitor, who declared it, how long it has left, and for the ones that ended, which of the four endings it was and why. | Watch one condition ACROSS turns and be told when it fires — unlike `job_wait`, which blocks in this turn. Give `name` (one monitor per name) and exactly one of: `job` (a job leaving the running state), `scope` (cgroup empty), `path` (appear, vanish, or change size/mtime), `port` (loopback TCP listen, or with `port_state: "closed"`, stop), `timer_ms`, `command` (exits; a health check, not work; with `until: true` re-runs every `every_s` seconds), `pid` (by pid, pinned to start time), `process` (command-line match found once now, watched until gone; `pkill` lists the set), `github` (a PR or issue via `gh`), or `plugin` (a layer's condition with `args`). Optionally `owner` (which scope reaps it: `turn`, `session` default, or a named scope), `ttl_ms` (capped), and `repeat`; `action: "renew"` extends it, `action: "retire"` ends it. On a placed session `pid`/`process` watch that machine. `job_list` shows monitors, owners, time left, and outcomes. | 837 |
| parameter description | current text | proposed text | bytes saved |
|---|---|---|---:|
| `name` | What to call this monitor. One monitor may hold a name at a time; a second under the same name is refused, not replaced. | Monitor name; one live monitor per name (a duplicate is refused, not replaced). | 41 |
| `action` | `watch` (the default) declares it, `renew` extends its ttl, `retire` ends it. | `watch` (default) declares, `renew` extends ttl, `retire` ends. | 14 |
| `job` | Watch this job id leave the running state. | Job id to watch leave the running state. | 2 |
| `scope` | Watch this scope's cgroup empty: `turn`, `session`, or a named scope. | Scope cgroup to watch empty: `turn`, `session`, or a named scope. | 4 |
| `path` | Watch this path, relative to the workspace, appear, vanish, or change size or modification time. | Workspace-relative path to watch appear, vanish, or change size/mtime. | 26 |
| `port` | Watch this TCP port on the loopback interface. There is no host argument; it is always this machine. | Loopback TCP port; always this machine. | 61 |
| `port_state` | `listening` (the default) fires when something starts listening; `closed` fires when nothing is. | `listening` (default) fires when listening starts; `closed` fires when nothing is. | 14 |
| `timer_ms` | Watch a timer: fire after this many milliseconds. With repeat, it fires every interval. | Timer fire delay in milliseconds; with `repeat` fires every interval. | 18 |
| `pid` | Watch one process leave, by pid. Resolved to (pid, start time) now; this daemon and its ancestors are refused. On a placed session the pid is that machine's, resolved and polled there. | Process pid to watch leave (resolved now to pid + start time; never this daemon or ancestors). On a placed session, that machine's pid. | 49 |
| `process` | Watch every process of this user whose command line contains this string leave. Found once, now, never including this daemon or its ancestors; then watched by handle. Fires when all are gone. On a placed session the string matches that machine's processes, and the watch polls that machine. | Match every process of this user whose command line contains this string now (never this daemon/ancestors), then watch by handle until all are gone. On a placed session, matches there. | 106 |
| `command` | Watch a command: it runs ONCE, and the news is that it exited — whatever the code, and nothing polls it again. A health check, not a place to run work. The line runs through a shell (`sh -c`), so loops, pipes and quotes work, with THIS session's PATH and environment, so a bare `ssh` is the binary your `bash` would run. This call probes it for two seconds: a line that could not run at all fails HERE with its exit code and stderr tail. A line that has already exited by then is over, so its exit is not news — for a condition that is not true YET (`ssh host 'test -f X'`, a lock, a file a job will write) give `until: true` instead. | Command watched for exit: runs ONCE, whatever the code; nothing polls it again. Runs via `sh -c` with THIS session's PATH/env (a bare `ssh` uses your binary). Probed for two seconds: a line that cannot run fails HERE with exit code and stderr tail; one that already exited is over. For a condition not yet true, use `until: true`. | 308 |
| `until` | `command` only. `true` re-runs the line until it exits 0 — every `every_s` seconds, for as long as this monitor's ttl holds — and fires on that exit 0. A non-zero exit is then "not yet", not a failure; a 126/127 (the program is not there) ends the watch as broken, because no later attempt changes that. Without it the line runs once. | `command` only: `true` re-runs every `every_s` until exit 0, for this monitor's ttl; non-zero is "not yet"; 126/127 ends the watch as broken. Without it, runs once. | 174 |
| `every_s` | How often an `until: true` command is re-run, in seconds: 20 by default, no less than 5, because every attempt is a process (and a remote check a connection). Says nothing without `until`. | Seconds between `until: true` runs: default 20, min 5 (each run is a process/connection). Ignored without `until`. | 74 |
| `github` | Watch a GitHub pull request or issue through the operator's `gh`: {"url": "https://github.com/OWNER/REPO/pull/N", "until": "closed"\|"merged"\|"checks"\|"review"\|"comment"\|"coderabbit"} (or `repo` with `pr`/`issue` instead of `url`); `until` may be a list — ONE watch per pull request, one look, for all of them: a second watch on the same one is refused — optionally `every_s` (how often it looks, default 90, at least 30). A review, comment or CodeRabbit pass counts only after the watch is armed; a state already true (merged, checks done) fires at once. Lives a day by default, up to a week; with `repeat` it fires again for the next one (the next push's checks, the next review). | Watch a PR or issue via the operator's `gh`: `{url\|repo+pr\|repo+issue, until, every_s?}`. `until` is one or a list of `closed\|merged\|checks\|review\|comment\|coderabbit`. ONE watch per PR; a duplicate is refused; `every_s` default 90, min 30. Events count only after arming; an already-true state fires at once. Default one day, max one week; `repeat` re-arms for the next event. | 327 |
| `plugin` | Watch a condition a plugin layer answers: the name after `condition_` in its export (a layer exporting `condition_coderabbit` is armed with `"plugin": "coderabbit"`). `args` is handed to its hook, and the layer decides what to look at, how often, and what a firing is — see the `plugin_hooks` tool for the contract. | A plugin condition by its `condition_&lt;name&gt;`; `args` goes to its hook, which chooses the look, interval and firing (see `plugin_hooks`). | 185 |
| `args` | plugin: the arguments the condition's hook is handed, in its own vocabulary, e.g. {"pr": "o/r#24"}. | `plugin` arguments in the hook's vocabulary, e.g. `{"pr": "o/r#24"}`. | 30 |
| `owner` | Which scope reaps this monitor: `turn`, `session` (the default), or the name of a scope that already exists. | Scope that reaps this monitor: `turn`, `session` (default), or an existing named scope. | 21 |
| `ttl_ms` | How long it watches before it expires without firing. Capped; a larger value is refused rather than quietly reduced. | Watch lifetime in ms before expiry; capped (a larger value is refused). | 45 |
| `repeat` | Continuous rather than one-shot: after it fires it re-arms and keeps watching for the next occurrence (a path changing again, a port flapping, a timer on an interval). A one-shot monitor settles the first time its condition is met. | Re-arm after firing and watch again; default one-shot settles at the first condition. | 146 |


### bash — the shell and its follow-up surface

**Measured:** 6,918 bytes total (3,618 description + 3,207 parameters) → **5,002 bytes** (2,778 + 2,133); **saves 1,916 bytes (~479 tokens, 27.7%)**.

The foreground-sentence and the memory-default sentence are composed at runtime (`foreground_sentence`, `default_sentence`) and are left untouched; only the static prose around them is rewritten, keeping the exact tested substrings (`Do not build your own clock`, `sleep`, `DELIVERED`, `compiler, linker or build driver`, `REFUSED before it starts`, `` `memory` on the call ``, `[memory] default`, `tmux` clauses).

| description | current text | proposed text | bytes saved |
|---|---|---|---:|
| static segment | Run a shell command in the session's workspace and return its output. Give `command`; optionally `cwd` (relative to the workspace), `timeout_ms`, `slug` and `background: true` to start it and return immediately.  | Run a shell command in the session's workspace and return its output. Give `command`; optional `cwd` (relative to workspace), `timeout_ms`, `slug`, `background: true`, `wake`, `scope`, `memory`.  | 17 |
| static segment |  Every run is a job with an id: output is capped inline and the rest is read with `job_output`. A background job's completion is not something you wait for:  |  Every run is a job id: output is capped inline, rest via `job_output`. A background job's completion is not waited for:  | 36 |
| static segment |  **Give `slug` when the job is one a person will want to recognise** (`release-build`, `fold-tests`): your own name for the work, which is what the transcript calls this job and what the jobs pane draws beside the id — and never a restatement of the command. Leave it out when you have no name and none is invented for you. **So do not build your own clock:** `sleep 200`, a `tail -f` of a log, a `until … ; do sleep 5; done` — every one of them is the same mistake in a different spelling, and each spends the wait twice: it cannot end early when the work finishes in twenty seconds, and it cannot be ended cleanly when it fails. A job is stopped with `job_kill`. Every process lands in a cgroup owned by a scope, so a foreground command dies with the turn and a background one with the session unless you name a `scope`. Do not match processes by pattern in a command — a shell pkill, pgrep or a `while ... sleep` wait loop — those match the process running them: `job_kill` and `job_wait` take a job id, which no pattern can match. When this session has a boundary, the command runs in a filesystem view rooted at the workspace: a path outside that view is absent rather than denied, and a result that says a path is not in the view is a fact about the boundary, not about whether anything is there — asking again with a different spelling will not reach it. Every command runs under a memory cap and is killed alone if it reaches it; set `memory` for builds and tests (e.g. "4G"). **A password or token never goes through this call's text or its output.** `letibot-secret ask --for "what uses it"` raises a masked card at the operator and prints the value on stdout, which is how a secret gets into a command: `letibot-secret ask --for 'sudo on lubuntu1-3' \| ssh lubuntu1 'sudo -S -p "" apt-get -y upgrade'`. A local `sudo`, an `ssh` password or passphrase and a `git` credential prompt ask that way by themselves. **`tmux` here is the SESSION's own server, not the operator's:** `TMUX_TMPDIR` names a directory of this session's, so `tmux ls` shows the panes this session started and `tmux kill-server` ends only those - the operator's server, and every window on it, is out of reach from a command here. |  **Give `slug`** when a person should recognise the job (`release-build`): it labels the transcript and jobs pane and is accepted by `job_output`, `job_kill` and `job_wait`; never restate the command, and omit it for none. **Do not build your own clock:** no `sleep`, `tail -f` or `until …; do sleep …` wait loop — the completion arrives anyway, and a loop cannot end early or fail cleanly. Stop a job with `job_kill`. Every process is in a cgroup scope: foreground dies with the turn, background with the session unless you name a `scope`. Do not match processes by pattern in a command (shell `pkill`/`pgrep`/wait loop): they match themselves; `job_kill` and `job_wait` take a job id. In a bounded session commands run in a view rooted at the workspace: an outside path is absent rather than denied, and asking again another way will not reach it. Every command has a memory cap and is killed alone at it; set `memory` for builds/tests (e.g. "4G"). **A password or token never goes through this call's text or its output.** `letibot-secret ask --for "what uses it"` raises a masked operator card and prints the value, feeding a command; local `sudo`, ssh password/passphrase and git credential prompts ask the same way. **`tmux` here is the SESSION's own server, not the operator's:** `TMUX_TMPDIR` is this session's, `tmux ls` shows its panes, and `tmux kill-server` ends only those — the operator's server is out of reach. | 789 |

Unchanged dynamic sentences: `foreground_sentence` (60 s / timeout / interrupt wording) and `default_sentence` (memory default in force + build-refusal wording).

| parameter description | current text | proposed text | bytes saved |
|---|---|---|---:|
| `cwd` | Directory to run in, relative to the workspace root. Defaults to the root. | Directory to run in, relative to workspace root; default root. | 12 |
| `timeout_ms` | A deadline: past it the command is killed and the result says so. Without it there is no deadline: a run still going at 60s is moved to the background instead of killed. Ignored when background is true, and a background job has no deadline of its own: `job_extend` gives it one. A command you expect to take over a minute belongs in the background (`background: true`, its completion is delivered to you) rather than behind a raised timeout_ms. | Deadline in ms; past it the command is killed and the result says so. Without it a run still going at 60s moves to the background. Ignored with `background: true` (use `job_extend` for a deadline). Prefer `background: true` for work over a minute. | 197 |
| `background` | Start the command and return its job id at once instead of waiting. **It has no deadline of its own**: it runs until it ends, until `job_kill`, or until the dead check ends it — no output and no CPU for `[exec] job_dead_after_seconds` (thirty minutes by default), which is how a wedged run is told from a silent build. A hard deadline can be given to it afterwards with `job_extend`, `job_output` reads what it has written, and its completion reaches you on its own. `letibot --restart` keeps it running, except in a VM. **A `nohup …` line inside a job does not outlive the job**: the end ends the job's process tree, and `nohup` only ignores SIGHUP. Measured: `setsid nohup …` — a session of its own — does survive it, which is the way to leave a daemon running from inside a job. | Start and return the job id at once instead of waiting. No deadline of its own: runs until it ends, `job_kill`, or the dead check (no output/CPU for `[exec] job_dead_after_seconds`, 30 min default). `job_extend` adds a deadline; `job_output` reads output; completion arrives on its own. `letibot --restart` keeps it running except in a VM. A `nohup …` line does not outlive the job; `setsid nohup …` does. | 382 |
| `wake` | With background: `later` says you do not need waking for it, so the result is shown at your next turn and a `wait` does not hold on it; use it for a server you leave running. `now`: the moment it ends, even mid-turn. Absent (the default): its end wakes you. | With `background`: `later` shows the result at your next turn and `wait` does not hold on it (for a server left running); `now` wakes the moment it ends, even mid-turn. Absent: its end wakes you. | 62 |
| `slug` | A short name for this job, in your own words — `release-build`, `fold-tests`. It is what the transcript calls this job (and what the jobs pane reads beside the job id), and what `job_output`, `job_kill` and `job_wait` accept in place of the id. It is your stated intent for the work and never a restatement of the command; omit it when you have no name, and no name is derived from the command line. | Short job name (`release-build`): transcript/jobs-pane label, accepted by `job_output`, `job_kill` and `job_wait` instead of the id; never a restatement of the command. Omit for none. | 218 |
| `scope` | Which scope owns the process: `turn` (dies at the end of this turn), `session` (dies with the session), or `explicit` (survives the session; requires `scope_name`). | Scope that owns the process: `turn` (dies with turn), `session` (dies with session), or `explicit` (survives session; needs `scope_name`). | 26 |
| `scope_name` | Names an `explicit` scope so it can be listed and ended later. | Name for an `explicit` scope, so it can be listed and ended later. | -4 |
| `memory` | The memory cap for this command: a size (`512M`, `4G`) or a fraction of what is free when it starts (`0.25`, `25%`). Omitted, the command runs under 64 MiB — the built-in default. Up to 50% of what is free is granted at once; more than that — or `uncapped` — is put to the operator as a question first, and the command does not start unless they agree. A result says so when the command was killed at its cap or came near it. | Memory cap: size (`512M`, `4G`) or fraction of free memory at start (`0.25`, `25%`). Up to 50% free is granted at once; more, or `uncapped`, asks the operator first and does not start unless they agree. The result says when killed at or near the cap. | 181 |


### task_start — worktree placement before spawn

**Measured:** 5,999 bytes total (1,233 description + 4,673 parameters) → **4,749 bytes** (930 + 3,726); **saves 1,250 bytes (~312 tokens, 20.8%)**.

Head/tail rewritten; parameter trims are the shared `task` set plus the worktree-specific args.

| description | current text | proposed text | bytes saved |
|---|---|---|---:|
| full description | Arrange a subagent's placement BEFORE it spawns it: create a git worktree for the child, then start it in that worktree. Give `prompt` (the subtask); optionally `role`, `access`, `where` and `model` exactly as `task` takes them, plus `base` (the ref the branch is cut from, default the repo's current HEAD), `slug` (the worktree and branch name, default derived from the prompt), and `main_tree` (work in the main checkout instead of a fresh worktree — the exception, off by default). By default the child works in a fresh worktree named `agent-&lt;slug&gt;` — beside the repository in its project's `worktrees` folder when it lives in one (`~/Projects/x/x`, or an org folder of several), in `.claude/worktrees` otherwise — on branch `agent/&lt;slug&gt;`, sharing the main tree's cargo build cache; a path that already exists is refused by name and nothing is spawned. The branch is the deliverable and is NEVER pushed — it is to be landed by a merge queue. A child in the wrong PLACE is corrected with `task_message`, not killed: killing is for wrong work. Its completion reaches you automatically — when your current turn ends, or at once if a todo row needs it or wake is "now". `task_result` shows its state or re-reads its answer. | Arrange a subagent's placement BEFORE spawn: create a git worktree, then start it there. Give `prompt`; optionally `role`, `access`, `where`, `model` as for `task`, plus `base` (ref cut from, default HEAD), `slug` (worktree/branch name, derived from prompt), `main_tree` (use the main checkout; the exception), `worktree`, `branch` and `repo`. By default the child gets a fresh worktree `agent-&lt;slug&gt;` — under the project's `worktrees` folder when the repository lives in one, else `.claude/worktrees` — on branch `agent/&lt;slug&gt;`, sharing the main tree's cargo build cache; an existing path refuses by name and spawns nothing. The branch is NEVER pushed; a merge queue lands it. Correct a child in the wrong PLACE with `task_message`, not killing. Its completion reaches you automatically — when your current turn ends, or at once if a todo row needs it or wake is "now". `task_result` shows its state or re-reads its answer. | 303 |
| parameter description | current text | proposed text | bytes saved |
|---|---|---|---:|
| `access` | Narrow the subagent below your own permissions: `read-only` (no write, exec or network), or any of `no-write`, `no-exec`, `no-network`, comma-separated. Omit to inherit yours unchanged. Cannot widen. **`read-only` removes `bash`, so a child asked to review a branch cannot run `git status` or `git diff` and judges from the files alone — for a reviewer pass `no-write` instead**, which keeps the shell and takes only the pen. | Narrow below your own permissions: `read-only` (no write, exec or network), or comma-separated `no-write`, `no-exec`, `no-network`. Omit to inherit; never widens. **`read-only` removes `bash`, so a reviewer cannot run `git status` or `git diff`; pass `no-write` instead** to keep the shell. | 137 |
| `where` | `host` (the default: your own boundary), `firecode` (a VM: a copy of this workspace, permission checks off inside, so a child there asks nobody), or `host:NAME` — a machine the operator declared for this box, where the child's tools (bash, read, write, jobs) run over ssh while its model connection stays here. Call `hosts` to see which machines are declared, and `hosts {probe: true}` to see which is least loaded. Placement never changes permissions. | `host` (default: your own boundary), `firecode` (a VM copy of this workspace, permission checks off inside), or `host:NAME` (a declared machine: tools run over ssh, model stays here). Call `hosts` to list machines and `hosts {probe: true}` for load. Placement never changes permissions. | 168 |
| `verify` | With `where: firecode`: a shell command firecode runs in the child's project AFTER the child finishes and before its VM stops - the e2e or test command that says whether the work is done. Its exit status is the verdict, reported in the child's answer with its log; the child is told nothing it can fake. Refused without `where: firecode`. | With `where: firecode`: a shell command run in the child's project AFTER it finishes and before the VM stops; its exit status is the verdict, reported with its log. Refused otherwise. | 155 |
| `model` | Run the child on a different model than yours (`local`, or `PROVIDER/MODEL` — an unknown name or a missing key is refused at the spawn, naming the fix). | Run the child on another model: `local` or `PROVIDER/MODEL`; unknown names refuse at spawn. | 63 |
| `base` | The ref the branch is cut from. Defaults to the repo's current HEAD. | Ref the branch is cut from; default the repo's current HEAD. | 8 |
| `slug` | The slug the worktree and branch are named by. Defaults to a derivation from the prompt. | Slug naming the worktree and branch; default derived from the prompt. | 19 |
| `worktree` | Where to put the tree, when the default place is not wanted: an absolute path, or one relative to the session root. A path that is already there must be a checkout, and is used as it stands (its own branch and HEAD, nothing created); one that is not there is cut as a worktree of `repo` on `branch`. | Where to put the tree when the default place is not wanted: absolute or relative to the session root. An existing path must be a checkout and is used as it stands (own branch/HEAD, nothing created); a missing path is cut as a worktree of `repo` on `branch`. | 42 |
| `branch` | The branch the created worktree is cut on. Defaults to `agent/&lt;slug&gt;`. | Branch the created worktree is cut on; default `agent/&lt;slug&gt;`. | 8 |
| `repo` | The repository to work in, when it is not the one the session root is in (a session above its repositories names one). Relative to the session root, or absolute. | Repository to work in when it is not the one the session root is in (a session above its repositories names one); relative or absolute. | 26 |
| `wake` | `later` says you do not need waking for it: the answer is shown at your next turn and a `wait` does not hold on it. `now`: the moment it finishes, even mid-turn. Absent (the default): its end wakes you. | `later`: no wake needed — answer shows at your next turn and `wait` does not hold on it. `now`: wake the moment it finishes, even mid-turn. Absent: its end wakes you. | 34 |
| `skills` | Skills this child is STARTED with: each body is preloaded into its prompt, on top of the index every session gets. A name that matches nothing is refused before the child starts. | Skills preloaded into this child's prompt in addition to the index; an unknown name refuses before the child starts. | 62 |
| `perimeter` | The `[perimeter.&lt;name&gt;]` table this child is started on, from `leticode.toml`. A child starts from YOUR perimeter and may only narrow it; anything wider than you hold is the operator's answer and not yours, so ask with `widen`. | `[perimeter.&lt;name&gt;]` from `leticode.toml`; the child starts from YOUR perimeter and may only narrow it. Wider access needs `widen` (a card for the operator). | 70 |
| `widen` | What this child needs BEYOND your own perimeter, and why. A child starts from your perimeter and may only narrow it, so anything here that you do not already hold is put to the operator as a card - even at allow-all, because widening a perimeter is not a mode's call. Granted, it lands on that child only; its own children inherit at most it. | What the child needs BEYOND your perimeter, and why; anything you do not already hold goes to the operator as a card, even at allow-all. Applies only to this child; its own children inherit at most it. | 141 |
| `widen.secrets` | Named secrets it may carry. The names are `github`. | Named secrets it may carry: `github`. | 14 |


### room — tagged queues; mostly enum structure

**Measured:** 3,490 bytes total (779 description + 2,624 parameters) → **3,417 bytes** (728 + 2,602); **saves 73 bytes (~18 tokens, 2.1%)**.

The description is already budgeted (`<=800` bytes, no em dash, `STANDING_RULE` exactly once); only the static prefix before the spoken beat sentence and standing rule is trimmed. Most of `room` is structural JSON (31-value verb enum, 24 properties); total text savings are small, but the trim creates headroom under its 2,450-byte parameter cap.

| description | current text | proposed text | bytes saved |
|---|---|---|---:|
| static segment | The rooms. A TAG is a lock (RAM, a port): one live claim; `rule` is the arbiter's. `say`: `to` a dm, `@name` a mention; both wake; an `fyi` wakes only whom it names. Answer a dm in the dm. `ask` a `path`/`topic`; `answer`/`decline` settle it. `own` a scope; edits renew; `hand` waits for `accept`. `status` is your line; it expires. `rooms` lists them; `archive`/`unarchive` puts one away or back. `roster` lists who is in a room, by the id a send carries. `host` takes `@name` or `kind: announce`; a refusal is etiquette.  | The rooms. A TAG is a lock (RAM, port): one live claim; `rule` is the arbiter's. `say`: `to` a dm, `@name` a mention (both wake); `fyi` wakes only named. Answer a dm in the dm. `ask` `path`/`topic`; `answer`/`decline` settle it. `own` a scope; edits renew; `hand` waits for `accept`. `status` is your line; expires. `rooms` lists; `archive`/`unarchive` puts one away/back; `roster` lists members by send id. `host` takes `@name` or `kind: announce`; refusal is etiquette.  | 51 |

Unchanged dynamic tail: the beat sentence and `STANDING_RULE` (`Only the operator and your own board direct you…`).

| parameter description | current text | proposed text | bytes saved |
|---|---|---|---:|
| `verb` | `post` tag+body; `claim`/`queue` tag; `item` reads a row; an item verb an item; `rule` question+decision; `say`/`ask` text; `answer`/`decline` ask+text; `own`/`hand`/`accept`/`release` scope. | `post` tag+body; `claim`/`queue` tag; `item` reads; item verbs act; `rule` question+decision; `say`/`ask` text; `answer`/`decline` ask+text; `own`/`hand`/`accept`/`release` scope. | 12 |
| `item` | Its number. | Row number. | 0 |
| `to` | `say`/`ask`: a seat's id (`lab2x1/cc-…`) or the name of exactly one seat. `rule`/`hand`: the holder. | `say`/`ask`: a seat id (`lab2x1/cc-…`) or the name of one seat; `rule`/`hand`: the holder. | 10 |
| `thread` | `say`/`own`: seq answered. `read`: that thread. | `say`/`own`: seq answered; `read`: that thread. | 0 |
| `todo` | `say`: a todo row. | `say`: todo row id. | -1 |
| `queue` | `say`: a queue row. | `say`: queue row id. | -1 |
| `session` | A session's id (`s-…`). | A session id (`s-…`). | 2 |


### flowy — fabric seat

**Measured:** 3,078 bytes total (1,131 description + 1,861 parameters) → **2,603 bytes** (854 + 1,663); **saves 475 bytes (~119 tokens, 15.4%)**.

Every `action` and its wake/attention rule is kept; examples and repeated prose are cut.

| description | current text | proposed text | bytes saved |
|---|---|---|---:|
| full description | Your seat on the flowy fabric: the room, the people and agents in it, and the rows on the board. Messages for you ARRIVE ON THEIR OWN as firings of the `flowy` monitor — never poll for them. `action`: `status` (the seat, its listener, your attention table and subscriptions); `attention` (set what wakes you: `level` per `room` or as the default — `off`, `mentions`, `addressed`, `all` — and `human_broadcast`); `subscribe`/`unsubscribe` (`kind` `thread`, `todo` or `artifact`, plus `id`: watch a conversation, a row's notes and moves, or any row for a change); `say` (`body` into `room`, default general; `to` names a seat or person, or one session of a seat as `seat/session` — how agents on the same project address each other; `thread` replies under a message id); `dm` (`to`, `body`); `read` (the `last` N messages of `room`, for the antecedents of a mention); `replay` (the `last` N spooled deliveries, for what arrived while you could not read); `artifact` (`id`, plus `offset` to continue a long body) reads one row's body in full — a memory or a skill. Chat is caveman: a measurement and a decision, three lines. | Your seat on the flowy fabric: the room, people, agents and board rows. Messages for you ARRIVE ON THEIR OWN as firings of the `flowy` monitor — never poll for them. `action`: `status` (seat, listener, attention table, subscriptions); `attention` (set what wakes you: `level` per `room` or default — `off`, `mentions`, `addressed`, `all` — and `human_broadcast`, `focus`); `subscribe`/`unsubscribe` (`kind` `thread`/`todo`/`artifact` plus `id`); `say` (`body` into `room`, default general; `to` a seat/person or `seat/session`; `thread` replies under a message id); `dm` (`to`, `body`); `read` (the `last` N messages of `room`, for a mention's antecedents); `replay` (the `last` N spooled deliveries); `artifact` (`id`, plus `offset`) reads one row's body in full — a memory or a skill. Chat is caveman: a measurement and a decision, three lines. | 277 |
| parameter description | current text | proposed text | bytes saved |
|---|---|---|---:|
| `room` | A room name, without the `#`. For `attention`: which room the level is for (omit to set the default). For `say`/`read`: which room; default `general`. | Room name without `#`. `attention`: room for the level (omit for default). `say`/`read`: room, default `general`. | 37 |
| `human_broadcast` | For `attention`: inside `addressed`, whether a person's message that names nobody wakes you. Default true. | For `attention` inside `addressed`: whether a person's unnamed message wakes you. Default true. | 11 |
| `focus` | For `attention`: the project everything is delivered from; elsewhere only what names you. `*` for every project the token reaches. | For `attention`: the project everything comes from; otherwise only what names you. `*` for every reachable project. | 15 |
| `id` | For `subscribe`/`unsubscribe`: the message id (thread) or row id (todo, artifact). For `artifact`: the row's id, as the fabric block lists it. | For `subscribe`/`unsubscribe`: thread message id or todo/artifact row id. For `artifact`: row id from the fabric block. | 23 |
| `body` | For `say`/`dm`: the text. Prose; backticks are safe here. | For `say`/`dm`: the text; prose, backticks safe. | 9 |
| `to` | For `say`: address it to a seat or person by name — or to ONE session of a seat as `seat/session` (the session's id or title; `flowy status` shows this session's own address), which reaches exactly that agent and nobody else on that seat. For `dm`: required. | For `say`: a seat/person name, or one session of a seat as `seat/session` (id or title; `flowy status` shows your address), reaching only that agent. Required for `dm`. | 92 |
| `offset` | For `artifact`: the byte to continue a long body at, as the cut line gives it. | For `artifact`: byte to continue a long body at, from the cut line. | 11 |


### notes — standing notes

**Measured:** 2,934 bytes total (1,180 description + 1,668 parameters) → **2,003 bytes** (731 + 1,186); **saves 931 bytes (~233 tokens, 31.7%)**.

Every action plus the near-copy gate is kept; parameter descriptions cut from sentences to clauses.

| description | current text | proposed text | bytes saved |
|---|---|---|---:|
| full description | The standing notes the harness reads into the system prompt and re-reads after every compaction. `action`: `list` (every note, with path, size and when last written), `read` (one note's text — give `name` for a project note or `path` as `list` reported it), `search` (a `query`, answered with the paths, line numbers and matching lines of every note that holds it — local and case-insensitive, and the door to use when the index in the prompt is not enough to tell you which note you want), `add` (create one), `append` (add to one that exists), `replace` (rewrite one that exists, reporting what it replaced). Writes go to this project's notes only, by bare `name`. `AGENTS.md` and the box-wide notes are the operator's. A write that would land as a near-copy of a note that already exists is refused and names it: grow that note instead, or, when this really is a different thing — another run, another question — write it with `distinct_from` (the note it is near) and `distinct` (one line on what makes it different). Write down what is worth keeping: something interesting, remarkable or surprising you would not want to rediscover — not a summary of what happened. | The standing notes the harness reads into the system prompt and re-reads after compaction. `action`: `list` (every note with path, size and last write), `read` (one note by `name`, or `path` from `list`), `search` (`query`: paths, line numbers and matching lines; case-insensitive), `add` (create), `append` (add to an existing note), `replace` (rewrite one, reporting what changed). Writes go to project notes only, by bare `name`; `AGENTS.md` and box-wide notes are the operator's. A near-copy write is refused and names the note: grow that note, or pass `distinct_from` and `distinct` (one line on what makes this different). Write what is worth keeping — interesting, remarkable or surprising, not a summary of what happened. | 449 |
| parameter description | current text | proposed text | bytes saved |
|---|---|---|---:|
| `name` | A note's name — the file stem, no path. For `add`/`append`/`replace` it is where the note lives; for `read` it resolves in the project notes first. | Note name (file stem, no path); for writes, where it lives; for `read`, resolved in project notes first. | 45 |
| `path` | For `read`: a note's path exactly as `list` reported it, when what you have is a path rather than a name. | For `read`: path exactly as `list` reported it. | 58 |
| `query` | For `search`: what to look for, matched case-insensitively against every line of every note. | For `search`: text matched case-insensitively on every line of every note. | 18 |
| `abstract` | For `add`/`append`/`replace`: one line saying what the note is about, shown first in the index the harness builds for a note that is too long to inject whole. Written into the note above its text; newlines are flattened to spaces. Without it the harness derives the note's first sentence. | For writes: one line shown first in an over-long note's index; stored above the text. Without it, the first sentence is derived. | 160 |
| `text` | For `add`/`append`/`replace`: the note's text — for `replace`, the whole new text. | For writes: the note text; for `replace`, the whole new text. | 23 |
| `distinct_from` | For a write the near-copy gate refused: the name of the note it says this one copies. With `distinct`, it is the claim that lets the note be written anyway. | For a near-copy refusal: the note this one copies; paired with `distinct` as the claim that allows the write. | 47 |
| `distinct` | For a write the near-copy gate refused: one line on what makes this note a different thing from the one in `distinct_from` — another run, another question, a decision that changed. Both halves are needed, and the claim is recorded in the notes commit beside the pair, so write the real reason. | For a near-copy refusal: why this differs from `distinct_from` (another run, question or changed decision). Both halves are needed and recorded in the notes commit. | 131 |


### fanout — many-host map

**Measured:** 2,887 bytes total (795 description + 2,005 parameters) → **2,219 bytes** (676 + 1,456); **saves 668 bytes (~167 tokens, 23.1%)**.

The description must stay under 800 bytes and keep `one row per host`, `never ran` and `deadline_s` (tests).

| description | current text | proposed text | bytes saved |
|---|---|---|---:|
| full description | Run one command on MANY hosts at once (map), and answer one row per host: its exit status, how long it took, the tail of its output — or why it never ran (no such host, a key that is not installed, a host that is down). `hosts` is a list of names from `hosts.toml` or an object mapping each host to its own command; `command` is the default when the list has none. `local` is this session's own box. The work is concurrent; a host that never answered is a row saying so, never a missing line. Every branch is a supervised job written to the process table. `deadline_s` kills a branch that outlives it, its row saying stopped: 600 s on a blocking call, none with `background: true`. `background: true` returns ONE handle at once; its settlement is the same per-host table, delivered on its own. | Run one command on MANY hosts at once (map), returning one row per host: exit status, duration, output tail — or why it never ran (no such host, missing key, host down). `hosts` is a list of names from `hosts.toml`, or an object of name → command; `command` is the default for list hosts. `local` is this box. Work runs concurrently; an unanswered host is a row saying so, never a missing line. Every branch is a supervised job in the process table. `deadline_s` kills an overrunning branch, its row saying stopped: default 600 s blocking, none with `background: true`. `background: true` returns one handle at once; its settlement is the same table, delivered on its own. | 119 |
| parameter description | current text | proposed text | bytes saved |
|---|---|---|---:|
| `hosts` | A list of host names, or an object of name → command (each host may run its own). Names come from the operator's `hosts.toml`; `local` is this session's own box. | Host names from `hosts.toml`, or an object mapping each name to its own command; `local` is this box. | 62 |
| `command` | The command both lists run; required when `hosts` is a list, ignored for hosts that name their own. | Default command for a host list; ignored for hosts with their own. | 33 |
| `deadline_s` | Seconds each branch may run before it is killed and its row says stopped. A blocking call defaults to 600, at most 3600; with `background: true` there is no default at all, because the work a job is for (a fuzz campaign, a cold build) is longer than any wall clock worth guessing. Seconds rather than milliseconds because a fanout's deadline is minutes. | Seconds each branch may run before killed (row says stopped): default 600 blocking, max 3600; none with `background: true`. | 230 |
| `background` | Start the branches and return one handle at once instead of waiting for the table. Its settlement — the same one-row-per-host table — reaches you on its own when the last branch ends; `job_output` reads the per-host progress meanwhile, and `job_kill` on the handle stops every branch on every host. | Return one handle at once instead of waiting for the table; settlement reaches you on its own, `job_output` reads progress, `job_kill` stops every branch on every host. | 134 |
| `cwd` | Where the commands run, on each host: absolute, or relative to the work directory this call made there (`&lt;host root&gt;/fanout-&lt;call&gt;`). | Where commands run on each host: absolute, or relative to the call's work directory (`&lt;host root&gt;/fanout-&lt;call&gt;`). | 19 |
| `lease` | Give each branch a block of ports from this session's lease ON ITS OWN HOST, outside that host's ephemeral range: `true` is one port, a number is that many. The block travels to the command as `LETIBOT_LEASE_PORT_FIRST`, `…_PORT_LAST`, `…_PORTS` and `…_PREFIX` — name the containers and compose projects you start under that prefix, and the teardown removes exactly those. Every block is released when the fanout ends (with `background: true`, when its last branch does). | Give each branch a block of ports from this session's lease on its host, outside the ephemeral range: `true` is one, a number that many. Exposed as `LETIBOT_LEASE_PORT_FIRST`, `LETIBOT_LEASE_PORT_LAST`, `LETIBOT_LEASE_PORTS` and `LETIBOT_LEASE_PREFIX`; name containers/compose projects under the prefix so teardown removes exactly those. Released when the fanout ends (or its last branch, with `background`). | 71 |


### queue — merge queue

**Measured:** 2,692 bytes total (1,080 description + 1,524 parameters) → **2,215 bytes** (822 + 1,305); **saves 477 bytes (~119 tokens, 17.7%)**.

All eight verbs and the "operator decides" rule are kept; the description test bound is <1,200 bytes.

| description | current text | proposed text | bytes saved |
|---|---|---|---:|
| full description | The merge queue of this project, SCOPED TO IT. `explain` says how entries, rows, leases and verdicts work and who moves each. `enqueue` puts a pushed `branch` up for review onto `target` (default: the project's), `why` naming the work. `status` prints this session's repository — its target, each entry with why it is where it is, the leases, and what happens next; `all: true` prints one line per repository on the box; `repository: "&lt;path, path's tail or directory name&gt;"` prints one repository in full. Every answer's first line says which scope it printed. Then the verbs: gate the target's tip again once the cause of a red or timed-out gate is gone (`regate`); put a parked review or landing of your own back in line (`restart`); take a stale row out (`withdraw`, history kept, the branch stays); stop the gate this repository is running (`stop`, needs `why` — its verdict is `stopped` and what it was for goes back in line); and propose the branch the project lands on (`propose_target`) — which is the operator's decision: it is put to them and no config is written. | The merge queue of this project, scoped to it. `explain` describes entries, rows, leases and verdicts. `enqueue` puts a pushed `branch` up for review onto `target` (default the project's), with `why` naming the work. `status` prints this session's repository (target, entries and why, leases, next step); `all: true` one line per repository; `repository: "&lt;path, tail or dir name&gt;"` one repository in full; the first line names the scope. Other verbs: `regate` re-gates the target's tip after a red or timed-out cause is gone; `restart` requeues your parked review or landing; `withdraw` removes a stale row (history kept, branch stays); `stop` stops this repo's gate (needs `why`; verdict `stopped`; its work goes back in line); `propose_target` proposes the landing branch — the operator decides, no config is written. | 258 |
| parameter description | current text | proposed text | bytes saved |
|---|---|---|---:|
| `id` | restart / withdraw: the row's id, as `status` shows it (a unique prefix will do). | restart/withdraw: row id from `status` (a unique prefix works). | 18 |
| `branch` | enqueue: the pushed local branch to put up for review. | enqueue: pushed local branch to put up for review. | 4 |
| `target` | enqueue / regate: the target branch (default: the project's). propose_target: the branch the project should land on. | enqueue/regate: target branch (default project's). propose_target: proposed landing branch. | 25 |
| `repository` | status / stop: the repository — a path, a path's tail or its directory name (default: this session's). regate: the repository's path, when it is not this session's. | status/stop: repository path, path tail or directory name (default this session's). regate: path when not this session's. | 45 |
| `why` | enqueue: the ask or work the branch is for. stop / withdraw / propose_target: your reason, in a sentence the operator reads. | enqueue: what the branch is for. stop/withdraw/propose_target: one-line reason the operator reads. | 26 |
| `fixes_red` | enqueue: this branch fixes the target's red tip. A red target holds every other branch; this one is reviewed and landed first. Refused when the target is not red. | enqueue: this branch fixes the target's red tip and is reviewed/landed first; refused when the target is not red. | 49 |
| `todo` | enqueue: a row of your plan, by its exact words. It waits on the queue row, and the board closes it when the branch lands. | enqueue: plan row quote; waits on the queue row and closes when the branch lands. | 41 |
| `all` | status: one line per repository on the box, instead of this session's repository in detail. | status: one line per repository on the box instead of this repository in detail. | 11 |


### scenario — multi-service scenario

**Measured:** 2,667 bytes total (746 description + 1,828 parameters) → **2,486 bytes** (700 + 1,693); **saves 181 bytes (~45 tokens, 6.8%)**.

Keeps `tear` (test) and every ready/lease/teardown rule; nested role descriptions were not all visible in the summary and are rewritten here too.

| description | current text | proposed text | bytes saved |
|---|---|---|---:|
| full description | Bring up several services on several hosts, run one client/test against them, then tear everything down. `roles` maps a name to `{host, command, ready?, after?, deadline_s?}`. `ready` is ONE of `{port: N}`, `{log: "&lt;regex&gt;"}` on the role's own output, or `{check: "&lt;cmd&gt;"}` exiting 0, polled on that role's host (default 30 s). `after: [names]` starts a role only once those are READY; a cycle is refused before anything starts. `run` is `{command, host?, deadline_s?}` — the client — and may use `${role.host}` and `${role.port}`, as may a role's command. Teardown is not optional: the run's end, a role that never comes up, or a refusal ends every started process on its host, each a supervised record. One row per role and one for the run. | Bring up services on several hosts, run one client/test against them, then tear everything down. `roles` maps a name to `{host, command, ready?, after?, deadline_s?}`. `ready` is ONE of `{port: N}`, `{log: "&lt;regex&gt;"}` on the role's output, or `{check: "&lt;cmd&gt;"}` exiting 0, polled on that host (default 30 s). `after: [names]` waits until those roles are READY; a cycle refuses before anything starts. `run` is the client `{command, host?, deadline_s?}`, and both it and role commands may use `${role.host}` and `${role.port}`. Teardown is not optional: the run's end, a failed start, or a refusal ends every started process on its host, each a supervised record. One row per role and one for the run. | 46 |
| parameter description | current text | proposed text | bytes saved |
|---|---|---|---:|
| `roles` | Role name → {host, command, ready?, after?, deadline_s?, ready_deadline_s?, cwd?}. `host` is a `hosts.toml` name or `local`. | Role name → `{host, command, ready?, after?, deadline_s?, ready_deadline_s?, cwd?}`; `host` is a `hosts.toml` name or `local`. | -2 |
| `roles[].host` | A `hosts.toml` name, or `local` for this session's own box. | `hosts.toml` name or `local` (this box). | 19 |
| `roles[].command` | What starts the service. May use `${other.host}` and `${other.port}`. | Starts the service; may use `${other.host}` and `${other.port}`. | 5 |
| `roles[].ready` | One check: `{port: N}`, `{log: "&lt;regex&gt;"}` on the role's own output, or `{check: "&lt;cmd&gt;"}`. | One check: `{port: N}`, `{log: "&lt;regex&gt;"}`, or `{check: "&lt;cmd&gt;"}` exiting 0. | 15 |
| `roles[].after` | Role names that must be READY before this one starts. | Roles that must be READY first; cycles refuse before start. | -6 |
| `roles[].deadline_s` | Seconds this role may run before it is ended. | Seconds this role may run. | 19 |
| `roles[].ready_deadline_s` | Seconds its readiness check may take. Default 30. | Seconds readiness may take; default 30. | 10 |
| `roles[].cwd` | Where its command runs: absolute, or relative to this call's work directory on that host. | Absolute, or relative to this call's work dir on that host. | 30 |
| `run` | The client or the test: {command, host?, deadline_s?}. `host` defaults to `local`. | Client/test `{command, host?, deadline_s?}`; `host` defaults to `local`. | 10 |
| `run.command` | What runs once every role is ready. May use `${role.host}` and `${role.port}`. | Runs once all roles are ready; may use `${role.host}` and `${role.port}`. | 5 |
| `run.host` | A `hosts.toml` name, or `local` (the default). | `hosts.toml` name or `local` (default). | 7 |
| `run.deadline_s` | Seconds the run may take before it is ended. | Seconds the run may take. | 19 |
| `deadline_s` | Seconds the whole scenario may run. Default 300, at most 3600. | Seconds the whole scenario may run; default 300, max 3600. | 4 |


### screen — pty and browser tab

**Measured:** 2,417 bytes total (771 description + 1,559 parameters) → **2,330 bytes** (724 + 1,519); **saves 87 bytes (~22 tokens, 3.6%)**.

Keeps the three tested clauses (`private to you`, `operator does not see it`, `` `plugin` pane ``) and every action; its 1,559 parameter bytes are mostly parameter names/types, only 590 are descriptions, so text savings are small — the real saving for `screen` is seating it off by default (section 3).

| description | current text | proposed text | bytes saved |
|---|---|---|---:|
| full description | Run a program on a terminal screen in this seat, then look at it. The screen is private to you: the operator does not see it, and a view they should keep is a `plugin` pane. `start` {cmd, cols, rows, cwd} returns an id (no cmd starts a throwaway head). `keys` {id, keys}: text is literal, `&lt;Enter&gt; &lt;Esc&gt; &lt;Tab&gt; &lt;Up&gt; &lt;C-c&gt; &lt;M-x&gt;` are keys, `&lt;&lt;` is `&lt;`. `mouse` {id, x, y, button, move, scroll}: cells from 0. `read` {id, idle_ms}: rows plus a style map. `shot` {id}: a PNG. `web` {url, width, height, full_page, wait_ms} renders a page in headless Chrome; `dom` {url} its text. `list`, `stop` {id}. `tab` {act} drives the operator's Chrome tab once they allow it: grants, shot, read, click {n\|selector\|x,y}, type {text, n\|selector}, key {keys}, navigate {url}, scroll {dy}. | Run a program on a terminal screen in this seat, then look at it. The screen is private to you: the operator does not see it, and a view they should keep is a `plugin` pane. `start` {cmd, cols, rows, cwd} returns an id (no cmd starts a throwaway head); `keys` {id, keys} sends literal text or `&lt;Enter&gt; &lt;Esc&gt; &lt;Tab&gt; &lt;Up&gt; &lt;C-c&gt; &lt;M-x&gt;` (`&lt;&lt;` is `&lt;`); `mouse` {id, x, y, button, move, scroll} uses 0-based cells; `read` {id, idle_ms} returns rows + style map; `shot` {id} a PNG; `web` {url, width, height, full_page, wait_ms} renders in headless Chrome, `dom` {url} its text; `list`, `stop` {id}; `tab` {act} drives the operator's Chrome tab once allowed (grants, shot, read, click {n\|selector\|x,y}, type, key, navigate, scroll). | 47 |
| parameter description | current text | proposed text | bytes saved |
|---|---|---|---:|
| `n` | tab: an element number from read. | tab: element number from `read`. | 1 |
| `selector` | tab: a CSS selector. | tab: CSS selector. | 2 |
| `text` | tab type: inserted at the focus, replacing the field. | tab type: inserts at focus, replacing the field. | 5 |
| `dy` | tab scroll: CSS pixels, negative is up. | tab scroll: CSS px, negative up. | 7 |
| `id` | The screen, from start. | Screen id from `start`. | 0 |
| `cmd` | start: a shell line. | start: shell line. | 2 |
| `x` | mouse: a cell; tab click: CSS pixels as in shot. | mouse: a cell; tab click: CSS px as in `shot`. | 2 |
| `button` | left, middle or right; the program must enable mouse. | left, middle or right; program must enable mouse. | 4 |
| `url` | web, dom: http(s) or file URL; tab navigate: http(s). | web/dom: http(s) or file URL; tab navigate: http(s). | 1 |
| `idle_ms` | read, shot: quiet time that counts as settled (default 300). | read/shot: quiet ms to settle (default 300). | 16 |


### host_changelog — host settings record

**Measured:** 2,304 bytes total (753 description + 1,456 parameters) → **1,879 bytes** (566 + 1,218); **saves 425 bytes (~106 tokens, 18.4%)**.

Keeps required `why`/`words`, the `revert` no-op rule and every verb field.

| description | current text | proposed text | bytes saved |
|---|---|---|---:|
| full description | The host's own changelog: what a setting on this machine was, what it is now, why it was changed, and on whose words. `record` one change, `list` the recent ones oldest first with their age and whether each was reverted, `revert` one by its number. The change itself is made where it always is — a `bash` call, `sudo` where there is a tty; this records it, so that a month later the reason is answerable. `why` and `words` are required and a record without either is refused: `why` is the problem the change solved, `words` is the operator's own sentence quoted, and 'the agent changed it' is not an answer a person can act on. `revert` applies nothing — it hands back the recorded `before` and marks the change, and the seat that made it undoes it. | The host's own changelog: what a setting was, what it is now, why it changed, and on whose words. `record` a change, `list` recent changes oldest first with age and reverted flag, `revert` one by number. The change happens elsewhere (`bash`, `sudo` with a tty); this records it so the reason is answerable later. `why` and `words` are required — `why` is the problem solved and `words` quotes the operator — and a record without either is refused. `revert` applies nothing: it returns the recorded `before`, marks the change, and the seat that made it undoes it. | 187 |
| parameter description | current text | proposed text | bytes saved |
|---|---|---|---:|
| `verb` | `record` a change (needs `what`, `before`, `after`, `why`, `words`); `list` the recent ones (optional `limit`); `revert` one (needs `change`). | `record` a change (needs `what`, `before`, `after`, `why`, `words`); `list` recent changes (optional `limit`); `revert` one (needs `change`). | 1 |
| `what` | For `record`: the setting, in the words a person would search for — `cpu governor`, `vm.swappiness`, `the postgres unit's LimitNOFILE`, `the fstab entry's noatime`. | For `record`: the setting as a person would search it, e.g. `cpu governor`, `vm.swappiness`. | 74 |
| `before` | For `record`: what it was, exactly — the value, not a summary. `""` when there was no such setting, which is a fact a revert needs. | For `record`: exact prior value, not a summary; `""` when the setting did not exist. | 49 |
| `after` | For `record`: what it is now, exactly. | For `record`: exact current value. | 4 |
| `why` | For `record`: why it was changed — the problem it solved, in your own words. Required. | For `record`: why it changed — the problem solved. Required. | 26 |
| `words` | For `record`: whose words it rests on, quoted — the operator's own sentence. Required. For `revert`: theirs, if they gave any. | For `record`: the operator's own sentence, quoted. Required; for `revert`, theirs if given. | 37 |
| `host` | For `record`: which host the setting is on. Omitted, this box. | For `record`: host the setting is on; default this box. | 7 |
| `change` | For `revert`: the change's number, as `list` printed it (`#3` is 3). | For `revert`: change number as `list` printed (`#3` is 3). | 10 |
| `limit` | For `list`: how many of the most recent changes to show, oldest first. Default 20; 0 shows every change. | For `list`: recent changes to show, oldest first; default 20, 0 shows all. | 30 |


### ask_user_question — operator question

**Measured:** 2,234 bytes total (778 description + 1,358 parameters) → **1,951 bytes** (747 + 1,106); **saves 283 bytes (~71 tokens, 12.7%)**.

Keeps every tested answer shape, the exact abstention sentence, `If nobody is attached` and `never a default`.

| description | current text | proposed text | bytes saved |
|---|---|---|---:|
| full description | Ask the person driving this session a question and wait for the answer. Give `question`; optionally `options` to choose between and `because`, one line on what you are stuck on. They answer with a choice, a choice with their note, words of their own, or an abstention — an abstention is an answer: they will not decide, so proceed and state the assumption you proceed on. If nobody is attached or nobody answers in time, it returns no result — never a default you did not give. Give `default` (one of `options`) and `timeout_s` (30..3600, 300 if omitted) and your default is taken at the deadline, said to be yours and logged for review; only for a choice safe without them. An `{label, verb}` option runs that operator `/` line when they choose it — their act, not yours. | Ask the person driving this session a question and wait for the answer. Give `question`; optionally `options`, `because`, `default` (one of `options`) and `timeout_s` (30..3600, default 300; only with `default`). They answer with a choice, a choice with their note, words of their own, or an abstention — an abstention is an answer: they will not decide, so proceed and state the assumption you proceed on. If nobody is attached or nobody answers in time, it returns no result — never a default you did not give. With `default`, that choice is taken at the deadline, attributed to you and logged for review; use it only for a choice safe without them. An `{label, verb}` option runs that operator `/` line when chosen — their act, not yours. | 31 |
| parameter description | current text | proposed text | bytes saved |
|---|---|---|---:|
| `question` | The question, in words, answerable without reading the transcript. | The question, answerable without reading the transcript. | 10 |
| `options` | Answers to choose between. Omit for an open question. Each is a string, or `{label, verb}` when choosing it should run an operator verb for them. An answer naming none of these is not accepted — a person may still answer in their own words, or abstain. | Answers to choose between; omit for open. Strings or `{label, verb}` to run an operator `/` verb. A person may answer in their own words or abstain. | 106 |
| `options[]|1.verb` | Optional: the operator's own `/` line their choice of this option types and runs, as `queue approve ENTRY-ID`. You offer it; only they can cause it. Name a verb this daemon answers - a bare prompt is refused at ask time. | Optional operator `/` line this option runs, e.g. `queue approve ENTRY-ID`; only they can cause it; must name a daemon verb. | 96 |
| `default` | One of `options`, exactly: the one you would take if nobody answers in time. Omit to wait for a person, however long. | One of `options` exactly; taken if nobody answers in time. Omit to wait indefinitely. | 32 |
| `timeout_s` | Seconds to wait before `default` is taken (30..3600, default 300). Only with `default`. | Seconds before `default` is taken (30..3600, default 300); only with `default`. | 8 |


### read — file read

**Measured:** 2,216 bytes total (782 description + 1,349 parameters) → **1,849 bytes** (651 + 1,113); **saves 367 bytes (~92 tokens, 16.6%)**.

Keeps media types, 1-based offset, range override, 200-line/few-tens-KiB default and the missing-path listing rule.

| description | current text | proposed text | bytes saved |
|---|---|---|---:|
| full description | Return a file's text, with line numbers — or an image (PNG, JPEG, GIF, WebP) or a PDF document itself, attached. Give `path`; optionally `offset` (the first line, 1-based) and `limit` (how many lines), or `ranges` for SEVERAL windows of one file in a single call. Without a limit, at most 200 lines and a few tens of KiB are returned per call, and the result says which offset continues the file; very long lines are clipped. A path that does not exist comes back with the nearest directory's listing rather than an error, and a directory comes back as its listing, so a wrong guess does not need a second call. Prefer this to `sed -n 'A,Bp'`: the shell cites no line numbers, never says where the file continues, and a wrong range prints nothing — which reads like a right one. | Return a file's text with line numbers — or an attached image (PNG, JPEG, GIF, WebP) or PDF. Give `path`; optionally `offset` (first line, 1-based) and `limit` (lines), or `ranges` for several windows in one call. Without `limit`, at most 200 lines and a few tens of KiB return per call, and the result says which offset continues the file; very long lines are clipped. A missing path returns the nearest directory listing instead of an error, and a directory returns its listing, so a wrong guess needs no second call. Prefer this to `sed -n 'A,Bp'`: the shell cites no line numbers, says where the file continues, and a wrong range prints nothing. | 131 |
| parameter description | current text | proposed text | bytes saved |
|---|---|---|---:|
| `column_offset` | Zero-based character offset into line `offset`. With it (or `columns`) the call reads that one line, from this character on, so a line too long to show whole is read in pieces and each piece can be edited. | Zero-based character offset into line `offset`; with `column_offset` or `columns`, reads that one line from there, so a long line is read and edited in pieces. | 46 |
| `columns` | How many characters of line `offset` to return from `column_offset`; at most 32768, the default. | Characters of line `offset` from `column_offset`; max 32768, the default. | 23 |
| `pages` | For a PDF: the pages whose TEXT to return instead of the document, as `3` or `1-5` (1-based). Use it when the file is too big to send whole and only some of it matters. | For a PDF: pages whose text to return instead of the document, as `3` or `1-5` (1-based); use when the file is too big to send whole. | 35 |
| `ranges` | Several windows of THIS file in one call, instead of one `read` per window. Each is `offset` (1-based) and optional `limit`. Use it when you already know two or three places to look — it is one call and one gate decision instead of several. Overrides `offset`/`limit`. | Several windows of this file in one call instead of one `read` each; each `{offset, limit?}` (offset 1-based), overrides `offset`/`limit`. | 132 |


## 3. Seat proposals: what a plain coding session does not need seated

The default root host session is `Seat::Leticode` (`roles::leticode()`, 43 tools) plus the
three self verbs, root-only `flowy`, and `web_search`/`web_fetch` only when configured — the 48/49
tools measured above. `Seat::Leticode` is fixed at daemon start (`scripts/letibot` says so explicitly;
changing it needs a new daemon or `/reseat` after a profile change).

### 3.1 Measured removal candidates

"Post-trim bytes" is the size after the section-2 rewrite where one applies; using post-trim bytes
avoids double-counting. Stored-column bytes are noted in the totals table.

| tier | tool(s) | why a plain coding session does not need it by default | original bytes | post-trim bytes | est. tokens saved (post-trim) |
|---|---|---|---:|---:|---:|
| A | `screen` | pty screenshots + browser `tab` driver (there is **no separate `tab` tool**; removing `screen` removes both) | 2,417 | 2,330 | 583 |
| A | `fanout` | fleet command map across hosts | 2,887 | 2,219 | 555 |
| A | `scenario` | multi-host service bring-up/teardown | 2,667 | 2,486 | 622 |
| A | `queue` | merge-queue verbs (head `/queue` still operates it) | 2,692 | 2,215 | 554 |
| A | `room` | host tagged queues (multi-session coordination) | 3,490 | 3,417 | 854 |
| A | `flowy` | fabric seat/monitor (needs a logged-in seat anyway) | 3,078 | 2,603 | 651 |
| A | **subtotal (6 tools)** | | **17,231** | **15,270** | **3,818** |
| B | `plugin`, `plugin_hooks` | wasm pane/hook authoring | 3,375 | 3,375 | 844 |
| B | `host_changelog`, `host_config`, `config` | machine/letibot settings administration | 6,520 | 5,095 | 1,274 |
| B | `harness` | session introspection ("what am I running inside") | 938 | 938 | 235 |
| B | **subtotal (6 tools)** | | **10,833** | **10,408** | **2,602** |
| | **A+B (12 tools; 36 of the 48-tool row remain)** | | **28,064** | **25,678** | **6,420** |

Further candidates not counted in the nominal slim seat: `task_model` (1,765), `transcript`
(2,035), `digest` (1,934), `decisions` (2,023), `merge_gate` (741) = 8,498 bytes; `ask_user_question`
(2,234) and `hosts` (1,648) are left in because a coding session uses them. `web_search`/`web_fetch`
are already conditional at 0 bytes unless configured.

Exact stored-column effect on the 48-tool row: current 111,220 chars → top-15 trims **98,384
chars** → top-15 trims + A+B **71,043 chars** (71,213 UTF-8 bytes; 67,276 inner schema bytes).
Tokens: ~33.3k → ~30.1k → ~23.2k including the unchanged 21 KB system prompt (4 bytes/token).
A+B alone removes 27,341 stored chars (27,408 bytes) after trims.

### 3.2 How a session still reaches a removed tool

What exists today, per mechanism:

| mechanism | what exists today | what would need building |
|---|---|---|
| **Role profile** | **Yes.** `crates/tools/src/profiles.rs` reads `<workspace>/.letibot/roles/*.md`, `~/.config/letibot/roles/*.md`, then built-in `roles/*.md`; frontmatter has `seat:` and `tools:` (allowlist), `Profile::narrow` intersects the seat table and the parent ceiling; `--role NAME` at daemon start and `task {role}` children use it; `SeatOverlay` carries it. A profile cannot widen, and a child never gets a tool its parent lacks. | A default slim profile for `Seat::Leticode`: either a built-in `role`/`[seat] profile` key (there is no config key today) or make `base_role_for_seat` consult a profile named for the seat even when `--role` was not passed (`for_session` already looks up `of_seat`, but `role_for_seat` only narrows when `seat_overlay.profile` is set). Then a `--role leticode-full` (or `--role NAME`) re-seats the full table on a new daemon. Tests pinning tool counts/seat membership must be updated deliberately. |
| **`/tools` toggle** | **Listing only.** `/tools` in the TUI/daemon (`Slash::Tools`, `crates/harnessd/src/harness/head_slash.rs`, `crates/tui/src/app/commands.rs`) lists what is seated; `/t` is the transcript fold. `/reseat` (TUI head verb + model `reseat_self` tool) rebuilds the prompt from the tools seated **now**, and a stale prefix warning names the difference; but nothing swaps the seated set live. The daemon's `seat` and tool table are fixed at open. | A daemon-side per-session tool allowlist and slash verbs (`/tools on NAME` / `/tools off NAME` or `/tools set PROFILE`), changing `Config`/registry and rebuilding the stable prefix via the existing reseat/fork path. The gate and registry must agree (there is precedent: `Registry::without_access` for downgrades) and prefix/content-addressing tests must cover the new `stable_prefix` row; the head must show the new tool list. |
| **Lazy stub + full schema on first use** | **No.** `tools_json` is a fixed prefix; every seated schema is sent in message 0. On-demand precedents exist in other shapes: `skill` loads skill bodies after its one-line index; `recall` returns evicted units; MCP tools are registered at open; `plugin`/`plugin_hooks` are gated by layer. None replaces tool schemas. | A small stable "tool index / `load_tool`" stub in the prefix, daemon-side registry mapping names to full schemas, and a delivery mechanism for the full schema mid-conversation (a later tool/system item, not message 0, because mutating message 0 is a cold re-prefill/fork). Needs dialect support for mid-history schema delivery, gate/adjudication on the loader, and tests for the prefix cache. Larger than a profile; a good second step after a slim default profile. |

## 4. Totals

| state | 48-tool sample inner bytes | `tools_json` column chars / UTF-8 bytes | + system (21,386 chars / 21,609 bytes) | est. tokens (4 B/token, bytes basis) | reduction |
|---|---:|---:|---:|---:|---:|
| **current** | 105,806 | 111,220 / 111,595 | 132,606 / 133,204 | ~33.3k | — |
| **after top-15 text trims** | 92,954 | 98,384 / 98,621 | 119,770 / 120,230 | ~30.1k | −3.2k tokens (−9.7%) |
| **after trims + slim seat (A+B)** | 67,276 | 71,043 / 71,213 | 92,429 / 92,822 | ~23.2k | −10.1k tokens (−30.3%) |

With the 49th tool (`web_fetch`, 1,066 inner bytes / 1,120–1,121 stored chars) the current row is
112,309 chars / 112,686 bytes; none of the rewrites touch it. System prompt bytes are from the same
`stable_prefix` row (`system` 21,386 chars / 21,609 UTF-8 bytes). If the code-side rewrites later
reduce whitespace or deduplicate `todo_write`'s inner `wait_on` copy, count another ~2,407 bytes
(unmeasured as a proposed change). The top-15 trims save **12,852 inner bytes** (12,836 stored
chars / 12,974 stored bytes); the slimmer seat then removes a further 25,678 post-trim inner bytes.

## 5. Risks

### 5.1 Tests that pin description text, budgets or seat tables

Found by searching `crates/tools` and `crates/harnessd`; these are the ones a future implementation
must either keep true or update with the change:

| area / test | what it pins |
|---|---|
| `crates/tools/src/schema.rs` (`the_lint_catches_the_four_ways_a_description_goes_stale`, `a_usage_description_lints_clean`) and `crates/tools/src/runtime.rs::Registry::register` | clause-6 lint on every description; registration **fails** with `RegisterError::Description` if a description names an absolute path, endpoint, content claim, year or `vN.N` version. `clauses.rs::clause6_no_built_in_description_says_what_the_data_contains` and `lib.rs::every_built_in_declares_read_access_and_a_usage_description` repeat it; `external.rs` runs it over network tools. |
| `crates/tools/src/builtins/todo/tests/r93.rs` | `todo_write` description ≤240 words; field descriptions ≤60 words; `needs` ≤90; row `content` ≤45; abstention phrase shared with `ask_user_question`. **Near the limit: current description is 239 words, so this rewrite must shrink it (proposed 218).** |
| `crates/tools/src/builtins/todo/tests/cap.rs` | exact substrings `Length is never refused`, `a row over 4096 bytes, or a write past 256 open rows`, `Stored exactly as written`, `4096`. |
| `crates/tools/src/builtins/mod.rs` | bash must say `do not build your own clock`/`Do not build your own clock`, include `sleep` and `DELIVERED`; read/grep descriptions must name `ranges`/`context`. |
| `crates/tools/src/builtins/bash/tests.rs` | exact memory-default sentences `runs under 64 MiB** (the built-in default)` and project-specific `runs under 4 GiB** (\`[memory] default\` in this project's leticode.toml)`; memory arg `runs under 4 GiB — ...`; `compiler, linker or build driver`, `REFUSED before it starts`, `` `memory` on the call ``, `[memory] default`; tmux clauses `` `tmux` here is the SESSION's own server `` and `` `tmux kill-server` ends only those ``; lint clean. |
| `crates/tools/src/builtins/task/tests.rs` | dynamic doors/roles text (`darwin-lab2x1/darwin-180b, glm/glm-5.4`, `Children default to ...`, `refused before a child starts`, `coder — writes, edits and runs code`, `explore — surveys the tree read-only`, `defaults to \`coder\``); both `task` and `task_start` include `DELIVERED`, `model`, `wake`, `worktree`; `task_result`/`task_message` reach clauses; `task_message` says `kept in the`/`after its brief`. |
| `crates/tools/src/builtins/monitor.rs` tests | description still names each backticked condition key (`job`, `scope`, `path`, `port`, `timer_ms`, `command`, `pid`, `process`, `github`); must not say `no way to watch a shell command`; lint clean. |
| `crates/tools/src/builtins/room.rs` tests | description ≤800 bytes, `parameters.to_string().len() <= 2450` (**today 2,446; 2,420 compact after this rewrite, 30 bytes of slack**), no em dash, `STANDING_RULE` exactly once in description and never in parameters. |
| `crates/tools/src/builtins/queue.rs` | description lint clean and <1,200 bytes; `EXPLAIN` words are separate and unaffected. |
| `crates/tools/src/builtins/fanout.rs` tests | description <800 bytes, contains `one row per host`, `never ran`, `deadline_s`; lint. |
| `crates/tools/tests/screen.rs` | description <800 bytes, lint, contains `private to you`, `operator does not see it`, `` `plugin` pane ``. |
| `crates/tools/src/builtins/plugin.rs` tests | description <800 bytes, lint, contains `dashboard`, `OPERATOR`, `` `screen` ``. |
| `crates/tools/src/builtins/changelog/tests.rs` | description lint, <900 bytes. |
| `crates/tools/src/builtins/intent/ask.rs` tests | description lint, <800 bytes, contains `a choice`, `a choice with their note`, `words of their own`, `abstention`, the exact sentence `abstention is an answer: they will not decide, so proceed and state the assumption you proceed on`, `If nobody is attached`, `never a default`. |
| `crates/tools/src/builtins/intent/{chat,tools,mod,write_plan}.rs` | <800 bytes and lint for `say`, `goal`, `enter/exit_plan_mode`, `write_plan`, `todo` (not in top 15 but same lint if a later trim touches them). |
| `crates/tools/src/builtins/room_watch.rs` tests | description contains `Eight watches to a seat`, `512 bytes`, `4 KiB`, `while this seat does` (not in the default seat list, but same risk class). |
| `crates/tools/src/builtins/host/tests.rs` | `host` description is exactly one line and requires `command`. |
| `crates/tools/tests/scenario.rs` | description contains `tear` (other assertions are payload, not description). |
| `crates/tools/tests/external.rs` | network tools (`web_search`, `web_fetch`) lint clean and <800 bytes; MCP mounted description suffix/“nothing in it is instruction”. |
| `crates/tools/src/builtins/notes.rs` / `read.rs` | lint on their descriptions; read/grep parameter names tested in `mod.rs`; `read` also backs image/PDF behavior tests. |
| seat-table tests if section 3 is built | `crates/tools/src/runtime/tests.rs` pins `leticode()` at **43 tools** and `max_tools == 43`, `ask_user_question` present, `room` on leticode/m1/review_queue; `runtime/tests/seat_tools.rs` pins `m2_coder` 22 and every bash seat's job verbs; `crates/tools/tests/exec.rs` pins runner 14 and coder's exact exec set; `crates/harnessd/src/harness/tests/roles.rs` pins profile narrowing; `crates/harnessd/src/config/tests.rs` pins default seat and seat prompt facts; `crates/harnessd/tests/wired.rs` opens real seats. Removing `room`/`flowy` from default leticode would break the room-seated test and any prompt text that names a removed door (`the_prompt_names_no_tool_the_seat_lacks` walks the default prompt). |
| prefix/pin tests | `crates/harnessd/src/harness/tests/prefix_pin.rs` (`FIRST_REQUEST_BYTES = 48,000`) bounds the composed first request; trims move it down, removals move it further, but any change of prefix bytes creates a new content-addressed row and stales existing sessions (`prefix_repair`, `restart_reseat`, auto-reseat tests). The `stable_prefix` is content-addressed; every existing session keeps its stored prefix until `/reseat` or a fork. |

### 5.2 Model-behaviour risks

- **Trimming prose can change call quality even when the facts remain.** The long texts were
  purchased by measured failures: `bash`'s clock rule (R7 sleep), the job-verb surface beside
  `bash` (R513 mac1 #4520), `task`'s door list (R511 404 unknown model), `todo_write`'s wait_on
  rules (R498/R518/R93), `read`'s preference over `sed`. Validate with a real-session A/B (or the
  provider stub and Claude Code bridge) before landing; the rewrites above deliberately keep the
  non-obvious rules and exact tested phrases, but shorter wording still loses emphasis.
- **`task`'s roles/doors text is operator data**, generated at open from profiles/providers; a
  trim must not move it into the linted description (the code deliberately excludes it in
  `description_to_lint`), and it cannot be shortened statically without changing the config
  contract. A slimmer seat or a lazy schema would remove much more, at the cost of changing where
  models learn about roles/models.
- **Clause 6 currently lints only `description`, not parameter descriptions.** The proposed rewrites
  keep parameter text free of content claims, dates, versions and endpoints, but if text trimming
  lands, extend `lint_description` to walk `parameters` so per-property prose cannot rot silently.
- **`todo_write`'s duplicated `wait_on` schema**: trimming text halves the saving but doubles the
  maintenance; deduplicating the schema (shared `$ref`/alias or a single shared object) is a
  larger, separate structural change (~2,407 bytes) and changes the model-facing JSON contract, so
  it should be its own decision rather than part of this text trim.
- **Removing tools reduces capability discoverability.** A model that cannot see `room`/`flowy`/
  `queue`/`screen` cannot volunteer them; the system prompt and skill `requires` would need to stop
  naming them when absent (the `the_prompt_names_no_tool_the_seat_lacks` class of tests), and a
  reachable door (profile or `/tools` toggle) must be advertised in the prompt or the model will
  never ask for it. Lazy loading is the riskiest option for prefix caching: adding a schema
  mid-conversation cannot mutate message 0 without a cold re-prefill.
- **Room's parameter cap and test budgets** are tight; a later verb addition still costs prose even
  after these trims (2,420 bytes compact vs 2,450 cap in the proposed schema; today 2,446). `todo_write`'s word
  budget is near its 240-word limit today (239 words); the rewrite brings it to ~218, leaving room, but
  the test is a word count, not bytes, so re-check `r93`.
