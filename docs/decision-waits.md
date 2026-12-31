# Decision waits - a row that waits on the operator's answer on a page

Status: built. The edge is `TodoNeed::Decision` (`crates/tokencore/src/store.rs`) and its wire
twin (`crates/sessionlog/src/event.rs`); the reader is `crates/tools/src/builtins/todo/decisions.rs`;
the sweep that reads it is `crates/harnessd/src/harness/nags.rs` and the bridge's own half is
`crates/bridge/src/seat.rs`; the row's wording is `need_words` in
`crates/tui/src/ui/panes/todos.rs`. The reading is tested in
`crates/tools/src/builtins/todo/tests/decisions.rs`, and the whole path - a GET from a fake
artifactd to a woken row - in `crates/harnessd/src/harness/tests/decisions.rs`.

What is NOT built: a push. The document is polled, at most once a minute per document per process
(§Why a poll). And no landing rule that uses these waits: a branch whose change is on a vetting
page waiting until its group is decided is a queue-gate decision the operator has not made (§The
queue rule is not here).

## Two halves of one thing

The operator's answer comes in two shapes, and a row waits on the one that matches the question.

`operator` is the IMMEDIATE one: a card in every head, one look, one tap, `ask_user_question`. It
is answered in seconds or it escalates.

`decision` is the THOROUGH one: the person studies the evidence beside the work - a before/after
page, a plan with options, a click-through recording - and writes an answer into the artifact's own
shared data document. Nothing calls back into letibot. The wait sweep reads the document, and the
key holding a value IS the ending, freed with the answer in the note and the row woken to start.

The split is the operator's, 2026-12-31: a card is for the decision that fits a glance; a page is
for the one that needs the artefact in front of them, and it survives every head being closed.

## The wait

```json
{"kind": "decision", "artifact": "cci-look-pages-plan", "doc": "answers", "key": "foldable"}
```

`doc` defaults to artifactd's `decisions`. Exactly one of `key`, `keys` (all of them must be
answered) and `group` (every key the document lists under it) says WHAT is waited for. `progress`
is what the last read said - "3 of 5 answered … - 2/5 still waiting" - written into the edge by the
sweep and shown on the row; it is never part of the wait, so restating a row without it keeps the
wait (`same_wait`), and a re-attach of a wait a row already carries is no change at all.

The first real use is `cci-look-pages-plan`, document `answers`, keys `order`, `grouping`, `links`,
`foldable`, `theme`, each `{choice, words, at}`. The second is the vetting page `ui-vetting`,
document `decisions`, one key per screen of a change.

## What counts as an answer belongs to the document

The wait names WHERE (`{artifact, doc, key}`) and never WHAT COUNTS. The document says that itself,
in `answered_when`: a field name, a list of them, or `"any"`.

```json
{"schema": "cci-look-pages/1", "answered_when": ["choice", "words"],
 "answers": {"foldable": {"choice": "", "words": "only where a page is long", "at": "…"}}}
```

With nothing declared the answer is a verdict-shaped field - `verdict`, then `choice`, then
`answer` - which is what every page in the tree writes today. So:

- `ui-vetting` keeps its rule with no change and no declaration: **words without a verdict are a
  note, not an answer**. A question page that means a free answer to decide declares
  `["choice", "words"]`; a page that keeps its answer in a field nobody has heard of declares
  `"any"`.
- A declaration NARROWS as well as widens: a page that says `"verdict"` is not answered by a
  `choice`, whatever letibot's fallback would have read.
- A stamp is never an answer. An entry that says only WHEN it was written decided nothing.

The rule lives in the artifact because the artifact is what knows its own questions. letibot holds
the fallback, and holds no page's vocabulary: a page invented next month declares itself and reads
through this reader with no change here. `ui-vetting`'s semantics are unchanged, which is the
condition the widening came with.

## Four rules, and the failure policy

The document and the page's own JavaScript agree on these and nothing else spells them:

- **The newest `at` wins.** A key's answer is the newest of its own entry, its parent paths
  (`a/b/c` inherits `a/b`, then `a`) and its group's key (`group:<id>`). One click on a group
  heading or a whole change covers its screens; a later click on one screen overrides that screen.
  Equal stamps go to the more specific key; a key with no stamp is older than any key with one.
- **A group is its members**: `groups[<id>]`, or - when the document says it IS that group - its
  `order`, or its keys under the group's prefix. A group nothing lists has NO members, and no
  members is not the same as every member answered.
- **A refusal is only ordering.** `rejected|changes|no|fix` put a refusal FIRST in the line a row
  shows while it waits; they never filter an answer out. A page's vocabulary is the page's.
- **Nothing read is nothing answered.** An unreachable server, a box with no artifactd address, a
  document nobody has written, a key nobody has answered: the wait stands. `Err` is cached like `Ok`
  so a missing server is one config read per window, and the row says which of these it is.

## Why a poll

Nothing reports an answer the way a job reports its ending, so the document is the only fact and the
clock has to come back to it: `DECISION_POLL` is 60 s, the sweep already runs on every idle pass
and every turn end, and the read is bounded twice over - by the cache in the reader (one read per
document per window, shared between every session of the process) and by `Artifactd::shared()`
(one reader per process). A wait on a person's hour is not a wait that needs a millisecond, and a
read that could not be bounded would be a read on every turn of every session.

There is a route to a push, and it is thin: artifactd's change feed already carries a data-document
write as a `data` event - `{id, doc, rev, by, at}` - on `ik/data-write-rules`
(`internal/server/data.go:289`). The event names the change and not its content, so the read stays
exactly as it is and only the clock goes away: a daemon that holds the stream clears the wait at the
write instead of within the window. It needs a long-lived subscription per daemon, which the tree's
one blocking HTTP client (`letibot-http`) cannot hold, so the poll is the honest first shape.

## The box has to know where artifactd is

`LETIBOT_ARTIFACTD_URL`, then `ARTIFACTD_SERVER`, then `ARTIFACTD_URL`, then `public_url` in
`~/.config/artifactd/config.json`, then `http://127.0.0.1<port of addr>`. Plain HTTP only: an
`https://` address is refused with the LAN address in the sentence, because the client speaks plain
HTTP and the same documents answer on the LAN. The token comes from
`LETIBOT_ARTIFACTD_TOKEN`, `ARTIFACTD_TOKEN`, then `read_token`, then `token` - and is never in a
row, a notice or a log: `Artifactd::words()` is the address alone.

A box that names no server is not an error: every decision wait there simply stands, and its row
says the box has no artifactd address. (lab2x1 as of 2026-12-31 has a token and no address, so a
decision wait there needs `public_url` or the environment.)

## The queue rule is not here

The use the operator asked for is a landing rule: a branch whose change is published as a vetting
page does not land until its group is decided. That is the merge gate's policy, not a wait kind's,
and it is the operator's to decide - a gate that reads a page would refuse a landing for a page
nobody had opened. So nothing here touches `scripts/gate-at.sh` or an `AGENTS.md` merge gate. The
edge is the mechanism; a package that wants to hold its own landing until the operator decides can
put the wait on its own row, which is what the first real use does.
