//! The rail of an expanded thought: every line of the block carries it, the blank line between
//! two paragraphs included. A gap without one read as the block ending there and another
//! beginning under it - while the header's count had already counted the gap as a line.

use super::*;

const FIRST: &str = "FIRST-PARAGRAPH the thought opens here";
const SECOND: &str = "SECOND-PARAGRAPH and it goes on here";
const GAP: &str = "FIRST-PARAGRAPH the thought opens here\n\nSECOND-PARAGRAPH and it goes on here";

fn thought(text: &str) -> TranscriptItem {
    TranscriptItem::Reasoning {
        text: text.into(),
        field: letibot_transcript::ReasoningField::ReasoningContent,
        truncated: false,
    }
}

/// A thought between two paragraphs of the answer, at the rung that draws the reasoning, the
/// fold open.
fn between_prose() -> App {
    let said = |text: &str| TranscriptItem::Assistant {
        text: text.into(),
        tool_calls: Vec::new(),
        truncated: false,
    };
    let mut a = app();
    a.apply(hello(
        "s",
        vec![brief("s", "one", false)],
        Hub::new("s").snapshot(),
    ));
    shell_row(
        &mut a,
        1,
        "s.0",
        "assistant",
        said("a paragraph of the answer."),
    );
    shell_row(&mut a, 3, "s.1", "reasoning", thought(GAP));
    shell_row(
        &mut a,
        5,
        "s.2",
        "assistant",
        said("the paragraph after it."),
    );
    a.visibility = Visibility::of(Profile::NORMAL);
    a.reasoning = Fold::Open;
    a.invalidate_history();
    a
}

/// The screen as cells, escapes dropped: one `char` a column.
fn cells(screen: &[String]) -> Vec<String> {
    screen
        .iter()
        .map(|l| crate::app::keyhints::cells(l).into_iter().collect())
        .collect()
}

fn row_of(rows: &[String], needle: &str) -> usize {
    rows.iter()
        .position(|l| l.contains(needle))
        .unwrap_or_else(|| panic!("{needle:?} is not on the screen:\n{}", rows.join("\n")))
}

/// The column of the rail on a row that carries it.
fn rail_col(row: &str) -> Option<usize> {
    row.chars().position(|c| c == '┃')
}

/// The gap between the two paragraphs is one row, it carries the rail at the paragraphs' own
/// column and nothing else, and the header's count is the number of railed rows.
fn assert_the_gap_is_railed(screen: &[String]) {
    let rows = cells(screen);
    let first = row_of(&rows, FIRST);
    let second = row_of(&rows, SECOND);
    assert_eq!(
        second,
        first + 2,
        "the fixture's gap is one row:\n{}",
        rows.join("\n")
    );
    let col = rail_col(&rows[first]).expect("a paragraph of the thought carries the rail");
    assert_eq!(
        rail_col(&rows[second]),
        Some(col),
        "the two paragraphs are railed at one column:\n{}",
        rows.join("\n")
    );
    assert_eq!(
        rows[first + 1].chars().nth(col),
        rows[first].chars().nth(col),
        "the paragraph gap drew no rail:\n{}",
        rows.join("\n")
    );
    assert!(
        rows[first + 1].chars().all(|c| c == '┃' || c == ' '),
        "something else is on the gap's row: {:?}",
        rows[first + 1]
    );
    assert!(
        rows[first - 1].contains("3 lines"),
        "the header counts screen lines, the gap one of them: {:?}",
        rows[first - 1]
    );
    assert_eq!(
        rows.iter().filter(|l| l.contains('┃')).count(),
        3,
        "one rail a line, the gap's included:\n{}",
        rows.join("\n")
    );
}

#[test]
fn the_blank_line_between_a_thoughts_paragraphs_carries_the_rail() {
    assert_the_gap_is_railed(&between_prose().screen(100, 30));
}

/// The same gap while the thought is still arriving: the pane's block is the row's, rail for rail.
#[test]
fn a_streaming_thoughts_paragraph_gap_carries_the_rail_too() {
    let mut a = app();
    a.apply(hello(
        "s",
        vec![brief("s", "one", true)],
        Hub::new("s").snapshot(),
    ));
    a.apply(ServerFrame::Event(env(1, testing::turn_started("t1"))));
    a.apply(ServerFrame::Event(env(2, testing::reasoning("t1", GAP))));
    a.reasoning = Fold::Open;
    assert_the_gap_is_railed(&a.screen(100, 30));
}
