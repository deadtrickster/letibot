# Sessions

What a session is to a remote client, how it is named, how it is exposed, and every route that
reads or moves one.

## Identity

IS. A session has three names, all of which are accepted where a model id is asked for:

| name | is | where |
|---|---|---|
| session id | `s-…`, the store's key | `crates/bridge/src/head_api.rs::Exposed`, golden `sessions-list.json` |
| model id | `<title>@<box>`, or `<short id>@<box>` while the session is untitled; the short id is the last 8 (`…last8`) | `::exposed`, `fixtures/head_api/README.md` (placeholder `<model>`) |
| aliases | every model id the session has been named by, so a client that stored one before the session was titled or renamed keeps resolving, while no other session holds that name | `::names`, `::earlier_holder`; carried in the notify push as `aliases` |

The `model` field of a completion and the `{model}` path segment of every session route are the same
thing, and a path may percent-encode the `@` (`::resolve_exposed`). A model no exposed session
answers to is a `404`, with the code `no_session` on some routes and no code on others (`errors.md`).

## Exposure

IS. A session is reachable only when its own flag is on. The flag is the session's row
`session.remote_control` (schema v74), **off by default**, persisted across a daemon restart, and
**never inherited by a child**. The operator sets it with `/remote-control on|off|status`
(`docs/remote-control.md`, "The toggle"); an owner token sets it by running that verb on
`POST …/verb`, and a start or a wake turns it on. While it is on, the session's settings row carries
`remote_control: on` and the session appears in `GET /v1/models`.

`GET /v1/models` lists every exposed session that is not archived: `state: "running"` when a daemon
answers for it, `state: "stopped"` when only the store holds it
(`crates/bridge/src/head_api.rs::model_rows`, `fixtures/models-stopped.json`). The same session is
`stopped` and `live: false` in the session list (`fixtures/sessions-list.json`). A chat message to a
stopped session wakes it when the token is an owner's, and is `404 session_stopped` for any other
token (`::chat_route`).

## The gate on every route

IS. One bearer token, and what its line carries: the `owner` bit, the sessions it reaches, its scopes
(`auth.md`). The gate order in `crates/bridge/src/head_api.rs::handle` is:

1. the pairing, operator and discovery routes, before any bearer;
2. bearer required, `401` before the route is looked at;
3. `GET /v1/term`, which checks `owner` itself;
4. on a hub, a request for another box's session, sent there (`docs/remote-control.md`, "One head-api
   for several boxes (the hub)");
5. `POST /v1/sessions/{model}/interrupt`, answered **before** the owner gate: any token that may
   chat with a session may stop its turn;
6. owner gate for every other path under `/v1/sessions`, and for `/v1/hosts`, `/v1/folders`,
   `/v1/projects`, `/v1/seats`, `/v1/rooms`, `/v1/attention` and `/v1/claude-code/sessions`, answered
   `403 not_owner` (`::require_owner`);
7. `media:read` on the media and blob reads, answered `403 insufficient_scope` (`::require_scope`).

`auth.md` proposes replacing this bit with scopes.

## Routes

IS. The golden column names the pinned bytes under
`crates/bridge/tests/fixtures/head_api/` (README there has each one's provenance).

### The session, read

| route | answers | golden |
|---|---|---|
| `GET /v1/models` | `{"object":"list","data":[{id,object:"model",created,owned_by:"letibot",session_id,state,project}]}`, `state` `running` or `stopped`; a token without `owner` gets only the rows its line reaches | `models-stopped.json` (`models_route`) |
| `GET /v1/sessions[?all=1][&archived=1]` | `{"sessions":[{id,title,model_id,llm,workspace,host,state,live,remote_control,last_activity_ms,open_cards,board_cards,held,project}]}`, newest activity first. The default is the panel: the exposed top-level conversations. `all=1` lists every row, unexposed ones and the operator's helpers included. `archived=1` adds the archived rows to `all=1`; without `all=1` it changes nothing, because the panel's own test drops archived rows | `sessions-list.json` (`sessions_list_json`, `panel_rows`) |
| `GET /v1/hosts` | `local` then every `hosts.toml` name | `hosts.json` (`hosts_route`) |
| `GET /v1/folders` | distinct workspace roots, newest first, at most 20 | `folders.json` (`crates/bridge/src/fleet.rs::recent_folders`) |
| `GET /v1/sessions/{model}/status` | the facts a chip bar draws: `{"state","board_cards","llm","mode","ctx":{"resident","window","cached_pct"},"turn_id","notice","priority":{"set","effective"},"progress"}`. `progress` is `null` while no turn runs, else `{"phase","since_ms"}` with `phase` one of `queued`, `seat`, `prefill`, `thinking`, `tool`, `writing`, plus `ahead` in `queued`, `prefill` in `prefill` and `tool:{name,label}` in `tool`. `state` is `stopped` for a session no daemon answers with | `status-200.json`, `status-stopped.json`, `progress-*.json` (`status_route`, `head_api/progress.rs::Progress::to_json`) |
| `GET /v1/sessions/{model}/modes` | the three points narrowest first with what each lets through unasked, plus `current` | `modes-200.json` (`modes_route`) |
| `GET /v1/sessions/{model}/history[?limit=&before=]` | `{"items":[{seq,role,text,ts,turn_id}],"before":<cursor|null>,"total":<rows>}`; a `notice` item adds `of` and, when it carries room messages, `messages:[{room,from,seq,text}]`; the completion stream's `event: row` carries the same item shape live. `limit` defaults to 50, at most 200; a `limit` or `before` that is not a number is `400 bad_request` | `history-page.json`, `history-turn.json` (`history_page`) |
| `GET /v1/sessions/{model}/queue` | `{"queued":[{"id","text_preview","ts"}]}`, in order | `queue-list-200.json` (`queue_route`) |
| `GET /v1/sessions/{model}/models` | the picker: `{current, models:[{id,label,window,hosting,available,current}]}`; `hosting` is `self` or `cloud`. A door that is down keeps its row with `available: false` and a `label` ending ` (down)`. When no daemon answers the read the body is `{current, models:[{id,label,current:true}], live:false}`, the stored model alone | `models-hosting.json` (`session_models_route`, `models_json`) |
| `GET /v1/sessions/{model}/children` | `{"children":[{id,title,state,model,started_ms,last_message_preview}]}`, `state` in `running`, `done`, `stopped mid-turn`, `idle`, `stopped` | `children-200.json` (`session_children_route`) |
| `GET /v1/sessions/{model}/children/{child}/transcript[?limit=&before=&reasoning=1]` | `{child,rows,total,dropped,next_before,open_cards?}`: one page of the child's rows, each with the `i` it has in the transcript; `limit` default 50, max 200 (`CHILD_PAGE_DEFAULT`, `CHILD_PAGE_MAX`) | `child-transcript-200.json`, `child-transcript-404.json` (`child_transcript_route`) |
| `GET /v1/sessions/{model}/tool/{call_id}` | `{"version":1,id,name,target,outcome,args,args_bytes,args_truncated,output,output_bytes,full,spill?}` | `tool-missing-spill-200.json`, `tool-404-no-call.json` (`tool_payload_route`) |
| `GET /v1/sessions/{model}/verbs` | `{"verbs":[{verb,args,about}]}`, this server's own first, then the daemon's | `verbs.json` (`verbs_route`) |
| `GET`/`HEAD /v1/sessions/{model}/media/{id}`, `…/blobs/{id}` | the bytes a media item or a row names, with their own `Content-Type` | `media.md` (`media_route`, `blob_route`) |

### The session, moved

| route | answers | golden |
|---|---|---|
| `POST /v1/sessions` `{"folder","host"}` or `{"project","host"?}`, with `"model"?,"mode"?,"prompt"?,"engine"?,"claude_session"?` | `201` with the row `GET /v1/sessions` spells for the new session (live, idle, `remote_control: true`). `host` must be in `/v1/hosts` or this box's own name, else `400 unknown_host`. A `folder` outside `/v1/folders` is asked of that box, and one that is not a directory there is `400 unknown_folder`. `project` names a row of the project registry in place of `folder`; both at once is `400 invalid_request`. `engine` is `letibot` or `claude`, and `claude_session` resumes a Claude Code session under `claude`. A refusal starts nothing. A start the chain refuses is `502 start_failed` with the chain's own sentence | `sessions-start-201.json`, `-400-folder.json`, `-400-host.json`, `-502.json`, `-502-consent.json` (`sessions_start_route`, `start_want`) |
| `POST /v1/sessions/{id}/wake {"model"?}` | resumed, `/remote-control on`: `200 {"session":<row>}`, the row as `GET /v1/sessions` spells it without `project`. `202 {"waking":true,"session":"<id>","message"}` when the resume is still replaying after 180 s; `GET …/status` says when it is live. `404 not_in_store`, `409 held_elsewhere`, `502 wake_failed`, and a model this box cannot answer to is `400 invalid_model` **and wakes nothing** (resolved first) | `sessions-wake-200.json`, `sessions-wake-404.json` (`sessions_wake_route`) |
| `POST /v1/sessions/{model}/interrupt` | `202 {"interrupting":true,"turn_id":…}` while a turn runs, `200 {"interrupting":false}` idle, `404` unknown model, `409 refused` when the daemon says no. **Open to every valid token whose line reaches the session**, `owner` or not | `interrupt-202.json`, `interrupt-200-idle.json`, `interrupt-404.json`, and the following turn ends on `_Stopped._` (`completion-interrupted.sse`) (`interrupt_route`) |
| `POST /v1/sessions/{model}/verb {"line":"/effort low"}` | `200 {verb, ok, text}`, `text` being the daemon's own reply. `400 no_line`, `400 unknown_verb` for a word nobody knows, `400 verb_not_allowed` for a verb the daemon knows and a chat may not run (`/login`, `/gate`) and for `/restart`, which needs the launcher, `400 no_title` for `/rename` with no title | `verb-200-compact.json`, `verb-200-effort.json`, `verb-400-not-allowed.json` (`verb_route`) |
| `POST /v1/sessions/{model}/model {"llm","when"?}` | `200 {current, applies}`, `applies` being the moment the switch took. `when` is `now`, `turn_end` (the default), `next_round` or `on_compaction`. `400 unknown_model`, `400 bad_when`, `409 window_too_small` carrying `resident` and `window` beside the message | `model-200.json`, `model-400.json` (`session_model_route`) |
| `POST /v1/sessions/{model}/mode {"mode"}` | `200 {mode}`, spelled as the daemon's row spells it. `allow-all` is a person's answer and so is **asked**: `202 {pending_card}`. `400 unknown_mode`, `409 refused` with the daemon's sentence | `mode-200.json`, `mode-202-consent.json` (`session_mode_route`) |
| `POST /v1/sessions/{model}/visibility {"visible"}` | `200 {visible}`: whether a person is looking at the page. `400 no_visible`, `502 daemon_too_old` below protocol 95 | `visibility-200.json` (`session_visibility_route`) |
| `POST /v1/sessions/{model}/blobs` | the raw body, named by `X-Filename`, into the box's store: `201 {id,mime,bytes,kind}`; `400 empty_body` | `blobs-upload-201.json` (`blob_upload_route`) |
| `DELETE /v1/sessions/{model}/queue/{id}` | `200 {"withdrawn":"<id>"}` while it waits; `404 not_queued` when its turn started, it was taken back, or it was never queued here | `queue-withdraw-200.json`, `queue-withdraw-404.json` (`queue_withdraw_route`) |
| `POST /v1/sessions/{model}/todos {"content","status"?}` | `202 {"accepted":true,…}` with the row on the **operator's** half; `400 no_content`, `400 bad_status`, `409 already_there` (a row's words are its key) | `todos-post-202.json` (`board_add_row_route`) |
| `PATCH /v1/sessions/{model}/todos {"content","status"}` | `202`, moving the state of a row on the operator's half; `403 not_yours` for a row the model wrote, `404 no_row` for words no row carries | `todos-patch-403-not-yours.json` (`board_move_row_route`) |
| `GET`/`PUT`/`DELETE /v1/sessions/{model}/selection`; `PUT` takes `{"rev"?,"entries","attached"?}`, `DELETE` takes `?rev=` | `200 {v, rev, entries, attached}`, the selection every head of the session shares. A container is the TUI's `{message: <item id>, part: 0, block}` plus `fence`, the sha256 of the diagram's trimmed source; a `PUT` may name one as `{fence}` alone. `409 stale_rev` with what is stored, `422 unknown_fence`, `400 bad_selection`, `413 selection_too_large`, `501 selection_unsupported` (daemon below protocol 96). A write another head made is pushed as `{"type":"selection","rev","by",…}` | `selection-200.json` (`head_api/selection.rs::selection_route`) |

`GET /v1/sessions/{model}/todos` answers every row with its `status`, the author `by` and the
`needs` it waits on (`todos-200.json`, `board_read_route`). Both writes are accepted, not applied:
the row lands when the daemon takes it, and `GET` is how it is read back. A daemon that takes the
write and never answers is `504 no_answer` (`write_board`).

`held` is additive and always drawn: `null` on a row a wake can act on, and `{box, head, pid,
since_ms}` when another live process holds the session and the daemon serving its folder does not
answer with it - the one case `POST /v1/sessions/{id}/wake` answers `409 held_elsewhere`. `box` is
the box the claim names, `head` the holding daemon's folder when a launcher record places its pid
(else `null`), `since_ms` when the claim was taken. `harnessd::writer::holder` is the rule both the
list and the resume door read, so they cannot disagree (`crates/bridge/src/fleet.rs::head_rows`,
`::Held`).

`board_cards` counts the board questions relayed onto the session from other seats. They are answered
from its dock and never make its `state` `asking` (`crates/bridge/src/fleet.rs::asks_of`).

A row of `/v1/models` and a `…/status` body whose daemon runs an older build also carry
`"stale": true`, `daemon_protocol` and `stale_note` (`crates/bridge/src/head_api.rs::put_stale`).

## What a chat message is, and is not

IS, and it is the rule that keeps one record.

* A chat message is **always a prompt**. This server never guesses that a message answers a card
  (`crates/bridge/src/head_api.rs`, module comment), and a verb is never parsed out of text:
  `/compact` typed into LibreChat reaches the model as words. The one exception is a message that is
  exactly `/stop`, which interrupts the running turn (`::stop_route`).
* Of the whole `messages` array a chat sends, only the **last `user` message** is used: the session
  keeps its own context on its daemon (`::last_user_message`).
* The prompt is a normal operator row, the last user message as typed, attributed to the operator
  with the head recorded as `librechat:<label>`; one message, one record row, no operator-only side
  rows (`docs/remote-control.md`, "The record").
* The delivery lane is explicit: `"delivery": "steer"` or `"queue"`, absent or `null` is `queue`;
  a word outside the two is `400 unknown_delivery` and sends nothing (`::delivery_of`).
  A follow completion, which sends no prompt, refuses the key whatever it holds, `null` included:
  `400 delivery_needs_prompt` (`::chat_route`).
* The completion stream carries the record's `notice` and `user` rows the text does not draw as
  additive `event: row` events, each `data` one item of the history shape above (`{seq,role,text,ts,
  turn_id}`, a notice adding `of` and `messages`). A live row and the history row of the same
  transcript row are the same item; the prompt the completion itself sent is not echoed, and no
  fence version or `PROTOCOL_VERSION` moves (`docs/remote-control.md`, "Rows beside the chunks").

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
