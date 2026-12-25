# Transport

What bytes go where. Three transports carry three protocols; none of them is interchangeable with
another, and each has its own bounds.

## L1: NDJSON over a Unix socket

IS. The head frame format is newline-delimited JSON over any `Read`/`Write`, so "a Unix socket, TCP
stream and WebSocket channel speak the same frames" (`crates/sessionlog/src/wire.rs:1-3`). NDJSON
was chosen because operators read session logs and `nc -U` plus `jq` beats a decoder. Binary
belongs on the control channel, not here.

| fact | value | cite |
|---|---|---|
| frame | one JSON object per line | `wire.rs:1-3` |
| tag key | `frame`, values snake_case | `protocol.rs:831`, `:1496` |
| longest line a daemon reads | 16 MiB (`MAX_FRAME_BYTES`) | `wire.rs:9` |
| longest line a head reads | 256 MiB (`MAX_DAEMON_FRAME_BYTES`), because a `Hello` carries a whole snapshot | `wire.rs:12` |
| over the limit | `WireError::TooLong {limit}`; the stream is mid-line, so the connection is over | `wire.rs:30-33`, `:38-43` |
| unparseable line | `WireError::Malformed {line, detail}`, the offending line kept (200 chars shown) | `wire.rs:20-27`, `:36-37` |
| peer closed | `WireError::Eof`; for a head this is a detach | `wire.rs:28-29` |

A prompt carries attachments by path, so a frame past the limit is a peer holding the daemon's
memory rather than a request (`wire.rs:7-9`).

### The session contract on that transport

* `Attach {protocol_version, session_id, since_seq, kind, identity, caps}`
  (`protocol.rs:836-845`). `since_seq = 0` means "I have seen nothing" and gets a snapshot; any
  other value is a resume, and a `Resync` in answer is a normal outcome, never an error
  (`protocol.rs:833-835`).
* `Hello` is always the first frame and comes once per *attachment*, not once per connection,
  because `Switch` answers with one too (`protocol.rs:1499-1501`).
* `Ack` is sent after the head has written the batch out, never on receipt, so a crash costs a
  duplicate and not a silence (`protocol.rs:846-848`).
* Commands that change the transcript carry `client_request_id` (the caller's id for the answer)
  and `expected_seq` (the ordering claim). A stale `expected_seq` is rejected with both numbers
  (`protocol.rs:1-3`) and the rejection sentence is `REJECT_STALE_SEQ` (`protocol.rs:1786`).
* `Detach` (`protocol.rs:1361`) ends the attachment; the session carries on.

### Where the socket is, and who is on it

`<rundir>/<sha256(workspace)[..12]>.sock`, `rundir` = `$XDG_RUNTIME_DIR/letibot`, else
`/run/user/<uid>/letibot`, else the per-user temp dir on macOS
(`crates/bridge/src/daemon.rs:1-3,24-30,59-65`). The key is the SHA-256 of the workspace path with
nothing added, so `letibot` in a subdirectory joins the repository's daemon
(`daemon.rs:56-65,69-72`).

There is no credential on this socket beyond the file system. The daemon asks the kernel who
connected (`SO_PEERCRED`) and classifies the connection: `Peer {pid, inside}`
(`crates/sessionlog/src/peer.rs:12-21`). A connection that came out of the daemon's own process
tree is a command on the model's behalf, and `Peer::refuses` names the door it may not have
(`peer.rs:34-41`, `door()` `:57`). An unreadable peer is classified `inside`, which is the refusing
side (`peer.rs:44-52`). The one seat an inside peer may take is `askpass` (`peer.rs:9-10`).

## L2: the room coordinator

IS. One line of JSON per frame, `Request` and `Response` tagged by `type`
(`docs/room.md:515-520`, `crates/room/src/wire.rs`). The socket is the user's own, mode 0600, and
the kernel's peer uid is checked at accept (`docs/room.md:585-590`). The operator's seat is a token:
32 random bytes written to `<socket>.token` beside it, and only a `hello` presenting them is granted
`seat: operator` (`docs/room.md:585-594`).

head-api has no daemon of its own and reaches the coordinator directly, as the operator seat
(`crates/bridge/src/head_api/rooms.rs:1-10`, connection at `:196-210`). `rooms.md` has the surface.

## L3: HTTP/1.1 with SSE

IS. head-api answers HTTP/1.1 on the address it was given, JSON in, JSON out, with two streaming
routes.

| fact | value | cite |
|---|---|---|
| longest request body | 16 MiB (`MAX_BODY`) | `head_api.rs:178-181` |
| auth | `Authorization: Bearer <token>`, checked before the route is looked at | `head_api.rs:2969-2980` |
| JSON responses | `{"error": …}` on a failure, otherwise the route's own body | `head_api.rs:3148-3156` |
| SSE (completion) | `Content-Type: text/event-stream`, `data: {…}\n\n`, `data: [DONE]` last; additive `event: row` frames carry the record's `user`/`notice` rows | goldens `completion-*.sse`, `fixtures/head_api/README.md`, `docs/remote-control.md` |
| SSE (room events) | same content type, `Cache-Control: no-store`, `Connection: close`, event name `message` | `head_api/reply.rs:87-94`, `head_api.rs:3787` |
| heartbeat | a comment every 15 s (`HEARTBEAT`) so a vanished client is noticed before the turn ends | `head_api.rs:299-300`, `:3790-3794` |
| the only non-JSON answer | `GET /v1/sessions/{model}/media/{id}` | `head_api.rs:3108-3120`, `media.md` |

A keepalive comment is not part of the contract: the golden writer drops it
(`crates/bridge/tests/support/golden.rs:73-75`).

### Disconnects

IS, and this is the rule a new client must not get wrong. A stream a client aborts is a **detach**,
never an interrupt: the head notices the client is gone, sends `Detach`, and the session finishes its
turn on its own (`head_api.rs:6-13`, `docs/remote-control.md:210-212`). Stop is an explicit act on
its own route, `POST /v1/sessions/{model}/interrupt`.

## L4: MCP over stdio

IS. `letibot-mcp` is a JSON-RPC 2.0 MCP server over stdio with `initialize`, `tools/list` and
`tools/call`; it lives as long as the Claude Code session and holds one head connection per session
it started or attached to, so asks reach it (`docs/claude-code-bridge.md:85-90`). There is no
network credential: stdio means the peer is the process that spawned it. PROPOSED: an HTTP
transport for this bridge is out of scope for this document set; see `OPEN-QUESTIONS.md` Q8.

## Timers

IS. Every wait head-api keeps, in one place, because a client that retries before these expire is
what turns a slow daemon into a stampede.

| constant | value | what it bounds | cite |
|---|---|---|---|
| `TURN_PATIENCE` | 30 min | how long one completion stream follows a turn | `head_api.rs:311-313` |
| `FIRST_TOKEN_PATIENCE` | 120 s | how long a completion may go without a first token | `head_api.rs:315-318` |
| `HEARTBEAT` | 15 s | a quiet stream's keepalive comment | `head_api.rs:299-300` |
| `STOP_PATIENCE` | 60 s | how long `/stop` waits for the turn's terminal event | `head_api.rs:320-321` |
| `VERB_PATIENCE` | 30 s | the verb route's wait for the daemon's reply | `head_api.rs:322-323` |
| `QUEUE_PATIENCE` | 5 s | the queue read and take-back | `head_api.rs:324-327` |
| `BOARD_PATIENCE` | 10 s | the board read and write | `head_api.rs:239-241` |
| `SAID_PATIENCE` | `head::MODEL_PATIENCE` | the model and mode routes | `head_api.rs:329-332` |
| `SECRET_SETTLE_PATIENCE` | 1 s | the secret route's wait for the settle | `head_api.rs:307-309` |
| `CONSENT_PATIENCE` | 1.5 s | a consent ask's wait for a refusal before it is taken as posed | `head_api.rs:334-336` |
| `SETTINGS_PATIENCE` / `SETTINGS_ASK` | 10 s / 500 ms | the settings read, and how often it re-asks | `head_api.rs:338-345` |
| `rooms::KEEPALIVE` | 15 s | the room events stream's keepalive | `head_api/rooms.rs:22-23` |

A timeout that ends a stream is reported as an error and the head detaches; it never interrupts the
turn (`head_api.rs:311-313`).

## PROPOSED transport additions

None of this is implemented. Each item is here because a phone app or a third-party server needs it
and because inventing a second mechanism next to a standard one is worse than the gap.

1. **SSE resumption by `Last-Event-ID`.** Every SSE event head-api sends would carry an `id:` drawn
   from the session's event `seq`, and a reconnecting stream with `Last-Event-ID` would resume from
   that seq instead of replaying nothing. MCP's streamable HTTP transport already has this rule and
   the same shape (resumption is always HTTP GET with `Last-Event-ID`; MCP spec 2025-11-25,
   Transports). The L1 `since_seq` resume is the same idea on the other side of the bridge, so the
   mapping is direct. `OPEN-QUESTIONS.md` Q7.
2. **`Origin` validation on the HTTP listener.** MCP requires a server to validate `Origin` on every
   incoming connection and answer 403 when it is present and invalid, to close DNS rebinding
   (Transports §Streamable HTTP). head-api is a LAN service with a bearer token and no cookie, so a
   browser cannot ride a user's session, but an `Origin` allow-list is cheap and closes the remaining
   drive-by. `OPEN-QUESTIONS.md` Q5.
3. **`Idempotency-Key` on the write routes.** `POST /v1/sessions`, `/v1/cards/answer`,
   `/v1/cards/secret`, `/v1/rooms/{room}/messages` and the board writes are all safe to make
   idempotent by a client-supplied key: L1 already carries `client_request_id` for exactly this, and
   the room already returns the first message for a repeated `(author, id)` inside 256 requests
   (`docs/room.md:770-772`). Today a phone app that retries a card answer after a timeout gets a
   `409 stale` for its second attempt, which is the harmless direction, but a retried `POST
   /v1/sessions` starts a second session. `OPEN-QUESTIONS.md` Q11.
4. **WebSocket for L1 over the network.** `wire.rs:1-3` already says a WebSocket channel speaks these
   frames, and nothing implements it. A phone app in the background needs this, or it needs L3's SSE.
   Decided in `OPEN-QUESTIONS.md` Q7.
