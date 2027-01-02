# The seats list: what the letichat staging mock must learn

The head-api goldens in `crates/bridge/tests/fixtures/head_api/README.md` are the contract that
mock replays. `seats-list.json` was regenerated for `ik/seat-presence-truth` (2026-12-30) and again
here, for `closed`: the fork's `test_seats_shape.py` asserts each row's key set equals the golden's,
so the mock gains the key on the same day it re-syncs the golden. This note is that diff in words,
for the letichat side, which lives in another repository.

Nothing was renamed or removed, so a mock that learns nothing still parses. What it misses is the
row set: it keeps showing the room's own machinery and seats nobody has heard from in a week.

## The keys a `GET /v1/seats` row gained

| key | when drawn | what it says |
|---|---|---|
| `infra` | every row, `true`/`false` | the row is the room's own machinery: the coordinator's session `s-room-<box>` or one of the agents it dials in for a tag (`s-room-<box>-<slug>`), or a review queue's seat `s-gatekeeper-<project key>` or one of its reviewers (`…-sub-N`). Nobody started these and nobody chats with them. |
| `children_count` | every row, a number | how many sessions this one started. In the regenerated fixture the session seat carries `1`: its subagent, which is itself a row only under `?all=1`. |
| `gone` | every row, `true`/`false` | nothing has been heard from the seat for 24 h and it is not in a turn - **or** nothing has EVER been heard from it and its process is not up, which is the seat that died before it had a state to leave behind. A seat that is connected and has never been measured is not gone: absence of a measurement is not an age. |
| `closed` | every row, `true`/`false` | the session behind the row is CLOSED: the daemon that owns the tree no longer holds it, so this is a package that finished and whose row the roster keeps for a day because the work is there to read. A seat the tree says nothing about - a bridge, a guest, a queue seat, another box's seat, or one too new to be on the row yet - is not closed. The socket does not overrule it: one outlives the session it carried until the next ping fails, and a finished package with a socket still up is exactly what a listing must not offer. |
| `parent` | only a row that has one | the seat id of whoever started this session, spelled exactly like `id` (`<box>/s-…`), so a child row joins its parent's row with no lookup. On the `?all=1` subagent rows too. |
| `operator_cards` | only when there is at least one | how many of the operator's cards the seat is sitting on. A count, never their contents. |

The four always-drawn ones land between `says` and `project`, which is where the fixture shows
them: the Claude Code seat with `"infra":false,"closed":false,"children_count":0,"gone":false`,
the session seat with `children_count: 1`.

## The rows themselves: the default list is now the seats a person works with

`GET /v1/seats` without `all` drops every row with `infra: true`, every row with `closed: true` and
every row with `gone: true` - the three verdicts, and ONE question decides them
(`letibot_room::seat::SeatVerdicts::chatable`), so no listing keeps a shorter list of its own.
`?all=1` answers the whole roster exactly as before, packages and infrastructure included. Nothing
is deleted from the route and no seat is forgotten: one that reports again is listed again on the
next call, and a DM still reaches a `gone` or a `closed` seat.

A fold is therefore `parent` → the parent's `id`, with `children_count` as the badge, and the
default list needs no filtering of its own. A closed package keeps its `parent` and keeps counting
into that badge, so finished work folds under the seat that started it instead of vanishing.

## The same fold on `who` and on the roster rows a head draws

The coordinator's `who` - what `room_who`, `GET /v1/rooms/who` and the room CLI read - folded
nothing, so eight `s-room-<box>` rows, five gatekeepers and a seat idle for 130 hours were listed as
live chat targets. It folds all three now, on the one predicate and the same 24 h bound
(`letibot_room::seat::GONE_AFTER_MS`, which `GONE_AFTER` above is read from), so one seat cannot be
live on one list and folded on another. No bridge changed: the fold is in the one place all three
read through.

Four verdicts ride the roster rows a head draws (`letibot_room::chat::Presence`, the `rows` of a
`{"type": "roster"}` reply), each `false` when absent, so an old head ignores them and a new head
against an old coordinator behaves as it does today:

| key | what it says |
|---|---|
| `infra` | the row is the room's own machinery: its coordinator session `s-room-<box>` (or an agent it dials in for a tag), or a review queue's seat `s-gatekeeper-<key>` or one of its reviewers |
| `gone` | nothing has been heard from the seat for 24 h and no turn is in flight; a seat with no process and nothing ever measured is gone too, and a connected seat with no measurement is not |
| `closed` | the tree no longer holds the session behind the row: the package finished, and only its row is kept, for a day |
| `package` | a top-level session a seat started rather than a person — the tree row has a parent or a `starter`; a bridge is never one |

A head cannot derive `gone` for a seat on another box: the instant of a failed model call lives in
the state the coordinator forwards and nowhere a head reads, so a seat that stopped a week ago
went on being offered. That is why the verdict rides the row instead of being re-derived by each
reader.

The head-api route over that `who` spells the same verdicts now, so a chat that reads the HTTP route
folds what the room folds: every row of `GET /v1/rooms/who` carries `infra`, `gone`, `closed`,
`package` and `children_count`, and `parent` where this box's store names one — the keys
`GET /v1/seats` spells, spelled the same way, so one seat answers alike on both routes. `?all=1` on
`who` answers the rows the default list folds out, exactly as it does on `seats`; a client with a
"show all" of its own has something to ask for.

`package` is on the row for the same reason and folds nothing: a package answers a DM, so the seat
lists stay as they are. It is there for a room whose membership is only the seats a person started
— it cannot tell a package from an id, and the tree row holding the answer is on another box than
the one reading.

The head's member column, its `N here` count and its `@` offer all read the verdicts: a folded row
is neither listed nor offered, and the roster key (`z`) lists everything the room knows. Each reader
keeps exactly one rule of its own on top of the shared fold - the column also wants a socket up, and
the `@` offer does not: a member who is merely not connected is still offered at `@`, marked `away`,
because it may be back in seconds, while the room's machinery and a finished package are never
offered at all.

## The names changed shape, not the keys

A seat that never announced its own name is called by the tree it works in — the last segment of
its workspace, the package's own name — before its title and before the tail of its session id. A
package reads as `decode-tolerant-rows@lab2x1` instead of a hex tail nobody can address or read.
Subagent rows do the same, falling back to the title and then to the id's tail. `name`, `who`,
`kind`, `box` and `id` keep their shape.

Presence (`state`, `can_act`, `says`, `until_ms`, `error`, `waiting_on`) keeps its shape too. Two
of its sentences moved: an operator card that is open while no turn is parked on it is no longer
`waiting` — the state stays what the facts say and the card rides at the end of `says` (`· the
operator's approval`) and in the count above — and a bridge whose facts ride a slow poll declares
its own staleness window, so a live Claude Code seat is no longer read as a sensor that went dark.

## Where it is in this tree

`crates/bridge/src/head_api/seats.rs` (`GONE_AFTER`, `seat_is_gone`, `listed_by_default`, `seat_row`,
`session_label`), `crates/bridge/src/head_api/capability.rs` (`add_to`, `add_wall`), and
`letibot_room::lease::is_room_infrastructure` for `infra` - the coordinator's sessions and the
review queue's seats, which is what `is_coordinator_session` alone was not. The regenerated fixture
is written by running the seats test with `UPDATE_FIXTURES=1`; the golden test fails on the first
byte that differs, so the file and this note cannot drift silently.

For `who` and the roster rows: `crates/room/src/seat.rs` (`GONE_AFTER_MS`, `silent_for_a_day`,
`SeatVerdicts::chatable` - the one fold - and `SeatView::is_gone`), `crates/room/src/chat.rs`
(`Presence`, `Presence::verdicts`, `Presence::chatable`), and `crates/room/src/server.rs`
(`roster_rows` reads `closed` off the tree's `live`, `roster_of` derives the three verdicts once,
`who_rows` folds on them). The HTTP `who` route reads them off the same rows
(`crates/bridge/src/head_api/rooms.rs`, `who` and `seat_row`) and adds the tree's two keys in
`crates/bridge/src/head_api.rs` (`rooms_who_route`, `add_tree_keys`), from the same store
`GET /v1/seats` counts children in. On the head side: `crates/tui/src/app/rooms.rs`
(`Member::chatable`), `crates/tui/src/ui/panes/rooms.rs` (`ordered`, `member_column`) and
`crates/tui/src/app/chat_input/mod.rs` (`room_completer`).
