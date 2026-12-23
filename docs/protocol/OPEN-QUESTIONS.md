# Open questions

Every place the design has a choice that is not settled by the code, with the options and what I
would do. Decided 2026-12-23: the operator took every recommendation below, Q1-Q24; each
`recommend` is now the decision. The `blocks` column says what cannot be specified precisely until
the question is answered - ` - ` means the documents are complete as they stand and the answer only
changes a PROPOSED section.

| # | question | recommend | blocks |
|---|---|---|---|
| Q1 | device flow: a verification URI, or the head as verifier | head for v1, page as a follow-up | `auth.md` PROPOSED grants |
| Q2 | what a remote user's line looks like in a room | one `external` seat per principal | `rooms.md` PROPOSED 1 |
| Q3 | may a non-operator answer a permission card, and who may type a `sudo` password | cards: yes with an audit line; `secrets:write`: never by default | `auth.md` scopes, `cards-and-asks.md` |
| Q4 | `remote_control` flag vs a per-session ACL | keep the flag; scopes answer "what", never "which" | `sessions.md` PROPOSED 1 |
| Q5 | TLS on a LAN box | loopback plaintext, LAN requires a certificate; no plaintext bearer token over LAN | `auth.md` whole |
| Q6 | a 15-minute token against a 30-minute turn | expiry stops new requests, never interrupts a turn | `auth.md` PROPOSED 6.2 |
| Q7 | WebSocket vs SSE for a phone on a real network | SSE now, WebSocket when resume is needed | `transport.md` PROPOSED 4 |
| Q8 | MCP Streamable HTTP transport for `letibot-mcp` | out of scope for the protocol; stdio stays | - |
| Q9 | the rate-limit numbers | the table in `auth.md`, with a config override per box | `auth.md` PROPOSED |
| Q10 | unify the four error shapes | no: one shape per family, plus a stable `code` census | `errors.md` |
| Q11 | idempotency on `POST /v1/chat/completions` | `Idempotency-Key` on JSON responses only | `streams-and-fences.md` PROPOSED 3 |
| Q12 | the LibreChat fork and refresh tokens | long-lived tokens per client until the fork learns refresh | `auth.md` step 3 |
| Q13 | does media need its own scope | yes, as a narrowing of `sessions:read`, not a new door | `media.md` PROPOSED 1 |
| Q14 | media Range and thumbnails | Range yes, thumbnails no | `media.md` PROPOSED 2, 3 |
| Q15 | `GET /v1/info` and stable route names | both, as the discovery root | `versioning.md` PROPOSED 1, 4 |
| Q16 | an L3 version floor constant | yes, named, and printed at startup | `versioning.md` PROPOSED 5 |
| Q17 | `Sunset` / `Deprecation` headers | yes, and they carry the long-lived-client clock | `versioning.md` PROPOSED 3 |
| Q18 | a fence registry and dual emission | registry yes, dual emission only for a named break | `streams-and-fences.md` PROPOSED 1, 2 |
| Q19 | `who` and `roster` routes | yes, in the first release | `rooms.md` PROPOSED 2 |
| Q20 | notify push: HMAC and a delivery id | both, and the receiver's retry contract stated | `cards-and-asks.md` PROPOSED 3 |
| Q21 | the legacy import and the `owner`-bit hole | import keeps today's behaviour exactly; close it at step 4 | `auth.md` step 2 |
| Q22 | one authorization server per box or per fleet | per box, with the `peering` channel for cross-box | `auth.md` PROPOSED |
| Q23 | who owns the conformance manifest | the test harness generates it; a missing line is a failure | `conformance.md` PROPOSED 1 |
| Q24 | a `secrets:write` refresh token | never: the scope is per access token only | `auth.md` PROPOSED 6.6 |

---

## Q1. Device flow: does a verification URI exist?

RFC 8628 assumes a web page at `verification_uri`. letibot's verifier is a terminal: the operator
types `/login chat K7Q-4FX` into a letibot head, which asks first
(`docs/remote-control.md:63-72`, `crates/bridge/src/head_api/pair.rs:1-4`).

| option | for | against |
|---|---|---|
| **A. keep the head, document the deviation** | already built; the head's confirmation card names what is being linked, which is a better consent screen than a form; no new attack surface | a standard MCP client cannot complete unaided; a third-party phone app must be told "type this into letibot" |
| **B. add a consent page served by head-api** | a standard client completes; `verification_uri_complete` lets a phone deep-link | needs TLS on a LAN box (Q5), a page, a session, and a second place where a human says yes |
| C. both: the head stays authoritative, the page mirrors it | migration path; the operator picks | two consent UIs to keep in step |

**Recommend: A now, then C.** Ship the deviation with the shape standard (the `/device_authorization`
and `/token` wire format, `authorization_pending`/`slow_down`/`access_denied`/`expired_token`), so a
client is written against the standard today and only the "where do I type the code" step is
letibot-specific. The page comes when Q5 is answered, because an unauthenticated HTTP page that
grants a token is worse than a terminal.

## Q2. What does a remote user's line look like in a room?

IS: head-api connects as the coordinator's `operator` seat with the token in `<socket>.token`, so
every line a remote user posts arrives as the operator's (`crates/bridge/src/head_api/rooms.rs:1-10`,
`:196-210`, `docs/room.md:585-590`). A `Seat::External` exists and its word is `external`
(`crates/room/src/chat.rs:368-375`).

| option | for | against |
|---|---|---|
| **A. one `external` seat per principal, named by the token label** | honest: the room says who spoke; the existing seat kind fits; a line from a kid's account is not the operator's word | the coordinator must accept a seat per label, and the room's addressing (`@name`) has to learn those names |
| B. author the line as the operator, with `via:<label>` in the row | no coordinator change | a lie in the transcript, and the room's whole trust model is the transcript |
| C. keep `operator` for tokens that hold `admin`, `external` for the rest | the operator's own head keeps its voice exactly as today | two voices to reason about, and `admin` now carries a room identity it did not have |

**Recommend: A, with C's escape for the operator's own head** - that is, a token whose scope set
includes `admin` keeps the `operator` seat (it *is* the operator, and their existing behaviour must
not change byte-for-byte), and every other principal gets an `external` seat named by its label. The
room's `Seat::External` is already wide (`is_wide()` `crates/room/src/chat.rs:379-381`), so the
coordinator side is a seat-name change, not a new capability.

## Q3. May a non-operator answer a permission card?

IS: yes. `POST /v1/cards/answer` is not on the owner list (`crates/bridge/src/head_api.rs:2981-3008`),
so any valid token can approve a write, and `POST /v1/cards/secret` is likewise open, so any valid
token can type a `sudo` password.

This is the question the whole proposal turns on. Two separate decisions:

**Permission cards.**

| option | for | against |
|---|---|---|
| **A. `cards:answer` is a real scope, granted deliberately, and every answer is attributed** | a phone is exactly where a "may I write this?" gets answered; that is the product | a stolen phone token is a write approver |
| B. cards answerable only by `admin` | the highest-privilege act stays with the operator | kills the main use of a phone client |

**Recommend A**, with two additions: the answer row records **which token** answered (IS: the identity
is `librechat:<label>`, `head_api.rs:291-292`, so the material exists), and `GET /v1/cards` shows the
`answered_by` on a resolved card. An answer that cannot be traced to a token is the failure mode, not
the scope.

**Value asks (`secrets:write`).**

| option | for | against |
|---|---|---|
| **A. a distinct scope, never in a default set, never on a browser client, never on a refresh token (Q24)** | a `sudo` password is a different act from approving a diff, and should not be reachable by the same grant | a phone user cannot answer a `sudo` prompt, so a remote turn stalls |
| B. fold it into `cards:answer` | one scope less | conflates "yes, write the file" with "here is the root password" |

**Recommend A.** When a remote turn hits a `sudo` prompt and the token cannot answer, that is the
correct outcome: the prompt waits for the operator's head, which is where it waits today.

## Q4. Does reachability stay a flag?

IS: a per-session `remote_control` flag, persisted, not inherited by a child
(`docs/remote-control.md:14-28`), checked on every route (`exposed` `head_api.rs:2387`).

| option | for | against |
|---|---|---|
| **A. keep the flag; scopes never name sessions** | one source of truth for "is this session reachable"; the flag is already the operator's per-session act, in the UI and in `/remote-control` | no per-session scope for a second principal |
| B. per-session ACL in the token | fine-grained | two answers to one question, and they will disagree; a token becomes a policy document that expires on the wrong schedule |
| C. a per-principal session allowlist in the auth server | fine-grained without touching the token | a third list, and it has to be edited from a phone |

**Recommend A.** If a second principal ever needs a different reachability set, that is C, added as a
check next to `exposed` - not a scope, because a scope is a property of the client and reachability is
a property of the session.

## Q5. TLS on a box that has no certificate

IS: head-api listens on `127.0.0.1:31337` by default, plaintext, and `--listen` moves it
(`docs/remote-control.md:33-36`). The OAuth 2.1 draft requires TLS for the authorization server's
endpoints and `localhost`-or-HTTPS redirect URIs; MCP requires HTTPS for all authorization endpoints.

| option | for | against |
|---|---|---|
| **A. loopback plaintext is fine; anything else needs a certificate** | matches the standard's own carve-out for `localhost`; the default is loopback, so nothing changes today | a LAN deployment without a certificate becomes impossible, which is what some people do today |
| B. self-signed plus a documented pin | works on a LAN with no CA | a pin nobody verifies; every client needs an insecure escape hatch |
| C. require a real certificate (ACME, or an operator-provided one) | correct | a home box behind NAT cannot get one easily |

**Recommend A, with an explicit `--allow-insecure-listen ADDRESS`** that prints a warning on startup
and refuses to serve the authorization endpoints - only the resource endpoints - so a plaintext
bearer token never crosses a wire that is not loopback. That keeps today's LAN users working with a
legacy token while making it impossible to accidentally issue OAuth tokens in the clear. Q1's consent
page waits for this.

## Q6. A 15-minute token against a 30-minute turn

IS: a detached stream does not interrupt the turn (`head_api.rs:6-13`), and a turn can hold a stream
for `TURN_PATIENCE` = 30 minutes (`head_api.rs:311-313`).

| option | for | against |
|---|---|---|
| **A. expiry and revocation stop new requests; they never interrupt a running turn** | preserves the detach rule, which is what makes a phone a usable client | a revoked token keeps producing output on a stream it already opened, up to 30 minutes |
| B. an expired token closes the stream | strict | a phone that backgrounded for 15 minutes loses its turn's output, and the turn keeps running with nobody watching - strictly worse than A |
| C. close the stream and interrupt the turn | maximally strict | breaks `head_api.rs:6-13` outright; an expired token should not be able to stop work |

**Recommend A.** State it in the spec as a property, because it surprises a reader: *revocation is
not an interrupt.* For B to be tolerable the stream would need resume (`transport.md` PROPOSED 1), so
A and the resume question are one decision: without resume, closing a stream loses data, which is what
Q7 is about.

## Q7. WebSocket or SSE

IS: SSE (`text/event-stream`) on L3 (`head_api.rs:19`); NDJSON over a Unix socket on L1
(`crates/sessionlog/src/wire.rs:1-12`).

| option | for | against |
|---|---|---|
| **A. SSE only** | already built; one-way is what a completion needs; a proxy can buffer it | no resume without a cursor; a phone's network switch kills the stream |
| B. WebSocket for L3 | bidirectional, resume, heartbeat | a second transport to test, and the OpenAI surface is defined as SSE |
| C. SSE plus `Last-Event-ID` resume | fixes the real complaint about SSE, stays one transport | needs a durable per-stream buffer, which L1 already has and L3 does not |

**Recommend C first, then B only if a client needs to send on the same connection.** It cannot send:
the answer to a card goes to a separate `POST`. So the bidirectional half of WebSocket buys nothing,
and the resume half is the actual need. `transport.md` PROPOSED 1 is the cursor.

## Q8. Does `letibot-mcp` move to the Streamable HTTP transport?

IS: `letibot-mcp` is a **stdio** MCP server with one-line tool descriptions and `letibot://` resources
(`docs/claude-code-bridge.md:85-143`). MCP's HTTP transport brings `Origin` checks, `Mcp-Session-Id`,
resumable streams and the whole authorization story (MCP Transports).

| option | for | against |
|---|---|---|
| **A. stdio stays; the protocol docs describe L3 only** | stdio has no network, so no auth, no `Origin`, no rebinding, and it is the right shape for a local bridge; the trust comes from the daemon socket's peer credential | a remote MCP client cannot use it |
| B. add an HTTP MCP transport to `letibot-mcp` | a remote Claude Code could connect | re-implements L3 behind MCP framing, and now there are two remote surfaces to keep in step |

**Recommend A.** A remote client speaks L3 directly. MCP-over-HTTP would be a second door to the same
room, and every question in this document would need answering twice.

## Q9. The rate-limit numbers

IS: one limit exists - `POST /v1/pair/start`, 6 per address per 60 s, 16 pending
(`pair.rs:20-25`). RFC 8628 §2.3 wants a short code defended by rate limiting plus a finite lifetime,
and today the operator approve route is unthrottled against a 30-bit code.

The table in `auth.md` is my proposal. The open part is the numbers, and specifically:

* **code guesses**: recommend 5 per code per minute, then deny the code (the code is 30 bits and a
  person mistypes; 5 is generous, unlimited is not).
* **poll pacing**: honour `interval` and answer `slow_down` (RFC 8628 §3.4), rather than the current
  "answer whatever arrives".
* **per-token budgets on chat and card answers**: these need a number from the operator, because they
  decide whether a runaway client is throttled or merely noticed. Recommend a generous default
  (30 card answers/min) and a config key per box so it is tunable rather than argued.

## Q10. Four error shapes: unify or not?

IS: `{"error":"…"}` flat; `{"error":{"code","message"}}`; the OpenAI error object;
`{"ok":false,"error":…}` (`errors.md`).

| option | for | against |
|---|---|---|
| **A. keep the shapes where a client depends on them; add a `code` to any that lack one; publish the census** | nothing breaks; the missing thing is a machine-readable code, not a shape | four shapes remain |
| B. one envelope for everything, with `Deprecation` headers | clean | breaks the OpenAI-compatible surface, which is the reason some clients exist, and breaks the flat `{"error":…}` cards body that LibreChat already parses |
| C. new routes use one shape, old keep theirs | clean going forward | a client must know which side of a line a route is on |

**Recommend A**, plus: the `code` census becomes a generated list in the manifest
(`conformance.md` PROPOSED 3), so a code cannot be added without a golden and a documented meaning.
The shape is a compatibility liability; the code is the contract, and the code is what should be
stable and complete.

## Q11. Idempotency on `POST /v1/chat/completions`

IS: nothing. A retry of a non-stream request after a dropped response starts a second turn.

| option | for | against |
|---|---|---|
| **A. `Idempotency-Key`, applied to the JSON response only, held for the turn's life** | a phone on a bad network retries without duplicating a prompt | a key store, and a policy for a key reused with a different body |
| B. rely on the queue (`POST …/queue`) | already exists and is deduplicated by id | not the same thing: the queue is an explicit act, this is a transport accident |
| C. nothing | no state | a duplicated prompt is a duplicated turn of work, and the operator pays for it |

**Recommend A, for JSON responses only.** A stream cannot be idempotently replayed (the first
connection may have consumed half the events), so a keyed stream request returns the key's stream if
it is still open, and `409 already_streaming` if it is not - which is honest, and better than a
second turn.

## Q12. The LibreChat fork and refresh tokens

IS: the fork stores one opaque string per account, `apiKey: "user_provided"`
(`docs/remote-control.md:735-745`). It cannot refresh.

| option | for | against |
|---|---|---|
| **A. per-client lifetime policy: `long_lived: true` for LibreChat until its fork learns refresh** | nothing breaks, and `Deprecation`/`Sunset` headers carry the clock (Q17) | the fork stays non-standard for a while |
| B. short tokens now, fork changes in the same release | standard immediately | a release where every existing LibreChat account stops working at the same moment |
| C. the fork learns refresh behind a feature flag, server accepts both | migration with an off switch | two code paths in the fork, and a flag nobody turns on |

**Recommend A now, C as the migration.** The auth server should learn `long_lived` per registered
client before it learns short tokens for everyone, because that is what makes step 3 shippable
(`auth.md` migration).

## Q13. Does media need its own scope?

IS, measured: the byte route is **session-scoped**  - 
`GET /v1/sessions/<model>/media/<id>` (`head_api.rs:3108-3120`) - so it inherits both the owner gate
that covers every path under `/v1/sessions/` (`:2989-3008`) and the exposure check, because the
address is resolved through `addressed` → `resolve_exposed` → `exposed` (`:4819-4825`, `:2461-2462`,
`:2387`). The id is then looked up **in that session's own rows**
(`media::find(&snap, &row.session_id, media_id, workspace)` `head_api.rs:6274`), so a token cannot
read a media id through a session that does not hold it. The ids are content-derived
(`head_api/media.rs:180-206`), which means two exposed sessions holding the same screenshot answer the
same id - and reading it through either is reading bytes both of them hold. There is no hole here;
there is a scope question.

| option | for | against |
|---|---|---|
| **A. no `media:read`: the byte route follows `sessions:read`, since it is a session path** | one scope less; the route already means "a media of a session I may read", so a separate scope adds no power | a client that may read transcripts but not images cannot be expressed |
| B. `media:read` as a scope on top of the session gate | a binary or a screenshot can be withheld while the text is allowed, which is a real difference in size and in sensitivity | the scope is meaningless without a second lookup, and today the session gate is the only thing that does work |

**Recommend B, and say plainly in `media.md` that it is a narrowing of `sessions:read`, not a new
door.** A screenshot of a terminal is more revealing than the tool fence that named it, and a phone
client that shows thumbnails in a list is exactly the surface where the difference matters. The cost
is that a server granting `sessions:read` must also decide about media, which is one more question the
consent card should ask - and it is a question worth asking.

## Q14. Range requests and thumbnails

IS: one-shot bytes, `Accept-Ranges` not supported, no transcoding (`docs/remote-control.md:285-290`).

| option | for | against |
|---|---|---|
| **Range: yes** | a video or a long log on a phone needs partial fetch, and a 16 MiB body over a bad network is a failed request | small work, one status code (`206`), and `416` |
| **Thumbnails: no** | the sender (a tool, a harness) knows what a thumbnail should be; a server that decodes images is a server that runs a decoder on untrusted input | a phone shows a 4 MB image in a list |

**Recommend Range yes, thumbnails no** (`media.md` PROPOSED 2, 3). If a thumbnail is ever needed, it
should be produced by whoever produced the media and stored as its own item, addressable by its own
id.

## Q15. `GET /v1/info` and stable route names

IS since step 1 of `auth.md`'s migration (issue #6750): `GET /v1/info` answers the version, the
floor, the build, the box, the six fence versions, the route names and the (empty) scope set,
unauthenticated (`head_api.rs:3269`), and the names are one list of stable words rather than paths
(`:3224`). Two halves of the recommendation are not landed: the **caller's** scope set - the route
answers before the token is read, so it names the box's set, and a per-token one needs step 2's
introspection - and a `404` that lists the names.

**Recommend both**: `GET /v1/info` answers the version triple, the build string, the scope set the
caller's token carries (which is introspection for a client that has no other way to ask), the fence
tags, and the route names; and the route names become a real registry so a `404` can list them
(`versioning.md` PROPOSED 1, `errors.md`). The discovery root is also where RFC 9728's
`/.well-known/oauth-protected-resource` points, so one object answers both "what server is this" and
"what may I do here".

## Q16. A version floor for L3

IS since step 1 of `auth.md`'s migration: L1 has `OLDEST_HEAD = 66`
(`crates/sessionlog/src/compat.rs:176`), the room has `OLDEST_CLIENT = 11` (`docs/room.md:977`), and
L3 now has `HEAD_API_OLDEST_CLIENT` beside the routes (`head_api.rs:255`), printed on the startup
line (`:8497`), answered by `GET /v1/info` and asserted in a test (`:9785`). There is still no `426`
and the floor is checked on no request: step 1 says what the floor is; using it to refuse anybody is
a later decision, and it is the one that can break a deployed client.

**Recommend yes**: one named constant, printed at startup, asserted in a test the way
`crates/sessionlog/src/compat.rs:443` asserts L1's, and surfaced in `GET /v1/info`. Without it nobody
can answer "which two head versions can talk", which is the only question a floor exists to answer.

## Q17. `Sunset` and `Deprecation`

IS: neither header appears anywhere. RFC 8594 defines `Sunset`; the deprecation draft
(`draft-dalal-deprecation-header-03`) the companion signal.

**Recommend yes**, and specifically as the mechanism that carries Q12's clock: every response to a
long-lived client gets `Deprecation: true` and a `Sunset` date, so the LibreChat fork can warn the
user inside the app before its token stops working. This is the least-invasive way to make a
migration a scheduled event instead of an outage.

## Q18. Fence registry and dual emission

IS: six fence tags, hard-coded in two places, and a normaliser that fails on an unknown key inside a
known tag (`golden.rs:122-135`, `head_api.rs:405-474`).

| option | for | against |
|---|---|---|
| **A. a registry: one table of tag → keys → version, used by the normaliser, `GET /v1/info` and the client runner** | the three places that need the same list stop being three | nothing much |
| **B. dual emission only for a named break, with a window in the changelog** | a client can be mid-migration while a server ships | two shapes on the wire, and someone has to delete the old one |

**Recommend A, and B as a rule rather than a default**: a fence change is normally a new key plus a
golden, not two shapes. Dual emission is for a key whose *meaning* changes, which is rare, and it must
have an end date in the changelog or it is permanent (`streams-and-fences.md` PROPOSED 1, 2).

## Q19. `who` and `roster`

IS: there is no remote way to ask which sessions exist and which are reachable beyond
`GET /v1/sessions` (`docs/room.md` has `who`/`roster` at the coordinator, unexposed).

**Recommend yes, in the first release**: `GET /v1/rooms/who` (seats in a room) and
`GET /v1/rooms/roster` (rooms and their seat counts). A client that cannot enumerate what it may
address has to guess room names, and a `404 unknown_room` from a guess is a bad way to discover a
room.

## Q20. Notify push: signing and delivery identity

IS: a bearer secret to a fixed URL, retried with backoff on transport failure and 5xx, not on 4xx
(`docs/remote-control.md:83-106`). No delivery id, no signature, no way for the receiver to say
"drop this one".

**Recommend**: a `delivery_id` (idempotency for the receiver, so a retry does not show a second card)
and an HMAC over the body with the shared secret (so the receiver can prove it came from this server,
which a bearer token already does - the HMAC matters when the URL is behind a proxy that strips
auth). And state the retry contract in the spec: today it is "backoff on 5xx, give up after
`LONGEST_BACKOFF`" (`head_api.rs:288-289`), which the receiver needs to know in order to design a
de-duplication window.

## Q21. The legacy import and the hole it preserves

`auth.md` step 2 imports a non-owner token file line as
`sessions:read sessions:drive cards:answer secrets:write media:read`, which keeps the hole described
in Q3 and Q13 exactly as wide as it is today. That is deliberate: a release that silently stops a
working LibreChat account from answering a card is worse than a release that preserves a hole it
documents. The hole closes at step 4, when the file becomes import-only and every token has an
explicit scope set the operator chose.

The open question is whether step 4 needs a date. **Recommend yes, and it is Q17's `Sunset`**: one
release cycle, announced in the changelog and carried in a header, with a startup log line naming
every label still on a legacy token (`auth.md` step 4). A hole with a date closes; a hole with a
"soon" does not.

## Q22. One authorization server per box, or one for the fleet

IS: each box has its own head-api, its own token file, its own `head-api.json`
(`docs/remote-control.md:49-53`), and cross-box work goes over the `peering` channel
(`docs/peering.md`).

| option | for | against |
|---|---|---|
| **A. per box, and RFC 8707 audience binding makes a token useless on another box** | matches how the boxes are run; no shared secret to distribute; the audience check is already required by MCP | a phone re-pairs per box |
| B. one authorization server for the fleet | one pairing, one revoke | a network path between boxes that does not exist today, and a shared secret in every box's config |

**Recommend A.** Re-pairing a phone per box is a 6-character code, which is cheap; a fleet-wide token
that works on every box is a much larger blast radius than the current per-box token file.

## Q23. Who owns the conformance manifest

`conformance.md` PROPOSED 1 adds `manifest.jsonl`. The open part is who writes it.

**Recommend: the test harness generates it, and the gate fails if a golden has no manifest line or a
manifest line has no golden.** A hand-maintained table drifts on the first `UPDATE_FIXTURES=1`, and a
drifted conformance manifest is worse than none because it is trusted. The generation hook is the same
`assert_golden` call site that already knows the method, path and identity, so this is a few lines in
`support/golden.rs`, not a new tool.

## Q24. Can a refresh token carry `secrets:write`?

**Recommend no, and make it a rule in the auth server rather than a policy in a config file**: the
scope is grantable only on an access token issued directly by a human's act (a fresh device-code
approval or a fresh code exchange), never by a refresh. A stolen refresh token then cannot mint a
password-typing token, and a legitimate client that needs the scope again goes back to the operator's
head. This is the one place where a shorter token lifetime has a real security payoff rather than a
cost, which is worth saying given Q6.
