# Operator regressions — the room's rows on the glass

Filed by the operator on 2026-12-30 ~12:40, from his own pane (session
`letibot-artifacts`, pane `1:2.0`) on `main` at `da21b9338`. Every one of these
is a rendered-screen test in `crates/tui/src/app/tests/roomrows.rs`: the row the
head drew, asserted on the screen, not on a struct. All of them are RED on the
base and GREEN on this branch.

| what he saw | the test | broke in |
|---|---|---|
| an incoming DM folded into a run of background notices, invisible | `a_room_message_aimed_at_this_seat_is_never_folded_into_a_run` | `778a988b4` |
| no mark that the message came to *him* | `a_message_that_passes_this_seat_is_not_marked_as_coming_here` (the mark's boundary), the clause itself in the test above | `778a988b4` (the fold made the row moot; the head never said) |
| a folded run stamped with the first row's time | `a_folded_run_is_stamped_with_its_newest_row_and_its_members_keep_their_own` | `778a988b4` |
| an outgoing `room say` / `room read` drawn as raw JSON | `a_room_say_answer_is_drawn_as_the_message_and_not_as_json`, `a_room_read_answer_is_one_line_and_not_json` | `da21b9338`-and-earlier: `bridge_json_summary` was written for the bridge's `mcp__leticode__*` names only, and letibot's own `room` tool was never in its guard |

## The fold (`778a988b4`, "tui: fold a run of background notices into one line, letichat's way")

`note_word` counted any room line as a `"room"` note, so a DM landed inside the
run of reseat and monitor lines that surrounded it and the run drew as one line:
`session · 5 background updates · 1 reseat · 2 monitor · 2 room ▸`. The message
was in there and nothing on the screen said so.

Now a header that addresses the seat reading it — `to dm`, `to you`, `to @you` —
is not a note at all. It ends the run the way the person's own prompt ends it
and draws its own row; `to all`, `to @a,@b`, `, passing by` and the room's
digest still fold, because those are the room talking past the reader. The
predicate is `letibot_plugin::card::readers::room_addresses_you`, next to the
`room_head` it reads.

The row also says which way it came: `chat letibot@lab2x1 · #11871 in dm → you`.
That clause is the TUI's, added in `notice_card` and not in the readers, because
the readers' words are shared with the other heads and the head-api fence pins
them.

## The run's clock — what was actually wrong

Measured on the base, with each row given its own minute: the rows *inside* an
opened run keep their own stamps. The fold does not re-stamp them. What is
stamped with the run's first row is the run's **line** — the only row visible
while it is folded — and so a run that swallowed a monitor an hour after its
first reseat read as an hour stale, with no way to see the newer thing behind
it. `window.rs` now passes the newest row of the run to `background::line`. The
test asserts both halves: the line carries the newest time, and the opened
members keep their own.

## The click and the selection: package `tui-card-click-one`

The two remaining reports — "one click expands all the cards" and "the toggle
steals the text selection" — are worked in their own package,
`tui-card-click-one`, on `app/pointer.rs`, `app/keys/mouse.rs` and
`app/runclick.rs`. Nothing of that is in this branch.

What was measured here, and handed over:

- The background fold is not the culprit. `one_click_toggles_one_run_and_no_other`
  passes on the base: one run's line opens that run and its neighbour stays `▸`.
- The act that opens a great many things at once is `ConvAct::Run`
  (`app/pointer.rs::conversation_act`): any row of an *open tool run* flips
  every tool payload of that run at once (`runclick::flip_run_tools`).
  Narrowing it to the run's marker row collides head-on with
  `the_rows_of_an_open_run_show_the_hand` (`tests/markerclick.rs`), which asks
  for the hand over every row of an open run *because* a click there acts. That
  is the operator's call, not a test to rewrite.
- `release()` returns a click whenever the button has not moved since the press,
  which is why the press that ends a selection also threw the card under the
  pointer, and the second click of a double click folded back what the first
  opened.
