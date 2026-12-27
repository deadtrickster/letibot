# Errors

Every error code head-api answers today, in one table, with the shape it arrives in. The shape
problem is real and is the first thing here, because a client that branches on `code` has to know it.

## The five shapes

IS. head-api answers failures in five different bodies. A client must handle all five.

| shape | body | used by | builder |
|---|---|---|---|
| OpenAI error | `{"error":{"message":…,"type":"invalid_request_error"}}` | the chat route's own refusals, `401`, `405`, `404` for an unknown path, and every refusal that has not been given a code yet | `crates/bridge/src/head_api.rs::openai_error`, `::openai_error_header` |
| OpenAI error with a code | the same plus `"code"` | `follow_needs_stream`, `delivery_needs_prompt`, `unknown_delivery`, `chat_head_unsupported` | `::openai_error_code` |
| API error | `{"error":{"code":…,"message":…}}` | everything else that has a code | `::api_error` |
| flat error | `{"error":"<code or sentence>"}` (a **flat string**), with route-specific keys beside it | `POST /v1/cards/answer`, `POST /v1/cards/secret`, mode consent, `…/selection` | `::card_error`, `crates/bridge/src/head_api/selection.rs::error_body` |
| flat error with a code | `{"error":"stale","code":"card_expired"}`, `{"error":"not_owner","code":"not_owner","message":…}` | `POST /v1/cards/answer` on a card that is gone, or on an answer only an owner may give | `::card_expired`, `::not_owner_answer` |

Two consequences a client will hit:

* `401`, `405` and the catch-all `404 {"error":{"message":"no route /x","type":…}}` carry **no
  `code`** at all (`::handle`). The one `405` with a code is `wrong_method`, on a room's pins,
  reactions and search (`crates/bridge/src/head_api/marks.rs::wrong_method`).
* On the two card routes the `error` value is sometimes a machine code (`stale`,
  `pattern_not_allowed`, `use_secret_route`, `value_too_long`) and sometimes a sentence for a human
  ("`model` and `req_id` are required", `::cards_answer_route`). A client matching on the string
  must expect both, and cannot tell them apart structurally.

A mid-stream failure is a sixth case: an OpenAI error chunk with `type: "server_error"` and
`code: "turn_failed"` inside the SSE body (`::turn_error`). Before the stream has opened, and for
`stream: false`, the same body is a `502`.

## The table

IS. "Shape" is the one the code arrives in: `api`, `openai`, `openai+code`, or `flat` for the last two
rows above. "Where" is a function of `crates/bridge/src/head_api.rs` unless it names a file, and a
file is under `crates/bridge/src/`. "Golden" is the pinned file under
`crates/bridge/tests/fixtures/head_api/`.

### 400

| code | shape | is | where | golden |
|---|---|---|---|---|
| `invalid_request` | api | a body that is not JSON, is not an object, or has a field of the wrong type: room posts, marks, pins and reactions, a start, a wake, a seat message or answer, a folder check | `rooms_post_route`, `start_want`, `sessions_wake_route`, `head_api/marks.rs`, `head_api/seats.rs`, `head_api/folder_check.rs` | - |
| `invalid_query` | api | `since`, `last` or `thread` on a room read is not a number; a room search with no `q`; `GET /v1/term` with a bad `target`, `name`, `session`, `rows` or `cols` | `rooms_read_route`, `head_api/marks.rs::search_route`, `head_api/term.rs::parse_query` | - |
| `invalid_kind` | api | a room post's `kind` is not one of the six named kinds; refused before a frame is sent | `rooms_post_route`, `head_api/rooms.rs::kind_of` | - |
| `dm_needs_to` | api | a post in `dm` that names neither `to` nor `thread` | `rooms_post_route` | - |
| `bad_emoji` | api | a reaction that is not one word of 1 to 16 bytes, or one more than the line takes | `head_api/marks.rs::react_route`, `::mark_error` | - |
| `empty_body` | api | a blob upload with no bytes, on a session or a room | `blob_upload_route`, `rooms_blob_upload_route` | - |
| `unknown_folder` | api | `POST /v1/sessions` or a project edit names a folder that is not on that box, or a start names none; nothing is started | `sessions_start_route`, `start_want`, `head_api/projects.rs` | `sessions-start-400-folder.json` |
| `unknown_host` | api | a start or a folder check names a host `GET /v1/hosts` does not list | `sessions_start_route`, `head_api/folder_check.rs` | `sessions-start-400-host.json` |
| `unknown_project` | api | a start names a `project` the registry does not hold | `StartWant::resolve_project` | - |
| `no_folder_on_host` | api | a start's `project` has no folder on the named `host` | `StartWant::resolve_project` | - |
| `unknown_engine` | api | a start's `engine` is neither `letibot` nor `claude` | `claude_model` | - |
| `invalid_project` | api | a project add or edit whose body the registry refuses | `head_api/projects.rs` | - |
| `invalid_model` | api | `POST …/wake` names a model this box cannot answer to; resolved first, so nothing is woken | `sessions_wake_route` | - |
| `unknown_model` | api | `POST …/model` names a door this box cannot take | `session_model_route` | `model-400.json` |
| `bad_when` | api | a `when` that names no moment (`now`, `turn_end`, `next_round`, `on_compaction` are the ones it does) | `session_model_route` | - |
| `unknown_mode` | api | `POST …/mode` names a point that does not exist | `session_mode_route` | - |
| `no_visible` | api | `POST …/visibility` without a boolean `visible` | `session_visibility_route` | - |
| `no_line` | api | `POST …/verb` with no `line` | `verb_route` | - |
| `unknown_verb` | api | a verb word nobody knows, or a line that does not begin with `/` | `verb_route`, `verb_allowed` | - |
| `verb_not_allowed` | api | a verb the daemon knows and a chat may not run (`/login`, `/gate`) and `/restart`, which needs the launcher | `verb_allowed` | `verb-400-not-allowed.json` |
| `no_title` | api | `/rename` with no title on the line | `verb_route` | - |
| `no_content` | api | a board write with no row words, on a session's board or a seat's | `board_add_row_route`, `board_move_row_route`, `head_api/seats.rs` | - |
| `bad_status` | api | a board write whose state is outside the five words | `board_add_row_route`, `board_move_row_route` | - |
| `bad_request` | api | a history page's `limit` or `before`, or a Claude Code cursor, that is not a number | `bad_request`, `head_api/claude_code.rs::history_route`, `::events_route` | - |
| `bad_id` | api | a Claude Code session id that is not a uuid | `head_api/claude_code.rs::locate` | - |
| `invalid_answer` | api | a seat board's answer the question's options refuse (`choice` out of range, a note with no choice, two answers in one body); the question stays open | `head_api/seats.rs::answer_of`, `::answer_live`, `::settle_rows` | - |
| `not_websocket` | api | `GET /v1/term` without the websocket upgrade headers | `head_api/term.rs::prepare` | - |
| `unknown_delivery` | openai+code | a `delivery` word outside `steer` and `queue`; nothing is sent | `chat_route`, `delivery_of` | - |
| `delivery_needs_prompt` | openai+code | `delivery` on a follow completion, which sends no prompt | `chat_route` | - |
| `follow_needs_stream` | openai+code | `letibot.follow` with `stream` false | `chat_route` | - |
| `pattern_not_allowed` | flat | a `pattern` on any choice but an own card's `allow_always`, or on a question | `cards_answer_route` | `cards-answer-pattern-400.json` |
| `value_too_long` | flat | a secret value over 1024 bytes (`SECRET_VALUE_MAX`); the reply does not echo what was sent | `cards_secret_route` | `cards-secret-400-too-long.json` |
| `use_secret_route` | flat | `POST /v1/cards/answer` aimed at a value card; the card stays open | `cards_answer_route` | `cards-secret-400-answer.json` |
| `bad_selection` | flat | a selection `PUT` whose body does not parse; `message` says which part | `head_api/selection.rs::parse_write` | - |
| *(no code)* | flat | the body is not JSON; `model` or `req_id` missing; both `choice` and `text`; neither; `choice` out of range; `text` on a permission or a mode card; `allow_always` on a board card | `cards_answer_route`, `consent_answer`, `cards_secret_route` | `cards-answer-400-out-of-range.json`, `cards-secret-400-both.json`, `cards-secret-400-neither.json` |
| *(the room's own)* | api | any other refusal of the room, under the room's code | `head_api/rooms.rs::RoomError::reply` | `rooms-post-400-too-long.json` |

### 401 to 504

| status | code | shape | is | where | golden |
|---|---|---|---|---|---|
| 401 | *(none)* | openai | no bearer at all, or a token that is not this server's; carries the `WWW-Authenticate` challenge | `handle` | - |
| 401 | *(none)* | openai | an operator route without the operator secret from `head-api.json`; the same challenge | `operator_route` | - |
| 403 | `not_owner` | api | a valid token whose line carries no `owner`, on any owner-only route | `require_owner` | `sessions-403-not-owner.json`, `history-403-not-owner.json` |
| 403 | `not_owner` | flat | a card answer only an owner may give: `allow_session`, `allow_always`, a typed `pattern`, a mode change confirmed | `not_owner_answer` | - |
| 403 | `insufficient_scope` | api | a token whose line has a `scope=` without `media:read`, on the media and blob routes | `require_scope` | `blobs-403-insufficient-scope.json` |
| 403 | `not_yours` | api | a board `PATCH` moving a row the model wrote | `move_operator_row` | `todos-patch-403-not-yours.json` |
| 403 | `outside_workspace` | api | a media file that resolves outside the session's workspace; it is not read at all, and the refusal does not echo the path | `head_api/media.rs::NoBytes::status` | `media-403-outside.json` |
| 404 | `no_session` | api | a model no exposed session answers to, on the tool, media, blob, children and board routes; a Claude Code id this box does not hold; a hub's secret card for another box | `tool_payload_route`, `open_board_session`, `head_api/claude_code.rs::locate`, `head_api/hub.rs::route` | - |
| 404 | *(none)* | openai / flat | the same sentence on the chat, interrupt, status, modes, models, verb, queue and visibility routes, and flat on the card routes; also a session the token's line does not reach | `addressed`, `no_session_said` | `interrupt-404.json` |
| 404 | `session_stopped` | api | a chat message from a token without `owner` to a session whose daemon is down; nothing is woken or sent | `chat_route` | `chat-stopped-not-owner.json` |
| 404 | `not_in_store` | api | `POST …/wake` for a session id the store does not hold | `sessions_wake_route` | `sessions-wake-404.json` |
| 404 | `no_child` | api | a child of another session: never somebody else's transcript | `child_transcript_route` | `child-transcript-404.json` |
| 404 | `no_call` | api | a call id the session does not hold; it never says what the call held | `tool_payload_route` | `tool-404-no-call.json` |
| 404 | `no_media` | api | an id the session's rows hold no media or blob for, or a file that is gone (an unreadable file is `502 no_media`) | `media_route`, `blob_route`, `head_api/media.rs::NoBytes::status` | `media-404-no-media.json`, `blobs-404-not-named.json` |
| 404 | `blob_gone` | api | a blob the store deleted; the sentence says when and why | `head_api/blobs.rs::refusal` | - |
| 404 | `no_row` | api | a board `PATCH` for words no row carries: words that are not a row are not an invitation to add one; the seat board's `answer` says it too | `move_operator_row`, `head_api/seats.rs::no_row_said` | - |
| 404 | `no_seat`, `no_board` | api | a seat id nobody holds; a seat with no board on this box | `head_api/seats.rs::no_seat_said`, `::no_board_said` | - |
| 404 | `no_project` | api | a project name the registry does not hold | `head_api/projects.rs` | - |
| 404 | `no_message` | api | a pin or a reaction on a line the room no longer holds | `head_api/marks.rs::mark_error` | - |
| 404 | `no_route` | api | an unknown tail under `/v1/claude-code/sessions/{id}/` | `head_api/claude_code.rs::route` | - |
| 404 | `term_off` | api | `GET /v1/term` on a head-api started without `--term`; answered to any valid token, before the owner check | `term_route` | - |
| 404 | `not_queued` | api | a queue take-back after the row's turn started, after it was taken back, or for a row never queued here | `queue_withdraw_route` | `queue-withdraw-404.json` |
| 404 | `stale` | flat | `POST /v1/cards/secret` on a card that is no longer open | `cards_secret_route` | `cards-secret-404-stale.json` |
| 404 | `unknown_chat_room`, `unknown_room`, `not_your_room`, `unknown_blob` | api | the room's own codes, passed through: a room no derivation would have written, a project room of another box, a blob the store does not hold | `head_api/rooms.rs::RoomError::reply` | `rooms-read-404.json` |
| 405 | *(none)* | openai | `wrong method` on any route, including the pairing routes | `handle` | - |
| 405 | `wrong_method` | api | the same on a room's `/pins`, `/reactions` and `/search` | `head_api/marks.rs::wrong_method` | - |
| 409 | `card_expired` (`error: "stale"`) | flat | `POST /v1/cards/answer` on a card that is gone, already answered, or whose session is no longer exposed; a client locks the card and re-reads `GET /v1/cards` | `card_expired` | `cards-answer-409-stale.json` |
| 409 | `window_too_small` | api, plus two extra keys | the door's window cannot hold the conversation and no door could fold it to fit; `resident` and `window` ride beside the message | `session_model_route` | - |
| 409 | `already_there` | api | a board row with those exact words already on the board: a row's words are its key | `add_operator_row` | - |
| 409 | `no_question` | api | `POST /v1/seats/{id}/todos/answer` for a row that is not waiting on that question any more (a question already answered is `200` with `already: true`, not this) | `head_api/seats.rs::no_question_said` | - |
| 409 | `held_elsewhere` | api | a wake, or a seat board's answer on a session, that another live process holds; the sentence names the holder - the same rule the session list's `held` reads | `sessions_wake_route`, `head_api/seats.rs::held_said` | - |
| 409 | `refused` | api | the daemon's own refusal of a mode move or of an interrupt | `session_mode_route`, `interrupt_route` | - |
| 409 | `project_exists` | api | a project add under a name the registry holds | `head_api/projects.rs` | - |
| 409 | `stale_rev` | flat | a selection write at a `rev` the daemon has moved past; what is stored rides beside it | `head_api/selection.rs` | - |
| 409 | *(daemon's sentence)* | flat | the daemon's refusal of a program's `allow-all` consent; the card stands | `consent_answer` | - |
| 410 | *(none)* | openai | a pairing code that expired, was declined, or was already used | `head_api/pair.rs::PairError::status` | - |
| 413 | *(none)* | openai | a request body over its bound (`transport.md`) | `handle` | - |
| 413 | `too_large` | api | a media file over 64 MiB, naming both numbers; the cap is the size at that moment | `head_api/media.rs::NoBytes::status` | `media-413-too-large.json` |
| 413 | `blob_too_large` | api | a room upload over 8 MiB | `rooms_blob_upload_route` | - |
| 413 | `selection_too_large` | flat | a selection over 64 KiB or 200 entries | `head_api/selection.rs::MAX_BYTES`, `::MAX_ENTRIES` | - |
| 415 | `bad_mime` | api | a room upload that is neither a picture nor text named `.txt` | `rooms_blob_upload_route` | - |
| 422 | `unknown_fence` | flat | a selection naming a diagram digest no recent message draws | `head_api/selection.rs` | - |
| 429 | *(none)* | openai | pairing rate limited (over six starts a minute from one address), or too many pairs waiting (over 16) | `head_api/pair.rs::PairError::status` | - |
| 500 | `store_unreadable`, `store_unwritable`, `store_error`, `no_store` | api | the session store or the blob store could not be read or written. `store_error` is the history route's, `no_store` the tool, media and blob routes' | `sessions_list_json`, `store_error`, `blob_upload_route`, `head_api/seats.rs` | - |
| 500 | `marks_unwritable` | api | the room read marks could not be kept | `rooms_marks_route` | - |
| 500 | `registry_unreadable`, `registry_unwritable` | api | the project registry could not be read or written | `head_api/projects.rs` | - |
| 500 | `projects_unreadable`, `transcript_unreadable` | api | Claude Code's own files could not be read | `head_api/claude_code.rs` | - |
| 500 | `term_unavailable` | api | `GET /v1/term`: the pty or the command did not start | `head_api/term.rs::serve` | - |
| 500 | *(none)* | openai | the token file could not be written during pairing, or the store could not be read on a route without a code | `operator_approve_route`, `addressed` | - |
| 501 | `selection_unsupported` | flat | the daemon speaks a protocol below `SELECTION_SINCE` and keeps no selection | `head_api/selection.rs` | - |
| 502 | `no_daemon` | api | the daemon holding the session will not answer the read or the write | `tool_payload_route`, `open_board_session`, `write_board` | - |
| 502 | `no_board` | api | a seat's board could not be read | `head_api/seats.rs` | - |
| 502 | `refused` | api | the daemon refused a board write or a seat's answer | `write_board`, `head_api/seats.rs::wait_answered` | - |
| 502 | `start_failed` | api | the start chain refused the start (an unknown mode, a host whose daemon holds the folder elsewhere, `allow-all` with no person's head to confirm on), with the chain's own sentence | `sessions_start_route` | `sessions-start-502.json`, `sessions-start-502-consent.json` |
| 502 | `wake_failed` | api | anything else a wake could not do, on the wake route or for a chat message to a stopped session | `sessions_wake_route`, `chat_route` | - |
| 502 | `daemon_too_old` | api | the daemon holding this session speaks a protocol below the one the route needs: `QUEUE_READ_SINCE` for the queue, `HEAD_VISIBILITY_SINCE` for `…/visibility`; restart it | `queue_route`, `queue_withdraw_route`, `session_visibility_route` | - |
| 502 | `chat_head_unsupported` | openai+code | the daemon holding this session does not take a chat head's prompt; nothing was sent | `chat_route` | - |
| 502 | `host_unreachable` | api | the box a folder is asked of does not answer | `head_api/folder_check.rs` | - |
| 502 | `turn_failed` | openai, `type: "server_error"` | the turn failed before the stream opened, or with `stream: false` | `turn_error` | - |
| 502 | *(none)* | openai / flat | an attach failure, a frame the daemon would not take or did not answer in time, a consent frame nobody answered | `chat_route`, `queue_route`, `consent_answer` | - |
| 503 | `room_unreachable` | api | no coordinator at the socket, or the connection and the redial both died; names the socket, never an empty list | `head_api/rooms.rs::RoomError::reply` | - |
| 503 | `session_waking` | api | a chat message to a session whose resume is still replaying; nothing was sent, send it again | `chat_route` | - |
| 503 | `blob_on_host` | api | the bytes are still on the host that made them; ask again later | `head_api/blobs.rs::refusal` | - |
| 503 | `box_unreachable`, `box_unlinked` | api | a hub's box that does not answer, or one with no usable link token; never retried | `head_api/hub.rs::unreachable`, `::proxy` | - |
| 503 | `term_unavailable` | api | `GET /v1/term`: neither byobu nor tmux, or no `letibot`, on the box | `head_api/term.rs::command_for` | - |
| 504 | `no_answer` | api | the daemon took a board write or a seat's answer and never answered for it within 10 s; the frame was sent once and may still apply | `write_board`, `head_api/seats.rs::wait_answered` | - |

The room's own refusals are passed through with **the room's code and the room's sentence**, so a chat
shows what the room said rather than head-api's paraphrase (`::room_error`, `docs/remote-control.md`,
"The box's rooms"). `chat_too_long` (a line over the room's 4000 bytes) is the common one
(`fixtures/rooms-post-400-too-long.json`).

## Known-issue pointers

Every body built by `api_error` or `openai_error_code` gains `error.known_issue: {row, title,
url?}` when the operator's `known-issues.toml` (the letibot config dir) has an `[[issue]]` whose
`code` is the error's. The key is additive and absent otherwise; the file is re-read when its mtime
moves (`crates/bridge/src/head_api/known_issues.rs::annotate`). The flat errors never gain it.

## What is deliberately not an error

IS. Four behaviours that a client might expect to be errors and must not treat as such:

* a stream the client aborted is a **detach**, not a failure; the turn carries on
  (`transport.md`, "Disconnects");
* an idle session's follow completion answers `200` with one empty `delta.content` and `stop`, not
  `404` (`fixtures/completion-follow-idle.sse`);
* `POST …/interrupt` on an idle session is `200 {"interrupting":false}`, not an error
  (`fixtures/interrupt-200-idle.json`);
* a provider trouble mid-stream is a `letibot-notice` fence, and the stream still closes with
  `stop` and `[DONE]` (`fixtures/completion-trouble.sse`).

## PROPOSED

1. **One shape.** PROPOSED: every failure is
   `{"error":{"code","message","type","status"}}`, the card routes included, with the flat string
   kept for one release as `error_code` alongside so existing clients keep working. This is the
   single cheapest fix in this directory: today a client that wants to distinguish "card is gone"
   from "you sent me a bad body" on the card routes is string-matching.
2. **A code on every refusal.** `401`, `405`, the catch-all `404`, the pairing `410`s and `429`, and
   the attach failures should carry codes (`no_token`, `bad_token`, `wrong_method`, `no_route`,
   `code_expired`, `code_denied`, `code_used`, `rate_limited`, `pairing_busy`, `no_daemon`). The
   pairing statuses are already distinct HTTP codes, so a client can branch on status today; the
   `code` is what survives a proxy that rewrites status.
3. **Codes as a published enum.** `conformance.md` proposes a machine-readable case list; the code
   set is the first thing in it, so a client can check "does this server answer `not_owner` at all"
   against a manifest instead of against this table.
4. **`Retry-After` on the 429 and the 504.** The pairing rate limit already knows the window
   (`START_WINDOW`) and the board write knows its patience
   (`BOARD_PATIENCE`). Both should say the number in the response instead of
   leaving a client to guess a backoff.
