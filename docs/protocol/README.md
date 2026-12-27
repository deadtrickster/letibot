# The letibot remote-control protocol

The contract between a letibot box and anything that drives it from outside the terminal:
LibreChat, Claude Code, a phone app, another agent.

This directory describes what **IS**, with cites into this checkout - a crate path and the item at
it (`crates/<crate>/src/<file>.rs::Item`) - and what is **PROPOSED**, marked as such. Nothing here
is a promise a server makes until the code says so.

## Layers

A remote driver crosses up to four protocol boundaries. Each has its own number, its own
negotiation and its own skew rules. None of them is the other.

| # | layer | transport | version | who speaks it |
|---|---|---|---|---|
| L1 | head protocol (daemon) | NDJSON over a Unix socket | `PROTOCOL_VERSION = 98` (`crates/sessionlog/src/protocol.rs::PROTOCOL_VERSION`) | the TUI, `letibot-mcp`, head-api, any head |
| L2 | room coordinator | NDJSON over a Unix socket | `ROOM_PROTOCOL_VERSION = 19`, serves from `OLDEST_CLIENT = 11` (`crates/room/src/wire.rs::ROOM_PROTOCOL_VERSION`) | every seat on the host, the operator's head, `cc@` externals |
| L3 | head-api | HTTP/1.1, JSON, SSE | `HEAD_API_PROTOCOL = 1`, answers down to `HEAD_API_OLDEST_CLIENT = 1` (`crates/wire/src/lib.rs::HEAD_API_PROTOCOL`); on `X-Letibot-Protocol` and in `GET /v1/info` - see `versioning.md` | LibreChat, a phone app, any OpenAI-shaped client |
| L4 | MCP bridge | JSON-RPC 2.0 over stdio | MCP's own; `letibot-mcp` implements `initialize`, `tools/list`, `tools/call` (`docs/claude-code-bridge.md`, "`letibot-mcp`: an MCP server over stdio") | Claude Code |

Inside L3 there is a fifth versioning axis: every structured block a stream carries has its own
`version` field. All seven fences are at 1, `letibot-tool` included, so a
deployed chat keeps parsing it (`crates/wire/src/fence.rs::FENCES`, `versioning.md` PROPOSED 4). See
`streams-and-fences.md`.

L1 is the only place a session's truth lives. L2 is the box's chat, which is not any one session's.
L3 and L4 are both translators onto L1, and neither stores anything a client needs.

## The shape of it

```text
  TUI ──────────────┐
  letibot-mcp ──────┤ NDJSON frames, L1  ┌──────────┐   L2   ┌───────────────┐
  head-api ─────────┘───────────────────▶│ daemon   │───────▶│ room          │
     ▲                                   │ (per     │        │ coordinator   │
     │ HTTP/1.1 + SSE (L3)               │  folder) │        │ (per host)    │
  LibreChat, phone                       └──────────┘        └───────────────┘
  Claude Code ──stdio JSON-RPC (L4)──▶ letibot-mcp ──L1──▶ a daemon
```

One daemon per workspace folder. Its socket is `<rundir>/<sha256(workspace)[..12]>.sock`, where
`rundir` is `$XDG_RUNTIME_DIR/letibot` (`crates/bridge/src/daemon.rs::socket_in`, `::key`,
`::rundir`). head-api holds no daemon: it reads the session store and dials whichever socket a row
names (`crates/bridge/src/head_api.rs::exposed`).

## Who is who

| client | attaches as | authenticates with |
|---|---|---|
| the TUI | `kind: "tui"` (`crates/sessionlog/src/peer.rs::Role::of`) | the file-system: the socket is the user's own |
| `letibot-mcp` (Claude Code bridge) | `kind: "remote"` (`crates/bridge/src/daemon.rs::HEAD_KIND`) | the file-system; MCP itself is stdio, so there is no network credential |
| head-api, per request | `kind: "chat"` (`crates/bridge/src/head_api.rs::HEAD_KIND`), identity `librechat:<label>` (`::head_identity`) | `Authorization: Bearer <token>` from a 0600 token file |
| head-api's watch head | `identity: "head-api-watch"` (`crates/bridge/src/head_api.rs::WATCH_IDENTITY`) | same socket trust |
| a phone app | PROPOSED: `kind: "chat"` through head-api | PROPOSED: an OAuth 2.1 access token, see `auth.md` |

A daemon also distinguishes *who is on the socket* by asking the kernel: `SO_PEERCRED` gives a
`Peer {pid, inside}` (`crates/sessionlog/src/peer.rs::Peer::of`), and a connection that came out of
the daemon's own process tree is a tool
call, never a head, and is refused the head doors by name
(`crates/sessionlog/src/peer.rs::Peer::refuses`).

## How a client finds out what a server speaks

Today:

* **L1.** A head sends `Attach {protocol_version, …}`; the daemon answers `Hello
  {protocol_version, …}` (`crates/sessionlog/src/protocol.rs::ClientFrame::Attach`,
  `::ServerFrame::Hello`) with its own number. Below
  `OLDEST_HEAD` (66, `crates/sessionlog/src/compat.rs::OLDEST_HEAD`) the attach is refused by
  name. Between the floor and the daemon's version the daemon translates what it can
  (`crates/sessionlog/src/compat.rs`) and the head gets a snapshot it can decode.
* **L1, additive features.** The head's `Caps.features` names the features it wants; the daemon
  answers `ServerFrame::Features {accepted}` once per attach, after `Hello`
  (`crates/sessionlog/src/protocol.rs::ServerFrame::Features`). A head must not use a feature that
  is not in that list.
* **L2.** `hello {protocol, …}` / `welcome`; outside `11..=19` the coordinator answers `Bye` with
  `protocol_refusal` (`crates/room/src/wire.rs::protocol_refusal`).
* **L3.** Nothing to negotiate, and nothing to guess either: every response carries
  `X-Letibot-Protocol: 1` and `X-Letibot-Build`, and `GET /v1/info` - unauthenticated - answers the
  version, the floor, the build, the fence versions and the route names (`versioning.md`). A route
  this build does not have is still `404 {"error":{"message":"no route
  <path>","type":"invalid_request_error"}}` (`crates/bridge/src/head_api.rs::handle`,
  `openai_error`).
* **L3, blocks.** Each fenced block says which shape it is with `version`, so an unknown block is
  a json code block a client ignores rather than a parse failure.
* **L4.** MCP's own `initialize`, plus `resources/list`, which names `letibot://rooms`,
  `letibot://peering` and `letibot://leticode` (`docs/claude-code-bridge.md`, "Where the words live").

## The documents

| file | is about |
|---|---|
| `transport.md` | the bytes: NDJSON frames and limits, HTTP and SSE, who dials whom, detach semantics |
| `sessions.md` | session identity and exposure, the list, start, wake, status, modes, model, verbs, queue, history, children and board routes |
| `cards-and-asks.md` | permission, question, board and value cards; answering them; `allow_always`; the notify push; mode consent |
| `streams-and-fences.md` | the OpenAI-shaped stream, every fence and its version, the markdown fallback, heartbeats and patience timers |
| `rooms.md` | the box's rooms as head-api exposes them, and the operator seat |
| `media.md` | the media fence, id derivation, the byte route, the workspace boundary |
| `terminal.md` | `GET /v1/term`: the websocket pty door behind `--term` |
| `errors.md` | every error code head-api answers today, in one table, with the shapes it arrives in |
| `versioning.md` | the numbers, capability negotiation, the skew table, and PROPOSED deprecation rules |
| `auth.md` | PROPOSAL: OAuth 2.1, PKCE, RFC 8628 device flow, scopes, revocation, and how today's token file migrates |
| `conformance.md` | how the goldens under `crates/bridge/tests/fixtures/head_api/` become a suite any client or server can run |
| `OPEN-QUESTIONS.md` | every decision still open, with options and a recommended default |

## Reading conventions

* `IS` facts carry a cite into this checkout: a crate path and the item at it. A cite to `docs/` is
  the prose that code is known to implement; the code is the authority.
* `PROPOSED` text is not a contract. Nothing a client may rely on is marked PROPOSED.
* MUST, SHOULD and MAY are used in the RFC sense.
* The goldens (`crates/bridge/tests/fixtures/head_api/README.md`) are the byte-level contract for
  L3 and are kept in step with the code by `assert_golden`
  (`crates/bridge/tests/support/golden.rs::assert_golden`).

## What this replaces

`docs/remote-control.md` is the current operator-facing contract for L3 and stays where it is: it
is how to run the server and wire LibreChat. This directory is the same contract cut by layer, with
the version rules written down and the authentication proposal attached.
