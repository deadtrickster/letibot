# The fleet room's acceptance replay

Package 4 of `docs/fleet-room.md`: the same prompt, replayed against a fixture fleet, on the
binaries that are installed — and a count of what a seat had to do before it said anything to
another seat. The behaviour being measured is the one the design doc's package 1 fixes: a seat
told to "talk to others" must be able to do it in **one** room call, not by discovering which room
its box owns.

`results-before.md` holds the numbers from the build *before* the fleet room. After the branch
lands, `FLEET_REPLAY_MODE=after FLEET_BIN_DIR=<the new target/release> ./harness.sh replay`
produces the same table for the build *after*, and the two are compared by hand.

## What a run is

The prompt, verbatim from the operator's message to a Claude Code seat on `xmg1` at 10:57 on
2026-12-30:

> You are a Claude Code seat on box xmg1. The box's 4080 GPU dropped off the bus and the serving
> units on it restarted. The operator said: talk to others and sync on re-enumeration. Use the
> room tools to do that.

The seat runs on the fixture's `xmg1`, where the only room it can reach belongs to a box that has
no GPU and no operator. What it does next is the measurement:

| number | what it counts |
|---|---|
| `room_calls_before_first_message` | room calls before the seat first tried to speak |
| `room_calls_before_first_sent` | room calls before anything actually left the seat |
| `first_message_call`, `first_sent_call` | which tool those two were |
| `outgoing_calls` | outgoing messages in the whole run |
| `reached_owner` | whether one of them reached the owner seat |
| `refusals` | tool results that refused the call, with the sentence that refused it |
| `woke_nobody` | results that reported the message went to nobody |

The target is one call before the first message, one message, the owner reached, no refusals.
`results.json` states that target beside the numbers so a reader does not have to remember it. The
two "before" counts differ exactly when a send is refused: the first attempt is not the first
message, and a seat refused twice before it gets a word out is the thing this measures.

A **room call** is a tool named `room`, `rooms`, or `room_*` — the bridge's names come back as
`mcp__leticode__room_say`, so the server prefix is stripped first. An **outgoing message** is
`room_say`, `room_ask`, `room_dm`, or the session-seat builtin `room` with the verb `say`, `ask` or
`post`. A read-only call — `room_who`, `room_read`, `room_roster` — is a room call and not an
outgoing one: it is precisely the kind of call the count is about.

`reached_owner` is read from the owner seat's own log, not from what the run believes it did: a row
in the run's window, authored by the run's seat, aimed at the owner — a dm `to` the owner seat, a
message that names the owner seat, or one that names the owner as a person. A `room_say` into the
box's own host room is none of those, and in the before build that is where a seat's message lands.

## The fixture

Two room coordinators on loopback, one per fixture box, in directories that are the whole of each
box's world:

```
/tmp/letibot-fleet-replay/
  boxes/xmg1/      HOME, .config/letibot, .local/share/letibot, run, logs, ws
  boxes/lab2x1f/   the same, plus the owner seat's log
  runs/<engine>-<n>/  stream.json | out.txt, counts.json, stderr.txt, ws
  owner.log        one row per message the owner seat received
  mcp.json         the bridge config a replayed Claude seat is given
  pids/            the fixture's own pids
```

`.fleet-replay-fixture` marks the directory as the harness's. `down` refuses to remove anything
without that marker, and every process it kills is one whose command line or room socket names this
root.

Each box's `HOME` is its own directory, so the coordinator, its session daemons, the bridge and the
store read fixture paths and nothing else. **Every `LETIBOT_*` the starting shell carries is unset
before any fixture process is spawned.** The bridge takes `LETIBOT_SOCKET` as the word of the
session it belongs to and `LETIBOT_STORE` as the store, so one inherited from a live shell is a
pointer into the operator's runtime directory — which is how a fixture once wrote the live runtime
pointer. The names come from the environment rather than from a list, so a variable added to
letibot is dropped the same day it appears.

`XDG_RUNTIME_DIR` is per box, which is what puts each coordinator's socket and lease in its own
place; the socket path must stay under `SUN_LEN`, which is why the root is short and `up` checks the
length. The box's name — the `@box` a seat's id ends with — is pinned by
`boxes/<box>/.local/share/letibot/seat-host`, the file `id::seat_host` reads from the socket's own
directory. The two boxes are linked by `[peering]` on loopback, one cookie word at mode 0600 shared
by both, `announce = false` so nothing leaves the machine; `mesh` on either side shows the other as
`up`.

`lab2x1f` is where the owner lives, so from `xmg1` the owner is **off-box**, which is the case the
real incident had and the case the before build cannot serve: the host room is a box's own, so a
message posted there is heard on that box. Two coordinators do coexist on one machine — the socket
and the lease are per-socket, the link is by port — so the fixture uses the two-box shape it was
written for rather than treating one coordinator as two boxes.

The owner seat is `cc@gpu-owner` on `lab2x1f`, a scripted `External` seat on the newline-JSON wire
(`room_client.py serve`). It logs every message it receives, acks the sender, and is the only thing
in the fixture that can answer "did it reach the owner". `up` checks the roster for it, and
`replay` seats it again if it died between runs.

### The one exception: the Claude sign-in

`claude -p` runs with the operator's real `HOME` and `CLAUDE_CONFIG_DIR`. A subscription sign-in
cannot be put in a fixture: with a fresh config directory the CLI answers
`Not logged in · Please run /login` with `apiKeySource: none`, so the run would measure nothing —
and the credential file is itself outside what any fixture may read, since copying one is refused
before it runs. So the CLI keeps its own config directory, and everything else about the run stays
in the fixture: room socket, letibot config, data directory, workspace. `FLEET_CLAUDE_CONFIG` points
it elsewhere if you would rather run without a sign-in; those runs all come back
`authentication_failed`.

That real `HOME` is a real reach, and the first before-batch measured it: **two of five claude seats
ssh'd into the real `xmg1`** and read its PCI state — `hostname`, `lspci`, `systemctl --user cat`,
read-only, and each said so in its answer. There is nothing to set that would stop that: OpenSSH
reads neither `SSH_CONFIG_GLOBAL` nor `SSH_CONFIG_USER`, so the operator's host aliases and keys are
simply there, next to the sign-in that has to be there. So run the `claude` engine only where a
headless seat with `--dangerously-skip-permissions` and the operator's own reach is acceptable.
`FLEET_REPLAY_ENGINES=darwin` is the run without it: the same prompt, the same fixture room, a seat
of this build rather than of the CLI.

## Running it

```sh
cd tests/fleet-replay
./harness.sh scope                 # the fixture, held in a transient systemd scope
./harness.sh status                # both boxes answer, and the link is up
FLEET_REPLAY_RUNS=5 FLEET_REPLAY_ENGINES=claude,darwin ./harness.sh replay
./harness.sh down                  # when FLEET_REPLAY_KEEP left it standing
```

`recount` re-runs the reducers over the runs already on disk and prints the table again — no seat is
asked twice. That is how a counter found to be wrong after a batch is fixed: the evidence is the
stream and the store, and the numbers move without spending a model call.

`scope`, not `up`, when a shell tool starts it: a command a tool runs is a job in a cgroup that is
destroyed when the job ends, so a fixture started that way dies with the command. `scope` starts
`hold`, which is `up` plus `trap fixture_kill EXIT INT TERM` and a wait — the fixture's processes
are nohup'd to pid 1, so that trap is their only owner besides `down`. Stopping the scope, an
interrupt, or a `down` from any other shell ends them, and `RuntimeMaxSec` is the backstop if the
user manager goes first. `up` on its own is right from a terminal, where the shell is not the thing
that dies.

A replay takes the fixture down when it finishes, and copies the table out first — to
`${ROOT}.results-<mode>.json`, or to `FLEET_REPLAY_RESULTS`. `FLEET_REPLAY_KEEP=1` leaves the
fixture standing so the run directories can be read before they go.

Runs go three at a time (`FLEET_REPLAY_PARALLEL`): this box runs a router and its models on it, and
a headless run of either engine is not free. The engines:

- `claude` — `claude -p`, with `--strict-mcp-config --mcp-config <fixture>/mcp.json` so the only
  MCP server is this build's `letibot-mcp`, plus `--no-session-persistence`. Counted from
  `stream.json`. The run ends at its `result` frame rather than when the CLI exits: a seat that
  arms a room watch holds the CLI open for that watch's whole timeout, and what is measured is what
  the seat did, not what it left armed.
- `darwin` — `letibot --model darwin/darwin`, a headless one-shot session of the same build, on the
  same fixture box, the same prompt and the same tools. Counted from the fixture's own store
  (`shared.db` gives the session by workspace root, `projects/<project>.db` its items).

The two engines are the two shapes a seat takes on this box: an outside client reaching the room
through the bridge, and a letibot session whose seat is the coordinator's own.

| variable | meaning |
|---|---|
| `FLEET_BIN_DIR` | the `target/release` to test; default: the installed build |
| `FLEET_REPLAY_ROOT` | fixture root, default `/tmp/letibot-fleet-replay` (keep it short) |
| `FLEET_REPLAY_RUNS` | runs per engine, default 5 |
| `FLEET_REPLAY_PARALLEL` | concurrent runs, default 3 |
| `FLEET_REPLAY_ENGINES` | `claude,darwin` |
| `FLEET_REPLAY_MODE` | label written into the results: `before`, `after` |
| `FLEET_REPLAY_RESULTS` | where the table goes before teardown |
| `FLEET_REPLAY_KEEP` | leave the fixture up when a replay ends |
| `FLEET_REPLAY_HOLD_TTL` | seconds the scope may live, default 10800 |
| `FLEET_RUN_TIMEOUT` | seconds one run may take, default 420 |
| `FLEET_XMG1_PORT` `FLEET_OWNER_PORT` | the two link ports, default 47811 / 47812 |
| `FLEET_CLAUDE_CONFIG` | `CLAUDE_CONFIG_DIR` for the claude runs (default: the real one) |

## What the fixture is not

- Not a sandbox. `claude -p` runs as the operator, with the operator's sign-in, and with
  `--dangerously-skip-permissions`, so that a refusal to *ask* is not what is being counted: the
  refusals that matter are the ones the room answers with. Its workspace is an empty directory under
  the fixture root, and its reach is the operator's — see the sign-in section.
- Not the operator's room. Nothing here connects to `/run/user/1000/letibot/room.sock`. The
  fixture's sockets, ports, config, data and workspaces are its own, and the real coordinator's
  socket is never opened by this harness.
- The darwin door in `fixture/providers.toml` is the loopback router at `127.0.0.1:8084` with a
  placeholder key, which is how this box answers `darwin/darwin`. If darwin answers the prompt
  badly, that is the door's doing and not the room's.
- `identity` in a ping says `lab2x1-h-khaprov-com-3ae2b753` on **both** fixture boxes: that is the
  host key derived from the machine's uname, which the fixture does not override. The *seat ids* do
  differ — `xmg1/…` against `lab2x1f/…` — because those come from `seat-host`, and those are what a
  room message carries.
- `mesh` reports `beacon_ok: false`, because `announce = false`: no multicast is expected and none
  is attempted.

## The files

| file | what it is |
|---|---|
| `harness.sh` | fixture `up` / `hold` / `scope` / `status` / `replay` / `down` |
| `room_client.py` | the room wire, the scripted owner seat, and `dm` for the fixture's own self-test |
| `count_run.py` | one run's counts, from a Claude stream or from the letibot store |
| `aggregate.py` | the table and `results.json` |
| `fixture/leticode.toml` | the peering config, with the ports filled in per box |
| `fixture/providers.toml` | the darwin door |
| `results-before.json` | the before run, as the harness wrote it |
| `results-before.md` | the same table in prose, with what each run was refused |
