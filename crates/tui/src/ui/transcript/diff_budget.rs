//! Which rows a folded diff card draws.
//!
//! The card has a handful of rows and the diff has a fixed order, so the two disagree about
//! what to keep. Keeping the first rows of the diff as drawn lets a long unchanged paragraph —
//! four rows of it at 80 columns — spend the whole budget on context while the change the card
//! exists to show falls off the bottom (the operator's 12-29 card: a hunk header, three context
//! lines, one blank `+`, and `… +5 diff rows` over the added text). This funds the budget the
//! other way: a changed line is never folded while an unchanged line still holds a row, an
//! unchanged line costs one row and is cut with an ellipsis instead of wrapping, and a changed
//! line may wrap to [`CHANGE_ROWS`] before it is cut too.
//!
//! `rano` draws the rows and owns their layout; this only measures them, by the same wrap it
//! uses ([`rano::width::segments`]) and the same gutter it builds. A measurement that does not
//! account for every drawn row is reported, not guessed at: [`budget_rows`] declines and the
//! caller draws the diff the way it always did.

use letibot_transcript::ToolEditExcerpt;
use rano::diff::{self, Row};
use rano::render::text::{truncate, truncate_owned};
use rano::render::{Line, Span, Style};
use rano::style::Role;
use rano::width::segments;

/// Rows a settled tool row spends on one diff. rano's row keeps the first eight rows of the
/// diff it is handed and says how many it left out, so the head hands it eight already chosen
/// and writes its own seam — one row more than eight and rano folds the head's fold away.
pub(crate) const CARD_ROWS: usize = 8;

/// The unchanged lines either side of a change the diff is drawn with. The same number the
/// renderer is handed, so the hunk the budget walks is the hunk on the screen.
pub(crate) const DIFF_CONTEXT: usize = 3;

/// Rows one changed line may take before the rest of it is cut with an ellipsis. A change is
/// what the card is for, so it gets more than the one row an unchanged line gets; three covers
/// a wrapped sentence or a short statement, and past that the reader unfolds.
const CHANGE_ROWS: usize = 3;

/// The separator between the split view's panels, and the columns either side of it. `rano`'s
/// `sidediff::SEP`; here it is only ever measured.
const SEP_W: usize = 3;
/// The narrowest panel body `rano` renders rather than overprinting (`sidediff::MIN_BODY`).
const MIN_BODY: usize = 8;
/// The narrowest body the unified view wraps to rather than dropping the line.
const MIN_UNIFIED_BODY: usize = 8;

/// What a fold left out, counted in source lines rather than rendered rows, because a line is
/// what a reader counts and a row is what the wrap made of it.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Hidden {
    /// `+` and `−` lines the card does not draw.
    pub(crate) changed: usize,
    /// Unchanged lines the card does not draw, hunk headers included.
    pub(crate) context: usize,
}

impl Hidden {
    /// `+3 changed lines · 2 context`. The class with nothing in it is not said, so a fold of
    /// pure context says `2 context` and a fold of one wrapped paragraph says one thing.
    pub(crate) fn words(&self) -> String {
        let mut parts: Vec<String> = Vec::new();
        if self.changed > 0 {
            parts.push(crate::i18n::count("diff.fold.changed", self.changed));
        }
        if self.context > 0 {
            parts.push(crate::i18n::count("diff.fold.context", self.context));
        }
        parts.join(" · ")
    }

    /// The seam row: what the fold left out and the key that undoes it, faint, at the indent the
    /// diff rows carry. `pad` is the columns the surface has already stepped its rows in by — the
    /// two the widget gives the diff, which a seam written outside the widget has to take itself.
    /// The caller writes it with the rest of the card's rows, through `crate::ui::row`.
    pub(crate) fn seam_row(&self, pad: usize, w: usize, key: &str) -> Line {
        let say = format!(
            "{}{}",
            " ".repeat(pad),
            crate::i18n::tf("diff.fold.more", &[("what", &self.words()), ("key", key)])
        );
        truncate_owned(Line::from(Span::styled(say, Style::of(Role::Faint))), w)
    }
}

/// What a source line of the diff is, as the budget sees it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// A `@@ -1,3 +1,7 @@` header, or a note the renderer writes in its own voice.
    Header,
    /// An unchanged line.
    Context,
    /// A `+` or `−` line. `blank` is one whose text is empty — a real change, and the least
    /// worth a row of the three: it is what the operator's card spent its last row on.
    Changed { blank: bool },
}

impl Kind {
    /// Who is funded first: the hunk headers, one row each and the only thing that says WHERE in
    /// the file a change sits; then every real change; then the blank changes; and context only
    /// in what is left. Hunks are never closer than twice [`DIFF_CONTEXT`] changed lines apart, so
    /// the headers can never take more than an eighth of the budget before a change is funded.
    fn rank(self) -> u8 {
        match self {
            Kind::Header => 0,
            Kind::Changed { blank: false } => 1,
            Kind::Changed { blank: true } => 2,
            Kind::Context => 3,
        }
    }

    fn is_changed(self) -> bool {
        matches!(self, Kind::Changed { .. })
    }
}

/// One source line of the drawn diff: what it is, how many rows the renderer gave it, and what
/// the fold decided about it.
struct Group {
    kind: Kind,
    /// Rows the renderer drew for this one source line.
    rows: usize,
    /// Rows the card will draw for it, once funded.
    allow: usize,
    /// Whether the card draws it at all.
    keep: bool,
}

impl Group {
    /// What this line costs the card: one row for an unchanged line, which is cut rather than
    /// wrapped, and up to [`CHANGE_ROWS`] for a change.
    fn cost(&self) -> usize {
        match self.kind {
            Kind::Header | Kind::Context => 1,
            Kind::Changed { .. } => self.rows.min(CHANGE_ROWS),
        }
    }
}

/// The rows a folded card draws, and what it left out. `None` when the drawn rows cannot be
/// traced back to the excerpt line by line — the caller then hands the whole diff over and the
/// row's own fold says how many rows it hid.
///
/// `rows` is the diff as drawn, the file's name line first; `budget` is the rows left for the
/// diff itself, the name line and the cap's disclosure already paid for. The rows come back in
/// the diff's own order with the funding decided, so a fold takes lines out of the middle and
/// never reorders what is left.
pub(crate) fn budget_rows(
    e: &ToolEditExcerpt,
    rows: &[Line],
    width: usize,
    split: bool,
    budget: usize,
) -> Option<(Vec<Line>, Hidden)> {
    let (name, rest) = rows.split_first()?;
    let mut groups = source_groups(e, split, width)?;
    let drawn: usize = groups.iter().map(|g| g.rows).sum();
    if drawn != rest.len() {
        return None;
    }
    // What the renderer drew is what the card has room for. The cost is what the FOLD would make
    // of it, and is smaller: a paragraph it charges one row for may have been drawn as four.
    if drawn <= budget {
        return Some((rows.to_vec(), Hidden::default()));
    }

    // Funded by rank, and within a rank in the diff's own order: the first hunks are the ones
    // that make it onto a card whose budget runs out, which is what the unfolded diff already
    // reads as.
    let mut left = budget;
    for rank in 0..=3 {
        // Context nearest a change is the context that explains it, so the unchanged lines are
        // taken in order of how far they stand from one, not in the order the hunk lists them.
        let order: Vec<usize> = order_for(rank, &groups);
        for i in order {
            let g = &mut groups[i];
            if g.kind.rank() != rank {
                continue;
            }
            let cost = g.cost();
            // A change is worth a row even when the whole of it is not: a cut changed line is
            // the change, with an ellipsis. Everything else is taken whole or not at all,
            // because half a hunk header or half a context line is nothing to read.
            let allow = if g.kind.is_changed() {
                cost.min(left)
            } else if cost <= left {
                cost
            } else {
                0
            };
            if allow == 0 {
                continue;
            }
            g.allow = allow;
            g.keep = true;
            left -= allow;
        }
    }

    let mut out = vec![name.clone()];
    let mut hidden = Hidden::default();
    let mut at = 0usize;
    for g in &groups {
        let drawn = &rest[at..at + g.rows];
        at += g.rows;
        if !g.keep {
            if g.kind.is_changed() {
                hidden.changed += 1;
            } else {
                hidden.context += 1;
            }
            continue;
        }
        let take = g.allow.min(drawn.len()).max(1);
        out.extend(drawn[..take - 1].iter().cloned());
        let last = if take < drawn.len() {
            cut_row(&drawn[take - 1], width)
        } else {
            drawn[take - 1].clone()
        };
        out.push(last);
    }
    Some((out, hidden))
}

/// The indices of the lines of one rank, in the order the budget should reach for them: the
/// diff's own order for everything but context, which comes nearest-a-change first.
fn order_for(rank: u8, groups: &[Group]) -> Vec<usize> {
    let mut at: Vec<usize> = (0..groups.len())
        .filter(|i| groups[*i].kind.rank() == rank)
        .collect();
    if rank != 3 {
        return at;
    }
    let changes: Vec<usize> = groups
        .iter()
        .enumerate()
        .filter(|(_, g)| g.kind.is_changed())
        .map(|(i, _)| i)
        .collect();
    at.sort_by_key(|i| {
        let near = changes
            .iter()
            .map(|c| c.abs_diff(*i))
            .min()
            .unwrap_or(usize::MAX);
        (near, *i)
    });
    at
}

/// A row with its last column given up to an ellipsis: what a line the card cut short says.
fn cut_row(row: &Line, width: usize) -> Line {
    let mut out = truncate(row, width.saturating_sub(1));
    if !out.plain().ends_with('…') {
        let style = out
            .spans
            .last()
            .map(|s| s.style.clone())
            .unwrap_or_default();
        out.spans.push(Span::styled("…", style));
    }
    out
}

/// Every source line the renderer drew rows for, in its order: the notes it writes in its own
/// voice first, then each hunk's header and its lines. `None` is not a shape here; the caller
/// checks the row counts against what was drawn.
fn source_groups(e: &ToolEditExcerpt, split: bool, width: usize) -> Option<Vec<Group>> {
    use letibot_ui::text::without_control_lines;
    // The renderer expands tabs before it diffs or measures a line, so the budget reads the
    // same expanded text: a tab counted as one column would under-count every row it wraps.
    let old: Vec<String> = without_control_lines(&e.before)
        .lines()
        .map(|l| diff::expand_tabs(l, diff::TAB_STOP))
        .collect();
    let new: Vec<String> = without_control_lines(&e.after)
        .lines()
        .map(|l| diff::expand_tabs(l, diff::TAB_STOP))
        .collect();
    let (old, new): (Vec<&str>, Vec<&str>) = (
        old.iter().map(String::as_str).collect(),
        new.iter().map(String::as_str).collect(),
    );
    let body = body_width(e, split, width, old.len(), new.len());
    let d = diff::diff_lines(&old, &new);
    let hs = diff::hunks(&d, DIFF_CONTEXT);
    let mut out: Vec<Group> = Vec::new();
    let push = |kind: Kind, rows: usize, out: &mut Vec<Group>| {
        out.push(Group {
            kind,
            rows,
            allow: 0,
            keep: false,
        });
    };
    // The renderer's own voice, in its own order: "no change" is the whole diff and nothing else
    // is drawn, and the give-up note only rides along when there are hunks to draw.
    if hs.is_empty() {
        push(Kind::Header, 1, &mut out);
        return Some(out);
    }
    if d.degraded {
        push(Kind::Header, 1, &mut out);
    }
    for h in &hs {
        push(Kind::Header, 1, &mut out);
        if split {
            // The split view draws a pair — the removed line and the added one beside it — as
            // one row, and the pair is what the fold can take away: half of it would read as a
            // change that did not happen.
            for p in pairs(&h.rows) {
                let left = p.old.map(|i| old[i]);
                let right = p.new.map(|i| new[i]);
                let rows = left
                    .map_or(1, |t| rows_of(t, body))
                    .max(right.map_or(1, |t| rows_of(t, body)));
                let kind = if p.context {
                    Kind::Context
                } else {
                    let blank = [left, right]
                        .into_iter()
                        .flatten()
                        .all(|t| t.trim().is_empty());
                    Kind::Changed { blank }
                };
                push(kind, rows, &mut out);
            }
        } else {
            for r in &h.rows {
                let (kind, text) = match *r {
                    Row::Context { a, .. } => (Kind::Context, old.get(a).copied().unwrap_or("")),
                    Row::Removed { a } => {
                        let t = old.get(a).copied().unwrap_or("");
                        (
                            Kind::Changed {
                                blank: t.trim().is_empty(),
                            },
                            t,
                        )
                    }
                    Row::Added { b } => {
                        let t = new.get(b).copied().unwrap_or("");
                        (
                            Kind::Changed {
                                blank: t.trim().is_empty(),
                            },
                            t,
                        )
                    }
                };
                push(kind, rows_of(text, body), &mut out);
            }
        }
    }
    Some(out)
}

/// The split view's alignment: a context row pairs with itself, and a run of removals and
/// additions pairs index-wise with the shorter side left without a panel. `rano`'s own rule; the
/// budget needs it to know which drawn rows stand and fall together.
struct Pair {
    old: Option<usize>,
    new: Option<usize>,
    context: bool,
}

fn pairs(rows: &[Row]) -> Vec<Pair> {
    let mut out = Vec::new();
    let mut i = 0usize;
    while i < rows.len() {
        match &rows[i] {
            Row::Context { a, b } => {
                out.push(Pair {
                    old: Some(*a),
                    new: Some(*b),
                    context: true,
                });
                i += 1;
            }
            _ => {
                let mut removed = Vec::new();
                let mut added = Vec::new();
                while i < rows.len() {
                    match &rows[i] {
                        Row::Removed { a } => removed.push(*a),
                        Row::Added { b } => added.push(*b),
                        Row::Context { .. } => break,
                    }
                    i += 1;
                }
                for k in 0..removed.len().max(added.len()) {
                    out.push(Pair {
                        old: removed.get(k).copied(),
                        new: added.get(k).copied(),
                        context: false,
                    });
                }
            }
        }
    }
    out
}

/// The rows the renderer wraps one line to: its own cluster fill at its own body width, so the
/// count is the row count and not an estimate of it.
fn rows_of(text: &str, body: usize) -> usize {
    let chars: Vec<char> = text.chars().collect();
    segments(&chars, diff::TAB_STOP, body).len()
}

/// The columns the renderer gives a line's text before it wraps: the row's own width less the
/// gutter it builds — the line number and the sign in one panel, both panels' in the split view.
fn body_width(
    e: &ToolEditExcerpt,
    split: bool,
    width: usize,
    old_len: usize,
    new_len: usize,
) -> usize {
    if split {
        let numw = digits(
            (e.before_start + old_len)
                .max(e.after_start + new_len)
                .max(1),
        );
        let panel = width.saturating_sub(SEP_W) / 2;
        // Both panels wrap at the LEFT panel's body width: the right one takes the odd column
        // and pads to it, so measuring either side at `body` is measuring what was drawn.
        panel.saturating_sub(numw + 3).max(MIN_BODY)
    } else {
        let numw = digits(
            (e.before_start.saturating_sub(1) + old_len)
                .max(e.after_start.saturating_sub(1) + new_len)
                .max(1),
        );
        // The gutter is the number and a space; the sign is the column after it.
        width.saturating_sub(numw + 2).max(MIN_UNIFIED_BODY)
    }
}

/// Digits in a line number, which is how wide the gutter is.
fn digits(n: usize) -> usize {
    n.to_string().len()
}
