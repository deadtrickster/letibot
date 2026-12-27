# Terminal

`GET /v1/term` gives a client a terminal on the box: the operator's byobu, or the TUI on one
session. It is off unless head-api runs with `--term`, and only an `owner` token may open it
(`crates/bridge/src/head_api/term.rs`).

## Request

A websocket upgrade (RFC 6455, version 13) with the bearer token:

| query | meaning |
|---|---|
| `target=byobu` | `byobu new-session -A -s NAME` (tmux when byobu is absent) |
| `name` | the byobu session, `[A-Za-z0-9_-]{1,64}`, default `letichat` |
| `target=tui` | `letibot --session ID` |
| `session` | required for `tui`, `[A-Za-z0-9_.-]{1,64}` |
| `rows`, `cols` | first size, clamped to 1..=500 and 1..=1000, default 24x80 |

The command is fixed by the server; the query never reaches argv except as the validated name or
id. The child runs in `$HOME` with `TERM=xterm-256color`, in its own session and process group.

Refusals, in the order they are checked (`crates/bridge/src/head_api.rs::term_route`): `404 term_off`,
`405` for a method that is not `GET` (no code), `403 not_owner`, `400 not_websocket` or
`400 invalid_query`, `503 term_unavailable` when the command is not installed. A pty or a child that
cannot be started is `500 term_unavailable`. See `errors.md`.

## Frames

Every message is binary. The first byte names the stream, the rest is that stream's bytes
(flowy's framing):

| tag | direction | payload |
|---|---|---|
| `0x01` | server to client | raw pty output, at most 32 KiB per message |
| `0x02` | client to server | raw bytes written to the pty |
| `0x03` | both | JSON control |

Control messages:

* server first: `{"type":"hello","target":"byobu"|"tui","name"|"session":…,"host":…,"rows":R,"cols":C}`
* client: `{"type":"resize","rows":R,"cols":C}` (clamped as above); other types are ignored
* server last: `{"type":"exited","why":"…"}` then a close frame. `why` is always present:
  `exited with status N`, `killed by signal N`, or `the reader fell behind`.

A client message over 64 KiB (tag included) is closed with 1009, so a paste goes in pieces. A
protocol error is closed with 1002. A client that falls 256 output messages behind gets `exited`
with `the reader fell behind` and a 1008 close. When the client closes first the child's group
gets SIGHUP, and SIGKILL two seconds later if it is still there; a byobu client detaches and the
session stays.

Each open and close is one stderr line naming the token label, the target and the name or session.
