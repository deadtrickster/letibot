# Rooms

The box's chat, as head-api exposes it. The room coordinator itself is L2 and is documented in
`docs/room.md`; this file covers what a remote client may see and do, and the one thing a remote
client must understand before it posts anything: **a line said through head-api is said as the
operator**.

## The seat

IS. The TUI's room pane reaches the room through its daemon's operator seat. head-api has no daemon
of its own and the rooms are not one session's, so it opens that same seat itself and speaks with the
operator's voice (`crates/bridge/src/head_api/rooms.rs:1-10`).

The seat is authenticated by a token, not by a scope: the coordinator mints 32 random bytes at start
and writes them to `<socket>.token` (mode 0600) beside its socket, and grants `seat: operator` only
to a `hello` presenting them. The socket is the user's own (0600) and the kernel's peer uid is checked
at accept (`docs/room.md:585-594`). head-api presents them at `rooms.rs:196-210`
(`Client::connect_as(socket, Speaker::top_level(OPERATOR), host_key(), Seat::Operator, wake)`).

Consequences, all of them IS:

* A posted line's `author` and `kind` are `operator`, whatever the body says
  (`docs/remote-control.md:660-666`, `rooms.rs:144-174`).
* A chat reads exactly what the operator reads: every room the operator seat may read
  (`rooms.rs:105-113`).
* No body field can name another author. The room takes author and kind from the connection, never
  from the request (`docs/room.md:580-583`).

## Routes

IS. All routes are behind the owner gate (`head_api.rs:3974-3984`) and answer for the **box**, not
for one session.

| route | answers | golden |
|---|---|---|
| `GET /v1/rooms?read=<room>:<seq>,…` | `{"rooms":[{"room","members","last_seq","unread","kind","project","label","last_ts","archived_ms"?,"unread_since_read"?}]}`; `dm` is not on the list, it is read by name | `rooms-list.json` (`rooms_list_route`, `Rooms::list`, `room_row`) |
| `GET /v1/rooms/read` | `{"marks":{"<room or dm:peer>":<seq>}}`, the caller's stored read marks | `read_marks.rs` |
| `POST /v1/rooms/read` `{"marks":{…}}` | the same, after each given mark moved forward (never back) | `rooms_marks_route`, `Marks::advance` |
| `GET /v1/rooms/who` | `{"you","seats":[{"name","id","seat_id","kind","connected","project","label","doing","box","project_name"}]}`, the room's `who`; `project` is the room key, `project_name` the project (`GET /v1/projects`) | `Rooms::who`, `seat_row` |
| `GET /v1/rooms/announcements` | `{"announcements":[{"room","seq","by","ms","author","ts","text"}]}`, every pinned `announce`, newest pin first | `Rooms::announcements`, `announcements_of` |
| `GET /v1/rooms/{room}/messages?since=&last=&thread=&before=` | `{"messages":[…],"last_seq"}`, oldest first | `rooms-read.json` (`head_api.rs:3021`, `rooms.rs:115-141`) |
| `GET /v1/rooms/ref?ref=%2312171` | the named line's own row plus `ref`, `host`, `root`, `excerpt`, `url` and the thread's rows under `thread`; the room comes back in the row | `Rooms::resolve_ref`, `rooms_ref_route` |
| `POST /v1/rooms/{room}/messages` `{"text","to"?,"thread"?,"kind"?}` | `201 {"seq":<the line's seq>}` | `rooms-post-201.json` (`head_api.rs:3022`, `rooms.rs:144-174`) |
| `GET /v1/rooms/events` | an SSE stream, one `message` event per line said in the operator's rooms, `data` being one row of the shape above with its `room` and `say`, keepalive every 15 s | `head_api.rs:3784-3787` |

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

A message row is the facts a line is drawn from (`message_row`):

```json
{"seq":412,"ts":1766412345,"room":"host","say":"decision","author":"cc@letibot","kind":"external",
 "to":null,"thread":null,"text":"the gate is green","refs":[]}
```

`say` is the line's own kind as it was said (`post`, `fyi`, `ask`, `blocker`, `decision`,
`announce`), which is how a digest finds the `decision` lines. `room` lets a pushed row be filed into
its room without a refetch.

`kind` here is the **author's seat** (`operator`, `session`, `external`, `harness`; the words are at
`crates/room/src/chat.rs:368-375`), not the `kind` a post may name: a `fyi` line reads back with
`kind: "session"` when a session said it (`docs/remote-control.md:677-679`).

On a resolved ref, `root` carries the root's seq and `thread` is the array of message rows oldest
first. This is deliberately different from a room read's row, whose `thread` is the root's seq.

### The room id in the path

IS. `{room}` is whatever the room is called: `host`, `dm`, or `project/<key>`. A project room's id
holds a `/` of its own, so the room is everything standing between `/v1/rooms/` and `/messages`,
percent-encoded (`project%2Fa156c9c34c8e`) or not (`docs/remote-control.md:673-675`,
`ROOM_MESSAGES_TAIL` `head_api.rs:210-212`, `room_path` `:3812`).

`<key>` is twelve hex characters of the SHA-256 of the project's canonical root
(`docs/room.md:527-529`).

### `kind` on a post

IS. The body's `kind` is one of the six named say kinds: `post` (the default), `fyi`, `ask`,
`blocker`, `decision`, `announce` (`docs/remote-control.md:668-670`, `crates/room/src/wire.rs:147-153`).
A word none of them names is refused **before a frame is sent**: `400 invalid_kind`, whose sentence
lists the six (`rooms.rs:27-41`, `head_api.rs:3738`).

## Cursors: reading moves nothing

IS, and it is the property that makes a chat client safe to poll
(`docs/remote-control.md:689-694`, `rooms.rs:7-10`).

* `GET …/messages` is the room's own `read`, so the operator's inbox cursor stands exactly where the
  TUI left it and the `unread` counts do not fall because a chat looked.
* A cursor **defaults to the head**, not to zero: `Chat::cursor` answers `self.cursors.get(id)` or
  `self.next` (`crates/room/src/chat.rs:2843-2845`), so a principal that has never sent
  `Request::Ack` reports `unread: 0` whatever the room holds. Only `Ack` moves it, and head-api never
  sends one - a read must not consume the operator's mail. The practical reading for a client: a
  fresh API seat sees the room's whole line but no unread badge, and the badge it sees belongs to the
  `operator` **principal**, which the TUI's own seat shares.
* The live stream is the one thing that does move it: the coordinator marks what it pushes to a
  non-session seat as seen, which is what it does to the TUI's seat when the same line is drawn there.
* A line posted through the API reaches every open stream too, **the poster's own included**: the
  room never pushes an author their own words back, and every stream here *is* the author
  (`rooms.rs:166-171`, `docs/remote-control.md:693-694`).

`last` defaults to 200 in the room's own rule, `thread` returns the root and its replies, and
`before` is a seq for one page back (`docs/room.md:748-750`). head-api passes `since` (default 0),
`last` and `thread`, and always sends `before: null` (`rooms.rs:118-131`).

## The room's rules are the route's rules

IS. What the room refuses comes back as the room's own code and its own sentence, not head-api's
paraphrase (`docs/remote-control.md:681-686`, `head_api.rs:3823-3826`, `rooms.rs:56-68`):

| room refusal | status | code |
|---|---|---|
| a line over the room's 4000-byte cap | 400 | `chat_too_long` (`fixtures/rooms-post-400-too-long.json`) |
| a `to` that names nobody, a post the room will not take | 400 | the room's tag (`refusal_code` `rooms.rs:284-291`) |
| a room no derivation would have written | 404 | `unknown_chat_room` (`fixtures/rooms-read-404.json`) |
| a project room of another box | 404 | `not_your_room` |
| no coordinator at the socket | 503 | `room_unreachable`, naming the socket, never an empty list a chat could mistake for a quiet box |

The 404 set is fixed by name in the mapping (`rooms.rs:58-64`). A body that is not a JSON object, or
has no `text`, is `400 invalid_request` before the room is asked anything (`head_api.rs:3714-3735`).

## L2 underneath, in brief

IS, and only as far as head-api exposes it. Frames are one line of JSON, `Request` and `Response`
tagged by `type` (`crates/room/src/wire.rs:281-284,789-792`). The requests head-api uses are
`rooms`, `who`, `read {room, since, last, thread, before}`, `resolve_ref {seq, host}` and `say {id,
room, text, to, thread, refs, attachments, kind}`; `id` is `head-api-<n>`, one per post, so a frame
the room replays is recognisable. A repeated `(author, id)` inside a window of 256 requests returns
the first message and appends nothing.

`Request::ResolveRef {seq, host}` is `{"type":"resolve_ref","seq":12171,"host":null}` for this
box; `host` may be omitted, or name another box as in `lab1x1#12171`. Another box is refused
`RefOtherBox`, naming its own `/v1/rooms/ref`, because the peer link carries messages, not reads.

`Response::ResolvedRef {host, message, root, thread}` has wire type `resolved_ref`. `host` is the box
that answered, `message` the whole line with its `room`, `root` the thread root's seq, and `thread`
the visible `Message` rows oldest first. The answer is the asking seat's own: a dm resolves for its
two ends and this box's operator, and anyone else gets `NotVisibleToYou` with no room, author or
text. Resolving moves no cursor and marks nothing seen.

`ROOM_PROTOCOL_VERSION` is 20 and the coordinator serves clients from `OLDEST_CLIENT` (11) up
(`crates/room/src/wire.rs:30-34`). A TUI head reaches the same coordinator through its daemon with
`ClientFrame::RoomChat {client_request_id, op}`, where `op` is the room `Request` as JSON, answered
by `ServerFrame::RoomChat {client_request_id, reply}`; `ServerFrame::RoomChatPushed` is the only
unsolicited chat frame (`docs/room.md:960-966`). head-api does not use that door: it has no daemon,
so it dials the coordinator directly (`rooms.rs:4-8`).

## PROPOSED

1. **A voice that is not the operator's.** This is the largest gap in the room surface for a
   multi-account box. Today any token with the owner bit can say a line in the host room and it is
   authored `operator`, exactly as the TUI's pane does. For a second person, a kid, or a phone app
   that is not the operator's own, that is not acceptable: it writes under a name the real operator
   owns. PROPOSED: `rooms:say` is granted only to a token whose principal has a **room identity**, and
   head-api connects as an `external` seat named for the principal
   (`docs/room.md:571-576` already defines the `external` seat and its name rules) instead of as
   `operator`. A token that may only read gets `rooms:read` and no seat at all.
   `OPEN-QUESTIONS.md` Q2.
2. **`rooms:read` as a narrower seat.** Reading as the operator sees every project room, including
   ones a given person was never invited into. PROPOSED: a read seat is scoped the way an `external`
   is, by the project its `hello` names (`docs/room.md:576-579`), and `GET /v1/rooms` lists what that
   principal may read rather than what the operator may.
3. **Attachments and refs on a post.** The room takes `refs` and up to 4 blob `attachments`
   (`docs/room.md:744-746`, `docs/room.md:805-818`); head-api sends `refs: []` and
   `attachments: []` (`rooms.rs:157-162`). PROPOSED: a media upload route that mints a blob id, and
   `refs` on the post body, so a phone app can say a line with a picture in it.
4. **`roster`.** `who` is exposed as `GET /v1/rooms/who` (IS, above). A room's own
   `roster {room}` (`docs/room.md:751`) is not, so a chat cannot yet show who is in one room.
