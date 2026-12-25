# Streams and fences

The completion stream is an OpenAI `chat.completions` SSE stream whose content carries structured
blocks. A plain OpenAI client reads readable markdown; a client that knows the tags draws cards,
diffs, media and status. Neither breaks the other.

## The request

IS. `POST /v1/chat/completions`, body up to 16 MiB (`MAX_BODY`, `crates/bridge/src/head_api.rs:178-181`).

| field | meaning | cite |
|---|---|---|
| `model` | a `/v1/models` id, or any alias of that session | `docs/remote-control.md:146` |
| `messages` | LibreChat's history. **Only the last `user` message is used**; the session keeps its own context on its daemon | `docs/remote-control.md:146-150` |
| `stream` | `true` answers OpenAI SSE; absent or `false` answers one `chat.completion` JSON | `docs/remote-control.md:150` |
| `delivery` | `"steer"` joins the running turn at its next step boundary; `"queue"` (the default, and what an absent or `null` field means) waits behind it and opens its own turn. A word outside the two is `400 unknown_delivery` and sends nothing | `docs/remote-control.md:233-247`, `head_api.rs:5981` |
| `letibot.follow` | `true`, with `stream: true`: send no prompt, attach to the session, and stream the turn already running from that moment on, ending at the next own card. On an idle session: one empty `delta.content`, then `stop`. With `stream` false: `400 follow_needs_stream` | `docs/remote-control.md:260-267`, `head_api.rs:5962-5981` |

A chat message is always a prompt, and a message that is exactly `/stop` sends an `Interrupt` frame
and ends its stream when the turn reports its end (`docs/remote-control.md:210-212`).

## The stream

IS. Each chunk (`fixtures/completion-*.sse`):

```json
{"id":"chatcmpl-<id>","object":"chat.completion.chunk","created":<created>,"model":"<model>",
 "choices":[{"index":0,"delta":{"content":"…"},"finish_reason":null}]}
```

* `delta.content` is the assistant's text, plus one compact markdown line per tool call and its
  short result, and the fences below (`docs/remote-control.md:154`).
* `delta.reasoning_content` is the model's reasoning (`docs/remote-control.md:155`).
* The stream closes with a final `delta: {}` and `finish_reason: "stop"`, then `data: [DONE]`
  (`docs/remote-control.md:156-157`).
* A turn that failed or timed out is reported as an OpenAI-style error chunk:
  `{"error":{"message":…,"type":"server_error","code":"turn_failed"}}` (`head_api.rs:2523-2533`).
  A caller that has not started streaming gets the same body with headers and `502`.
* A quiet stream sends a comment every 15 s so a vanished client is noticed before the turn ends
  (`HEARTBEAT`, `head_api.rs:299-300`). A keepalive comment is not part of the contract and the
  golden writer drops it (`crates/bridge/tests/support/golden.rs:73-75`).
* An interrupted turn's following completion ends on one `_Stopped._` content delta
  (`fixtures/completion-interrupted.sse`, `head_api.rs:10-12`).
* A stream the client aborts is a detach, never an interrupt (`head_api.rs:6-13`).
* Beside the default `message` chunks, the completion stream carries the record's `notice` and `user`
  rows as `event: row` frames, each `data` one item of the history shape (`{seq,role,text,ts,
  turn_id}`, a notice adding `of` and `messages`). `row` is an additive event kind: a client that
  knows none ignores it, and no fence version or `PROTOCOL_VERSION` moves (`docs/remote-control.md`,
  Rows beside the chunks).

## Fences

IS. A fence is a fenced code block whose info string names it, followed by the plain-text fallback
between two HTML comment markers (`head_api.rs:1743-1754`):

````text
```letibot-<name>
{"version":N, …}
```
<!-- letibot:fallback:start -->
…one readable markdown rendering…
<!-- letibot:fallback:end -->
````

The rules that make this safe to extend:

* A client that parses no JSON still reads the fallback line (`docs/remote-control.md:206-208`).
* Every fence carries `version`, and it says which shape the client is reading
  (`docs/remote-control.md:459-461`).
* **Every key of a fence's current version keeps its meaning.** The tool fence gained its preview keys
  and stayed version 1, because deployed clients drop a version they do not know. New keys are additive; a change of meaning is a new version.
* A fence a client does not know is a json code block, which is what an unknown fence is *for*
  (`docs/remote-control.md:227-228`).

| fence | version | where it appears | builder |
|---|---|---|---|
| `letibot-tool` | 2 | once per tool call, in the assistant's content | `TOOL_FENCE` `head_api.rs:1747`, json at `:7815` |
| `letibot-files` | 1 | once, after the turn's last text, only if the turn changed a file | `FILES_FENCE` `head_api.rs:1749`, contract `head_api/diffs.rs:264`, emission `:289` |
| `letibot-card` | 1 | one own card, ending the stream | `CARD_FENCE` `head_api.rs:1746`, `card_contract` `:1761`, `card_block` `:1852` |
| `letibot-notice` | 1 | one provider trouble, on its own paragraph, never ending the stream | `NOTICE_FENCE` `head_api/notices.rs:18`, json `:55` |
| `letibot-media` | 1 | once, right after the tool fence of the call that made it | `MEDIA_FENCE` `head_api.rs:1752`, json `head_api/media.rs:211` |
| `letibot-delivery` | 1 | the first paragraph of a steer's own stream, and only there | `DELIVERY_FENCE` `head_api.rs:206`, json `:4272` |

### `letibot-tool` v2, a preview

IS (`docs/remote-control.md:438-461`, `fixtures/completion-tool-media-image.sse`):

```json
{"version":1,"id":"call_…","name":"bash","target":"cargo test -p x","outcome":"ok",
 "summary":"412 passed","output":"…first 4000 characters…","output_bytes":18412,
 "output_truncated":true,"args":{"command":"cargo test -p x"},"args_bytes":26,
 "args_truncated":false,"spill":"0123456789abcdef","label":"Bash","server":null,
 "edits":[ … ]}
```

| key | rule | cite |
|---|---|---|
| `args` | the object the model sent while the whole raw text is JSON and fits 2000 characters, and that text bounded as a string when it does not. A cut call is never shown as half an object | `TOOL_ARGS_LIMIT` `head_api.rs:7756`, `:7788` |
| `args_bytes`, `args_truncated` | what the whole arguments weighed, and whether this fence cut them | `docs/remote-control.md:452-456` |
| `output` | the first 4000 characters of the row's payload | `TOOL_OUTPUT_LIMIT` `head_api.rs:7752`, `:7815` |
| `output_bytes` | what the whole output weighed | `docs/remote-control.md:453-456` |
| `output_truncated` | true when this fence cut the preview **or** when the row is itself a seam of a spilled result | `docs/remote-control.md:454-456` |
| `spill` | the 16-hex locator, said only when there is one | `docs/remote-control.md:456` |
| `edits` | the file diffs, present only when the call changed a file | `head_api/diffs.rs:57-60` |
| `label` | the tool's human words, from the one table the TUI's tool row reads | `docs/remote-control.md:459-461` |
| `server` | the MCP server it was mounted from, or null | `docs/remote-control.md:459-461` |
| `name` | the raw id, which is what a fork parses | `docs/remote-control.md:460` |
| `started_ms` | when the call started running, epoch ms. The result row's time less `duration_ms`, so stream and replay agree: the row's time is the clock of the announcement that carried it, which the store keeps as `created_at`; the `ToolStarted` clock for a call with no row. Absent with no clock | `ToolFacts::timed` |
| `duration_ms` | how long it ran, in ms: the result row's `ran_ms` (what the TUI shows), else `ToolFinished` less `ToolStarted`. Absent on refused calls and older rows | `ToolFacts::timed` |

The whole arguments and the whole output are `GET /v1/sessions/{model}/tool/{call_id}`
(`docs/remote-control.md:462-482`), with `full` saying whether `output` really is the whole thing.

### `edits`, and the diff budget

IS (`docs/remote-control.md:159-190`). One entry per file: `path`, `created`, `added`, `removed`,
`truncated`, `hunks`. A hunk is `old_start`, `old_lines`, `new_start`, `new_lines`, `lines`; each
line is `op` (`context`, `add`, `del`) plus the 1-based line it sits at on each side, `null` on the
side that has none. `0` for `old_start` means the side has no lines at all, so a created file reads
`-0,0 +1,N` the way `diff -u /dev/null f` does. `added` and `removed` are the whole change's, counted
before anything is cut, and stay correct when `truncated` says the hunks are not
(`fixtures/head_api/README.md`). `note` is present when the call did not apply and the two sides are
what it proposed.

The budget is size, not meaning: 3 lines of context per hunk (`CONTEXT`,
`head_api/diffs.rs:21-24`), hunks on at most 8 files of one call (`MAX_FILES_WITH_HUNKS` `:26-28`),
120 lines per file (`MAX_HUNK_LINES` `:30-31`), 400 characters per line with `…` (`MAX_LINE_CHARS`
`:33-35`), 20 000 characters of line text per fence (`MAX_DIFF_CHARS` `:37-40`). A file whose hunks
were dropped is still listed with its counts (`docs/remote-control.md:180-182`).

### `letibot-files` v1

IS. One fence after the turn's last text and before the `stop` chunk
(`docs/remote-control.md:192-197`):

```json
{"version":1,"files":[{"path":"src/lib.rs","added":2,"removed":1,"created":false}]}
```

Each file once, in the order the turn first changed it, with the counts the cards showed (two calls
on one file are added up), and `created` true if any call made it. A turn that changed nothing
writes no fence: an empty card is not a fact. An interrupted turn's summary is written too
(`docs/remote-control.md:199-204`). A follow-on completion streams from the moment it attaches, so a
turn whose edits happened before that moment has nothing to summarise (`docs/remote-control.md:203-204`).

### `letibot-notice` v1

IS (`docs/remote-control.md:268-298`, `head_api/notices.rs`):

```json
{"version":1,"level":"warn","code":"self_door_waiting","text":"the model server for local/qwen \
at 127.0.0.1:8080 is not answering; waiting for it to come back","model":"local/qwen","since_ms":12,\
"id":"self_door_waiting@1797947424000"}
```

* It rides the stream on a line of its own and **never ends the stream** (`docs/remote-control.md:268-270`).
* `level` is `warn` for a line that stands, `info` for a line that comes down (a door or an endpoint
  that answers again), `error` for a note the log files as a failure - a spent account, a refused
  connection (`docs/remote-control.md:278-288`, `head_api/notices.rs::noted`).
* The events are the TUI's: one model, `letibot_sessionlog::notice`, decides for both heads which
  line stands and when it comes down. A standing line is `self_door_waiting`, the limit line
  (`limit_park`, `model_fallback`, `limit_resumed`, `limit_returned`) and `model_retry` while the
  ladder tries an endpoint; a note is the TUI's conversation note (`endpoint_refused`,
  `model_endpoint_retry`, `provider_quota`, `provider_back`, `model_fallback_skip`,
  `provider_refusal_body`, ...) and is said once, standing on no line. The ladder's `rate_limit`,
  `timeout` and `stall` are the retry row's to say and are not notices
  (`notices.rs::notice_of`, `letibot_sessionlog::notice::shown`).
* `model` is the model it is about, empty when the event names none (`docs/remote-control.md:283-284`).
* `id` (additive, `code@ts`) is the notice's own identity: the same event keeps it across polls and
  a new event gets a new one, so a client dismisses a notice by `id` and keeps it dismissed until a
  different `id` arrives. An older daemon sends none.
* `follow` (additive, `turn_continues` only) and `action` (additive, `provider_back` only:
  `{id, label, method, path, body}`) are optional objects; every other notice omits both. The
  action is one tap on a head - the verb route's `/retry` - and the daemon never resumes a stopped
  turn by itself (`docs/remote-control.md`, the recovery-offer section).
* The notice is said to the person reading the chat and never sent to the model
  (`docs/remote-control.md:287-288`). Only a line's stand and its lift are held; a note is said once
  and forgotten (`docs/remote-control.md:290-298`). The line still standing is what
  `GET …/status` answers as `notice` (`docs/remote-control.md`, `fixtures/status-200.json`).

### `letibot-delivery` v1

IS. A steer that joined a turn opens its own stream with exactly one of these
(`docs/remote-control.md:249-258`, `head_api.rs:4278`):

```json
{"version":1,"delivery":"steer","turn_id":"t-…"}
```

`turn_id` is the same id `GET …/status` answers while that turn runs. The block belongs to the
steer's stream only; the turn's own stream does not carry it, and a steer on an idle session joined
nothing, so it writes none (`docs/remote-control.md:246-247`, `:274-276`).

### `letibot-card` v1

IS. The card's own contract, and the one case where a fence ends the stream: see
`cards-and-asks.md`. Shape at `head_api.rs:1761-1849`. In a history replay the same fence comes back
with `settled: true` and the answer in `note` (`docs/remote-control.md:506-547`).

### `letibot-media` v1

IS. The bytes never ride the fence: see `media.md`.

## What a stream is made of, underneath

IS. A completion is an ephemeral head attached over L1, and the events it renders are the daemon's
own: `Attach`, `Prompt`, `Answer`/`AnswerQuestion`, `Interrupt`, `Ack`, `Detach` out; `Delta`,
`ToolCallProposed`, `ToolFinished`, `TranscriptAppended`, `DecisionRequested`, `TurnFinished`,
`TurnEnded`, `TurnInterrupted`, `TurnFailed` in (`docs/remote-control.md:708-716`).

History replays through the same builder: a tool row in `GET …/history` is the byte-identical
`letibot-tool` fence the live stream sent for that call, because both call one function on one row
(`docs/remote-control.md:506-547`, `fixtures/history-turn.json`, `fixtures/head_api/README.md`).
A `row` event is that same item built one way too: the live frame and the history row of one
`TranscriptAppended` are the same `{seq,role,text,ts,turn_id}` (`head_api.rs`, `live_row`).

## PROPOSED

1. **A fence registry.** One file listing every fence name, its version, the routes that may carry
   it and the keys it owns, generated from the constants at `head_api.rs:1746-1752` and
   `notices.rs:18`. The goldens already pin the bytes; the registry is what makes "is this fence
   legal in this position" a checkable question instead of tribal knowledge.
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
