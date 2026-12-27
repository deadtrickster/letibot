# Cards and asks

A card is a decision the session is parked on, waiting for a person. This is the whole surface for
reading them and answering them, including the value asks (passwords and keys), which have their own
route for one reason: an option number is not a password.

## What a card is

IS. On L1 a card is an `OpenDecision` in the snapshot (`crates/sessionlog/src/view.rs`, used at
`crates/bridge/src/head_api.rs:170-172`) or an `OpenSecretAsk` (`head_api.rs:171`). head-api shows a
session's own cards and the board questions relayed onto it, and nothing else: a child's card and a
peer's are the TUI's alone (`head_api.rs:53-55`).

| kind | `owner` | `req_id` prefix | is |
|---|---|---|---|
| `permission` | `session` | `adj-` | the session wants to do something the point does not allow unasked |
| `question` | `session` | `q-` | the session asked a question with options |
| `sudo`, `secret` | `session` | `secret-` | a value ask: `sudo`'s password, an `ssh` passphrase, a key `letibot-secret` was asked for by name |
| `question` (relayed) | `board` | `relay-ask:` / `seat-ask:` | a board question posed onto this session; the row also carries `seat` (the asking seat's printed handle `name@box`), `seat_id` (the raw id its board is keyed by) and `board_row` |
| `mode` | `session` | `<head>:<request>` | a mode confirmation this server posed. Listed from this server's own record; the daemon never poses one in front of a `remote` head |

`kind: "text"` (a plain value, shown unmasked) is a dock kind head-api has no ask for, so `masked` is
never said to be `false` (`fixtures/head_api/README.md`, `head_api.rs:26-31`, `value_kind` `:1410-1419`).

`req_id` is the card's key and a client treats it as opaque. Its prefixes are pinned by the golden
normaliser, which keeps the prefix and replaces the rest (`crates/bridge/tests/support/golden.rs:178-192`).
A question's number is a sequence over the whole daemon, a relay's hash is its ask's, a value ask's
number is per session, and a mode confirmation's two halves are one connection's own counting
(`fixtures/head_api/README.md`, placeholders).

## Reading cards

IS. `GET /v1/cards?model=<model id>` (`head_api.rs:6131-6151`). `model` is required: absent is `400`
with the OpenAI error shape. Rows are oldest first, and both kinds are in the one list
(`fixtures/cards-list.json`, `fixtures/cards-list-secret.json`).

A decision card:

```json
{"req_id":"adj-…","kind":"permission","title":"The session needs permission",
 "body":"`write` wants write access to `out.txt`",
 "choices":[{"index":1,"label":"Allow this one"},
            {"index":2,"label":"Always allow `out.txt` (…)","kind":"allow_always","rule":"out.txt"},
            {"index":3,"label":"Deny"},
            {"index":4,"label":"Deny, and tell the model why"}],
 "free_reply":false,"created_ms":1766412345678,"owner":"session"}
```

* `index` is 1-based (`fixtures/head_api/README.md`).
* An own permission card lists its `allow_always` rung as a normal choice with `"kind":
  "allow_always"` and `"rule"` (the glob its label backticks) and carries no `allow_always_hidden`.
  A board card keeps `allow_always_hidden: true` and never offers the rung
  (`fixtures/head_api/README.md`, `card_json` `head_api.rs:7186`).
* A board card's `title` says whose it is: `"Board question from letibot@lab2x1"`
  (`card_title` `head_api.rs:7232-7238`).

A value card:

```json
{"req_id":"secret-…","kind":"sudo","masked":true,"title":"sudo wants a password",
 "body":"…","choices":[],"free_reply":false,"created_ms":…,"deadline_ms":…,
 "waiting":"bash","key":null,"keep_ms":null,"host":"…","for_what":"…","owner":"session"}
```

`key`, `keep_ms`, `host` and `for_what` are present only when the ask carried them
(`value_card_json` `head_api.rs:7143-7171`). `deadline_ms` is when the program waiting on the value
gives up.

**No row ever carries a value**, under any key, and head-api holds no copy of one to write: the
answer goes on one frame to the program waiting for it (`head_api.rs:26-31`,
`fixtures/head_api/README.md`).

## Answering a decision

IS. `POST /v1/cards/answer` with `{"model","req_id","choice":<1-based>,"pattern"?:"<glob>"}` or
`{"model","req_id","text":"…"}` (`head_api.rs:7241-7268`). `model` and `req_id` are both required
(`:7254-7256`); `choice` and `text` together are `400` (`:7263-7265`).

| answer | outcome |
|---|---|
| right choice on an own question mid-turn | `200 {"answered":true,"follow":true}`; the turn carries on and `follow: true` tells the client to open a follow-on completion (`fixtures/cards-answer-200.json`, `follow` computed at `head_api.rs:7322`) |
| right choice on a board question | `200 {"answered":true,"follow":false}`; the answer lands on the asking seat's row (`fixtures/cards-answer-board-200.json`) |
| `allow_always` with a `pattern` on an own card | `200`; the trimmed glob becomes the rule (absent or empty takes the choice's `rule`) (`fixtures/cards-answer-always-200.json`) |
| `pattern` on any other choice, or on a question | `400 pattern_not_allowed`, the card stays open (`fixtures/cards-answer-pattern-400.json`, `head_api.rs:7272-7275`, `:7324-7325`) |
| `choice` outside `1..=choices.len()` | `400 choice out of range`, the card stays open (`fixtures/cards-answer-400-out-of-range.json`, `:7327`) |
| `text` on a permission card | `400` (`head_api.rs:41-43`) |
| the `allow_always` rung of a board card | `400` (`head_api.rs:43-44`) |
| a card that is gone or already answered, or whose session is no longer exposed | `409 {"error":"stale","code":"card_expired"}` (`fixtures/cards-answer-409-stale.json`, `card_expired`) |
| a value card | `400 use_secret_route`, and the card stays open (`fixtures/cards-secret-400-answer.json`, `head_api.rs:7308-7320`) |
| a chat message | answers nothing (`fixtures/head_api/README.md`) |

`code: "card_expired"` is the stable key for "this card is no longer open": a client locks the card
and re-reads `GET /v1/cards`. It was added beside the flat `error` word, which stays, so a client
that matches `stale` still works. The other `409` on this route, the daemon's refusal of a mode
consent, carries no `code`, and that card stands.

A question answered with `text` is the head's `Reply…` row: the words go back as the person's own
answer, with no option index (`docs/remote-control.md`).

## Answering a value ask

IS. `POST /v1/cards/secret` is the only door a value card is answered at
(`head_api.rs:187-188`, `docs/remote-control.md`, `head_api.rs:7396-7400`).

| body | answer |
|---|---|
| `{"model","req_id","value"}` with a helper waiting | `200 {"accepted":true}`, and the program waiting on the helper channel gets exactly that value (`fixtures/cards-secret-200.json`) |
| the same after the helper's connection went away while its card stayed open | `200 {"accepted":false}`: nothing took the value (`fixtures/cards-secret-200-late.json`) |
| `{"model","req_id","refuse":true}` | refuses it, this command only |
| the card no longer open | `404 stale` (`fixtures/cards-secret-404-stale.json`) |
| both `value` and `refuse`, or neither | `400`; the ask stays open (`fixtures/cards-secret-400-both.json`, `-400-neither.json`) |
| a value over 1024 bytes (`SECRET_VALUE_MAX`) | `400 value_too_long`, and the reply does not echo what was sent (`fixtures/cards-secret-400-too-long.json`, `head_api.rs:302-305`, `:7433`) |

Three properties worth stating as contract, because they are the reason this route exists apart:

1. **Masked.** No list, fence, push, log line or error body carries a value
   (`head_api.rs:26-31`, `fixtures/cards-list-secret.json`, `fixtures/notify-secret-card.json`).
2. **Never stored.** head-api holds no copy. The value crosses one frame to the waiting program
   (`head_api.rs:29-31`).
3. **One-shot.** The ask settles when the value lands or is refused; a second attempt is `404 stale`
   (`fixtures/cards-secret-404-stale.json`). `POST /v1/cards/answer` on a value card is refused by
   name so the two routes cannot be confused by a client that got it wrong (`head_api.rs:7310-7311`).

The settle is published as `SessionEvent::SecretSettled {req_id, given, by}`; a refusal and a helper
that had given up are both `given: false`, and only a value is reported as an answer
(`head_api.rs:2901-2917`).

`SECRET_SETTLE_PATIENCE` is 1 s: the settle is published the instant the frame is handled, so this
bounds a round trip, not a person (`head_api.rs:307-309`).

## Cards in the stream, and the push

IS. Only an own card is written into a completion's text, as one `letibot-card` fence that ends the
stream there; the dock lists and answers both halves, and the push carries both
(`head_api.rs:53-55`, `fixtures/completion-own-question.sse`, `fixtures/completion-board-seat-ask.sse`).
A board question relayed onto the session puts **no card in the text** and the stream carries on to
the turn's reply (`fixtures/completion-board-seat-ask.sse`).

When no completion is attached, head-api keeps one watch head on every exposed session
(`WATCH_IDENTITY` `head_api.rs:278-280`) and posts to the notify URL
(`docs/remote-control.md:83-119`):

* `{type: "card", label, session_id, model_id, title, decision_id, markdown, aliases}` where
  `markdown` is exactly the card block a completion would stream and `label` is the token label that
  last drove the session (`fixtures/notify-card.json`, `fixtures/notify-board-card.json`,
  `fixtures/notify-secret-card.json`).
* `{type: "resolved", label, session_id, model_id, title, decision_id, note, aliases}` when the card
  was answered at another head, `note` being `"answered in a terminal head"` or `"this card is no
  longer open"` (`fixtures/notify-resolved.json`). An answer from the very account the card was
  announced to sends no resolved notice (`docs/remote-control.md:110-112`).
* Sent with `Authorization: Bearer <notify secret>`; retried with backoff on a transport failure or
  a 5xx, never on a 4xx; the longest backoff is 8 s (`docs/remote-control.md:102-106`,
  `head_api.rs:288-289`).
* The secret and the value never appear in a log line, a startup line or an error
  (`docs/remote-control.md:104-105`, `docs/remote-control.md:118-119`).

A client that wants the current set refetches `GET /v1/cards` by `req_id`; the push is a hint, not a
delta (`head_api.rs:46-47`).

## Mode consent

IS. `POST /v1/sessions/{model}/mode {"mode":"allow-all"}` cannot be granted on a program's
word: the answer is `202 {"pending_card": "<req_id>"}` and the daemon puts the card in front of a
terminal's head only (`head_api.rs:96-100`, `fixtures/mode-202-consent.json`). The dock lists that
ask as a `"kind": "mode"` card of this session's, from this server's own record
(`head_api.rs:98-100`).

Answering it from the dock sends `ModeConsent` (`consent_answer` `head_api.rs:5881-5921`):

* the daemon refuses a program's consent: `409` with the daemon's own sentence, and the card stands
  (`head_api.rs:5934-5935`);
* a daemon that did let this head answer: `200 {"answered":true,"follow":false}` and the dock's copy
  is settled (`head_api.rs:5923-5933`);
* `text` instead of `choice`: `400`; no `choice`: `400` (`head_api.rs:5892-5895`);
* no answer within `VERB_PATIENCE`: `502`, and the card is still open (`head_api.rs:5936-5940`).

A person's answer at a terminal, or a newer ask superseding it, settles the dock's copy through
`ServerFrame::ModeSettled`, which a watch sees although the card was never posed in front of it
(`head_api.rs:2921-2927`).

## Waiting on the operator: `GET /v1/attention`

IS. Owner-only. Everything on this box waiting on a person, oldest first:
`{"items":[…],"errors":[…],"box","as_of_ms"}`. Each item has `kind`, a stable `id`, `since_ms`
(0 when unknown), `age_ms` (`as_of_ms - since_ms`, `null` when `since_ms` is 0), `title`, `body`,
`answer` - the door that answers it - and `target`, the one place a push opens
(`docs/design/attention-inbox.md`): `{"kind","session","card","room","seq","seat","row","box"}`
with every key present and `null` for the ones the kind does not use.

| `kind` | `id` | from | `answer` |
|---|---|---|---|
| `card` | `card:<req_id>` | the open cards of every exposed session that is asking or running, each card once; `card` is the row `GET /v1/cards` would give, `model` the session to answer it in; `target`: `session` + `card` | `card`: `POST /v1/cards/answer` |
| `blocker` | `blocker:<room>:<seq>` | a room `blocker` line (the newest 200 of each room and `dm`, under a week old) that no operator line has answered in its thread; `seq`, `room`, `author`, `to`; `target`: `room` + `seq` | `room`: `POST /v1/rooms/{room}/messages` with `thread` |
| `board` | `board:<seat>:<hash>` | a board row's operator question no card carries yet; `seat`, `seat_id`, `options` (`title` is the row's words, `body` the question); `target`: `seat` + `row` | `seat`: `POST /v1/seats/{seat_id}/todos/answer` with `content` the title and `question` the body |
| `notice` | `notice:<session>:<code>` | provider trouble still standing on a session; `target`: `session` | `none` |

Only what the operator can act on is listed. A row waiting on something outside the box reads on its
board (`GET /v1/seats/{id}/todos`), not here. A seat board is left out when the seat is not
connected and the board was last written over 3 days ago; the seat listings keep it with
`"stale": true`.

A source that could not be read is named in `errors` (`{"source","session"?,"why"}`) and the rest is
listed: a stuck daemon costs its own cards, not the list.

A room ask cannot name the operator (the room refuses it with `AskOperator`: the operator is asked
through a board row's `operator` need, which is relayed as a card), so a seat stopped on the person
says a `blocker`, and the list carries it until an operator line answers in its thread. Nothing on
this list is ever answered by typed chat text. A `board` item's door is the seat board's own answer
route (`docs/remote-control.md`, the seats), the same act the TUI's question card performs on the
row: the row's words and the question, and the reply lands on that one edge.

### `GET /v1/attention/events`

IS. Owner-only, route name `attention.events`. An SSE stream of the same list: `event: attention`,
`data` the whole body of `GET /v1/attention`, once when the stream opens and again whenever `items`
or `errors` differ from the last one sent; a keepalive comment every 15 s while they stand still.
The stream recomputes the list every 2 s (`attention::STREAM_TICK`): the rooms fan lines out, a
board reaches the store from a bridge's sweep and a card is a daemon's, so there is no one signal
to wait on. The push is a level, not a delta - a client tells new from gone by `id` - so a lost
event costs nothing past the next. The list is this box's; a hub's merged list is not built
(`docs/design/attention-inbox.md`).

The operator secret stands for an owner on the list and on this route, and nowhere else
(`auth.md`, the operator secret): the TUI's `alt-w` presents it, since a terminal on the box has
`head-api.json` and no token line.

## PROPOSED

1. **A `cards:answer` scope that does not imply `sessions:read`.** Today any token that may chat may
   answer a card, and answering a permission card is the highest-privilege act in the system. It
   should be its own scope, and `GET /v1/cards` should be readable by a token that may answer, since
   a card cannot be answered without being seen. `auth.md` has the table.
2. **No scope for value cards except an explicit one.** A token that can type into a `sudo` prompt
   can run anything on the box. PROPOSED: `secrets:write`, granted to no client by default, and never
   to a browser-based one. `OPEN-QUESTIONS.md` Q3.
3. **A card's own expiry in the list.** A decision card carries no deadline; a value card carries
   `deadline_ms`. PROPOSED: every card carries the moment it stops being answerable, so a phone
   notification that arrives late says "this is closed" instead of sending a `409 stale`.
4. **The push as a signed webhook.** The notify POST is authenticated by a shared bearer today.
   PROPOSED: an HMAC over the body with a per-subscription secret and a `X-Letibot-Delivery` id, so
   a receiver can verify and deduplicate without trusting the transport. This is a small change and
   it is the standard shape; `OPEN-QUESTIONS.md` Q20.
