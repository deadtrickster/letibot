# Operator regressions — the TUI cards an operator report filed

One section per report: what the operator saw, what the card does now, and the tests that pin it.
A section stays when a later change moves the tests; it says where they live now.

Appending is the expected edit: another package may add a section for its own report in its own
branch, so keep the existing sections and add yours below the last one.

## 2026-12-29 — a folded diff card spent its rows on the preamble

The report: an `edit` card for a note drew the hunk header, three context lines and a blank `+`,
then `… +5 diff rows · /t unfolds it` — the text the person came for was under the cut. One
unchanged paragraph of six hundred characters had wrapped to four rows and spent the row budget
of an eight-row card on itself.

`b1b11da09` answered that by redrawing the card — unchanged lines cut to one row with an
ellipsis, changed lines wrapped to three, a seam that named the counts. The operator's answer to
that (12-30): "I wanted old cards but with less preamble if space is limited, not an entirely new
design where things became just unreadable." So `b1b11da09` is reverted and the fold keeps the old
rows; what changed is which rows it hands the fold. When the fold cuts the change short, the head
takes the leading context off the front — every row of it in the window is a row of change pushed
out of it — and the hunk header with it only on a card with a row or two left for its diff.
Nothing else moves: the same line rendering, the same wrap, the same seam, and the same card byte
for byte when it does not fold, when the change opens the excerpt, when the window already holds
the diff's last changed row, or when the measurement of the preamble does not line up.
Nor does the trim ever leave a hunk header as the last row inside the window: a header with nothing
under it heads nothing on screen, and the rows it belongs to are behind the fold anyway, so one row
of context goes back and the header goes down with them (the lead's `code-80x30`,
2026-02). Because the seam is the row's own words, it counts the rows of the list the card was
handed, so the preamble is not in its `+N`; on this note the eight rows then hold the whole edit
and the row stops saying `+N`
at all, with `/t` still bringing the context back.

Tests: `crates/tui/src/app/tests/diffpreamble.rs`

- `the_operators_note_shows_its_added_text_and_gives_its_rows_up_to_the_change` — the 12-29 card
  at 80 and 120 columns, split and unified: the added text is on the card, none of the paragraph
  is, and the hunk header still says which lines of the file the change is at.
- `the_folded_rows_are_the_whole_list_with_its_preamble_taken_off` — only the front moves: the
  hunk header is the row it was and what follows it is the tail of the whole list, byte for byte.
- `a_card_with_room_is_the_card_it_was` — a diff that fits the window is handed over unchanged.
- `a_change_that_opens_the_excerpt_keeps_its_card` — a long diff with nothing in front of its
  first change has no preamble to take off, and folds exactly as it did.
- `a_card_that_holds_its_last_change_keeps_its_context` — a card that folds but already holds the
  diff's last changed row keeps its context. The preamble buys rows for the change; a change that
  is all on the card needs no more of them, and the context is what says where the change happened.
- `a_multi_hunk_edit_opens_on_its_first_change_and_keeps_the_later_hunks` — a three-hunk code
  edit: the first hunk's context goes, the later hunks stay in the list, the seam is the row's own
  `+N diff rows · /t unfolds it`.
- `a_folded_card_never_ends_on_a_hunk_header_with_nothing_under_it` — three hunks of short lines
  where the cut lands on the second hunk's header, at 80 and 120 columns in both views: the last
  row inside the window is not a bare header, the first change is still inside it, and on the drawn
  card no hunk header sits immediately above the fold's own row.
- `a_card_with_two_rows_for_its_diff_gives_up_the_hunk_header_too` — the second stage of the rule,
  on a card too short for the header's row to be worth it.
- `the_permission_card_shows_the_change_behind_a_wrapped_preamble` — the same rule at the twelve
  rows of a permission card, and alt-d still opens the whole diff with its preamble back.
- `write_the_diff_card_frames` (ignored) — the frames of these scenes as ANSI, for the vetting page.
