# Transport

What bytes go where. Three transports carry three protocols; none of them is interchangeable with
another, and each has its own bounds.

## L1: NDJSON over a Unix socket

IS. The head frame format is newline-delimited JSON over any `Read`/`Write`, so "a Unix socket, TCP
stream and WebSocket channel speak the same frames" (`crates/sessionlog/src/wire.rs`). NDJSON
was chosen because operators read session logs and `nc -U` plus `jq` beats a decoder. Binary
belongs on the control channel, not here.

| fact | value | cite |
|---|---|---|
| frame | one JSON object per line | `crates/sessionlog/src/wire.rs` |
| tag key | `frame`, values snake_case | `crates/sessionlog/src/protocol.rs::ClientFrame`, `::ServerFrame` |
| longest line a daemon reads | 16 MiB (`MAX_FRAME_BYTES`) | `wire.rs::MAX_FRAME_BYTES` |
| longest line a head reads | 256 MiB (`MAX_DAEMON_FRAME_BYTES`), because a `Hello` carries a whole snapshot | `wire.rs::MAX_DAEMON_FRAME_BYTES` |
| over the limit | `WireError::TooLong {limit}`; the stream is mid-line, so the connection is over | `wire.rs::WireError` |
| unparseable line | `WireError::Malformed {line, detail}`, the offending line kept (200 chars shown) | `wire.rs::WireError` |
| peer closed | `WireError::Eof`; for a head this is a detach | `wire.rs::WireError` |

A prompt carries attachments by path, so a frame past the limit is a peer holding the daemon's
memory rather than a request (`wire.rs::MAX_FRAME_BYTES`).

### The session contract on that transport

* `Attach {protocol_version, session_id, since_seq, kind, identity, caps}`
  (`protocol.rs::ClientFrame::Attach`). `since_seq = 0` means "I have seen nothing" and gets a
  snapshot; any other value is a resume, and a `Resync` in answer is a normal outcome, never an
  error.
* `Hello` is always the first frame and comes once per *attachment*, not once per connection,
  because `Switch` answers with one too (`protocol.rs::ServerFrame::Hello`).
* `Ack` is sent after the head has written the batch out, never on receipt, so a crash costs a
  duplicate and not a silence (`protocol.rs::ClientFrame::Ack`).
* Commands that change the transcript carry `client_request_id` (the caller's id for the answer)
  and `expected_seq` (the ordering claim). A stale `expected_seq` is rejected with both numbers,
  and the rejection sentence is `REJECT_STALE_SEQ` (`protocol.rs::REJECT_STALE_SEQ`).
* `Detach` (`protocol.rs::ClientFrame::Detach`) ends the attachment; the session carries on.

### Where the socket is, and who is on it

`<rundir>/<sha256(workspace)[..12]>.sock`, `rundir` = `$XDG_RUNTIME_DIR/letibot`, else
`/run/user/<uid>/letibot`, else the per-user temp dir on macOS
(`crates/bridge/src/daemon.rs::rundir`, `::key`). The key is the SHA-256 of the workspace path with
nothing added, so `letibot` in a subdirectory joins the repository's daemon
(`daemon.rs::Daemon`).

There is no credential on this socket beyond the file system. The daemon asks the kernel who
connected (`SO_PEERCRED`) and classifies the connection: `Peer {pid, inside}`
(`crates/sessionlog/src/peer.rs::Peer`). A connection that came out of the daemon's own process
tree is a command on the model's behalf, and `Peer::refuses` names the door it may not have
(`peer.rs::Peer::refuses`, `::door`). An unreadable peer is classified `inside`, which is the refusing
side (`peer.rs::inside`). The one seat an inside peer may take is `askpass` (`peer.rs::ASKPASS_KIND`).

## L2: the room coordinator

IS. One line of JSON per frame, `Request` and `Response` tagged by `type` (`docs/room.md`, "The
contract"; `crates/room/src/wire.rs::Request`, `::Response`). The socket is the user's own, mode
0600, and the kernel's peer uid is checked at accept. The operator's seat is a token: 32 random
bytes written to `<socket>.token` beside it, and only a `hello` presenting them is granted `seat:
operator` (`docs/room.md`, "Identity, seats and the operator").

head-api has no daemon of its own and reaches the coordinator directly, as the operator seat
(`crates/bridge/src/head_api/rooms.rs::Rooms::link`). `rooms.md` has the surface.

## L3: HTTP/1.1 with SSE

IS. head-api answers HTTP/1.1 on the address it was given, JSON in, JSON out, with four SSE
routes and one websocket. A connection answers one request.

| fact | value | cite |
|---|---|---|
| longest request body | 16 MiB (`MAX_BODY`) with a valid bearer, 64 KiB (`PRE_AUTH_BODY`) on a route without one | `crates/bridge/src/head_api.rs::handle` |
| longest upload | 64 MiB (`MAX_BLOB_UPLOAD`) for an owner's `POST /v1/sessions/{model}/blobs`; 8 MiB (`MAX_BLOB`) for a room's | `crates/bridge/src/head_api/blobs.rs::MAX_BLOB_UPLOAD`, `crates/room/src/blob.rs::MAX_BLOB` |
| auth | `Authorization: Bearer <token>`, checked before the route is looked at, except on eleven paths: `/v1/pair/{start,poll,cancel}`, the five `/v1/operator/*` (their own secret), `/v1/info` and the two `/.well-known/` documents | `head_api.rs::handle` |
| connections | 512 at once, 64 of them without a valid bearer yet; 15 s for the head and a small body to arrive, 60 s for one write | `head_api.rs::ConnLimits` |
| JSON responses | `{"error": …}` on a failure, otherwise the route's own body | `head_api.rs::openai_error`, `::api_error`; `errors.md` |
| SSE (completion) | `Content-Type: text/event-stream`, `data: {…}\n\n`, `data: [DONE]` last; additive `event: row` frames carry the record's `user`/`notice` rows | goldens `completion-*.sse`, `fixtures/head_api/README.md`; `docs/remote-control.md`, "Rows beside the chunks" |
| SSE (room events) | same content type, `Cache-Control: no-store`, `Connection: close`, `event: message` for a line, `event: mark` for a pin or a reaction | `head_api/reply.rs::sse_head`, `head_api.rs::rooms_events_route` |
| SSE (seats) | `GET /v1/seats/events`: `event: message` for a DM, `event: board` for a board that changed | `head_api/seats.rs::events_route` |
| SSE (Claude Code) | `GET /v1/claude-code/sessions/{id}/events`: `event: state` and `event: items` | `head_api/claude_code.rs::events_route` |
| websocket | `GET /v1/term`, only under `--term` | `terminal.md` |
| heartbeat | a comment every 15 s (`HEARTBEAT`) so a vanished client is noticed before the turn ends | `head_api.rs::HEARTBEAT` |
| non-JSON answers | `GET /v1/sessions/{model}/media/{id}`, `GET /v1/sessions/{model}/blobs/{id}` and `GET /v1/rooms/blobs/{id}` answer bytes, beside the streams above | `head_api.rs::media_route`, `::rooms_blob_route`, `head_api/blobs.rs::answer`; `media.md` |

A keepalive comment is not part of the contract: the golden writer drops it
(`crates/bridge/tests/support/golden.rs::normalise`).

### Disconnects

IS, and this is the rule a new client must not get wrong. A stream a client aborts is a **detach**,
never an interrupt: the head notices the client is gone, sends `Detach`, and the session finishes its
turn on its own (`crates/bridge/src/head_api.rs`, module comment). Stop is an explicit act on
its own route, `POST /v1/sessions/{model}/interrupt`.

## L4: MCP over stdio

IS. `letibot-mcp` is a JSON-RPC 2.0 MCP server over stdio with `initialize`, `tools/list` and
`tools/call`; it lives as long as the Claude Code session and holds one head connection per session
it started or attached to, so asks reach it (`docs/claude-code-bridge.md`, "`letibot-mcp`: an MCP
server over stdio"). There is no network credential: stdio means the peer is the process that
spawned it. PROPOSED: an HTTP transport for this bridge is out of scope for this document set; see
`OPEN-QUESTIONS.md` Q8.

## Timers

IS. The waits a client of head-api can meet, in one place, because a client that retries before
these expire is what turns a slow daemon into a stampede.

| constant | value | what it bounds | where |
|---|---|---|---|
| `TURN_PATIENCE` | 30 min | how long one completion stream follows a turn | `head_api.rs` |
| `FIRST_TOKEN_PATIENCE` | 120 s | how long a completion may go without a first token | `head_api.rs` |
| `HEARTBEAT` | 15 s | a quiet stream's keepalive comment | `head_api.rs` |
| `STOP_PATIENCE` | 60 s | how long `/stop` waits for the turn's terminal event | `head_api.rs` |
| `VERB_PATIENCE` | 30 s | the verb route's wait for the daemon's reply | `head_api.rs` |
| `QUEUE_PATIENCE` | 5 s | the queue read and take-back | `head_api.rs` |
| `BOARD_PATIENCE` | 10 s | the board read and write | `head_api.rs` |
| `ROWS_PATIENCE` | 10 s | the tool route's wait for the daemon's rows | `head_api.rs` |
| `selection::PATIENCE` | 10 s | the selection read and write | `head_api/selection.rs` |
| `WAKE_PATIENCE` | 180 s | a wake's wait for the session to be live | `head_api.rs` |
| `START_PATIENCE` | 30 s | a start's wait for the session's row and its daemon | `head_api.rs` |
| `SAID_PATIENCE` | 120 s (`head::MODEL_PATIENCE`) | the model and mode routes | `head_api.rs`, `head.rs` |
| `SECRET_SETTLE_PATIENCE` | 1 s | the secret route's wait for the settle | `head_api.rs` |
| `CONSENT_PATIENCE` | 1.5 s | a consent ask's wait for a refusal before it is taken as posed | `head_api.rs` |
| `CONSENT_SETTLE_PATIENCE` | 150 s | how long a posed consent is watched for its settle | `head_api.rs` |
| `SETTINGS_PATIENCE` / `SETTINGS_ASK` | 10 s / 500 ms | the settings read, and how often it re-asks | `head_api.rs` |
| `rooms::KEEPALIVE` | 15 s | the room events stream's keepalive | `head_api/rooms.rs` |
| `SEAT_NAME_TTL` | 60 s | how long a seat's name on a board card is reused before the room is asked again | `head_api.rs` |
| `hub::LIST_BUDGET` | 1.5 s | how long a hub waits for the other boxes' session lists | `head_api/hub.rs` |
| `ConnLimits` | 15 s read, 60 s write | one read of the request, one write of the answer | `head_api.rs` |

A completion that runs out of `TURN_PATIENCE` or `FIRST_TOKEN_PATIENCE` ends with a `letibot-notice`
fence (`turn_continues` or `no_reply`) and a normal `finish_reason`, not with an error, and the head
detaches (`head_api.rs::follow_turn`). It never interrupts the turn. A wake
or an interrupt that runs out of its wait is a `202`. A board write or a seat's answer is
`504 no_answer`, and the other routes answer `502` with the sentence (`errors.md`).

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
   (`docs/room.md`, "Requests"). Today a phone app that retries a card answer after a timeout gets a
   `409 stale` for its second attempt, which is the harmless direction, but a retried `POST
   /v1/sessions` starts a second session. `OPEN-QUESTIONS.md` Q11.
4. **WebSocket for L1 over the network.** `crates/sessionlog/src/wire.rs` already says a WebSocket
   channel speaks these frames, and nothing implements it. A phone app in the background needs this,
   or it needs L3's SSE. Decided in `OPEN-QUESTIONS.md` Q7.
