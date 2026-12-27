# KV release (client side)

When a session is done for good, letibot tells the self-hosted doors that served it to drop that
conversation's KV. Code: `crates/provider/src/release.rs` (the wire and the record),
`crates/harnessd/src/kv_release.rs` (when, and the worker).

## The wire

`DELETE <door base>/v1/sessions/<X-Session-Id>`: the id every request of the session carried, on the
door's own base URL (its `url` without `/chat/completions`). It is idempotent and answers 200 with
`{"seats","ram_entries","disk_records","lineage","cells","bytes_freed","backends",
"backends_failed","deferred"}`. A turn in flight is not cut: `deferred` is true and the server drops
the state when the turn ends; nothing polls for it. `backends_failed` counts the servers behind a
router that did not release (older builds); it is logged and not retried. Shared preamble records
stay.

A request with no id leaves state no release reaches, so every request of a session carries it:
turns full and delta, the shadow lineage, folds, chunk pieces, warm-ups and the cache probe. The side
calls carry their own ids (`<session>-guard`, `<daemon session>-suggest`, `letibot-judge`), which no
session's end releases; their state ages out.

A released session that is taken up again names a response id the server dropped. It answers 409
`resend_full` with the reason `unknown_id`, and the full body goes in the same turn.

A connection error or a 5xx is retried once. 404 and 405 mean a server without the route: ignored,
logged once per door.

## When

| moment | released |
|---|---|
| a child finished and its parent has the answer (`task_result`, or delivered as news) | yes |
| a package closed by a head or a seat (`leticode_stop`, `/close`) | yes |
| a landed package closed by the reaper | yes |
| a session archived, by hand or by the daemon's sweep | yes |
| the operator's own session closed | no, `--continue` reopens it |
| an idle close, and the archive the sweep makes of it | no, a message reopens it |
| park, restart, daemon stop, compaction, migration to another box | no |
| a model switch away from a door | no, that door is released when the session ends |

A child that was taken up again by then is not released; its next answer is its next end.

## Which doors

Each request to a self-hosted door writes the door into `<session logs>/held-doors.json`. An end
takes that record and sends one DELETE per server, so a second end with no turn between sends
nothing. A door that failed goes back into the record. Remote doors are never recorded or asked.

`release_on_end = false` in a `[provider.<name>]` entry turns it off for that door. The daemon's own
`--endpoint` server is no `[provider]` door and is not asked.

## Blocking

One worker thread per daemon sends, with a 5 s deadline per request. A door that failed is not asked
again for 60 s. A stopping daemon waits at most 3 s for what is queued.

Each answer is a `kv.release` metrics row (n = bytes freed, seats, disk records; `attrs.end` = why)
and a line in the daemon's log.

By hand: `letibot session release ID` asks every self-hosted door, recorded or not.
