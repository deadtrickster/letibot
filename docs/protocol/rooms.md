# Rooms

The box's chat, as head-api exposes it. The room coordinator itself is L2 and is documented in
`docs/room.md`; this file covers what a remote client may see and do, and the one thing a remote
client must understand before it posts anything: **a line said through head-api is said as the
operator**.

## The seat

IS. The TUI's room pane reaches the room through its daemon's operator seat. head-api has no daemon
of its own and the rooms are not one session's, so it opens that same seat itself and speaks with the
operator's voice (`crates/bridge/src/head_api/rooms.rs::Rooms`). Names below without a path are items
of that file.

The seat is authenticated by a token, not by a scope: the coordinator mints 32 random bytes at start
and writes them to `<socket>.token` (mode 0600) beside its socket, and grants `seat: operator` only
to a `hello` presenting them. The socket is the user's own (0600) and the kernel's peer uid is
checked at accept (`docs/room.md`, "Identity, seats and the operator"). head-api presents them in
`::Rooms::link` (`Client::connect_marked(socket, Speaker::top_level(OPERATOR), host_key(),
Seat::Operator, wake, on_mark)`).

Consequences, all of them IS:

* A posted line's `author` and `kind` are `operator`, whatever the body says
  (`::Rooms::say_with`).
* A chat reads exactly what the operator reads: every room the operator seat may read
  (`::Rooms::list`).
* No body field can name another author. The room takes author and kind from the connection, never
  from the request (`docs/room.md`, "Identity, seats and the operator").

## Routes

IS. Every one is behind the owner gate (`crates/bridge/src/head_api.rs::require_owner`), and every one
answers for the **box**, not for one session.

| route | answers | golden |
|---|---|---|
| `GET /v1/rooms?read=<room>:<seq>,…` | `{"rooms":[{"room","members","last_seq","unread","kind","project","label","last_ts","archived_ms"?,"unread_since_read"?,"read_seq"?}]}`; `dm` is not on the list, it is read by name | `rooms-list.json` (`rooms_list_route`, `Rooms::list`, `room_row`) |
| `GET /v1/rooms/read` | `{"marks":{"<room or dm:peer>":<seq>}}`, the caller's stored read marks | `head_api/read_marks.rs` |
| `POST /v1/rooms/read` `{"marks":{…}}` | the same, after each given mark moved forward (never back) | `rooms_marks_route`, `Marks::advance` |
| `GET /v1/rooms/who` | `{"you","seats":[{"name","id","seat_id","kind","connected","project","label","doing","box","project_name",…}]}`, the room's `who`; `project` is the room key, `project_name` the project (`GET /v1/projects`) | `Rooms::who`, `seat_row` |
| `GET /v1/rooms/announcements` | `{"announcements":[{"room","seq","by","ms","author","ts","text"}]}`, every pinned `announce`, newest pin first | `Rooms::announcements`, `announcements_of` |
| `GET /v1/rooms/{room}/messages?since=&last=&thread=` | `{"messages":[…],"last_seq"}`, oldest first | `rooms-read.json` (`Rooms::read`) |
| `POST /v1/rooms/{room}/messages` `{"text","to"?,"thread"?,"kind"?,"attachments"?}` | `201 {"seq":<the line's seq>}` | `rooms-post-201.json` (`rooms_post_route`, `Rooms::say_with`) |
| `GET /v1/rooms/{room}/pins` | `{"pins":[{"seq","by","ms","author","ts","text","say"}]}`, newest pin first | `head_api/marks.rs`, `pins_json` |
| `POST /v1/rooms/{room}/pins` `{"seq","on"?}` | `{"room","seq","pinned":true\|false}`; `on` defaults to `true`, and `false` unpins | `Rooms::pin` |
| `POST /v1/rooms/{room}/reactions` `{"seq","emoji","on"?}` | `{"room","seq","reactions"}` | `Rooms::react` |
| `GET /v1/rooms/{room}/search?q=&last=` | `{"messages":[…],"last_seq"}` | `Rooms::search` |
| `POST /v1/rooms/blobs`, the raw file with `X-Filename` | `201 {"id","mime","name","bytes","w"?,"h"?}`, what a line's `attachments` names | `rooms_blob_upload_route` |
| `GET`, `HEAD /v1/rooms/blobs/{id}` | the file's bytes, `ETag` and an immutable cache; no `Range` | `rooms_blob_route` |
| `GET /v1/rooms/events` | an SSE stream: one `message` event per line said in the operator's rooms, `data` being one row of the shape below with its `room` and `say`, and one `mark` event per pin or reaction. Keepalive every 15 s | `rooms_events_route`, `mark_event` |

A room row carries the badge numbers and the names a person knows the room by: `kind` (`host` or
`project`), `project` (the key, empty for `host`), `label` (the project's folder name, empty for
`host`), and `last_ts`, the `ts` of the newest line (0 when empty). `archived_ms` is present only on
an archived room.

`unread` is the operator principal's cursor, one cursor for every room. A chat that wants a count
per room since it last read that room sends its own marks: `read=<room>:<seq>` pairs, comma
separated, each split on its last `:`. Every room a mark names gets `unread_since_read`, the lines
after that `seq` not said by `operator`, capped at 100, and `read_seq`, the mark it counted from.
A pair that does not parse is skipped.

The server also keeps marks, per token label, so a phone and a desktop on one account count from the
same place: `POST /v1/rooms/read` is the ack a chat sends when a line is on screen, and `GET
/v1/rooms` counts from the later of the stored mark and a `read=` mark. A key starting `dm:` is the
chat's own (`dm:<peer>` per conversation, `dm:` its first-visit floor) and is stored but counted by
the chat. A mark never moves back. The book is `head-api-read-marks.json` beside the state file.

A `who` row's `name` is already the printed `name@box` handle, which is what `to` takes; `box` is
the host half of `seat_id`, empty when the seat has none.

### DMs

IS. A dm is a post to `dm` with `to`: `POST /v1/rooms/dm/messages {"text","to":"<seat>"}`. The
seat reads it in its own `dm`, and `GET /v1/rooms/dm/messages` reads it back with `to` set.

The seat routes' thread (`GET /v1/seats/{id}/messages`, `head_api/seats.rs`) is **the same room**:
it is `Rooms::read("dm", …)` on the same coordinator connection, with the rows filtered to the
lines between `operator` and the seat's own names (`in_thread`). A line said through either POST is
read by both GETs with the same `seq`, and the room has every seat's lines where the thread has
one seat's (`a_seats_dm_thread_and_the_dm_room_read_one_history`). The one way the two can differ:
a line addressed to a name the seat no longer answers to - a Claude Code bridge mints its handle
at connect - is in the room and not in the thread, because the filter knows only the seat's current
names.

A message row is the facts a line is drawn from (`::message_row`):

```json
{"seq":412,"ts":1766412345,"room":"host","say":"decision","author":"cc@letibot","kind":"external",
 "to":null,"thread":null,"text":"the gate is green","refs":[]}
```

`say` is the line's own kind as it was said (`post`, `fyi`, `ask`, `blocker`, `decision`,
`announce`), which is how a digest finds the `decision` lines. `room` lets a pushed row be filed into
its room without a refetch.

A line with files adds `attachments`. A read adds `reactions` and `pinned`
(`{"by","ms"}`) to a line that has them
(`::with_marks`), and a pushed line carries neither. A `mark` event is
`{"room","seq","pinned","reactions"}`: the line's whole state, with `pinned` the pin
(`{"by","ms","author","ts","text"}`) or `null`, and each reaction `{"emoji","count","by","mine"}`.

`kind` here is the **author's seat** (`operator`, `session`, `external`, `system`;
`crates/room/src/chat.rs::Seat`), not the `kind` a post may name: a `fyi` line reads back with
`kind: "session"` when a session said it.

### The room id in the path

IS. `{room}` is whatever the room is called: `host`, `dm`, or `project/<key>`. A project room's id
holds a `/` of its own, so the room is everything standing between `/v1/rooms/` and `/messages`,
percent-encoded (`project%2Fa156c9c34c8e`) or not
(`crates/bridge/src/head_api.rs::room_path`). `pins`, `reactions` and `search` read it the same way.

`<key>` is twelve hex characters of the SHA-256 of the project's canonical root
(`docs/room.md`, "Rooms").

### `kind` on a post

IS. The body's `kind` is one of the six named say kinds: `post` (the default), `fyi`, `ask`,
`blocker`, `decision`, `announce` (`crates/room/src/wire.rs::SayKind::NAMED`).
A word none of them names is refused **before a frame is sent**: `400 invalid_kind`, whose sentence
lists the six (`::kind_of`).

### Files on a post

IS. `attachments` is up to 4 blob ids, each a string or `{"id","name"}`, and `text` may be empty when
there is one. The server names each file in the line's text too, as a seat's own say does
(`crates/bridge/src/head_api.rs::room_attachments`). The upload takes one file of at most 8 MiB: a png,
jpeg, gif or webp picture, told by its bytes, or UTF-8 text named `.txt`, `.text` or
`.log`. It refuses with
`400 empty_body`, `413 blob_too_large` and `415 bad_mime`.

## Cursors: reading moves nothing

IS, and it is the property that makes a chat client safe to poll
(`docs/remote-control.md`, "The box's rooms").

* `GET …/messages` is the room's own `read`, so the operator's inbox cursor stands exactly where the
  TUI left it and the `unread` counts do not fall because a chat looked.
* A cursor **defaults to the head**, not to zero: `Chat::cursor` answers `self.cursors.get(id)` or
  `self.next` (`crates/room/src/chat.rs::Chat::cursor`), so a principal that has never sent
  `Request::Ack` reports `unread: 0` whatever the room holds. Only `Ack` moves it, and head-api never
  sends one - a read must not consume the operator's mail. The practical reading for a client: a
  fresh API seat sees the room's whole line but no unread badge, and the badge it sees belongs to the
  `operator` **principal**, which the TUI's own seat shares.
* The live stream is the one thing that does move it: the coordinator marks what it pushes to a
  non-session seat as seen, which is what it does to the TUI's seat when the same line is drawn there.
* A line posted through the API reaches every open stream too, **the poster's own included**: the
  room never pushes an author their own words back, and every stream here *is* the author
  (`::fan`).

`last` defaults to 200 in the room's own rule, `thread` returns the root and its replies, and
`before` is a seq for one page back (`docs/room.md`, "Requests"). head-api passes `since` (default 0),
`last` and `thread`, and always sends `before: null`
(`::Rooms::read`).

## The room's rules are the route's rules

IS. What the room refuses comes back as the room's own code and its own sentence, not head-api's
paraphrase (`::RoomError::reply`):

| room refusal | status | code |
|---|---|---|
| a line over the room's 4000-byte cap | 400 | `chat_too_long` (golden `rooms-post-400-too-long.json`) |
| a `to` that names nobody, a post the room will not take | 400 | the room's tag (`::refusal_code`) |
| a room no derivation would have written | 404 | `unknown_chat_room` (golden `rooms-read-404.json`) |
| a project room of another box | 404 | `not_your_room` |
| a room or a blob the coordinator does not know | 404 | `unknown_room`, `unknown_blob` |
| a pin or a reaction on a line that is not there | 404 | `no_message` |
| a reaction the room will not take | 400 | `bad_emoji` |
| no coordinator at the socket | 503 | `room_unreachable`, naming the socket, never an empty list a chat could mistake for a quiet box |

The 404 set is fixed by name in the mapping. A body that is not a JSON object, or has neither `text`
nor a file, is `400 invalid_request` before the room is asked anything. So is a post to `dm` with no
`to` and no `thread`: `400 dm_needs_to`.

## L2 underneath, in brief

IS, and only as far as head-api exposes it. Frames are one line of JSON, `Request` and `Response`
tagged by `type` (`docs/room.md`, "The contract"). The requests behind a read and a post are `read
{room, since, last, thread, before}` and `say {id, room, text, to, thread, refs, attachments,
kind}`. `id` is `head-api-<boot>-<n>`, one per post, so a frame the room replays is recognisable and
a restarted head-api never repeats an id. A repeated `(author, id)` inside a window of 256 requests
returns the first message and appends nothing (`docs/room.md`, "Requests").

`ROOM_PROTOCOL_VERSION` is 19 and the coordinator serves clients from `OLDEST_CLIENT` (11) up
(`crates/room/src/wire.rs`). A TUI head reaches the same coordinator through its daemon with
`ClientFrame::RoomChat {client_request_id, op}`, where `op` is the room `Request` as JSON, answered
by `ServerFrame::RoomChat {client_request_id, reply}`; `ServerFrame::RoomChatPushed` is the only
unsolicited chat frame (`docs/room.md`, "Through the daemon"). head-api does not use that door: it
has no daemon, so it dials the coordinator directly.

## PROPOSED

1. **A voice that is not the operator's.** This is the largest gap in the room surface for a
   multi-account box. Today any token with the owner bit can say a line in the host room and it is
   authored `operator`, exactly as the TUI's pane does. For a second person, a kid, or a phone app
   that is not the operator's own, that is not acceptable: it writes under a name the real operator
   owns. PROPOSED: `rooms:say` is granted only to a token whose principal has a **room identity**,
   and head-api connects as an `external` seat named for the principal (`docs/room.md`, "Identity,
   seats and the operator", already defines the `external` seat and its name rules) instead of as
   `operator`. A token that may only read gets `rooms:read` and no seat at all. `OPEN-QUESTIONS.md`
   Q2.
2. **`rooms:read` as a narrower seat.** Reading as the operator sees every project room, including
   ones a given person was never invited into. PROPOSED: a read seat is scoped the way an `external`
   is, by the project its `hello` names, and `GET /v1/rooms` lists what that
   principal may read rather than what the operator may.
3. **Refs on a post.** Files on a post and their upload route are IS (above). The room also takes
   `refs` (`docs/room.md`, "Requests"), and head-api sends none for a chat. PROPOSED: `refs` on the post
   body, so a phone app can say which row a line is about.
4. **`roster`.** `who` is exposed as `GET /v1/rooms/who` (IS, above). A room's own
   `roster {room}` (`docs/room.md`, "Requests") is not, so a chat cannot yet show who is in one room.
