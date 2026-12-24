# The TUI reflow gate

Every surface the head draws, at every window the operator can hand it, with automated
overlap/overflow/clip checks over the result and contact sheets a person looks at. It is the TUI's
twin of the LibreChat reflow gate: same shape — render, check, look — because a terminal has the
same failure modes (a line past the edge, a wide character cut in half by a wrap, a card whose
answer field is below the fold, a status line that pushes the composer off the bottom) and, until
`crates/tui/src/app/tests/reflow.rs`, none of it was checked at all.

## Running it

```sh
# The checks. One test over the whole table: every defect at once, not the first one.
cargo test -p letibot-tui reflow

# The frames on disk: <surface>/<WxH>.ansi, .txt (what the reader sees), .html.
TUI_REFLOW_SHOTS=~/parity-shots/tui-reflow cargo test -p letibot-tui write_the_frames

# The PNGs and the contact sheets, from the HTML, by headless Chrome.
scripts/tui-reflow-png.sh ~/parity-shots/tui-reflow
```

`write_the_frames` draws the frames and returns without writing when `TUI_REFLOW_SHOTS` is unset, so
a plain `cargo test` costs nothing extra. The PNG step needs a browser and nothing else: the ANSI →
HTML conversion is in the crate (`app/tests/reflow_shot.rs`), in the same place that wrote the
escapes, and each page declares its own pixel size in
`<meta name="letibot-shot" content="WxH">` so the script never guesses the font metrics. `$CHROME`
points at the binary when the usual names are not on `PATH`.

## The windows

`SIZES` is `(80,24) (100,30) (120,40) (160,48) (200,60) (60,20) (120,12)`: five widths the head is
read at day to day, then the two that break renderers. Sixty columns is where the gutter is given
up and every wrap is at its worst; 120×12 is where the fit ladder gives up rows in order — the hint
bar, the notice, the composer's own rows, the box, the card's content — and the order is what is
being checked.

## What each frame owes the reader

| Check | The defect it catches |
|---|---|
| no row wider than the terminal | a line past the right edge, or a wide character counted as one column and landed off the screen |
| no orphaned combining mark, variation selector or ZWJ at either end of a row | a grapheme split by a wrap: a family emoji drawn as two people and a stray join |
| no row carrying a box's `╭` and its `╰` | one box drawn over another |
| the frame's tail is the hint bar or the composer's own row | anything drawn under the composer, which is the row that fell off the bottom |
| the answer field — the card's box, or the composer for a secret ask | the keys and the place to type them given up separately |
| every `visible` needle, from the width and height where it is owed | a word that is simply not there at some size |
| every `whole_or_ellipsis` needle, followed across rows | a word sawn off at the edge with nothing to say the rest exists |
| no hit rect outside the terminal, no two sibling hit rects in the same cells | a click decided by draw order rather than by what the reader sees |

`visible` and `whole_or_ellipsis` share one walker (`trace`): a needle is followed across the row
ends it has to cross, where a wrap eats the space it broke on and the continuation carries whatever
prefix the row has — a composer's `│ ` border, a payload's six-space indent. A needle that stops
matching *inside* a row is a different string that happens to start the same way, so the next
candidate is tried; only a stop at a row's end is a cut, and a cut is honest when an ellipsis sits
there or the row under it is the seam that counts what is out of view (`… 3 lines · pgup scrolls`).

A needle that legitimately scrolls away is not dropped for the sizes where it is not owed: it says
where it is owed, with `vis_from(text, w, h)`. The status line's transients are given up in order as
the row narrows, and a row the vertical scroll carries off a 12-row screen is a vertical fact.

## Adding a surface

Add a row to `cases()` in `crates/tui/src/app/tests/reflow.rs`: a name (the sheet's directory), a
builder that puts the head in the state, and the `Expect` the frame owes. A surface that is not in
that table is a surface nobody checks at eighty columns. The builders go through the same
`frame()` the gate and the sheets use, with `cfg.color = true`, so the picture a person looks at is
the picture the checks ran over.

## What it found on its first run

**The chrome budget cut the composer off the bottom.** `compose_screen` drained the chrome to `h`
when it overflowed, but the frame is header + body + chrome, so it was `h + 1` or `h + 2` rows and
the final `truncate(h)` cut the tail: the composer's bottom edge and the hint bar at one size, the
whole composer at another (three cards open on a 12-row screen left the last row as `+2 more waiting
behind this card` with nowhere to type). The header is now decided before the fit ladder and before
the backstop, and both budget the rows below it — the ladder is told `h - header` because its stop is
strict and leaves one row for the transcript, which is the row the body keeps; the backstop drains to
one fewer. Pinned by
`a_card_that_fills_the_terminal_still_leaves_the_composer_on_the_frame`.

**The answer field's box was given up before the card's rows.** The ladder's give-up order puts the
box ahead of the card's content, which is right for a decision card — its answer field is inside the
card — and backwards for the three asks whose answer is typed into the composer: a password, a
provider key, and the line a program asked for on its stdin. Their field's own text is dots or
nothing until it is typed, so at 120×12 the frame was a blank row with no edges and no hint bar.
`App::is_answer_field` names that state and the frame now buys the box back with two rows of the
card, which has a seam to say what it lost. Pinned by the `card-secret` surface's
`Answer::Composer` check.

**A wrapped card row lost its indent.** Every indented block of the cards — the ask's `for:` and
`on:`, the choice ladder, a rung's label, the grant sentence, the deadline clause — was built as
`wrap(&format!("  {text}"), w)`, which indents the first row only. The tail of a wrapped sentence
landed flush-left, where the card's next field starts: at sixty columns a `sudo` card read

```text
  for: the daemon's restart, which needs the box's
password
```

which is a field called `password`, not the end of the one above it. `cards::wrap_hung` wraps a
block at the width its own indent leaves and puts that indent on every row it produces; the card
builders and the pane listing go through it now. Pinned in `ui/cards/mod.rs`.

One case is left as it was: the rows rano builds for the card — the detail, the `no oracle was
consulted` sentence, a settled decision's two reasons — are wrapped inside rano, which indents the
first row the same way. The fix there is rano's `agent::text::wrap` gaining a hanging indent; a head
cannot recover the indent from rows it is handed already broken, and re-merging flush-left rows into
the row above them would eat the card's real fields, which are flush-left too.

Two things the gate looked at and did not call defects, recorded so the next reader does not re-litigate them:

- **A job's slug is not drawn.** `JobEntry::slug` is on the wire and rano's `JobRow` has no field for
  it — the note in `ui/panes/jobs.rs` says so — so the pane prints the id and the command. The jobs
  surface needles the command, not the slug.
- **The secret card prints two keys rows** — `enter sends it · esc refuses · expires in 2 min` from
  the card's own lines and `enter sends it · esc or ctrl-c refuses` from the head's. It costs a row
  and the first omits ctrl-c, but `app/tests/asks.rs` pins both rows and their survival at 44
  columns, so merging them is a change to that card's contract and not this gate's call.
