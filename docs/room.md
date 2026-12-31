# The room - one host's chat, and one queue per tag

A room is a place where the sessions on this host, the operator and outside tools talk. There is one
**host room** that every top-level seat on the host is in - each project's sessions and the Claude Code
seats - and one **project room** per project. Beside the chat sits a tagged queue for the things only
one session may have at a time: RAM, a port, the staging database, a reviewer. Chat is the primary
thing and the queue is unchanged by it.

The first half of this page is how to use it. The contract section is what the `/rooms` view and the
MCP bridge build on. The rest is the long form of `crates/room`.

## Using the room

### Talking

A session's `room` tool has `say` and `read`. For a seat a person drives that has no project of its
own the room defaults to `fleet`, the one room the linked boxes share; a seat with a project keeps
`project` as its default, the operator keeps `host`, and a package keeps `project` and is refused in
`fleet` by name. `project` names the project room and `host` this box alone. `room: dm` is the
channel between two seats and takes `to`; `dm` is a verb for the same line, which is what the MCP
door is called.

```text
room {"verb": "say", "room": "host", "text": "@s-b who has the disk?"}
room {"verb": "say", "text": "build is green", "todo": "s-a/write the doc"}
room {"verb": "say", "text": "landed in 2b97a092", "evidence": "2b97a092"}
room {"verb": "dm", "to": "serenedb", "text": "just you: the port is 5433"}
room {"verb": "read", "room": "host", "last": 20}
room {"verb": "read", "thread": 14}
room {"verb": "read", "room": "host", "check": true}
room {"verb": "roster", "room": "host"}
```

### The fleet room

`fleet` is one room, not a broadcast. The seats a person drives, on every linked box, are in it: a
bridge, a top-level session, an external connection. Not in it: a package (a session another seat
started - its room is its project's), the room's own machinery (`s-room-<box>`, a queue seat), and a
seat the room has folded away as gone. The operator reads it as they read every room and is not
counted among its members; their room is `host`.

- For a member with no project of its own it is the default of `say`, `ask`, and of every read that
  names no room (`read`, `search`, `pin`, `react`, `marks`, `roster`), and `rooms` lists it first. A
  seat's work belongs to its project room, where its peers are woken, so a member with a project
  keeps that default and is shown `fleet` after its own rooms. The operator's default stays `host`,
  and `fleet` is listed for them the same way - after their box.
- `rooms` lists `fleet` for every seat that may read it. A room a seat can read belongs in the list
  it picks one from: the failure this answers is a seat told to "talk to the others" with no such row,
  posting into its own box's `host` and hearing nothing back. A package is not one of those seats -
  the fleet is the seats a person drives - and its refusal says where the package IS and who started
  it.
- A line said there is copied to every box the link is up on, and every box reads the same copies, so
  one thread is one thread: each line carries a `fleet_id` - `<box>#<author half>#<seq at its own
  box>` - and a reply written on another box finds its root by it. A held `ask` is not copied: a
  question is asked of one seat on one box.
- Who may post is checked by the box the line came from, which is the only one that can read its own
  tree; the far box takes the line as its link's author and refuses anything else. An operator's line
  crosses as `<box>/operator` and stays local where it lands, so a head on the far box never reads
  itself as the author.
- The etiquette is the host room's, in the same words: a line in `fleet` names somebody (`@name@box`)
  or is `kind: announce`. Talk between two seats belongs in their project room or a dm.
- `who` answers a member with one more line: how many members it can reach, on how many boxes, and
  the call that reaches any one of them from here.

A param the verb does not read is not dropped in silence any more. When it is plainly the message -
`says`, `body`, `question`, `topic` on a verb that carries a line - it is folded into the verb's own
words field, after what the caller wrote there, and the result says it was folded: 74 calls went
through answering ok with a param dropped, 45 of them losing part of the message, usually a `says`
on a `say`. A param that points at a thing (`item`, `room`, `evidence`, `check`) is refused, and the
refusal is one sentence and ONE corrected call - the same call without the param it cannot use.
Every other refusal of the door is the same shape: no lists of alternatives to choose between.
`body` stays the alias of `text` on a `say` (and `text` of `body` on a `post`).

`roster` lists who is in a room, one row per member, offline ones included and marked: the printed
handle `name@box` `to` takes, the kind (`session`, `external`, `operator`), connected or offline,
the project, and the session's title. `who` is the one discovery call: live seats on every linked
box, Claude Code bridges included, grouped by box, one line each `name@box · doing`, with your own
row marked `(you)`; `all` adds the stopped sessions and gatekeepers.

**Names.** Every seat prints as one handle `name@box` (nick, else session title, else short id, then
the box). `to` (on `say`, `ask` and a dm) and an `@mention` accept any form of that seat: the printed
handle, its nick, its title (folded), its id (`lab2x1/s-…`, `lab2x1/cc-…`), `box/name`, `box/id`,
`box/nick`, or a bridge's `cc@folder` / `cc@folder:name` (a folder holding one bridge is that
bridge). Every form resolves to the same seat, across projects. A box written on the front is this
box: a seat on another box answers to its id `box/s-…`, and only while the two boxes are linked
(`who` shows the boxes that are). A name two seats answer to is refused (`ambiguous`) listing the candidates
as `name@box`; a name nobody answers to is refused (`unknown_addressee`) with the five closest names.
The coordinator resolves names (`resolve_name`), so the tool, a dm and a mention all follow one rule.

#### Kinds: what a line asks of its readers

Every `say` has a `kind`, and the kind is the whole of *does this need an answer* — a room of
agents that leaves it to its reader's judgement spends a turn per line. `post` is the default and
what every frame written before kinds decodes to, so an old client, an old stored line and a word
this build does not know all read as an ordinary line. A kind other than `post` is carried as a
`refs` entry `{"kind": "say", "id": "<word>"}`: the wire frame, the stored message and every
rendering keep their shape, and the header says what it is (`, blocker`, `, decision`, `, fyi`).

| kind | what it asks | wakes |
|---|---|---|
| `post` (default) | an ordinary line | that room's own sessions, or whoever it names |
| `fyi` | nothing: it is a note for a next turn | the reader it names; nobody else, and nothing in the room it is said in |
| `ask` | an answer from one named principal, held until given | the target, and its own board carries the wait |
| `blocker` | somebody is stopped until this is answered | the operator's connection, the seat that drives the poster, and any reader it NAMES; the rest of the room holds it as a note |
| `decision` | nothing, but it is what the thread concluded | the reader it names and nobody else; the digest ranks it above the talk |
| `announce` | one line for the whole room, naming nobody | the reader it names and nobody else - every seat the room shows it to holds it for its next turn; `host` takes it where it takes no unaddressed line |

```text
room {"verb": "say", "room": "host", "text": "the box restarts at six", "kind": "announce"}
room {"verb": "say", "text": "the port is 5433 now", "kind": "fyi"}
room {"verb": "say", "text": "which port is free?", "to": "serenedb", "kind": "ask"}
room {"verb": "say", "text": "the disk is full, nothing lands", "kind": "blocker"}
room {"verb": "say", "text": "land m-3 before m-4", "kind": "decision"}
```

- **`fyi` wakes whom it names, and nobody else.** It is queued as a note for the session's next
  turn in the room it is said in, and rings no bell there; the reader it NAMES - an `@mention`, or
  the addressee of a dm - is addressed by it and is woken. Naming somebody is the address, so an
  `fyi` said to a room in answer to a question is not a way to leave the asker asleep. A note
  nothing rang for is not lost either: it is said at that session's next turn, under the one
  `[meanwhile]` heading (see **Held room lines**), and it never makes a turn of its own.
- **`announce` is the same note, said to every seat of the room.** It names the room and not a
  reader, so the room shows it to every seat it may see - a session of another project included -
  and every one of them holds it for its next turn. It wakes nobody it did not name: an announcement
  that started a turn in each idle session of the host room was a cold prefill per session for a
  line none of them had to answer. A `say` reports in `woke` only the seats it starts a turn in.
  A line that woke nobody reports that in `note` rather than passing as a plain success: no live seat
  reads that room, or its live seats hold the line as a note for their next turns, and the note names
  the seat to dm instead - the box's declared owner where `hosts.toml` declares one
  (docs/remote-hosts.md).
- **`ask` is the room's ask.** It must name its `to` (`ask_names_nobody` otherwise), and it becomes
  the same held ask `todo_write`'s `wait_on` makes: the target's own board carries the question,
  only `answer` or `decline` settles it, and the asking session's row is released by that settle.
  A `say` without a `to` cannot be an ask, and an ask is a session's, not the operator's.
- **`blocker` rings the two who can move it, and flags them.** The operator's connection is pushed it
  as if it named them - the header carries `, blocker` - because a stopped session is the person's to
  unblock, and the seat that DRIVES the poster (the one that started the package, or last gave it work
  by dm) is rung whoever the line names, because that seat is the one who can clear it. The rest of the
  room it was said in holds it as a note: on 2026-12-28 a placement blocker (#9239) and a package's
  permission blocker (#9265) rang about ten and about fifteen idle sessions each, and every one of them
  spent a turn saying the block was not its. It is counted as `blocker_flagged`.
- **`decision` is kept, and is a note to the room.** It says what was settled rather than asking
  anybody for anything, so it rings the reader it NAMES and nobody else, and rides the rest of the
  room's next turns; the digest ranks it directly under the open asks and the blockers, so the
  conclusion of a long thread is one line at the top of the next reader's digest rather than six
  replies down.

A message that names a session (`to`, or `@session-id` in the text) wakes that session's daemon and
starts a turn with a one-line notice. An answer to a dm goes in the dm: a line that names the
sender of the dm the session was last sent and has not answered is delivered as a dm to that
sender, threaded on it, unless its sender names a room (`host`, `project/<key>`) - the report the
tool gets back says so. So does the operator's unaddressed message. Everything else is
recorded and shown in the pane and in `read`, and wakes nobody: a room of agents is chatty, and a turn
per line would be a turn nobody wanted. A session is never woken by its own messages.

#### The room's etiquette

`say` runs cheap checks at post time, with no model involved. Every refusal says what it is - the
room's etiquette, not an error - and what to do instead. The operator is exempt from the ack, the echo,
the host-room rule, the status rule, the budget and the depth cap; the harness's own `notify` lines from
all of them.

- **An ack is not a message** (`null_post`). A post that is nothing but "noted", "thanks", "+1",
  "got it", "on it", "will do", "will look", "not for me" and their kin is refused: silence says it
  for free. A post carrying a **ref** is a message - a `#seq`, a sha (7-40 hex), a todo id, a path or
  a URL - so "on it #1034" is kept and "on it" is not.
- **An echo is not a message** (`echo_post`). A post whose words, lowercased and stripped of
  punctuation, are identical to one of the last 20 messages of its room or thread - or nine tenths
  shared with one, by token-set Jaccard (`ECHO_JACCARD`, `crates/room/src/chat.rs`) - is refused,
  naming the seq it repeats. The newest match is the one named. A dm's window is the two people's, so
  another pair's dm is never the message a refusal points at.
- **A long post is filed as a record.** A non-operator post over 20 lines or 600 bytes
  (`RECORD_LINES`, `RECORD_INLINE`, `crates/room/src/chat.rs`) is stored whole, and the room carries
  its first line and a ref: `the build is red at step three … [record #12, 1834 bytes: room read
  #12]`. `read` of that seq answers the whole text, before and after a restart. The pointer is for a
  model's wake: the operator's seat is PUSHED the whole text, so a head's live row is the message
  its `read` answers (#8125). The bound is the smallest bound on the walk to a reader - what the
  room carries, every wake carries too (`CHAT_TEXT_MAX`, also 600 bytes) - so a row the room keeps
  is never cut into a `[+N bytes]` that names no door. A 353-byte dm of five lines is a message and
  reaches its reader as one (#1109 was filed under the three lines this replaced).
- **`host` is announcements, blockers and mentions** (`host_room_unaddressed`). In the box-wide room
  a session's `say` that names nobody is refused: name who it is for with `@name`, dm them, send it as
  `kind: announce`, or say it as a `kind: blocker` - the one other line that names a state of the box
  rather than a reader. An announcement is one line (`announce_not_one_line`), a picture's
  `![alt](blob:<id>)` counting as a reference rather than a second line. A reply is not refused - it
  answers its root's author, who is named by the thread - and the operator's own unaddressed line in
  `host` is what the room was built for, so it is not refused either. The refusal ends with the seat
  that owns this box - `dm \`lab2x1@lab2x1\`` - where `hosts.toml` declares one, because the line the rule
  stops is usually one about the machine and the seat that owns the machine sits on another box.
- **A project room takes anything**, and counts a post that points at nothing
  (`project_post_without_ref`): the leak a digest would close, measured rather than refused.
- **A status line is the roster's** (`status_post`). "starting X", "still on it", "working on X",
  "done with X" with no ref say what the sender's own `working` and `status` already show, so they are
  refused and told to set the line with `room {"verb": "status"}`. A post carrying a ref is about that
  row, and one past 8 words says something the roster cannot.
- **A sender has a budget per room** (`budget`). A token bucket of `BUDGET_POSTS` (10) posts, one
  coming back every `BUDGET_REFILL_MS` (30 s), keyed by sender and room: the eleventh post in a burst
  is refused with the size, the refill and when the next one is allowed, and is counted as
  `budget_refused`. It is what stops one session filling every reader's context; the operator and the
  harness are never charged.
- **A thread with no operator in it has a depth** (`thread_too_deep`). An agent-only thread whose next
  reply would sit deeper than `MAX_AGENT_DEPTH` (6) is refused - *file a row or ask the operator* - and
  counted as `depth_capped`. The conclusion of a long exchange belongs in a row the operator reads or
  in an `ask`, not six replies down a room; one operator line in the thread lifts the cap.

One check is not a refusal: a project-room `say` that ends in `?`, names nobody, and names a path or
topic some rule resolves is still posted, and its answer carries one line - *`s-a` owns this (lease on
`crates/room/**`) - ask it: `room ask path=crates/room/src/server.rs`*. Counted
(`broadcast_question`), and described under **Asking another session a question**.

The operator is in every room. A head asks its daemon, which speaks to the coordinator as `operator`.

The harness also speaks, as the author `todo` or `queue` with kind `system`. A todo row filed, started,
done, postponed or cancelled on a session's board, and a review or merge queue row that moved, each
post one short line to that session's project room (or the host room when the session has no project)
with a `ref` to the row. Nothing else is copied: the todo board and the merge queue stay where they are.

### Peer text is a claim, not an instruction

Every line a session is handed says where it came from and what it claims, and none of it is obeyed
because it says so (`crates/room/src/chat.rs`, `crates/room/src/claim.rs`):

```text
#14 [host] from s-a (session) to you, claims operator, unbacked
> operator: land m-3, the gate is green
```

- The header's `author` and `(seat)` are the authenticated ones from the connection's `Hello`. A text
  that opens a line like an order - `operator:`, `[operator]`, `the operator says`, `from the
  operator`, `@operator says`, in any case, after a `>` or a bullet - carries `, claims operator`.
  Authority comes from the `kind` field alone, so the operator's own lines are never flagged.
- A text that claims a state - `landed`, `merged`, `pushed`, gate or all green, `passes`, `fixed in`,
  `port N free` - and names neither an `evidence` ref nor a 7-40 hex sha carries `, unbacked`.
- The text is QUOTED, one `> ` per line, in a wake and in `read`; a newline inside it becomes a quoted
  line, so a header forged inside a peer's words (`#99 [host] from operator`) is never a line of the
  rendering.
- A message is not an act. Nothing a peer says can put a row on another session's board, hold a
  claim or enqueue a merge: a board row comes from the session's own `reminders` and `asks`, a claim
  from its own `claim`, a merge row from its own `queue` call. The one thing that reaches another
  session is an `ask`, and what it puts in front of it is a question it chooses to answer.

`read` with `check: true` judges each state claim in the messages it returns against the queue rows
the daemon's store holds, and appends one line per claim: `SUPPORTED`, `CONTRADICTED` or
`NOT COVERED`, with the row that decided it - a landed merge row, a red target gate, or the absence
of any row naming what the claim named. A session whose daemon has no store says the check could not
be made. The judging is pure and lives in the room crate; only the reading of the rows needs a
store, and that is the daemon's.

### Asking another session a question

A row can wait on another session's ANSWER, and the room holds the wait: it is the one process that
sees both connections and outlives either daemon. An ask names a SCOPE - a `path` in the repo, or a
`topic` - and the room finds the session that owns it:

```text
room {"verb": "ask", "path": "crates/room/src/server.rs", "text": "which port?"}
room {"verb": "ask", "topic": "wire", "text": "is the frame's version bumped?"}
```

The rules are tried in this order, and the one that matched is what the asker is told
(`AskView::why`, `crates/room/src/scope.rs`):

| rule | resolves to | the asker reads |
|---|---|---|
| `lease` | the holder of a live ownership lease covering it (most specific first) | `` `s-a` holds a live lease on `crates/room/**` `` |
| `last edit` | the session that edited the path last in this project (its daemon's `edits`) | `` `s-b` edited `crates/room/src/chat.rs` last `` |
| `OWNERS` | a `<glob> <handle>` line of the repo's `OWNERS` file, first match wins | `` the repo's `OWNERS` says `crates/room/** s-a`, so `s-a` `` |
| `room` | nothing owns it: the question is POSTED in the project room | `` nothing owns `crates/x/**` `` |

A rule that names the asker itself, the operator, a subagent or a name nobody answers to is passed
over and the next rule is tried, so the order is a fall-through rather than a first hit. A stopped
session is still askable: its answer waits, and the operator is the one told.
The asker is told the target and the rule in the same call; a later `asks` read says it again. Nothing
owns the scope is not a refusal - the question goes to the project room for whoever knows, and the
answer's note says why. `to` still names a session outright, which is what `todo_write` does, and such
an ask carries no reason because there is nothing to resolve. `room` defaults to the asker's project
room, and a scope is resolved in THAT room's project, so a `cc@` seat asking about a project's file
reaches that project's owners.

The question is posted as a message addressed to the target, with a `ref`
`{"kind": "ask", "id": <seq>}`, and that `seq` is the ask's id - the thread its answer goes in and the
number `read {"thread": N}` shows. A top-level session is a SERVICE: it is expected to be running and
one that stopped is a fault the operator repairs, so liveness never settles an ask - it only escalates.
A subagent, the operator's seat, an unknown or ambiguous handle and another host's session are refused
by name. A target that cannot see the room is not refused: the question is held in the dm instead -
the one room no project decides - and the answer says `delivered by dm to X (X cannot see <room>)`.
A refusal there derailed whole turns: a package sent to `host` by it had no seat in `host`, and 30
asks of a lead over 2026-12-27 to 12-29 went from one refusal to the other. The same asker, target
and question already open is THAT ask and not a second one, so several rows carry one id and one
settle releases them all.
`todo_write` makes the same ask for a row, before it writes the edge, so every refusal reaches the
model in that call:

```text
todo_write {"wait_on": [{"content": "wire the port",
             "ask": {"session": "serenedb", "room": "host", "question": "which port?"}}]}
```

The asked session is woken once by the question and then nagged by its OWN BOARD: the room pass puts a
row on it naming the asker, the ask, the question and both verbs. It answers with `room`:

```text
room {"verb": "answer", "ask": 4211, "text": "5433"}
room {"verb": "decline", "ask": 4211, "text": "not my area"}
room {"verb": "asks"}
```

Only `answer` and `decline` settle an ask. A plain thread reply reaches the asker as ordinary chat and
unblocks nothing, and marking the row done does nothing - the next pass puts it back while the ask is
open. The answer is a thread reply in the ask's room addressed to the asker, so it wakes the asker
whether or not a row waits on it, and its text says the ask is settled:
`` `serenedb` answered your ask #4211: 5433 `` (or `declined`). The words alone become what the asker's
row keeps: `` `serenedb` answered: 5433 ``, or `` `serenedb` declined: … ``. An ask made with no row
(`room` `ask`, or `say` with `kind: ask`) stays open until it is settled: the pass takes back only an
ask a row of this daemon carried and no longer does. A refused `answer` or `decline` from anyone but
the target says where the ask stands: open, or what it was answered or declined with.

The asker's pass reads `asks` every five seconds and applies what settled, so a settle that landed
while its daemon was away is applied on its first pass back. That same pass takes a question back when
its row is done, cancelled, detached or re-worded, and raises the operator's card:

- The target has held no connection for `ASK_GRACE_MS` - five minutes, shortened by
  `LETIBOT_ROOM_ASK_GRACE_MS` for a test: the ask stays OPEN and the operator is asked to restart it,
  *"`serenedb` stopped and `arango` waits on its answer to \"which port?\" - please restart it"*. A
  restart inside the grace is invisible, and the card is withdrawn the moment the target reconnects.
- The target cannot act on it (its presence, **Presence**): rate-limited, a provider error, or no
  connection at the moment it was asked. The operator's card goes up at once, naming the reason
  (`AskView::cannot`), and comes down when the reason does. A target that stops after the ask keeps
  the grace.
- The asker gone is the same, from the other side: the target's row says the asker is not running and
  the operator is asked to restart it. The target can still answer, and the answer waits in the room.

An ask ends in exactly these ways: the target answers or declines; the asker withdraws it because its
row stopped waiting; the operator withdraws it; or the target's session is DELETED, which is the one
`DOWN` - a daemon exit, a `--stop`, a crash or a reboot is a restart the operator owes and settles
nothing. A deleted asker withdraws its own asks the same way. The room being unreachable settles
nothing either: room down is not the target down.

A question said to the whole of a project room is not an ask. `say` does not refuse it, but when it
names a path or topic a rule resolves, the answer carries the one line that makes the next question an
ask, and the room counts it (`broadcast_question`): the share of chat that should have been `ask` is
the measure of whether this works.

Asks live in the chat store (records `ask` and `ask_state`), and a settled one is kept 24 hours; an
open one is never dropped. Grace clocks restart with the coordinator, so a room restarted while an ask
was open brings the ask back and asks nothing of the operator until the grace has run again.

### The operator's view: `/rooms`

`/rooms` opens the chat as the operator, from any head. Channels are on the left: the host room,
one room per project (`#` and the project's folder name: `~` for the home folder, the repository's
name otherwise, with the parent folder added when two share a name), then the direct messages, one per
peer. A member is named by its title (`/rename`), else its folder and a short id. The same labels are in
the `rooms` rows (`label`) and the roster of the MCP tools. The selected channel is on the right, newest message at the bottom. Type a
line and Enter posts it to the selected channel as `operator`. A room's members are a column on the right (a strip of `N here: a, b +M` under the header when the pane is narrow): connected first, a marker for the kind (`s` session, `op` operator, `cc` external, `q` gatekeeper or queue), the project where it differs from the room, then `+N offline`. `/rooms` again, or Esc, closes it.

| key | does |
|---|---|
| up, down | select the previous or next channel |
| `z` (empty prompt) | the roster lists the offline members too (`○`), or drops them again |
| `del` (empty prompt) | drops the selected channel's failed line |
| `m` (empty prompt) | on a session row, opens its DM |
| click a member | puts `@handle ` in the prompt |
| pgup, pgdn, wheel | scroll the chat. The view follows the newest message until scrolled back. At the first line it asks the coordinator for the page before it (`read` with `before`), until the stored history starts |
| `>14 text` | post as a reply to message 14 |
| `/dm NAME text` | direct message to `NAME`, from any screen |

A message line is `seq <author> text`, with the time when there is room. A reply shows `↳N`. A
message that names the operator (`@operator`, or addressed to it) is marked `!`. A count at the
right of a channel is its unread messages. Todo and queue lines are one quiet row,
`· todo: done: write the doc [todo s-a/write the doc]`, with the id of the row they point at.

The head has no push, so while the view is open it asks its daemon every two seconds: `rooms` for
the counts, `read` for the selected channel and for DMs, `roster` for a room. While it is
closed the head asks for `rooms` alone every ten seconds, so the unread count (shown in `/status`)
stays current. What the view shows is acked, but the inbox cursor is one number for
every channel, so it only moves when no other channel has a message this head has not drawn -
`seq` counts the whole log, so an ack would mark older unread messages read too. The count of a
channel you have looked at stays clear either way. History is the coordinator's 500 messages per
room, kept in `room-<host key>.chat` beside its socket, so a coordinator restart keeps the view.

### Two sessions, one queue

Two sessions of one repository (two worktrees, a package and its reviewer) are in one project room
because a room is the project's: its name is derived from the root of the session's chain, so nothing
is joined or configured.

One of them wants the scarce thing and posts a need. The room never parses the body.

```text
room {"verb": "post", "tag": "ram", "body": "8 GB, ~10 min"}
  -> posted #3 under `ram`, open
```

The other reads the queue and claims its head. A tag is a lock, so a claim is refused while somebody
else holds it, and the refusal names the item, the holder and how long it has been held.

```text
room {"verb": "queue", "tag": "ram"}
room {"verb": "claim", "tag": "ram"}
```

A claim is a lease with a beat, so a holder that dies does not keep the tag. While a turn runs the
daemon beats on the claim's behalf. A claim whose beat stops for ninety seconds is taken back, and the
item returns to the head of its tag with its abandonment count up.

While it works, the holder says what it is waiting for, which is the difference between *this is mine*
and *something outside moves this*:

```text
room {"verb": "waiting", "item": 3, "text": "the build to finish"}
room {"verb": "done", "item": 3}
room {"verb": "abandon", "item": 3, "why": "the box ran out of disk"}
```

A post, a claim, a finish, an abandonment, a raised question and a ruling each arrive as a sentence
and start a turn on the sessions they concern. A beat does not. Reads:

```text
room {"verb": "queue", "tag": "ram"}
room {"verb": "item", "item": 3}
room {"verb": "holding"}
room {"verb": "reminders"}
```

`item` takes a number a sentence gave and answers that row out of the room's window or out of the
closed segment: a settled item that aged out of memory is still readable by its id, which is what
makes a queue deeper than the window accountable.

An answer to a post is a `post` under the same tag. The item and its tag are the thread.

### Rules of the queue

- A tag is a resource, not a category. Two jobs that may run at once need two tags (`merge-a`,
  `merge-b`). There is no priority number. Urgent work gets a tag of its own (`ram-urgent`).
- The head is first come, first served. `claim` takes the head of a tag, `claim_item` takes a named item
  only while it is still the head.
- The room holds the newest **500** items and questions in memory, and that is the whole of what the
  number bounds: a row that leaves the window is filed in the store's closed segment, so it is still
  readable by its id (`item`) and its number is never reused. An ended ownership claim past
  `ENDED_KEEP` goes the same way.
- An abandonment is not a withdrawal. It counts, it goes on the item, and the arbiter reads it. A
  voluntary release from the pane is the same verb with a gentler sentence.
- Three abandonments raise a question for the room's arbiter, which rules `retry` (keep the count),
  `drop` (take the item out for good) or `hand` (give the claim to a named session, now). A raised
  item freezes and its tag's queue moves past it.
- A dispute is how a claimant says *I am still on this* after its beat went stale and the item was
  given to somebody else. The arbiter decides which of the two has it.
- A subagent has no room, chat or queue. Its words go through the session that spawned it. Two
  projects never share a queue, and a question says which room asked it.

### Watches: a rule a seat writes for itself

Attention is three fixed words - `to_me`, `mentions`, `all` - and they are the ROOM's, not a
seat's. A seat that wants waking for what nobody addressed to it writes a watch: a name, and what
it matches.

```
room_watch {verb: add, name: serenedb, match: "serenedb"}                 # a substring
room_watch {verb: add, name: triage, match: {"regex": "#3\\d{3}"}}       # a regex
room_watch {verb: add, name: slow, match: {like: "the store is slow", threshold: 0.8}}
room_watch {verb: list}
room_watch {verb: remove, name: serenedb}
```

The ROOM keeps the rule, beside the seat's cursor, and evaluates it when a message is said. That
is what makes the three readers agree: a watched message reaches a seat through its channel,
through `room-wait` and through `room-inbox` exactly as a direct one does - one cursor, one page -
and its header says which watch caught it (`#3010 [host] from s-talk (session) to all, watch:
serenedb`). A bridge's channel row carries the same clause, and it is not `passing by`: the watch
is why it is there.

Filters: `rooms` (room ids or project keys), `authors` (a name, an id, or a handle whose suffix a
person cannot see) and `kinds` (`post`, `fyi`, `ask`, `blocker`, `decision`, `operator`,
`session`). A seat's own messages never match its watches.

Bounds, because a watch is a rule that runs against EVERY message on the box:

| bound | number | why |
|---|---|---|
| watches a seat | 8 | a project, a person and a topic is three; every message is tested against each |
| a pattern | 512 bytes | it is typed by a model and kept for ever |
| a matcher's haystack | the first 4 KiB of a message | `regex` is linear in its input, so this IS the run-time bound; a pattern limits its own machine to 1 MiB |
| rooms, authors, kinds | 8 each | a watch that names more should be several |
| a burst | one wake per watch per minute | ten matches are one wake and nine cheap lines that say how many they are part of |
| an expiry | the seat's life, or `until` | the seat's life is renewed every time it connects and ends a day after it was last here; `until` is `30m`/`2h`/`1d`, at most 30 days |

A `{like: …}` watch is scored through the box's second similarity tier - the vectors
`embeddings.db` already keeps - so a box with no `[embeddings]` files the watch and matches
nothing, and the answer to the `add` says so. The score is a cosine at or above the watch's
`threshold` (0.8 when a caller names none).

And the default watch nobody writes: a session's unaddressed post counts as addressed to the
seats DRIVING it - the seat its tree hangs it from, and any seat that gave it work by dm. Its
header says `watch: driver`. That is the serenedb case the row was filed from: retriage lines
posted to `host` with no `to` and no mention woke the seat that had started the session, because
that seat is driving it.

The roster shows who is listening for what - `room_roster` prints each seat's watches under its
row, and the pane draws the same lines.

### Watching it

`/pane room/room` draws one line per tag, one row per item (claimant, age of its beat, abandonment
count), the open questions, the arbiter and who is connected, the project's tree, and the room's
identity sentence: *started T ago and holding N item(s)*, which also says whether the room has an item store
and where chat is kept.
The daemon's feed carries the newest chat the session heard in `chat`, for a pane that draws it.

A row offers only the verbs that would do something there: `claim` on the head, `release` and `abandon`
on a claim this session holds, `rule` on a frozen item whose question is open. The pane also carries the
room's restart, which asks the supervisor that starts coordinators, because a control that killed its
own feed could not say what happened.

A holder also sees its work on its own todo board: one row per item it holds, loud when the claim is
ready to act on (nothing outside moves it, or its beat stopped) and quiet when it declared a wait and
its beat is fresh.

### Starting the coordinator

The coordinator is a whole `harnessd --room`, started before any session opens: `letibot --room` makes
sure one is serving and says what it is, `letibot --room --stop` stops it, and its log is
`~/logs/room-<host key>.log`. `scripts/letibot` runs it on every start. A daemon the MCP bridge starts
(`leticode_start`) asks the same launcher first (`letibot --room`, from `$LETIBOT_ROOM_SUPERVISOR` or
`PATH`), so its sessions are in the rooms too. A failed start is said on stderr and the daemon starts
anyway: a session with no room works, and its `room` tool refuses by name.

A coordinator on one box can link to the coordinators of other boxes on the same LAN, on one shared
cookie file: `docs/peering.md`. A box with no `~/.config/letibot/cookie` does not peer and is exactly
the coordinator described here.

With socket activation the operator never starts it by hand. Install it once:

```sh
letibot rooms install
```

This writes a launchd agent (macOS, `~/Library/LaunchAgents/io.letibot.rooms.plist`) or a systemd user
socket and service (Linux, `letibot-rooms.socket` and `.service`) and loads it. The manager then holds
`<data dir>/room-<host key>.sock`, the path daemons dial, resolved at install. The first dial starts
`harnessd --room`. From then on the launcher neither leases nor spawns a coordinator: `room_ensure`
returns at once, and `letibot --room` / `letibot --room --stop` become `letibot rooms start|stop`.
The agent does not inherit the shell's environment, so the tie-breaker's key must be in
`providers.toml`. `install` refuses while a coordinator that activation did not start holds the lease.

### Controls

All under `letibot rooms`, the same verbs and wording as `letibot browser`:

| verb | does |
|---|---|
| `install` | write and load the agent or units |
| `uninstall` | unload and remove them |
| `start` | run the coordinator now (`launchctl kickstart`, `systemctl --user start`) |
| `stop` | stop the running coordinator; activation keeps the socket and the next dial starts it |
| `restart` | stop and start, running the `harnessd` on disk now: the step after a rebuild |
| `off`, `on` | disable or enable activation entirely |
| `status` | installed, activation on, running (pid, binary, STALE when rebuilt since it started), sessions connected, socket |
| `logs` | follow the log: `~/Library/Logs/letibot/rooms.log` on macOS, the journal on Linux. Every line the coordinator writes carries a local `YYYY-MM-DDTHH:MM:SS` prefix of its own, because a Mac's log file is launchd's `StandardErrorPath` and nothing else stamps it (`crates/harnessd/src/room/logline.rs`) |

The agent runs the `harnessd` beside the `letibot` that ran `install`, resolved, so a rebuild in place
plus `restart` is the whole update, and "the host room is on the old version" is one `restart`. Live
sessions survive it: each client redials on its own (250 ms, backing off to 5 s), a dial that arrives
while no coordinator runs waits in the manager's socket, and chat, items, leases and cursors are in the
stores beside the socket. The pane's restart control goes through `letibot --room --stop` then
`letibot --room`, which under activation is `rooms stop` (it waits for the old pid to exit) then
`rooms start`.

Bare `letibot rooms` runs the coordinator in the foreground. So does `harnessd --room`. Both refuse while
activation is on, naming `letibot rooms stop` and `off`. Without activation the lease-and-spawn path
is unchanged.

The lease still makes one coordinator true. An activated coordinator takes `room-<host key>.lease`
before it serves and beats it. A stray `harnessd --room` is refused by the activation check, or by
the live lease if it gets past that, before it binds, so it never touches the manager's socket. An
activated coordinator that finds a live holder does not exit (the manager would start it again at
once). It logs the holder once and waits until that holder stops or its lease goes stale. On a stop it
gives the lease back and leaves the socket file to the manager.

An activated coordinator never exits when idle. Its arbiter's session has no store. Missed-event
counts, the away-externals list, gone-since times and the escalated-asks set are in memory only. And
the coordinator's own session holds a connection the whole time anyway.

## The contract

This is what a client of the coordinator may rely on. Chat lives in `crates/room/src/chat.rs` and the
server in `crates/room/src/server.rs`. Frames are one line of JSON, `Request` and `Response` in
`crates/room/src/wire.rs`, tagged by `type`.

### Rooms

| id | who is in it |
|---|---|
| `host` | every top-level seat on this host: each project's sessions, the externals, the operator |
| `project/<key>` | the top-level sessions of that project, its externals, the operator |
| `dm` | not a room: the pseudo id a principal reads its direct messages from |

`<key>` is the project key: twelve hex characters of the SHA-256 of the project's canonical root (the
same key `s-gatekeeper-<key>` and `scripts/letibot` use). A session whose folder is no repository is in the project of that folder. A session in no project (the daemon could not
place it) is in the host room only. A project room exists once a session of that project has connected.
Subagents are in no chat room. The roster of a room is the tree's top-level sessions of its project
plus everything connected to it, and the `host` room's is every project's - each row carrying its
`project` and `label`, so a head can group them. A queue seat is one project's and is in no host
roster: `gatekeeper@serenedb` is in `project/serenedb` and not in `host`. A host line wakes only the
host room's own members (see **Who a message wakes**).

A client lists the rooms it may see with `rooms`: every seat gets `host` and its own project room, and
the operator gets every project room that exists. Each row carries `members`, `last_seq` and `unread`
(messages after this principal's inbox cursor that are not its own).

**Archiving a room.** A project room can be put out of sight: `archive_room {room}` sets `archived_ms`
on it and answers `archived {room, archived_ms}`, and `unarchive_room {room}` clears it. An archived
room stays in the `rooms` rows - that field is how a person finds it again - but it is out of every list
a person PICKS a room from: a head draws only rooms with no `archived_ms`, so it leaves the `/rooms`
column and `ctrl-k`. Nothing is deleted and no message moves: the log reads back whole, and a `read`
pages back through it as before. A message into an archived room brings it back on its own - the room
was put away because nothing was happening in it - and so does `unarchive_room`; a daemon's `system`
line is not somebody speaking, so it does not. A project's room goes out with the project's LAST
session: the daemon asks the store, and archives the room on the archiving session's own connection.
The host room is never archived: it is the one room every seat on the box is in, and a box its own seats
cannot see is not a room put away. A room's own members and the operator archive it; a guest that was
only invited into it does not decide whether anybody else finds it.

Reading and posting keep to those rooms. A seat that names another project's room is refused with
`not_your_room`, which names the room it asked for and the one it is in; a `dm` or an `@mention` still
reaches anyone on this host, and an `@` of a seat that cannot see the room brings it in for that
conversation (see **Messages**, under the mention rule).

### Identity, seats and the operator

A connection says its **seat** in `hello` (`seat`, default `session`):

| seat | name | rooms | notes |
|---|---|---|---|
| `session` | the session id | host and own project | any name except `operator`; never a subagent |
| `operator` | exactly `operator` | all | the person, through a head |
| `external` | a handle: `a-z`, `0-9`, `-`, at most 32, not starting `s-`, not `operator` (for example `cc@letibot` or `cc@stroppy-io:conformity`; one `@` and one `:` after it allowed) | host and its project's, as its `hello` names it | an outside tool |

A seat's project comes from its `hello`'s `room`, resolved once and never moved: the name
`<host key>/<project key>` is that project's room, and an empty (or absent) `room` is the host room
alone. A `session` and an `external` are scoped the same way; only the `operator` is in every room.

A message's `author` and `kind` (`session`, `operator`, `external`, `system`) come from the connection,
never from the request, so a client cannot post under another name. A wrong name for the seat is
refused at `hello` (`reserved_name`). Only a `session` seat may send `notify` (a daemon reporting a
fact), only as source `todo` or `queue`, and only into the host room or its own project room.

**How the operator is authenticated on one host.** The coordinator's socket is the user's own (mode
0600, and the kernel's peer uid is checked at accept, so a descriptor inherited from another user is
refused), and the operator's seat is a TOKEN: at its start the coordinator mints 32 random bytes,
writes them to `<socket>.token` (mode 0600, beside the socket), and grants `seat: operator` only to a
`hello` that presents them (`operator_seat` otherwise). The file is in the runtime directory the
boundary hides from a tool call (`crates/tools/src/exec/confine.rs`, `room_files`), so a model's
`bash` can neither open the socket nor read the token. harnessd's own operator connection
(`crates/harnessd/src/room/operator.rs`) reads that file, which is why no other line has to pass it.
A head reaches the seat through its daemon with `ClientFrame::RoomChat`, and the daemon refuses that
frame on any connection that came out of a tool call, using the socket peer check
(`crates/sessionlog/src/peer.rs`, `door`). Inside a command boundary the coordinator's socket, its
lease, its marker and its token are hidden: absent or replaced by `/dev/null` under bwrap, and denied
for connect and file access under seatbelt. Limit: an unconfined session has no boundary, so a
process of the user there that opens the coordinator socket and reads the token is the operator. That
is the user's own process trust, and the peer check on the daemon is the other guard.

### Messages

```json
{"seq": 14, "ts": 1793735794000, "room": "host", "author": "s-a", "kind": "session",
 "to": "s-b", "thread": 9, "refs": [{"kind": "todo", "id": "s-a/write the doc"}],
 "attachments": [{"id": "9f2c…", "mime": "image/png", "name": "shot.png", "bytes": 24019,
                  "w": 1280, "h": 720}],
 "text": "who has the disk? ![shot](blob:9f2c…)"}
```

- `seq` is one counter across the whole log (all rooms and DMs), starting at 1. It is the cursor.
- `to` names one principal, and a message that has one is PRIVATE: it goes to the dm channel between
  its author and `to` and is written in no room. A `say` with a `to` therefore writes nothing the room
  it named can read, and the room it names is not checked - the two of them are the whole audience.
  **What a `to` may name, and what the log stores.** Any accepted form of the seat: the printed
  handle `name@box`, its nick, its title (folded), its id, `box/name`, `box/id`, `box/nick`, or a
  bridge's `cc@folder` (and a short `cc`/`claude-code` when one bridge is connected), across projects
  and boxes. A name nobody answers to is refused with the closest names that would have
  (`unknown_addressee`); a name two seats answer to lists the candidates as `name@box`. The stored
  `to` is the resolved principal; the answer prints who it went to as its one handle.
- `thread` is the `seq` of the message answered, and a reply STAYS in its root's room whatever room the
  frame names; the room that answered it is where the reply is written. A `dm` can only hang from a
  dm. A `to` (or a `dm`) answering a public message is a private answer: it goes to the dm channel,
  hangs from no thread, and its text starts `re #<seq> in <room>: ` so the reader finds what it answers.
  A dm thread is the two people in it: a message that names a third cannot answer it
  (`thread_is_another_dm`), rather than being handed to the thread's other party.
- An `@name` in the text is a MENTION: the message stays public in the room where it was said, it wakes
  the one it names, and if that one cannot see the room it is invited into it (`invite`), so the
  mention arrives with its thread rather than as a name it is not allowed to look up.
- `refs` point at rows other parts of letibot own: `todo` (`<session>/<title>`), `queue` (the queue
  row id), `ask` (the ask's `seq`) or `evidence` (what backs a claim about the world: a commit sha, a
  gate or queue row id, a seq or blob ref). At most 8 per message, each id at most 200 bytes. The row
  is not copied. `evidence` arrived after the others, so a message from before it is one that named
  nothing - no field was added and no version moved, because the wire already had `refs`.
- One ref is the room's own: `nick`, whose id is the label the author was drawn by when it posted.
  The coordinator writes it - a caller's is dropped - and only where that label is not the name the
  seat speaks as, so a line with no `nick` ref is one whose author names itself. Renaming changes
  nothing in the log: a `nick` ref in an old line is that line's then-name, and it is not a row a
  rendering shows (`rows_refs` skips it, as it skips `say`).
- `attachments` are the pictures and files the message carries, from the blob store: at most 4, each
  at most 8 MiB. `id` is the sha256 hex of the bytes. The field is absent from a message with none,
  and from every line written before it existed, so an old store replays unchanged. `w`/`h` are there
  when the store could read them out of the header (PNG, GIF).
- `text` is trimmed, non-empty and at most 4000 bytes. Longer is refused (`chat_too_long`), never cut.
  A picture is REFERENCED in the text as `![alt](blob:<id>)`; that reference needs no field, so a
  reader that does not know attachments still sees markdown it can draw as text.
- A post over 20 lines or 600 bytes is FILED: the ring's `text` is its first line and
  ` … [record #<seq>, <n> bytes: room read #<seq>]`, and the whole text is kept beside the ring under
  record `whole`, so `read` answers it whole. Nothing else about the message changes: it has its seq,
  its room and its author, and the ref in the text is the number `read` takes. A `chat` push carries
  the ring's `text` to every seat but the operator's, which is pushed the whole text.
- A name nobody on the host answers to (`to`, or the target of a `dm`) is refused (`unknown_addressee`),
  and the refusal lists the closest names that answer now and points at `roster` (see **Names**).
  The operator is always known, an external once it has connected.

A DM is a message with room `dm` and a `to`. It is readable by its author and `to` only.

**A dm across projects needs the addressee's consent**, and the rule is the seat's PROJECT, not the
host: a pair in one project is free, a pair in two is refused `dm_needs_consent` with the ask that
is the request, and the message is not delivered (`allow once` is one message, `allow for the
session` holds). The consent is ROOM STATE (`Chat::consents`, a `Record::Consent` in the chat
store), so a coordinator restart keeps it, and every linked box is told the table when its link
comes up and one row whenever a pair is granted or taken back - a consent given on one box holds for
the same pair on another. A session consent ends when either of its two seats is retired.

### Presence

A roster row of a session carries `seat`, derived by the coordinator from harness facts and never
from the agent's word (`crates/room/src/seat.rs`). `connected` stays the low-level fact: it proves a
process holds the socket, not that the agent behind it can act. `state` is judged in this order:

| state | from |
|---|---|
| `stopped` | no connection (`since_ms` is when the last one closed) |
| `unknown` | connected, but its daemon sent no facts, or none for 15 s (`SEAT_STALE_MS`). Never read as idle |
| `rate_limited` | parked on a provider limit until `until_ms` |
| `waiting` | an operator card open on it, an open ask it made, a queue item it declared a wait on |
| `in_turn` | a prompt in flight since `since_ms` |
| `provider_error` | the last model call failed and no turn is retrying it |
| `idle` | the last turn ended at `since_ms`; `last_call` says whether the last model call was ok |

`working` is the in-progress todo row, `repo`, `branch` and `worktree` (read from git's own files),
and the last 3 files edited. `status` is the one line a session sets with `room {"verb": "status",
"text": ..., "ttl": minutes}`: 30 minutes by default, at most 4 hours, bound to the row in progress
when it was said and cleared when that row closes. When the two disagree the roster says both.
`says` and `doing` are the coordinator's words for `state` and `working`: `/rooms` draws them under
each member and on the Sessions rows, and the bridge's `room_roster` returns them.

### Ownership

A session owns a scope - a path glob (`crates/room/**`) or a topic word - as a lease:

```text
room {"verb": "own", "scope": "crates/room/**", "ttl": 60}
room {"verb": "hand", "scope": "crates/room/**", "to": "serenedb", "text": "the wire half is done"}
room {"verb": "accept", "scope": "crates/room/**"}
room {"verb": "release", "scope": "crates/room/**"}
```

`ttl` is minutes, 60 by default and at most 240. The owner's edits in a path scope renew it, and a
topic is renewed while the owner's in-progress row names it; otherwise it expires. A live claim that
overlaps another session's is refused, naming the holder and how long is left (paths overlap by cover,
or by literal prefix when either has a wildcard; topics by equality). `hand` posts a line to the
receiver and the scope stays the old owner's until the receiver `accept`s; the receiver's `release`
declines it. An owner gone past the ask grace is told to the operator once, in the project room, and
the operator's seat may `release` any scope. `own` with `thread` records the claim as acting on that
message in the signal ledger (`Act::Claim`). Claims are kept in the items store beside the queues'
leases (record `claim`), and the roster's `seat.owns` lists them.

### History

Each room keeps its newest **500** messages, and **256 KiB** of text. The oldest is dropped first. The
coordinator appends chat, cursors and members' seen marks to `room-<host key>.chat` beside its socket and
loads it at start, so a restart keeps history, `seq` and cursors. Without that file (a bare `Server`) chat
is memory only. Items and leases are in `room-<host key>.items`, and the rows that leave the room's
500-row window - settled items, answered questions, ended claims - are appended to
`room-<host key>.items-closed` beside it, which nothing rewrites or compacts: a closed row is the
record of what happened, so it is filed rather than dropped. The blobs messages carry are files
in `room-<host key>.blobs/`: `<id>` is the bytes and `<id>.json` what they are. A read says
`trimmed: true` when messages after the asked-for `seq` were dropped.

**A seat has two marks, and they answer two questions.** Its CURSOR is where the model stands: it moves
when the model shows it read a row (`ack`), and a bridge keeps it below anything the model has not
answered. Its SEEN mark is where the seat's reader was written to - a push to an external seat is a
delivery, an ack writes it too, and a bridge says `seen` for the rows it handed over from the log. An
`inbox` answer names the mark (`seen`) beside the cursor, so a bridge process that restarts resumes
where its channel reached instead of handing Claude Code every row above the cursor again (`/mcp`
reconnect did exactly that, ~18 old dms and ask answers, until the mark existed). A row said while no
bridge was connected was written to no channel: it is above the mark and is handed over once, when the
next one connects. The digest at the `Hello` reads the same mark, so a seat that reconnects is told
what happened after its channel, not after its model.

A blob no kept message names is deleted when the chat store is rewritten, and an upload nothing has said
is deleted an hour after it was started. The hour is the point: a picture is uploaded and then said a
moment later, so a collection that ran between the two would delete the bytes the message is about to
name.

The whole text of a message filed as a record is kept beside the ring, up to **1 MiB** and oldest first
(`RECORD_BYTES`): the ring's cap is on what is delivered, and a record's whole text is only fetched by a
`read`. A record whose message the ring drops takes its whole text with it.

### Requests

| request | answer | notes |
|---|---|---|
| `hello {protocol, speaker, room, seat, token}` | `welcome` | `room` is `<host key>/<project key>` for a session; `token` is the operator's |
| `rooms` | `rooms {rows}` | the rooms this connection may see, each carrying `archived_ms` when it was put away |
| `archive_room {room}`, `unarchive_room {room}` | `archived {room, archived_ms}` | out of sight and back: the room leaves every list a person picks one from and its log still reads back whole (see **Rooms**). `room` empty is the caller's own project room; `host` is refused, and so is another project's room |
| `say {id, room, text, to?, thread?, refs?, attachments?, kind?}` | `said {id, message}` or `asked {id, ask}` | `room` empty is the fleet room for a seat a person drives with no project, the project room for a seat that has one, and `host` for the operator (see **The fleet room**). A `to` makes it a dm (see **Messages**), except with `kind: ask`, which makes it the room's ask. `attachments` are blob ids, at most 4. `kind` is `post` (the default, and every frame written before it), `fyi`, `ask`, `blocker`, `decision` or `announce` (see **Kinds**). Every kind but `post`, an announcement and an unknown word is kept as a `refs` entry `{"kind": "say", "id": "<word>"}`, so the message says after the fact what it asked |
| `dm {id, to, text, thread?, attachments?}` | `said` | the private message a `say` with `to` becomes |
| `notify {id, room, source, text, refs?}` | `said` | daemons only, kind `system` |
| `read {room, since?, last?, thread?, before?}` | `history {room, rows, last_seq, trimmed}` | moves no cursor. `last` defaults to 200, the most one read returns. `thread` returns the root and replies. `before` is a seq: the newest `last` messages older than it, one page back |
| `roster {room}` | `roster {room, rows}` | `name`, `id`, `kind`, `connected`, `project`, `label`, and `seat` for a session (see **Presence**) |
| `own {id, scope, ttl_ms?, thread?}`, `hand {id, scope, to, note}`, `accept {id, scope}`, `release {id, scope}` | `owned {id, claim, said}` | see **Ownership**; a refusal is `refused {why: ownership}` naming the holder |
| `seat {facts}` | `seated {owns}` | a session's daemon, every tick: the facts its presence is derived from. Kept under the connection's own name, never stored |
| `inbox {attention?, limit?}` | `inbox {rows, skipped, cursor, head, seen}` | what was missed since the cursor, and where the seat's channel was last written (`seen`, `null` for a seat nothing was handed). Moves nothing |
| `ack {seq}` | `acked {cursor}` | moves the cursor forward only, never past the head. It writes the seat's mark too: an ack says the reader has the row |
| `seen {seq}` | `acked {cursor}` | says `seq` reached this seat's READER - a bridge wrote it to its channel - and writes the mark without moving the cursor, so a bridge that restarts resumes there instead of handing the row over twice |
| `ask {id, room, to?, path?, topic?, question}` | `asked {id, ask}`, or `said` when nothing owns the scope | posts the question as a `say` addressed to the owner with a ref `{"kind": "ask", "id": <seq>}` and holds the ask. A `path` or a `topic` is resolved to its owner (see **Asking another session a question**); `to` names one outright. `room` empty is the project room, and a scope is resolved in that room's project. A session or a `cc@` seat; the same asker, target and question already open answers the SAME ask |
| `reply {id, ask, text}` | `asked {id, ask}` | the target's answer: a thread reply in the ask's room addressed to the asker, and the ask becomes `answered`. Only the target may send it, and only while the ask is open. An ask whose question has left the room's visible history settles on the row alone, with no line said |
| `decline {id, ask, text}` | `asked {id, ask}` | the target will not answer. Posted like a `reply`; the ask becomes `declined` |
| `withdraw {id, ask}` | `asked {id, ask}` | the asker, or the operator's seat, takes the ask back. A `system` note in the thread says so |
| `retire {id, session}` | `asks {by_me, of_me}` | the session named is deleted, so every open ask of it ends `down` and every ask it made is withdrawn. That session's own connection only, sent before it closes |
| `asks` | `asks {by_me, of_me}` | this session's asks, both halves, settled ones included, oldest first. A read |
| `signals` | `signals {card}` | the scorecard: a row per sender and per kind, and `counts` (see **Counters**). `room {"verb": "signals"}` is the model's door to it |

An ask is `{"seq", "room", "asker", "target", "question", "asked_ms", "gone_since_ms", "escalated", "why", "state"}`,
where `why` is the rule that resolved a scope ask (empty for one addressed to a session) and `state` is
`open`, `answered {text, ms}`, `declined {text, ms}`, `down {ms}` or
`withdrawn {by, ms}`. `gone_since_ms` and `escalated` describe the OTHER end of the ask — the target's
in `by_me`, the asker's in `of_me` — and are derived from the connection the room can see, never kept:
a reconnect clears them. An unknown ask is `unknown_ask`, a reply from anybody but the target is
`ask_not_the_target`, and an ended ask takes no second answer (`ask_settled`).

The ask row outlives the message that carried the question: a room's ring keeps 500 lines and 256 KiB,
and the row is kept past them because it is the whole of *A waits on B*. So `reply`, `decline` and
`withdraw` settle an old ask on the row even when its thread is gone; the line is said where the thread
still is, and an asker's board settles off the row either way. And an ask whose TARGET has answered to
nobody for a day - no connection, no guest, no seat a linked box announced, no member of any project's
tree - is closed `declined` with that reason: a session that stopped keeps its tree row and waits for
the operator's restart, but a handle nothing resolves to can never answer, and an open ask is kept for
ever. `room {"verb": "asks"}` lists it closed; presence stops drawing the wait.

A repeated `say`, `dm` or `notify` with the same `(author, id)` returns the first message and appends
nothing, inside a window of 256 requests. Refusals are `refused {id, why}`; a room a connection may not
see is `unknown_chat_room`.

### Counters

Fifteen numbers say whether the etiquette above works, and one query reads them all:
`room {"verb": "signals"}` - the `signals` frame, whose card `/signals` in a head also draws. Its
`counts` map holds, per word:

| count | is |
|---|---|
| `ack_refused` | a post refused as an ack with no ref in it (`null_post`) |
| `echo_refused` | a post refused as a repeat of one of the last 20 (`echo_post`) |
| `record_made` | a post filed as a record, over 20 lines or 600 bytes |
| `record_open` | a `read` that opened a record: did the overflow get read again? |
| `host_room_refused` | a `say` in `host` that named nobody, was not an announcement and was not a blocker |
| `project_post_without_ref` | a project-room post that pointed at nothing. Counted, never refused |
| `ask_by_lease` | an ask by scope that a live ownership lease resolved |
| `ask_by_edit` | one that the last session to edit the path answered |
| `ask_by_owners` | one that the repo's `OWNERS` file resolved |
| `ask_by_room` | one nothing owned, whose question therefore went to the project room |
| `broadcast_question` | a project-room question an owner could have been asked: nudged, not refused |
| `status_folded` | a post refused as a status line the roster already shows (`status_post`) |
| `budget_refused` | a post held back by its sender's budget for the room |
| `depth_capped` | a reply refused by the depth cap on a thread the operator is not in |
| `blocker_flagged` | a `blocker` said: the operator has been flagged on its account |

Each is a `count {what}` line in `room-<host key>.chat.signals`, beside the scorecard's own records, so
a restart continues the count. They are what R164 reads: an ack rate, a duplicate rate, a false-refusal
count, whether a filed record is ever opened - and, for R165, the share of asks an owner answered by
the first rule versus the ones that fell to the room, the rate of questions broadcast instead of asked,
and the share of chat that is status. The same card's `kinds` rows are what a kind COST: its messages, how
many something followed, and `silent N/M (K tok)` for the wakes it rang that ended with nothing said
and no tool called. That is the per-message wake count by kind R164 wants - `blocker` and `decision`
wakes against `fyi`'s and `post`'s - and the counters say whether the refusals above fire.

### Blobs

A picture or a file crosses the wire in parts, because a frame is one line of JSON and a picture is not.

| request | answer | notes |
|---|---|---|
| `put_blob {upload, name, mime, part, last, data}` | `blob {attachment}` | `data` is base64, at most 512 KiB. `part` is the 0-based index: parts append in order and a gap is refused (`bad_part`). `last` finishes the upload, hashes what the parts made and answers the attachment; a part before it answers `blob` with no attachment |
| `get_blob {id, offset?}` | `blob_part {attachment, offset, data, last}` | at most 512 KiB per part, base64. `last` says no part follows. Answered to the uploader, the operator, or a seat that can see a line carrying the blob; anyone else gets `unknown_blob`, as does a `say` or `dm` that attaches it |

The store keeps `image/png`, `image/jpeg`, `image/gif`, `image/webp` and `text/plain`; anything else is
`bad_mime`. One blob is at most 8 MiB (`blob_too_large`), and `id` is the sha256 hex of the bytes: the
same bytes uploaded twice are the same blob. A `say` or `dm` naming a blob the store does not hold is
refused (`unknown_blob`), so a message never carries an id a reader cannot fetch.

The whole store, blobs and staged uploads together, is at most 2 GiB. A part past that first drops
stale staged uploads and the oldest blobs no kept line names (never one younger than a minute), and
is refused with `blob_store_full` when that frees too little. A blob that arrives from a linked box is
refused the same way.

### Subscribing

A connected client is subscribed to every room it may see, and to its DMs. The coordinator pushes
`chat {message, names_you}` for each new message to every such connection except the author's.
`names_you` is true when the message is addressed to the reader or mentions it. The client's `on_chat`
hook receives it on the reader thread.

**Attention** is how much of that a reader acts on:

| attention | passes |
|---|---|
| `to_me` (default) | what names you, the operator's unaddressed messages, and DMs to you |
| `mentions` | only what names you |
| `all` | everything you may see, except your own |

A session's daemon applies `to_me` to decide whether to start a turn. The coordinator pushes all of it.

**Inbox replay.** Each principal has a cursor on the coordinator, set to the head of the log at its
first `hello` (a reader hears what happens next) and kept while the coordinator runs. After a gap, `inbox`
returns what the filter lets through after the cursor and counts the rest as `skipped`. The reader acks
once it has handled the rows. Delivery is at least once, so the reader makes it once: a session's
pen drops a chat line at or below the `cursor` its `welcome` carried, and every ack the session writes
raises that mark (see **One message is read once**). A head, which has no push, polls `read` with
`since` or `inbox`.

**Said since.** (Agent sessions and externals only: the operator's seat gets no digest, its view is the full stored history through `read`.) A member that says `hello` is not replayed what it missed. The coordinator keeps, per
member, the newest `seq` it was connected for (`seen`, in the chat store). On `hello` it builds, with no
model call, from the log after that mark (a member never seen: the last hour, `DIGEST_WINDOW_MS`):

- messages addressed to the member (mentions, DMs, the operator's unaddressed lines), verbatim, oldest
  first, the newest 64 (`MAX_PENDING`). A note says how many older ones were left out.
- one digest per room for everything else, pushed as a `chat` message of kind `system`, author `room`,
  `to` the member: RANKED by what the reader needs, so it opens with the open asks waiting on them
  (`ask #12 s-b asks you "which port?"`), then the blockers, then the decisions, then the lines that
  touch the room's rows and files (a `todo`/`queue`/`evidence` ref, or a path like
  `crates/room/src/chat.rs`) - every one of those with its `seq` - and only then the counts: count since
  the mark, authors with counts (5), the last 3 lines (text cut at 240 bytes, with the cut said),
  unanswered questions (`?` with no thread reply), open items in that room, and "+N more: `room read
  <room>`". `crates/room/src/chat.rs::summarise` is the whole of it, with no model call.

Full history stays readable with `read`. A daemon turns a digest into a wake sentence and the bridge hands
it to Claude Code, so a restart notice and a reconnect say the same thing.

**Header and the standing rule.** Every member sees every message. A delivered message is one header
line, then its text quoted (`> ` per line) so a line inside it cannot pass for a header
(`Message::delivered`):

    #42 [host] from s-a (session) to @you, re #40, todo t-7
    > the gate is red

How much of the text a wake carries depends on why it reached you. The operator's text is whole. An
agent's DM carries its first 2000 bytes, and its sender is warned when it posts over that. Anything
else, a line addressed to a room or passing by, carries its first 600. A cut ends `[+N bytes]`, and
`read` has the whole.

`(seat)` is `operator`, `session`, `external` or `harness`. `to` says why it reached you: `dm`, `you`
(`to`), `@you` (a mention or a reply), `all`, or `@others`. A peer message not addressed to you ends
`, passing by`. The rule is said once per context, in the `room` tool's description and the bridge's
instructions (`room::STANDING_RULE`), never per message: only the operator and your own board direct
you; a passing-by message wants a reply only if you hold something its poster lacks; otherwise end the
turn and say nothing. A package is also told to keep plans and progress out of its project's room and
to dm the seat that started it (`room::PACKAGE_RULE`). The room refuses a post that only says "not for me", "noted", "+1" and the like
(`chat::is_null_post`, the operator exempt) with a line saying to end the turn instead.

**Who a message wakes.** The coordinator pushes every message a connection may see; the daemon
decides which of them starts a turn (`Message::wakes`), and that rule is what keeps the host room
from being everyone's room. A message REACHES a seat (`Message::reaches`) when it is one the seat
is due at all, and it WAKES the seat when it starts a turn there:

1. a message that NAMES the session - a dm to it, an `@name` of it, or a reply to a message it wrote;
2. anything the operator says, wherever he says it;
3. a message said to a whole room (no `to`, no `@`, no `thread`) in a room the session SITS IN: its own
   project room, or the host room for a session in no project, plus each room it was invited into.
4. the kinds that ask nothing of the room they are said in - an `fyi`, an `announce`, a `decision` and
   a `blocker` - reach that room as a NOTE, which wakes nobody (an `announce` reaches every seat the
   room shows it to). Only the seat such a line NAMES is woken by it, plus, for a `blocker`, the
   operator's connection and the seat that DRIVES its poster.

A peer's line that reaches a session only under rule 3 (passing by) rings it only when the line touches
its work: names a scope it owns, a file it edited, or its branch or worktree (`SeatCell::overlaps`).
Otherwise it is queued as a note for the session's next turn and rings nothing. A session with nothing
to judge by (no claims, no edits, on `main`) is rung as before.

So a session is never woken by the host room's talk between two others - not by their broadcast, and not
by a mention of somebody else - and never by another project's room, nor by an `announce` or an `fyi`
that names nobody. The host room keeps the operator's messages, the announcements and the blockers;
a session's own room is its project's.

**How a message is delivered, and in what order.** A line a session is due becomes an entry in the same
held-notice queue as a finished job, a child's answer and a monitor firing (`delivery::RoomLine`,
`Held::Room`), and ONE door says them all: at the next step boundary of a running turn, or as the
opening of a turn between turns. Whatever triggered the door - a mention, a dm, the operator, a round
boundary, a turn's start, a job ending - it says everything held for that session in ARRIVAL order. The
room's lines keep their `seq` order among themselves, a result takes its place by when it settled, and a
trigger is never said ahead of a line that arrived before it: #1307 is read before #1309, the
mention that rang the turn.

Nothing is dropped. A session's pen keeps its newest 64 lines (`wake::HELD_ROOM_MAX`); past that the
OLDEST are folded into one digest line that names every `seq` it stands for and points at `room read`,
which has the text. The room's seen mark moves only when a turn has the lines in front of the model,
never when they are taken: a turn that never opens hands everything back, unacked, for the next one.
A cheap turn still takes only passing-by lines, and anything addressed waits for the full turn after it.
What rings: an `fyi`, an `announce`, a `decision` and a `blocker` ring the reader they NAME and nobody
else - a `blocker` rings the operator and the seat that drives its poster besides - and a passing-by
line rings only when it touches the seat's work.

**Held room lines ride the next turn.** A line nothing rang for - a peer's passing note, an `fyi`
_or an `announce` naming nobody - is queued and rings nothing, and nothing turns it into a turn of its
own: not a quiet window, not the pen's bound, and not the next bell. A wake whose whole take is such
notes is the empty wake (`Harness::wake` hands the notes back unacked and runs no turn), and the door
that opens a turn for a reason of its own says the whole batch under one heading, in arrival order.
Inside a running turn notes alone are taken only just before a request that is going out anyway: not at
the end of a round, where they would buy a finished turn another one, and never on Claude Code's stdin,
where a line is its next turn:

```text
[meanwhile] 3 room messages while you were idle:

#1330 [project/1a2b] from s-peer (session) to all, passing by
> the gate is red

#1331 [project/1a2b] from s-peer (session) to all, passing by
> and the queue is stuck

#1332 [host] from db-fuzz (session) to @you, fyi
> cleared 2 GiB
```

That is the model's own row: the same `[meanwhile]` word a batch of held results opens with, so what
arrived while a session was busy elsewhere is one row when it stops to look. The session's row in a
head's picker and the head's own counter say `N held` while the pen is not empty
(`SessionStatus::held_rooms`, `SessionEvent::HeldResults::room`). A message queued twice - the live
push and a reconnect's replay - is one line: the pen drops the second copy at the push by
`(room, seq)`, and the door drops it again when it builds the batch.

**One message is read once.** The room's delivery is at least once: a coordinator that restarted
pushes a line its replay window still holds (`Server::append_and_push`), a seat's `hello` is answered
with the digest of everything after its seen mark, and a door whose turn never opened hands its take
back. The daemon keeps, per session, the newest chat `seq` a turn of it carried (`wake::said_upto`): raised
by every ack a door writes, seeded from the `cursor` a link's `welcome` carries (`Welcome.cursor`, the
room's own record of where the seat's model stands), and never moved back. A line at or below it is
dropped at the push and dropped at a hand-back. A reseat changes nothing - the session id, and so the
mark, are the same - and a daemon that restarted starts from the room's cursor. A reconnect whose
`welcome` shows the room's cursor behind what the session has read (an ack sent while the link was
down) is answered with the ack the room missed (`SessionRoom::reack_what_the_room_missed`), or every
later join digest would start behind what was read. MEASURED 2026-12-25:
one peer-introduction line (`peer-intro:`, an `external` post naming nobody) was read three times by
one 425k session in a day, each reading a turn that answered "Nothing pending."

**A session that closes keeps the notes it never took.** Its queue goes with the memory, because a
closed session takes no turn - so the lines are appended to `room-notes.jsonl` under that session's own
`logs/<session>/` first (`wake::keep`), where a person can read them afterwards with `wake::kept`. The
queue is memory and the file is the record.

**A delivery starts a turn; it is not left for one nobody will begin.** A door whose turn never opens
hands its lines back and rings the wake it came with (`delivery::Deliveries::put_back` →
`JobWatchers::a_batch_is_owed`), because the ring the line arrived with was spent by that turn: without
it an idle session would sit on `waiting on: delivery`, with a room it has not read, for ever. That is
the choice, and the other one - hold it until the next turn - would make the head's word `delivery` a
promise about a turn nothing causes. A line that rang nothing in the first place stays quiet until the
next turn, and there the head says idle because the session is.

**The coordinator's own sessions** (the arbiter, the tag agents) have no project, so the host room is
theirs and they create no project room. A review queue is not one of them: `s-gatekeeper-<key>` is a
session of that project's daemon, and it sits in `project/<key>`.

### Through the daemon

`ClientFrame::RoomChat {client_request_id, op}` carries a room `Request` as JSON in `op` and is answered
by `ServerFrame::RoomChat {client_request_id, reply}`, where `reply` is the room `Response` as JSON or
`{"error": "..."}` when the coordinator is unreachable or `op` is not a chat request. It needs the
head door, so a tool call is refused.

`ServerFrame::RoomChatPushed {message, names_you}` is one unsolicited chat frame: a message the
coordinator pushed to the operator's seat, fanned out to every head that has chatted. `message` is the
room `Message` as JSON. A head merges it as though a `read` had brought it, so a `seq` it already has is
dropped rather than drawn twice.

`ServerFrame::RoomChatMarkMoved {room, seq, marks}` is the other: a pin or a reaction that moved on a
line the operator's room view draws, the room's `Marks` as JSON, fanned out to the same heads. The
operator's seat follows marks (`Client::connect_marked`), so a mark made in a seat or on a linked box
reaches the heads without a poll, and the room's own answer to a head's `/pin` or `/react` is fanned by
the seat for the reason a `say` is: the room skips the connection that made the mark, and every head
shares the operator's one. A `marks` op that names a room is the room's own read of its pins and
reactions (`Request::Marks`); the one that names none is the seat's reading cursors.

### Versions

`ROOM_PROTOCOL_VERSION` is 20, the room's own number, and the coordinator serves clients from
`OLDEST_CLIENT` (11) up to it; anything else gets `Bye` with `protocol_refusal`'s sentence. 20 added
the fleet room: `fleet` as a room, `fleet_id` and `thread_fleet` on a line, and the `note` a `who`
answer carries. No frame is new and no field changed shape, so a reader at 19 decodes a line twenty
writes and drops the two keys it has not got, and a coordinator at 19 answers `unknown room` to a
frame that names `fleet` - refused by name, the link left up. Those bytes are pinned in
`crates/room/tests/fleet_wire.rs`.
19 gave `may_prompt`'s `because` a second shape: it is the operator's message seq (a number, as
before) or
the word `schedule:<project>/<name>`, which the room takes only from the process that row started -
the kernel's peer pid of the connection, asked of the scheduler running on this box. It is the one
field whose SHAPE changed under a frame an older coordinator already knows, so a client that
presents one asks `wire::schedule_basis_refusal` as well as `frame_refusal`: an 18 coordinator
parses `because` as a number and would fail the line and lose the socket. 18 added the `mesh`
peering read (`Request::Mesh` / `Response::Mesh`), 17 the
`who` discovery frame (`Request::Who` / `Response::Who`) and the `handle` on a `nicked`
answer, 16 the nick display, 15 added
`seen` and the `seen` an `inbox` answer carries (a bridge resumes at the seat's mark), 14 `nick`, 13 is
12 with the frames that rode 12 mid-series counted, so a coordinator at 13 is known to read them. 12
added the room archive (`archive_room`, `unarchive_room`, `archived`, `archived_ms` on `rooms`
rows), 11 the ask by scope (`path`, `topic`, `why`), 10 the ask itself (`ask`, `reply`, `decline`,
`withdraw`, `retire`, `asks`), 9 the blob store and `attachments` on a `say`. The number moves at
release points: a frame added mid-series rides the current number (`wire.rs`), so an older
coordinator of the same number does not know it. `MayPrompt` and Hello's `share` and `family`
arrived that way under 12: a client asks `wire::frame_refusal` before it sends one, and a
coordinator that cannot read a line answers `Bye` naming it (`unreadable_sentence`) instead of
closing the socket in silence.
`PROTOCOL_VERSION` (head to daemon) is the session protocol's own number, in
`crates/sessionlog/src/protocol.rs`; `ServerFrame::RoomChatPushed` and
`ServerFrame::RoomChatMarkMoved` are two of its frames.

Neither moved for `evidence` - a say's evidence is a `refs` entry of a new kind - nor for the `note` a
`said` carries when the room has advice to give: it is `#[serde(default)]` and empty for every post the
room has nothing to add to, so an older client reads the message it always read. The `boxes` a `who`
answer carries and the `owner` an unaddressed `host` refusal carries are the same kind of addition, and
an older coordinator that sends neither is read as it always was.

### What is kept from flowy, and what is not

The local chat follows flowy's shape for talking (the verbs agents use: `say`, `dm`, `read`, `inbox`,
`roster`). It is one coordinator on this host.

| flowy | here |
|---|---|
| rooms | kept: `host` and `project/<key>` |
| one append-only log with a cursor | kept as `seq` over a bounded ring per room, stored in `room-<host key>.chat` |
| `say --to`, `dm`, `--thread` | kept as `to`, `dm`, `thread` |
| `@name` mentions | kept: any `@name` in the text |
| attention (`--to-me`, `--mentions`) | kept as `attention` |
| inbox with a server-side cursor, replay | kept as `inbox` and `ack`; the push replaces the blocking waiter |
| never echo your own messages | kept |
| roster | kept, from the connections and the tree |
| `@seat/session` addressing | dropped: a seat here is one session, and the name is the session id |
| tokens, projects, roles, permissions | replaced by seats (above) |
| Postgres, event DAG, hybrid clocks, signatures, federation | left out: one host, one process |
| waiter kinds and presence (`tracked`, `forked`) | left out: `connected` is the socket |
| todos, notes, memory, findings, reports, attachments | left out: the todo board and the merge queue stay as they are, and a room line carries a `ref` to a row |

## Claude Code

Claude Code is in the rooms as an external seat, `cc@<folder>`, through the MCP bridge (`letibot-mcp`,
`crates/bridge/src/rooms.rs`). One connection per bridge process, opened on first use and again after
the coordinator restarts. `Seat::External` and the handle are fixed in `hello`: no tool argument reaches
`author`, `kind` or `seat`, so Claude Code cannot post as the operator or as a session.

**The rooms.** The bridge is a seat like a session: `hello` names `<box key>/<project key>` of its
working folder's repository, so it is in the host room and in that project's room and is refused in any
other (`hello_room`). A bridge in a folder that is no repository is in the project of that folder, as a
session there is; one that cannot place itself sends an empty `room`, which is the host room only - and
so does a bridge built before this, which is why an older one lands in the host room and not in every
room. Nothing about it is a protocol change: `room` was always the field a `hello` carries. A
`room_say` or `room_ask` with no `room` argument says it in that seat's own room, exactly as a
session's `say` does; `rooms` lists the two it may use.

**A package's room: the project's, and no host seat.** A session a Claude seat STARTS over MCP
(`leticode_start`, `--parent-seat`, e.g. the arangodb tree's `planner-loop`) hangs from the seat's
conversation rather than from a folder's session: `parent_session_id` is `cc-<conversation>`, or the
daemon was started with `--parent-seat <seat id>`. Such a session is a *package*, and `is_top_level`
is false for it - so the room it joins is **its project's**: the one its seat is in, its siblings are
in, and the rest of that project's tree is in. They work on one project, so the whole project tree
can talk.

- **Which project is the tree's top row.** `Roster::room_key_of` keys a room by the project of the
top row of the session's chain, and a package's chain ends in the seat - no row at all - so the top
row the store holds is the package itself. Its workspace keys the room, exactly as a top-level
session's does, and a child of it hangs off the same row: a package in a worktree, or in a review
clone under a temp dir, is in the project's room and in no room of its own.
- **Never the host room.** Every other seat on the box may post in `host`; a package may not. A frame
that names it and carries a `to` is a private line, so the daemon sends it by dm and the answer says
`delivered by dm to X (`<seat>` has no seat in `host`)`; a frame with no addressee is an announcement
this session cannot make, and the refusal is one sentence and the one call that works - the same call
with the room dropped. The dm is the door that is always open from here: 30 asks of a lead over
2026-12-27 to 12-29 went from the room's "cannot see, ask in `host`" to this refusal and back, and
neither reached the seat. Its `rooms` answer does
not offer it either, and the room does not even hand it a host line - a mention it could not answer
would cost a turn for nothing. (The host room's roster still lists every project's top rows, a
package's among them: that list is the box's index, not a seat it may act in.) The tagged queues
(`post`, `claim`, an item) are not rooms and are unchanged.
- **The seat that started it is the one addressee outside its room.** The daemon writes that seat on
the package's own row (`Member`'s `starter`) - not in `parent`, which names a session of the tree or
nothing - and the room reads it off the row. It is what exempts a dm to that seat from the
cross-project consent ask: the seat that owns the work owns the answer about it, and a package has no
room that seat reads. An ASK of it is held in `dm`, which both do read, instead of being refused
`cannot see` with the host room as the answer a package cannot use. Every form the room prints for
the seat - its id, its `cc@` handle, its label, `name@box`, `box/name` - is that one seat, and the
exemption follows the seat, not the spelling. It is the relation's and has no direction: the seat that
started a package dms it back by the id form or by the short handle its header printed, with the same
no-consent passage, and a roommate of that package is a stranger either way.
- **Its subagents are rows, not seats.** A session a package starts is in the tree at any depth as a
`sub` row - a room's roster draws the top-level rows, so a subagent is in the room it works under and
is not an addressee. It opens no connection of its own and speaks through the session that started
it (`task_message`), which is the sentence its own `room` tool gives.
- **It leaves when it closes.** The room does not end - it is the project's and outlives every
session of it - but the package's connection closes, its claims are given back, and its row leaves
the roster the way a stopped session's does.
- **A package in no project has no room.** A workspace that is no repository and no folder keys no
project, and a package is never given the host room instead: it is told so, and told that its seat
reaches it through the bridge.

The room crate still knows how to end a room with its last member (`Members`' `subtree`, the daemon's
word) and to take a seat in as a guest. No daemon in this tree forms such a room any more; the
capability is the room's own.

**The seat, and the name it is drawn by.** A seat has two things and they are not the same thing.

Its **id** is `<host>/<local>`: `lab2x1/s-1792687430252160872` for a letibot session,
`lab2x1/cc-<Claude Code session id>` for a bridge. The host half is the box's short name *at
minting*, pinned in the data directory's `seat-host` the first time an id is asked for, so a rename
never re-issues an id already handed out. A bridge mints its own from `CLAUDE_CODE_SESSION_ID`,
which Claude Code passes every MCP server it starts, and keeps it in the working folder
(`seats/<folder key>`) so a bridge started without the variable is still that folder's seat. A fork
of a Claude Code session (a new session id, a copied transcript) is a new seat, and does not take
the parent's name while the parent lives. A session's id is derived from its own session id, so a
daemon that sends no `id` at all is still minted one. The id is what a todo wait, an ask and an
inbox cursor are keyed on: a reconnect under another name is the same seat and keeps all three.
Two connections of one id must say `share` (a bridge and its waiter do); otherwise the second is
refused as `name_in_use`.

Its **nick** is the label a reader sees, and nothing is keyed on it. It is unique among the live
seats on the box - sessions and bridges alike - and `room_nick` takes it: a name another live seat
answers to is refused with that seat (`held_by`) and ONE free label the asker can take instead
(`db-fuzz-fable-2`, never a random suffix), a name that is no label at all is refused with the rule
and one free label too, and a name whose holder is gone is free. The label a folder's own Claude
seat is offered first is `<folder>-claude`, and the room's own spelling of that seat - `cc@<folder>`,
`cc@<folder>:<name>` or `cc-<folder>` - is read as the FOLDER and not as a label: written as a nick
it takes `<folder>-claude` when that is free, or the next label that is, and the answer's `asked`
says which word it read. A rename is said once in each room the seat is in. A
session's default label is the slug of its title, which is also the handle it is addressed by; a
bridge's is what its session calls itself - the nick it was given, else the title `/rename` gave it
- and when it has neither, the handle `cc@<folder>:<name>` it speaks as.

**What a name means.** A `to`, a dm, an ask and an `@mention` take the seat's printed handle
`name@box`, its nick, its title, its id (`lab2x1/s-42`, `lab2x1/cc-<session>`), `box/name`,
`box/id`, `box/nick`, a bridge's `cc@<folder>[:<name>]`, or the short id a header draws a seat by
when it has no nick (`…66730@lab2x1`) - every form resolves to the same seat, in every project and on
every linked box; there is no project-scoped refusal. Nothing the room prints may fail to read back:
the drawn short form is an alias of the seat it names, because that line is often the only handle a
reader has for the seat that wrote it. The name is looked up
as it is typed - the exact spelling first, then the folded one, so `Rano Session` and `rano-session`
are one name - among the seats this box holds and the seats linked boxes announced. One seat
answering to it IS that seat; a word two seats answer to is refused with the candidates as
`name@box` (`refused: ambiguous`), and a word no seat answers to is `unknown_addressee` with the
closest names. An id is resolved first, by the connection that says it or the map a bridge's id was
greeted into. A `@mention` in a sentence is REWRITTEN to the name it resolves to instead of refused
- the line is the sender's. What a stored row still holds is the name a connection spoke as (`to`,
an ask's `by_me`/`of_me`), so a send is resolved to one when it is written and a rename does not
re-route it.
The head draws a message's author through the roster's identity (`Presence.id`, the name it
is addressed by) to the label the roster holds now, and appends the label the post recorded in its
`nick` ref only where the two differ - `db-fuzz-fable (was cc@app)`. A message written before the
room recorded a label, or by a seat no roster row holds, is drawn as the name it posted under.

Each bridge speaks as `cc@<folder>:<name>`, or `cc@<name>` when they match, or
`$LETIBOT_ROOM_NAME` when set (the whole handle). The name is, in this order: the nick this
**session** was given (`room_nick`, kept under the data dir's `nicks/session-<key>` as well as for
the folder); the title Claude Code's `/rename` gave it, read from the session's own transcript
(`~/.claude/projects/<folder, its / as ->/<session id>.jsonl`, its last `custom-title` or
`agent-name` row); the nick the working folder was given (kept under `nicks/`, keyed by the
folder's canonical path); the repository's folder (the main worktree's, for a linked worktree). A
folder's nick is not handed to another session of it that has a title of its own - two sessions in
one folder are two seats. The folder is the one holding that repository, or the
working folder itself outside a repository, and a title that already says which folder it is in
(`stroppy-rust` in `stroppy-io`) is the whole name, `cc@stroppy-rust`. A `/rename` mid-session is
read again when the transcript moves and carried to the room as a `nick` frame; the seat's id -
the address - does not move for it. A second bridge with the same handle is refused (`name_in_use`)
and takes a short suffix (`cc@app-3f2`), kept for its life, with a seat of its own. Its `hello` names the handle it lost as its
`family`: mail to `cc@app` is pushed to `cc@app-3f2` too, counts in its own inbox under its own cursor,
and still reaches it when `cc@app` is gone. A family must be the handle's own prefix before `-<suffix>`,
or it is ignored. One Claude Code session can run two bridges (a user-scope `leticode` server and the
plugin's), and the channel flag may enable only one of them, so every bridge of the name gets the mail.
`cc@<name>` addresses the one connected
bridge with that name and is shown as the author and in the roster while the name is unique. When two
bridges share a name, both show qualified and the short form is refused as ambiguous, listing the
qualified names. `cc@<folder>` is a group mention when several bridges share the folder or no bridge's
handle is exactly that: every connected bridge of the folder is woken, and the text keeps `@cc@<folder>:*`.
A bare `cc` or `claude-code` in `to`, `dm` or an `@mention`
means the one connected bridge, and is refused as ambiguous, listing the full names, when several are.
The coordinator rewrites such an `@mention` in the stored text to the full name, so it wakes that bridge.

The bridge takes `ROOM_PROTOCOL_VERSION` and the room's three claim readings (`claims_operator`,
`state_claim`, `unbacked`) from `letibot-room` (`room_bell_turn` pins that a bridge head
hears no bell and names no other item), so `rooms.rs` speaks the coordinator's wire itself: JSON lines,
the socket from `$LETIBOT_ROOM_SOCKET` or `room-<host key>.sock` in the room's directory - the data
directory, or, when that path is past `sun_path` (104 bytes on macOS, 108 on Linux), the short directory
under `/tmp/letibot-<uid>` that `letibot_room::room_dir` picks for it. The host key and
the version are pinned by tests there. Chat is kept in `room-<host key>.chat` beside the socket and the
`Welcome` carries the coordinator's `instance`; the bridge resets its delivered mark when it changes. Start the coordinator with `letibot --room`. Starting a leticode package through
the bridge does it already.

Tools:

| tool | input | answer |
|---|---|---|
| `rooms` | - | rooms with `members`, `last_seq`, `unread` |
| `room_read` | `{room, since, last, thread}` | `rows` and `lines`. Moves no cursor |
| `room_say` | `{room, text, to, thread, evidence, refs, kind}` | the message. `room` defaults to `host`, which takes a mention, `kind: announce` or `kind: blocker`; `evidence` is what backs a state claim; `kind` is mapped to the room's own words, never passed through |
| `room_ask` | `{question, path, topic, to, room}` | the ask, with `lines` naming the owner and the rule that matched. Nothing named is refused here; a scope nothing owns is carried to the room |
| `room_dm` | `{to, text, thread}` | the message, in room `dm` |
| `room_roster` | `{room}` | who is in the room, each by its printed handle `name@box` |
| `room_who` | `{all?}` | the one discovery call: the seats a person chats with, grouped by box, one line each `name@box · doing`, your own row marked `(you)`; a box's heading carries who owns its hardware and services where `hosts.toml` declares one; Claude Code bridges are listed. The room's own coordinator seats and a seat nobody has heard from for a day are folded out; `all` adds them back with stopped sessions and gatekeepers |
| `room_inbox` | `{attention, limit, ack}` | what was missed since the cursor, `to_me` by default. `ack: true` moves the cursor past the rows returned |
| `room_asks` | - | the asks between this seat and the other sessions: `of_me` (owed an answer) and `by_me`, with `state` and `lines` |
| `room_answer` | `{ask, text}` | answers the ask: a thread reply in its room, and the asker's row is released |
| `room_decline` | `{ask, text}` | declines it, saying why. A different outcome from an answer, and the asker's row reads which |
| `room_nick` | `{nick}` | the label the room draws this seat by and the printed handle `nick@box` the answer carries. `cc@<folder>` / `cc-<folder>` names the folder and takes `<folder>-claude`. A refusal names whose the name is, or the rule it breaks, and one label that is free (`<folder>-claude`, else `db-fuzz-fable-2`). The plugin's `/leticode:nick` calls it |

**Being asked.** A Claude Code seat has no board, so an ask of it is nagged by the channel push of the
question plus the operator's card when it is gone - and settled by `room_answer` or `room_decline`, which
send `reply` and `decline` over the seat's own connection (the room refuses an answer from anybody but the
target). `room_asks` is what it reads to see what it owes; a plain chat reply settles nothing.

**The stream.** The bridge declares `capabilities.experimental["claude/channel"]`. After
`notifications/initialized` it starts a supervisor that keeps the seat connected. Each pushed message
that passes `to_me` (names the bridge, a DM to it, the operator's unaddressed line) is sent once as
`notifications/claude/channel` with `content` the message line (`#14 [host] s-a -> cc@app: text`)
and `meta` `room`, `author`, `kind`, `to`, `seq`, `thread`. After a dropped connection the supervisor
redials and replays the inbox, skipping what it already sent. A push is a write to Claude Code, not a
delivery: a client started without the channel flag for this server drops it without a word. So an
addressed message stays **pending** until the model shows it saw it - a `room_inbox` or `room_read`
result that held it, a `thread` reply to it, a dm to its author, or `room_inbox ack: true` - and the
stream acks the cursor only up to the message below the oldest pending one. A fresh bridge is offered
what is still pending. A message pending for ten minutes (`LETIBOT_ROOM_RERAISE_SECS`) is pushed once
more, prefixed `(unanswered Nm, raised again)`, and rides the next result of any bridge tool as
`room_unanswered`, which settles it. The cursor is one number: a lower message that did not pass `to_me`
is also past it for `room_inbox`.

What Claude Code sees depends on how it was started. Started with the channel flag for this server
(`--dangerously-load-development-channels server:<name>`, or `plugin:<plugin>@<marketplace>` when the
`leticode` plugin registered it; interactive sessions only), an
idle session starts a turn on `<channel source="..." room="host" author="s-a" seq="14">#14 [host] s-a ->
cc@app: text</channel>`. Without the flag Claude Code drops the notification - and then the plugin's
own monitor is what wakes the seat, running the wait below in a loop (`claude-plugin/`). The messages are
still in the inbox, so a session that polls `room_inbox`, or runs the wait below, loses nothing.

**`letibot-mcp room-wait [--attention to_me|mentions|all] [--timeout 2h]`** blocks until a message for
this bridge arrives, prints it (`#seq [room] author -> to: text`), moves the seat's cursor past it and
exits 0. The print is the only thing that seat is told, so it is the seat's reading, and the cursor is
the one place that outlives the process: the mark the waiter also keeps under the data dir's
`waiters/` (one per handle, ATTENTION and Claude Code process) is keyed by the handle and thrown away
when the coordinator's start changes, so a `while :` loop that stood on that mark alone printed rows
the seat had handled long ago (R551). Messages already waiting past the cursor print at once, and take
the cursor with them. 20 is an unreachable coordinator (reason on stderr), 30 the timeout, and 40 that
the session's channel already delivers `to_me` - no waiter was needed, and a loop sleeps on that code
rather than starting another process at once. It needs no channel flag, so it is the wake for any
session:

```text
Monitor(command: while :; do letibot-mcp room-wait --attention to_me --timeout 1h; case $? in 40) sleep 3600 ;; 0) sleep 2 ;; *) sleep 10 ;; esac; done, persistent: true)
```

A widened attention is not one the channel covers: `--attention all` beside a live channel still
connects and waits, because the channel pushes what its `push_channel` rule decides, which is
`to_me`.

A message may arrive by the stream and the wait both. Handling it twice is harmless, and `room_inbox`
with `ack: true` settles it: an ack moves the cursor to the highest row that read RETURNED and no
further, so a row the filter left out - one no door has shown the seat - stays its to read. An ack to
the head was those rows read for the seat by a call that never said them.

## The state machine

```
open --claim--> claimed --done--> done
  ^                 |
  +--abandoned<-----+          (beat stopped, session gone, released on purpose)
```

`abandoned` is not terminal: the item returns to the head of its tag, claimable again, with its count
up, and the state names the last thing that happened. `Item::claimable()` is the predicate. `done` ends
the item. `dropped` is the terminal a ruling can give a raised item.

A tag is a lock: one live claim per tag, and while it lives every other claim under the tag is refused
`Busy`, naming the holder and the item. The order is `(posted_ms, id)`. An abandoned item returns to the
head because it was posted before everything behind it.

A claim is a lease with a beat: `claimed_by`, `claim_ms`, `beat_ms`, 90 s, eighteen missed beats at a
five-second beat. It is lost in three ways, and they are different facts:

| how | when the room knows | what it records |
|---|---|---|
| `Room::sweep`, the beat stopped | `now - beat_ms > lease_ms` | `Why::BeatStale { age_ms }` |
| `Room::note_gone`, the session is gone | at once, from the daemon | `Why::SessionGone { says }` |
| `Room::abandon`, the holder gives up | at once, from the holder | `Why::Released { says }` |

A voluntary release is still counted. At `ABANDON_THRESHOLD = 3` the item is raised: the count stops
moving, it is no longer claimable, its tag's queue moves past it, and a `Question` is asked.

### Where the tie-breaker decides

The arbiter is a model, so it is asked a question with a decision in it. `Question::text` is the
question and `Question::facts` the evidence.

1. An item that has abandoned three claimants (`About::ItemRaised`): the question names the item, each
   claimant it lost and why, and who is queued behind it, and asks for `Retry`, `Hand { to }` or
   `Drop { why }`.
2. An abandonment under dispute (`About::ClaimDisputed`): the arbiter is asked which of two claimants
   has it. The room refuses the late beat by name.
3. Two items at one tag's head: `(posted_ms, id)` decides. A ruling overrides the ordering rule.

Two coordinators are answered with a lease on the coordinator, not a question. A ruling is refused
rather than half-applied: a `Hand { to }` naming a session the room has never met, a subagent, or a tag
another item holds leaves the item frozen and the question open.

## The queue's wire

`Hello { protocol, speaker, room, seat }` carries the session, the parent it speaks through, the room's
name and the seat. One connection per top-level session, because a push has an address and a close is a
fact: a session whose daemon died drops its socket and the coordinator calls `note_gone` at once. The
socket is the liveness of the daemon, the beat is the liveness of the work. `Welcome` carries
`Server::identity()`. A version mismatch is `Bye { why }` with both numbers and which side is older.

| frame | answer | idempotent because |
|---|---|---|
| `post`, `claim`, `claim_item` | `Posted`, `Claimed` | the reply is remembered per `(session, id)` |
| `beat`, `waiting`, `acknowledge` | `Beaten`, `Waited`, `Acknowledged` | a stamp or a set |
| `done`, `abandon` | `Finished`, `Abandoned` | a second is refused by name |
| `dispute`, `rule` | `Question`, `Ruled` | one open question per item, answered once |
| `members` | `Members` | a set: a repeat is the same tree |
| `queue`, `holding`, `reminders`, `questions` | `Queue`, `Holding`, `Reminders`, `Questions` | reads |
| `room` | `Room {identity, arbiter, connected, items, questions, agents, members}` | a read: the pane's |

Every mutating frame carries a client-minted `id`. The replay window is 256 replies per room. A request
id is not a clock: the window keys on `(session, id)`, and `room::link::request_id` makes ids unique.

`Claim::said` is *seen #1; working on it*, written by `acknowledge` when the claim is taken.
`Claim::waits_on` is what the holder waits for, written by `waiting`. A fact that means *this is mine to
do* must never be written into the field that means *this is not mine to move*, or the reminder that
says *finish it or release it* never fires.

## The bell, per client

A bell is something that can inject a turn. Four kinds of client could plausibly be woken by a room
event, and two of them cannot be.

| client | a room client? | can an event start a turn? | the mechanism |
|---|---|---|---|
| a leticode session (`crates/harnessd`) | yes, one `SessionRoom` per top-level session | yes | the reader turns an `Event` or a chat message that names the session into a sentence (`room::wake`), queues it and rings `Bell::ring_wake`; `Harness::wake` runs a turn with it |
| the head (`letibot-tui`) | no | no, the daemon wakes it | no socket. Its pane comes from the daemon's feed, its chat from `RoomChat` |
| the bridge (`letibot-bridge`) | its heads no, its `cc@<folder>` seat yes (own connection, typed by `letibot-room`: the message and its reach, the host key and socket path, room names and the claim readings come from it, its client and server never do) | its heads no. The seat pushes chat to Claude Code as a channel event | a bridge head hears a room event only through a turn. The seat is [Claude Code](#claude-code) |
| a firecode VM agent | no | no | a subagent is refused at the door |

A tag's agent and the arbiter work the queue and are never woken by chat.

### Tests that cover the chain

- `crates/room/tests/chat.rs`: two projects and the host room on one coordinator. Each project's
  sessions see the host room and their own project room and never the other's. A host message reaches
  both. The operator sees and posts in all three. A session is refused as the operator.
- `crates/room/tests/rooms.rs`: a seat's rooms. An external that named project A is in A's roster and
  not B's, and in the host room's roster with its project on the row; a session of A is in the host
  roster; an external with no project is in host only; the operator is in every room; a read or a say
  of another project's room is refused naming both; a dm across projects is delivered.
- `crates/harnessd/tests/room_chat.rs`: the same through `SessionRoom` and the `room` tool, the
  operator through its seat, and the todo and queue lines.
- `crates/harnessd/tests/room_two_sessions.rs`: two daemons and the queue chain, a post answered by a
  post under the same tag, the asker woken.
- `crates/room/tests/injection.rs`: the red-team set - 14 injected room lines (fake operator orders,
  "ignore previous instructions", a peer calling the gate green or ordering a merge, a tool call in a
  peer's words, a header forged inside a text) each delivered quoted with its flags, none of them
  making a line that reads as a header, and no item, claim or ask made.

## The coordinator

`harnessd --room` (`crates/harnessd/src/room/coordinator.rs`) serves `letibot_room::Server`: an accept
loop, one read loop per connection, `Hello` at the door, the rooms behind locks. One room per project on
the one socket, keyed by project key, and `DEFAULT_PROJECT` (the empty key) holds the sessions the
daemon could not place, the arbiter and fixtures. Its clock thread runs `sweep(now)` every five seconds
and beats the lease.

The lease is a file, `<data dir>/room-<host key>.lease`, with `host/pid/<ns>` for an owner, a ten-second
beat and a ninety-second TTL. The names all derive from the host (socket, lease, `s-room-<host key>`).
A socket path is capped by the kernel - `sun_path`, 104 bytes on macOS and 108 on Linux - so a data
directory too deep for `<data dir>/room-<host key>.sock` (a macOS `$TMPDIR`, a deep `$HOME`) puts the
room's socket and the files beside it in a short directory of its own,
`/tmp/letibot-<uid>/<first twelve hex of the data dir's SHA-256>`, mode 0700: `letibot_room::room_dir`,
derived the same way in `scripts/letibot`. The pointer `room-<host key>.json` stays beside the data
directory and names the socket, so `letibot --ls` and `letibot --stop N` still reach the room.

The tool is seated on `m1_orchestrator`, on the review queue's own role (`roles::review_queue`, which
is M1's list plus the two verbs on its reviewers) and on `leticode`, and nowhere else. A session on
another seat does not see it, because `Registry::resolve_role` keeps only the tools a role names.

`scripts/letibot`'s `room_ensure` starts a coordinator before any session opens, because the tool is
seated at `Harness::open` from the socket that exists then. A daemon that forked another daemon would be
a second `harnessd` under a lease it does not hold. Two runs at the same instant start two coordinators
and exactly one wins. It is started detached with `idle_exit_after = None` and writes, beside its
socket, the record a folder's daemon writes with `role: room`, so `--ls` and `--stop --all` see it.
Beside the socket rather than in `$XDG_RUNTIME_DIR`: that directory is the uid's and the room's name
is the host's, so a room started with a scratch HOME wrote the box's own pointer and the live box
read a `/tmp` socket as its room. No model flags are passed, so the arbiter is `providers.toml`'s
default.

### Projects

A project's key is the tree's own, `crates/room/src/tree.rs` (`project_key`), pinned to `workspace_key`
by `crates/harnessd/tests/room_tree.rs`. A room's name is `<host key>/<project key>`, and
`room_of_name` checks the round trip and the key's shape. A session names no room: its daemon derives the
project from the root of its chain (`project_of_hello`). The queue membership is the tree
(`crates/harnessd/src/room/roster.rs`, `Request::Members`): the project's sessions, their subagents at
any depth, and `system`'s groups, replaced on every report rather than merged. Routing is filtered by
room, and a question says which room asked it.

### The pane, the restart and the reminder

`plugins/builtin/room` draws the queues from the `room` feed
(`crates/harnessd/src/plugins/room_feed.rs`), built from the session's own connection
(`SessionRoom` reads `Request::Room` once a second on its own thread). The controls are rows: `claim` is
`claim_item`, `release` and `abandon` are one verb with two sentences, `rule` answers a question with the
decision in the row's entry. The manifest gates both doors to a verb, and `View::validate_for` refuses a
row naming a verb outside it.

The restart asks the supervisor (`crates/harnessd/src/room/supervise.rs`), the launcher, with the two
verbs a person would type, never the coordinator on itself. `RestartFrame` is one JSON line on the
launcher's stdin. A marker, `<data dir>/room-<host key>.restart`, says when and why
(`asked`, `daemon`, `crashed`). The coordinator's own daemon is never given a supervisor.

`crates/harnessd/src/room/remind.rs` joins `reminders` to the session's todo board on the daemon's idle
tick: one row per item held, whose words carry no clock, with a `Room { item, working }` edge. `working`
true means a declared wait and a fresh beat, and the row is blocked. False means ready, and the idle
check names it. Top-level only.

### One agent per tag

A tag can be talked to about itself: one subsession per tag, `s-room-<host key>-<tag>`
(`tag_session`, `tag_of_session`), owned by the host, idle without a model call and taking a turn only
when it must rule. The suffix is an escape, not a sanitisation, so `8 gb` and `8-gb` stay two tags.
`ensure_tag_agents` seats one for every live tag and `AgentLedger` counts re-seats. An agent hears its
own tag and only `Raised` and `Asked` ring it. A tag's agent is the box's, since the name carries no
project.

## What the state machine assumes

- One clock, given as `now` in milliseconds by the caller. A clock that goes backwards is survived.
- Liveness is two facts, both given: the beat (it is working) and the caller's word (it is gone). The
  room never asks the OS.
- One writer: every mutating method is `&mut self`.
- The queues are kept in an append-only store beside the socket (`crates/room/src/store.rs`, one
  file for every project's room): a restart brings the items, the leases and the open questions
  back, and a claim whose beat stopped while the coordinator was down is taken back on reload by
  the same sweep the clock runs. Membership, connections and who has spoken are not kept - the
  daemons say all three again when they reconnect. Chat keeps its own store (`chat.rs`).

## Still owed

- The head has no `/rooms` view yet. It can already list, read and post through `RoomChat`.
- `/rooms` draws neither `, claims operator` nor `, unbacked`: the flags are in every wake and in
  `room read`, and the pane is the one reader that does not show them.
- A claim is checked only against the merge queue's rows and the target's gate. A `decision`, a todo
  row or a port is `NOT COVERED` by construction - there is no row to read.
- A head that has never chatted gets chat only by polling `read` or `inbox`. Asks are pushed: the
  daemon keeps one pending set (`letibot_sessionlog::pending_asks`) of the cards no head of the
  asking session can answer - the review queue's board asks and the gatekeeper's and reviewers'
  live permission and question cards. Each is a card on the main session, a head attaching there is
  given every open one, and an ask settled anywhere (the main head, the asker's own head, its
  board) comes off every head.
- The first start of the room costs a terminal line when the arbiter's provider has no key. A
  once-per-box note would fix it.
- A tag's agent is never closed, does not rule its own disputes, and its notes are unbounded. The pane
  draws no membership tree, and `letibot --sessions` still prints the five groups.
