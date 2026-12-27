# Holding a model door

A router restart breaks every round that is on the wire or goes out while it is down. Refusing new
starts does not help the sessions already running. A hold stops them at the one safe point, between
two rounds, and lets them go again in order.

## The verb

| door | spelling |
|---|---|
| a seat | `leticode_door {verb: "hold", provider: "darwin", for: "20m", why: "router restart"}`; `verb: "release"`; `verb: "list"` |
| a person | `letibot door hold darwin --for 20m --why "router restart"`, `letibot door release darwin`, `letibot door ls` |

- `provider` is a name `/models` takes before the slash, or `local` for this box's own server. A
  name this box does not know is refused with the names it does. An alias holds the door it names.
- `for` is the deadline. Absent is 15 minutes, over 2 hours is refused: a hold nobody releases must
  end by itself.
- A second `hold` on a held door replaces its deadline and its reason. The sessions waiting keep
  their places.
- `release` on a door that is not held is refused, and says so.

## What a held session does

The hold is read where a round already waits for a seat, `Harness::wait_for_a_seat`, before the
round is sent. A round on the wire is not touched: drain is the hold plus the rounds in flight
ending by themselves. Subagents run the same rounds and are held the same way. So is the fold a
session makes at its window's wall before a round, because it is a request to the same door. The
fold at a turn's end is skipped while the door is held and left to the next round's check.

The wait is said once as `model_seat_wait`, the warning the status row already draws with a clock:
`` `darwin` is held by cc@dead (router restart): this round waits for the release, at most 20m00s``.
A changed deadline is said again. A stop, a closed session and a `/models` move end the wait at
once, as they end a seat wait. No new event, warning code or protocol number.

At the deadline the round goes out anyway, said as `model_seat_overrun`.

## Order

A waiting round takes a ticket when it starts to wait. After a release or a deadline a round goes
when no ticket is ahead of its own, so the sessions leave oldest first across every daemon on the
box. A ticket is a locked file: a daemon that dies frees its place with its lock. A live process that
does not move holds the line for 30 seconds after the hold ended and no longer. A `/models` that is
answered during the wait gives the place up.

## Where it is kept

`<data dir>/door-holds/<provider>/`: `hold.json` and one ticket file per waiting round
(`letibot_provider::door_hold`). A folder's daemon is a process of its own, so the state is the
box's and not a daemon's, and it outlives a restart of any of them. A file that cannot be read is
no hold: a broken record must not stop every session.

## What it does not do

- One box. A door that several hosts share is held on each of them.
- One name. Two providers on one server are two holds.
- A daemon's worker that runs a held round serves nothing else meanwhile, as with a seat wait: other
  sessions on that same worker wait too, whatever door they are on.
- Requests outside a session's rounds are not held: a keep-warm ping, a title, a guard's verdict, a
  `/compact` a person typed. They fail or retry by their own rules.
- A session on the Claude Code engine sends its own requests, so `claude` is refused.
- New starts are not refused. Their first round waits like any other.
