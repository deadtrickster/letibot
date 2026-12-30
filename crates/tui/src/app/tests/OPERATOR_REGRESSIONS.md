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
rows; what changed is which rows it hands the fold. When the card's window would cut every changed
line, the head takes the preamble off the front first — the context before the first change, and
the hunk header after it if the change still does not reach the window — and hands over the rest.
Nothing else moves: the same line rendering, the same wrap, the same seam, and the same card
byte for byte whenever there was room.

Tests: `crates/tui/src/app/tests/diffpreamble.rs`

- `the_operators_note_shows_its_added_text_and_gives_its_rows_up_to_the_change` — the 12-29 card
  at 80 and 120 columns, split and unified: the added text is on the card, none of the paragraph
  is, and the hunk header still says which lines of the file the change is at.
- `the_folded_rows_are_the_whole_list_with_the_preamble_taken_off_the_front` — only the front
  moves: the rows the card keeps are the tail of the whole list, byte for byte.
- `a_card_with_room_is_the_card_it_was` — a diff that fits, and a diff whose change is already
  inside the window, are handed over unchanged.
- `a_multi_hunk_edit_folds_after_its_first_change_and_keeps_the_later_hunks` — a three-hunk code
  edit: the first hunk's preamble goes, the later hunks stay in the list, the seam is the row's
  own `+N diff rows · /t unfolds it`.
- `the_permission_card_shows_the_change_behind_a_wrapped_preamble` — the same rule at the twelve
  rows of a permission card, and alt-d still opens the whole diff with its preamble back.
