//! Which rows a folded diff card spends its budget on. The card has a handful of rows and a diff
//! has a fixed order, and keeping the diff's FIRST rows let one wrapped context paragraph spend
//! the budget on context while the change the card exists to show fell off the bottom — the
//! operator's 12-29 card: a hunk header, three context lines (the last a paragraph wrapped over
//! four rows) and an empty `+`, then `… +5 diff rows` over the added text.
//!
//! The card's answer is the preamble: it goes, first, and nothing else does. Every row that
//! survives is a row the card drew before, byte for byte — the same rendering, the same wrap, the
//! same seam — and a card that does not fold, or whose first hunk opens on the change, or whose
//! window already holds its last changed row, is the card it was.

use super::*;
use crate::ui::transcript::call::{DIFF_MAX_ROWS, SETTLED_DIFF_ROWS};
use letibot_transcript::ToolEditExcerpt;

/// The operator's card: a note edited at line 15 whose third context line is a paragraph long
/// enough to wrap several times at 80 columns, and whose change is a blank line and three lines
/// of text after it.
fn the_operators_note() -> ToolEditExcerpt {
    let paragraph = "word ".repeat(120);
    let before = format!("## Notes\nA short line.\n{}", paragraph.trim_end());
    let after = format!("{before}\n\nadded one\nadded two\nadded three");
    excerpt("notes/plan.md", 15, &before, &after)
}

/// A code edit with three hunks at lines 5, 12 and 19, whose first hunk opens on one context
/// line long enough to wrap past a card's window at 80 columns. `keep` is context, `old` is what
/// the change removed and `new` what it wrote — a removed line is a change, not context.
fn a_multi_hunk_code_edit() -> ToolEditExcerpt {
    let tail = "padding so one context line wraps several times in a card at eighty columns";
    let before: Vec<String> = (1..=24)
        .map(|i| match i {
            5 | 12 | 19 => format!("old {i}"),
            4 => format!("keep {i} {tail}"),
            _ => format!("keep {i}"),
        })
        .collect();
    let after: Vec<String> = before.iter().map(|l| l.replace("old ", "new ")).collect();
    let join = |v: &[String]| v.join("\n");
    excerpt("src/app.rs", 1, &join(&before), &join(&after))
}

/// Three hunks of short lines with four short context lines in front, at lines 5, 14 and 18, so
/// nothing wraps at 80 columns and the eighth row of a settled card's window lands on the SECOND
/// hunk's header — the card the lead pointed at on `code-80x30`: `@@ -11,10 +11,10 @@` as the last
/// row of the window, the rows it heads under the fold, the seam under that.
fn three_hunks_of_short_lines() -> ToolEditExcerpt {
    let before: Vec<String> = (1..=24)
        .map(|i| match i {
            5 | 14 | 18 => format!("old {i}"),
            _ => format!("keep {i}"),
        })
        .collect();
    let after: Vec<String> = before.iter().map(|l| l.replace("old ", "new ")).collect();
    let join = |v: &[String]| v.join("\n");
    excerpt("scripts/deploy.sh", 1, &join(&before), &join(&after))
}

/// A long edit that starts on the excerpt's first line: the fold has plenty to cut, but there is
/// no preamble in front of the change to take off.
fn every_line_rewritten_from_the_first() -> ToolEditExcerpt {
    let before: Vec<String> = (1..=18).map(|i| format!("old {i}")).collect();
    let after: Vec<String> = (1..=18).map(|i| format!("new {i}")).collect();
    let join = |v: &[String]| v.join("\n");
    excerpt("f.txt", 1, &join(&before), &join(&after))
}

/// A three-line edit with one changed line: everything about it fits a card.
fn one_small_change() -> ToolEditExcerpt {
    excerpt(
        "src/lib.rs",
        10,
        "fn a() {\n    old_call();\n}",
        "fn a() {\n    new_call();\n}",
    )
}

/// One changed line with two short context lines in front of it and three comment lines behind it
/// long enough to wrap even at a hundred and twenty columns: the card folds, because the diff runs
/// past eight rows, but every changed row is already inside the window — what is under the cut is
/// trailing context, in both views at both widths.
fn one_line_changed_with_the_change_already_on_the_card() -> ToolEditExcerpt {
    let before = concat!(
        "fn sweep(&mut self, now: Instant) -> usize {\n",
        "    let mut dropped = 0;\n",
        "    let secs = 300;\n",
        "    for (id, w) in &self.pending {\n",
        "        // A waiter that answers inside the window stays where it is: the next sweep looks at it again, and the room keeps\n",
        "        // its order, because nothing on this path re-sorts the pending map, and a map re-sorted here would move a waiter\n",
        "        // in front of one that has been waiting longer than it has, which is the one thing a queue may never do.\n",
        "        keep(id, w);\n",
    );
    let after = before.replace("let secs = 300;", "let secs = 900;");
    excerpt("crates/room/src/server.rs", 204, before, &after)
}

/// An excerpt whose two sides are the whole file's window, as the tools write one.
fn excerpt(path: &str, start: usize, before: &str, after: &str) -> ToolEditExcerpt {
    ToolEditExcerpt {
        path: path.into(),
        created: false,
        before_start: start,
        after_start: start,
        before_lines: before.lines().count(),
        after_lines: after.lines().count(),
        truncated: false,
        before: before.into(),
        after: after.into(),
        note: String::new(),
    }
}

/// The rows a folded card hands the widget for a header that names the file — the settled row's
/// case — so the list's name line is gone and `rows[0]` is the hunk header.
fn folded_rows(e: &ToolEditExcerpt, w: usize, split: bool) -> Vec<rano::render::Line> {
    rows_under(e, w, split, &e.path, SETTLED_DIFF_ROWS)
}

/// The same list for a card that folds at `budget`, under a header that does or does not name the
/// file: the settled row passes the path, a detected change passes nothing, the permission card
/// folds at twelve rows of its own.
fn rows_under(
    e: &ToolEditExcerpt,
    w: usize,
    split: bool,
    target: &str,
    budget: usize,
) -> Vec<rano::render::Line> {
    crate::ui::edit_diff_folded(e, w, &plain_cfg(w), split, DIFF_MAX_ROWS, target, budget)
        .rows_under(target)
}

/// The same diff with nothing taken off it: what the card drew before the preamble rule, and what
/// it draws open.
fn whole_rows(e: &ToolEditExcerpt, w: usize, split: bool) -> Vec<rano::render::Line> {
    crate::ui::edit_diff(e, w, &plain_cfg(w), split).rows_under(&e.path)
}

/// The rows as plain text, for a failure message a person can read.
fn plain(rows: &[rano::render::Line]) -> String {
    rows.iter()
        .map(|l| l.plain())
        .collect::<Vec<_>>()
        .join("\n")
}

/// A settled `edit` row in the transcript, drawn at `w` columns with the row folded — the card a
/// person reads, not the rows the widget was handed.
fn settled_card(e: &ToolEditExcerpt, w: usize, split: bool) -> String {
    let hub = Hub::new("s");
    hub.publish(testing::appended("s.1", "tool_result"));
    hub.record_item(
        "s.1",
        TranscriptItem::ToolResult {
            call_id: "c1".into(),
            name: "edit".into(),
            outcome: letibot_transcript::ToolOutcome::Ok,
            payload: "edited the note".into(),
            edits: vec![e.clone()],
            origin: None,
            media: None,
            ran_ms: Some(3),
            decision: None,
            blobs: Vec::new(),
        },
    );
    let mut a = app();
    a.diff_split = split;
    a.tools = Fold::Folded;
    a.apply(hello(
        "s",
        vec![brief("s", "edit-the-note", false)],
        hub.snapshot(),
    ));
    a.screen(w, 40).join("\n")
}

/// The operator's 12-29 card, at both widths and in both views: the added text is on the card,
/// and none of the preamble that used to hide it. Red before the preamble rule, which kept the
/// paragraph's rows and spent the window on them.
#[test]
fn the_operators_note_shows_its_added_text_and_gives_its_rows_up_to_the_change() {
    let e = the_operators_note();
    for width in [80usize, 120] {
        for split in [true, false] {
            let screen = settled_card(&e, width, split);
            for line in ["added one", "added two", "added three"] {
                assert!(
                    screen.contains(line),
                    "`{line}` is still under the cut at {width} columns, split={split}:\n{screen}"
                );
            }
            // The preamble is dropped whole, not cut: a card that shows `word` shows a context
            // line the fold kept, which is what spent the window on the paragraph.
            assert!(
                !screen.contains("word"),
                "the preamble is still on the card at {width} columns, split={split}:\n{screen}"
            );
            // And the card still says WHERE the change is: the hunk header, the first row under
            // the card's own header, names the lines of the file the edit is at.
            assert!(
                screen.contains("@@ -15,"),
                "the hunk header is not on the card at {width} columns, split={split}:\n{screen}"
            );
        }
    }
}

/// What comes off the front is the preamble and nothing else: the card keeps its own hunk header
/// and then the whole tail of the list, byte for byte, and the change is inside the window.
#[test]
fn the_folded_rows_are_the_whole_list_with_its_preamble_taken_off() {
    let e = the_operators_note();
    for width in [80usize, 120] {
        for split in [true, false] {
            let all = whole_rows(&e, width, split);
            let got = folded_rows(&e, width, split);
            assert!(
                got.len() < all.len(),
                "nothing was dropped at {width} columns, split={split}: {} rows\n{}",
                all.len(),
                plain(&all)
            );
            assert_eq!(
                got[0].plain(),
                all[0].plain(),
                "the hunk header is not the row it was at {width} columns, split={split}"
            );
            // What is left after that header is the END of the whole list: the rows the card drew
            // before, from the first changed one on. Only the block between them moved.
            let tail = all.len() - (got.len() - 1);
            assert_eq!(
                plain(&got[1..]),
                plain(&all[tail..]),
                "the kept rows are not the whole list's tail at {width} columns, split={split}"
            );
            // The change is inside the window the fold keeps, which is the whole point.
            let at = got
                .iter()
                .position(|l| l.plain().contains("added one"))
                .expect("the added text is in the diff at all");
            assert!(
                at < SETTLED_DIFF_ROWS,
                "the change is still at row {at} of a {SETTLED_DIFF_ROWS}-row window:\n{}",
                plain(&got)
            );
        }
    }
}

/// A card that does not fold is the card it was: the same rows, in the same order, byte for byte,
/// in both views. Nothing is taken off a diff that fits.
#[test]
fn a_card_with_room_is_the_card_it_was() {
    let e = one_small_change();
    for width in [80usize, 120, 200] {
        for split in [true, false] {
            assert_eq!(
                plain(&folded_rows(&e, width, split)),
                plain(&whole_rows(&e, width, split)),
                "a card with room was rewritten at {width} columns, split={split}"
            );
        }
    }
}

/// A card that folds but already holds its LAST changed row keeps its context: the preamble buys
/// rows for the change, and a change that is wholly on the card needs no more of them. The context
/// is what says where the change happened, and it is not taken for nothing. Red while the rule was
/// only "the card folds": that card gave up its leading context to gain one row of tail.
#[test]
fn a_card_that_holds_its_last_change_keeps_its_context() {
    let e = one_line_changed_with_the_change_already_on_the_card();
    for width in [80usize, 120] {
        for split in [true, false] {
            let all = whole_rows(&e, width, split);
            assert!(
                all.len() > SETTLED_DIFF_ROWS,
                "this fixture is meant to fold: {} rows",
                all.len()
            );
            let last_change = all
                .iter()
                .rposition(|l| {
                    let t = l.plain();
                    t.contains("secs = 300") || t.contains("secs = 900")
                })
                .unwrap_or_else(|| {
                    panic!("the changed rows are in the diff at all:\n{}", plain(&all))
                });
            assert!(
                last_change < SETTLED_DIFF_ROWS,
                "the fixture no longer holds its last change inside the window: row {last_change}\n{}",
                plain(&all)
            );
            assert_eq!(
                plain(&folded_rows(&e, width, split)),
                plain(&all),
                "a card that already shows its change lost its context anyway at {width} columns, split={split}"
            );
        }
    }
}

/// A diff with nothing in front of its change has no preamble to take off: the card folds the way
/// it always did, over the change and all.
#[test]
fn a_change_that_opens_the_excerpt_keeps_its_card() {
    let e = every_line_rewritten_from_the_first();
    for width in [80usize, 120] {
        for split in [true, false] {
            let all = whole_rows(&e, width, split);
            assert!(
                all.len() > SETTLED_DIFF_ROWS,
                "this fixture is meant to fold: {} rows",
                all.len()
            );
            assert_eq!(
                plain(&folded_rows(&e, width, split)),
                plain(&all),
                "a card with no preamble dropped something anyway at {width} columns, split={split}"
            );
        }
    }
}

/// A multi-hunk edit: the first hunk's context goes, its header stays, and the later hunks are
/// still in the list the card was handed — the seam counts them and `/t` reaches them. One row of
/// context comes back when the cut would otherwise land on a later hunk's header (see
/// [`a_folded_card_never_ends_on_a_hunk_header_with_nothing_under_it`]), which is why the preamble
/// is proved gone with its FIRST row rather than its last.
#[test]
fn a_multi_hunk_edit_opens_on_its_first_change_and_keeps_the_later_hunks() {
    let e = a_multi_hunk_code_edit();
    for split in [true, false] {
        let all = whole_rows(&e, 80, split);
        let got = folded_rows(&e, 80, split);
        assert!(
            got.len() < all.len(),
            "the preamble was not dropped at 80 columns, split={split}:\n{}",
            plain(&all)
        );
        assert_eq!(
            got[0].plain(),
            all[0].plain(),
            "the hunk header went with the context"
        );
        let tail = all.len() - (got.len() - 1);
        assert_eq!(
            plain(&got[1..]),
            plain(&all[tail..]),
            "only the front was meant to move"
        );
        // The hunks the card did not draw are still in the list, so the seam counts them and
        // `/t` reaches them.
        assert!(
            got.iter().any(|l| l.plain().contains("new 19")),
            "the fold took a later hunk off the list, not just off the screen:\n{}",
            plain(&got)
        );

        let screen = settled_card(&e, 80, split);
        assert!(screen.contains("new 5"), "{screen}");
        assert!(
            !screen.contains("keep 2 "),
            "the front of the preamble is still on the card, split={split}:\n{screen}"
        );
        // The seam is the row's own: `+N diff rows · /t unfolds it`, from rano's fold.
        let seam = screen
            .lines()
            .find(|l| l.contains(" diff row") && l.contains("· /t unfolds it"))
            .unwrap_or_else(|| panic!("no seam under the folded card, split={split}:\n{screen}"));
        assert!(seam.contains("+"), "the seam lost its count: {seam}");
    }
}

/// A folded card never ends on a hunk header with nothing under it. That header is the row saying
/// which lines of the file the rows below it are; alone at the bottom of the window it says
/// nothing, and the rows it heads are behind the fold either way. The trim pays for it with one row
/// of context, which takes the header down behind the fold with the rows it belongs to. Red
/// before: `code-80x30` ran `@@ -11,10 +11,10 @@` and then the seam.
#[test]
fn a_folded_card_never_ends_on_a_hunk_header_with_nothing_under_it() {
    let e = three_hunks_of_short_lines();
    for width in [80usize, 120] {
        for split in [true, false] {
            // A header that does not name the file keeps the name line, so the window the row
            // draws is the first `SETTLED_DIFF_ROWS` rows of this list.
            let all = crate::ui::edit_diff(&e, width, &plain_cfg(width), split).rows_under("");
            let got = rows_under(&e, width, split, "", SETTLED_DIFF_ROWS);
            assert!(
                all.len() > SETTLED_DIFF_ROWS,
                "this fixture is meant to fold: {} rows",
                all.len()
            );
            assert!(
                got.len() < all.len(),
                "the trim did not fire at {width} columns, split={split}:\n{}",
                plain(&all)
            );
            let last = got.get(SETTLED_DIFF_ROWS - 1).unwrap_or_else(|| {
                panic!(
                    "the card hands over fewer rows than the window keeps:\n{}",
                    plain(&got)
                )
            });
            assert!(
                !last.plain().starts_with("@@"),
                "the window ends on a hunk header with nothing under it at {width} columns, \
                 split={split}:\n{}",
                plain(&got)
            );
            assert!(
                got[..SETTLED_DIFF_ROWS]
                    .iter()
                    .any(|l| l.plain().contains("new 5")),
                "the first change is not in the window at {width} columns, split={split}:\n{}",
                plain(&got)
            );

            // On the drawn card: no hunk header sits immediately above the fold's own row.
            let screen = settled_card(&e, width, split);
            let lines: Vec<&str> = screen.lines().collect();
            for (i, l) in lines.iter().enumerate() {
                if let Some(next) = lines.get(i + 1) {
                    assert!(
                        !(l.trim_start().starts_with("@@") && next.contains("unfolds it")),
                        "the card ends on a bare hunk header at {width} columns, \
                         split={split}:\n{screen}"
                    );
                }
            }
        }
    }
}

/// The second stage of the rule, for a card with a row or two left for its diff: when the context
/// is gone and the window still has no room for the change, the hunk header goes too. The settled
/// row's eight rows and the permission card's twelve never ask for this; the shape is here so the
/// rule has an end.
#[test]
fn a_card_with_two_rows_for_its_diff_gives_up_the_hunk_header_too() {
    let e = the_operators_note();
    for split in [true, false] {
        // A header that does not name the file keeps the name line, so two rows is two rows of
        // diff: the name, then the change.
        let got = rows_under(&e, 80, split, "", 2);
        assert!(
            !got.iter().any(|l| l.plain().starts_with("@@")),
            "the header outlived the room for the change:\n{}",
            plain(&got)
        );
        assert!(
            got.iter().any(|l| l.plain().contains("notes/plan.md")),
            "the card lost which file it is of:\n{}",
            plain(&got)
        );
        // Eight rows is room for the change with its header kept.
        let eight = rows_under(&e, 80, split, "", SETTLED_DIFF_ROWS);
        assert!(
            eight.iter().any(|l| l.plain().starts_with("@@")),
            "a card with room threw away its hunk header:\n{}",
            plain(&eight)
        );
    }
}

/// The permission card is the other surface with a row budget: the same rule, the same answer.
/// alt-d still opens the whole diff, preamble and all.
#[test]
fn the_permission_card_shows_the_change_behind_a_wrapped_preamble() {
    use letibot_sessionlog::event::OptionKind;
    let e = the_operators_note();
    let mut a = app();
    let d = decision_with(&[OptionKind::AllowOnce, OptionKind::RejectOnce]);
    a.apply(ServerFrame::Event(env(
        1,
        SessionEvent::DecisionRequested {
            write_targets: Vec::new(),
            edits: vec![e],
            req_id: d.req_id.clone(),
            kind: d.kind.clone(),
            call_id: None,
            access: "write".into(),
            summary: "`edit` wants write access to `notes/plan.md`".into(),
            target: "notes/plan.md".into(),
            detail: String::new(),
            options: d.options.clone(),
            options_note: String::new(),
            choices: Vec::new(),
            because: String::new(),
            advice: None,
            subagent: None,
            shadow: None,
            deadline: None,
            on_timeout: letibot_sessionlog::event::OnTimeout::Deny,
        },
    )));

    let folded = a.screen(80, 40).join("\n");
    for line in ["added one", "added three"] {
        assert!(
            folded.contains(line),
            "`{line}` is under the card's fold:\n{folded}"
        );
    }
    assert!(
        !folded.contains("word word"),
        "the preamble is still on the card:\n{folded}"
    );
    // The card's own composer box is labelled `words`, so the paragraph is looked for as two of
    // its words in a row; the ladder and the header are on the card either way.
    assert!(folded.contains("Allow once"), "{folded}");
    assert!(folded.contains("@@ -15,"), "{folded}");

    // Opening it puts the preamble back: the head's choice is the fold's, not the diff's.
    a.key(Key::AltD);
    let d = a.open[0].clone();
    let opened = a.decision_lines(&d, 120).join("\n");
    assert!(
        opened.contains("word word"),
        "the opened card lost the context it folded:\n{opened}"
    );
    assert!(opened.contains("added two"), "{opened}");
}

/// The frames the operator reported, written as ANSI for a pane screenshot:
/// `LETIBOT_DIFF_SHOTS_DIR=/path cargo test -p letibot-tui --lib diffpreamble -- --ignored`
/// writes one file per case per size (`<case>-<w>x<h>.ansi`), each a frame the head drew in
/// colour, which the ANSI-to-PNG step turns into the picture. Ignored by default: it asserts
/// nothing, and a gate that ran it would pass a test that proved nothing.
#[test]
#[ignore]
fn write_the_diff_card_frames() {
    let dir = std::path::PathBuf::from(
        std::env::var("LETIBOT_DIFF_SHOTS_DIR").expect("LETIBOT_DIFF_SHOTS_DIR is not set"),
    );
    std::fs::create_dir_all(&dir).expect("the shots dir");
    for (case, e) in [
        ("note-diff", the_operators_note()),
        ("code-diff", a_multi_hunk_code_edit()),
    ] {
        for (w, h) in [(80usize, 30usize), (120, 40)] {
            let hub = Hub::new("s");
            hub.publish(testing::appended("s.1", "tool_result"));
            hub.record_item(
                "s.1",
                TranscriptItem::ToolResult {
                    call_id: "c1".into(),
                    name: "edit".into(),
                    outcome: letibot_transcript::ToolOutcome::Ok,
                    payload: "edited the note".into(),
                    edits: vec![e.clone()],
                    origin: None,
                    media: None,
                    ran_ms: Some(3),
                    decision: None,
                    blobs: Vec::new(),
                },
            );
            let mut a = app();
            a.cfg.color = true;
            a.diff_split = true;
            a.tools = Fold::Folded;
            a.apply(hello(
                "s",
                vec![brief("s", "edit-the-note", false)],
                hub.snapshot(),
            ));
            let frame = a.screen(w, h).join("\n");
            std::fs::write(dir.join(format!("{case}-{w}x{h}.ansi")), frame).expect("the frame");
        }
    }
}
