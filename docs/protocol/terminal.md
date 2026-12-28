# Terminal

`GET /v1/term` gives a client a terminal on the box: the operator's byobu, or the TUI on one
session. It is off unless head-api runs with `--term`, and only an `owner` token may open it
(`crates/bridge/src/head_api/term.rs`).

## Request

A websocket upgrade (RFC 6455, version 13) with the bearer token:

| query | meaning |
|---|---|
| `target=byobu` | `byobu new-session -A -s NAME` (tmux when byobu is absent) |
| `name` | the byobu session, `[A-Za-z0-9_-]{1,64}`, default `letichat` |
| `target=tui` | `letibot --session ID` |
| `session` | required for `tui`, `[A-Za-z0-9_.-]{1,64}` |
| `rows`, `cols` | first size, clamped to 1..=500 and 1..=1000, default 24x80 |

The command is fixed by the server; the query never reaches argv except as the validated name or
id. The child runs in `$HOME` with `TERM=xterm-256color`, in its own session and process group.

Refusals: `404 term_off`, `403 not_owner`, `400 not_websocket`, `400 invalid_query`,
`503 term_unavailable` (see `errors.md`).

## Frames

Every message is binary. The first byte names the stream, the rest is that stream's bytes
(flowy's framing):

| tag | direction | payload |
|---|---|---|
| `0x01` | server to client | raw pty output, at most 32 KiB per message |
| `0x02` | client to server | raw bytes written to the pty |
| `0x03` | both | JSON control |

**The tag byte means something only in a binary data frame.** A close frame's payload is a
two-byte status code, and `1000` begins with `0x03` — the tag a control body carries — so a reader
that branches on the first byte alone parses a close as JSON. Branch on the frame's opcode first.

Control messages:

* server first: `{"type":"hello","target":"byobu"|"tui","name"|"session":…,"host":…,"rows":R,"cols":C,"marks":"133"}`
* client: `{"type":"resize","rows":R,"cols":C}` (clamped as above); other types are ignored
* server: `{"type":"mark",…}` for every OSC 133 prompt mark in the output — see **Semantic
  marks** below
* server last: `{"type":"exited","why":"…"}` then a close frame. `why` is always present:
  `exited with status N`, `killed by signal N`, or `the reader fell behind`.

**A client must ignore a control type it does not know.** The server's set grows; `hello` names
what this server publishes.

A client message over 64 KiB (tag included) is closed with 1009, so a paste goes in pieces. A
protocol error is closed with 1002. A client that falls 256 queued messages behind — output and
`mark` messages share the queue — gets `exited` with `the reader fell behind` and a 1008 close.
When the client closes first the child's group gets SIGHUP, and SIGKILL two seconds later if it
is still there; a byobu client detaches and the session stays.

Each open and close is one stderr line naming the token label, the target and the name or session.

## Semantic marks (OSC 133)

A shell that marks its own prompts writes FinalTerm's OSC 133 sequences: `A` where a prompt
starts, `B` where what the person typed starts, `C` where that command's output starts, and `D`
where it ended, with its exit code — `133;D;7`, or `133;D;exit=7` as Ghostty and friends spell
it. tmux 3.7 reads them for copy mode; Ghostty 1.3 moves the cursor with a click on one.

The server neither invents them nor strips them: the sequence belongs to the client's own
terminal, and the `0x01` frames carry it untouched. What the server adds is its **position**, so
a client that renders the stream can jump prompt to prompt and fold one command's output.

`hello` carries `"marks":"133"` (`MARK_SCHEME`, `head_api/term.rs:42`) while the server reads
that scheme. After any pty read that completed one or more marks comes one control message per
mark, in the order the stream carries them (`mark_frame`, `head_api/term.rs:382`):

```json
{"type":"mark","mark":"D","at":41,"exit":7}
```

| key | meaning |
|---|---|
| `mark` | `A` prompt, `B` input, `C` output, `D` end |
| `at` | byte offset of the introducer `ESC ] 133 ;` in the output stream: the count of bytes received on tag `0x01` since the open. It is always inside what the client already holds. |
| `exit` | only on a `D` whose shell said one |

Two rules a client may rely on:

* a mark is never announced before the output frames carrying its bytes have been sent (both
  ride the same queue, `queue_output`, `head_api/term.rs:393`), so a jump can be made the
  moment the message arrives;
* a read that completes no mark sends no message. Nothing else changes: a client that ignores
  `mark` sees exactly the stream it saw before.

A mark is whatever wrote it, including a `cat` of a file that happens to contain one — the
position is where a screen would have jumped, and the server does not guess who wrote it.

### Getting marks into the stream

Nothing is installed in a shell the server does not own: the byobu target attaches the
operator's session, and the command is fixed by the server. A shell writes marks when its rc
asks it to. `bash_snippet()` (`crates/tools/src/exec/marks.rs:229`) is that text, and the
recorded byte stream in `marks.rs:461` is what a bash with it sourced writes, one pty read at a
time:

```bash
__lt_133_precmd() { printf '\033]133;D;%s\007' "$?"; }
case ";${PROMPT_COMMAND};" in
    *";__lt_133_precmd;"*) ;;
    *) PROMPT_COMMAND="__lt_133_precmd${PROMPT_COMMAND:+;$PROMPT_COMMAND}" ;;
esac
PS1='\[\033]133;A\007\]'"${PS1:-\u@\h:\w\$ }"'\[\033]133;B\007\]'
PS0='\033]133;C\007'
```

Source it at the END of an rc: `PS1` is wrapped, not replaced. Under tmux whether the marks
reach the far terminal depends on the version — 3.6 only forwards OSC with
`allow-passthrough`, 3.7 and later read the marks themselves — so a viewer must not assume a
mark exists just because the shell inside would have written one.

### What a viewer does with them (the letichat half, a later rc)

* `A` is a jump target: one per prompt, which is one per turn at a shell.
* `C` to `D` is one fold: the bytes between them are one command's output, and the fold's
  heading is the `exit` the `D` carried — no parsing of the output needed.
* A `D` whose `exit` is not 0 is the one worth leaving open.
* Offsets are bytes in the stream, not screen rows. A viewer that keeps the bytes it received
  can cut a fold out of them directly; one that keeps only a scrollback buffer has to count
  bytes as it appends, and a resize that re-wraps does not move them.

The reading side lives in `crates/tools/src/exec/marks.rs` (scanner, exit codes, and the
`C`→`D` pairing that turns marks into a command's answer and runtime), which is the same reader
the exec tool uses for its job rows.
