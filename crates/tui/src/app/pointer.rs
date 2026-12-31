//! The pointer: what it is over, and what it drags across. Mouse reporting is on, so the terminal
//! leaves selection to the head: a press, drag and release select and copy the cells (OSC 52, which
//! works over ssh), and motion with no button held lights what a click there would act on.

use super::*;

/// What the pointer is over, as cells of the last frame: every row of the clickable block (an edit
/// card's rows, a pane entry's lines), each with the columns to mark - `None` for the row's own
/// text, first visible cell to last. The whole block lights, not just the cell pointed at.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Hovered {
    pub(crate) rows: Vec<(usize, Option<(usize, usize)>)>,
}

impl Hovered {
    pub(crate) fn one(y: usize, cols: Option<(usize, usize)>) -> Hovered {
        Hovered {
            rows: vec![(y, cols)],
        }
    }
}

/// The left button's run, from the press to now.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Drag {
    pub(crate) from: Option<(u16, u16)>,
    pub(crate) to: Option<(u16, u16)>,
}

/// How long after one click a second at the same cell is part of the same gesture, in ms.
pub(crate) const MULTI_CLICK_MS: u64 = 400;

/// Consecutive clicks at one cell: the second selects a word, the third a line, and neither is a
/// click on the row under the pointer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ClickRun {
    pub(crate) at: (u16, u16),
    pub(crate) ms: u64,
    pub(crate) count: u32,
}

/// One piece of a frame row: an escape sequence, or one visible character and its width.
pub(crate) enum Piece<'a> {
    Escape(&'a str),
    Cell(char, usize),
}

pub(crate) fn pieces(row: &str) -> Vec<Piece<'_>> {
    let mut out = Vec::new();
    let mut i = 0;
    let b = row.as_bytes();
    while i < row.len() {
        if b[i] == 0x1b {
            let start = i;
            i += 1;
            match b.get(i) {
                Some(b'[') => {
                    i += 1;
                    while i < row.len() && !(0x40..=0x7e).contains(&b[i]) {
                        i += 1;
                    }
                    i = (i + 1).min(row.len());
                }
                Some(b']') => {
                    i += 1;
                    while i < row.len() {
                        if b[i] == 0x07 {
                            i += 1;
                            break;
                        }
                        if b[i] == 0x1b && b.get(i + 1) == Some(&b'\\') {
                            i += 2;
                            break;
                        }
                        i += 1;
                    }
                }
                _ => i = (i + 1).min(row.len()),
            }
            out.push(Piece::Escape(&row[start..i]));
            continue;
        }
        let ch = row[i..].chars().next().expect("in bounds");
        let w = crate::ui::render::visible_width(&ch.to_string());
        out.push(Piece::Cell(ch, w));
        i += ch.len_utf8();
    }
    out
}

/// Cells `x0..x1` of a frame row, restyled with `on` … `off` - escape-aware, and re-applied
/// after every style change inside the run, because a row resets its style between its spans and
/// a reset would otherwise end the mark halfway along.
pub(crate) fn restyle(row: &str, x0: usize, x1: usize, on: &str, off: &str) -> String {
    let mut out = String::with_capacity(row.len() + 16);
    let mut col = 0usize;
    let mut inside = false;
    for p in pieces(row) {
        match p {
            Piece::Escape(e) => {
                out.push_str(e);
                if inside && e.ends_with('m') && e.starts_with("\x1b[") {
                    out.push_str(on);
                }
            }
            Piece::Cell(c, w) => {
                if inside && col >= x1 {
                    out.push_str(off);
                    inside = false;
                }
                if !inside && col >= x0 && col < x1 {
                    out.push_str(on);
                    inside = true;
                }
                out.push(c);
                col += w;
            }
        }
    }
    if inside {
        out.push_str(off);
    }
    out
}

/// Cells `x0..x1` of a frame row, lit up: faint text goes to normal intensity and nothing turns
/// bold, so a hover is a subtle lift and the hand pointer says the rest. Re-applied after every
/// style change inside the run, and the row's own style is put back exactly where the run ends.
pub(crate) fn brighten(row: &str, x0: usize, x1: usize) -> String {
    const ON: &str = "\x1b[22m";
    let mut out = String::with_capacity(row.len() + 24);
    let mut seen = String::new();
    let mut col = 0usize;
    let mut inside = false;
    let close = |out: &mut String, seen: &str| {
        out.push_str("\x1b[0m");
        out.push_str(seen);
    };
    for p in pieces(row) {
        match p {
            Piece::Escape(e) => {
                out.push_str(e);
                if e.starts_with("\x1b[") && e.ends_with('m') {
                    if e == "\x1b[0m" || e == "\x1b[m" {
                        seen.clear();
                    } else {
                        seen.push_str(e);
                    }
                    if inside {
                        out.push_str(ON);
                    }
                }
            }
            Piece::Cell(c, w) => {
                if inside && col >= x1 {
                    close(&mut out, &seen);
                    inside = false;
                }
                if !inside && col >= x0 && col < x1 {
                    out.push_str(ON);
                    inside = true;
                }
                out.push(c);
                col += w;
            }
        }
    }
    if inside {
        close(&mut out, &seen);
    }
    out
}

/// The placeholder a kitty terminal's graphics protocol fills with a slice of a picture
/// (`rano::term::graphics`'s rows), which no copy may carry: a picture is `[image N]` instead.
const PLACEHOLDER: char = '\u{10EEEE}';

/// The first and one-past-last visible, non-blank cells of a row - `None` for a blank one.
pub(crate) fn text_span(cs: &[char]) -> Option<(usize, usize)> {
    let blank = |c: &char| matches!(*c, ' ' | '\0');
    let a = cs.iter().position(|c| !blank(c))?;
    let b = cs.iter().rposition(|c| !blank(c))? + 1;
    Some((a, b))
}

/// Which cells of a row are the row's content - what a selection can take, as `(first, one past
/// last)`, or `None` for a row that is all frame. Frame is not selectable rather than copied and
/// stripped, so what a selection highlights is exactly what it copies.
fn content_span(cs: &[char], gutter: usize) -> Option<(usize, usize)> {
    let blank = |c: char| c == ' ' || c == '\0';
    let Some(a) = cs.iter().position(|c| !blank(*c)) else {
        // A blank row inside a selection is a blank line of it.
        return Some((gutter.min(cs.len()), gutter.min(cs.len())));
    };
    let first = cs[a];
    if matches!(first, '┌' | '└' | '╭' | '╰') {
        return None;
    }
    let start = if matches!(first, '│' | '▌' | '┃') {
        let after = a + 1;
        if cs.get(after) == Some(&' ') {
            after + 1
        } else {
            after
        }
    } else {
        gutter.min(a)
    };
    let r = cs.iter().rposition(|c| !blank(*c)).unwrap_or(a);
    let end = if r > start && matches!(cs[r], '│' | '┃') {
        cs[..r]
            .iter()
            .rposition(|c| !blank(*c))
            .map_or(start, |e| (e + 1).max(start))
    } else {
        r + 1
    };
    Some((start, end.max(start)))
}

/// The word under column `x` of a row, as `(first, one past last)` inside `s..e` - the run of
/// non-blank cells around `x`. `None` when the cell is blank or outside the row's content.
fn word_span(cs: &[char], x: usize, s: usize, e: usize) -> Option<(usize, usize)> {
    if s >= e {
        return None;
    }
    let x = x.clamp(s, e - 1);
    let is_word = |c: char| !c.is_whitespace() && c != '\0';
    if !cs.get(x).copied().is_some_and(is_word) {
        return None;
    }
    let mut a = x;
    while a > s && cs.get(a - 1).copied().is_some_and(is_word) {
        a -= 1;
    }
    let mut b = x + 1;
    while b < e && cs.get(b).copied().is_some_and(is_word) {
        b += 1;
    }
    Some((a, b))
}

/// The id a picture's placeholder cells name: rano sets it as the row's own foreground colour
/// (`38;2;r;g;b`), the one thing that tells two pictures stacked with no row between them apart.
/// `None` when the row carries no colour, and then a run of placeholder rows counts as one picture.
fn picture_id(row: &str) -> Option<u32> {
    let at = row.find("38;2;")?;
    let mut field = row[at + 5..].split(|c: char| !c.is_ascii_digit());
    let r: u32 = field.next()?.parse().ok()?;
    let g: u32 = field.next()?.parse().ok()?;
    let b: u32 = field.next()?.parse().ok()?;
    Some((r << 16) | (g << 8) | b)
}

/// What a click on a conversation row acts on, below a run marker's clause: the one table a click and
/// the hover both read, so the lit unit is the unit a click acts on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ConvAct {
    /// An edit or write card's stop: opens its change.
    File(usize),
    /// A tool card's header in the open run: flips that card's own fold.
    Card(String),
    /// A settled row with a payload window to open or close.
    Row(String),
}

impl App {
    /// What a click at `(x, y)` would act on, as cells to mark - `None` where a click does
    /// nothing. The same answers the click itself uses: a key hint, then the last frame's hit map.
    fn clickable_at(&self, x: u16, y: u16) -> Option<Hovered> {
        if let Some(k) = self.key_hint_at(x, y) {
            return Some(Hovered::one(k.y, Some((k.x, k.x + k.w))));
        }
        // A background run's line lights whole, every row of it one: a click anywhere on it opens
        // or folds the run (`app::background`).
        if self.background_at(y).is_some() {
            return Some(Hovered::one(usize::from(y), None));
        }
        let hit = self.hit_at(x, y)?;
        let row = usize::from(y);
        match hit.target {
            // A label on either edge is a button, hovered over exactly the span the frame drew.
            Target::CountLabel(_)
            | Target::GitField
            | Target::HeaderRepo
            | Target::QueueStandings
            | Target::QueueStuck
            | Target::ModelWhen(_)
            | Target::Written
            | Target::WaitingMonitor => Some(Hovered::one(
                row,
                Some((hit.rect.x, hit.rect.x + hit.rect.w)),
            )),
            // A link lights exactly the cells it covers, like the labels above and for the
            // same reason: the rectangle was read off the row the link was drawn on, so the hand
            // appears over the words and nowhere else.
            Target::Link => Some(Hovered::one(
                row,
                Some((hit.rect.x, hit.rect.x + hit.rect.w)),
            )),
            // An edit or a write in the conversation opens its change - every row of it, the whole
            // card; anything else in the conversation is text, selected and not clicked. A marker's
            // clause lights alone and opens its own kind - every row of it, since a note wraps.
            Target::Conversation if self.marker_at(x, y).is_some() => {
                let m = self.marker_at(x, y)?.clone();
                let rows = self
                    .marker_rows
                    .iter()
                    .filter(|o| o.run == m.run && o.show == m.show)
                    .filter_map(|o| self.marker_screen(o))
                    .map(|(row, from, to)| (row, Some((from, to))))
                    .collect();
                Some(Hovered { rows })
            }
            Target::Conversation => {
                let act = self.conversation_act(hit, y)?;
                let (top, h) = (hit.rect.y, hit.rect.h);
                let rows = (top..top + h)
                    .filter(|r| {
                        u16::try_from(*r).is_ok_and(|r| {
                            self.conversation_act(hit, r)
                                .is_some_and(|a| self.same_act(&a, &act))
                        })
                    })
                    .map(|r| (r, None))
                    .collect();
                Some(Hovered { rows })
            }
            // A finished child's line lights alone - one row, one child. Unlike a notice,
            // whose rows all open the same popup, each of these rows is a different session, so
            // lighting the block would say that two children are one door.
            Target::TaskAgent => Some(Hovered::one(row, None)),
            // A live call's card lights whole, every row it was drawn in - one card is one door,
            // like a notice. Keyed by the CALL rather than a card index, so one card's rows are the
            // rows that name one call.
            Target::RoomChan | Target::SideRow | Target::SideBorder | Target::EditorBorder => Some(
                Hovered::one(row, Some((hit.rect.x, hit.rect.x + hit.rect.w))),
            ),
            Target::LiveCall => {
                let k = hit.stop_at(row)?;
                let id = self.call_rows.get(k)?.1.clone();
                // The hand promises the click acts. A card whose click only says a sentence
                // (see `App::open_call`) keeps no hand.
                if !self.live_call_acts(&id) {
                    return None;
                }
                Some(Hovered {
                    rows: self
                        .call_rows
                        .iter()
                        .filter(|(_, i)| *i == id)
                        .map(|(rr, _)| (*rr, None))
                        .collect(),
                })
            }
            // A notice and a note card are one hit a row, and every row of one opens it: the
            // block is every row recorded for the same one. A picture's rows are the same: the
            // hover lights the whole box, and a click anywhere on it opens the picture. A call's clause
            // is one row by construction - the same list the click reads.
            Target::Notice
            | Target::NoteCard
            | Target::Picture
            | Target::Document
            | Target::Mermaid
            | Target::Proposal
            | Target::Media
            | Target::CallArgs => {
                let k = hit.stop_at(row)?;
                let of = match hit.target {
                    Target::Notice => &self.notice_rows,
                    Target::NoteCard => &self.card_rows,
                    Target::Document => &self.document_rows,
                    Target::Mermaid => &self.mermaid_rows,
                    Target::Proposal => &self.proposal_rows,
                    Target::Media => &self.media_rows,
                    Target::CallArgs => &self.brief_rows,
                    _ => &self.picture_rows,
                };
                Some(Hovered {
                    rows: of
                        .iter()
                        .filter(|(_, kk)| *kk == k)
                        .map(|(y, _)| (*y, None))
                        .collect(),
                })
            }
            _ => self.stop_block(hit, row).map(|(_, rows)| Hovered {
                rows: rows.into_iter().map(|r| (r, None)).collect(),
            }),
        }
    }

    /// What a click on terminal row `y` of the conversation acts on, in the click's own order.
    pub(crate) fn conversation_act(&self, hit: &Hit, y: u16) -> Option<ConvAct> {
        // The row's OWN line, never the nearest card above it: a card's rows are a stop each, so a
        // row without one is not a file card - and two cards packed together with no blank between
        // them were one block, where a click on the lower opened the upper's diff.
        if let Some(k) = hit.stop_at(usize::from(y)) {
            return Some(ConvAct::File(k));
        }
        // Inside the open run a tool card is one door at every row it was drawn in - header, the
        // payload line a folded card shows, and the seam that says `/t unfolds it`, which a phone
        // cannot press (the 2026-12-31 report: a tap on one card of the list did nothing). Its body
        // is still selectable: a drag and a double or triple click are answered before this act
        // (`App::release`), and the thinking was already the reader's text (`ctrl-r` opens it).
        if self.run_row_at(y) {
            if self.thought_row_at(y) || self.blank_row(usize::from(y)) {
                return None;
            }
            return self.run_card_at(y).map(ConvAct::Card);
        }
        self.row_window_at(y).map(ConvAct::Row)
    }

    /// Is the row drawn at terminal row `y` the model's thinking - a `Reasoning` row, its header
    /// and its body alike? Asked of the last frame's spans, as the act above it is.
    fn thought_row_at(&self, y: u16) -> bool {
        self.item_row_at(y).is_some_and(|r| {
            matches!(
                self.items.get(r).and_then(|it| it.item.as_ref()),
                Some(letibot_transcript::TranscriptItem::Reasoning { .. })
            )
        })
    }

    /// Whether two acts are one door: two stops of one file open the same change.
    fn same_act(&self, a: &ConvAct, b: &ConvAct) -> bool {
        match (a, b) {
            (ConvAct::File(i), ConvAct::File(j)) => {
                let place = |k: &usize| self.file_rows.get(*k).map(|(_, f)| f);
                place(i).is_some() && place(i) == place(j)
            }
            _ => a == b,
        }
    }

    /// Whether a row of the last frame has nothing on it.
    fn blank_row(&self, y: usize) -> bool {
        self.hint_rows.get(y).is_none_or(|r| {
            keyhints::cells(r.text())
                .iter()
                .all(|c| matches!(*c, ' ' | '\0'))
        })
    }

    /// The block of rows a pane's or a card's entry is drawn on, and its stop: from the entry's
    /// first row to the next entry's, or to the first blank row or line of key hints, whichever is
    /// sooner, so a two-line entry is one block and the pane's footer is none of it.
    pub(crate) fn stop_block(&self, hit: &Hit, y: usize) -> Option<(usize, Vec<usize>)> {
        let mut stops = hit.stops.clone();
        stops.sort();
        let i = stops.iter().rposition(|(r, _)| *r <= y)?;
        let (first, stop) = stops[i];
        let end = stops
            .get(i + 1)
            .map(|(r, _)| *r)
            .unwrap_or(hit.rect.y + hit.rect.h);
        let mut rows = vec![first];
        for r in first + 1..end {
            // A blank row ends the entry, and so does a line of key hints: a card's keys line
            // sits right under its last value, and it is the card's, not that value's.
            let hints = self.hint_rows.get(r).is_some_and(|h| !h.hints.is_empty());
            if self.blank_row(r) || hints {
                break;
            }
            rows.push(r);
        }
        rows.contains(&y).then_some((stop, rows))
    }

    /// The pointer moved with no button held. Only where it is is kept; what it is over is
    /// worked out at once (so the pointer's shape follows the motion) and again on every frame.
    pub(crate) fn hover_at(&mut self, x: u16, y: u16) {
        self.pointer_at = Some((x, y));
        self.relight();
    }

    /// What the pointer lights, from the frame that is drawn now. Only the position is kept: the
    /// light is derived from this frame's click targets (`hits`, the key hints, the conversation's
    /// maps) each time it is drawn, so it lights what a click there would act on now.
    pub(crate) fn relight(&mut self) {
        let over = match self.pointer_at {
            Some((x, y)) if self.drag.from.is_none() && self.selection.is_none() => {
                self.clickable_at(x, y)
            }
            _ => None,
        };
        if over.is_some() != self.hovered.is_some() {
            self.pointer_hand = Some(over.is_some());
        }
        self.hovered = over;
    }

    /// The left button went down: the start of a click or of a selection, and the end of
    /// any selection already drawn.
    pub(crate) fn press_at(&mut self, x: u16, y: u16) {
        if self.editor_press(x, y) {
            return;
        }
        if self.sidebar_press(x, y) {
            return;
        }
        self.press_had_selection = self.selection.is_some();
        self.drag = Drag {
            from: Some((x, y)),
            to: None,
        };
        self.drop_selection();
    }

    /// Motion with the left button held: the selection runs from the press to here. The view is
    /// held from the first motion (ctrl-p's hold), because a turn streaming in under a selection
    /// moves the text it was made over. Not when the operator already held it: that hold is theirs.
    pub(crate) fn drag_to(&mut self, x: u16, y: u16) {
        if self.editor_drag(x) {
            return;
        }
        if self.sidebar_drag(x) {
            return;
        }
        if self.drag.from.is_some() {
            if self.selection.is_none() && !self.hold {
                let _ = self.toggle_hold();
                self.selection_held = true;
            }
            self.drag.to = Some((x, y));
            self.selection = self.drag.from.map(|f| (f, (x, y)));
            self.click_run = None;
            self.hovered = None;
        }
    }

    /// The selection goes, and the hold it took with it - Esc, or a press elsewhere. A hold
    /// the operator took with ctrl-p is theirs and stays.
    pub(crate) fn drop_selection(&mut self) -> bool {
        let had = self.selection.take().is_some();
        if std::mem::take(&mut self.selection_held) && self.hold {
            let _ = self.toggle_hold();
        }
        had
    }

    /// The left button came up: the end of a selection, which is copied - or, with no motion
    /// since the press, a click at the press.
    pub(crate) fn release(&mut self) -> Option<Key> {
        if self.editor_release() {
            return None;
        }
        if self.sidebar_release() {
            return None;
        }
        let drag = std::mem::take(&mut self.drag);
        match (drag.from, drag.to) {
            (Some(from), Some(to)) if from != to => {
                self.press_had_selection = false;
                self.click_run = None;
                self.copy_selection();
                None
            }
            (Some((x, y)), _) => {
                let had_selection = std::mem::take(&mut self.press_had_selection);
                self.selection = None;
                let count = self.click_count(x, y);
                // A double or triple click is a selection gesture: it selects a word or a line and
                // never toggles the row under the pointer.
                if count >= 2 {
                    self.select_word_or_line(x, y, count);
                    return None;
                }
                // A click while a selection was drawn only clears it; the next click is the act.
                if had_selection {
                    return None;
                }
                Some(Key::Click { x, y })
            }
            _ => None,
        }
    }

    /// Count this click against the last one at its cell, within [`MULTI_CLICK_MS`].
    fn click_count(&mut self, x: u16, y: u16) -> u32 {
        let now = self.now_ms;
        let count = match self.click_run {
            Some(run) if run.at == (x, y) && now.saturating_sub(run.ms) <= MULTI_CLICK_MS => {
                match run.count {
                    1 => 2,
                    2 => 3,
                    _ => 1,
                }
            }
            _ => 1,
        };
        self.click_run = Some(ClickRun {
            at: (x, y),
            ms: now,
            count,
        });
        count
    }

    /// Select the word under `(x, y)` on the second click, or the whole line on the third. The
    /// selection holds the view like a drag does, and is copied the way a drag's is.
    fn select_word_or_line(&mut self, x: u16, y: u16, count: u32) {
        let Some(row) = self.hint_rows.get(usize::from(y)) else {
            return;
        };
        let cs = keyhints::cells(row.text());
        let gutter = Self::gutter(self.term_cols);
        let Some((s, e)) = content_span(&cs, gutter) else {
            return;
        };
        let (from, to) = if count >= 3 {
            (s, e)
        } else {
            let Some(span) = word_span(&cs, usize::from(x), s, e) else {
                return;
            };
            span
        };
        if to <= from {
            return;
        }
        if self.selection.is_none() && !self.hold {
            let _ = self.toggle_hold();
            self.selection_held = true;
        }
        let a = (from as u16, y);
        let b = ((to - 1) as u16, y);
        self.selection = Some((a, b));
        self.hovered = None;
        self.copy_selection();
    }

    /// The selection's two ends, in reading order: `(start, end)`, each `(x, y)`, end inclusive.
    fn selection_span(&self) -> Option<((usize, usize), (usize, usize))> {
        let (a, b) = self.selection?;
        let (a, b) = (
            (usize::from(a.0), usize::from(a.1)),
            (usize::from(b.0), usize::from(b.1)),
        );
        Some(if (a.1, a.0) <= (b.1, b.0) {
            (a, b)
        } else {
            (b, a)
        })
    }

    /// The selected text, off the frame it was drawn on: each row's selected cells, the
    /// trailing blanks dropped and the head's own gutter taken off the front - what was read, not
    /// the frame's padding.
    pub(crate) fn selected_text(&self) -> Option<String> {
        let ((x0, y0), (x1, y1)) = self.selection_span()?;
        let gutter = Self::gutter(self.term_cols);
        let (lo, hi) = self.surface_columns(x0);
        let mut lines = Vec::new();
        // A picture draws as graphics-protocol placeholders, not words, so a copy of them is noise.
        // A picture is `[image N]` - N counting the pictures the copy meets - one line however many
        // rows it takes; `shown` is the picture the row above wrote, so its rows are said once.
        let mut pictures = 0u32;
        let mut shown: Option<Option<u32>> = None;
        for y in y0..=y1 {
            let Some(row) = self.hint_rows.get(y) else {
                break;
            };
            let cs = keyhints::cells(row.text());
            // A frame row is none of the selection's: no line, not even an empty one.
            let Some((s, e)) = content_span(&cs, gutter) else {
                shown = None;
                continue;
            };
            let (s, e) = (s.max(lo), e.min(hi));
            let from = if y == y0 { x0.max(s) } else { s };
            let to = if y == y1 { (x1 + 1).min(e) } else { e };
            let picked = cs
                .get(from.min(cs.len())..to.max(from).min(cs.len()))
                .unwrap_or(&[]);
            if picked.contains(&PLACEHOLDER) {
                let id = picture_id(row.text());
                if shown != Some(id) {
                    pictures += 1;
                    lines.push(format!("[image {pictures}]"));
                    shown = Some(id);
                }
                continue;
            }
            shown = None;
            let line: String = picked.iter().filter(|c| **c != '\0').collect();
            lines.push(line.trim_end().to_string());
        }
        let text = lines.join("\n");
        (!text.trim().is_empty()).then_some(text)
    }

    /// Put the selection on the clipboard - through `/copy`'s door (`clipboard_out`, which
    /// the driver writes as OSC 52), and said either way: a terminal not known to take OSC 52 is
    /// told so rather than left looking like a copy that worked.
    fn copy_selection(&mut self) {
        let Some(text) = self.selected_text() else {
            return;
        };
        if !self.features.clipboard {
            self.say(
                "selected — but this terminal is not known to take OSC 52, so nothing was \
                 copied (LETIBOT_TERM_FEATURES=clipboard turns it on; under tmux, \
                 `set -g set-clipboard on`)",
            );
            return;
        }
        let n = text.chars().count();
        self.clipboard_out = Some(text);
        self.say(&format!(
            "copied {n} character(s){}",
            if self.selection_held {
                " — esc lets the view follow again"
            } else {
                ""
            }
        ));
    }

    /// The pointer shape the terminal should show, when it changed: the hand over something
    /// clickable, the default off it (OSC 22 - ignored by a terminal that does not speak it).
    pub fn take_pointer(&mut self) -> Option<bool> {
        self.pointer_hand.take()
    }

    /// The columns of the surface `x` is in: the whole frame, or one side of the sidebar's border.
    /// A mark stays inside them.
    fn surface_columns(&self, x: usize) -> (usize, usize) {
        if !self.sidebar.drawn {
            return (0, usize::MAX);
        }
        let border = self.sidebar.term_w - self.sidebar.last_w - 1;
        if x < border {
            (0, border)
        } else {
            (border + 1, usize::MAX)
        }
    }

    pub(crate) fn paint_pointer(&self, frame: &mut [String]) {
        if let Some(((x0, y0), (x1, y1))) = self.selection_span() {
            let gutter = Self::gutter(self.term_cols);
            let (lo, hi) = self.surface_columns(x0);
            for y in y0..=y1.min(frame.len().saturating_sub(1)) {
                // Only the row's content is marked - the frame is not selectable (see
                // `content_span`), so the bars a selection crosses stay as they are drawn.
                let Some((s, e)) = content_span(&keyhints::cells(&frame[y]), gutter) else {
                    continue;
                };
                let (s, e) = (s.max(lo), e.min(hi));
                let from = if y == y0 { x0.max(s) } else { s };
                let to = if y == y1 { (x1 + 1).min(e) } else { e };
                if from < to {
                    frame[y] = restyle(&frame[y], from, to, "\x1b[7m", "\x1b[27m");
                }
            }
            return;
        }
        if let Some(h) = &self.hovered {
            // A hover belongs to the surface under the pointer: its text span is cut to that
            // surface's columns, so a card in the transcript does not light the sidebar's row.
            let (lo, hi) = self.surface_columns(self.pointer_at.map_or(0, |p| usize::from(p.0)));
            for (y, cols) in &h.rows {
                let Some(row) = frame.get_mut(*y) else {
                    continue;
                };
                let cols = cols.or_else(|| {
                    let mut cells = keyhints::cells(row);
                    for (i, c) in cells.iter_mut().enumerate() {
                        if i < lo || i >= hi {
                            *c = ' ';
                        }
                    }
                    text_span(&cells)
                });
                if let Some((a, b)) = cols {
                    let (a, b) = (a.max(lo), b.min(hi));
                    if a < b {
                        *row = brighten(row, a, b);
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_brightened_run_puts_the_rows_own_style_back_where_it_ends() {
        // A faint hint: brightened through its own reset, and the separator after it faint again.
        let row = "\x1b[2mesc closes\x1b[0m\x1b[2m · tab\x1b[0m";
        let b = brighten(row, 0, 10);
        assert!(b.starts_with("\x1b[2m\x1b[22mesc closes"), "{b:?}");
        let sep = b.find(" · tab").expect("the separator");
        assert!(
            b[..sep].ends_with("\x1b[0m\x1b[2m"),
            "the separator after the mark is not drawn in the row's own style: {b:?}"
        );
        // A run that ends mid-span restores the span's style.
        let b = brighten("\x1b[38;5;8mabcdef", 1, 3);
        assert!(b.contains("bc\x1b[0m\x1b[38;5;8md"), "{b:?}");
    }

    #[test]
    fn a_restyle_marks_exactly_its_cells_through_the_rows_own_resets() {
        let row = "  \x1b[2mesc\x1b[0m closes · tab";
        let marked = restyle(row, 2, 12, "<", ">");
        assert_eq!(marked, "  \x1b[2m<esc\x1b[0m< closes> · tab");
        // Past the end of the row, the mark closes at the end.
        assert_eq!(restyle("abc", 1, 99, "<", ">"), "a<bc>");
        assert_eq!(restyle("abc", 5, 9, "<", ">"), "abc");
    }
}
