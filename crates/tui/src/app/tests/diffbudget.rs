//! The rows a folded diff card spends its budget on. The card has eight rows and a diff has a
//! fixed order, and keeping the diff's FIRST rows let one wrapped context paragraph spend the
//! budget on context while the change the card exists to show fell off the bottom (the operator's
//! 12-29 card: a hunk header, three context lines, one blank `+`, and `… +5 diff rows` over the
//! added text). These are the rules the budget is answerable for.

use super::*;
use crate::ui::{CARD_ROWS, Hidden};
use letibot_transcript::ToolEditExcerpt;

/// The operator's card: a note edited at line 15 whose third context line is a paragraph long
/// enough to wrap several times at 80 columns, and whose change is a blank line and three lines
/// of text after it.
fn the_operators_note() -> ToolEditExcerpt {
    let paragraph = "word ".repeat(120);
    let before = format!("## Notes\nA short line.\n{}", paragraph.trim_end());
    let after = format!("{before}\n\nadded one\nadded two\nadded three");
    ToolEditExcerpt {
        path: "notes/plan.md".into(),
        created: false,
        before_start: 15,
        after_start: 15,
        before_lines: before.lines().count(),
        after_lines: after.lines().count(),
        truncated: false,
        before,
        after,
        note: String::new(),
    }
}

/// A file with three lines of context, twelve lines rewritten and three more, at 80 columns: more
/// than a card has rows, with context on both sides of the change to take it. The words say which
/// row is which - `keep` is context, `old` is what the change removed, `new` is what it wrote -
/// because a removed line carries the file's own text and is a change, not context.
fn twelve_changes() -> ToolEditExcerpt {
    let before: Vec<String> = (1..=18)
        .map(|i| {
            if (4..=15).contains(&i) {
                format!("old {i}")
            } else {
                format!("keep {i}")
            }
        })
        .collect();
    let after: Vec<String> = before.iter().map(|l| l.replace("old ", "new ")).collect();
    let join = |v: Vec<String>| v.join("\n");
    let (before, after) = (join(before), join(after));
    ToolEditExcerpt {
        path: "f.txt".into(),
        created: false,
        before_start: 1,
        after_start: 1,
        before_lines: 18,
        after_lines: 18,
        truncated: false,
        before,
        after,
        note: String::new(),
    }
}

/// The card's drawn rows as a person reads them - the diff under a header that names the file -
/// and what the fold left out.
fn drawn(e: &ToolEditExcerpt, width: usize, fold: Fold) -> (Vec<String>, Option<Hidden>) {
    let cfg = plain_cfg(width);
    let (diff, hidden) = if fold.is_open() {
        (
            crate::ui::edit_diff_rows(e, width, &cfg, false, usize::MAX),
            None,
        )
    } else {
        crate::ui::edit_diff_folded(e, width, &cfg, false, &e.path, CARD_ROWS)
    };
    (
        diff.rows_under(&e.path).iter().map(|l| l.plain()).collect(),
        hidden,
    )
}

/// The change is on the card at both widths, which is the whole point: the row budget is spent on
/// it before any unchanged line gets one.
#[test]
fn the_added_text_is_on_the_card_a_wrapped_context_paragraph_would_have_hidden_it() {
    for width in [80, 200] {
        let (rows, hidden) = drawn(&the_operators_note(), width, Fold::Folded);
        for line in ["added one", "added two", "added three"] {
            assert!(
                rows.iter().any(|r| r.contains(line)),
                "`{line}` is under the cut at {width} columns:\n{}",
                rows.join("\n")
            );
        }
        // Nothing fell off the bottom, so there is nothing for a seam to say.
        assert!(
            hidden.is_none(),
            "a card that drew everything folds nothing: {rows:?}"
        );
    }
}

/// An unchanged line costs one row: it is cut with an ellipsis rather than wrapping to four and
/// spending the change's rows.
#[test]
fn a_context_line_is_cut_to_one_row_rather_than_wrapped() {
    let (rows, _) = drawn(&the_operators_note(), 80, Fold::Folded);
    let held: Vec<&String> = rows.iter().filter(|r| r.contains("word word")).collect();
    assert_eq!(
        held.len(),
        1,
        "the paragraph holds one row:\n{}",
        rows.join("\n")
    );
    assert!(
        held[0].trim_end().ends_with('…'),
        "the row says it was cut: {:?}",
        held[0]
    );
}

/// The card never hands the widget more rows than it asked for: a row over the budget is a second
/// fold, running over the head's choice with rano's own count.
#[test]
fn the_folded_rows_never_exceed_the_budget() {
    for (name, e) in [
        ("the note", the_operators_note()),
        ("twelve changes", twelve_changes()),
    ] {
        let (rows, _) = drawn(&e, 80, Fold::Folded);
        assert!(
            rows.len() <= CARD_ROWS,
            "{name} drew {} rows of a {CARD_ROWS}-row budget:\n{}",
            rows.len(),
            rows.join("\n")
        );
    }
}

/// A changed line is never folded while an unchanged line still holds a row: with twenty-four
/// changed lines and six context lines in eight rows, the context goes and the changes stay.
#[test]
fn a_changed_line_is_never_folded_while_context_holds_a_row() {
    let (rows, hidden) = drawn(&twelve_changes(), 80, Fold::Folded);
    assert!(
        !rows.iter().any(|r| r.contains("keep")),
        "context holds a row while changes are hidden:\n{}",
        rows.join("\n")
    );
    let h = hidden.expect("thirty-one drawn rows do not fit in eight");
    // The card had room for the hunk header and seven of the twenty-four changes, and for none of
    // the six context lines: a rewrite costs two source lines, the one it removed and the one it
    // wrote, and both are counted.
    assert_eq!((h.changed, h.context), (17, 6), "what the fold hid: {h:?}");
    // The hunk header is one row and it is what places the change in the file, so it survives.
    assert!(
        rows.iter().any(|r| r.contains("@@")),
        "the hunk header was folded away:\n{}",
        rows.join("\n")
    );
}

/// A fold that hid only context says only that, and says it in the seam's own row: `+0 changed
/// lines` is not a thing a person can act on.
#[test]
fn a_fold_of_pure_context_says_context() {
    let e = the_operators_note();
    let cfg = plain_cfg(80);
    let diff = crate::ui::edit_diff_rows(&e, 80, &cfg, false, usize::MAX);
    let (_, h) = crate::ui::budget_rows(&e, &diff.rows, 80, false, 5).expect("measurable");
    assert_eq!(
        (h.changed, h.context),
        (0, 3),
        "the change fits and three context lines do not"
    );
    assert_eq!(
        h.seam_row(0, 120, "/t").plain().trim_end(),
        "… 3 context lines · /t unfolds it"
    );
    assert_eq!(
        h.seam_row(0, 120, "alt-d").plain().trim_end(),
        "… 3 context lines · alt-d unfolds it"
    );
}

/// Open means open: every row, wrapped as the renderer wrapped it, and no seam.
#[test]
fn an_open_card_draws_every_row_and_shows_no_seam() {
    let (rows, hidden) = drawn(&the_operators_note(), 80, Fold::Open);
    assert!(hidden.is_none());
    assert!(
        rows.iter().filter(|r| r.contains("word word")).count() > 1,
        "open, the paragraph keeps the rows the renderer gave it:\n{}",
        rows.join("\n")
    );
    assert!(rows.iter().any(|r| r.contains("added three")));
}
