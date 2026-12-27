# Authentication

Two parts. The first is what IS, with cites. The second is **PROPOSED**: OAuth 2.1 with PKCE for
browser clients, RFC 8628 for headless and phone pairing, and a scope set where today there is one
bit. Nothing in the second part is implemented.

# Part one: what IS

## The token file

IS. A bearer token file, mode 0600, one `<label> <token>` per line
(`crates/bridge/src/head_api.rs:141-145`, `docs/remote-control.md:33-52`).

```text
# one <label> <token> per line; the label is the source the head is recorded under
alice 8f2c…
phone 3a91… 2026-12-01 owner
```

* The grammar is `[label token]`, `[label token owner]`, `[label token YYYY-MM-DD]` or
  `[label token YYYY-MM-DD owner]`, in that order; `label:token` as one field is the other spelling
  of the separator, accepted only with a token of 32 characters or more; blank lines and `#` comments are skipped (`parse_tokens` `head_api.rs:626-653`).
  Two keyed fields may trail the line, in either order: `scope=a,b` and `sessions=a,b`. The second
  names the sessions (by session id or model name, or `*` for all) a line without `owner` reaches.
* A malformed line is refused **with its line number** and a token is never printed
  (`head_api.rs:647-653`, `docs/remote-control.md:44-46`).
* A token that appears twice is refused: one token has one label and one source
  (`head_api.rs:661-666`). A label that is empty or holds a control character is refused
  (`head_api.rs:655-660`). An empty file starts the server with no tokens at all, so `/login chat`
  can link the first (`head_api.rs:674-677`, `docs/remote-control.md:52-53`).
* The file is re-read whenever its stamp (size, mtime) moves, with no restart, so a line `/login
  chat` adds is accepted at once and one `/logout chat` removes stops working at once. A malformed
  edit keeps the last good list and is said once (`TokenBook` `head_api.rs:725-780`).
* Comparison is constant time per entry, and every entry is compared
  (`authorize` `head_api.rs:782-796`, `crate::browser::same`).
* The label becomes the identity this request attaches under, `librechat:<label>`, so the session's
  log says which account spoke (`head_api.rs:141-143`, `IDENTITY_PREFIX` `:291-292`), and the words
  stay the operator's (`Voice::Operator`): a LibreChat account is an operator's own head, not an
  agent (`head_api.rs:143-145`).

## What a token is, and what it is not

IS.

| property | today |
|---|---|
| lifetime | none. A token works until its line is deleted |
| scope | one bit: `owner` |
| audience | none. The same token works on every route of that server, and nothing stops it being replayed against another head-api on the same box |
| rotation | none |
| revocation | delete the line, or `POST /v1/operator/revoke {"label":…}` (`head_api.rs:3580-3606`) |
| introspection | none. There is no way to ask a server what a token may do except to try a route |
| client identity | the label, which the operator writes or the pairing derives; there is no client id, so a phone and a laptop holding the same line are the same principal |
| refresh | none, and none needed, because nothing expires |

## The owner bit

IS. `authorize_with_owner` answers the label and whether the line carries `owner`
(`head_api.rs:2368-2369`). One bit gates a lot:

| gate | routes |
|---|---|
| owner only | `GET /v1/sessions`, `POST /v1/sessions`, `GET /v1/hosts`, `GET /v1/folders`, `POST /v1/sessions/{id}/wake`, **every** path under `/v1/sessions/` except `interrupt`, and **every** path under `/v1/rooms` (`head_api.rs:2989-3008`) |
| any valid token, on a session its line reaches | `GET /v1/models` (filtered), `POST /v1/chat/completions`, `GET /v1/cards`, `POST /v1/cards/answer`, `POST /v1/cards/secret`, `POST /v1/sessions/{model}/interrupt` |

A line without `owner` reaches only the sessions its `sessions=` field names. Any other session is
not listed, and a route naming it answers `404` as for a session that does not exist. On
`POST /v1/cards/answer` such a line may only answer once or refuse: `allow_session`,
`allow_always` and a typed `pattern` are `403 not_owner`. head-api's answering head declares the
`owner_token_v1` feature for an owner's token. The daemon drops a typed always-allow rule wider than
the call when a chat head without that feature sends it, so an answer that bypasses head-api cannot
widen one either. An owner's or a TUI's typed rule is kept as typed. Card notifications go to the owner lines, plus the account that drove the
session while its line still reaches it.

Refusal is `403 {"error":{"code":"not_owner","message":"this token is not marked owner: only an
owner line may list, start or wake sessions"}}` (`require_owner` `head_api.rs:3158-3170`,
`fixtures/sessions-403-not-owner.json`, `fixtures/history-403-not-owner.json`).

What stays coarse, and is the reason for the scope proposal: on a session it reaches, a token
without the owner bit can still answer a permission card once and answer a **value ask**
(`POST /v1/cards/secret`), which is a password prompt for `sudo`.

## The pairing flow

IS. Device-code pairing, so a LibreChat account links itself to a token without a person copying one
between the two (`crates/bridge/src/head_api/pair.rs:1-4`, `docs/remote-control.md:57-81`). The state
machine is in memory with a clock handed in, so every transition (start, poll, approve, expire,
reuse, deny) is testable without sleeping, a code is single-use, expires, and is compared in constant
time (`pair.rs:1-4`).

| fact | value | cite |
|---|---|---|
| code alphabet | `ABCDEFGHJKMNPQRSTUVWXYZ23456789`: no `0`, `O`, `1`, `I`, `L` to misread off a screen | `pair.rs:8-9` |
| code length and display | 6 characters, shown `XXX-XXX` | `pair.rs:11-12`, `:72-77` |
| code lifetime | 300 s | `CODE_TTL` `pair.rs:14-15` |
| poll interval handed to the client | 2 s | `POLL_INTERVAL` `pair.rs:17-18` |
| start rate limit | 6 per address per 60 s | `START_LIMIT`, `START_WINDOW` `pair.rs:20-22` |
| pending pairs at once | 16; past this a start is refused, not queued | `PENDING_MAX` `pair.rs:24-25` |
| finished pairs remembered | 3600 s: a late poll still hears `denied` for an hour, then the secret is simply unknown | `KEEP_FOR` `pair.rs:27-29` |
| label of a paired token | `librechat:<account_hint>`, or `librechat:<code>` with no hint | `LABEL_PREFIX` `pair.rs:31-36` |

The routes and their answers (`head_api.rs:269-276`, `:2943-2968`, `:3347-3441`):

| route | in | out |
|---|---|---|
| `POST /v1/pair/start` (no bearer) | `{"client","account_hint"?}` | `200 {"code","device_secret","expires_in","interval"}` |
| `POST /v1/pair/poll` (no bearer) | `{"device_secret"}` | `200 {"state":"pending","interval"}` then `200 {"state":"approved","token","label"}` exactly once, or `{"state":"expired"}` or `{"state":"denied","reason"}` |
| `POST /v1/pair/cancel` (no bearer) | `{"device_secret"}` | `200 {"state":<phase word>}`; the code becomes `denied` |
| `POST /v1/operator/pair/lookup` | `{"code"}` | `200 {"code","client","account_hint","expires_in","state"}` |
| `POST /v1/operator/pair/approve` | `{"code"}` | `200 {"label","created"}` |
| `POST /v1/operator/pair/deny` | `{"code"}` | `200 {"state"}` |
| `GET /v1/operator/links` | - | `200 {"links":[{label,created}]}` |
| `POST /v1/operator/revoke` | `{"label"}` | `200 {"revoked","labels","denied"}` |

Refusals and their statuses (`PairError::status` `pair.rs:92-101`): `400` bad client or hint, `429`
rate limited or too many waiting, `404` unknown `device_secret` or unknown code, `410` expired,
declined or already used, `409` already approved.

The human step is a letibot head, not a web page: the operator types `/login chat K7Q-4FX`, the head
**asks first, because a link can drive every session exposed with `/remote-control`**, and on `y` the
daemon asks this server to look the code up and approve it; `n` declines so LibreChat hears `denied`
at once, and Esc puts the card away and links nothing (`docs/remote-control.md:63-72`). On approval
the server mints `random_hex(32)`, appends `<label> <token> <YYYY-MM-DD>` to the token file, and
marks the pair approved; if the mark fails the line it just wrote is removed, because a token in the
file no poll can ever hand out is a line an operator would have to find by hand
(`head_api.rs:3505-3547`). A paired line is written with `owner: false`
(`TokenBook::append` `head_api.rs:806-825`).

`/login chat` with no code lists the linked labels with their dates, and `/logout chat LABEL` removes
that label's line so its token stops working on the next request (`docs/remote-control.md:74-81`).
Codes and tokens are never written to a log line (`docs/remote-control.md:80-81`).

## The operator secret

IS. A separate credential for the operator half of pairing. On start the server writes
`head-api.json`, mode 0600, into the letibot data directory (`~/.local/share/letibot/head-api.json`,
`--state-file PATH` moves it): its listen address, the token file and the operator secret, which is
24 random bytes (`write_state_file` `head_api.rs:940-953`, generation `:8303-8304`,
`docs/remote-control.md:49-53`).

* Every operator route needs `Authorization: Bearer <operator secret>` and refuses without it
  **before looking at the body** (`operator_route` `head_api.rs:3447-3467`).
* The comparison is constant time (`:3451-3453`).
* With no operator secret configured, all five operator routes are refused
  (`head_api.rs:1913`, `:2018-2020`).
* The secret is never printed (`docs/remote-control.md:53`).
* On the two attention routes alone it also stands for an OWNER's token: `GET /v1/attention` and
  `GET /v1/attention/events` with `Authorization: Bearer <operator secret>` are answered as the
  label `operator` with the owner bit (`handle`, `docs/protocol/cards-and-asks.md`). The TUI's
  inbox key presents it: a terminal on the box has `head-api.json` and no token line. Nowhere
  else - `/v1/rooms`, `/v1/seats`, `/v1/sessions` with it are `401` as ever
  (`docs/design/attention-inbox.md`).

## The notify secret

IS. A third credential, on the other side: head-api POSTs card announcements to LibreChat with
`Authorization: Bearer <secret>` from a separate 0600 file (`--notify-url` and
`--notify-token-file`, `docs/remote-control.md:83-100`). It is retried with backoff on a transport
failure or a 5xx and not on a 4xx (`docs/remote-control.md:102-106`, `LONGEST_BACKOFF`
`head_api.rs:288-289`), and its contents are never printed, in the startup line or in an error
(`docs/remote-control.md:104-105`, `:118-119`).

## The trust boundary this all sits inside

IS, and it is worth being exact, because "add OAuth" does not touch it.

* head-api is trusted by the file system: it reads the session store, dials the per-folder daemon
  sockets, and opens the room coordinator's operator seat with the token file beside that socket
  (`head_api/rooms.rs:1-10`, `:196-210`). Whoever can run head-api **is** the operator.
* The daemon's head socket has no credential beyond the kernel's peer credential: `SO_PEERCRED`
  decides whether a connection came out of a tool call (`crates/sessionlog/src/peer.rs:14-36`).
* The room coordinator's socket is 0600 with the peer uid checked at accept, and the operator seat is
  a 32-byte token in `<socket>.token` (`docs/room.md:585-590`). Those files live in the runtime
  directory the boundary hides from a tool call (`crates/tools/src/exec/confine.rs`, `room_files`),
  so a model's `bash` can neither open the socket nor read the token, and the daemon refuses
  `ClientFrame::RoomChat` on any connection that came out of a tool call
  (`crates/sessionlog/src/peer.rs`, `door`).
* The documented limit of that: "an unconfined session has no boundary, so a process of the user
  there that opens the coordinator socket and reads the token is the operator. That is the user's own
  process trust, and the peer check on the daemon is the other guard" (`docs/room.md:591-594`).

## Rate limits, today

IS. One: `POST /v1/pair/start`, 6 per address per 60 s, and 16 pending pairs at once
(`pair.rs:20-25`). Everything else is unthrottled. There is no limit on chat, on card answers, on
room posts, on the pairing **poll**, or on code guessing at the operator routes.

# Part two: PROPOSED

Nothing below is implemented. Every claim about a standard is from the page or RFC named at the end
of this document.

## The shape

**head-api becomes an OAuth 2.1 resource server** and a small **letibot authorization server** is
added, in the same process to begin with and separable later. This is exactly the role split MCP
draws: "a protected MCP server acts as an OAuth 2.1 resource server" and "an MCP client acts as an
OAuth 2.1 client" (MCP 2025-11-25, Authorization, §Overview). Reusing that split means an MCP client
and a phone app meet the same server.

```text
 client ── 401 + WWW-Authenticate: Bearer resource_metadata=… ──▶ head-api (resource server)
   │                                                                    │
   │  /.well-known/oauth-protected-resource  ◀──────────────────────────┘
   │  /.well-known/oauth-authorization-server
   ▼
 authorization server: /authorize (browser), /device_authorization (RFC 8628),
                       /token (code+PKCE, device grant, refresh), /revoke, /introspect
```

## Discovery

IS for the first two bullets since step 1 of the migration below; PROPOSED for the third. The shape
follows MCP's rules so a client needs one implementation for both.

* head-api serves **OAuth 2.0 Protected Resource Metadata (RFC 9728)** at
  `/.well-known/oauth-protected-resource` (`head_api.rs:3300`), and every `401` carries
  `WWW-Authenticate: Bearer resource_metadata="http://box:3080/.well-known/oauth-protected-resource"`
  (`head_api/reply.rs:99`). The base is the `Host` the requester used, so a box behind a terminator
  names itself as its clients reach it (`head_api.rs:3177`), and the scheme is `http` because that is
  what this server speaks - RFC 9728 expects `https`, and Q5 is the answer for a box that has one.
  There is no `scope` parameter (RFC 6750 §3) because no route needs a scope yet; step 2 writes them.
* The same box answers **OAuth 2.0 Authorization Server Metadata (RFC 8414)** at
  `/.well-known/oauth-authorization-server` (`head_api.rs:3320`) with **itself** as the issuer: today
  the bearer comes from pairing (`POST /v1/pair/start`) or the operator's token file, and the document
  says that in a `note` instead of naming endpoints that do not exist. RFC 8414 makes
  `response_types_supported` REQUIRED and there is no response type to name, so it answers `[]`, and
  `grant_types_supported` is `[]` for the same reason. Step 2 replaces the `note` with
  `/authorize`, `/token`, `/device_authorization`, `/revoke` and `/introspect`. A client tries the
  well-known endpoints in the order MCP spells, path-containing issuer first (Authorization
  §Authorization Server Metadata Discovery).
* PROPOSED: `insufficient_scope` from a route answers `403` with
  `WWW-Authenticate: Bearer error="insufficient_scope", scope="…", error_uri="…"` (MCP Authorization
  §Scope Errors; RFC 6750 §3.1). Nothing answers it yet: a server with no scope has no way to be
  insufficient of one.

## Grants

**Authorization code with PKCE** for anything with a browser (LibreChat's own login, a web app).
OAuth 2.1 requires PKCE for public clients and MCP requires it of every client, with `S256` when
technically capable (OAuth 2.1 draft-18 §4.1.1; MCP Authorization §PKCE). No implicit grant, no
resource-owner password grant, no client-credentials grant for a person's token.

**Device authorization grant (RFC 8628)** for headless CLI, a phone app's first link, and today's
`/login chat`. The mapping onto what exists is direct:

| RFC 8628 | letibot today | gap |
|---|---|---|
| `POST /device_authorization` | `POST /v1/pair/start` (`pair.rs`, `head_api.rs:3353`) | none in shape |
| `device_code` | `device_secret` | rename only |
| `user_code` | `code`, `XXX-XXX`, 6 chars from a 31-character unambiguous alphabet | RFC 8628 §3.2 wants a code with enough entropy to resist brute force and rate limiting to match; 6 of 31 characters is about 30 bits, and there is **no limit on guesses at the operator route today** |
| `expires_in` | `expires_in`, 300 s | none |
| `interval` | `interval`, 2 s | none |
| `verification_uri` | *no URI*: the operator types the code into a letibot head | the real deviation; see below |
| `POST /token` with `grant_type=urn:ietf:params:oauth:grant-type:device_code` and `device_code` | `POST /v1/pair/poll` with `{"device_secret"}` | today: `200 {"state":"pending"}`; RFC 8628 §3.4 wants `400 {"error":"authorization_pending"}`, and `slow_down`, `access_denied`, `expired_token` as the other errors |
| access token response (RFC 6749 §5.1) | `{"state":"approved","token","label"}` | today the token is long-lived and carries no `scope`, `token_type` or `expires_in` |

Two things to keep from the current design, deliberately:

* the **single-use** property (a second poll after approval is `denied`, `pair.rs:87` and
  `docs/remote-control.md:72-73`) is stronger than the standard requires and should stay;
* the **`device_secret`** is the client's authenticator on the poll, which is what `device_code` is
  for, and the fact that it is never shown to a human is already right (`pair.rs:435` in RFC 8628's
  words: the device code "is not intended for the end user").

**The `verification_uri` deviation, stated as a decision.** RFC 8628 assumes a web page. letibot's
verifier is a terminal. Options, with the recommendation:

1. Keep the head as the verifier and document the deviation. A standard client cannot complete the
   flow unaided, but the flow is already built, the operator's head is where the operator is, and the
   head's confirmation card ("a link can drive every session exposed with `/remote-control`") is a
   better consent screen than a web form because it shows what is being linked.
2. Add a minimal consent page served by head-api itself at `/.well-known/letibot/pair` (loopback or
   LAN, TLS or not per Q5), and give it a `verification_uri_complete` so a phone can deep-link.
   A standard client then completes unaided.

RECOMMENDED: 1 for the first release, 2 as the follow-up, because 2 needs a TLS story first
(`OPEN-QUESTIONS.md` Q5). Record it in `OPEN-QUESTIONS.md` Q1.

## Scopes

PROPOSED. Seven scopes for the surface plus `admin` for the operator half, and one principle:
**a scope decides which doors a client may open; a card decides what a session may do.** The two
must not be merged, and that is the first place
letibot must differ from a textbook OAuth deployment (see "Where letibot must differ").

| scope | is | replaces |
|---|---|---|
| `sessions:read` | `GET /v1/models`, `/v1/sessions`, `/v1/hosts`, `/v1/folders`, `status`, `modes`, `models`, `history`, `queue`, `children`, `todos` read, `tool/{id}`, `verbs` | the read half of the `owner` bit, plus `GET /v1/models`, which is open to everyone today |
| `sessions:drive` | `POST /v1/chat/completions`, `POST /v1/sessions`, `…/wake`, `…/interrupt`, `…/verb`, `…/model`, `…/mode`, `DELETE …/queue/{id}`, board writes | the ability any valid token has today to chat with any exposed session |
| `cards:answer` | `GET /v1/cards`, `POST /v1/cards/answer` | the ability any valid token has today to approve a permission card |
| `secrets:write` | `POST /v1/cards/secret` | the same, for `sudo` passwords. Never granted by default, and never to a browser client |
| `media:read` | `GET …/media/{id}` | today: the `owner` bit |
| `rooms:read` / `rooms:say` | `GET /v1/rooms*` / `POST /v1/rooms/{room}/messages` and `…/events` | the `owner` bit over the rooms, plus the room identity question (`rooms.md` PROPOSED 1) |
| `admin` | the five `/v1/operator/*` routes | the operator secret, which becomes an `admin` token issued to the operator's own head |

Deliberately **not** scopes, and this matters:

* `allow-all`. `POST …/mode {"mode":"allow-all"}` is asked, never granted, and the daemon refuses a
  program's consent even from an owner (`fixtures/mode-202-consent.json`, refusal at
  `head_api.rs:5934-5935`). No token can carry it, and no scope should imply it.
* Anything that names a session. Which sessions are reachable stays the `remote_control` flag
  (`docs/remote-control.md:14-28`), which is per session, persisted and not inherited. A scope set
  that also enumerated sessions would be a second source of truth for one fact.

### A concrete grant: a kid's LibreChat account

PROPOSED. A LibreChat account is already associated with a token by its label
(`docs/remote-control.md:141-143`, `librechat:<account_hint>`), so the pairing step is where a scope
set is attached: `/login chat K7Q-4FX` shows the hint and the operator approves a **profile** rather
than a bare link.

For `librechat:kid`:

```text
sessions:read  sessions:drive  cards:answer  media:read  rooms:read
```

and **not** `secrets:write`, **not** `rooms:say`, **not** `admin`.

What that means in practice: this account can see the exposed sessions, talk to one, stop its turn,
and answer a permission card that session raises; it cannot type a `sudo` password, cannot say a line
in the host room under anyone's name, cannot list or start sessions on boxes it was not given, cannot
read the folders of the operator's work, and cannot move a session's mode. Which sessions it can see
at all is still the `remote_control` flag on each session, which is the operator's per-session act.

The judgement the operator actually has to make is whether a card answer from a non-operator is a
"yes" at all. That is `OPEN-QUESTIONS.md` Q3, and it is the one that matters most here.

## Tokens

PROPOSED.

* **Short-lived access tokens** (15 min) and **refresh tokens** (30 days), the refresh rotated on
  every use for public clients and single-use (OAuth 2.1 draft-18 defines rotation and requires that a
  rotated refresh token does not extend the original's life; MCP requires rotation for public clients,
  Authorization §Security, citing OAuth 2.1 §4.3.1).
* **Opaque tokens, not JWTs, with a token store.** The reason is revocation: "per-client revocation"
  and a signed self-describing token are enemies. The store is one table in the box's own SQLite
  (the pattern already exists beside `sessions.db`), keyed by token hash, holding
  `(client_id, principal, scopes, issued_ms, expires_ms, refreshed_from, revoked_ms)`.
  The alternative, a JWT with a `jti` denylist, is the same table with less of it used.
* **Audience binding (RFC 8707).** Every token request carries `resource=<canonical head-api URI>`
  and the token's `aud` is checked on every request; MCP requires the parameter in both the
  authorization and the token requests and requires the server to validate that the token was issued
  for it (Authorization §Resource Parameter, §Access Token Validation). This is what stops a phone
  app's token working against a second head-api on the LAN.
* **Introspection (RFC 7662)** at `/introspect`, returning `active`, `scope`, `client_id`, `aud`,
  `exp`, `sub`. This is also the answer to the "there is no way to ask what a token may do" gap in
  part one.
* **Revocation (RFC 7009)** at `/revoke`, plus the operator's `admin` view: `GET /v1/operator/links`
  today lists `{label, created}` (`head_api.rs:3570-3578`); PROPOSED it also lists
  `client_id`, `scopes`, `last_used_ms` and `expires`, and `POST /v1/operator/revoke` takes a
  `client_id` as well as a `label`.
* **Tokens never in a URI query string** (MCP Authorization §Access Token Requirements).
* **HTTPS only** for the authorization server's endpoints, and redirect URIs `localhost` or HTTPS
  (OAuth 2.1 draft-18 §1.5, §Communication Security; MCP Authorization §Transport Security). On a LAN
  box with no certificate this is a real deviation and it is `OPEN-QUESTIONS.md` Q5.

## Client registration

PROPOSED. Two clients exist today (the LibreChat fork, the `letibot-mcp` bridge, which needs no
registration because it is stdio and local), so the first release should **pre-register** them in
config. MCP says authorization servers and clients SHOULD support Client ID Metadata Documents and
MAY support RFC 7591 Dynamic Client Registration (Authorization §Client Registration). When a
third-party client appears, add Client ID Metadata Documents first and DCR as the fallback, which is
the order MCP recommends (Authorization §Client Registration Approaches).

## Where letibot must differ, and why

1. **Authorization inside a turn is not an OAuth decision.** OAuth answers "may this client call this
   endpoint". letibot's real gate is a card raised mid-turn and answered by a person, and it must stay
   that way for a client that holds every scope in this document. The daemon already refuses to accept
   `allow-all` from a program's word (`head_api.rs:80-83`, `:5714`, and the refusal at
   `:5928-5929`). **No token, no scope, and
   no `admin` grant may ever stand in for that card.** This is the one non-negotiable in the proposal,
   and it is the reason the proposal does not simply put an ACL in the token.
2. **A turn outlives the access token, by design.** A detached stream does not interrupt the turn
   (`head_api.rs:6-13`), and a turn can run 30 minutes (`TURN_PATIENCE`, `head_api.rs:311-313`) while
   a 15-minute access token expires mid-flight. PROPOSED: an expiring or revoked token stops **new**
   requests; it never interrupts a running turn. The alternative, interrupting on expiry, would make
   the token lifetime a functional limit and would fight the detach rule that makes the whole design
   work. `OPEN-QUESTIONS.md` Q6.
3. **MCP's session id is a transport detail; letibot's is a durable object.** MCP's streamable HTTP
   transport may assign a session id in `Mcp-Session-Id` and a client echoes it
   (MCP Transports §Session ID). That is not a letibot session, which is a store row with a
   `remote_control` flag, a board, jobs and a title. Do not map one onto the other; a letibot session
   is addressed by name in a path, and an `Mcp-Session-Id` equivalent would be a second identity for
   one object.
4. **The daemon socket and the coordinator keep their own trust.** PROPOSED: **no OAuth on L1 or L2**.
   `head-api` is the only resource server. Putting bearer tokens on the Unix socket would add a secret
   inside the boundary whose entire job is to keep secrets away from a model's tool calls, and the
   kernel's peer credential already answers "who is on this socket" better than a string does
   (`crates/sessionlog/src/peer.rs:1-36`, `docs/room.md:585-594`). A cross-host deployment solves that
   with the existing peer channel, not with a bearer token in a Unix socket.
5. **A room voice, not the operator's.** head-api today speaks to the coordinator as `operator`
   (`head_api/rooms.rs:1-10`). For any principal that is not the operator that is a forgery, however
   authorised. The scope split (`rooms:read`, `rooms:say`) plus an `external` seat per principal is the
   fix, and it is a difference MCP has no analogue for. `rooms.md` PROPOSED 1, `OPEN-QUESTIONS.md` Q2.
6. **A value ask needs more than a scope.** `secrets:write` is effectively root. PROPOSED additions
   beyond the scope: the value may be sent only to the card that is currently open on the session the
   token may drive (already true: `404 stale` for a closed card), the response body never echoes it
   (already true, `fixtures/cards-secret-400-too-long.json`), no value in any log line (already true),
   and **no refresh token may carry `secrets:write`**: it is granted per access token, so a stolen
   refresh token cannot mint a password-typing token on its own. `OPEN-QUESTIONS.md` Q3.

## Rate limits, PROPOSED

The pairing flow needs the limits RFC 8628 §2.3 asks for: a short code plus rate limiting plus a
finite lifetime is the defence against brute-forcing a bearer token (`rfc8628.txt` §2.3, lines
684-695). Today the operator approve route is unthrottled.

PROPOSED, in one place, per principal and per address:

| what | limit |
|---|---|
| `POST /v1/pair/start` | 6 per address per 60 s (unchanged, `pair.rs:20-22`) |
| `POST /v1/pair/poll` | no more often than `interval`, and `slow_down` (RFC 8628 §3.4) when it is |
| a code at the operator routes | 5 attempts per code per minute, then the code is denied |
| `POST /v1/chat/completions` | per token: a concurrency cap and a token-bucket on new turns |
| `POST /v1/cards/answer`, `/v1/cards/secret` | per token: 30 a minute, and a hard stop with `429` plus `Retry-After` on a burst of `409 stale`, which is what a retrying client looks like |
| `POST /v1/rooms/{room}/messages` | per token: the room's own budget, which already exists as `budget_refused` (`docs/room.md:826-828`), surfaced as `429` rather than a silent hold |

## The migration, without breaking a client

The constraint that shapes it: LibreChat stores one opaque string per account
(`docs/remote-control.md:735-745`, `apiKey: "user_provided"`). A string that expires breaks the
account unless the fork learns to refresh. That is the whole difficulty, and it is
`OPEN-QUESTIONS.md` Q12.

Four steps, each of which is a shippable release. Step 1 is shipped; the rest are PROPOSED.

**Step 1. Say what you speak, and accept everything.** Shipped (issue #6750). Added:
`GET /v1/info` (`head_api.rs:3269`), RFC 9728 metadata (`head_api.rs:3300`), RFC 8414 metadata
(`head_api.rs:3320`), the `WWW-Authenticate` challenge on every `401` (`head_api/reply.rs:99`), and
`X-Letibot-Protocol` and `X-Letibot-Build` on every response (`head_api/reply.rs:19`), with the floor
named in one constant (`head_api.rs:255`). **No behaviour change**: every current token keeps working,
byte for byte, and a `401` answers the body it always answered - the goldens a client of today reads
are unchanged. What step 2 still owes this step is the `scope=` parameter on the challenge and
`insufficient_scope` on a `403`.

**Step 2. The authorization server exists, in the same process.** New: `/authorize`, `/token`,
`/device_authorization`, `/revoke`, `/introspect`, and the token table. Pairing switches to the RFC
8628 wire shape (`grant_type=urn:ietf:params:oauth:grant-type:device_code`,
`authorization_pending`/`slow_down`/`access_denied`/`expired_token`), **and** keeps the current
`/v1/pair/*` routes answering their current shapes, so the existing LibreChat fork is unaffected.
Legacy token-file lines are **imported** into the table with a scope set derived from the bit, chosen
to preserve behaviour exactly:

| line | scopes imported |
|---|---|
| `… owner` | `sessions:read sessions:drive cards:answer secrets:write media:read rooms:read rooms:say admin` |
| no marker | `sessions:read sessions:drive cards:answer secrets:write media:read` |

The non-owner import keeps `secrets:write` because today's behaviour has it (`errors.md`,
`sessions.md`), and **that is the one place this migration deliberately preserves a hole**: dropping
it in the same release that adds scopes would break a working setup silently. It is fixed by the
operator deleting and re-pairing, which is the point of step 4.

**Step 3. New clients get short tokens; old ones get long ones.** Pairing now writes a token record,
not a file line, and answers a standard token response. A per-client policy decides the lifetime: a
client registered as `refresh: true` gets 15 min plus a rotating refresh; a client registered as
`long_lived: true` (LibreChat, until its fork learns to refresh) gets a token with no expiry and a
scope set, so nothing breaks. `Deprecation` and a `Sunset` date ride every response to a long-lived
client (RFC 8594; `versioning.md` PROPOSED 3).

**Step 4. Close the file.** `--allow-legacy-tokens` defaults off; the file becomes import-only at
startup with a log line naming each imported label, so an operator sees exactly who is still on a
legacy token. `/logout chat` becomes a revoke by label (it already removes the line and the head API
refuses the token on the next request, `docs/remote-control.md:74-81`). At this step the
`owner`-bit hole is closed, because every token now has an explicit scope set the operator chose.

What must not break, and is checked by the conformance suite (`conformance.md`):

* every golden in `crates/bridge/tests/fixtures/head_api/` still passes with a legacy token;
* `401` keeps its body and adds only headers;
* `403 not_owner` keeps its code and message for one release, with the scope-adequate equivalent
  (`insufficient_scope`, `403`) added beside it, so a client can migrate at its own pace;
* pairing keeps answering its current shapes until the LibreChat fork is switched over.

## Sources checked

Read from the rendered spec pages named.

* MCP specification 2025-11-25, **Authorization**
  (`modelcontextprotocol.io/specification/2025-11-25/basic/authorization`): resource server and client
  roles; OAuth 2.1 with PKCE mandatory; RFC 9728 protected resource metadata mandatory for servers and
  used by clients for discovery; `WWW-Authenticate` with `resource_metadata`; multiple well-known
  endpoint attempts; Client ID Metadata Documents SHOULD, RFC 7591 DCR MAY; RFC 8707 resource
  indicator required in authorization and token requests and validated as audience; no token in the
  URI query; `401` for invalid or expired, `403` with `error="insufficient_scope"` for a scope
  failure; refresh-token rotation required for public clients; HTTPS for all authorization endpoints
  and `localhost`-or-HTTPS redirect URIs.
* MCP specification 2025-11-25, **Transports**
  (`…/basic/transports`): `Origin` validation and `403` against DNS rebinding; `Accept: application/json,
  text/event-stream`; a response of either JSON or `text/event-stream`; resumable streams with
  `Last-Event-ID`; the `Mcp-Session-Id` header.
* **RFC 8628**, OAuth 2.0 Device Authorization Grant: §3.2 the device authorization response
  (`device_code`, `user_code`, `verification_uri`, `verification_uri_complete`, `expires_in`,
  `interval`), §3.3 user interaction, §3.4 the device access token request, §2.3 the rate-limiting and
  finite-lifetime defence of a short user code.
* **OAuth 2.1**, `draft-ietf-oauth-v2-1-18`: §4.1.1 `code_challenge_method` required and `S256`;
  refresh tokens bound to the client; refresh-token rotation, including the lost-response case and the
  rule that a rotated refresh token does not extend the original's life; loopback redirect URIs may
  use `http` with an exact match; §7.5.2 on the `plain` challenge method.
* **RFC 8594**, the `Sunset` HTTP header field, and `draft-dalal-deprecation-header-03` (both checked
  to exist and to say what this document uses them for).

Not checked, and a reader should know it: the OAuth 2.1 BCP (RFC 9700) was not fetched, the Letibot
`peering` cross-host channel was not audited against this proposal, and no penetration review of the
current token file was done.
