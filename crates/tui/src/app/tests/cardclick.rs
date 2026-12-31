//! A click on one tool card in an open run toggles that card alone, and a click is never taken
//! from a selection gesture: a drag, a double click, or a click that only clears a selection.
//! Every row of the card is its door, not the header line alone.

use super::*;

/// A run of three tool cards, its tool calls opened: the list the operator clicked one row of.
fn open_run_of_cards() -> App {
    let mut a = app();
    a.apply(hello(
        "s",
        vec![brief("s", "one", false)],
        Hub::new("s").snapshot(),
    ));
    let calls = ["reports/one.txt", "reports/two.txt", "reports/three.txt"];
    a.apply(ServerFrame::Event(env(
        1,
        SessionEvent::TranscriptAppended {
            item_id: "s.0".into(),
            kind: "assistant".into(),
            ledger_head: String::new(),
            item: None,
            body_bytes: 0,
        },
    )));
    a.apply(ServerFrame::Event(env(
        2,
        SessionEvent::TranscriptContent {
            item_id: "s.0".into(),
            item: Box::new(TranscriptItem::Assistant {
                text: "here is what I am about to do:".into(),
                tool_calls: calls
                    .iter()
                    .enumerate()
                    .map(|(i, path)| letibot_transcript::ToolCall {
                        id: format!("c{i}"),
                        name: "read".into(),
                        arguments: format!("{{\"path\": \"{path}\"}}"),
                    })
                    .collect(),
                truncated: false,
            }),
        },
    )));
    for i in 0..calls.len() {
        let id = format!("s.{}", i + 1);
        a.apply(ServerFrame::Event(env(
            (i as u64) * 2 + 3,
            testing::appended(&id, "tool_result"),
        )));
        a.apply(ServerFrame::Event(env(
            (i as u64) * 2 + 4,
            SessionEvent::TranscriptContent {
                item_id: id,
                item: Box::new(TranscriptItem::ToolResult {
                    call_id: format!("c{i}"),
                    name: "read".into(),
                    outcome: letibot_transcript::ToolOutcome::Ok,
                    payload: format!("WORD-{i} alpha\nROW-{i}-B\nROW-{i}-C\nROW-{i}-D"),
                    edits: Vec::new(),
                    origin: None,
                    media: None,
                    ran_ms: None,
                    decision: None,
                    blobs: Vec::new(),
                }),
            },
        )));
    }
    a.visibility = Visibility::of(Profile::CONVERSATION);
    a.invalidate_history();
    let screen = a.screen(120, 40);
    let (x, y) = find(&screen, "3 tool calls");
    a.key(Key::Click { x: x + 1, y });
    let open = a.screen(120, 40).join("\n");
    assert!(open.contains("one.txt"), "the run did not open:\n{open}");
    a
}

/// Where `needle` starts on the screen, as (x, y).
fn find(screen: &[String], needle: &str) -> (u16, u16) {
    for (y, l) in screen.iter().enumerate() {
        let cells: String = crate::app::keyhints::cells(l).into_iter().collect();
        if let Some(x) = cells.find(needle) {
            let x = cells[..x].chars().count();
            return (x as u16, y as u16);
        }
    }
    panic!("{needle:?} not on screen:\n{}", screen.join("\n"));
}

fn click_text(a: &mut App, screen: &[String], needle: &str) {
    let (x, y) = find(screen, needle);
    a.key(Key::Click { x: x + 1, y });
}

fn click_lines(a: &mut App, x: u16, y: u16, count: u32) {
    for _ in 0..count {
        a.key(Key::Press { x, y });
        a.key(Key::Release { x, y });
        a.clock(a.now_ms + 80);
    }
}

/// The frames the 12-30 report was judged by: `LETIBOT_SHOTS_DIR=/path cargo test -p letibot-tui
/// --lib cardclick_shots -- --ignored` writes one file per scene per size. Ignored by default: it
/// asserts nothing, and a gate that ran it would pass a test that proved nothing.
#[test]
#[ignore]
fn cardclick_shots() {
    let Some(dir) = std::env::var_os("LETIBOT_SHOTS_DIR").map(std::path::PathBuf::from) else {
        return;
    };
    let (w, h) = (120usize, 40usize);
    let mut a = open_run_of_cards();
    a.cfg.color = true;
    let frame = a.screen(w, h).join("\n");
    std::fs::write(dir.join(format!("cardclick-unfolded-{w}x{h}.ansi")), frame).expect("the frame");
    let screen = a.screen(w, h);
    click_text(&mut a, &screen, "one.txt");
    let frame = a.screen(w, h).join("\n");
    std::fs::write(
        dir.join(format!("cardclick-one-expanded-{w}x{h}.ansi")),
        frame,
    )
    .expect("the frame");
}

#[test]
fn a_click_on_one_cards_header_expands_only_that_card() {
    let mut a = open_run_of_cards();
    let screen = a.screen(120, 40);
    click_text(&mut a, &screen, "one.txt");
    let after = a.screen(120, 40).join("\n");
    assert!(
        after.contains("ROW-0-D"),
        "the clicked card did not expand:\n{after}"
    );
    assert!(
        !after.contains("ROW-1-D") && !after.contains("ROW-2-D"),
        "another card expanded with it:\n{after}"
    );
}

#[test]
fn a_second_click_on_the_header_folds_the_card_again() {
    let mut a = open_run_of_cards();
    let screen = a.screen(120, 40);
    click_text(&mut a, &screen, "two.txt");
    let screen = a.screen(120, 40);
    assert!(
        screen.join("\n").contains("ROW-1-D"),
        "the premise: the card expanded"
    );
    assert!(
        !screen.join("\n").contains("ROW-0-D") && !screen.join("\n").contains("ROW-2-D"),
        "the first click expanded another card"
    );
    click_text(&mut a, &screen, "two.txt");
    let after = a.screen(120, 40).join("\n");
    assert!(
        !after.contains("ROW-1-D"),
        "the second click did not fold the card:\n{after}"
    );
    assert!(
        !after.contains("ROW-0-D") && !after.contains("ROW-2-D"),
        "folding one card moved another:\n{after}"
    );
}

/// The phone report of 2026-12-31: in the unfolded list a card is one object, and only its header
/// row answered a tap. Measured on the shipped build at 94x22 with the phone's own bytes (a press
/// and a release at one cell): the payload line, the `… +N lines · /t unfolds it` seam and the
/// blank under a card left the frame identical. A phone has no hover, so a row that answers
/// nothing is indistinguishable from one that does, and the seam names a key it cannot press.
#[test]
fn a_click_on_a_cards_payload_line_expands_that_card() {
    let mut a = open_run_of_cards();
    let screen = a.screen(120, 40);
    let (x, y) = find(&screen, "WORD-1 alpha");
    click_lines(&mut a, x + 1, y, 1);
    let after = a.screen(120, 40).join("\n");
    assert!(
        after.contains("ROW-1-D"),
        "the card whose text row was clicked did not expand:\n{after}"
    );
    assert!(
        !after.contains("ROW-0-D") && !after.contains("ROW-2-D"),
        "another card expanded with it:\n{after}"
    );
}

/// The seam that says `/t unfolds it` is the row that names the verb, and the phone has no `/t`:
/// the tap has to be the verb there too.
#[test]
fn a_click_on_the_fold_note_expands_the_card_it_is_drawn_under() {
    let mut a = open_run_of_cards();
    let screen = a.screen(120, 40);
    let (x, y) = find(&screen, "unfolds it");
    click_lines(&mut a, x + 1, y, 1);
    let after = a.screen(120, 40).join("\n");
    assert!(
        after.contains("ROW-0-D"),
        "the card whose fold note was clicked did not expand:\n{after}"
    );
    assert!(
        !after.contains("ROW-1-D") && !after.contains("ROW-2-D"),
        "another card expanded with it:\n{after}"
    );
}

/// The light is what a phone does not have, so on the desktop it must say the whole truth: the
/// rows that would toggle are the rows that light, and they are every row of the card.
#[test]
fn hovering_a_cards_body_lights_the_card_it_would_toggle() {
    let mut a = open_run_of_cards();
    let screen = a.screen(120, 40);
    let (bx, body) = find(&screen, "WORD-1 alpha");
    let (_, header) = find(&screen, "two.txt");
    let (_, seam) = find(&screen, "unfolds it");
    let lit = |a: &App| -> Vec<usize> {
        a.hovered
            .as_ref()
            .map(|h| h.rows.iter().map(|(r, _)| *r).collect())
            .unwrap_or_default()
    };
    a.hover_at(bx + 1, body);
    let rows = lit(&a);
    assert!(
        rows.contains(&usize::from(body)) && rows.contains(&usize::from(header)),
        "the light stops at the row pointed at, and the body is no door: {rows:?}\n{}",
        screen.join("\n")
    );
    // The first card's seam is not this card's door.
    assert!(
        !rows.contains(&usize::from(seam)),
        "one card's light reached another card's rows: {rows:?}"
    );
}

#[test]
fn a_drag_across_two_cards_selects_text_and_toggles_nothing() {
    let mut a = open_run_of_cards();
    a.set_features(rano::term::Features {
        clipboard: true,
        ..Default::default()
    });
    let screen = a.screen(120, 40);
    let (x0, y0) = find(&screen, "WORD-0");
    let (x1, y1) = find(&screen, "WORD-1");
    a.key(Key::Press { x: x0, y: y0 });
    a.key(Key::Drag { x: x1 + 10, y: y1 });
    a.key(Key::Release { x: x1 + 10, y: y1 });
    assert!(a.selection.is_some(), "the drag selected nothing");
    let copied = a.clipboard_out.clone().unwrap_or_default();
    assert!(
        copied.contains("WORD-0") && copied.contains("WORD-1"),
        "the copied text is not the rows dragged over: {copied:?}"
    );
    let after = a.screen(120, 40).join("\n");
    assert!(
        !after.contains("ROW-0-D") && !after.contains("ROW-1-D") && !after.contains("ROW-2-D"),
        "the drag expanded a card:\n{after}"
    );
}

#[test]
fn a_double_click_in_a_card_body_selects_a_word_and_toggles_nothing() {
    let mut a = open_run_of_cards();
    a.set_features(rano::term::Features {
        clipboard: true,
        ..Default::default()
    });
    let screen = a.screen(120, 40);
    click_text(&mut a, &screen, "one.txt");
    let screen = a.screen(120, 40);
    let (x, y) = find(&screen, "ROW-0-D");
    a.clock(1_000);
    click_lines(&mut a, x + 1, y, 2);
    let after = a.screen(120, 40).join("\n");
    assert_eq!(
        a.selected_text().as_deref(),
        Some("ROW-0-D"),
        "the double click did not select the word"
    );
    assert_eq!(
        a.clipboard_out.as_deref(),
        Some("ROW-0-D"),
        "the word was not copied"
    );
    assert!(
        after.contains("ROW-0-D"),
        "the double click folded the card:\n{after}"
    );
    assert!(
        !after.contains("ROW-1-D"),
        "the double click expanded another card:\n{after}"
    );
}

#[test]
fn a_click_that_clears_a_selection_toggles_nothing() {
    let mut a = open_run_of_cards();
    let screen = a.screen(120, 40);
    click_text(&mut a, &screen, "one.txt");
    let screen = a.screen(120, 40);
    let (wx, wy) = find(&screen, "WORD-0");
    a.clock(1_000);
    click_lines(&mut a, wx + 1, wy, 2);
    assert!(a.selection.is_some(), "the premise: a word is selected");
    let (hx, hy) = find(&a.screen(120, 40), "two.txt");
    a.clock(2_000);
    click_lines(&mut a, hx + 1, hy, 1);
    assert!(
        a.selection.is_none(),
        "the click did not clear the selection"
    );
    let after = a.screen(120, 40).join("\n");
    assert!(
        !after.contains("ROW-1-D"),
        "a click that only cleared the selection toggled a card:\n{after}"
    );
    a.clock(3_000);
    click_lines(&mut a, hx + 1, hy, 1);
    let after = a.screen(120, 40).join("\n");
    assert!(
        after.contains("ROW-1-D"),
        "the next click did not toggle the card:\n{after}"
    );
}
