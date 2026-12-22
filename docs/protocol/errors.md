# Errors

Every error code head-api answers today, in one table, with the shape it arrives in. The shape
problem is real and is the first thing here, because a client that branches on `code` has to know it.

## The four shapes

IS. head-api answers failures in four different bodies. A client must handle all four.

| shape | body | used by | builder |
|---|---|---|---|
| OpenAI error | `{"error":{"message":…,"type":"invalid_request_error"}}` | the chat route's own refusals, `401`, `405`, `404` for an unknown path, and every route that has not been given a code yet | `openai_error` `crates/bridge/src/head_api.rs:2474-2482` |
| OpenAI error with a code | the same plus `"code"` | `follow_needs_stream`, `delivery_needs_prompt`, `unknown_delivery` | `openai_error_code` `head_api.rs:2484-2494` |
| API error | `{"error":{"code":…,"message":…}}` | the session, board, model, mode, verb, start, wake and queue routes | `api_error` `head_api.rs:3096-3104` |
| card error | `{"error":"<code or sentence>"}` (a **flat string**) | `POST /v1/cards/answer`, `POST /v1/cards/secret`, mode consent | `card_error` `head_api.rs:7180-7182` |

Two consequences a client will hit:

* `401`, `405` and the catch-all `404 {"error":{"message":"no route /x","type":…}}` carry **no
  `code`** at all (`head_api.rs:2913`, `:2936-2944`, `:3081-3087`).
* On the two card routes the `error` value is sometimes a machine code (`stale`,
  `pattern_not_allowed`, `use_secret_route`, `value_too_long`) and sometimes a sentence for a human
  ("`model` and `req_id` are required", `head_api.rs:7048`, `:7055`). A client matching on the string
  must expect both, and cannot tell them apart structurally.

A mid-stream failure is a fifth case: an OpenAI error chunk with `type: "server_error"` and
`code: "turn_failed"` inside the SSE body (`turn_error` `head_api.rs:2496-2506`).

## The table

IS. "Shape" is the one the code arrives in. "Golden" is the pinned file under
`crates/bridge/tests/fixtures/head_api/`.

### 400

| code | shape | is | cite | golden |
|---|---|---|---|---|
| `invalid_request` | api | the rooms POST body is not JSON, is not an object, or has no `text` | `head_api.rs:3466-3486` | - |
| `invalid_query` | api | `since`, `last` or `thread` on a room read is not a number | `head_api.rs:3444-3455` | - |
| `invalid_kind` | api | a room post's `kind` is not one of the six named kinds; refused before a frame is sent | `head_api.rs:3518`, `head_api/rooms.rs:27-41` | - |
| `unknown_folder` | api | `POST /v1/sessions` names a folder `GET /v1/folders` does not list; nothing is started | `head_api.rs:4298`, `:4370` | `sessions-start-400-folder.json` |
| `unknown_host` | api | the same for a host `GET /v1/hosts` does not list | `head_api.rs:4309`, `:4371` | `sessions-start-400-host.json` |
| `invalid_model` | api | `POST …/wake` names a model this box cannot answer to; resolved first, so nothing is woken | `head_api.rs:3626`, `:3634-3641` | - |
| `unknown_model` | api | `POST …/model` names a door this box cannot take | `head_api.rs:5465` | `model-400.json` |
| `bad_when` | api | a `when` that names no moment (`now`, `turn_end`, `on_compaction` are the ones it does) | `head_api.rs:5404` | - |
| `unknown_mode` | api | `POST …/mode` names a point that does not exist | `head_api.rs:5519` | - |
| `no_line` | api | `POST …/verb` with no `line` | `head_api.rs:5035-5042` | - |
| `unknown_verb` | api | a verb word nobody knows, or a line that does not begin with `/` | `head_api.rs:5044-5056` | - |
| `verb_not_allowed` | api | a verb the daemon knows and a chat may not run (`/login`, `/gate`) and `/restart`, which needs the launcher | `head_api.rs:5009`, `:5017` | `verb-400-not-allowed.json` |
| `no_title` | api | `/rename` with no title on the line | `head_api.rs:5062-5069` | - |
| `no_content` | api | a board write with no row words | `head_api.rs:6598`, `:6632` | - |
| `bad_status` | api | a board write whose state is outside the five words | `head_api.rs:6602`, `:6636` | - |
| `unknown_delivery` | openai+code | a `delivery` word outside `steer` and `queue`; nothing is sent | `head_api.rs:5769` | - |
| `delivery_needs_prompt` | openai+code | `delivery` on a follow completion, which sends no prompt | `head_api.rs:5758-5764` | - |
| `follow_needs_stream` | openai+code | `letibot.follow` with `stream` false | `head_api.rs:5750-5756` | - |
| `pattern_not_allowed` | card | a `pattern` on any choice but an own card's `allow_always`, or on a question | `head_api.rs:7060-7063`, `:7112-7113` | `cards-answer-pattern-400.json` |
| `value_too_long` | card | a secret value over 1024 bytes (`SECRET_VALUE_MAX`); the reply does not echo what was sent | `head_api.rs:7221`, `:284-287` | `cards-secret-400-too-long.json` |
| `use_secret_route` | card | `POST /v1/cards/answer` aimed at a value card; the card stays open | `head_api.rs:7096-7108` | `cards-secret-400-answer.json` |
| *(no code)* | card | the body is not JSON; `model` or `req_id` missing; both `choice` and `text`; neither; `choice` out of range; `text` on a permission card; `text` on a mode card | `head_api.rs:7034`, `:7048`, `:7055`, `:7121`, `:7127`, `:5680-5683` | `cards-answer-400-out-of-range.json`, `cards-secret-400-both.json`, `cards-secret-400-neither.json` |

### 401, 403, 404, 405, 409, 410, 413, 429, 500, 502, 503, 504

| status | code | shape | is | cite | golden |
|---|---|---|---|---|---|
| 401 | *(none)* | openai | no bearer at all, or a token that is not this server's; answered before the route is looked at | `head_api.rs:2934-2945` | `sessions-403-not-owner.json` is the owner case, not this one |
| 401 | *(none)* | openai | an operator route without the operator secret from `head-api.json` | `head_api.rs:3236-3246` | - |
| 403 | `not_owner` | api | a valid token whose line carries no `owner`, on any owner-only route | `head_api.rs:3106-3118` | `sessions-403-not-owner.json`, `history-403-not-owner.json` |
| 403 | `not_yours` | api | a board `PATCH` moving a row the model wrote | `head_api.rs:6715-6723` | `todos-patch-403-not-yours.json` |
| 403 | `outside_workspace` | api | a media file that resolves outside the session's workspace; it is not read at all, and the refusal does not echo the path | `head_api/media.rs:242`, `:249` | `media-403-outside.json` |
| 404 | `no_session` | api | a model no exposed session answers to (also reached as `openai_error` on the chat and cards routes, with the same sentence) | `head_api.rs:5972`, `:6049`, `:6252`, `:6325`; `no_session_said` | `interrupt-404.json` |
| 404 | `not_in_store` | api | `POST …/wake` for a session id the store does not hold | `head_api.rs:3637`, `:3649` | `sessions-wake-404.json` |
| 404 | `no_child` | api | a child of another session: never somebody else's transcript | `head_api.rs:6338` | `child-transcript-404.json` |
| 404 | `no_call` | api | a call id the session does not hold; it never says what the call held | `head_api.rs:5985-5990` | `tool-404-no-call.json` |
| 404 | `no_media` | api | an id the session's rows hold no media for, or a file that is gone (an unreadable workspace is also `502 no_media`) | `head_api/media.rs:241`, `:244` | `media-404-no-media.json` |
| 404 | `no_row` | api | a board `PATCH` for words no row carries: words that are not a row are not an invitation to add one | `head_api.rs:6704-6712` | - |
| 404 | `not_queued` | api | a queue take-back after the row's turn started, after it was taken back, or for a row never queued here | `head_api.rs:3949` | `queue-withdraw-404.json` |
| 404 | `stale` | card | `POST /v1/cards/secret` on a card that is no longer open | `head_api.rs:7186-7188` | `cards-secret-404-stale.json` |
| 404 | `unknown_chat_room` | api | a room no derivation would have written (the room's own code, passed through) | `head_api/rooms.rs:58-64` | `rooms-read-404.json` |
| 404 | `not_your_room` | api | a project room of another box (the room's own code) | `head_api/rooms.rs:58-64` | - |
| 405 | *(none)* | openai | `wrong method` on any route, including the pairing routes | `head_api.rs:2913`, `:2950`, `:2964`, `:2971`, `:2978`, `:2989`, `:3010`, `:3018`, `:3040`, `:3053`, `:3067`, `:3082-3086` | - |
| 409 | `stale` | card | `POST /v1/cards/answer` on a card that is gone or already answered | `head_api.rs:7095-7107` | `cards-answer-409-stale.json` |
| 409 | `window_too_small` | api, plus two extra keys | the door's window cannot hold the conversation; `resident` and `window` ride beside the message (R705) | `head_api.rs:5450-5463` | - |
| 409 | `already_there` | api | a board row with those exact words already on the board: a row's words are its key | `head_api.rs:6672-6680` | - |
| 409 | `refused` | api | the daemon's own refusal of a mode move | `head_api.rs:5545` | - |
| 409 | *(daemon's sentence)* | card | the daemon's refusal of a program's `allow-all` consent; the card stands | `head_api.rs:5722-5723` | - |
| 410 | *(none)* | openai | a pairing code that expired, was declined, or was already used (`PairError::Expired`, `Denied`, `AlreadyUsed`) | `head_api/pair.rs:93-101` | - |
| 413 | `too_large` | api | a media file over 64 MiB, naming both numbers; the cap is the size at that moment | `head_api/media.rs:243` | `media-413-too-large.json` |
| 429 | *(none)* | openai | pairing rate limited (over six starts a minute from one address), or too many pairs waiting (over 16) | `head_api/pair.rs:20-25`, `:96` | - |
| 500 | `store_unreadable` | api | the session store could not be read | `head_api.rs:3428`, `:3641`, `:3673`, `:4292`, `:4463` | - |
| 500 | *(none)* | openai | the token file could not be written during pairing | `head_api.rs:3301-3305` | - |
| 502 | `no_daemon` | api | the daemon holding the session will not answer the read or the write | `head_api.rs:5978`, `:5982`, `:6055`, `:6059`, `:6356`, `:6362`, `:6668`, `:6701` | - |
| 502 | `start_failed` | api | the start chain refused the start (an unknown mode, a host whose daemon holds the folder elsewhere, `allow-all` with no person's head to confirm on), with the chain's own sentence | `head_api.rs:4334`, `:4338` | `sessions-start-502.json`, `sessions-start-502-consent.json` |
| 502 | `wake_failed` | api | anything else a wake could not do | `head_api.rs:3651`, `:3669` | - |
| 502 | `daemon_too_old` | api | the daemon holding this session speaks a protocol below 93 and does not answer queue reads or take-backs; restart it | `head_api.rs:3837-3846`, `:3912-3921` | - |
| 502 | *(none)* | openai / card | an attach failure, a frame the daemon would not take, a consent frame nobody answered | `head_api.rs:3835`, `:3849-3853`, `:5688`, `:5694`, `:5724-5728` | - |
| 503 | `room_unreachable` | api | no coordinator at the socket, or the connection and the redial both died; names the socket, never an empty list | `head_api/rooms.rs:66` | - |
| 504 | `no_answer` | api | the daemon took a board write and never answered for it within 10 s; the frame was sent once and may still apply | `head_api.rs:6816-6825` | - |

The room's own refusals are passed through with **the room's code and the room's sentence**, so a chat
shows what the room said rather than head-api's paraphrase (`head_api.rs:3577-3581`,
`docs/remote-control.md:681-686`). `chat_too_long` (a line over the room's 4000-byte cap) is the
common one (`fixtures/rooms-post-400-too-long.json`).

## What is deliberately not an error

IS. Four behaviours that a client might expect to be errors and must not treat as such:

* a stream the client aborted is a **detach**, not a failure; the turn carries on
  (`head_api.rs:6-13`);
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
   (`START_WINDOW`, `head_api/pair.rs:21-22`) and the board write knows its patience
   (`BOARD_PATIENCE`, `head_api.rs:240-241`). Both should say the number in the response instead of
   leaving a client to guess a backoff.
