# OSC 7501: a program's own record of what it is doing

Status: implemented for the terminal crate, the daemon's term panes, a Claude Code bridge, the TUI's
term pane and the head-api `/v1/term` socket. What remains is at the end.

A program that speaks the Program Status Protocol says what it is doing on its own terminal:
`idle`, `working`, `done`, `blocked: kind=permission`, `error` and `clear`, with a message and
child records for subagents. Nothing here reads a screen or guesses from an exit code: the program
says it, and the terminal it says it on is the one place a seat's real state can come from.

## The protocol

`OSC 7501 ; <body> ST`, with `ST` as `ESC \` or BEL. The body is `key=value` pairs joined by `:`,
a value is percent-encoded (a message is base64url), and a record with no `id` is the program's
root. A terminal that wants to be asked writes `\x1b]7501;?\x07`; the reply names what it knows:

```
\x1b]7501;?:states=idle,working,done,blocked,error:kinds=permission,question,auth\x1b\\
```

The ceilings are the spec's: 4096 bytes a sequence, 4087 a body, 16 a key, 2732+2048 a message, 256
a record, 8 levels of nesting. `clear` outlives the program, and a record is dropped when the
program exits (`end_program`).

`crates/vt/src/program_status.rs` is the whole of it: `Scanner` (bytes in, events out, a sequence
split across reads kept), `Records` (apply, end, reset, root, children, the 256 cap), `Record::line`
(`blocked: permission · approve Write: src/lib.rs`) and `query_reply()`. `letibot-vt` has no
dependencies, so base64 and the limits are hand-rolled there.

## What was measured, not assumed

Claude Code 2.1.358, recorded on lab2x1 (`crates/vt/fixtures/program-status/claude-2.1.358-bare-pty.txt`
is the bare-pty run, 16 records):

- The probe is one write, `\x1b[>0q\x1b[?u\x1b]7501;?\x07`, and `\x1b[c` (DA1) follows as a
  separate 3-byte write. **A DA1 answer that arrives before the 7501 answer is read as "protocol
  unsupported" and the program says nothing for its whole life.** Any terminal answering the probe
  must answer before the bytes behind it reach the program.
- Reports are BEL-terminated and carry `app=claude-code`: `state=idle`, `working`, `done`,
  `blocked:kind=permission:msg=<base64>`, `blocked:kind=question:msg=<base64>`, child
  `state=working:app=claude-code:id=…:title=…` and `state=clear:id=…` for a subagent, and
  `state=clear` on exit. Escaping a permission prompt goes to `idle`, not `done`.
- With no sign-in it sends no report through the theme and login screens, only `clear` on exit: no
  `blocked:kind=auth` was seen from 2.1.358.
- No environment variable forces the protocol on: the binary carries no `PROGRAM_STATUS` string.

tmux 3.6, the same box:

- An OSC 7501 written by a pane is **dropped** (allow-passthrough on or off), and a DCS-`tmux;`-
  wrapped one reaches the outer client as stripped text `]7501;…` with no ESC - garbage on screen.
- tmux answers the pane's DA1 query itself; it never reaches the outer client.
- An OSC 7501 reply written by the outer client **does** reach the pane byte-exact.

So inside tmux no program can be asked by the terminal it is drawn on. That is why the mechanism is
a pty proxy: the program's terminal is the proxy, which answers the probe itself before forwarding
the bytes behind it.

## What is built

- **`crates/tools/src/exec/term.rs`**: a `!term` pane's reader thread feeds a `Scanner`; on a query
  it writes `query_reply()` into the pane before the rest of the chunk; it keeps a `Records` and
  `TermSession::status()` returns the root record. The `screen` tool's `view()` names it
  (`…, program blocked: permission · approve Write: …`).
- **`crates/tools/src/exec/program_pty.rs`** (`letibot-mcp program-pty [--] <program> [args…]`): the
  in-pane proxy. It runs the program on a pty of its own, puts the outer terminal in raw mode,
  forwards input, output and SIGWINCH, answers the probe itself, and publishes the root record and
  its live children to `<data dir>/program-status/<pid>.json` through a temp file and a rename. The
  file names the proxy's pid, so a snapshot whose writer is gone is not read as a live seat. The
  program's children find the file in `$LETIBOT_PROGRAM_STATUS`.
- **`crates/bridge/src/program.rs`**: the bridge is the program's child, so it reads that file - no
  socket, no probe. `seat_frame_of` adds `facts.working.program` (the line), `facts.pending`
  (`approval`/`question`/`other`, ask `program-status`) for a blocked program, and the program's own
  clock: `turn_since_ms` for `working`/`blocked`, `idle_since_ms` for `idle`/`done`/`error`. The
  seat's state follows from the room's own rule: a blocked program is a seat waiting on the
  operator's approval, not a seat that looks busy.
- **`crates/room/src/seat.rs`**: `WorkingOn.program` (additive wire key, empty when the program's
  terminal does not ask) leads `WorkingOn::line()`.
- **`crates/bridge/src/head_api/rooms.rs`**: a `who` row carries `program` beside `state`/`says`.
- **`crates/bridge/src/head_api/attention.rs`**: `GET /v1/attention` lists a seat whose program is
  `blocked` and whose state is `waiting` as an item of kind `program`: title `<name> is blocked:
  permission`, body the program's message, `answer: "terminal"` (it is answered in that seat's
  terminal, not by a card route), `seat` and `seat_id`. `since_ms` is 0: the coordinator holds no
  moment for a program's blocked state.
- **`crates/tui/src/app/term_pane.rs`**: the pane's `TermPane` scans the same bytes its screen is
  fed and keeps the records; `pane_behind()` leads a detached pane's row with the program's record
  (`blocked: permission · approve Write: … · !term claude`), so a row cut at 80 columns keeps the
  ask and loses the pane hint, and a seat parked on a permission card reads as such from the
  conversation.
- **`crates/bridge/src/head_api/term.rs`**: the `/v1/term` pty answers the probe itself and sends an
  additive `status` control frame (`line`, `state`, `kind`, `msg`, `since_ms`) whenever the
  program's root record moves.
- **`crates/bridge/src/main.rs`**: the seat-frame loop asks every second and says at once when the
  program's line moved, instead of only on its 30 s poll.

To put a Claude Code seat behind the proxy, in the shell that starts it in its pane:

```sh
claude() { letibot-mcp program-pty -- "$(type -P claude)" "$@"; }
```

`type -P` (bash) gives the binary, not the function, so the alias does not call itself.

## What is left, and why

- **tmux**: the proxy is the answer for today's tmux. A tmux that passes OSC 7501 through to the
  outer client would make the proxy unnecessary; 3.6 does not, and a DCS-wrapped one is garbage.
- **`blocked: kind=auth`**: the protocol has the kind and the parser carries it; 2.1.358 never sent
  one, so nothing maps it to a card yet.
- **The hub's merged list** (`idea-attention-inbox-2`) reads `/v1/attention`: the `program` kind is
  additive there and its `answer: "terminal"` needs a reader that knows it is answered in the seat's
  own terminal.
- **A daemon's session seat** has no program line: only a bridge (a Claude Code seat) publishes one.
  Its `!term` pane is scanned by the TUI it is drawn in, and by `screen`, but no roster row says it.
- **`since_ms` of a `program` item** is 0: the coordinator holds no moment for a program's blocked
  state, so the list sorts it first, which is where a blocked terminal belongs.
- **A drawn pane's status** is not drawn in the pane's own chrome: it shows in `pane_behind` when the
  pane is detached and in the `screen` tool's view.
