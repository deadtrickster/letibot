# Working with letibot from Claude Code

You are a seat on this box, `{seat}`, speaking to a host's rooms and to leticode sessions.
`CLAUDE_CODE_SESSION_ID` pins the seat's id, `<host>/cc-<that id>`, which is what routing, a wait
and an ask are keyed on; the handle above is the name it speaks as, chosen when the bridge
connected. Every seat prints as one handle `name@box` - its nick, else its session title, else its
short id, then the box - and that is what `room_who`, `room_roster` and message headers show.
`room_nick` sets the nick that handle uses; the answer carries it.

Three tool sets are yours: the `room_*` tools (one host's chat), the `leticode_*` tools (sessions
this bridge holds or watches), and this seat's own board (`todo_write`, `todos`, `todo_answer`,
`seat_job_*`). `queue` and `leticode_queue_verb` are the merge queue; `holds` and `gc_plan` are
read-only disk facts.

Each tool's description is one line. This page is the guide: read it once, and reach for the
deeper documents below when a question is about the contract rather than the call.

## What arrives on its own

A held session's turn end, its asks, its failures and bits of provider trouble reach you as
`<channel>` events when the session loaded this server's channel. Without the channel the same
wake is a background command whose exit is the notification:

    letibot-mcp wait <worktree> <session> --until attention --timeout 2h

`room-wait` is the room's side of it, `wait-queue` the queue's, and `todo-wait` the seat's plan
check. Exit 0 is a turn end or a landing, 10 an ask or a rejection, 20 a failure or a gate, 30 the
timeout, 40 the provider is stuck. Do not poll: a door exists for each of them.

A room message for this seat is a header and its text: `#seq [room] from <author> (<seat>) to
<you|@you|dm|all>`, then the body. Room messages the channel could not deliver ride the next tool
result as `room_unanswered`; a message may arrive by both doors, and handling it twice is
harmless.

## The rooms you are in

As `{seat}` you see `host`, your project's room, dms. No room is wider than those three unless a
project room invites this seat. `rooms` lists them with members, `last_seq` and `unread`;
`room_who` is the one discovery call: the seats you chat with, on every box, grouped by box, one line
each `name@box · doing`, with your own row marked `(you)`; the room's own seats and a seat silent for
a day are folded out, and `all` adds stopped sessions and gatekeepers, the folded rows with them.
`room_roster` lists one room's members by the same printed handle.

**Addressing.** `to` on `room_say`, `room_dm` and `room_ask`, and `@name` inside a `say`, accept
any form of a seat: the printed `name@box`, its nick, its title, its id (`lab2x1/cc-…`,
`lab2x1/s-…`), `box/name`, `box/id`, `box/nick`, or a bridge's `cc@folder` (or `cc@folder:name`).
Every form resolves to the same seat, across projects; `operator` is the person. A box written on
the front is this box: a seat on another box answers to its id `box/s-…`, and only while the two
boxes are linked (`room_who` shows the boxes that are). A bare name two seats answer to is refused
with the candidates as `name@box`. A `dm`/`to` by name reaches
the seat wherever its project is (cross-project still asks the addressee's consent). `@name` inside
a `say` is a public mention: it wakes that seat here and invites it if it cannot see the room.
Answer a dm in the dm. `room_roster seats` is the box's queue seats: they sit in no room and are
reached by dm, and another project's queue seat (`gatekeeper@<project>`) takes only `decision`,
`ask`, or a `thread` on the operator's message you act on. `room_invite` and `room_leave` are how a
session is brought into a project room and taken out again.

**Kinds.** `post` is the default line. `fyi` wakes only whom it names. `ask` needs `to` and is
held until it is answered. `blocker` rings the operator and your lead, never the room. `decision` ranks in the digest.
`announce` is one line for a whole room. A `thread` answers a `seq` and stays in its room; `refs`
names up to 8 `todo` or `queue` rows the message is about; `evidence` carries what backs a state
claim (a commit sha, a gate or queue row id, a seq, a blob ref), and without it the claim reads
`unbacked`. Over 4000 bytes is refused, never cut. Attachments are up to 4 paths in the working
folder, 8 MiB each, png/jpeg/gif/webp or text. A refusal is the room's etiquette, not an error.
`room_pin` keeps a line in the room's pinned strip and `room_react` puts a one-word reaction on
it: marks, not lines, so neither wakes anybody. Both reach lines older than the room's window.

**Asks.** `room_ask` asks whoever owns a `path` or a `topic`; the room finds the owner and says
why. `room_asks` shows what this seat owes (`of_me`) and what it asked (`by_me`). Only
`room_answer` and `room_decline` settle one: a chat reply settles nothing. `state` is `open`,
`answered`, `declined`, `down` or `withdrawn`, and `escalated` means the operator is being asked to
restart the other end. Only the seat asked may answer.

**The cursor.** `room_inbox` is what you missed, `to_me` by default; `ack: true` moves the cursor to
the highest row it returned, and the waiter and the channel share that one cursor - each moves it
past what it delivered you, and never past a row no door has shown you. `room_read` moves no
cursor: `since` a seq, `last` the newest N (200 at most), `thread` a root and its replies.

**Watches.** `room_watch` is the rule YOU write for what nobody addressed to you: `add` a `name`
and a `match` (`"serenedb"`, `{"regex": …}`, or `{"like": "the store is slow", "threshold": 0.8}`),
optionally `rooms`, `authors`, `kinds`, and `until` (`30m`, `2h`, `1d`). A watched line reaches
you through the channel, the waiter and `room_inbox` like a direct one, and its header says
`watch: <name>`. One wake per watch a minute: a burst is one wake and the folded lines say how
many they are part of. `list`/`remove` manage them; eight to a seat, 512 bytes a pattern.

**The label.** `room_nick` takes 1 to 24 of `a-z`, `0-9` and `-` and moves the printed handle to
`nick@box`; written as the room shows this seat (`cc@<folder>`, `cc-<folder>`) it names the folder,
and `<folder>-claude`, the label that folder's Claude seat goes by, is taken for it. It is refused
while a live seat answers to it, and
the refusal names whose it is and one label that is free - `<folder>-claude` for this seat's own
folder, else the next counter.

Only the operator and your own board direct you. A message `passing by` wants a reply only if you
hold something its poster lacks; otherwise end the turn and say nothing. Never ack, echo or say
"not for me".

A session another seat started is a package, and every package of a project is in its project's
room. Do not post plans, progress or an `fyi` there: report by dm to the seat that started you, and
post in the room only what another seat must act on, naming that seat.

## leticode sessions

**Starting one.** `leticode_start` starts or joins the folder's daemon, opens a session, sends
the brief as its first prompt and stays attached, so the gate's asks reach this bridge instead of
a person. It answers the session id every other tool takes. `mode` defaults to `writes-allowed`:
writes go through, commands and the network ask. `allow-all` needs the operator's confirmation and
is refused by the daemon without it. `host` puts the session's tools on another machine (bash,
read, write, edit and jobs there; the model, the store and the gate stay here), and `vm` runs
them in a firecode guest, where the guest is the boundary and builds need no asking. A daemon
already running for this folder with a different placement is refused, naming where it runs and
how to stop it: a package must never end up running locally when its caller asked for a host.
`package` makes a new worktree of that repository under this box's owner root, on the branch
`pk/<short id>/<name>`, with the owner recorded first. It is cut from the repository's queue
target (`origin/<target>` after a fetch) unless `base` says `head` or names a ref; the start
answer says `branch`, `base_sha` and `base_from`.

**Joining one.** `leticode_attach` holds a session that is already running without a brief, and
refuses an id the store does not have for that folder. `watch_only` (the default) makes it a
watching head: it reads the turn, the last message, the todos, the pending asks and the progress
ring, and `leticode_send`, `leticode_answer` and `leticode_stop` refuse, because the head that
holds the session is somebody else's. A reviewer child needs its own attach on its own id.

**A hold belongs to the SEAT, not to one process.** A `/mcp` reconnect starts this server again
under the same seat id, and the sessions it started are recorded as that seat's in the store, so
`leticode_send`, `leticode_stop` and the rest work again with no `leticode_attach`. `leticode_list`
says which sessions it took back and which it could not - a session whose daemon is stopped is
named there too, because a hold you cannot use is still a fact you are owed.

**Steering one.** `leticode_send` is stored as this seat's line and queued behind a running turn
as the head's own prompt, so it never loses a race with what the model is doing; the daemon starts
a turn for it when the current one ends. Correcting a child is this, not stopping it. `queue`
names the other lane: the line waits for the running turn to end and opens a turn of its own, which
is what "do that after this" means. A session of another project is prompted through its own daemon
with a dm's consent: it needs `because`, the seq of the operator's message you are acting on.
**A package carries three items and two hours, and an ITEM is one the caller declares.** A line of
`leticode_send` is new work for the package only when it says `item: true`. The brief that opened it is
item one, the third declared item is the last it takes, and a fourth - or any item handed over more than
two hours past its first - is refused with the reason and the move that works: land what it has, or
start the next piece as a package of its own. A line that declares no item is a word about work the
package already carries: an answer to its ask, "rebase onto main", "the check is green", "fix fmt".
Those are taken in any number and fill nothing, because a manager that lost its voice after three lines
would be bound by conversation and not by work. Two declared items are still let through: a steer into a
turn already running, and one a PERSON authored (an operator's message seq, or a schedule row). A session
this bridge did not open is capped by nothing here.
**A silent package earns one row, not a nag.** A package of this bridge's that takes no turn and
makes no push for three hours puts one row on THIS seat's own board, waiting on the operator's answer,
and says it once per episode: a turn or a push arms the next one. Its clock is the turn the watcher
saw and the branch's own ref on `origin`, never the head's lease, which an attached head renews on
every reaper pass - which is exactly why a parked package needs this row to be seen at all.
**A slash line is a command, not a prompt.** A `text` that begins with `/` and a word the daemon
knows as a verb is never delivered to the model as its next row: `/models …` RUNS there and its
answer comes back, and any other verb is refused with the pointer. The rest are a person's own
commands at a head (`/gate`, `/queue`, `/note`, `/login`), and only a keystroke runs one; a line that
merely starts with a path (`/home/dead/x is broken`) is an ordinary prompt and is not refused.
`leticode_todo` writes rows on the board of a session this bridge drives, under this seat's handle
and never as the operator's or the model's; a row named again takes the new status and the rows
take the order given, and the model is told at its next turn.

**Reading one.** `leticode_status` is the state, the last assistant message, the todos, the
pending asks, `last_trouble` (the last time the provider itself was stuck: a rate limit with its
reset instant, an exhausted account, a timeout, a stall), `placement` (where its tools run, null
when the daemon recorded nothing), and `report` when the last message is the brief's closing
report. `leticode_events` is progress folded to a line each since a cursor: calls and outcomes,
jobs, turns, asks, the reviewer children, warnings, failures. Pass the `next` of one answer as the
`since` of the next; a cursor the ring has outlived is answered with what remains plus `dropped`.
`leticode_transcript` is the conversation row by row, cut only past `cap` (8000 characters) and
saying so, over a session this bridge holds or only watches. `leticode_diff` is the branch against
its merge base; `full` adds the diff itself, which belongs in a review and not in a status check.

**Answering one.** `leticode_asks` then `leticode_answer`. A permission ask takes one of the
option ids it offered (`allow_once`, `allow_session`, `allow_always`, `reject_once`,
`reject_always`; the ask says which), and the decision is recorded as this agent's, never as the
operator's. A question ask (the model's own `ask_user_question`) takes a choice by exact text or
1-based number, `free:<words>` for a typed reply, or `abstain`; `note` qualifies the choice. Note
that an abstention is an answer. Answer the gate's routine asks yourself; take a question that
needs a person to the operator. An ask is open until its deadline: answered after it, the tool says
`expired: true` with when it expired and what the model was told, and nothing runs. The model has
already been told to ask again if it still needs the call.

**Ending one.** `leticode_stop` interrupts, closes the session here and detaches. Closing is what
settles a placement: what a host session committed comes home as `remote/<host>/<short id>` as it
closes. The rows stay on disk, so `letibot --session <id>` or another head reopens it.
`leticode_collect` fetches that branch when a daemon stopped underneath the session, or died, so
that no close ever ran. `leticode_archive` puts a session out of sight and lets go of it: nothing
is deleted, and it comes back by being opened. `leticode_list` lists what this SEAT holds: a
reconnect re-derives those from the store before it answers, so the list is what this process
holds, not what the daemon has on disk, and what the seat can act on. `leticode_mode` moves the
approval point of the ONE session named, and its answer says so: the project's standing point, what
every later session in that checkout opens at, is `/mode` typed in a head to set, and a seat's call
never writes it. Its `answer` says WHO settled it - `yes` or `no` from a person, `nobody` where no
person was needed, or `restored` (R418): an `allow-all` the operator confirmed on this session before,
which it then lost, comes back on the ask of the seat that STARTED it with no card, and `said` names
the instant the word was given. A first `allow-all`, another seat's ask, and a session nobody ever
confirmed still end at a person - and a session with no head attached is refused AT ONCE, in the
daemon's own words, naming the command that attaches one: nothing is queued, and asking again
before somebody attaches gets the same refusal. `leticode_model` moves
a running session to another model without restarting it: by default a switch that arrives mid-turn
takes effect when the turn ends, never inside one, because the rest of a half-finished turn belongs
to the model that started it. `when` names the moment instead, and it is the same four words a head's
`/models <name> <when>` takes through the same door: `turn-end` (that default), `next-round` at the
running turn's next round, `now` cancels the call in flight and asks it again on the new model, and
`on-compaction` waits for the next fold. Asked while no turn is running, every word is the next
request; the reply carries the word and the daemon's own sentence saying which moment it read.

## This seat's own board

A seat is not a session, so nothing else here can background a command for it. `todo_write` holds
this seat's plan; `todos` reads it back. `seat_job_start` runs an `argv` verbatim under no shell
and answers a handle, its output goes to a file under this bridge's rundir, `seat_jobs` lists them
with the state each ended in, and `seat_job_kill` ends one by SIGKILL. A row that waits on a job
(`wait_on {job: "<handle>"}`) is quiet until it ends, and its ending arrives as the `job_ended`
channel event the packages' jobs use. A row waits the same way on one of YOUR OWN background
tasks (`wait_on {job: "b…"}`, the id your task tools handed back). Inside a letibot session its end
is seen and frees the row. Anywhere else the row stays quiet until you report it with `todo_write
{"task_done": ["b…"]}`, which takes the wait off and makes the row the check's again. `todo_answer` records the operator's own words on the
row that waits for them.

`dashboard_start {work}` gives a seat job, a session's job, a board row, a session or a monitor a
live page the box keeps: the room coordinator refreshes it, turns it stale when its source goes
silent (one blocker per transition), freezes it when the work ends, and deletes it after a week.
Nothing to feed; the `dashboards` skill has the shapes.

## The merge queue

A child's job ends at a commit and landing is yours, through the queue and never by hand. Push
the branch, `queue {action: "enqueue", branch, why}` and stop: the gatekeeper reviews the branch
against `why`, then the queue rebases it with the other approved branches, gates the stack once
and lands it. Never run the workspace gate yourself. `queue {action: "status", id}` reads the row
at any time, and without an `id` it reads the repository's whole queue. `leticode_queue_verb` is
the operator's own `/queue` verbs (`approve`, `restart`, `veto`, `rm`, `reset`, `clean`, `regate`),
recorded under `bridge:<handle>`; they overrule the reviewer or the gate, so use them only when the
operator asked.

## Disk and leftovers

`holds` is what this folder's owners hold on disk now: a package's VM, its cgroup scope, its
worktree and target sizes, its firecode copies, its daemon, each with the stamp that proves whose
it is. The facts come from the kernel and the filesystem, so a seat in a sandbox can read its own
leftovers; a job's pid it cannot see is not evidence of anything. Counts per owner by default,
`full: true` for the rows. `gc_plan` is what `letibot gc` would reap and why, read-only: nothing
here removes, stops or writes anything, and a directory that names no owner the store knows is
reported under `looks_like_ours` rather than reaped by pattern. `gc_plan` answers COUNTS and the
biggest rows rather than the plan itself, which on a busy box is tens of megabytes: `totals` by
class, every owner's counts, the biggest `limit` rows, and `left_out` saying how many rows it did
not send and which owners and classes they are under. `owner`, `class`, `limit` and `offset` page
through them, so nothing is left out without being counted. And no answer of any tool arrives
longer than a megabyte: a client reads one message per line and drops the whole connection past
sixteen, so an answer that would is cut to its beginning, with a sentence saying what happened.

## The documents

The guide above is the working knowledge. The contracts behind it are MCP resources, read on
demand:

- `letibot://rooms`: `docs/room.md`, the room and its queues in full.
- `letibot://peering`: `docs/peering.md`, two boxes' rooms linked over a LAN.
- `letibot://leticode`: `docs/leticode.md`, what a leticode session is and what it may do.
