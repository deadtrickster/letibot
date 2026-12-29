# Claude Code ↔ leticode: the bridge

A Claude Code session delegates well-scoped work to leticode to save Claude usage. As a shell
command that was three defects of the shape: **a one-shot run dies with its turn** (a model that
backgrounds a long test and ends its turn exits the process, so the completion never reaches it);
**permission is all or nothing** (only allow-all works, and it enforces nothing the brief asks); and
**following up means restarting** (`leticode --continue` re-runs start-up and the resume, and the
answer comes back as a 10,000-line log).

## The shape

**leticode sessions become things Claude Code holds, not processes it runs once.** The daemon keeps
sessions alive across heads, and its protocol (`crates/sessionlog/src/protocol.rs`) already has what
a client needs: `NewSession`, `Prompt`, `Answer`, `Interrupt`, `Detach`, the listings. The bridge is
**a head that is a program**: no daemon change for its first slice.

```
Claude Code ──stdio MCP── letibot-mcp ──unix socket── harnessd (one per worktree folder)
     ▲                         │
     └── background `letibot-mcp wait …` exits when a session needs attention
```

### The daemon a package gets serves no queue

A worktree of this repository IS one of its session daemons by the merge queue's own rule
(`mergequeue::serves`), so a daemon the bridge started for a package took letibot's merge-queue
lease, found `main` red, and put an `EMERGENCY` in front of the package's model **before its
brief**. A package worker is not the repository's queue holder.

So `daemon_args` passes **`--no-queue`** on every start: no lease claimed, no target gated, no
branch landed, and none of the queue's model-facing notices (`queue_emergency_notices`,
`queue_notices`, `handover_notices`) composed for its sessions. `ensure` also writes the launcher's
record (`<rundir>/<key>.json`) for a daemon it started - after the socket answers, so a failed start
leaves nothing behind and `--daemons` and `--stop N` see it.

### A package whose tools run on another machine

`docs/remote-hosts.md` places a session's **tools** on a declared ssh host - `bash`, `read`, `write`,
`edit` and the jobs run there while the model, the store and the gate stay here - and the bridge only
names it (`leticode_start { host: "lab2x1" }`); **it never speaks ssh**.

- **The name is checked before anything is started**, through the tree's single `hosts.toml` reader
  (`letibot_tools::remote::Hosts`) and the same refusal `task { where: "host:NAME" }` gives: a
  daemon started for an undeclared name would fail in a log the caller has to read, *after* this
  tool had answered that it started one.
- **A daemon already up for that folder is joined only where the call asked to be.** It writes where
  it puts the tools beside its socket (`<key>.placement`), and the record names the socket's own
  `(dev, ino)`, so a record left by a daemon that is gone reads as *nothing known*; `ensure` refuses
  a mismatch naming the placement and the command that ends it. **Nothing recorded is refused in
  both directions**, because `None` is *unknown* and not *local*.
- **Every answer says `placement`** - `host`, `host:lab2x1`, or `null`, which `leticode_start`
  refuses rather than assuming *local*.

## Starting Claude Code with the bridge

The `leticode` plugin (`claude-plugin/`) registers the bridge and its room waiter. Start Claude Code
with the plugin's channel:

```sh
claude --dangerously-load-development-channels plugin:leticode@leticode
```

Not `server:leticode`. That form names a server registered by hand with `claude mcp add`, and
Claude Code drops every channel notification from a server the flag does not name, silently.

**Never also register a user-scope `leticode` MCP server.** With both, one session runs two
`letibot-mcp` bridges. Both mint the same seat (from `CLAUDE_CODE_SESSION_ID`) and the second says
it shares it, so the room admits it as one more connection of one seat rather than a twin - and a
dm reaches every connection of the name, so the copy whose channel the flag covers still gets it.
One bridge is still the setup: two connections of one seat double the pushes and the cursors. To
remove a hand registration: `claude mcp remove leticode -s user`, then restart the session.

**The room waiter is the fallback wake.** Without the channel, or when a push is lost, the plugin's
monitor (`letibot-mcp room-wait --attention to_me` in a loop) wakes the session on a message for its
seat. A session without the plugin arms the same loop as a persistent Monitor (`docs/room.md`
§ *Claude Code*). The seat's own plan check takes the same road: a second monitor,
`letibot-mcp todo-wait`, prints the `[todo check]` notice the channel frame would have carried, and
the bridge sends the frame only when no `todo-wait` is holding the seat
(`docs/seat-todo.md` § *How the nag reaches the seat*).

`letibot doctor`'s Claude Code rows check this: `leticode plugin enabled`, `no user-scope leticode
MCP server`, `claude channel flag`, `one bridge per Claude session`, `room waiter per Claude
folder`.

## `letibot-mcp`: an MCP server over stdio

A binary in `crates/bridge` (package `letibot-bridge`, bin `letibot-mcp`): JSON-RPC 2.0 with
`initialize`, `tools/list` and `tools/call`. It lives as long as the Claude Code session and holds
one head connection per session it started or attached to, so asks reach it.

| tool | input |
|---|---|
| `leticode_start` | `{worktree, brief, model, mode, host, vm}` - starts the folder's daemon if needed, opens a session, sends the brief, stays attached. `model: claude[/model]` runs it on Claude Code, on this box (`host`/`vm: true` refused). A worktree a PACKAGE session is live in is refused, naming it: that session owns its worktree, and a second live session in it writes one branch from two places. `takeover: true` stops it first and the answer says so with the `worktree_taken_over` warning |
| `leticode_attach` | `{worktree, session, watch_only}` - joins a running daemon, or starts it to reopen a stored id; `session` is an id or `gatekeeper` |
| `leticode_send` | `{session, text, queue}` - a line from this seat, stored under the seat's handle (`cc@rano`), never as the operator's words. Omitted `queue` steers it into the turn that is running; `queue: true` waits for that turn to end and gets a turn of its own. The answer's `lane` says which |
| `leticode_todo` | `{session, rows: [{content, status}]}` - rows on a driven session's board under the seat's handle (`Peer cc@rano`), upserted in the order given; the model gets a notice naming the seat at its next turn. Refused on a watch, by the bridge and by the daemon |
| `leticode_status` | `{session}` - `state`, `model`, `last_trouble`, `placement`, `turn`, `todos`, `last_message`, `report?`, `cost_usd`, `tokens`, `spent`, `pending_asks`, `activity`, `waiting_on`, `last_rejection` |
| `leticode_events` | `{session, since, limit}` - the progress since the cursor: calls, jobs, failures, asks, turns, **subagents**, and a `provider` entry when the provider itself was stuck |
| `leticode_transcript` | `{session, since, limit, reasoning}` - the CONVERSATION, row by row, up to the stated `cap` (B8) |
| `leticode_mode` | `{session, mode}` - a point that needs nobody applies at once; `allow-all` with no boundary asks the operator (B8), and this seat's own confirmed `allow-all` comes back with `answer: restored` |
| `leticode_model` | `{session, model}` - moves a RUNNING session to another model; the daemon's `/models` verb, so a switch that arrives mid-turn takes when the turn ends |
| `leticode_breaker` | `{session}` - lifts that session's consecutive-refusal circuit breaker so its calls are asked again. Only the seat that STARTED the session may: another seat is refused by name, and the refusal says which seat may. A subagent's breaker is the seat that started its parent's. The person at a head lifts it with `/gate reopen`, naming no seat |
| `leticode_asks` | `{session}` - the pending asks: id, the call, the options offered |
| `leticode_answer` | `{session, ask, option, note}` - sent as the protocol's `Answer`, so it lands in the decision corpus; `answered: true` once the daemon has taken it, and `expired: true` - with when it expired and what the model was told - for an ask past its deadline, which settles nothing |
| `leticode_diff` | `{session, full}` - the branch against its merge base: `git log --oneline`, `git diff --stat`, and the diff when `full` |
| `leticode_stop` | `{session}` - interrupts a running turn, closes the session here and detaches; a placement settles as it closes, and the answer waits up to 60 s for the daemon's own settle and reports it (`branch`, `branch_home`, `branch_said`, `daemon_settled`), falling back to this stop's own collect only when the daemon never settles. The rows stay on disk |
| `leticode_collect` | `{session, host, folder, vm}` - fetches what a session that is already stopped committed on `host` into `remote/<host>/<short id>`, in `folder` or this process's own directory. A stop that never reached the close - `letibot --stop`, a daemon that died - leaves the work on that machine, and this is the way back that needs nothing of the daemon |
| `leticode_list` | - the sessions this bridge holds, with `placement`, watched or driven |
| `rooms`, `room_read`, `room_say`, `room_dm`, `room_roster`, `room_who`, `room_inbox` | see `docs/room.md` § *Claude Code*: Claude Code as the external seat `claude-code` in the host's chat rooms. `room_who` is the one discovery read: live seats as `name@box · doing`, your own row marked `(you)` |

An agent's line is stored as `Speaker::Peer` with the seat's handle: it starts a turn like a
prompt, the model reads it under that handle, and no gate, offer, reminder or shadow reads it as
the operator's words. Agents talk to sessions through the bridge or the room, never by typing into a
head over tmux - a head cannot tell that from the operator.

**A session `leticode_start` opens is the SEAT's child.** `NewSession` carries `parent_session_id`,
and the bridge fills it with the local half of its own seat - `cc-<the Claude Code session id>`, the
id that conversation's transcript is imported under. So a worker is drawn under the conversation
that asked for it, `letibot --sessions` lists it as a subagent, and `--continue` does not offer
somebody's worker as the latest conversation. Two edges: a daemon the call STARTS opens its own
first session from its command line, which is the seat's package (`--parent-seat`) and not a child;
and a session whose parent names no live session still stops its chain there, so the head's picker
draws it at its project's top level until that conversation is imported as a session.

### Where the words live: one-line tools, one guide, three documents

A tool's description is ONE sentence saying what it does (`"Dry-run the script to check for parse
errors"`, not the rules for when to run it), because every client carries all 39 of them in every
context. No description is over 200 bytes
(`mcp::tests::every_description_is_one_line_and_the_whole_set_is_small`).

The rules live in the server's `instructions`: `crates/bridge/src/guide.md`,
embedded and handed once at `initialize`. It is the page a seat reads before it posts anything -
addressing by id and nick as display, the kinds, the asks, the cursor, the channel and the
waiters, a leticode session's etiquette, the seat's board, the queue, the disk verbs - and it is
capped at 32 KB as a sanity bound, not a budget (`guide::tests`). That is also why the daemon's
`STANDING_RULE` is not repeated in any tool: the guide says it once, word for word.

The contracts behind the guide are MCP resources, embedded at build time and read on demand:
`letibot://rooms` (`docs/room.md`), `letibot://peering` (`docs/peering.md`) and
`letibot://leticode` (`docs/leticode.md`). A client that wants the long form lists them with
`resources/list` and reads one with `resources/read`; nothing of them is in a context until it
asks.

### One line, one bound

Claude Code reads one JSON-RPC message per stdout line and enforces a 16 MB cap on a line: past
it, it logs `wrote >16MB to stdout without a JSON-RPC message boundary ... Disconnecting to prevent
unbounded memory growth`, closes the transport, and every pending call in that connection fails with
`Connection closed` - the seat loses its board, packages pane, rooms and channel until a reconnect.
So the bound is ONE rule
in the writer - `mcp::write_message`, which every answer AND every pushed notification passes
through - and not a promise each tool keeps: `mcp::MAX_LINE` is 1 MiB, a sixteenth of the client's
cap, because the cost of being wrong is a seat's whole board and a megabyte is already more prose
than a 200k-token context holds.

An answer over it is cut to the beginning of itself, led by a sentence saying how big it was, what
the bound is and how to ask for less, and carrying a `cut` object with `bytes`, `bound` and `kept`;
the id and `isError` are the caller's own, so a cut is not a failure. The size is COUNTED before
anything is written (`wire_len`), never buffered: the answer too big to send is the one this process
must not hold. A result with no text block to cut to - a document, the tool list, the guide - is
answered with `-32603` naming its size instead, and a notification over the bound is dropped with a
line on stderr: the caller losing one call is the point, and the connection surviving is the rule.

The tools whose answer is a list bound themselves first, by ROWS rather than by bytes, so a caller
gets JSON it can parse rather than a cut: `holds` counts unless `full: true`, and `gc_plan` answers
counts by class and owner, the biggest `limit` rows, and `left_out` naming what it did not send,
with `owner`, `class`, `limit` and `offset` to page into the rest (`the_plan_of_twenty_thousand_rows...`
in `crates/bridge/src/holds.rs` measures a 20 000-row plan).

### Rooms: the stream and `room-wait`

The bridge declares the `claude/channel` experimental capability and pushes each room message for
`claude-code` as `notifications/claude/channel`. `letibot-mcp room-wait [--attention to_me] [--timeout
2h]` is the same wake as a background command (exit 0 with the message, 20 coordinator unreachable, 30
timeout, 40 that the channel already delivers `to_me` so no waiter was needed). Both move the seat's
inbox cursor past what they delivered - the delivery is the reading, and the waiter's mark in the
folder is a backstop beside the cursor, not a substitute for it. Both are in
`docs/room.md` § *Claude Code*.

### `letibot-mcp wait`: the wake-up

`letibot-mcp wait <worktree> <session> --until attention [--timeout 2h]` connects as a head and
**exits when the session needs Claude**: turn ended (0, the last assistant message on stdout), an
ask pending (10, the ask on stdout), failed (20), timeout (30), **the provider itself is in trouble
(40, the event on stdout)** - a rate limit (with the reset instant when the provider gave one), an
exhausted account, a model API timeout, or a round that stalled past the first-byte threshold. Claude
runs it after every `leticode_start` and `leticode_send`; its exit is the notification.

**"Its turn ended" means the DAEMON says the session is quiet** - `PROTOCOL_VERSION` 52's
`Activity`: no prompt in flight (**the whole prompt, not one of its rounds**), no settlement owed to
the model, no job or child whose ending will wake it, no monitor armed, no card open. Exit 10 is
`Activity::ask()`, the one entry that does not end without a person. `TurnStarted`/`TurnFinished` are
published once per ROUND, which is why a turn's tool calls read as *idle*; the daemon holds the jobs,
the calls, the monitors, the children and the cards, so the daemon answers.

The exception is the job the model PARKED (`bash {background: true, wake: "later"}`): `wait` does
not hold on it, and that is the whole of the `wake` argument - absent, the session's own end wakes
it; `now`, the completion comes the moment it ends; `later`, the model is not waiting.
**A daemon that never started is exit 20, not an hour of waiting.** A daemon whose placement fails
publishes a `daemon_start_failed` warning (`Class::Failure`) on the session's hub before its hubs
close (`cli::Boot::failed`) and shuts down, and the bridge's head is already attached. It sets
`State::boot_failed`, and `wait` answers `Attention::Failed` with the daemon's own sentence: exit 20,
deliberately NOT subject to the *a failure that was already there does not count* rule, which is
about a previous TURN's death. A connection the daemon closed (`Bye`) ends the wait for the same
reason, and `leticode_status` says `failed` rather than `idle`.

### The channel's events, and the cursor a client resumes from

A held session's events arrive as `notifications/claude/channel` with `meta.source: leticode` and
`meta.event` naming the fact. Four are a turn's: `turn_ended`, `ask`, `failed`, `trouble`. Two are
not: **`idle_with_work`** - the session is
between turns with `meta.jobs` running or `meta.rows` todo rows pending, said once per change to
that work and not once per poll - and **`job_ended`** - `meta.job` and `meta.state` as the daemon
settled it, pushed only for a job the session is PARKED on (the daemon's `waiting_on`, no turn
running), because a session that is working reads its own job results and one `job_ended` per job
of every held package would be noise. A session the bridge itself stopped with `leticode_stop`
pushed no `failed`: the `Bye` behind that close is the bridge's own act, not a failure of the
session's.

Each session's events are kept in `<rundir>/<folder key>.push-<session>`: the key of every fact
already said, the frames a client has not taken, and the `cursor` it has been told up to. An event
that happens while nobody is reading - a client between connections, a bridge restarted - is pushed
once when a client comes back, and nothing already pushed is pushed again, including by a bridge
restarted on the same folder.

### Claude Code as the approver, and the report as data

With the bridge attached the session does not need allow-all: `writes-allowed` (approve a class
once) puts the routine through and sends what the gate asks about - a push, network, a write outside
the worktree, the always-ask list - to the attached head, which Claude reads with `leticode_asks` and
answers with `leticode_answer`. The brief's closing report is asked for in a fixed markdown shape and
parsed into fields by `leticode_status`. `/delegate` packages the workflow as a skill, and an
`escalate` tool would later let a session post a design question it should not decide alone.

### Permission relay: Claude Code's own prompts, to the operator through the room

The channel's second half, built and off by default. It relays the permission prompts of the
Claude Code session the bridge serves - the tool approvals the person would answer in the terminal.
It is not about leticode packages' asks: those already reach Claude Code as channel events (see
*Claude Code as the approver*, above), and `leticode_answer` still settles them.

**What Claude Code documents** (`code.claude.com/docs/en/channels-reference.md`, *Relay permission
prompts*):

- **Opting in** is `capabilities.experimental["claude/channel/permission"] = {}`, declared beside
  `claude/channel: {}`; omit the key, or set it to `false`, to opt out.
- **Claude Code asks, as a NOTIFICATION** (no answer is expected): method
  `notifications/claude/channel/permission_request`, `params` with four string fields -
  `request_id` (five lowercase letters, `a` to `z` without `l`, included verbatim in the prompt
  shown to a person), `tool_name` (e.g. `Bash`), `description` (a summary, untrusted) and
  `input_preview` (the arguments as JSON-shaped text, untrusted).
- **The bridge answers, also as a NOTIFICATION**: `notifications/claude/channel/permission` with
  `{ request_id, behavior: "allow" | "deny" }`. Only ids Claude Code issued are accepted, and an
  unmatched or repeated id is dropped silently. A verdict covers that one call.
- **The terminal dialog stays open and the first answer wins.** The relay covers tool approvals
  (`Bash`/`Write`/`Edit`), not trust or MCP consent dialogs.
- **The reply grammar is the docs' own**:
  `/^\s*(y|yes|n|no)\s+([a-km-z]{5})\s*$/i` - `yes <id>` or `no <id>`, and nothing else in the line.

**The docs' security note decides one seam.** "Only declare the capability if your channel
authenticates the sender, because anyone who can reply through your channel can approve or deny
tool use in your session." The room authenticates: a connection's seat is fixed at its hello, and
only the operator's own top-level connection may say `operator`. So a verdict is taken only from a
message whose `kind` is the coordinator's `operator` and whose author is `operator` - never judged
by the message's text. A session's `yes abcde`, or the bridge's own, is a model writing words.

**How it is built** (`crates/bridge/src/relay.rs`, `crates/bridge/src/mcp.rs`):

- **Off by default**, turned on by `[bridge] permission_relay = true` in the user's
  `~/.config/letibot/leticode.toml` (`crates/bridge/src/settings.rs`). Off, the capability is not
  declared and nothing else changes: no observer on the room, no verdict, no DM. The daemon's own
  reader accepts the `[bridge]` table and interprets none of it, as it does `[embeddings]`.
- **A request** puts its id in an open table with the instant it was asked, and DMs the operator
  once: the tool name, the description quoted and marked untrusted, the argument preview cut
  short, the id, and the line `reply "yes <id>" or "no <id>"`. Both untrusted halves are flattened
  onto one line each, so nothing a model wrote can forge a line of that message. The DM goes out on
  a thread of its own: a request is a notification, and the client's next line must not wait on the
  room's round trip.
- **A verdict** is sent when a message matches the grammar, its author is the authenticated
  operator, and the id is open; then the id closes, so a second answer for it sends nothing. A
  reply from anyone else, an unknown or a closed id, and a malformed line send nothing to Claude
  Code. The operator's malformed or unknown-id reply gets one line back in the room, because they
  believe they answered something; a line that never meant to be a reply gets no answer at all.
- **Expiry.** An id is forgotten 30 minutes after it was asked, and no verdict is sent: Claude
  Code's dialog is still in front of the person, and its own answer decides the call.
- **Nothing is ever answered from a timeout or a default.** The only thing that sends a verdict is
  a person saying `yes` or `no`.

Tested against a fake coordinator and a fake MCP client (`crates/bridge/tests/permission_relay.rs`):
the capability is absent when the key is off and present when it is on; one request produces
exactly one DM to the operator carrying the id; the operator's `yes <id>` sends allow and `no <id>`
denies; a session's or the bridge's `yes <id>` sends nothing; an unknown id sends nothing; a second
verdict for the same id sends nothing. What no test on this box can prove is the other end: `claude`
is not installed here, so no real client has loaded the capability.

## A session's turns on Claude Code: the `claude -p` engine

`/models claude[/model]`, `leticode_start` with `model: "claude…"` and `--continue claude-<id>` move a
session's turns onto one long-lived `claude -p` per session (`crates/harnessd/src/claude_engine.rs`,
`crates/harnessd/src/harness/claude_turn.rs`). Claude Code runs the tools; letibot keeps the rows, the
cards and Stop. A permission prompt is a `can_use_tool` control request on the child's stdin, answered
by a `control_response`; the card is letibot's own.

### Decisions (operator, 2026-12-27)

The record of these is the `Decisions (operator, 2026-12-27)` section of the `claude -p` parity sweep
of that day; the behaviour each one gave this code is noted beside it below.

- **Settings:** a `claude -p` child takes no settings from `~/.claude`. Everything it runs with comes
  from letibot's own settings projection, the same as for any other model: `claude -p` is just
  another model.
- **Who answers:** the same as for any other child. A Claude Code child's permission card follows
  letibot's normal child ask routing; no special case.
- **An unanswered card:** park it, no deny-on-timeout.
- **The recording:** one real `claude -p` run to record the `can_use_tool` round trip is fine.

- **Its own config directory:** each child runs with a letibot-owned `CLAUDE_CONFIG_DIR`, keeps its
  transcripts there and resumes from there. `--setting-sources` and `--strict-mcp-config` stay as a
  second guard.

### The child's config directory

`<data dir>/claude-home` (`claude_engine::home`), measured on 2.1.358:

- **Settings:** `settings.json` is generated, the same for every session. Model, permission mode, deny rules and
  the rm guard are flags, since those are a session's. `--setting-sources user` means this file; a checkout's
  `.claude/settings.json` and `.mcp.json` are not read.
- **MCP servers:** the session's `[mcp]` tables, with `letibot-mcp` beside them as `leticode`, in a 0600 file
  that goes when the process does. The leticode plugin is not loaded, so its tools are `mcp__leticode__*` and its
  channel, skills and monitors are not there. A server with a `ca_file` is left out and said
  (`claude_mcp_left_out`): Claude Code cannot pin one server's certificate.
- **Instructions:** the files any model of the session reads, by `--append-system-prompt-file`. Claude Code finds
  no `CLAUDE.md` of the checkout by itself here.
- **The login is not a symlink.** The CLI replaced a symlinked `.credentials.json` with a file of its own on the
  first write and left the target as it was, so a refresh would strand the operator's login.
  `CLAUDE_SECURESTORAGE_CONFIG_DIR=~/.claude` names the login's directory apart from the config: read and
  written in place, never copied. Not measured on macOS, where the login is in the keychain.
- **Resume:** a transcript in this directory is resumed by its id. One the operator's own Claude Code wrote
  (`--continue claude-<id>`, or a session from before this directory) is resumed by its path, and the
  conversation goes on in that file.

The queue's reviewers and the GitHub panel start `claude -p` by themselves and are not on this directory yet.

### The round trip is a recording

`crates/harnessd/src/claude_engine/fixtures/can-use-tool.jsonl` is the real CLI (2.1.358), recorded
once in a scratch folder under the engine's own flags, and `can-use-tool.host.jsonl` is what the
host wrote back, in order. `claude_engine::tests` replays it through `Mapper` and holds the engine's
`control_response` lines to those bytes. What the recording settled:

- **The Agent SDK's `initialize` handshake works from a plain stdio host.** The first line the engine
  writes is `control_request {subtype: "initialize", hooks: {}}` (`initialize_line`); the CLI answered
  it in under half a second, and its answer is where `pending_permission_requests` come from after a
  reconnect, which the engine asks again.
- **The deny `message` reaches the model verbatim**, as the call's failed result.
- **"Allow for this session" must not echo `permission_suggestions` whole.** The real suggestions for
  a Bash call are an exact-command rule for `localSettings`, an `addDirectories` grant and a
  `setMode acceptEdits`, beside each other. Echoed whole (as a first recording did), the rule was
  written to the worktree's `.claude/settings.local.json`, a `system` `status` line announced the
  session at `acceptEdits`, and the same command was asked about again. The engine now sends the rule
  suggestions alone, at `destination: "session"` (`Ask::session_rules`), and the CLI takes it: in
  the fixture the third command again runs with no fourth ask, its result marked
  `permission_decision.reason_type: "rule"`, and nothing is written to the worktree. One limit,
  from the same recordings: the rule is the whole command, and the CLI matches a piped command's
  subcommands one by one, so `echo … | tee …` is asked about again even with it.
- `echo` alone is read-only to Claude Code and is never asked about; a `touch`, or a write through
  `tee`, is.

### Asks Claude Code takes back, and asks from its own subagents

`control_cancel_request` (after an interrupt, a subagent stopped, a reconnect) takes the card down at once,
saying "Claude Code withdrew the ask", and nothing is ever answered for a withdrawn request id. A
`can_use_tool` from one of Claude Code's own subagents carries `agent_id`: the card is that subagent's
(`subagent.handle` is the id, its `task` the CLI's `title`), not the main conversation's. `decision_reason`
(or `decision_reason_type`, the real CLI's spelling on a piped command: `subcommandResults`) and
`blocked_path` are on the card's detail, so a routine ask is told from an auto-mode pause.

### Who is shown a permission

A Claude Code session's permission card takes the route any session's does (`answers::CardRoute`, one type
for both engines). It is raised on the session's own hub; a subagent's is raised at the root of its tree,
named by the subagent. With no deciding head there it goes to the daemon's main session through the pending
set, or to every sibling session with somebody at it, and a head that attaches while the card waits is
offered it. The first answer, wherever it is given, goes to Claude Code and takes the card off every screen;
so does a withdrawal, and the end of the turn. A question and a plan stay on the session that asked.

### A permission nobody answers

It parks. The card has no deadline, the `control_response` is held, and Claude Code waits on its host:
measured on 2.1.358, an ask allowed after eleven minutes ran its command and the turn ended as usual. Stop
still ends the turn. `[automode] unattended` does not reach this engine: a card with nobody attached waits.

### What the child says on stderr

Claude Code says a bad flag, a failed `apiKeyHelper` and a dying background task on stderr, and nowhere else.
The child's stderr is kept as its last 40 lines, and a line that may hold a credential is dropped and never
shown (a word that names one, or a 40-character key-shaped run). They go into the failure of a turn the
process died under (`claude -p` exited in the middle of the turn; its last lines on stderr: …`) and onto the
session as the `claude_exit` warning. A lost login is not on stderr at all, measured on 2.1.358 with an empty
config directory: the CLI ends the turn with `is_error` and `api_error: "no_credential"`, in the words
"Not logged in · Please run /login".

### The child's environment

A child inherits the daemon's environment minus the variables that would bill, or run, as something other than
the operator's own login (`claude_engine::BILLING_ENV`: `ANTHROPIC_API_KEY`, which `-p` uses ahead of the
subscription whenever it is present, `ANTHROPIC_AUTH_TOKEN`, `CLAUDE_CODE_OAUTH_TOKEN`, `ANTHROPIC_BASE_URL`,
`ANTHROPIC_CUSTOM_HEADERS`, `CLAUDE_CODE_USE_BEDROCK`/`VERTEX`/`FOUNDRY`). The filter is `child_env`, the one
place the inherited environment goes through; letibot sets none of them on purpose today, and the day it does
it is set on the command, beside its reason. The engine's own label, "on the operator's Claude plan", is then
true of every child.

### Limits and retries, read as structure

A limit is read off the stream, not off the words of the result. `fixtures/api-refused.jsonl` is the real CLI
(2.1.358) refused by a local stub with a 429, with a 529, and run with no login:

- `system` `api_retry`: `attempt`, `max_retries`, `retry_delay_ms`, `error_status` and `error` (`rate_limit`,
  `overloaded`). `rate_limit_type` and `resets_at` (seconds) are there only while the retry waits for the account's
  usage limit to reset; that form is from the CLI's own schema text, not recorded.
- `rate_limit_event`: `status` is `allowed`, `allowed_warning` or `rejected`. Only the top-level `rejected` means
  requests are refused; one window `rejected` alone does not, nor does a limit paid extra usage carries on past.
  Also from the schema text: the recordings only hold `allowed`.
- `result`: `api_error_type` (`rate_limit_error`) with `api_error_status`, or `api_error: "no_credential"`.

A retry is said on the session as `claude_retry` the moment it happens, so a turn waiting one out is not drawn as
hung. A limit is the typed `ProviderTrouble` a provider's is, with its reset when the CLI gave one, which is what a
waiter sleeps on. A turn that got through after a retry ends with no limit. `limit_of` keeps the words as the
fallback for an older CLI. No login is said as `claude_login`.

## The queue, from the orchestrator's side (B5)

- **A package's worker never touches the queue** (Q1): its job ends at a commit on its branch.
- **The orchestrator drives the queue through the bridge**, so landing does not re-run on the
  orchestrator's box the gate the queue already owns, nor bypass its history. With B5 the bridge
  holds a head on the repository's queue and Claude does what the operator does with `/queue`,
  recorded under `bridge:<identity>`: `leticode_queue`, `leticode_submit` (`{row}`),
  `leticode_queue_verb` (the verbs `mergequeue::verbs` already has), and `letibot-mcp wait-queue
  <repository> <row>` exiting on land (0), rejection or veto (10, the reviewers' words), gate
  failure (20), or timeout (30).

**Built: `queue`**. `{action: "enqueue", branch, why, target?}` puts a pushed branch up for
review through `mergequeue::enqueue::enqueue_branch`, the same checks a seat's `queue` tool makes,
recorded under `bridge:<handle>`. `{action: "status", id?}` reads that row's review and landing
state, or the repository's queue without `id`. It writes to the daemon's store and refuses when
there is none. Tested in `crates/bridge/tests/queue_enqueue.rs`.

**Built: `leticode_queue_verb`.** `{verb, id?, why?, target?}` with the verbs of
`mergequeue::verbs`: `approve`, `restart`, `veto`, `rm`, `reset`, `clean`, `regate`. Each is the
`_by` form recorded as `bridge:<handle>`, so the history says the bridge moved the row and not the
operator. A row of another repository is refused (`verbs::in_scope`), and `reset`/`clean` without
`id` sweep this repository's parked rows only. A veto cannot reach the child that wrote the branch,
so the words stay on the row. `verbs::may` is the one verb x actor table: the bridge may not approve a
row any bridge seat enqueued (the operator approves it with `/queue approve`), and nobody but the
operator restarts a row the operator parked or any withdrawn row.

**Built: `letibot-mcp wait-queue <repository> <row> [--timeout 2h]`.** It polls the store of the
folder's daemon every 5 s and follows the row through its review into its newest landing (a branch
that moved after approval gets a new landing, so the waiter keeps going). It exits 0 on `landed` or
`landed_local`; 10 on `rejected`, `cannot_decide`, a withdrawn review or a withdrawn landing; 20 on
a `failed`, `timed_out`, `conflict` or `blocked` landing and a `blocked` review; 30 at the timeout;
2 when there is no store or no such row. stdout is the row's state as `queue` `status` reads it,
with the reviewers' `reasons`. Not built: `leticode_submit` (`{row}`), and `leticode_queue` beyond
`queue`'s `status`.

## Watching a session the bridge did not start (B6)

The review queue's own session lives in each folder's daemon and starts a reviewer subagent per
claimed row (`s-gatekeeper-<key>-sub-*`). `leticode_attach` is the same head `leticode_start` keeps,
on a session somebody else opened:

- **It starts a daemon only to reopen a stored session.** With nothing listening on that folder's
  socket, an id the store has for the folder starts the folder's daemon on that id, which resumes
  its transcript. Any other id is a refusal naming the socket. `leticode_send` on a session this
  bridge held until its daemon stopped reopens it the same way.
- **`watch_only` (the default) is a real cap, not a promise.** A watching head never sends a prompt,
  never answers a card, never interrupts; `leticode_send`, `leticode_todo`, `leticode_answer` and
  `leticode_stop` refuse on it.
- **`session: "gatekeeper"`** is THIS folder's review-queue session, **one per daemon**: the id is
  `s-gatekeeper-<workspace key>`, derived by `letibot_sessionlog::gatekeeper_session` from the same
  key the launcher names the folder's socket with, because every daemon on the box shares one store
  and two of them appending to one transcript is silent corruption.

**A watcher must not count as somebody who can answer.** Attaching a second head steals nothing from
the operator's screen - the daemon publishes a card to every attached head and settles it with
whichever answers first - but it *can* be counted: a card whose `Hub::deciding_heads` is empty waits
for one, up to its own expiry (five minutes by default), because a head may attach while it waits
and find the card in the session's snapshot. Posting to a head that will never answer is not the
same thing: a watching head declares `Caps { can_decide: false }` and the daemon refuses any
`Answer` from it.
**The reviewers are child sessions, and one line each is what the parent's hub carries.**
`SessionEvent::Subagent` becomes a `subagent` entry in `leticode_events` - the slug, the branch its
task named (*"- branch: agent/P1"*, the only place a child's branch appears on the wire) and its
first line as the verdict. A head that attaches mid-review reads the running ones from the
snapshot's `subagents`; **following one reviewer's turns needs a second `leticode_attach` on its
session id.**

## `leticode_transcript`: the conversation, not the store

`leticode_events` is a progress ring whose texts are cut to one line, and a pane that follows a
session read-only needs the conversation. Reading the store directly is the operator's ruling
against (*"not a good idea"*): `sessions.db` is one file every daemon on the box shares, and a row
there is the STORE's shape. So the tool asks the daemon what a head would be handed -
`ClientFrame::Peek { shape: Rows }`, whose answer is the session's own snapshot - and **no file is
opened and no second reader exists**; a session this bridge only WATCHES answers the same read.

One word per item kind - `user`, `assistant`, `tool_result`, `system`, `reasoning`, `segment_mark` -
plus three facts a reader cannot derive: **`i`**, the row's position in the SESSION, with `next` as
the cursor, counted against the snapshot's `items_dropped` (a snapshot is the TAIL of a
conversation, so a cursor of window positions would re-read or skip when the window moved);
**`cap`**, stated in every answer with `cut` on any string cut at it, 8 000 CHARACTERS and not
bytes; and **`content: null`** for a row the daemon announced and has not reconciled, which is not
the same statement as an empty message. A tool result carries its `outcome` (`ok`, `failed`,
`denied`, `not_run`, `backgrounded` …) and the reason for `failed`/`not_run`; a user row carries
`speaker` (`operator`/`agent`) and names its `attachments` by type, never their bytes. A read for a
session the daemon does not hold is answered `Rejected`, keyed `peek:<session>` because a `peek` is
the one frame whose answer carries no client id.

## `leticode_mode`: the bridge asks, a person answers

A bridge session's point is fixed at `leticode_start`, and the bridge sends `consented: false` there
- so `allow-all` on an unconfined session could only be reached by a person typing `/mode allow-all`
into a head. That is the right rule and a hole in the workflow. **`Mode { name, consented }` could
not carry this**: it is a head saying *set it, and I confirm it*, and a head that is a program is
exactly what must not confirm. So the ask and the set are two frames, added in `PROTOCOL_VERSION`
54:

| frame | direction | meaning |
|---|---|---|
| `ClientFrame::ModeConfirm { name, seat }` | head → daemon | *put the confirmation for this point in front of a person* - it consents to nothing; `seat` says WHO is asking (protocol 88 and later), read for one thing (the restore, below) |
| `ServerFrame::ModeConfirm { req_id, name, asked_by }` | daemon → the OTHER heads | the card, on every head that declared `can_decide` except the one that asked |
| `ClientFrame::ModeConsent { req_id, yes }` | head → daemon | a person's answer, which settles the request it names |
| `ServerFrame::ModeSettled { req_id, client_request_id, name, applied, answer, said }` | daemon → every head | how it ended, and every other head's card coming down |

**The rule is structural, not a promise.** The daemon pushes the card to every attached head with
`Caps::can_decide` **except the asking head** (`Hub::deciding_heads_except`,
`Hub::push_frame_where`), and `Harness::answer_mode_confirm` refuses a consent from any head that was
not asked. The bridge has no code path that sends `consented: true` and none that sends
`ModeConsent`; its half is `Head::ask_mode`, whose whole vocabulary is the point's name.

Three ends: **the point needs nobody** (`writes-allowed`, `read-only`, `allow-all` inside a VM)
applies at once and settles `answer: nobody, applied: true`, because whether a point needs a person
is the DAEMON's fact (`Harness::mode_needs_consent`); **nobody can be asked** - the session's only
decidable head is the one that asked - is a `Rejected` on the asker's stream naming `leticode
--session <id>`, and nothing changes; **a person answers**, and `yes` applies the point through the
same `Harness::set_mode_consented` the operator's `/mode` reaches, while `no` applies nothing and
says so on the settle frame. The card is the same card `/mode allow-all` raises (`App::mode_confirm`),
answered by `Action::ModeConsent` carrying the request's id.

**A fourth end is the restore.** The seat that STARTED a session may put back an `allow-all`
the operator confirmed on it before, with no card: `Harness::ask_mode_confirm` checks the ask's
`seat` against the session's own row, and looks for a confirm recorded for THIS session - the durable
`session_mode.allow_all_confirmed_at`, or the answer still standing beside the session's row. On both facts it applies the point and settles
`answer: restored, applied: true`, `said` naming the instant the word was given and the warn line
`mode_restored` saying the same. It is a key into the daemon's rows, not a credential: a bridge that
names a seat it is not, a session nobody ever confirmed, and a confirm recorded on one of the seat's
OTHER sessions all end at the card above, and a FIRST `allow-all` still goes through a person.
What it ends is the loop where a session's point is lost to a reopen or a narrowing and every run
afterwards asks a person the same question again. A session already standing at the consented
`allow-all` settles `answer: nobody, applied: true` with no card: there is nothing left to answer.

**A program's `Mode` frame moves one session.** The point a start carries is recorded against that
session alone. Only a person's `/mode` writes the project's row, where later sessions open.

**The point is written down; the ANSWER is written down twice.** The row a person's yes writes
(`modes::record`) carries the instant beside the point, and a resume re-derives the consented
`allow-all` from that pair (`harness/open.rs`). The instant is ALSO stamped in
`session_mode.allow_all_confirmed_at`, because `set_session_mode` overwrites `consented_at` - so the
next narrowing, which drops the point, does not drop the fact that a person answered. That column is
the restore's whole evidence, and a restore writes the ORIGINAL instant back beside the point rather
than the moment the seat asked again.

**One open request per session, and a new ask supersedes it**, settled `answer: nobody, applied:
false` with the reason so the old card comes down first - including an ask superseded by a restore,
which is how a card that a person never answered comes down. **A caller reads back the point IN
FORCE**: a consented `allow-all` on a bare host lands on `allow-all (this box, consented)`.

## Reading a Claude Code conversation

`crates/claude` reads a Claude Code transcript into this head's rows, one JSONL line at a time
(`letibot --session cc-<uuid>`), rendering nothing and publishing nothing - no credentials, no
subagent directories, no writes - so its rules are testable in isolation. Four things the format
makes non-obvious:

- **Most of the file is not conversation.** Fifteen of its seventeen line types are never a row, so
  a notice is said once per TYPE with a count; one scrap per unknown line buries the transcript.
  `aiTitle` is the title.
- **A message is one block per line, and nothing repeats** - no repeated `text` block and no repeated
  `tool_use` id - so an importer must not dedupe by `message.id`.
- **The speaker is DECLARED**: `origin.kind` and `promptSource`, with `isMeta: true` winning over
  both and absent meaning the operator. A subagent is a FILE - `<uuid>/subagents/agent-*.jsonl`,
  its `.meta.json` naming the `toolUseId` of the `Task` call that spawned it - not inline
  `isSidechain` lines.
- **`cost-state` is cumulative**: take the last, never the sum.

Three parser traps, each of which attributes machinery to the operator without saying so: `<` is a
byte, so a frame parser that strips it and then reports offsets into the remainder slices one short
and hands the whole frame back as their words; a "first line found" flag set before the check
reports "(no operator line)" for a transcript whose first `user` line is machinery; and a
`<pasted_content>` frame's closing tag carries its id, so matching `</tag>` exactly misses every
paste.

### Continuing one in letibot

`letibot --continue claude-<id>` (or `cc-<id>`, or a unique id prefix) moves a Claude Code
conversation into letibot in one command. The first time it opens a new session `claude-<id>` in
the transcript's folder: the transcript is imported so heads show the history, and the turns run on
the Claude engine with `claude -p --resume <id>`, so the model keeps its own context. The seat takes
the name the old Claude Code seat had in the rooms (`--claude-room-name` overrides), so a DM to the
old handle reaches it. Later runs reopen the session holding the conversation: the `claude-<id>`
one, a session switched with `/models claude#<id>`, or an earlier `cc-<id>` import. Exit the Claude
Code that holds the conversation first: two writers would fork its transcript. An unknown id is
refused with the closest transcripts. `harnessd --find-foreign WORD` is the lookup.

`--continue oc-<id>` (`opencode-<id>`) imports an opencode session. Import only: opencode has no
engine here, so its turns run on letibot's own model.

On the Claude engine letibot never sends its copy of the conversation, so it never folds it: no
wall compaction, `/compact`, rolling records or keep-warms on letibot's door. Claude Code compacts
its own context.

A Claude engine turn carries pictures as well as words (png, jpeg, gif and webp, up to 20 MiB each);
one that cannot go is named in a row. Each question of an `AskUserQuestion` is a card of its own, one
after another, and an edit's permission card shows its diff.

A turn on it ends when Claude Code says it is idle, so words said mid-turn are answered in the same
turn. A background agent keeps it from idle: that turn ends at its answer, and what the agent brings
is a turn of its own.

`/effort default|low|medium|high|xhigh|max` sets Claude Code's own `--effort`, and so does the `effort`
row in `/config`. It starts a new process on the same transcript at the next turn, once background work
has ended, and does not outlive a daemon restart.

`letibot --forget claude-<id>` (`cc-`, `oc-`, a unique prefix) removes the session an import made,
with its rows, transcripts and fold records, so the next `--continue` imports the conversation
again. The source transcript is never touched. It is refused while a daemon holds the session open,
and asks first unless given `--yes`. A reopen whose transcript was written since the session last
was says so and names `--forget`. `harnessd --forget-foreign WORD --yes` is the store half.

### Choosing the model and the turn cap

`/models claude:opus5.5` (or `claude/opus5.5`) moves the session onto Claude Code. The names are
`opus5.6`, `opus5.5`, `sonnet5.6`, `haiku5.5` and `fable5.2`; `opus`, `sonnet`, `haiku` and `fable`
are Claude Code's own aliases, and a full `claude-*` id is passed as it is. Any other name is refused
with the list. The `/models` picker and head-api's `GET /v1/models` list the same names. A line typed
while a turn runs waits for the turn's end.

`max_turns=N` on the line caps the agentic turns one prompt may take (`claude --max-turns`) for this
session, over `[claude] max_turns` in `leticode.toml`, and survives a restart; `max_turns=none` lifts
it. A chat sets it with `max_turns` on `POST /v1/sessions`. With none of them there is no cap. A
turn that reaches the cap ends with "Claude Code stopped at its turn cap (N); /retry continues", and
`/retry` sends one more prompt under the same cap.

### Claude Code's background tasks as jobs

Each task Claude Code puts in the background (a shell, a subagent, a monitor) is a row in the
session's job table under Claude Code's own task id. It is in the jobs list (ctrl-q), in `/job`, and
in `/job ID`, which shows the summary and the end of the output file once the task has ended. A
subagent's own background work is not listed. The row settles on the task's notification with the
status Claude Code gave (`completed`, `failed`, `stopped`), or as "ended with Claude Code's process"
when the process went first. A daemon restart ends them too: the row then reads "lost at restart".

A board row waits on one with `wait_on {"job": "<task id>"}` and is freed when the task's
notification arrives. This covers the session's board and the board Claude Code writes through the
bridge.

`del` in the jobs list, or `/job kill ID`, ends that task alone: letibot writes a `stop_task` control
request on Claude Code's stdin and the row settles when Claude Code says so. Stop of the turn works
as before: it asks first while background work is open, because Claude Code's interrupt also ends
background agents.

### Claude Code's subagents as children

Each `Agent` call, foreground or background, is a child session of the session that made it,
`<session>-agent-<call>`. It is in the subagents view (ctrl-g) and in
`GET /v1/sessions/{model}/children` beside letibot's own children: named by the call's description,
with its prompt, its `subagent_type` as the role, the model answering it, its state and the size of
its context. The row moves between turns too. An agent another agent started is listed under the
session, not under that agent.

- Its conversation is stored as the stream brings it, so `p` in the view and
  `…/children/{child}/transcript` read it. Claude Code keeps its own copy in its config folder,
  `projects/<project>/<session>/subagents/`.
- A permission card it raises names it, as a letibot child's card does.
- `del` in the view, or `/job kill` with the child's session or Claude Code's task id, stops that
  agent alone through `stop_task`. The turn that called a foreground agent goes on with an
  interrupted result. The row then reads `failed`, with `stopped` as the reason.
- There is no cost per agent: Claude Code reports cost for the whole session, where it is counted.

## What is measured

`crates/bridge/tests/transcript.rs` and `crates/bridge/tests/mode_consent.rs` drive the daemon's own
`Daemon::serve` over a real store, with only the MODEL a fake on loopback, and read every *did it
change* back through a second, watching head (`can_decide: false`); `daemon_record.rs` runs
`scripts/letibot --daemons` over a bridge-started fake `harnessd`. The TUI's half is
`a_confirmation_another_head_asked_for_is_the_same_card_answered_by_its_id`
(`crates/tui/src/app/tests/settings.rs`). The two suites that seat `--bash` need a delegated cgroup
v2 subtree.

## Packages

| id | builds |
|---|---|
| B1 | `crates/bridge`: the MCP server and the `wait` verb; tests against a daemon on a temp workspace with a fake provider |
| B2 | `leticode_events` with the compact progress and the cursor; the report parsed into fields in `status` |
| B3 | the `/delegate` skill - landed as the plugin's `leticode` skill - and registering the server with Claude Code: `claude mcp add`, or one `/plugin install leticode --marketplace deadtrickster/letibot` now that the plugin exists (`claude-plugin/`) |
| B4 | `escalate` |
| Q1 | a bridge-started daemon runs `--no-queue` |
| B5 | `queue`, `leticode_queue_verb`, `letibot-mcp wait-queue`; `leticode_submit` (not built) |
| B6 | `leticode_attach` with `watch_only` (`can_decide: false`); the subagents a session spawns in `leticode_events` |
| B8 | `leticode_transcript` and `leticode_mode`; protocol 54's four mode-confirmation frames |
