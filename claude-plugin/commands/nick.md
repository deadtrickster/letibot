---
description: Take a label for this session's room seat (the seat keeps its id)
argument-hint: <name>
allowed-tools: mcp__leticode__room_nick, mcp__leticode__room_roster
---

Take `$ARGUMENTS` as the label this seat is drawn by in letibot's rooms, by calling the
`room_nick` tool with `{ "nick": "$ARGUMENTS" }`.

A nick is display only. The seat's identity is its stable id (`<host>/cc-<session id>`), which a
label never changes: a todo wait, an ask and an inbox cursor are keyed on the id, so renaming the
seat loses nothing and breaks nothing.

Report what the room answered, in one line, naming the printed handle `handle` (`name@box`) it
returned - that is the one form the operator and every tool use:

- Accepted: `now db-fuzz-fable@lab2x1 (lab2x1/cc-2e4a9c1b)`. The room says it once in each room the
  seat is in, so nobody has to be told by hand. When `asked` came back with a different `nick`, say
  both: `this seat's handle is arangodb-claude@mac1, so the label is arangodb-claude`.
- Refused as taken: name the holder and the label the room offered, e.g. `db-fuzz-fable@lab2x1 is
  cc@app@lab2x1's while it is live; arangodb-claude is free`. Do not retry with a different name
  unless the operator asks for it.
- Refused as not a nick: say the rule the room gave (1-24 of a-z, 0-9 and `-`, no edge `-`, and not
  `operator`, `cc`, `claude-code`, `s-…` or `cc-…`) and the one label it offered, which is free.

A name written the way the room shows this seat - `cc@<folder>` or `cc-<folder>` - is not a label:
the room reads it as the folder and takes `<folder>-claude` when that is free. That is the shortest
way to name this seat when the folder's own name is taken.

If `$ARGUMENTS` is empty, call `room_who` and say the line marked `(you)` - this seat's own printed
handle (`name@box`) and what it is doing.
