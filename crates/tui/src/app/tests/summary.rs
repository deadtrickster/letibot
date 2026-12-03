//! The compaction's `N chars written` is a door: a click on it opens the summary turn's own text
//! and keeps it in view while it streams. See `app::summary`.
//!
//! The text lives in the summary turn's buffer in the daemon and becomes durable only when the fork
//! lands, so what the head has of it is the TAIL the daemon carries on the progress event. These
//! tests drive that event and read the rows the popup draws: a view whose rows did not grow as the
//! record was written would be a view of the tail it opened on, which is the one thing it must not
//! be.

use super::*;
use crate::app::diff_popup::PopupBody;

const W: usize = 100;
const H: usize = 24;

/// One progress frame of a summary turn, in `chars` - the unit a messages transport reports, which
/// is the one the operator's own row said (`17.1k chars written`).
fn written(written: u64, tail: &str) -> SessionEvent {
    SessionEvent::CompactionProgress {
        half: 1,
        halves: 1,
        prompt_tokens: 66_000,
        processed: 66_000,
        written,
        unit: "chars".into(),
        tail: tail.into(),
        progress: None,
        model_prompt: None,
    }
}

/// A head attached to `s` with a conversation long enough to fill the body, and the fold running.
fn folding() -> (App, std::sync::Arc<Hub>) {
    let hub = Hub::new("s");
    hub.publish(testing::turn_started("t0"));
    for i in 0..30 {
        hub.publish(testing::delta("t0", &format!("line {i} of the answer\n\n")));
    }
    hub.publish(testing::turn_finished("t0"));
    let mut a = app();
    a.clock(1_000);
    a.apply(hello("s", vec![brief("s", "one", false)], hub.snapshot()));
    a.screen(W, H);
    (a, hub)
}

fn feed(a: &mut App, e: SessionEvent) {
    let seq = a.seq + 1;
    a.apply(ServerFrame::Event(env(seq, e)));
}

/// The status row and the column the `written` counter starts at, as the last frame drew them. The
/// counter's own cells and not an arithmetic guess: the row is composed by the fit ladder and cut
/// from the right, and the words a test clicks must be the words on the screen.
fn written_at(a: &mut App, screen: &[String]) -> (u16, u16) {
    let word = a
        .written_word()
        .unwrap_or_else(|| panic!("the status row drew no count:\n{}", screen.join("\n")));
    for (y, line) in screen.iter().enumerate() {
        let cells: String = crate::app::keyhints::cells(line).into_iter().collect();
        if let Some(at) = cells.find(&word) {
            let x = cells[..at].chars().count() as u16;
            return (x, y as u16);
        }
    }
    panic!("no row drew {word:?}:\n{}", screen.join("\n"));
}

/// The rows the view laid out on the last frame - its own width and room, so the count is what the
/// frame drew. Read off `laid` and not re-laid here: a test that laid the popup out again would be
/// asserting about a layout no frame drew.
fn rows(a: &App) -> Vec<String> {
    a.diff_popup
        .as_ref()
        .and_then(|p| p.laid.as_ref())
        .map(|l| {
            l.rows
                .iter()
                .map(|r| {
                    r.spans
                        .iter()
                        .map(|s| s.content.as_str())
                        .collect::<String>()
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_default()
}

/// The one line the view draws above its text: the fold's or the failure's sentence.
fn note(a: &App) -> String {
    a.diff_popup
        .as_ref()
        .and_then(|p| p.laid.as_ref())
        .and_then(|l| l.note.clone())
        .unwrap_or_default()
}

/// The view's text, one string, for the assertions about which state it is in.
fn text(a: &App) -> String {
    format!("{}\n{}", note(a), rows(a).join("\n"))
}

/// A click on the `written` counter opens the summary turn's own text, and the rows it draws grow as
/// the record is written - the view is a window onto a text that moves, not a copy of the tail it
/// opened on.
#[test]
fn a_click_on_the_written_counter_opens_the_record_and_its_rows_grow_as_it_is_written() {
    let (mut a, _hub) = folding();
    feed(
        &mut a,
        written(120, "## Objective\n- fix the stale echoes\n"),
    );
    let screen = a.screen(W, H);
    let (x, y) = written_at(&mut a, &screen);
    // The hand shows over the words and nowhere else: the rectangle is the counter's own cells.
    a.key(Key::Hover { x, y });
    a.screen(W, H);
    assert_eq!(a.take_pointer(), Some(true), "no hand over the counter");
    a.key(Key::Click { x, y });
    assert!(
        matches!(
            a.diff_popup.as_ref().map(|p| &p.body),
            Some(PopupBody::Summary)
        ),
        "the click opened no summary view"
    );
    a.screen(W, H);
    let first = rows(&a).len();
    assert!(
        first >= 2,
        "the view is the tail, not an empty box: {:?}",
        rows(&a)
    );
    assert!(
        text(&a).contains("· fix the stale echoes"),
        "the tail's own words are in it, drawn as markdown: {}",
        text(&a)
    );
    // A later frame of the same turn, with more written: the view re-renders on it, and the rows it
    // draws are more than there were. Asserted on the ROWS, not on a string: what the operator sees
    // is lines.
    let longer: String = (0..12)
        .map(|i| format!("- item {i} of the record\n"))
        .collect();
    feed(&mut a, written(900, &longer));
    a.screen(W, H);
    let second = rows(&a).len();
    assert!(
        second > first,
        "the view did not grow with the text: {first} row(s) then {second}\n{}",
        text(&a)
    );
    assert!(
        text(&a).contains("· item 11 of the record"),
        "the NEWEST line is in it: {}",
        text(&a)
    );
    // The record is put together from the tails, so what was read stays readable - and a tail that
    // does not overlap the last one says a stretch was missed rather than gluing the two.
    assert!(
        text(&a).contains("fix the stale echoes") && text(&a).contains("did not receive"),
        "the earlier text was dropped, or the gap was glued over: {}",
        text(&a)
    );
}

/// One Esc closes the view, and the frame underneath it is the frame it was: the status row is on
/// the same index and the conversation's last row and its one margin are where they were. This is
/// the landed invariant (`app::tests::bottom::`), asked of the door this change adds.
#[test]
fn one_esc_closes_the_view_and_moves_neither_the_status_row_nor_the_foot() {
    let (mut a, _hub) = folding();
    feed(
        &mut a,
        written(120, "## Objective\n- fix the stale echoes\n"),
    );
    let before = a.screen(W, H);
    let (x, y) = written_at(&mut a, &before);
    a.key(Key::Click { x, y });
    let during = a.screen(W, H);
    assert!(
        during
            .iter()
            .any(|l| l.contains("summary turn") || l.contains("written")),
        "the view is up: {during:#?}"
    );
    // The overlay is the conversation's rectangle: the chrome is where it was, so the status row is
    // on the same index and the composer's box is on the row under it - the LAST `╭` in a frame,
    // because the popup draws an edge of its own above it.
    let box_top = |f: &[String]| {
        f.iter()
            .rposition(|l| l.trim_start().starts_with('╭'))
            .unwrap_or_else(|| panic!("no composer box: {f:#?}"))
    };
    assert_eq!(
        box_top(&during),
        box_top(&before),
        "the box moved with the view up"
    );
    let status = |f: &[String]| {
        f.iter()
            .rposition(|l| l.contains("chars written"))
            .unwrap_or_else(|| panic!("no status row: {f:#?}"))
    };
    assert_eq!(
        status(&during),
        status(&before),
        "the status row moved with the view up"
    );
    a.key(Key::Esc);
    assert!(a.diff_popup.is_none(), "esc left the view up");
    let after = a.screen(W, H);
    assert_eq!(
        after, before,
        "the frame after esc is not the frame before the click: {:#?}\n---\n{:#?}",
        before, after
    );
}

/// After the fork the view shows the RECORD, in the sections the daemon split it into, and one line
/// outside the scrolling rows says the fold happened: the question was *written where*, and this is
/// the answer that outlives the buffer.
#[test]
fn after_the_fold_the_view_shows_the_record_and_names_the_fold() {
    let (mut a, _hub) = folding();
    feed(
        &mut a,
        written(120, "## Objective\n- fix the stale echoes\n"),
    );
    let screen = a.screen(W, H);
    let (x, y) = written_at(&mut a, &screen);
    a.key(Key::Click { x, y });
    a.screen(W, H);
    // The fold: the daemon's `compacted` warning, whose report carries the record split by section.
    feed(
        &mut a,
        SessionEvent::Warning {
            code: "compacted".into(),
            detail: "compacted 240,000 tokens into 12,000".into(),
            compaction: Some(Box::new(report(vec![
                ("Objective", "- fix the stale echoes"),
                ("Next Move", "1. run the gate"),
            ]))),
        },
    );
    a.screen(W, H);
    let text = text(&a);
    assert!(
        text.contains("## Objective") && text.contains("· fix the stale echoes"),
        "the record as it was folded is not in the view: {text}"
    );
    assert!(
        text.contains("## Next Move") && text.contains("run the gate"),
        "every section the daemon sent is drawn, not the first: {text}"
    );
    assert!(
        text.contains("folded"),
        "the view does not say the fold happened: {text}"
    );
    assert!(
        text.contains("s#t2"),
        "and it does not say where the record went: {text}"
    );
    // The status row's counter is gone with the fold - the walk is over - and the view stays: it was
    // opened to answer a question, not to follow a spinner.
    assert!(
        a.compacting.is_none(),
        "the progress line outlived the fold"
    );
    assert!(
        matches!(
            a.diff_popup.as_ref().map(|p| &p.body),
            Some(PopupBody::Summary)
        ),
        "the fold closed the view"
    );
}

/// A turn that failed is shown as what it was: the daemon's sentence, and the last of what the half
/// had written. That is the honest answer to *written where* when there is no record - it was in
/// memory, and this is what there was of it.
#[test]
fn a_failed_turn_is_named_and_the_last_tail_is_still_there() {
    let (mut a, _hub) = folding();
    feed(
        &mut a,
        written(300, "## Objective\n- an unfinished record\n"),
    );
    let screen = a.screen(W, H);
    let (x, y) = written_at(&mut a, &screen);
    a.key(Key::Click { x, y });
    a.screen(W, H);
    feed(
        &mut a,
        SessionEvent::Warning {
            code: "compact_failed".into(),
            detail: "the summary turn failed: 402, the account cannot pay for the call".into(),
            compaction: None,
        },
    );
    a.screen(W, H);
    let text = text(&a);
    assert!(
        text.contains("402, the account cannot pay for the call"),
        "the failure's own sentence is not in the view: {text}"
    );
    assert!(
        text.contains("an unfinished record"),
        "the last tail it had is gone: {text}"
    );
    assert!(
        text.contains("it stopped"),
        "the view does not say the text is cut short: {text}"
    );
    assert!(
        a.compacting.is_none(),
        "the progress line outlived the failure"
    );
}

/// The view follows its own end while it is open, and stops the moment the reader scrolls away from
/// it: the last row is what a person watching a record being written is looking at.
#[test]
fn the_view_follows_the_tail_until_the_reader_scrolls_away() {
    let (mut a, _hub) = folding();
    let long: String = (0..40).map(|i| format!("- line {i}\n")).collect();
    feed(&mut a, written(900, &long));
    let screen = a.screen(W, H);
    let (x, y) = written_at(&mut a, &screen);
    a.key(Key::Click { x, y });
    a.screen(W, H);
    let at_tail = a.diff_popup.as_ref().map(|p| (p.scroll, p.follow, p.room));
    let (scroll, follow, room) = at_tail.expect("the view is up");
    assert!(follow, "a fresh view does not follow its own end");
    assert!(
        scroll + room + 1 >= rows(&a).len(),
        "the reader is not at the end: scroll {scroll}, room {room}, {} row(s)",
        rows(&a).len()
    );
    // A page up takes the reader out of the follow, and the next frame of the tail leaves them
    // where they are rather than dragging them back down.
    a.key(Key::PageUp);
    assert!(
        !a.diff_popup.as_ref().unwrap().follow,
        "a page up did not stop the view following"
    );
    let held = a.diff_popup.as_ref().unwrap().scroll;
    feed(&mut a, written(1_200, &format!("{long}- one more line\n")));
    a.screen(W, H);
    assert_eq!(
        a.diff_popup.as_ref().unwrap().scroll,
        held,
        "the view moved a reader who had scrolled away from it"
    );
    // `End` puts them back on the end, and following again.
    a.key(Key::End);
    a.screen(W, H);
    let p = a.diff_popup.as_ref().unwrap();
    assert!(p.follow, "end did not follow again");
    assert!(
        p.scroll + p.room + 1 >= rows(&a).len(),
        "end is not the last row of the view"
    );
}

/// A report as the daemon sends one: everything the view needs is `sections` and `transcript`, and
/// the rest is filled with numbers a view never draws.
fn report(sections: Vec<(&str, &str)>) -> letibot_sessionlog::event::CompactionReport {
    use letibot_sessionlog::event::{CompactionReport, CompactionSection, CompactionTail};
    CompactionReport {
        kind: "compacted".into(),
        tokens_before: 240_000,
        tokens_after: 12_000,
        transcript: "s#t2".into(),
        resident: 250_000,
        window: 262_144,
        headroom: 16_384,
        cut_off: false,
        cost_micros_usd: None,
        template: "test".into(),
        sections: sections
            .into_iter()
            .map(|(name, body)| CompactionSection {
                name: name.into(),
                body: body.into(),
            })
            .collect(),
        tail: CompactionTail {
            turns: Vec::new(),
            carried: 0,
            because: String::new(),
            dropped: 0,
        },
        fidelity: None,
        budget: None,
    }
}
