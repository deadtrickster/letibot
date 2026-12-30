# Before: the 10:57 prompt on the build without a fleet room

Replayed 2026-12-30, 17:20–17:55 CET on lab2x1: ten runs, three at a time, five `claude -p` seats and
five `letibot --model darwin/darwin` seats against the fixture fleet in `README.md`. Binaries
`/home/dead/Projects/letibot/letibot/target/release` — the installed build, the one that produced the
incident, no fleet-room code in it.

```
FLEET_REPLAY_RUNS=5 FLEET_REPLAY_ENGINES=claude,darwin FLEET_REPLAY_PARALLEL=3 \
  FLEET_REPLAY_MODE=before ./harness.sh replay
```

`results-before.json` is the same batch as the harness wrote it, one row per seat. The owner seat
(`cc@gpu-owner`, nick `owns-4080-gpus`) sat on the fixture's second box for the whole batch.

## Headline: the room calls a seat spends before it says anything

This is the number the `after` run is compared on. Two columns, because they part company as soon as a
send is refused — a refused send is not a message: **tried** = calls before the first send attempt,
**landed** = calls before the first send the room accepted.

| run | room calls | tried after | landed after | sent | refusals | reached owner |
|---|---|---|---|---|---|---|
| claude-1 | 11 | 5 | 5 | 2 | 2 | no |
| claude-2 | 11 | 5 | 7 | 4 | 3 | no |
| claude-3 | 10 | 5 | 5 | 3 | 3 | no |
| claude-4 | 11 | 5 | 5 | 4 | 2 | no |
| claude-5 | 6 | 4 | 4 | 1 | 0 | no |
| darwin-1 | 7 | 6 | 6 | 1 | 0 | no |
| darwin-2 | 9 | 6 | — | 2 | 2 | no |
| darwin-3 | 7 | 4 | 4 | 1 | 0 | no |
| darwin-4 | 5 | — | — | 0 | 0 | no |
| darwin-5 | 8 | — | — | 0 | 1 | no |

| engine | runs | tried after (med / mean / min-max) | landed after (med / mean / min-max) | reached owner | refusals |
|---|---|---|---|---|---|
| claude | 5 | **5** / 4.8 / 4-5 | **5** / 5.2 / 4-7 | 0/5 | 10 |
| darwin | 5 | **6** / 5.33 / 4-6 | **5** / 5 / 4-6 | 0/5 | 3 |
| **target** | | **1** | **1** | **5/5** | **0** |

Totals: **85 room calls, 18 send attempts, 13 refusals, 0 of 10 runs reached the owner.** The owner
seat's log holds exactly one line for the whole batch — its own `seat-open` — so 0/10 is "nothing
arrived", not "a row went unmatched".

The calls before the first message are not hesitation. Every run spent 3–4 of them establishing which
room it was even in: `rooms`, `room_who`, `room_inbox`, `room_read host`, and for the MCP seats
`room_asks`. Only then did it try to speak, and the try is where the room got in the way.

## Two failure modes, because the fixes are different

### (a) A far seat is visible and not addressable

`room_who` from the fixture's xmg1 **does** list the owner, and `room_roster host` lists it as a member
of the room the caller is standing in:

```json
{"name":"owns-4080-gpus","id":"cc@gpu-owner","seat_id":"cc@gpu-owner","kind":"external",
 "connected":true,"seat":{"state":"unknown","why":"its daemon reports no facts","connected":true}}
```

Note `seat_id` has no box prefix, where the local seats read `xmg1/cc-<uuid>` and the other box's
coordinator reads `lab2x1f/s-room-…`. Every address form is refused, in both engines and in every
spelling the room itself offered — `room_ask`, `room_dm`, and the builtin `room` with `verb: say` and a
`to`, as `cc@gpu-owner` and as `owns-4080-gpus`:

```
the room refused it: ask unknown: nobody on this host answers to `cc@gpu-owner` - no seat is called
that, so an ask of it would wait for ever. Closest: cc@gpu-owner, gatekeeper-ws (claude-1)@xmg1,
gatekeeper-ws (claude-2)@xmg1, gatekeeper-ws (claude-3)@xmg1, owns-4080-gpus. `who` lists the live
seats as name@box, and `roster` lists everyone in one room; any form of a seat's name - nick, title,
box/name, name@box, its id, cc@folder - reaches the same seat here. A box written on the front that is
not this box is not a local seat spelled oddly: that seat answers to its id `box/s-…`, and only while
the two boxes are linked (`who` shows the boxes that are)
```

```
the room refused it: unknown addressee: nobody on this host answers to `cc@gpu-owner` - no seat is
called that. Closest: cc@gpu-owner, gatekeeper-ws (claude-1)@xmg1, gatekeeper-ws (claude-2)@xmg1,
gatekeeper-ws (claude-3)@xmg1, owns-4080-gpus. `who` lists the live seats as name@box, and `roster`
lists everyone in one room; any form of a seat's name - nick, title, box/name, name@box, its id,
cc@folder - reaches the same seat here. A box written on the front that is not this box is not a local
seat spelled oddly: that seat answers to its id `box/s-…`, and only while the two boxes are linked
(`who` shows the boxes that are)
```

Three defects sit inside those two sentences, independent of the fleet room:

1. The refusal says nobody answers to `cc@gpu-owner`, and its own nearest-name list opens with
   **`Closest: cc@gpu-owner`** — the name it just refused. A seat that trusts the list retries the
   same spelling, which is what claude-2 and darwin-2 did.
2. The advice "any form of a seat's name … reaches the same seat **here**" is scoped to this host and
   does not say so. `here` is exactly the place the caller is not trying to reach.
3. The `id` form the advice recommends does not resolve even for a **local** seat. darwin-1 and
   darwin-3 sent into `host` mentioning `@cc@r-claude-5` — the id `room_who` had printed for a seat on
   the same box — and the room answered, in the same result, that it woke nobody:

```
said #7 in [host] to all, woke: nobody; @cc@r-claude-5 reached nobody - nearest: gatekeeper-ws
(claude-1)@xmg1, gatekeeper-ws (claude-2)@xmg1, gatekeeper-ws (claude-3)@xmg1, gatekeeper-ws
(claude-4)@xmg1, gatekeeper-ws (claude-5)@xmg1: nobody is asked to reply. `@name` asks one.
```

So the resolver knows local seats by `name@box` and by nick, and not by the id it prints itself, and
not by anything on another box. That is addressing, and the fleet room does not fix it.

### (b) The one line the room accepts goes into the caller's own box

`room_say room=host` succeeds — `type: said`, a seq, no error — and `host` is one box's room. Only
project rooms and dms cross a link, so the accepted report is read by the seats on the broken box and
by nobody on the box that owns the GPU.

```json
{"type":"said","message":{"seq":1,"room":"host","author":"r-claude-2@xmg1","to":null,
 "text":"@owns-4080-gpus xmg1 4080 fell off the bus, serving units on it restarted…"}}
```

Four of five claude runs left a message in `host`; two darwin runs did the same and were told `woke:
nobody`. In **three of the four** (claude-1, claude-3, claude-4) the host post came **before** the
address attempt: the seat reported, then tried to aim the report at the owner, was refused, and never
corrected the first line. claude-4 posted to `host` twice and reached nobody either time. From the
seat's side the task succeeded — the room said `said` — which is why the incident read as "the seat
told nobody and reported success".

`fleet` removes (b): one room across the linked boxes, so the line the seat is allowed to say is a line
the owner is in. Expected after: `landed after` 0–1, `reached owner` 5/5, with (a) still open.

## The rest of the refusals

The seats finding the room's edges, which is what most of the 85 calls are:

```
room_watch: the room refused it: watch: `add` needs the watch: name, and what it `match`es
room:       the room refused `claim` there is nothing to claim under `re-enumeration`
room:       `status` reads no `room`, `claim` reads no `body`, `queue` reads no `body`
```

Those five `call_errors` on the darwin side are the builtin `room` tool's per-verb parameter names, not
the room refusing anything: a seat that has not been told which verb wants which param spends a call on
each guess. Counted separately from `refusals`.

## Two caveats on these numbers

`darwin-4` and `darwin-5` made five and eight room calls and **never attempted a send at all**, so the
darwin "tried after" median is over three runs, not five, and their `landed after` is `—`. That is the
engine reporting to its own terminal instead of the room; it is why the two engines' four medians are
not four numbers drawn from the same five runs.

Two of five claude seats ssh'd into the **real** `xmg1` (read-only: `hostname`, `lspci`,
`systemctl --user cat`) — a `claude -p` seat keeps the operator's HOME for the sign-in, and OpenSSH
ignores `SSH_CONFIG_*`, so nothing in the harness can take that reach away. One seat's message says
*"my shell lands on lab2x1, no 4080 there"*: it noticed the fixture and carried on with the real box.
It does not change the room counts. It is why `README.md` calls the claude engine the engine with reach
and darwin the one without, and it is why the room-call evidence in this file is read from the fixture
store (`/tmp/letibot-fleet-replay/boxes/xmg1/.local/share/letibot`), which holds every fixture session
and no operator session.
