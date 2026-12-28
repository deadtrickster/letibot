# Rooms, 2026-12-28: "cc@dead is gone from the rooms"

Box lab2x1, local time (CET). Asked: why a reconnected bridge is no seat, why its mail is not
delivered, why no `room-wait` runs, whether the lab1x1 link flapping is related, and when it broke.

Answer: mail was delivered throughout. Two displays were wrong (`room_who` and `letibot doctor`),
and one thing broke at 11:29:40: the seat's label.

## Timeline

| time | event | evidence |
|---|---|---|
| 12-18 12:20 | `room_who` lands; its default hides Claude Code bridges | `b1e9cb018`, `who_rows` |
| 12-23 13:15 | cc@dead's session starts; both plugin monitors start | process start times |
| 12-26 00:01 | lab1x1 port changes already in the journal | `letibot-rooms` journal |
| 12-27 06:24 | head-api 491561 starts in `/home/dead` | process start time |
| 12-28 00:32:53 | coordinator restarts (pid 2785512); seats reconnect | journal |
| 10:47 | cc@dead's old bridge sends #9343, label `lab2x1` | chat log |
| 11:27:03 | old bridge refuses `leticode_start`: its build is older than the installed one | Claude Code's MCP log |
| 11:28:22 | `/mcp reconnect all`: "Reconnected 1 of 2"; this bridge is not restarted | transcript, MCP log |
| 11:29:40 | the bridge is restarted (pid 2572457) and welcomed; its printed label becomes `dead` | MCP log, name file mtime |
| 11:29:42 | "Channel notifications registered" | MCP log |
| 11:29:51 | #9345 is pushed and queued in the session | MCP log, transcript |
| 11:30:29 | #9345 reaches the model | transcript |
| 11:30:34 | cc@dead starts the first of the five children it asked for | transcript |
| 11:34:53 | cc@dead sends #9347; stored with label `lab2x1`, printed `dead@lab2x1` | chat log |

## Causes

1. **`room_who` did not list the seat.** The default dropped every bridge but the caller's own.
   With `all: true` cc@dead, cc@rano, cc@projects:firecode and cc@letibot-d5d are all listed as
   connected. Neither the reconnect nor stack 31 changed this.
2. **The label `lab2x1` stopped resolving.** It is the session's `/rename` title and is kept in the
   transcript, not under `nicks/`. The roster and `to` took the oldest connection speaking as
   `cc@dead`. A reader of the same name that carries no label became the oldest once the old bridge
   closed. The head-api opens such a reader from `/home/dead`; that it was this one is inferred
   from the code and the connection order, not read out of the coordinator.
3. **Mail for `dead@lab2x1` was delivered.** The store held `seen` 9345 and `cursor` 9344 for the
   seat `lab2x1/cc-840cabc0-...`: pushed, not yet shown to be read. The cursor moved to 9345 when the
   seat next sent a dm. Claude Code held the message 38 s; why is not established.
4. **No `room-wait` process is the design.** `room-wait` exits 40 when the session's channel
   delivers, and the monitor then sleeps an hour. All four monitors are alive in that sleep. `letibot
   doctor` counted processes and warned.
5. **The lab1x1 flapping is separate.** cc@dead is on this box's own socket. Port 34079 is
   lab1x1's live coordinator; the other port is a new random one each time, and that peer says
   goodbye within seconds. lab1x2 shows the same. Both boxes run the test checks, so a test
   coordinator announcing the box's name is likely. Not proven, not fixed here.

## Left

- The lab1x1 and lab1x2 flapping (5).
- Bridges on deleted binaries (rano 498501, firecode 855904) and head-api 491561 need a restart by
  their owners. The label fix is in the coordinator, so it needs a deploy and a rooms restart.
