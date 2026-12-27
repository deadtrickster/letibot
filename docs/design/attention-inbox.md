# One attention list: the inbox

Status: built on `pk/…/idea-attention-inbox-2`. The list itself IS (`GET /v1/attention`,
`docs/protocol/cards-and-asks.md`); this note is the design of its stream, its deep-link targets
and the TUI's key to it, and the reason each is where it is.

## What holds today

What needs the operator lives in three places, each with its own door:

| need | where it waits | how it is answered |
|---|---|---|
| a permission, a question, a value ask | the card in front of a session's head | the card (`Answer`, `AnswerQuestion`, a secret frame) - an explicit act on that card |
| a seat stopped on the person | a `blocker` line in a room | an operator line in its thread |
| a board row waiting on the operator | the board (`needs: operator`) | the row's question card, or `POST /v1/seats/{id}/todos/answer` |

`GET /v1/attention` (`crates/bridge/src/head_api/attention.rs`) already reads all three on this
box into one list, oldest first, with provider trouble standing on a session beside them. It is a
snapshot: a client that wants to know when it moves polls.

The TUI has no list across sessions. `App::attention_now` (`crates/tui/src/app/attention.rs`) is
one session's - the cards in front of it or put away, its secret, its subagents, its board's
questions - and it drives a notification, not a screen. The rooms pane knows the blockers, the
todos pane knows the boards, the session list knows which sessions are `asking`; nothing puts
them on one screen.

## Why head-api is the list's one home

One daemon per folder, so a box has many daemons, and a TUI head is attached to ONE of them. Its
daemon can list its own sessions' cards; it cannot see another folder's. head-api can: it reads
the store and every daemon's run directory (`fleet::head_rows`), attaches a head to each asking
session to read its open cards, and holds the operator seat on the room coordinator. That is why
the list is computed there and nowhere else (I36, one mechanism per job): a TUI list built from
the TUI's own sources would be a second computation of the same list that could not see another
daemon's cards, and the two would drift.

So the TUI is a client of the list, like a chat or a phone. It does not recompute it.

Answering does not move. The list is a read, the stream is a read, and a push that opens a place
opens it: the card is still answered only by the act on that card, a blocker by the operator's
line in its thread, a row by its question. Nothing here answers anything by being looked at.

## The wire: additive keys only

Each item of `GET /v1/attention` gains two keys. Nothing else on the item moves.

```json
{
  "kind": "card", "id": "card:<req_id>", "since_ms": 1766800000000, "age_ms": 184000,
  "title": "bash: cargo test", "body": "…", "answer": "card",
  "session": "s-…", "model": "fix-the-gate", "from": "fix the gate", "card": {…},
  "target": {
    "kind": "card", "session": "s-…", "card": "<req_id>",
    "room": null, "seq": null, "seat": null, "row": null, "box": "lab2x1"
  }
}
```

- `age_ms`: `as_of_ms - since_ms`, or `null` when `since_ms` is 0 (a board row carries no
  moment). A client that already computes it from `since_ms` may keep doing so.
- `target`: the one object a push opens. Its keys are closed and always present, `null` for the
  ones the kind does not use, so a client never branches on which key happens to be there:
  - `card`: `session` (the session to open) and `card` (the `req_id` of the card to put in front);
  - `blocker`: `room` and `seq` (the line; its thread is where the answer goes);
  - `board`: `seat` (the seat's stable id) and `row` (the row's words; the question is the item's
    `body`, which with `row` is what the answer route takes);
  - `notice`: `session`.
  `kind` repeats the item's `kind` and `box` names the box, so a hub can hand a target on without
  its client reading the item.

`Target` is one Rust type, `letibot_wire::attention::Target` (`crates/wire`): head-api
serialises it into the item, the TUI deserialises the item's `target` with it, and a round-trip
test holds the two together. Its TypeScript table for letichat is left to the letichat package
(`crates/wire/src/contract.rs`'s `Described`), which regenerates the two `generated/` files with
cargo; this box has none.

### `GET /v1/attention/events`

Owner-only, route name `attention.events` (`ROUTE_NAMES`). An SSE stream of the same list:

- `event: attention`, `data` the whole body of `GET /v1/attention` (`items`, `errors`, `box`,
  `as_of_ms`): once when the stream opens, then again whenever `items` or `errors` differ from
  the last one sent. A keepalive comment every 15 s, as on `/v1/rooms/events`.
- The push is a level, not a delta: a client diffing by `id` knows what is new and what is gone,
  and a client that lost an event is whole again at the next one. It costs a few KB per event.
- The stream recomputes the list on a 2 s tick. The three sources have no change signal in
  common: the rooms fan out lines, the boards reach the store from a bridge's sweep, a card is a
  daemon's. `/v1/seats/events` reads the store once a second for the same reason. Each tick is one
  `GET /v1/attention`, which attaches a head to each asking session and lets a stuck daemon cost
  its own cards (`CARDS_PATIENCE`), never the stream.
- Not here: the hub. A hub's `attention` across its boxes is a merge of per-box lists and follows
  the pattern of `GET /v1/models`; this package lists THIS box, as the GET does.

### The operator secret on the attention routes

The TUI on the box has no token line. It has what `/login chat` has: `head-api.json` in the data
directory, mode 0600, with the operator secret. On the two attention routes only, a bearer equal
to the operator secret is an owner (constant-time compare, the same `same` the operator routes
use), under the label `operator`. Nothing else moves for the secret: `/v1/rooms` with it is still
`401`, and the five `/v1/operator/*` routes still take it and nothing else. The rule is narrow on
purpose: the secret is the operator at a terminal on this box, and these are the two reads a
terminal's inbox needs.

## The TUI: `alt-w`

`alt-w` opens the inbox (`Surface::Inbox`), a full-body list like the conversation search's:
one stop per item, oldest first - `kind · age · title — from`, the ages padded to the widest of
the list so the titles start at one column - then one faint line per `errors` entry, then the
clock (`the list as of HH:MM`). The keys are the key bar's alone: the pane does not repeat
`enter opens …` or `esc closes`. `alt-h` is this session's waiting line folded away; `alt-w`
is what waits on the whole box. `w` is free among the alt letters (`keys/mod.rs`, and the
decoder in `keys/input.rs`) and reads as *waiting*. The key bar names it - `alt-w inbox`, ranked
last before `/help`: the bar drops whole chords from the right and the index has to stay on it
(R29's remedy rule), so the inbox is the chord a narrow bar gives up first, the bar is whole
from 244 columns, and the 80-, 120- and 200-column pictures in `tests/data/hint-fit.txt` are
unchanged. The help lists it after `alt-d`.

Enter opens the place the item's `target` names, and the screen closes:

| kind | this head | another session of this daemon | another daemon |
|---|---|---|---|
| `card` | the card in front (a put-away one comes back; a todo row's card opens by its words) | `Switch` to it: its snapshot carries the open decision | the attach command, said on the notice line |
| `notice` | nothing to open: the row says so | `Switch` to it | the attach command |
| `blocker` | the rooms pane, on that room | - | - |
| `board` | that seat's relayed question card if this session holds one on its line, else the todos pane | | |

Nothing on the screen answers anything. Enter on a card puts the card in front of the person;
the answer is still the key they press on it.

The list is read from head-api over HTTP on a thread of its own, the shape of the model check
(`app/reach.rs`): `App::open_surface` starts a read, `Driver::tick` collects it
(`App::poll_inbox`, never waiting on it), and while the screen is up it is read again every 5 s -
a card answered at a chat, a blocker answered in the TUI's room pane, a row settled from a phone.
The source is behind a function pointer as the reach probe is, so a test answers without a
network. With no `head-api.json`, or no server at its address, the screen says the `/login chat`
sentence (`no head-api is running on this box: …`) and lists nothing - never an empty list a
person could mistake for a quiet box.

What the TUI cannot do from the list: switch to a session of another daemon. The row names the
attach command, the same string a fleet row's Enter says (`FleetRow::attach_command`).

The screen's rows are cut by the pane, inside its own width and with an ellipsis (`trim_to`): the
title after the kind and the age, the body against the room name it came from, an error line and
the footer. Two pictures pin the whole frame, `tests/data/inbox-80.txt` and `inbox-200.txt`
(80x24 and 200x60 - the reflow gate's own sizes), over a session title and a room name long
enough to be cut at 80 and whole at 200; the reflow gate draws the same list as its `inbox` row
(`tests/reflow.rs`), at all seven of its sizes.

## Steps

One commit per step, the tests red before the code (one red commit held the tests, and was folded
into the steps once the red counts were in):

1. `target` and `age_ms` on every item, `Target` in `letibot_wire`, one type head-api writes and
   the TUI reads; `crates/bridge/tests/head_api.rs::an_attention_item_names_its_age_and_the_place_it_opens`.
2. `GET /v1/attention/events`, and the operator secret as an owner on the two routes;
   `the_attention_stream_opens_with_the_list_and_speaks_again_on_each_change`,
   `the_operator_secret_is_an_owner_on_the_attention_routes_alone`.
3. `alt-w` and the screen, `crates/tui/src/app/inbox.rs`; `crates/tui/src/app/tests/inbox.rs`.

## Left, and why

- The hub's merged list (above).
- The TS table and the regenerated `generated/` files: letichat's package, which has cargo.
- A push from the TUI's own session (`attention_now`) is untouched: it is a notification, and the
  inbox is a screen; one does not replace the other.
