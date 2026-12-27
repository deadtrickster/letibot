# Streams and fences

The completion stream is an OpenAI `chat.completions` SSE stream whose content carries structured
blocks. A plain OpenAI client reads readable markdown; a client that knows the tags draws cards,
diffs, media and status. Neither breaks the other.

## The request

IS. `POST /v1/chat/completions`, body up to 16 MiB (`crates/bridge/src/head_api.rs::MAX_BODY`),
answered by `::chat_route`. Names below without a path are
items of that file, and `head_api/` is beside it.

| field | meaning | cite |
|---|---|---|
| `model` | a `/v1/models` id, or any alias of that session | `::addressed` |
| `messages` | LibreChat's history. **Only the last `user` message is used**; the session keeps its own context on its daemon | `::last_user_message` |
| `stream` | `true` answers OpenAI SSE; absent or `false` answers one `chat.completion` JSON | `::chat_route` |
| `delivery` | `"steer"` joins the running turn at its next step boundary; `"queue"` (the default, and what an absent or `null` field means) waits behind it and opens its own turn. A word outside the two is `400 unknown_delivery` and sends nothing | `::delivery_of` |
| `letibot.follow` | `true`, with `stream: true`: send no prompt, attach to the session, and stream the turn already running from that moment on, ending at the next own card. On an idle session: one empty `delta.content`, then `stop`. With `stream` false: `400 follow_needs_stream`. With a `delivery` key, `null` included: `400 delivery_needs_prompt`, since a follow sends no prompt | `::chat_route` |
| `letibot.fences` | the opt-in fences this chat reads, by name (`["letibot-media"]`). A chat that does not name one gets that block's fallback text alone | `crates/wire/src/fence.rs::requested` |

A chat message is always a prompt, and a message that is exactly `/stop` sends an `Interrupt` frame
and ends its stream when the turn reports its end (`::stop_route`).

## The stream

IS. Each chunk (`::Emitter`, goldens `completion-*.sse`):

```json
{"id":"chatcmpl-<id>","object":"chat.completion.chunk","created":<created>,"model":"<model>",
 "choices":[{"index":0,"delta":{"content":"…"},"finish_reason":null}]}
```

* `delta.content` is the assistant's text, plus one compact markdown line per tool call and its
  short result, and the fences below.
* `delta.reasoning_content` is the model's reasoning.
* The stream closes with a final `delta: {}` and `finish_reason: "stop"`, then `data: [DONE]`
  (`::Emitter::conclude`).
* A turn that failed is reported as an OpenAI-style error chunk, then `data: [DONE]`:
  `{"error":{"message":…,"type":"server_error","code":"turn_failed"}}` (`::turn_error`,
  `::Emitter::failed`). A caller whose stream has not opened gets the same body with headers and `502`.
* A completion that ran out of patience is not an error. It ends with one `letibot-notice` and
  `finish_reason: "stop"`: `completion_no_reply` when nothing came within 120 s
  (`::FIRST_TOKEN_PATIENCE`), `turn_continues` when the turn outlived 30 minutes (`::TURN_PATIENCE`).
  The turn goes on in the session.
* A quiet stream sends a comment every 15 s so a vanished client is noticed before the turn ends
  (`::HEARTBEAT`). A keepalive comment is not part of the contract and the
  golden writer drops it (`crates/bridge/tests/support/golden.rs::normalise`).
* An interrupted turn's completion ends on one `_Stopped._` content delta, on its own paragraph when
  text came before it (`::Emitter::stopped`, golden `completion-interrupted.sse`).
* A stream the client aborts is a detach, never an interrupt.
* Beside the default `message` chunks, the completion stream carries the record's `notice` and `user`
  rows as `event: row` frames, each `data` one item of the history shape (`{seq,role,text,ts,
  turn_id}`, a notice adding `of` and `messages`). `row` is an additive event kind: a client that
  knows none ignores it, and no fence version or `PROTOCOL_VERSION` moves (`::live_row`,
  `docs/remote-control.md`, "Rows beside the chunks").

## Fences

IS. A fence is a fenced code block whose info string names it. Most are followed by the plain-text
fallback between two HTML comment markers (`crates/wire/src/fence.rs::block`):

````text
```letibot-<name>
{"version":N, …}
```
<!-- letibot:fallback:start -->
…one readable markdown rendering…
<!-- letibot:fallback:end -->
````

`letibot-notice` and `letibot-delivery` have no fallback: the code block stands alone, for a client
to ignore whole (`crates/wire/src/fence.rs::bare`).

The rules that make this safe to extend:

* A client that parses no JSON still reads the fallback line where there is one.
* Every fence carries its version, and it says which shape the client is reading. The key is
  `version`, except in `letibot-ui`, whose body carries it as `ui`.
* **Every key of a fence's current version keeps its meaning.** The tool fence gained its preview
  keys and stayed version 1, because deployed clients drop a version they do not know. New keys are
  additive; a change of meaning is a new version.
* A fence a client does not know is a json code block, which is what an unknown fence is *for*.
* A fence newer than the deployed chats is opt-in: it is sent only to a request that names it in
  `letibot.fences`.

One table holds the names, versions, positions and carriers: `crates/wire/src/fence.rs::FENCES`.
`/v1/info`'s `fences` is built from it.

| fence | version | fallback | where it appears | builder |
|---|---|---|---|---|
| `letibot-tool` | 1 | yes | once per tool call, in the assistant's content | `::tool_block` |
| `letibot-files` | 1 | yes | once, after the turn's last text, only if the turn changed a file | `head_api/diffs.rs::files_block` |
| `letibot-card` | 1 | yes | one own card, ending the stream | `::card_contract`, `::card_block` |
| `letibot-notice` | 1 | no | one provider trouble, on its own paragraph, never ending the stream | `head_api/notices.rs::notice_block` |
| `letibot-media` | 1 | yes, opt-in | once, right after the tool fence of the call that made it | `head_api/media.rs::block` |
| `letibot-delivery` | 1 | no | the first paragraph of a steer's own stream, and only there | `::delivery_block` |
| `letibot-ui` | 1, as `ui` | yes, opt-in | anywhere in the assistant's content, one component document per fence | `crates/wire/src/ui.rs`; head-api builds none |

### `letibot-tool` v1, a preview

IS (`crates/wire/src/contract.rs::Tool`, golden `completion-tool-media-image.sse`):

```json
{"version":1,"id":"call_…","name":"bash","target":"cargo test -p x","outcome":"ok",
 "summary":"412 passed","output":"…first 4000 characters…","output_bytes":18412,
 "output_truncated":true,"args":{"command":"cargo test -p x"},"args_bytes":26,
 "args_truncated":false,"spill":"<64 hex>","label":"Bash",
 "edits":[ … ]}
```

| key | rule | cite |
|---|---|---|
| `args` | the object the model sent while the whole raw text is JSON and fits 2000 characters, and that text bounded as a string when it does not. A cut call is never shown as half an object | `::TOOL_ARGS_LIMIT`, `::args_value` |
| `args_bytes`, `args_truncated` | what the whole arguments weighed, and whether this fence cut them | `::tool_block` |
| `output` | the first 4000 characters of the row's payload | `::TOOL_OUTPUT_LIMIT`, `::bound_chars` |
| `output_bytes` | what the whole output weighed | `::ToolFacts` |
| `output_truncated` | true when this fence cut the preview **or** when the row is itself a seam of a spilled result | `::tool_block` |
| `spill` | the whole result's locator: a 64-hex blob id, 16 hex on older rows. Said only when there is one | `::ToolFacts` |
| `edits` | the file diffs, present only when the call changed a file | `head_api/diffs.rs::file_diffs` |
| `label` | the tool's human words, from the one table the TUI's tool row reads. Absent when there are none | `::tool_block` |
| `server` | the MCP server it was mounted from. Absent, never `null`, for a tool of the daemon's own | `::tool_block` |
| `name` | the raw id, which is what a fork parses | `::tool_block` |
| `started_ms` | when the call started running, epoch ms. The result row's time less `duration_ms`, so stream and replay agree: the row's time is the clock of the announcement that carried it, which the store keeps as `created_at`; the `ToolStarted` clock for a call with no row. Absent with no clock | `ToolFacts::timed` |
| `duration_ms` | how long it ran, in ms: the result row's `ran_ms` (what the TUI shows), else `ToolFinished` less `ToolStarted`. Absent on refused calls and older rows | `ToolFacts::timed` |

The whole arguments and the whole output are `GET /v1/sessions/{model}/tool/{call_id}`
(`docs/remote-control.md`, "The tool fence" and the route after it), with `full` saying whether
`output` really is the whole thing.

### `edits`, and the diff budget

IS (`crates/wire/src/contract.rs::FileDiff`). One entry per file: `path`, `created`, `added`,
`removed`, `truncated`, `hunks`. A hunk is `old_start`, `old_lines`, `new_start`, `new_lines`,
`lines`; each line is `op` (`context`, `add`, `del`) plus the 1-based line it sits at on each side,
`null` on the side that has none. `0` for `old_start` means the side has no lines at all, so a
created file reads `-0,0 +1,N` the way `diff -u /dev/null f` does. `added` and `removed` are the
whole change's, counted before anything is cut, and stay correct when `truncated` says the hunks are
not. `note` is present when the call did not apply and the two sides are what it proposed.

The budget is size, not meaning: 3 lines of context per hunk (`CONTEXT`), hunks on at most 8 files
of one call (`MAX_FILES_WITH_HUNKS`), 120 lines per file (`MAX_HUNK_LINES`), 400 characters per line
with `…` (`MAX_LINE_CHARS`), 20 000 characters of line text per fence (`MAX_DIFF_CHARS`), all in
`head_api/diffs.rs`. A file whose hunks were dropped is still listed with its counts.

### `letibot-files` v1

IS. One fence after the turn's last text and before the `stop` chunk
(`head_api/diffs.rs::TurnFiles`):

```json
{"version":1,"files":[{"path":"src/lib.rs","added":2,"removed":1,"created":false}]}
```

Each file once, in the order the turn first changed it, with the counts the cards showed (two calls
on one file are added up), and `created` true if any call made it. A turn that changed nothing
writes no fence: an empty card is not a fact. An interrupted turn's summary is written too. A
follow-on completion streams from the moment it attaches, so a turn whose edits happened before that
moment has nothing to summarise.

### `letibot-notice` v1

IS (`head_api/notices.rs`, `crates/wire/src/contract.rs::Notice`):

```json
{"version":1,"level":"warn","code":"self_door_waiting","text":"the model server for local/qwen \
at 127.0.0.1:8080 is not answering; waiting for it to come back","model":"local/qwen","since_ms":12,\
"id":"self_door_waiting@1797947424000"}
```

* It rides the stream on a line of its own and **never ends the stream**.
* `level` is `warn` for a line that stands, `info` for a line that comes down (a door or an endpoint
  that answers again), `error` for a note the log files as a failure - a spent account, a refused
  connection (`head_api/notices.rs::noted`).
* The events are the TUI's: one model, `letibot_sessionlog::notice`, decides for both heads which
  line stands and when it comes down. A standing line is `self_door_waiting`, the limit line
  (`limit_park`, `model_fallback`, `limit_resumed`, `limit_returned`) and `model_retry` while the
  ladder tries an endpoint; a note is the TUI's conversation note (`endpoint_refused`,
  `model_endpoint_retry`, `provider_quota`, `provider_back`, `model_fallback_skip`,
  `provider_refusal_body`, ...) and is said once, standing on no line. The ladder's `rate_limit`,
  `timeout` and `stall` are the retry row's to say and are not notices
  (`head_api/notices.rs::notice_of`, `crates/sessionlog/src/notice.rs::shown`).
* `model` is the model it is about, empty when the event names none.
* `id` (additive, `code@ts`) is the notice's own identity: the same event keeps it across polls and
  a new event gets a new one, so a client dismisses a notice by `id` and keeps it dismissed until a
  different `id` arrives. An older daemon sends none.
* `follow` (additive, `turn_continues` only) and `action` (additive, `provider_back` only:
  `{id, label, method, path, body}`) are optional objects; every other notice omits both. The
  action is one tap on a head - the verb route's `/retry` - and the daemon never resumes a stopped
  turn by itself (`docs/remote-control.md`, "The files a turn changed").
* The notice is said to the person reading the chat and never sent to the model.
  Only a line's stand and its lift are held; a note is said once
  and forgotten. The line still standing is what
  `GET …/status` answers as `notice` (golden `status-200.json`).

### `letibot-delivery` v1

IS. A steer that joined a turn opens its own stream with exactly one of these
(`::delivery_block`, golden `completion-steer.sse`):

```json
{"version":1,"delivery":"steer","turn_id":"t-…"}
```

`turn_id` is the same id `GET …/status` answers while that turn runs. The block belongs to the
steer's stream only; the turn's own stream does not carry it, and a steer on an idle session joined
nothing, so it writes none (`docs/remote-control.md`, "Delivery lanes").

### `letibot-card` v1

IS. The card's own contract, and the one case where a fence ends the stream: see
`cards-and-asks.md`. Shape at `crates/wire/src/contract.rs::Card`. In a history replay the same
fence comes back with `settled: true` and the answer in `note`.

### `letibot-media` v1

IS, for a chat that names it in `letibot.fences`. Any other chat gets the fallback line alone
(`head_api/media.rs::plain`). The bytes never ride the fence: see `media.md`.

### `letibot-ui` v1

IS, as a contract: a closed vocabulary of components written as JSON (`crates/wire/src/ui.rs`). The
table marks it opt-in, but head-api neither builds nor withholds one today.

## What a stream is made of, underneath

IS. A completion is an ephemeral head attached over L1, and the events it renders are the daemon's
own: `Attach`, `Prompt`, `Answer`/`AnswerQuestion`, `Interrupt`, `Ack`, `Detach` out; `Delta`,
`ToolCallProposed`, `ToolFinished`, `TranscriptAppended`, `DecisionRequested`, `TurnFinished`,
`TurnEnded`, `TurnInterrupted`, `TurnFailed` in (`docs/remote-control.md`, "The record").

History replays through the same builder: a tool row in `GET …/history` is the byte-identical
`letibot-tool` fence the live stream sent for that call, because both call one function on one row
(`::tool_block`, golden `history-turn.json`).
A `row` event is that same item built one way too: the live frame and the history row of one
`TranscriptAppended` are the same `{seq,role,text,ts,turn_id}` (`::live_row`).

## PROPOSED

1. **A fence registry.** IS: `crates/wire/src/fence.rs::FENCES` lists every fence, its version, the
   routes that may carry it and its position, and `crates/wire/src/contract.rs` holds the keys.
2. **`id:` on every SSE event, resumable by `Last-Event-ID`.** See `transport.md` PROPOSED 1 and MCP
   Transports. This is the difference between a phone app that reconnects and one that replays or
   loses a turn.
3. **A stream-open frame.** The first chunk would carry
   `{"version":1,"turn_id":…,"delivery":…,"protocol":"1"}` in a `letibot-stream` fence so a client
   learns what it is attached to before it starts rendering. Today a client learns the turn id only
   from a steer's fence, or from `…/status` if it asks.
4. **A `notice` route.** A provider trouble raised with no stream attached is invisible until the
   next completion; the standing trouble is only in `…/status`. PROPOSED: notices also ride
   `GET /v1/rooms/events`-style push, or a per-session event stream, so a phone app can show
   "this session is parked on a limit" without polling. Not a model-visible change.
