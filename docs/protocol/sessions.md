# Sessions

What a session is to a remote client, how it is named, how it is exposed, and every route that
reads or moves one.

## Identity

IS. A session has three names, all of which are accepted where a model id is asked for:

| name | is | cite |
|---|---|---|
| session id | `s-…`, the store's key | `head_api.rs:2387` (`exposed`), golden `sessions-list.json` |
| model id | `<title>@<box>`, or `<short id>@<box>` while the session is untitled; the short id is the last 8 (`…last8`) | `docs/remote-control.md:139-142`, `fixtures/head_api/README.md` (placeholder `<model>`) |
| aliases | every model id the session has been named by, so a client that fetched the list before the session was auto-titled keeps resolving | `docs/remote-control.md:140-142`; carried in the notify push as `aliases` (`docs/remote-control.md:105-108`) |

The `model` field of a completion and the `{model}` path segment of every session route are the same
thing (`head_api.rs:3047-3049`). A model no exposed session answers to is `404` `no_session`
(`head_api.rs:6184`).

## Exposure

IS. A session is reachable only when its own flag is on. The flag is the session's row
`session.remote_control` (schema v74), **off by default**, persisted across a daemon restart, and
**never inherited by a child**. Only the operator's line reaches the verb `/remote-control
on|off|status` (`docs/remote-control.md:14-28`). While it is on, the session's settings row carries
`remote_control: on` and the session appears in `GET /v1/models`.

`GET /v1/models` lists exactly the exposed sessions whose daemon is answering on its socket
(`docs/remote-control.md:126-137`, built by `exposed()` at `head_api.rs:2387`, socket resolved at
`:2401`). A session the store holds and no daemon answers with is `stopped` and `live: false` in the
session list, and is not in `/v1/models` (`docs/remote-control.md`, `fixtures/sessions-list.json`).

## The gate on every route

IS. One bearer token, one bit. `authorize_with_owner` returns the token's label and whether its line
carries `owner` (`head_api.rs:2369`). The gate order in `handle()` is:

1. pairing routes, before any bearer (`head_api.rs:2943-2968`);
2. bearer required, `401` before the route is looked at (`head_api.rs:2969-2980`);
3. `POST /v1/sessions/{model}/interrupt`, answered **before** the owner gate: any token that may
   chat may stop a turn (`head_api.rs:2981-2988`);
4. owner gate for `/v1/sessions`, `/v1/hosts`, `/v1/folders`, every `/v1/sessions/…` and every
   `/v1/rooms…` (`head_api.rs:2989-3008`), answered `403 not_owner` (`head_api.rs:3158-3170`).

`auth.md` proposes replacing this bit with scopes.

## Routes

IS. The golden column names the pinned bytes under
`crates/bridge/tests/fixtures/head_api/` (README there has each one's provenance).

### The session, read

| route | answers | golden |
|---|---|---|
| `GET /v1/models` | `{"data":[{id,object:"model",created,owned_by:"letibot",session_id}]}` | (OpenAI shape; `models_route` `head_api.rs:3609-3631`) |
| `GET /v1/sessions[?archived=1]` | `{"sessions":[{id,title,model_id,llm,workspace,host,state,live,remote_control,last_activity_ms,open_cards,held}]}`, newest activity first; `archived=1` asks for the ones put out of sight | `sessions-list.json` (`sessions_route` `head_api.rs:3635-3650`) |
| `GET /v1/hosts` | `local` then every `hosts.toml` name | `hosts.json` |
| `GET /v1/folders` | distinct workspace roots, newest first, at most 20 | `folders.json` |
| `GET /v1/sessions/{model}/status` | the facts a chip bar draws: `{"state","llm","mode","ctx":{"resident","window","cached_pct"},"turn_id","notice","priority","progress"}`; `progress` is the running turn's phase (`queued`, `seat`, `prefill`, `thinking`, `tool`, `writing`) or `null`; `stopped` with zeroed `ctx` for a session no daemon answers with | `status-200.json`, `status-stopped.json`, `progress-*.json` (`head_api.rs`, `head_api/progress.rs`) |
| `GET /v1/sessions/{model}/modes` | the three points narrowest first with what each lets through unasked, plus `current` | `modes-200.json` (`:3052`) |
| `GET /v1/sessions/{model}/history[?limit=&before=]` | `{"items":[{seq,role,text,ts,turn_id}],"before":<cursor|null>,"total":<rows>}`; a `notice` item adds `of` and, when it carries room messages, `messages:[{room,from,seq,text}]`; the completion stream's `event: row` carries the same item shape live (`docs/remote-control.md`) | `history-page.json`, `history-turn.json` (`:3055`, `history_page` `:4872`) |
| `GET /v1/sessions/{model}/queue` | `{"queued":[{"id","text_preview","ts"}]}`, in order | `queue-list-200.json` (`:3056`) |
| `GET /v1/sessions/{model}/models` | the picker: `{current, models:[{id,label,window,hosting,current}]}`, exactly one `current: true`; `hosting` is `self` or `cloud` | `head_api.rs:3057`, `docs/remote-control.md:601-639` |
| `GET /v1/sessions/{model}/children` | `{"children":[{id,title,state,model,started_ms,last_message_preview}]}`, `state` in `running`, `done`, `stopped mid-turn`, `idle`, `stopped` | `children-200.json` (`head_api.rs:3079`) |
| `GET /v1/sessions/{model}/children/{child}/transcript[?limit=&before=&reasoning=1]` | one page of the child's rows, each with the `i` it has in the transcript, plus `next_before` and `dropped`; `limit` default 50, max 200 (`CHILD_PAGE_*`) | `child-transcript-200.json`, `child-transcript-404.json` (`:3080`, `head_api.rs:228-237`) |
| `GET /v1/sessions/{model}/tool/{call_id}` | `{"version":1,id,name,target,outcome,args,args_bytes,args_truncated,output,output_bytes,full,spill?}` | `tool-missing-spill-200.json`, `tool-404-no-call.json` (`:3095-3107`) |
| `GET /v1/sessions/{model}/verbs` | `{"verbs":[{verb,args,about}]}`, this server's own first, then the daemon's | `verbs.json` (`:3028`) |
| `GET /v1/sessions/{model}/diff` | the session's worktree, its branch against its base: `BranchDiff` of the generated types - `worktree, branch, base, base_from (upstream|branch), merge_base, head, commits, added, removed, truncated, files:[{path,status (added|modified|deleted),added,removed,binary,truncated,hunks:[Hunk]}]`, a hunk being the tool fence's own `DiffLine`s with the file's line numbers. The base is the upstream, else the branch whose merge base with `HEAD` is the newest (`letibot_wire::branch`). `409 not_a_repository`, `409 no_base`, `409 no_merge_base` with git's sentence; a session the store holds and no daemon answers still answers, the repository being what is read | `the_diff_route_answers_the_branch_against_its_base` (`head_api/diff_notes.rs`, `docs/diff-notes.md` §3) |

### The session, moved

| route | answers | golden |
|---|---|---|
| `POST /v1/sessions` `{"folder","host","model"?,"mode"?,"prompt"?}` | `201` with the row `GET /v1/sessions` spells for the new session (live, idle, `remote_control: true`). `folder` must be in `/v1/folders` and `host` in `/v1/hosts`, else `400 unknown_folder` / `unknown_host` and nothing is started. A start the chain refuses is `502 start_failed` with the chain's own sentence | `sessions-start-201.json`, `-400-folder.json`, `-400-host.json`, `-502.json`, `-502-consent.json` (`head_api.rs:3125`) |
| `POST /v1/sessions/{id}/wake {"model"?}` | resumed, `/remote-control on`, the row as `GET /v1/sessions` spells it. `404 not_in_store`, `409 held_elsewhere`, `502 wake_failed`, and a model this box cannot answer to is `400 invalid_model` **and wakes nothing** (resolved first) | `sessions-wake-200.json`, `sessions-wake-404.json` (`:3034-3043`, `:3846-3862`) |
| `POST /v1/sessions/{model}/interrupt` | `202 {"interrupting":true,"turn_id":…}` while a turn runs, `200 {"interrupting":false}` idle, `404` unknown model. **Open to every valid token** | `interrupt-202.json`, `interrupt-200-idle.json`, `interrupt-404.json`, and the following turn ends on `_Stopped._` (`completion-interrupted.sse`) (`:2981-2988`) |
| `POST /v1/sessions/{model}/verb {"line":"/effort low"}` | `200 {verb, ok, text}`, `text` being the daemon's own reply. `400 no_line`, `400 unknown_verb` for a word nobody knows, `400 verb_not_allowed` for a verb the daemon knows and a chat may not run (`/login`, `/gate`) and for `/restart`, which needs the launcher, `400 no_title` for `/rename` with no title | `verb-200-compact.json`, `verb-200-effort.json`, `verb-400-not-allowed.json` (`:3029`, `verb_route` `:5238-5278`) |
| `POST /v1/sessions/{model}/model {"llm","when"}` | `200 {current, applies}`, `applies` being the moment the switch took. `400 unknown_model`, `400 bad_when`, `409 window_too_small` carrying `resident` and `window` beside the message | `model-200.json`, `model-400.json` (`:3058`, `:5612-5673`) |
| `POST /v1/sessions/{model}/mode {"mode"}` | `200 {mode}`, spelled as the daemon's row spells it. `allow-all` is a person's answer and so is **asked**: `202 {pending_card}`. `400 unknown_mode` | `mode-200.json`, `mode-202-consent.json` (`:3059`, `:5727-5753`) |
| `DELETE /v1/sessions/{model}/queue/{id}` | `200 {"withdrawn":"<id>"}` while it waits; `404 not_queued` when its turn started, it was taken back, or it was never queued here | `queue-withdraw-200.json`, `queue-withdraw-404.json` (`:3067-3069`, `:4156`) |
| `POST /v1/sessions/{model}/todos {"content","status"?}` | `202 {"accepted":true,…}` with the row on the **operator's** half; `400 no_content`, `400 bad_status`, `409 already_there` (a row's words are its key) | `todos-post-202.json` (`:3088`) |
| `PATCH /v1/sessions/{model}/todos {"content","status"}` | `202`, moving the state of a row the chat wrote; `403 not_yours` for a row the model wrote | `todos-patch-403-not-yours.json` (`:3089`) |
| `GET`/`PUT`/`DELETE /v1/sessions/{model}/selection` `{"rev"?,"entries","attached"?}` | `200 {v, rev, entries, attached}`, the selection every head of the session shares (S13). A container is the TUI's `{message: <item id>, part: 0, block}` plus `fence`, the sha256 of the diagram's trimmed source; a `PUT` may name one as `{fence}` alone. `409 stale_rev` with what is stored, `422 unknown_fence`, `400 bad_selection`, `413 selection_too_large`, `501 selection_unsupported` (daemon below protocol 96). A write another head made is pushed as `{"type":"selection","rev","by",…}` | `selection-200.json` (`head_api/selection.rs`) |
| `POST /v1/sessions/{model}/diff/notes` `{"notes":[{file,line,side?,text}],"head"?}` | `200 {sent:true, notes, head, note, text}` once the daemon has taken the batch as ONE prompt on the queue lane; `text` is the message sent - each note under its `file:line` with the line quoted from the repository, grouped by file (`letibot_wire::diffnotes`) - and `note` is the daemon's. `side` is `old` (a line the branch removed, at the merge base) or `new`, the default. `400 no_notes`, `400 too_many_notes`, `400 bad_note` (which note, why); `409 head_moved` when `head` is not `HEAD` any more; `409 no_line` for a line the file does not have on that side; `409 session_stopped` for a session no daemon answers (wake it first); `502` when the daemon refused or did not answer, the batch then sent once and possibly queued | `a_batch_of_notes_reaches_the_session_as_one_prompt` (`head_api/diff_notes.rs`, `docs/diff-notes.md` §3, §5) |

`GET /v1/sessions/{model}/todos` answers every row with its `status`, the author `by` and the
`needs` it waits on (`todos-200.json`, `:3087`). Both writes are accepted, not applied: the row
lands when the daemon takes it, and `GET` is how it is read back. A daemon that takes the write and
never answers is `504 no_answer` (`head_api.rs:7028-7037`).

`held` is additive and always drawn: `null` on a row a wake can act on, and `{box, head, pid, since_ms}` when another live process holds the session and the daemon serving its folder does not answer with it - the one case `POST /v1/sessions/{id}/wake` answers `409 held_elsewhere`. `box` is the box the claim names, `head` the holding daemon's folder when a launcher record places its pid (else `null`), `since_ms` when the claim was taken. `harnessd::writer::holder` is the rule both the list and the resume door read, so they cannot disagree (`fleet::head_rows`, `fleet::Held`). No fence or protocol number moved for it.

## What a chat message is, and is not

IS, and it is the rule that keeps one record.

* A chat message is **always a prompt**. This server never guesses that a message answers a card
  (`head_api.rs:11-13`), and a verb is never parsed out of text: `/compact` typed into LibreChat
  reaches the model as words (`head_api.rs:62-64`).
* Of the whole `messages` array a chat sends, only the **last `user` message** is used: the session
  keeps its own context on its daemon (`docs/remote-control.md:146-150`).
* The prompt is a normal operator row, the last user message as typed, attributed to the operator
  with the head recorded as `librechat:<label>`; one message, one record row, no operator-only side
  rows (`docs/remote-control.md:708-716`).
* The delivery lane is explicit: `"delivery": "steer"` or `"queue"`, absent or `null` is `queue`;
  a word outside the two is `400 unknown_delivery` and sends nothing (`docs/remote-control.md:233-247`).
  A follow completion, which sends no prompt, refuses it: `400 delivery_needs_prompt`
  (`head_api.rs:5981`).
* The completion stream carries the record's `notice` and `user` rows the text does not draw as
  additive `event: row` events, each `data` one item of the history shape above (`{seq,role,text,ts,
  turn_id}`, a notice adding `of` and `messages`). A live row and the history row of the same
  transcript row are the same item; the prompt the completion itself sent is not echoed, and no
  fence version or `PROTOCOL_VERSION` moves (`docs/remote-control.md`, Rows beside the chunks).

The completion itself, its chunks and its fences are `streams-and-fences.md`.

## PROPOSED

1. **Two scopes where the bit is one.** `sessions:read` for the reads above and `sessions:drive` for
   the moves, so a phone app that may answer cards and stop a turn does not get `/v1/sessions`,
   `/v1/hosts` and `/v1/folders` with them. `auth.md` has the mapping and the migration.
2. **Which sessions, as a separate question from what.** The `remote_control` flag stays the answer
   to "which", and the scope answers "what". A per-session ACL on top of a scope set is not
   proposed: it is a second source of truth for one fact, and the flag is already per session,
   persisted and not inherited. `OPEN-QUESTIONS.md` Q4.
3. **A live stream for the session list.** A phone app that shows the session list today polls
   `GET /v1/sessions`. The daemon already publishes `HeadAttached`, `SessionCreated`-equivalent
   events and every session's activity on L1; PROPOSED is one SSE route that carries list
   changes, so a client that needs the list does not poll and a client that needs the *content*
   uses the routes above. Not a substitute for the read: it is a hint to re-read.
4. **`total` and paging for the children list.** The transcript page already has `next_before` and
   `dropped`; the children list has no cursor and no total. It is bounded by what one session
   spawns, so this is a low priority, noted for completeness.
