# Cards and asks

A card is a decision the session is parked on, waiting for a person. This is the whole surface for
reading them and answering them, including the value asks (passwords and keys), which have their own
route for one reason: an option number is not a password.

## What a card is

IS. On L1 a card is an `OpenDecision` or an `OpenSecretAsk` in the snapshot
(`crates/sessionlog/src/view.rs::OpenDecision`, `::OpenSecretAsk`). head-api shows a session's own
cards and the board questions relayed onto it, and nothing else: a child's card and a peer's are the
TUI's alone (`crates/bridge/src/head_api.rs::owner_of`).

| kind | `owner` | `req_id` prefix | is |
|---|---|---|---|
| `permission` | `session` | `adj-` | the session wants to do something the point does not allow unasked |
| `question` | `session` | `q-` | the session asked a question with options |
| `sudo`, `secret` | `session` | `secret-` | a value ask: `sudo`'s password, an `ssh` passphrase, a key `letibot-secret` was asked for by name |
| `question` (relayed) | `board` | `relay-ask:` / `seat-ask:` | a board question posed onto this session; the row also carries `seat` (the asking seat's printed handle `name@box`), `seat_id` (the raw id its board is keyed by) and `board_row` |
| `mode` | `session` | `<head>:<request>` | a mode confirmation this server posed. Listed from this server's own record; the daemon never poses one in front of a `remote` head |

`kind: "text"` (a plain value, shown unmasked) is a dock kind head-api has no ask for, so `masked` is
never said to be `false` (`fixtures/head_api/README.md`, `::value_kind`).

`req_id` is the card's key and a client treats it as opaque. Its prefixes are pinned by the golden
normaliser, which keeps the prefix and replaces the rest
(`crates/bridge/tests/support/golden.rs::id_placeholder`). A question's number is a sequence over
the whole daemon, a relay's hash is its ask's, a value ask's number is per session, and a mode
confirmation's two halves are one connection's own counting (`fixtures/head_api/README.md`,
placeholders).

## Reading cards

IS. `GET /v1/cards?model=<model id>` (`crates/bridge/src/head_api.rs::cards_route`, `::dock_cards`).
`model` is required: absent is `400` with the OpenAI error shape. Rows are oldest first, and both
kinds are in the one list; a mode confirmation comes last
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
  (`fixtures/head_api/README.md`, `::card_json`).
* A board card's `title` says whose it is: `"Board question from letibot@lab2x1"`
  (`::card_title`).
* A card the gate asked an oracle about carries `advice`: `{consulted, would, by, basis, cites,
  unsure, latency_ms}` (`::advice_contract`). Absent otherwise.

A value card:

```json
{"req_id":"secret-…","kind":"sudo","masked":true,"title":"sudo wants a password",
 "body":"…","choices":[],"free_reply":false,"created_ms":…,"deadline_ms":…,
 "waiting":1,"owner":"session"}
```

`waiting` is how many programs wait on the value. `key`, `keep_ms`, `host` and `for_what` are
present only when the ask carried them (`::value_card_json`). `deadline_ms` is when the program
waiting on the value gives up.

**No row ever carries a value**, under any key, and head-api holds no copy of one to write: the
answer goes on one frame to the program waiting for it (`::value_card_json`,
`fixtures/head_api/README.md`).

## Answering a decision

IS. `POST /v1/cards/answer` with `{"model","req_id","choice":<1-based>,"pattern"?:"<glob>"}` or
`{"model","req_id","text":"…"}` (`crates/bridge/src/head_api.rs::cards_answer_route`). `model` and
`req_id` are both required; `choice` and `text` together are `400`.

| answer | outcome |
|---|---|
| right choice on an own question mid-turn | `200 {"answered":true,"follow":true}`; the turn carries on and `follow: true` tells the client to open a follow-on completion (`fixtures/cards-answer-200.json`) |
| right choice on a board question | `200 {"answered":true,"follow":false}`; the answer lands on the asking seat's row (`fixtures/cards-answer-board-200.json`) |
| `allow_always` with a `pattern` on an own card | `200`; the trimmed glob becomes the rule (absent or empty takes the choice's `rule`) (`fixtures/cards-answer-always-200.json`) |
| `pattern` on any other choice, or on a question | `400 pattern_not_allowed`, the card stays open (`fixtures/cards-answer-pattern-400.json`) |
| `allow_session`, `allow_always` or a typed `pattern` from a token without `owner`; choice 1 of a `mode` card from one | `403 {"error":"not_owner","code":"not_owner","message"}`, the card stays open (`::not_owner_answer`) |
| `choice` outside `1..=choices.len()` | `400 choice out of range`, the card stays open (`fixtures/cards-answer-400-out-of-range.json`) |
| `text` on a permission card | `400` |
| the `allow_always` rung of a board card | `400` |
| a card that is gone or already answered, or whose session is no longer exposed | `409 {"error":"stale","code":"card_expired"}` (`fixtures/cards-answer-409-stale.json`, `card_expired`) |
| a value card | `400 use_secret_route`, and the card stays open (`fixtures/cards-secret-400-answer.json`) |
| a chat message | answers nothing (`fixtures/head_api/README.md`) |

`code: "card_expired"` is the stable key for "this card is no longer open": a client locks the card
and re-reads `GET /v1/cards`. It was added beside the flat `error` word, which stays, so a client
that matches `stale` still works. The other `409` on this route, the daemon's refusal of a mode
consent, carries no `code`, and that card stands.

A question answered with `text` is the head's `Reply…` row: the words go back as the person's own
answer, with no option index (`crates/sessionlog/src/question.rs::QuestionAnswer`).

## Answering a value ask

IS. `POST /v1/cards/secret` is the only door a value card is answered at
(`crates/bridge/src/head_api.rs::cards_secret_route`). Any token whose line reaches the session may
use it.

| body | answer |
|---|---|
| `{"model","req_id","value"}` with a helper waiting | `200 {"accepted":true}`, and the program waiting on the helper channel gets exactly that value (`fixtures/cards-secret-200.json`) |
| the same after the helper's connection went away while its card stayed open | `200 {"accepted":false}`: nothing took the value (`fixtures/cards-secret-200-late.json`) |
| `{"model","req_id","refuse":true}` | refuses it, this command only |
| the card no longer open | `404 stale` (`fixtures/cards-secret-404-stale.json`) |
| both `value` and `refuse`, or neither | `400`; the ask stays open (`fixtures/cards-secret-400-both.json`, `-400-neither.json`) |
| a value over 1024 bytes (`SECRET_VALUE_MAX`) | `400 value_too_long`, and the reply does not echo what was sent (`fixtures/cards-secret-400-too-long.json`) |

Three properties worth stating as contract, because they are the reason this route exists apart:

1. **Masked.** No list, fence, push, log line or error body carries a value
   (`fixtures/cards-list-secret.json`, `fixtures/notify-secret-card.json`).
2. **Never stored.** head-api holds no copy. The value crosses one frame to the waiting program.
3. **One-shot.** The ask settles when the value lands or is refused; a second attempt is `404 stale`
   (`fixtures/cards-secret-404-stale.json`). `POST /v1/cards/answer` on a value card is refused by
   name so the two routes cannot be confused by a client that got it wrong.

The settle is published as `SessionEvent::SecretSettled {req_id, given, by}`
(`crates/sessionlog/src/event.rs`); a refusal and a helper that had given up are both `given: false`,
and only a value is reported as an answer (`::watch_session`).

`SECRET_SETTLE_PATIENCE` is 1 s: the settle is published the instant the frame is handled, so this
bounds a round trip, not a person. When nothing settles inside it the answer is still
`accepted: true`: the card was open when it was checked and the frame was sent (`::secret_settled`).

## Cards in the stream, and the push

IS. Only an own card is written into a completion's text, as one `letibot-card` fence that ends the
stream there; the dock lists and answers both halves, and the push carries both
(`fixtures/completion-own-question.sse`, `fixtures/completion-board-seat-ask.sse`).
A board question relayed onto the session puts **no card in the text** and the stream carries on to
the turn's reply (`fixtures/completion-board-seat-ask.sse`).

With a notify URL configured, head-api keeps one watch head on every exposed session
(`::start_background`, `::WATCH_IDENTITY`). A card raised while no completion is attached is posted to
that URL, once per label it goes to (`auth.md`, "The owner bit"; `docs/remote-control.md`, "Waiting
cards reach LibreChat"):

* `{type: "card", label, session_id, model_id, title, decision_id, req_id, markdown, aliases, owner}`
  where `markdown` is exactly the card block a completion would stream and `label` is the token label
  the post is for. `req_id` and `decision_id` are the same id. A board card adds `seat`, `seat_id` and
  `board_row` (`::Server::notify_card`, `fixtures/notify-card.json`, `fixtures/notify-board-card.json`,
  `fixtures/notify-secret-card.json`).
* `{type: "resolved", label, session_id, model_id, title, decision_id, req_id, note, aliases,
  owner}` when the card was answered at another head, `note` being `"answered in a terminal head"`
  or `"this card is no longer open"` (`fixtures/notify-resolved.json`). An answer from the very
  account the card was announced to sends no resolved notice (`::Server::watch_answered`).
* Sent with `Authorization: Bearer <notify secret>`; retried on a transport failure, a
  `408`, a `429` or a 5xx, and on no other 4xx. Five attempts, the first wait 500 ms, doubling, at most
  8 s (`::Notifier::post_once`, `::NOTIFY_ATTEMPTS`, `::LONGEST_BACKOFF`).
* The secret and the value never appear in a log line, a startup line or an error.

A client that wants the current set refetches `GET /v1/cards` by `req_id`; the push is a hint, not a
delta.

## Mode consent

IS. `POST /v1/sessions/{model}/mode {"mode":"allow-all"}` cannot be granted on a program's
word: the answer is `202 {"pending_card": "<req_id>"}` and the daemon puts the card in front of a
terminal's head only (`crates/bridge/src/head_api.rs::ask_allow_all`,
`fixtures/mode-202-consent.json`). The dock lists that ask as a `"kind": "mode"` card of this
session's, from this server's own record (`::consent_json`).

Answering it from the dock sends `ModeConsent` (`::consent_answer`):

* the daemon refuses a program's consent: `409` with the daemon's own sentence, and the card stands;
* a daemon that did let this head answer: `200 {"answered":true,"follow":false}` and the dock's copy
  is settled;
* `text` instead of `choice`: `400`; no `choice`: `400`;
* no answer within `VERB_PATIENCE`: `502`, and the card is still open.

A person's answer at a terminal, or a newer ask superseding it, settles the dock's copy through
`ServerFrame::ModeSettled`, which a watch sees although the card was never posed in front of it
(`::settle_when_asked`). With no settle inside 150 s (`::CONSENT_SETTLE_PATIENCE`) the dock drops its
copy.

## Waiting on the operator: `GET /v1/attention`

IS. Owner-only. Everything on this box waiting on a person, oldest first:
`{"items":[…],"errors":[…],"box","as_of_ms"}`. Each item has `kind`, a stable `id`, `since_ms`
(0 when unknown), `title`, `body` and `answer` - the door that answers it.

| `kind` | `id` | from | `answer` |
|---|---|---|---|
| `card` | `card:<req_id>` | the open cards of every exposed session that is asking or running, each card once; `card` is the row `GET /v1/cards` would give, `model` the session to answer it in | `card`: `POST /v1/cards/answer` |
| `blocker` | `blocker:<room>:<seq>` | a room `blocker` line (the newest 200 of each room and `dm`, under a week old) that no operator line has answered in its thread; `seq`, `room`, `author`, `to` | `room`: `POST /v1/rooms/{room}/messages` with `thread` |
| `board` | `board:<seat>:<hash>` | a board row's operator question no card carries yet; `seat`, `seat_id`, `options` (`title` is the row's words, `body` the question) | `seat`: `POST /v1/seats/{seat_id}/todos/answer` with `content` the title and `question` the body |
| `notice` | `notice:<session>:<code>` | provider trouble still standing on a session | `none` |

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

## PROPOSED

1. **A `cards:answer` scope that does not imply `sessions:read`.** Today any token that may chat
   with a session may answer its cards: an owner's with every rung, any other once per card.
   Answering a permission card is the highest-privilege act in the system. It should be its own
   scope, and `GET /v1/cards` should be readable by a token that may answer, since a card cannot be
   answered without being seen. `auth.md` has the table.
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
