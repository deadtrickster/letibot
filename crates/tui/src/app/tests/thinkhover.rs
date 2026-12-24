//! The pointer over the model's thinking changes nothing on the screen. A thought is text to
//! follow, not a door: an open run's rows light because a click folds its TOOL rows, and the
//! thought's rows are none of that. A card with a rest under it and a link still light under it.

use super::*;

const THOUGHT: &str = "THOUGHT-UNDER-THE-POINTER the first line";
const LINK: &str = "https://example.com/x/guide";

fn result(call: &str, payload: &str) -> TranscriptItem {
    TranscriptItem::ToolResult {
        call_id: call.into(),
        name: "read".into(),
        outcome: letibot_transcript::ToolOutcome::Ok,
        payload: payload.into(),
        edits: Vec::new(),
        origin: None,
        media: None,
        ran_ms: None,
        decision: None,
        blobs: Vec::new(),
    }
}

fn said(text: &str, calls: &[&str]) -> TranscriptItem {
    TranscriptItem::Assistant {
        text: text.into(),
        tool_calls: calls
            .iter()
            .map(|id| letibot_transcript::ToolCall {
                id: (*id).into(),
                name: "read".into(),
                arguments: format!("{{\"path\": \"src/{id}.rs\"}}"),
            })
            .collect(),
        truncated: false,
    }
}

fn thought() -> TranscriptItem {
    TranscriptItem::Reasoning {
        text: format!("{THOUGHT}\nsecond line\nthird line"),
        field: letibot_transcript::ReasoningField::ReasoningContent,
        truncated: false,
    }
}

/// A head in colour, told it speaks links: a hover lifts faint text, which is only a change with
/// the palette on, and a link is only a target for a terminal that takes OSC 8.
fn lit_head(running: bool) -> App {
    let mut a = App::new(RenderConfig {
        width: 100,
        color: true,
        ..RenderConfig::default()
    });
    a.rooms.next_poll_ms = u64::MAX;
    a.host_inline.set(true);
    a.set_features(rano::term::Features::ALL);
    a.apply(hello(
        "s",
        vec![brief("s", "one", running)],
        Hub::new("s").snapshot(),
    ));
    a
}

/// `thinkindent`'s group - prose with a link, a card long enough to be a door (`ctrl-v`), a
/// thought, a silent assistant row, a second card - at the rung that folds the thinking.
fn the_group() -> App {
    let mut a = lit_head(false);
    shell_row(
        &mut a,
        1,
        "s.0",
        "assistant",
        said(&format!("let me look at {LINK} first:"), &["c0"]),
    );
    shell_row(
        &mut a,
        3,
        "s.1",
        "tool_result",
        result("c0", "PAYLOAD-c0\nits second line\nits third line"),
    );
    shell_row(&mut a, 5, "s.2", "reasoning", thought());
    shell_row(&mut a, 7, "s.3", "assistant", said("", &["c1"]));
    shell_row(&mut a, 9, "s.4", "tool_result", result("c1", "PAYLOAD-c1"));
    a.visibility = Visibility::of(Profile::NORMAL);
    a.invalidate_history();
    a
}

/// Where `needle` starts on the screen, as (x, y).
fn find(screen: &[String], needle: &str) -> (u16, u16) {
    for (y, l) in screen.iter().enumerate() {
        let cells: String = crate::app::keyhints::cells(l).into_iter().collect();
        if let Some(x) = cells.find(needle) {
            return (cells[..x].chars().count() as u16, y as u16);
        }
    }
    panic!("{needle:?} not on screen:\n{}", text(screen));
}

/// The screen as it reads, escapes dropped.
fn text(screen: &[String]) -> String {
    screen
        .iter()
        .map(|l| {
            crate::app::keyhints::cells(l)
                .into_iter()
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// The pointer over each row of the open thought - its header and a line of its body: the frame
/// does not change, and no hand is asked for.
fn assert_the_thought_is_not_a_door(a: &mut App, header: &str) {
    // The pointer on nothing: that frame is the one every hover is compared with.
    a.hover_at(0, 0);
    let plain = a.screen(100, 30);
    assert!(
        text(&plain).contains(THOUGHT),
        "the premise: the thought is open:\n{}",
        text(&plain)
    );
    let (x, body) = find(&plain, THOUGHT);
    let (_, head) = find(&plain, header);
    for row in [head, body] {
        a.hover_at(x, row);
        assert_eq!(
            a.screen(100, 30),
            plain,
            "a pointer over the thought's row {row} changed the frame"
        );
        assert_ne!(
            a.take_pointer(),
            Some(true),
            "the hand is showing over the thought"
        );
    }
}

/// The thought the operator opened from its marker, and beside it a card `ctrl-v` opens and a
/// link: only the last two are doors, and only they light.
#[test]
fn a_pointer_over_the_thinking_changes_nothing_on_the_screen() {
    let mut a = the_group();
    let (x, y) = find(&a.screen(100, 30), "3 thinking lines");
    a.key(Key::Click { x: x + 1, y });
    assert_the_thought_is_not_a_door(&mut a, "Thought · 3 lines");

    a.hover_at(0, 0);
    let plain = a.screen(100, 30);
    let (cx, cy) = find(&plain, "PAYLOAD-c0");
    a.hover_at(cx, cy);
    let over = a.screen(100, 30);
    assert!(
        over[cy as usize].contains("\x1b[22m"),
        "the card with a rest under it no longer lights:\n{}",
        text(&over)
    );
    let (lx, ly) = find(&plain, LINK);
    a.hover_at(lx, ly);
    let over = a.screen(100, 30);
    assert!(
        over[ly as usize].contains("\x1b[22m"),
        "the link no longer lights under the pointer:\n{}",
        text(&over)
    );
}

/// The thought still arriving, opened from the live marker: the pane's rows are the pane's and
/// not the run's - the sentinel names no row - so the pointer over them finds no door either.
#[test]
fn a_pointer_over_the_live_thinking_changes_nothing_either() {
    let mut a = lit_head(true);
    a.visibility = Visibility::of(Profile::READ_EDITS);
    a.apply(ServerFrame::Event(env(1, testing::turn_started("t1"))));
    a.apply(ServerFrame::Event(env(
        2,
        testing::reasoning("t1", &format!("{THOUGHT}\nsecond line\nthird line")),
    )));
    let (x, y) = find(&a.screen(100, 30), "thinking line");
    a.key(Key::Click { x: x + 1, y });
    assert_the_thought_is_not_a_door(&mut a, "Thinking");
}
